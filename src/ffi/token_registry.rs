//! Owns the `Arc`s a C caller refers to by opaque token, so a token the caller hands back can be
//! resolved to a live value -- or refused -- without the caller's pointer ever being dereferenced.

use std::collections::HashMap;
use std::fmt;
use std::fmt::{Debug, Formatter};
use std::marker::PhantomData;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard};

/// The values currently handed out to a C caller, each behind an opaque `*mut Token`.
///
/// The registry holds one strong reference to every live value: [`issue`](Self::issue) takes it
/// and returns a token, [`resolve`](Self::resolve) clones it for the duration of a call, and
/// [`revoke`](Self::revoke) gives it up. Being registered and being kept alive are one fact, both
/// decided under one lock, so no call can be resolving a value while another frees it:
///
/// - a `resolve` that wins the lock before a `revoke` clones a reference while the registry's
///   own still holds the allocation, and the value outlives that call;
/// - a `resolve` that comes after gets `None`;
/// - `revoke` drops the registry's reference after releasing the lock. The value is reclaimed
///   there, or when the last call still holding a clone returns.
///
/// ```
/// use std::sync::{Arc, LazyLock};
/// use empowerops_rs_utils::ffi::TokenRegistry;
///
/// #[repr(C)]
/// pub struct OpaqueContextV1 { _private: [u8; 0] } // what the C header declares
/// struct Context { name: String }                  // what Rust keeps behind it
///
/// static CONTEXTS: LazyLock<TokenRegistry<OpaqueContextV1, Context>> = LazyLock::new(TokenRegistry::new);
///
/// let ctx: *mut OpaqueContextV1 = CONTEXTS.issue(Arc::new(Context { name: "demo".into() }));
///
/// let context = CONTEXTS.resolve(ctx).expect("a live context"); // at the top of every call
/// assert_eq!(context.name, "demo");
///
/// assert_eq!(CONTEXTS.revoke(ctx), Some(1), "the call above still holds its clone");
/// assert!(CONTEXTS.resolve(ctx).is_none(), "no later call can reach it");
/// drop(context); // reclaimed here, when that call returns
/// ```
///
/// A token is a number dressed as a pointer, never an address: tokens count up from 1 and are
/// never reused, so a stale or forged token is refused rather than read, and a stale one can never
/// alias a newer value. `Token` is only the C-side type the number is dressed as.
pub struct TokenRegistry<Token, T> {
    entries: Mutex<Entries<T>>,
    _token: PhantomData<fn() -> Token>,
}

struct Entries<T> {
    /// The next token to issue. Starts at 1, so null is never issued.
    next: usize,
    live: HashMap<usize, Arc<T>>,
}

impl<Token, T> Default for TokenRegistry<Token, T> {
    fn default() -> Self { Self::new() }
}

impl<Token, T> TokenRegistry<Token, T> {
    pub fn new() -> Self {
        Self { entries: Mutex::new(Entries { next: 1, live: HashMap::new() }), _token: PhantomData }
    }

    /// Poisoning needs a panic under the lock, and none of a `T`'s code ever runs there: every
    /// `Drop` happens after the guard is released.
    fn lock(&self) -> MutexGuard<'_, Entries<T>> {
        self.entries.lock().expect("TokenRegistry mutex poisoned")
    }

    /// Takes the registry's reference to `value` and returns the token the C caller will hold.
    /// Never null, and never one issued before.
    ///
    /// # Panics
    /// If `usize::MAX` tokens have been issued.
    pub fn issue(&self, value: Arc<T>) -> *mut Token {
        let mut entries = self.lock();
        let id = entries.next;
        entries.next = id.checked_add(1).expect("TokenRegistry::issue: tokens exhausted");
        let previous = entries.live.insert(id, value);
        assert!(previous.is_none(), "TokenRegistry::issue: token {id} issued twice");
        ptr::without_provenance_mut(id)
    }

    /// A new reference to the value behind `token`, for the duration of one call. `None` for a
    /// token never issued, already revoked, or null.
    pub fn resolve(&self, token: *const Token) -> Option<Arc<T>> {
        self.lock().live.get(&token.addr()).cloned()
    }

    /// Gives up the registry's reference to the value behind `token`. No later
    /// [`resolve`](Self::resolve) can reach it, and it is reclaimed once every call still holding
    /// a clone has returned.
    ///
    /// `Some(n)`: `n` references were still held when the registry's own was dropped. `0` means
    /// the value was reclaimed here. It is a snapshot, for diagnostics: those calls may finish
    /// at any moment. `None`: refused, nothing touched. `token` was never issued, is null, or was
    /// already revoked (by this thread or another; of two racing revokes, exactly one gets `Some`).
    pub fn revoke(&self, token: *const Token) -> Option<usize> {
        // The guard is a temporary of this statement, so it is released before the drop below:
        // a `T` whose `Drop` panics or calls back into this registry cannot do so under the lock.
        let value = self.lock().live.remove(&token.addr())?;
        let still_held = Arc::strong_count(&value) - 1;
        drop(value);
        Some(still_held)
    }

    pub fn is_empty(&self) -> bool { self.lock().live.is_empty() }

    /// Revokes every token at once. Tokens are still never reused afterwards.
    pub fn clear(&self) {
        // Taken under the lock, dropped after it is released, as in `revoke`.
        let revoked = std::mem::take(&mut self.lock().live);
        drop(revoked);
    }
}

impl<Token, T> Debug for TokenRegistry<Token, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let entries = self.entries.lock().map_err(|_| fmt::Error)?;
        let mut live: Vec<usize> = entries.live.keys().copied().collect();
        live.sort_unstable();
        f.debug_struct("TokenRegistry").field("live", &live).field("next", &entries.next).finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    /// What a C header declares: a type that is only ever behind a pointer.
    #[repr(C)]
    struct Opaque {
        _private: [u8; 0],
    }

    type Registry<T> = TokenRegistry<Opaque, T>;

    /// Counts its own drops into a counter that lives outside it, so the count can be read while
    /// -- and after -- the probe itself is gone.
    struct Probe {
        drops: Arc<AtomicUsize>,
    }

    impl Probe {
        fn new() -> (Arc<Probe>, Arc<AtomicUsize>) {
            let drops = Arc::new(AtomicUsize::new(0));
            (Arc::new(Probe { drops: Arc::clone(&drops) }), drops)
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) { self.drops.fetch_add(1, Ordering::SeqCst); }
    }

    #[test]
    fn when_a_token_is_issued_should_resolve_to_the_same_value_until_it_is_revoked() {
        // setup
        let registry = Registry::<u32>::new();
        let value = Arc::new(7u32);

        // act
        let token = registry.issue(Arc::clone(&value));
        let while_live = registry.resolve(token);
        let revoked = registry.revoke(token);
        let after_revoke = registry.resolve(token);

        // assert
        assert!(while_live.is_some_and(|resolved| Arc::ptr_eq(&resolved, &value)));
        assert!(revoked.is_some());
        assert!(after_revoke.is_none());
        assert!(registry.is_empty());
    }

    #[test]
    fn when_a_token_was_never_issued_should_refuse_it() {
        // setup
        let registry = Registry::<u32>::new();
        let ours = registry.issue(Arc::new(1));
        let forged: *mut Opaque = ptr::without_provenance_mut(9999);

        // act
        let resolved = registry.resolve(forged);
        let revoked = registry.revoke(forged);

        // assert
        assert!(resolved.is_none());
        assert!(revoked.is_none(), "revoking a token we never issued must not succeed");
        assert!(registry.resolve(ours).is_some(), "refusing a forgery must not disturb the others");
    }

    #[test]
    fn when_a_token_is_revoked_twice_should_refuse_the_second() {
        // setup
        let registry = Registry::<u32>::new();
        let token = registry.issue(Arc::new(7));

        // act
        let first = registry.revoke(token);
        let second = registry.revoke(token);

        // assert
        assert_eq!(first, Some(0));
        assert_eq!(second, None, "a double destroy must be refused");
    }

    #[test]
    fn when_given_null_should_refuse_it() {
        // setup
        let registry = Registry::<u32>::new();
        registry.issue(Arc::new(7));

        // act
        let resolved = registry.resolve(ptr::null());
        let revoked = registry.revoke(ptr::null());

        // assert
        assert!(resolved.is_none());
        assert!(revoked.is_none());
    }

    #[test]
    fn when_values_are_issued_should_never_issue_the_same_token_twice() {
        // setup
        let registry = Registry::<u32>::new();
        let first = registry.issue(Arc::new(7));
        let equal_value = registry.issue(Arc::new(7));
        registry.revoke(first);

        // act
        let after_revoke = registry.issue(Arc::new(7));

        // assert
        assert!(!first.is_null() && !equal_value.is_null() && !after_revoke.is_null());
        assert_ne!(first, equal_value);
        assert_ne!(after_revoke, first, "a revoked token must stay dead, not alias a newer value");
        assert_ne!(after_revoke, equal_value);
    }

    #[test]
    fn when_revoked_with_no_call_holding_it_should_reclaim_the_value_and_report_zero() {
        // setup
        let registry = Registry::<Probe>::new();
        let (probe, drops) = Probe::new();
        let token = registry.issue(probe);

        // act
        let revoked = registry.revoke(token);

        // assert
        assert_eq!(revoked, Some(0));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn when_revoked_while_a_call_holds_it_should_reclaim_the_value_only_when_that_call_drops_it() {
        // setup
        let registry = Registry::<Probe>::new();
        let (probe, drops) = Probe::new();
        let token = registry.issue(probe);
        let in_flight = registry.resolve(token).expect("a live token");

        // act
        let revoked = registry.revoke(token);
        let drops_while_held = drops.load(Ordering::SeqCst);
        drop(in_flight);

        // assert
        assert_eq!(revoked, Some(1), "one call still held a reference");
        assert_eq!(drops_while_held, 0, "the value must outlive the call holding it");
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn when_cleared_should_reclaim_every_value_and_refuse_every_token() {
        // setup
        let registry = Registry::<Probe>::new();
        let ((a, a_drops), (b, b_drops)) = (Probe::new(), Probe::new());
        let (a_token, b_token) = (registry.issue(a), registry.issue(b));

        // act
        registry.clear();

        // assert
        assert!(registry.is_empty());
        assert!(registry.resolve(a_token).is_none() && registry.resolve(b_token).is_none());
        assert_eq!((a_drops.load(Ordering::SeqCst), b_drops.load(Ordering::SeqCst)), (1, 1));
    }

    #[test]
    fn when_the_value_is_send_and_sync_should_be_send_and_sync() {
        // setup
        fn assert_send_sync<S: Send + Sync>() {}

        // act, assert: `Opaque` holds nothing; only `Arc<T>` decides, and it is shared across threads
        assert_send_sync::<Registry<Probe>>();
    }

    /// Calls resolving a value while another thread revokes it, over many rounds: the value must
    /// never be reclaimed while any call holds it, and must be reclaimed exactly once.
    ///
    /// `TokenRegistry` has no `unsafe`, so the borrow checker already rules this out. The test pins
    /// the guarantee down -- it is the one the `is_checked_out`-then-`increment_strong_count`
    /// pattern this type replaces failed to give (artemis defect #3) -- and keeps it if that ever
    /// changes.
    #[test]
    fn when_revoked_while_other_threads_resolve_should_never_reclaim_a_value_still_held() {
        // setup
        const ROUNDS: usize = 1000;
        const READERS: usize = 4;
        let registry = Registry::<Probe>::new();
        let resolved_in_flight = AtomicUsize::new(0);

        for round in 0..ROUNDS {
            let (probe, drops) = Probe::new();
            let token = registry.issue(probe).addr(); // a raw pointer is not `Send`; its number is
            let start = Barrier::new(READERS + 1);

            // act
            let revoked = thread::scope(|scope| {
                for _ in 0..READERS {
                    scope.spawn(|| {
                        start.wait();
                        while let Some(held) = registry.resolve(ptr::without_provenance(token)) {
                            assert_eq!(drops.load(Ordering::SeqCst), 0, "round {round}: reclaimed while held");
                            resolved_in_flight.fetch_add(1, Ordering::Relaxed);
                            drop(held);
                        }
                    });
                }
                let revoker = scope.spawn(|| {
                    start.wait();
                    registry.revoke(ptr::without_provenance(token))
                });
                revoker.join().expect("the revoking thread panicked")
            });

            // assert
            assert!(revoked.is_some(), "round {round}: the only revoke must succeed");
            assert_eq!(drops.load(Ordering::SeqCst), 1, "round {round}: reclaimed exactly once");
        }
        assert!(registry.is_empty());
        assert!(
            resolved_in_flight.load(Ordering::Relaxed) > 0,
            "no reader ever resolved the value before its revoke, so the race was never exercised",
        );
    }
}
