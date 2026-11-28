//! A child that inherited an open environment through `fork()` and closes
//! it must leave its parent's state in the lock file alone, as C's
//! `mdb_env_close0` does: it clears the reader slots of the process that
//! closes (`getpid()` at the close), not of the process that opened the
//! environment, so the parent's read transactions keep their snapshots.
//! The tests fork this test process; the child only closes the
//! environment and exits. Both formats, as the lock files differ
//! (versions 1 and 2).
//!
//! The tests of this file run one at a time ([`ONE_AT_A_TIME`]): a fork
//! while another test thread holds a lock of the library (its registry of
//! open environments) would leave that lock held forever in the child.
#![cfg(unix)]

mod common;

use std::path::Path;
use std::sync::Mutex;

use rlmdb::{Dbi, Environment, EnvironmentFlags, Format, Transaction, WriteFlags};

const FORMATS: [Format; 2] = [Format::V09, Format::V10];

/// Number of keys of the main database.
const KEYS: usize = 200;

/// Held for the whole of each test.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn open(dir: &Path, format: Format, flags: EnvironmentFlags) -> Environment {
    Environment::builder()
        .format(format)
        .map_size(64 << 20)
        .flags(flags | EnvironmentFlags::NO_SYNC)
        .open(dir)
        .unwrap()
}

fn key(i: usize) -> Vec<u8> {
    format!("key{i:04}").into_bytes()
}

/// A value long enough that the 200 pairs fill several pages.
fn value(round: usize, i: usize) -> Vec<u8> {
    format!("round{round}-value{i:04}-{}", "x".repeat(64)).into_bytes()
}

/// `fork()`: the child's pid in the parent, `None` in the child.
fn fork() -> Option<libc::pid_t> {
    // SAFETY: fork has no preconditions. The child only runs
    // [`exit_child`], which takes no lock another thread may hold (the
    // tests run one at a time) and leaves with `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    (pid > 0).then_some(pid)
}

/// In the child: runs `body`, then exits with 0, or with 1 if it panics,
/// without running any of the test harness's code.
fn exit_child(body: impl FnOnce()) -> ! {
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_ok();
    // SAFETY: _exit has no preconditions; it ends the child at once.
    unsafe { libc::_exit(if ok { 0 } else { 1 }) }
}

/// In the parent: waits for the child `pid` and returns `true` if it
/// exited with 0.
fn child_succeeded(pid: libc::pid_t) -> bool {
    let mut status = 0;
    // SAFETY: `pid` is our child; `status` is a valid out pointer.
    let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(rc, pid, "waitpid: {}", std::io::Error::last_os_error());
    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
}

/// The parent's read transaction keeps its slot and its snapshot after a
/// child closes the environment, through commits that would otherwise
/// reuse the snapshot's pages.
#[test]
fn child_close_keeps_parent_readers() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), format, EnvironmentFlags::empty());
        let mut txn = env.begin_rw_txn().unwrap();
        for i in 0..KEYS {
            txn.put(Dbi::MAIN, &key(i), &value(0, i), WriteFlags::empty())
                .unwrap();
        }
        txn.commit().unwrap();

        let rtxn = env.begin_ro_txn().unwrap();
        let snapshot = rtxn.id();
        let before = env.reader_list().unwrap();
        assert_eq!(before.len(), 1, "{format:?}: {before:?}");
        assert_eq!(before[0].txnid, Some(snapshot), "{format:?}");

        let Some(child) = fork() else {
            // Close the environment without ending the inherited read
            // transaction (ending it would release the parent's slot, as
            // in C).
            std::mem::forget(rtxn);
            exit_child(|| drop(env))
        };
        assert!(child_succeeded(child), "{format:?}: the child failed");

        // The parent's slot is still there.
        assert_eq!(env.reader_list().unwrap(), before, "{format:?}");

        // Four commits that replace or delete every value: with the slot
        // gone, they would reuse the pages of the parent's snapshot.
        for round in 1..=4 {
            let mut txn = env.begin_rw_txn().unwrap();
            for i in 0..KEYS {
                if round == 4 && i % 2 == 1 {
                    txn.del(Dbi::MAIN, &key(i), None).unwrap();
                } else {
                    txn.put(Dbi::MAIN, &key(i), &value(round, i), WriteFlags::empty())
                        .unwrap();
                }
            }
            txn.commit().unwrap();
        }

        let mut wrong = 0;
        let mut missing = 0;
        for i in 0..KEYS {
            match rtxn.get(Dbi::MAIN, &key(i)) {
                Ok(Some(v)) if v == value(0, i).as_slice() => {}
                Ok(Some(_)) => wrong += 1,
                Ok(None) => missing += 1,
                Err(e) => panic!("{format:?}: key {i}: {e}"),
            }
        }
        assert_eq!(
            (wrong, missing),
            (0, 0),
            "{format:?}: the parent's snapshot changed (changed values, missing keys)"
        );
        drop(rtxn);
    }
}

/// A handle opened with `PREV_SNAPSHOT` holds the exclusive lock and
/// publishes the previous snapshot in the lock file until its first
/// commit. A child that closes its copy of the handle holds no lock and
/// must not publish the newest snapshot there: the parent still reads the
/// previous one.
#[test]
fn child_close_keeps_parent_prev_snapshot() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for format in FORMATS {
        let dir = common::tempdir();
        {
            let env = open(dir.path(), format, EnvironmentFlags::empty());
            for (k, v) in [("a", "1"), ("b", "2")] {
                let mut txn = env.begin_rw_txn().unwrap();
                txn.put(Dbi::MAIN, k.as_bytes(), v.as_bytes(), WriteFlags::empty())
                    .unwrap();
                txn.commit().unwrap();
            }
        }
        let env = open(dir.path(), format, EnvironmentFlags::PREV_SNAPSHOT);
        let seen = |env: &Environment| {
            let txn = env.begin_ro_txn().unwrap();
            (txn.id(), txn.get(Dbi::MAIN, b"b").unwrap().is_some())
        };
        assert_eq!(seen(&env), (1, false), "{format:?}");

        let Some(child) = fork() else {
            exit_child(|| drop(env))
        };
        assert!(child_succeeded(child), "{format:?}: the child failed");

        assert_eq!(
            seen(&env),
            (1, false),
            "{format:?}: after the child's close"
        );
        assert_eq!(env.info().unwrap().last_txnid, 1, "{format:?}");
    }
}
