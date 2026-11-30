//! Owned Rust values behind plain integer handles, for a C caller to hold.
//!
//! Pure data: nothing here knows about threads. A [`HandleStore`] may hold anything `'static`,
//! including `!Send` values, which is why it is normally kept inside an
//! [`AbiThreadMarshaller`](super::AbiThreadMarshaller) rather than touched directly. A
//! [`SendHandleStore`] holds only `Send` values and so is `Send` itself, for state kept in a
//! [`SharedSequential`](super::SharedSequential).

use std::any::Any;
use std::collections::HashMap;
use std::marker::PhantomData;

/// A typed handle into a [`HandleStore`] -- pairs a plain `u64` id with a compile-time tag of
/// what type it's supposed to point at. The tag is `fn() -> T`, not `T` directly, so the handle
/// stays unconditionally `Copy`/`Send`/`Sync` regardless of `T` (e.g. a consuming crate's
/// `Handle<SomeSessionType>` must stay `Copy` even when `SomeSessionType` itself is `!Send`, as
/// rogare's own `OngoingTrainingSession` is) -- the handle is just a tagged `u64`, never the
/// value itself.
pub struct Handle<T> {
    id: u64,
    _marker: PhantomData<fn() -> T>,
}

// Manual impls, not `#[derive(..)]`: deriving Clone/Copy/Eq/Hash on a struct
// with a `PhantomData<T>` field adds a `T: Clone`/`T: Copy`/etc bound by
// default, which is exactly what the `fn() -> T` trick above is meant to avoid.
impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self { *self }
}
impl<T> Copy for Handle<T> {}
impl<T> PartialEq for Handle<T> {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl<T> Eq for Handle<T> {}
impl<T> std::hash::Hash for Handle<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.id.hash(state) }
}
impl<T> std::fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Handle<{}>({})", std::any::type_name::<T>(), self.id)
    }
}

impl<T> Handle<T> {
    /// Reconstructs a handle from a raw id -- the only way one of these crosses
    /// the C ABI is as a plain `u64`-newtype handle (e.g.
    /// `EmpowerOpsRogareModelHandle`); this is the trusted-but-verified seam
    /// where a misbehaving caller could hand back the wrong kind of id. See
    /// [`HandleStore::get`]'s downcast check for the runtime guard.
    pub fn from_raw(id: u64) -> Self {
        Self { id, _marker: PhantomData }
    }

    pub fn into_raw(self) -> u64 {
        self.id
    }
}

/// Values of any `'static` type behind handles. Not `Send`, since it may hold `!Send` values.
pub type HandleStore = HandleStoreOf<dyn Any>;

/// Values of any `'static + Send` type behind handles, and so `Send` itself. Inserting a `!Send`
/// value does not compile:
///
/// ```compile_fail
/// use std::rc::Rc;
/// use empowerops_rs_utils::ffi::SendHandleStore;
///
/// SendHandleStore::new().insert(Rc::new(1));
/// ```
///
/// while the same value counted atomically does:
///
/// ```
/// use std::sync::Arc;
/// use empowerops_rs_utils::ffi::SendHandleStore;
///
/// SendHandleStore::new().insert(Arc::new(1));
/// ```
pub type SendHandleStore = HandleStoreOf<dyn Any + Send>;

/// The store behind [`HandleStore`] and [`SendHandleStore`], generic over how its values are
/// erased: `V` is `dyn Any` or `dyn Any + Send`, and the store is `Send` exactly when `V` is. Name
/// it through those two aliases; it is generic only so the two share one implementation.
pub struct HandleStoreOf<V: ?Sized + Erased> {
    next_id: u64,
    values: HashMap<u64, Entry<V>>,
}

/// A stored value, with the `type_name` it was inserted as: `dyn Any` can say whether it is a `T`
/// but not what it is instead, and a [`WrongKind`] names both.
struct Entry<V: ?Sized> {
    value: Box<V>,
    type_name: &'static str,
}

/// The erased types a store may hold its values as: `dyn Any` and `dyn Any + Send`. Sealed, so
/// that list is the whole of it.
pub trait Erased: sealed::Sealed + 'static {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn into_any(self: Box<Self>) -> Box<dyn Any>;
}

/// How a value of type `Self` is boxed as a `V`: any `'static` type as `dyn Any`, a `Send` one
/// also as `dyn Any + Send`. A store's `insert` requires it, so a `!Send` value cannot go into a
/// `SendHandleStore`.
pub trait Erase<V: ?Sized>: Any {
    fn erase(self) -> Box<V>;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for dyn std::any::Any {}
    impl Sealed for dyn std::any::Any + Send {}
}

impl Erased for dyn Any {
    fn as_any(&self) -> &dyn Any { self }
    fn as_any_mut(&mut self) -> &mut dyn Any { self }
    fn into_any(self: Box<Self>) -> Box<dyn Any> { self }
}

impl Erased for dyn Any + Send {
    fn as_any(&self) -> &dyn Any { self }
    fn as_any_mut(&mut self) -> &mut dyn Any { self }
    fn into_any(self: Box<Self>) -> Box<dyn Any> { self }
}

impl<T: Any> Erase<dyn Any> for T {
    fn erase(self) -> Box<dyn Any> { Box::new(self) }
}

impl<T: Any + Send> Erase<dyn Any + Send> for T {
    fn erase(self) -> Box<dyn Any + Send> { Box::new(self) }
}

impl<V: ?Sized + Erased> Default for HandleStoreOf<V> {
    fn default() -> Self { Self::new() }
}

impl<V: ?Sized + Erased> HandleStoreOf<V> {
    pub fn new() -> Self {
        Self {
            next_id: 1, // id 0 is reserved as empty
            values: HashMap::new(),
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Stores `value` under a freshly allocated id and returns a typed handle
    /// to retrieve it later via `get`/`get_mut`/`take`.
    pub fn insert<T: Erase<V>>(&mut self, value: T) -> Handle<T> {
        let id = self.next_id();
        let entry = Entry { value: value.erase(), type_name: std::any::type_name::<T>() };
        let prev = self.values.insert(id, entry);
        assert!(prev.is_none(), "duplicate id {id}? next_id allocation bug");
        Handle::from_raw(id)
    }

    /// `None` if `handle`'s id isn't currently tracked (id `0`, never issued,
    /// or already `take`n).
    ///
    /// # Panics
    /// Panics if `handle`'s id is tracked but doesn't hold a `T` -- this can
    /// only happen if a raw handle from a different resource kind (e.g. a
    /// string handle) was reconstructed against the wrong `T` and passed
    /// here; static typing catches every other case.
    pub fn get<T: Any>(&self, handle: Handle<T>) -> Option<&T> {
        if handle.id == 0 {
            return None;
        }
        let entry = self.values.get(&handle.id)?;
        Some(entry.value.as_any().downcast_ref::<T>().unwrap_or_else(|| wrong_type_panic::<T>(handle.id, entry.type_name)))
    }

    /// `get`, but a handle of the wrong kind is an `Err` rather than a panic.
    ///
    /// For a C boundary: there a handle arrives as a bare `u64`, so a caller swapping one kind for
    /// another is reachable from ordinary (if mistaken) C code, and should come back as a status,
    /// not abort the host process. `Ok(None)` is what `get`'s `None` is: id `0`, never issued, or
    /// already `take`n.
    ///
    /// # Errors
    /// [`WrongKind`] if `handle`'s id is tracked but holds something other than a `T`.
    pub fn try_get<T: Any>(&self, handle: Handle<T>) -> Result<Option<&T>, WrongKind> {
        if handle.id == 0 {
            return Ok(None);
        }
        let Some(entry) = self.values.get(&handle.id) else { return Ok(None) };
        entry.value.as_any().downcast_ref::<T>().map(Some).ok_or(WrongKind {
            id: handle.id,
            expected: std::any::type_name::<T>(),
            found: entry.type_name,
        })
    }

    /// Mutable counterpart to `get`; same `None`/panic semantics.
    pub fn get_mut<T: Any>(&mut self, handle: Handle<T>) -> Option<&mut T> {
        if handle.id == 0 {
            return None;
        }
        let entry = self.values.get_mut(&handle.id)?;
        let found = entry.type_name;
        Some(entry.value.as_any_mut().downcast_mut::<T>().unwrap_or_else(|| wrong_type_panic::<T>(handle.id, found)))
    }

    /// Mutable counterpart to `try_get`: a handle of the wrong kind is an `Err` rather than
    /// `get_mut`'s panic. `Ok(None)` for id `0`, never issued, or already `take`n.
    ///
    /// # Errors
    /// [`WrongKind`] if `handle`'s id is tracked but holds something other than a `T`.
    pub fn try_get_mut<T: Any>(&mut self, handle: Handle<T>) -> Result<Option<&mut T>, WrongKind> {
        if handle.id == 0 {
            return Ok(None);
        }
        let Some(entry) = self.values.get_mut(&handle.id) else { return Ok(None) };
        let found = entry.type_name;
        entry.value.as_any_mut().downcast_mut::<T>().map(Some).ok_or(WrongKind {
            id: handle.id,
            expected: std::any::type_name::<T>(),
            found,
        })
    }

    /// Removes and returns the value under `handle`, releasing its slot.
    /// `None` if `handle`'s id isn't currently tracked. Same panic semantics as
    /// `get` on a type mismatch -- and the type is checked *before* anything is
    /// removed, so a mismatched handle leaves the value it hit in place.
    pub fn take<T: Any>(&mut self, handle: Handle<T>) -> Option<T> {
        if handle.id == 0 {
            return None;
        }
        let entry = self.values.get(&handle.id)?;
        if !entry.value.as_any().is::<T>() {
            wrong_type_panic::<T>(handle.id, entry.type_name);
        }
        let entry = self.values.remove(&handle.id)?;
        Some(*entry.value.into_any().downcast::<T>().unwrap_or_else(|_| {
            unreachable!("id {} held a {} a moment ago", handle.id, std::any::type_name::<T>())
        }))
    }

    /// `take`, but a handle of the wrong kind is an `Err` rather than a panic. As with `take`, the
    /// type is checked before anything is removed, so a mismatched handle leaves the value it hit
    /// in place. `Ok(None)` for id `0`, never issued, or already `take`n.
    ///
    /// # Errors
    /// [`WrongKind`] if `handle`'s id is tracked but holds something other than a `T`.
    pub fn try_take<T: Any>(&mut self, handle: Handle<T>) -> Result<Option<T>, WrongKind> {
        if handle.id == 0 {
            return Ok(None);
        }
        let Some(entry) = self.values.get(&handle.id) else { return Ok(None) };
        if !entry.value.as_any().is::<T>() {
            return Err(WrongKind { id: handle.id, expected: std::any::type_name::<T>(), found: entry.type_name });
        }
        let entry = self.values.remove(&handle.id).expect("id was tracked a moment ago");
        Ok(Some(*entry.value.into_any().downcast::<T>().unwrap_or_else(|_| {
            unreachable!("id {} held a {} a moment ago", handle.id, std::any::type_name::<T>())
        })))
    }
}

/// A handle whose id is tracked but holds a value of another type: a raw id minted for one
/// resource kind, handed back as another. [`HandleStore::try_get`], [`HandleStore::try_get_mut`]
/// and [`HandleStore::try_take`] return this where [`HandleStore::get`], [`HandleStore::get_mut`]
/// and [`HandleStore::take`] panic.
///
/// Non-exhaustive, so it may name more about the mismatch later without breaking callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WrongKind {
    pub id: u64,
    /// `std::any::type_name` of the type the handle claimed; for messages, not for matching.
    pub expected: &'static str,
    /// `std::any::type_name` of the type the id actually holds; for messages, not for matching.
    pub found: &'static str,
}

impl std::fmt::Display for WrongKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "id {} holds a {}, not a {} -- it was issued for a different kind of value",
            self.id, self.found, self.expected,
        )
    }
}

impl std::error::Error for WrongKind {}

fn wrong_type_panic<T>(id: u64, found: &str) -> ! {
    panic!(
        "HandleStore: id {id} is registered but does not hold a {} value (it holds a {found}) \
         -- likely an id/handle from a different resource kind was passed here",
        std::any::type_name::<T>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_values_are_inserted_should_round_trip_through_get_get_mut_and_take() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);

        // act
        let first = store.get(handle).copied();
        *store.get_mut(handle).unwrap() += 1;
        let taken = store.take(handle);
        let after_take = store.get(handle).copied();

        // assert
        assert_eq!(first, Some(42));
        assert_eq!(taken, Some(43));
        assert_eq!(after_take, None);
    }

    #[test]
    fn when_given_id_zero_or_an_unknown_id_should_return_none() {
        // setup
        let mut store = HandleStore::new();
        let _ = store.insert(1u32); // just to move next_id off zero

        // act
        let dead = [Handle::<u32>::from_raw(0), Handle::<u32>::from_raw(999)].map(|handle| {
            (store.get(handle).copied(), store.get_mut(handle).map(|value| *value), store.take(handle))
        });

        // assert
        assert_eq!(dead, [(None, None, None), (None, None, None)]);
    }

    /// Fails to compile, rather than fails, if `Handle<T>` ever stops being a plain tagged `u64`
    /// whatever `T` is: `Rc` is neither `Copy`, `Send`, `Sync`, `Eq` nor `Hash`.
    const _: () = {
        const fn plain_data<T: Copy + Send + Sync + Eq + std::hash::Hash + std::fmt::Debug>() {}
        plain_data::<Handle<std::rc::Rc<()>>>();
    };

    #[test]
    fn when_two_handles_share_an_id_should_be_equal_hash_alike_and_debug_print_their_type() {
        // setup
        let first = Handle::<u32>::from_raw(7);
        let second = Handle::<u32>::from_raw(7);
        let other = Handle::<u32>::from_raw(8);

        // act
        let distinct: std::collections::HashSet<Handle<u32>> = [first, second, other].into_iter().collect();
        let printed = format!("{first:?}");

        // assert
        assert_eq!(first, second);
        assert_ne!(first, other);
        assert_eq!(distinct.len(), 2, "equal handles must hash alike");
        assert_eq!(printed, "Handle<u32>(7)");
    }

    #[test]
    fn when_try_get_is_given_a_handle_of_its_own_type_should_return_the_value() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);

        // act
        let found = store.try_get(handle).map(|value| value.copied());

        // assert
        assert_eq!(found, Ok(Some(42)));
    }

    #[test]
    fn when_try_get_is_given_id_zero_or_an_unknown_id_should_return_ok_none() {
        // setup
        let mut store = HandleStore::new();
        let _ = store.insert(1u32); // just to move next_id off zero

        // act
        let zero = store.try_get(Handle::<u32>::from_raw(0)).map(|value| value.copied());
        let unknown = store.try_get(Handle::<u32>::from_raw(999)).map(|value| value.copied());

        // assert
        assert_eq!(zero, Ok(None));
        assert_eq!(unknown, Ok(None));
    }

    #[test]
    fn when_try_get_is_given_a_handle_of_the_wrong_type_should_return_wrong_kind() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        let found = store.try_get(mismatched);

        // assert
        assert_eq!(
            found,
            Err(WrongKind {
                id: handle.into_raw(),
                expected: std::any::type_name::<String>(),
                found: std::any::type_name::<u32>(),
            })
        );
        // A refused lookup changes nothing: the value is still there under its own type.
        assert_eq!(store.get(handle).copied(), Some(42));
    }

    #[test]
    fn when_try_get_mut_is_given_a_handle_of_its_own_type_should_allow_mutating_the_value() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);

        // act
        *store.try_get_mut(handle).expect("a handle of its own type").expect("a live handle") += 1;

        // assert
        assert_eq!(store.get(handle).copied(), Some(43));
    }

    #[test]
    fn when_try_get_mut_is_given_id_zero_or_an_unknown_id_should_return_ok_none() {
        // setup
        let mut store = HandleStore::new();
        let _ = store.insert(1u32); // just to move next_id off zero

        // act
        let zero = store.try_get_mut(Handle::<u32>::from_raw(0)).map(|value| value.copied());
        let unknown = store.try_get_mut(Handle::<u32>::from_raw(999)).map(|value| value.copied());

        // assert
        assert_eq!(zero, Ok(None));
        assert_eq!(unknown, Ok(None));
    }

    #[test]
    fn when_try_get_mut_is_given_a_handle_of_the_wrong_type_should_return_wrong_kind_and_leave_the_value() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        let found = store.try_get_mut(mismatched).map(|value| value.cloned());

        // assert
        assert_eq!(
            found,
            Err(WrongKind {
                id: handle.into_raw(),
                expected: std::any::type_name::<String>(),
                found: std::any::type_name::<u32>(),
            })
        );
        assert_eq!(store.get(handle).copied(), Some(42), "the value it hit must survive");
    }

    #[test]
    fn when_wrong_kind_is_displayed_should_name_both_the_expected_and_the_found_type() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());
        let error = store.try_get(mismatched).expect_err("a handle of another kind");

        // act
        let message = error.to_string();

        // assert
        assert_eq!(
            message,
            format!(
                "id {} holds a u32, not a {} -- it was issued for a different kind of value",
                handle.into_raw(),
                std::any::type_name::<String>(),
            )
        );
    }

    #[test]
    #[should_panic(expected = "(it holds a u32)")]
    fn when_get_is_given_a_handle_of_the_wrong_type_should_panic() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        store.get(mismatched);
    }

    #[test]
    fn when_take_is_given_a_handle_of_the_wrong_type_should_panic_and_leave_the_value_in_place() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.take(mismatched);
        })).is_err();

        // assert
        assert!(panicked, "a mismatched take must still panic");
        assert_eq!(store.get(handle).copied(), Some(42), "the value it hit must survive");
    }

    #[test]
    fn when_try_take_is_given_a_handle_of_its_own_type_should_return_the_value_and_release_it() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);

        // act
        let taken = store.try_take(handle);

        // assert
        assert_eq!(taken, Ok(Some(42)));
        assert_eq!(store.get(handle).copied(), None, "a taken handle must be dead");
    }

    #[test]
    fn when_try_take_is_given_id_zero_or_an_unknown_id_should_return_ok_none() {
        // setup
        let mut store = HandleStore::new();
        let _ = store.insert(1u32); // just to move next_id off zero

        // act
        let zero = store.try_take(Handle::<u32>::from_raw(0));
        let unknown = store.try_take(Handle::<u32>::from_raw(999));

        // assert
        assert_eq!(zero, Ok(None));
        assert_eq!(unknown, Ok(None));
    }

    #[test]
    fn when_try_take_is_given_a_handle_of_the_wrong_type_should_return_wrong_kind_and_leave_the_value() {
        // setup
        let mut store = HandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        let taken = store.try_take(mismatched);

        // assert
        assert_eq!(
            taken,
            Err(WrongKind {
                id: handle.into_raw(),
                expected: std::any::type_name::<String>(),
                found: std::any::type_name::<u32>(),
            })
        );
        assert_eq!(store.get(handle).copied(), Some(42), "the value it hit must survive");
    }

    #[test]
    fn when_a_send_store_try_take_is_given_a_handle_of_its_own_type_should_return_the_value() {
        // setup
        let mut store = SendHandleStore::new();
        let handle = store.insert(String::from("kept"));

        // act
        let taken = store.try_take(handle);

        // assert
        assert_eq!(taken, Ok(Some(String::from("kept"))));
    }

    /// Fails to compile, rather than fails, if a `SendHandleStore` is ever not `Send`.
    const _: () = {
        const fn send<T: Send>() {}
        send::<SendHandleStore>();
    };

    #[test]
    fn when_a_send_store_is_used_should_round_trip_through_get_get_mut_and_take() {
        // setup
        let mut store = SendHandleStore::new();
        let handle = store.insert(42u32);

        // act
        let first = store.get(handle).copied();
        *store.get_mut(handle).unwrap() += 1;
        let taken = store.take(handle);
        let after_take = store.get(handle).copied();

        // assert
        assert_eq!(first, Some(42));
        assert_eq!(taken, Some(43));
        assert_eq!(after_take, None);
    }

    #[test]
    fn when_a_send_store_is_given_a_handle_of_the_wrong_type_should_return_wrong_kind() {
        // setup
        let mut store = SendHandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        let found = store.try_get(mismatched);

        // assert
        assert_eq!(
            found,
            Err(WrongKind {
                id: handle.into_raw(),
                expected: std::any::type_name::<String>(),
                found: std::any::type_name::<u32>(),
            })
        );
    }

    #[test]
    fn when_a_send_store_try_get_mut_is_given_a_handle_of_the_wrong_type_should_return_wrong_kind() {
        // setup
        let mut store = SendHandleStore::new();
        let handle = store.insert(42u32);
        let mismatched: Handle<String> = Handle::from_raw(handle.into_raw());

        // act
        let found = store.try_get_mut(mismatched).map(|value| value.cloned());

        // assert
        assert_eq!(
            found,
            Err(WrongKind {
                id: handle.into_raw(),
                expected: std::any::type_name::<String>(),
                found: std::any::type_name::<u32>(),
            })
        );
    }

    #[test]
    fn when_a_send_store_moves_to_another_thread_should_serve_its_values_there() {
        // setup
        let mut store = SendHandleStore::new();
        let handle = store.insert(String::from("kept"));

        // act
        let found = std::thread::spawn(move || store.get(handle).cloned())
            .join()
            .expect("the receiving thread itself must not panic");

        // assert
        assert_eq!(found.as_deref(), Some("kept"));
    }
}
