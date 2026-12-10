//! Runs `tests/c/capi_valsize.c`: puts with keys and data whose size a
//! put refuses with `MDB_BAD_VALSIZE`.
//!
//! The sizes are far larger than the buffer behind them, up to
//! `SIZE_MAX`, and some values have no buffer at all. A Rust library
//! built with debug assertions would abort if it built a slice over such
//! a size.
//!
//! The program runs against four libraries, and all must report no
//! failures:
//!
//! * C LMDB 0.9 and 1.0, the oracles.
//! * The Rust libraries of both formats: `librlmdb` for 0.9, the LMDB 1.0
//!   stub for 1.0.

mod common;

use std::process::Command;

use common::*;

fn run_capi_valsize(lib: Lib) {
    let b = builder();
    let exe = b.test_program("capi_valsize", lib);
    let scratch = b.scratch(&format!("valsize-{}", lib.name()));
    let out = Command::new(&exe).arg(&scratch).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- capi_valsize ({lib:?}) ---\n{stdout}{stderr}");
    assert!(
        out.status.success() && stderr.is_empty(),
        "capi_valsize against the {lib:?} library failed ({})",
        out.status
    );
    assert!(stdout.trim_end().ends_with(" 0 failures"), "{stdout}");
}

#[test]
fn oversized_puts_are_refused_as_in_c() {
    for lib in [Lib::C, Lib::Rust, Lib::C10, Lib::Rust10] {
        run_capi_valsize(lib);
    }
}
