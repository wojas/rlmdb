//! `tests/c/capi_valsize.c`: keys and data whose size a put refuses
//! (`MDB_BAD_VALSIZE`), with sizes far beyond their buffer, up to
//! `SIZE_MAX`, and without a buffer. The program runs against C LMDB 0.9
//! and 1.0 (the oracles) and against the Rust libraries of both formats
//! (the 0.9 build is `librlmdb`, the 1.0 build the LMDB 1.0 stub); all must
//! report no failures. Built with debug assertions, the Rust library would
//! abort on a slice built over such a size.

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
