//! `tests/c/capi_fork.c`: a forked child closes the environment it
//! inherited (`mdb_env_close`), opens it again (`mdb_env_create`,
//! `mdb_env_open`), reads and writes, while the parent keeps a read
//! transaction that was open at the fork.
//!
//! The program runs against C LMDB 0.9 and 1.0 (the oracles) and against
//! the Rust libraries of the same profiles (`liblmdb09` and `liblmdb10`
//! with their `lmdb.h`), which create 0.9 and 1.0 environments. All must
//! report no failures and print the same trace; the only difference, a
//! second open while the inherited handle is open (C allows it, Rust
//! returns `EBUSY`), is checked in the program. The C peer of the format
//! then audits the pages of each environment.

#![cfg(unix)]

mod common;

use std::process::Command;

use common::*;

fn run_capi_fork(lib: Lib) -> String {
    let b = builder();
    let exe = b.test_program("capi_fork", lib);
    let scratch = b.scratch(&format!("fork-{}", lib.name()));
    let out = Command::new(&exe).arg(&scratch).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- capi_fork ({lib:?}) ---\n{stdout}{stderr}");
    assert!(
        out.status.success() && stderr.is_empty(),
        "capi_fork against the {lib:?} library failed ({})",
        out.status
    );
    assert!(
        stdout.contains("capi_fork child: ") && stdout.trim_end().ends_with(" 0 failures"),
        "capi_fork ({lib:?}): {stdout}"
    );
    let env = scratch.join("fork");
    let format = rlmdb::sniff_format(&env, rlmdb::EnvironmentFlags::empty())
        .unwrap()
        .unwrap();
    let (expected, peer) = match lib {
        Lib::C | Lib::Rust => (rlmdb::Format::V09, b.cpeer(Lib::C)),
        _ => (rlmdb::Format::V10, b.cpeer(Lib::C10)),
    };
    assert_eq!(format, expected, "{lib:?}");
    run_ok(Command::new(peer).arg("check-freelist").arg(&env));
    stdout
}

/// The `T ...` lines.
fn trace(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("T ")).collect()
}

#[test]
fn forked_child_reopens_through_the_c_api_09() {
    let c = run_capi_fork(Lib::C);
    let rust = run_capi_fork(Lib::Rust);
    assert_eq!(trace(&c), trace(&rust));
    assert!(!trace(&rust).is_empty());
}

#[test]
fn forked_child_reopens_through_the_c_api_10() {
    let c = run_capi_fork(Lib::C10);
    let rust = run_capi_fork(Lib::Rust10);
    assert_eq!(trace(&c), trace(&rust));
    assert!(!trace(&rust).is_empty());
}
