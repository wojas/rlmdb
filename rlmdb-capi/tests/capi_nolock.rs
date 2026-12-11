//! `tests/c/capi_nolock.c`: read transactions in an `MDB_NOLOCK`
//! environment through the C API.
//!
//! It runs against the C library and against the Rust library.
//!
//! * The C library is the oracle for what `mdb_env_info`,
//!   `mdb_reader_list` and `mdb_reader_check` report without a lock file.
//!   It also demonstrates that C reuses pages of a live read transaction
//!   there.
//! * The Rust library keeps those pages (`KNOWN_C_BUGS.md` row 35), also
//!   between two handles of the environment in one process.
//!
//! Both must report no failures and print the same trace. The environments
//! that they leave behind must pass the page audit of the C peer
//! (`check-freelist`).

mod common;

use std::process::Command;

use common::*;

fn run_capi_nolock(lib: Lib) -> String {
    let b = builder();
    let exe = b.test_program("capi_nolock", lib);
    let scratch = b.scratch(&format!("nolock-{}", lib.name()));
    let out = Command::new(&exe).arg(&scratch).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- capi_nolock ({lib:?}) ---\n{stdout}{stderr}");
    assert!(
        out.status.success() && stderr.is_empty(),
        "capi_nolock against the {lib:?} library failed ({})",
        out.status
    );
    for env in ["nolock", "two"] {
        run_ok(
            Command::new(b.cpeer(Lib::C))
                .arg("check-freelist")
                .arg(scratch.join(env)),
        );
    }
    stdout
}

/// The `T ...` lines.
fn trace(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("T ")).collect()
}

#[test]
fn nolock_read_transactions_through_the_c_api() {
    let c = run_capi_nolock(Lib::C);
    let rust = run_capi_nolock(Lib::Rust);
    assert_eq!(trace(&c), trace(&rust));
    assert!(!trace(&rust).is_empty());
}
