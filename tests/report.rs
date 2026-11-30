//! `report`'s file operations, through its public API, against real files: each test gets a
//! directory of its own under cargo's per-target scratch directory, removed when it finishes.

use std::fs;
use std::path::{Path, PathBuf};

use empowerops_rs_utils::report::{
    NameWidthPair, RowMap, append_row, print_comparison, read_last_row, remove_rows, upsert_rows,
};

const COLS: &[NameWidthPair] = &[("version", 8), ("value", 8)];

/// What `report` writes ahead of the header of a file it creates: a UTF-8 BOM and `sep=;`.
const PREAMBLE: &str = "\u{feff}sep=;\n";
const HEADER: &str = "version ;value   ;\n";

fn row(version: &str, value: &str) -> RowMap {
    RowMap::from([("version", version.to_string()), ("value", value.to_string())])
}

/// A directory for one test, emptied on creation and removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("report").join(test);
        let _ = fs::remove_dir_all(&dir); // left over from an earlier run that was killed
        fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn contents(path: &Path) -> String {
    fs::read_to_string(path).expect("the file must exist and be UTF-8")
}

// ── append_row ──────────────────────────────────────────────────────────────────────────────

#[test]
fn when_appending_to_a_missing_file_should_create_it_with_preamble_header_and_the_row() {
    // setup
    let scratch = Scratch::new("append_missing");
    let path = scratch.file("ledger.csv");

    // act
    append_row(&path, COLS, &row("0.1.0", "aaa")).unwrap();

    // assert
    assert_eq!(contents(&path), format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n"));
}

#[test]
fn when_appending_to_a_file_ending_in_a_newline_should_add_the_row_after_it() {
    // setup
    let scratch = Scratch::new("append_newline");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n")).unwrap();

    // act
    append_row(&path, COLS, &row("0.2.0", "bbb")).unwrap();

    // assert
    assert_eq!(contents(&path), format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;bbb     ;\n"));
}

/// Hand-curated ledgers were saved without a trailing newline, and appending blind welded the new
/// row onto the last one.
#[test]
fn when_appending_to_a_file_without_a_trailing_newline_should_start_a_new_line_first() {
    // setup
    let scratch = Scratch::new("append_no_newline");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;")).unwrap();

    // act
    append_row(&path, COLS, &row("0.2.0", "bbb")).unwrap();

    // assert
    assert_eq!(contents(&path), format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;bbb     ;\n"));
}

#[test]
fn when_appending_to_an_empty_file_should_add_the_row_without_a_blank_line() {
    // setup
    let scratch = Scratch::new("append_empty");
    let path = scratch.file("ledger.csv");
    fs::write(&path, "").unwrap();

    // act
    append_row(&path, COLS, &row("0.1.0", "aaa")).unwrap();

    // assert
    assert_eq!(contents(&path), "0.1.0   ;aaa     ;\n");
}

// ── upsert_rows ─────────────────────────────────────────────────────────────────────────────

#[test]
fn when_upserting_into_a_missing_file_should_create_its_directories_and_write_the_rows() {
    // setup
    let scratch = Scratch::new("upsert_missing");
    let path = scratch.file("nested/deeper/ledger.csv");

    // act
    upsert_rows(&path, COLS, "version", "0.1.0", &[row("0.1.0", "a0"), row("0.1.0", "a1")]).unwrap();

    // assert
    assert_eq!(contents(&path), format!("{PREAMBLE}{HEADER}0.1.0   ;a0      ;\n0.1.0   ;a1      ;\n"));
}

#[test]
fn when_upserting_a_key_already_on_disk_should_replace_its_rows_and_keep_the_rest() {
    // setup
    let scratch = Scratch::new("upsert_existing");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;bbb     ;\n")).unwrap();

    // act
    upsert_rows(&path, COLS, "version", "0.2.0", &[row("0.2.0", "ccc")]).unwrap();

    // assert
    assert_eq!(contents(&path), format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;ccc     ;\n"));
}

// ── remove_rows ─────────────────────────────────────────────────────────────────────────────

#[test]
fn when_removing_rows_should_drop_every_row_of_those_keys_and_keep_the_rest() {
    // setup
    let scratch = Scratch::new("remove_some");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;bbb     ;\n0.2.0   ;ccc     ;\n")).unwrap();

    // act
    remove_rows(&path, "version", &["0.2.0".to_string()]).unwrap();

    // assert
    assert_eq!(contents(&path), format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n"));
}

/// The file lacks a trailing newline, so a rewrite would show: every rewritten line gets one.
#[test]
fn when_removing_keys_the_file_does_not_hold_should_leave_it_untouched() {
    // setup
    let scratch = Scratch::new("remove_none");
    let path = scratch.file("ledger.csv");
    let original = format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;");
    fs::write(&path, &original).unwrap();

    // act
    remove_rows(&path, "version", &["9.9.9".to_string()]).unwrap();

    // assert
    assert_eq!(contents(&path), original);
}

#[test]
fn when_removing_rows_from_a_missing_file_should_succeed_without_creating_it() {
    // setup
    let scratch = Scratch::new("remove_missing");
    let path = scratch.file("ledger.csv");

    // act
    let result = remove_rows(&path, "version", &["0.1.0".to_string()]);

    // assert
    assert!(result.is_ok(), "{result:?}");
    assert!(!path.exists(), "removing from nothing must not create a file");
}

// ── read_last_row ───────────────────────────────────────────────────────────────────────────

#[test]
fn when_reading_the_last_row_of_a_missing_file_should_return_none() {
    // setup
    let scratch = Scratch::new("last_missing");

    // act
    let last = read_last_row(&scratch.file("ledger.csv"), COLS).unwrap();

    // assert
    assert_eq!(last, None);
}

#[test]
fn when_reading_the_last_row_of_a_header_only_file_should_return_none() {
    // setup
    let scratch = Scratch::new("last_header_only");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}")).unwrap();

    // act
    let last = read_last_row(&path, COLS).unwrap();

    // assert
    assert_eq!(last, None);
}

#[test]
fn when_reading_the_last_row_should_return_the_final_data_row_parsed() {
    // setup
    let scratch = Scratch::new("last_rows");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;bbb     ;\n\n")).unwrap();

    // act
    let last = read_last_row(&path, COLS).unwrap();

    // assert
    assert_eq!(last, Some(row("0.2.0", "bbb")));
}

// ── print_comparison ────────────────────────────────────────────────────────────────────────

#[test]
fn when_comparing_against_a_file_with_rows_should_print_the_header_its_last_row_and_the_current() {
    // setup
    let scratch = Scratch::new("compare_rows");
    let path = scratch.file("ledger.csv");
    fs::write(&path, format!("{PREAMBLE}{HEADER}0.0.9   ;old     ;\n0.1.0   ;aaa     ;\n")).unwrap();
    let mut printed = Vec::new();

    // act
    print_comparison(&mut printed, &path, COLS, &row("0.2.0", "bbb")).unwrap();

    // assert
    assert_eq!(String::from_utf8(printed).unwrap(), format!("{HEADER}0.1.0   ;aaa     ;\n0.2.0   ;bbb     ;\n"));
}

#[test]
fn when_comparing_against_a_missing_file_should_print_the_header_and_the_current_row_only() {
    // setup
    let scratch = Scratch::new("compare_missing");
    let mut printed = Vec::new();

    // act
    print_comparison(&mut printed, &scratch.file("ledger.csv"), COLS, &row("0.2.0", "bbb")).unwrap();

    // assert
    assert_eq!(String::from_utf8(printed).unwrap(), format!("{HEADER}0.2.0   ;bbb     ;\n"));
}
