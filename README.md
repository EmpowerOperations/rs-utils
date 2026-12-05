# empowerops-rs-utils

A common set of tools for building APIs and ABIs on EmpowerOps' Rust libraries: reporting
tables, delimited numeric tables, and machinery for exposing Rust state through a C ABI.

```toml
[dependencies]
empowerops-rs-utils = "0.2"
```

Requires Rust 1.89 or later. The only dependency is `csv`.

## Contents

| module | what |
|---|---|
| [`report`](#report) | Semicolon-CSV tables: fixed-width, Excel-friendly, upsert or append. |
| [`table`](#table) | Delimited tables of numbers, read in any locale and written so they read back exactly. |
| [`ffi`](#ffi) | Handles, thread affinity and opaque tokens for state behind a C boundary. |
| [`name_of!`](#name_of) | The final identifier of a path, checked by the compiler. |

The crate resolves nothing on the caller's behalf: no derived paths, no conventions about where
output belongs. Functions that touch the filesystem take the `&Path` to act on; everything else
reads from an `impl Read` or writes to an `impl Write`.

## `report`

Semicolon-separated CSV with a `sep=;` line and a UTF-8 BOM, so Excel opens it without an import
dialog, and fixed-width padded columns, so it reads in a terminal. One row per record, so it stays
greppable and diffable.

```rust
use empowerops_rs_utils::report::{self, NameWidthPair, RowMap, format_float};

const COLUMNS: &[NameWidthPair] = &[("version", 24), ("mean", 12), ("run-count", 10)];

let row: RowMap = [
    ("version", env!("CARGO_PKG_VERSION").to_string()),
    ("mean", format_float(mean)),
    ("run-count", n.to_string()),
].into_iter().collect();

// Show the previous row beside this one before writing it.
report::print_comparison(&mut io::stderr(), &path, COLUMNS, &row)?;

// Curated: one block of rows per key. Re-running a key replaces its block.
report::upsert_rows(&path, COLUMNS, "version", env!("CARGO_PKG_VERSION"), &[row.clone()])?;

// Audit: complete history, including superseded runs.
report::append_row(&audit_path, COLUMNS, &row)?;
```

- Rows are keyed by column **name**, so a missing value yields an empty cell rather than shifting
  every column after it.
- `upsert_rows` replaces the trailing **block** of rows sharing the key, not just the last row.
- `remove_rows`, `read_last_row` and `print_table` round out the file operations; the
  reconciliation behind them (`upsert_lines`, `remove_lines`) is exposed as pure functions over
  `&[String]`.
- `format_float` formats a value with precision bucketed by magnitude.

## `table`

A header row of names, then rows of numbers, separated by commas, semicolons, tabs or whitespace.

```rust
use empowerops_rs_utils::table::{self, Delimiter};

let table = table::read_table(File::open(&path)?, Delimiter::from_extension(&path))?;
let x = table.column("x").expect("no column named x");

table::write_table(File::create(&out)?, Delimiter::Comma, &["x", "y"], &rows)?;
```

- **Reading** guesses the delimiter (`Delimiter::sniff`) when none is given, and detects an
  optional header. A semicolon- or tab-separated cell may use a decimal comma, so a sheet exported
  in a `1,5` locale reads as numbers.
- **Writing** always uses a decimal point and the shortest text that parses back to the same
  `f64`, so a table read back is bit for bit what was written.

## `ffi`

Building blocks for per-context state behind a C ABI. Each solves one problem; a library composes
them.

- **`HandleStore`** maps integer handles a C caller holds to owned Rust values. `Handle<T>` is a
  tagged `u64` that stays `Copy` and `Send` whatever `T` is. `SendHandleStore` is the same for
  `Send` values only, and is itself `Send`.
- **`AbiThreadMarshaller<T>`** keeps a `T` on one thread, however the C caller threads its calls.
  `ThreadStrategy::Direct` checks on every call that it comes from the creating thread;
  `ThreadStrategy::Marshalled` pins `T` to a worker of a process-wide pool, which builds it, runs
  every call on it and drops it. `T` is built on its owning thread, so it need not be `Send`.
- **`SharedSequential<T: Send>`** is a mutex for state that is `Send`: any thread may call it, one
  call at a time. The compiler checks the `Send` bound where the state is wrapped.
- **`TokenRegistry<Token, T>`** owns `Arc<T>`s handed across the ABI as opaque `*mut Token`s,
  so a token the caller passes back resolves to a live value, or to `None`, without its pointer
  ever being dereferenced.

A typical context holds a `HandleStore` in a struct owned by an `AbiThreadMarshaller`, or, when
everything in it is `Send`, a `SendHandleStore` owned by a `SharedSequential`:

```rust
use empowerops_rs_utils::ffi::{AbiThreadMarshaller, Handle, HandleStore, ThreadStrategy};

struct State { handles: HandleStore }

let context = AbiThreadMarshaller::new(ThreadStrategy::Marshalled, || State {
    handles: HandleStore::new(),
});

// Hand the C caller a raw u64...
let raw = context.marshal_execution(|state| state.handles.insert(Model::new()).into_raw())?;

// ...and turn it back into the value when the caller passes it in again.
let name = context.marshal_execution(move |state| {
    state.handles.get(Handle::<Model>::from_raw(raw)).map(|model| model.name.clone())
})?;
```

The marshalled pool has one worker per CPU, or as many as the
`EMPOWEROPS_RS_UTILS_THREAD_POOL_SIZE` environment variable says; it is the only environment
variable the crate reads. Contexts sharing a worker take turns, so a marshalled closure must not
wait on another marshalled call: doing so from inside one panics.

## `name_of!`

```rust
let name: &'static str = empowerops_rs_utils::name_of!(crate::bench::solve_dense);
assert_eq!(name, "solve_dense");
```

The path must resolve, so renaming the function can't leave a stale string behind.

## Building

```bash
cargo test
```

## License

Apache-2.0; see `LICENSE`.
