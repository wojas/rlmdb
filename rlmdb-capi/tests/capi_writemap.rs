//! `tests/c/capi_writemap.c`: `MDB_WRITEMAP` through the C API.
//!
//! rlmdb writes through a writable map with the flag, as C does. It also
//! keeps what the flag changes through the API, as C does:
//!
//! * `mdb_env_get_flags` reports it.
//! * `mdb_env_set_flags` cannot change it.
//! * A read-only open drops it.
//! * Nested transactions are refused with `MDB_BAD_TXN`. That is the code
//!   of C 0.9. The LMDB 1.0 stub gives it too, where C 1.0 says `EINVAL`.
//!
//! # What the test compares
//!
//! The program runs against C LMDB 0.9 and 1.0 (the oracles) and against
//! the Rust libraries. Those are `librlmdb` with the headers of 0.9 and
//! with its own, on both formats, and the 1.0 stub. Every run must report
//! no failures and print the trace of the oracle (`T ...` lines).
//!
//! The program writes the same into an environment opened with
//! `MDB_WRITEMAP` and into one opened without, and copies both
//! (`mdb_env_copy2` with `MDB_CP_COMPACT`).
//!
//! * The data file that the Rust builds write with the flag is as long as
//!   that of C. Both extend it to the map size, except for 1.0 files on
//!   Windows, which grow with the pages written.
//! * The data file without the flag is as long as that of C too.
//! * The two compacting copies are the same byte for byte.
//! * C reads them all (`mdb_stat`, the page audit of the C peer) and
//!   dumps the contents of the oracle from them.
//!
//! The differential tests compare the pages written with the flag with
//! those of C, in lock step: `diff_write_map` in
//! `rlmdb/tests/write_differential.rs` and `diff10_write_map` in
//! `interop/tests/write_differential10.rs`.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;

/// The environments the program leaves in its scratch directory.
const ENVS: [&str; 4] = ["writemap", "plain", "writemap-copy", "plain-copy"];

fn run_capi_writemap(lib: Lib, format: &str) -> (String, PathBuf) {
    let b = builder();
    let exe = b.test_program("capi_writemap", lib);
    // The program writes copies into it (`mdb_env_copy`), so it is on the
    // disk, see `Builder::disk_scratch`.
    let scratch = b.disk_scratch(&format!("writemap-{}-{format}", lib.name()));
    let out = Command::new(&exe)
        .arg(&scratch)
        .arg(format)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- capi_writemap ({lib:?}, {format}) ---\n{stdout}{stderr}");
    assert!(
        out.status.success() && stderr.is_empty(),
        "capi_writemap against the {lib:?} library ({format}) failed ({})",
        out.status
    );
    assert!(
        stdout.trim_end().ends_with(" 0 failures"),
        "capi_writemap ({lib:?}, {format}): {stdout}"
    );
    (stdout, scratch)
}

/// The `T ...` lines.
fn trace(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("T ")).collect()
}

fn data_file(scratch: &Path, env: &str) -> Vec<u8> {
    std::fs::read(scratch.join(env).join("data.mdb")).unwrap()
}

/// Checks that the C tools and peer of `lib` read every environment that a
/// Rust build left in `scratch`.
///
/// * `mdb_stat -a` and the page audit (`cpeer check-freelist`) succeed.
/// * `mdb_dump` prints what it prints for the environment (or copy) of the
///   oracle without the flag. That one is in `oracle`, written by `lib`
///   itself.
fn c_reads_environments(scratch: &Path, oracle: &Path, lib: Lib) {
    let b = builder();
    let mdb_stat = b.tool("mdb_stat", lib);
    let mdb_dump = b.tool("mdb_dump", lib);
    let cpeer = b.cpeer(lib);
    // The main DB (`mdb_dump` alone) and the named ones (`-a`), without
    // the `mapaddr` line. C 1.0 reports the address of its map.
    let dump = |path: &Path| {
        let mut text = String::new();
        for args in [&[][..], &["-a"][..]] {
            let out = run_ok(command_as(&mdb_dump, "mdb_dump").args(args).arg(path));
            for line in String::from_utf8(out.stdout).unwrap().lines() {
                if !line.starts_with("mapaddr=") {
                    text.push_str(line);
                    text.push('\n');
                }
            }
        }
        text
    };
    for env in ENVS {
        let path = scratch.join(env);
        run_ok(command_as(&mdb_stat, "mdb_stat").arg("-a").arg(&path));
        run_ok(Command::new(&cpeer).arg("check-freelist").arg(&path));
        // The dump of the main DB holds the record of the named DB, whose
        // root page a compacting copy moves.
        let want = if env.ends_with("-copy") {
            "plain-copy"
        } else {
            "plain"
        };
        assert_eq!(
            dump(&path),
            dump(&oracle.join(want)),
            "{lib:?}: mdb_dump {env}"
        );
    }
}

#[test]
fn writemap_limits_match_c() {
    let (c09, c09_scratch) = run_capi_writemap(Lib::C, "0.9");
    let (c10, c10_scratch) = run_capi_writemap(Lib::C10, "1.0");
    assert!(c10.starts_with("library: LMDB 1.0."), "{c10}");
    let t09 = trace(&c09);
    assert!(t09.len() > 30, "{c09}");
    // Both C releases print the same trace. The return codes that differ
    // are checked, not traced.
    assert_eq!(t09, trace(&c10));

    for (lib, format) in [
        (Lib::Rust, "0.9"),
        (Lib::RustApi, "0.9"),
        (Lib::RustApi, "1.0"),
        (Lib::Rust10, "1.0"),
    ] {
        let (rust, scratch) = run_capi_writemap(lib, format);
        assert_eq!(t09, trace(&rust), "{lib:?} {format}");
        assert!(
            data_file(&scratch, "writemap-copy") == data_file(&scratch, "plain-copy"),
            "{lib:?} {format}: the compacting copies differ"
        );
        let oracle = if format == "1.0" {
            &c10_scratch
        } else {
            &c09_scratch
        };
        let len = |dir: &Path, env: &str| {
            std::fs::metadata(dir.join(env).join("data.mdb"))
                .unwrap()
                .len()
        };
        for env in ["writemap", "plain"] {
            assert_eq!(
                len(&scratch, env),
                len(oracle, env),
                "{lib:?} {format}: length of {env}'s data file"
            );
        }
        // Not on Windows. There C 0.9 sets the file to the map size also
        // without the flag. A 1.0 file grows with the pages written, with
        // the flag or without.
        if !cfg!(windows) {
            assert!(len(&scratch, "writemap") > len(&scratch, "plain"));
        }
        if format == "1.0" {
            c_reads_environments(&scratch, &c10_scratch, Lib::C10);
        } else {
            c_reads_environments(&scratch, &c09_scratch, Lib::C);
        }
    }
}
