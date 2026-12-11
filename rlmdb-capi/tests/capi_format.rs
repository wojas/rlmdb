//! `tests/c/capi_format.c` checks the data-file format support of the C
//! API against the Rust library:
//!
//! * the functions of `rlmdb.h`: `rlmdb_env_set_format`,
//!   `rlmdb_env_get_format`, `rlmdb_sniff_format`,
//!   `rlmdb_set_default_format` and `rlmdb_env_set_pagesize`,
//! * the experimental `RLMDB_DEFAULT_FORMAT` variable, which the program
//!   sets and unsets in its own process,
//! * the LMDB 1.0 constants,
//! * `mdb_env_get_maxkeysize` before and after the open,
//! * LMDB 1.0 environments of 1, 4 and 64 KiB pages. They get keys up to
//!   their limit, which are longer than the 511 bytes of 0.9, and inline
//!   data larger than 16 KiB. These go through `mdb_put`,
//!   `mdb_cursor_put` (`MDB_CURRENT`, `MDB_RESERVE`, `MDB_MULTIPLE`),
//!   `mdb_get`, `mdb_del` and `mdb_dbi_open`, also with inputs that point
//!   into the dirty pages of the transaction.
//! * a 1.0 file opened without a request,
//! * `MDB_VERSION_MISMATCH` for the other format,
//! * `mdb_strerror` of the 1.0 codes,
//! * `MDB_ENCRYPT` refused, and `MDB_PREVSNAPSHOT` refused by
//!   `mdb_env_set_flags`. `tests/capi_prevsnapshot.rs` has the flag.
//!
//! There is no C oracle, because C LMDB has no `rlmdb.h`. That C 1.0 reads
//! and writes these files is checked in `interop/tests/capi10.rs`.

mod common;

use std::process::Command;

use common::*;

#[test]
fn rlmdb_h_format_functions() {
    let exe = builder().test_program("capi_format", Lib::RustApi);
    let scratch = builder().scratch("capi_format");
    let out = Command::new(&exe)
        .arg(&scratch)
        .env_remove("RLMDB_DEFAULT_FORMAT")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- {} ---\n{stdout}{stderr}", exe.display());
    assert!(
        out.status.success() && stderr.is_empty(),
        "{} failed ({})",
        exe.display(),
        out.status
    );
    assert!(stdout.trim_end().ends_with(" 0 failures"), "{stdout}");
}
