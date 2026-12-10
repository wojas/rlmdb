//! What a child process may do with an environment it inherited through
//! `fork()`.
//!
//! **Closing it.** The child must leave its parent's state in the lock
//! file alone, as C's `mdb_env_close0` does. The close clears the reader
//! slots of the process that closes, which it finds with `getpid()` at
//! the close. It does not clear the slots of the process that opened the
//! environment. The parent's read transactions therefore keep their
//! snapshots.
//!
//! **Opening it again.** `lmdb.h` asks not to use a handle after `fork()`.
//! The safe way for a child to use the database is to close the inherited
//! environment and open it again as its own. The child then reads and
//! writes.
//!
//! The tests fork this test process. They run for both formats, because
//! the lock files differ (versions 1 and 2).
//!
//! The tests of this file run one at a time ([`ONE_AT_A_TIME`]). The
//! library has a lock of its own, around its registry of open
//! environments. A fork while another test thread holds that lock would
//! leave it held for ever in the child.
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

/// `fork()`. Returns the child's pid in the parent and `None` in the
/// child.
fn fork() -> Option<libc::pid_t> {
    // SAFETY: fork has no preconditions. The child only runs
    // [`exit_child`], which leaves with `_exit`. It takes no lock that
    // another thread may hold, because the tests run one at a time.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    (pid > 0).then_some(pid)
}

/// In the child: runs `body` and then exits, with 0, or with 1 if `body`
/// panics. None of the test harness's code runs.
fn exit_child(body: impl FnOnce()) -> ! {
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_ok();
    // SAFETY: _exit has no preconditions. It ends the child at once.
    unsafe { libc::_exit(if ok { 0 } else { 1 }) }
}

/// In the parent: waits for the child `pid` and returns `true` if it
/// exited with 0.
fn child_succeeded(pid: libc::pid_t) -> bool {
    let mut status = 0;
    // SAFETY: `pid` is our child, and `status` is a valid out pointer.
    let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(rc, pid, "waitpid: {}", std::io::Error::last_os_error());
    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
}

/// The parent's read transaction keeps its slot and its snapshot after a
/// child closes the environment. The parent then makes commits that would
/// reuse the snapshot's pages if the slot were gone.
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
            // transaction. Ending it would release the parent's slot, as
            // in C.
            std::mem::forget(rtxn);
            exit_child(|| drop(env))
        };
        assert!(child_succeeded(child), "{format:?}: the child failed");

        // The parent's slot is still there.
        assert_eq!(env.reader_list().unwrap(), before, "{format:?}");

        // Four commits that replace or delete every value. If the slot
        // were gone, they would reuse the pages of the parent's snapshot.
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

/// A child's close of a `PREV_SNAPSHOT` handle must not change what the
/// parent reads.
///
/// A handle opened with `PREV_SNAPSHOT` holds the exclusive lock. Until
/// its first commit it publishes the previous snapshot in the lock file.
/// A child that closes its copy of the handle holds no lock. It must not
/// publish the newest snapshot there, because the parent still reads the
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

/// Writes round `round` of the main database: a new value for every key.
/// With `delete_odd`, the odd keys are deleted instead.
fn write_round(env: &Environment, round: usize, delete_odd: bool) {
    let mut txn = env.begin_rw_txn().unwrap();
    for i in 0..KEYS {
        if delete_odd && i % 2 == 1 {
            txn.del(Dbi::MAIN, &key(i), None).unwrap();
        } else {
            txn.put(Dbi::MAIN, &key(i), &value(round, i), WriteFlags::empty())
                .unwrap();
        }
    }
    txn.commit().unwrap();
}

/// Compares `txn` with round `round`. Returns two counts: the keys with
/// another value, and the missing keys.
fn differences(txn: &impl Transaction, round: usize) -> (usize, usize) {
    let (mut wrong, mut missing) = (0, 0);
    for i in 0..KEYS {
        match txn.get(Dbi::MAIN, &key(i)).unwrap() {
            Some(v) if v == value(round, i).as_slice() => {}
            Some(_) => wrong += 1,
            None => missing += 1,
        }
    }
    (wrong, missing)
}

/// The key the child writes.
const CHILD_KEY: &[u8] = b"written-by-child";

/// The safe way for a forked child to use the database.
///
/// The child leaves the inherited transactions alone, closes the
/// inherited environment and opens it again as its own. Through the new
/// handle it reads what the parent committed before the fork. Then it
/// writes round 1 of every value and [`CHILD_KEY`].
///
/// The parent has a read transaction that was open at the fork. It must
/// keep its slot and its snapshot through the child's commit, and through
/// `parent_rounds` commits of the parent after that.
fn child_reopens(format: Format, parent_rounds: usize) {
    let dir = common::tempdir();
    let env = open(dir.path(), format, EnvironmentFlags::empty());
    write_round(&env, 0, false);
    let parent = std::process::id() as i32;

    let rtxn = env.begin_ro_txn().unwrap();
    let snapshot = rtxn.id();
    let before = env.reader_list().unwrap();
    assert_eq!(before.len(), 1, "{format:?}: {before:?}");

    let Some(child) = fork() else {
        std::mem::forget(rtxn);
        exit_child(|| {
            drop(env);
            let env = open(dir.path(), format, EnvironmentFlags::empty());
            // The parent's reader is visible and alive, because the
            // parent holds its pid lock. So a stale-reader check leaves
            // it alone.
            let readers = env.reader_list().unwrap();
            assert!(
                readers
                    .iter()
                    .any(|r| r.pid == parent && r.txnid == Some(snapshot)),
                "{readers:?}"
            );
            assert_eq!(env.reader_check().unwrap(), 0);
            {
                let txn = env.begin_ro_txn().unwrap();
                assert_eq!(txn.id(), snapshot);
                assert_eq!(differences(&txn, 0), (0, 0));
            }
            let mut txn = env.begin_rw_txn().unwrap();
            for i in 0..KEYS {
                txn.put(Dbi::MAIN, &key(i), &value(1, i), WriteFlags::empty())
                    .unwrap();
            }
            txn.put(Dbi::MAIN, CHILD_KEY, b"1", WriteFlags::empty())
                .unwrap();
            txn.commit().unwrap();
            let txn = env.begin_ro_txn().unwrap();
            assert_eq!(txn.id(), snapshot + 1);
            assert_eq!(differences(&txn, 1), (0, 0));
        })
    };
    assert!(child_succeeded(child), "{format:?}: the child failed");

    // The child's slot is gone. The parent's slot is unchanged.
    assert_eq!(env.reader_list().unwrap(), before, "{format:?}");
    assert_eq!(env.reader_check().unwrap(), 0, "{format:?}");

    // A new transaction sees the child's commit.
    {
        let txn = env.begin_ro_txn().unwrap();
        assert_eq!(txn.id(), snapshot + 1, "{format:?}");
        assert_eq!(differences(&txn, 1), (0, 0), "{format:?}");
        assert_eq!(
            txn.get(Dbi::MAIN, CHILD_KEY).unwrap(),
            Some(&b"1"[..]),
            "{format:?}"
        );
    }

    // The parent can still write. It makes one commit, or `parent_rounds`
    // commits that replace or delete every value. Those would reuse the
    // pages of the parent's snapshot if its slot were gone.
    let last = 1 + parent_rounds.max(1);
    for round in 2..=last {
        write_round(&env, round, parent_rounds > 0 && round == last);
    }
    {
        let txn = env.begin_ro_txn().unwrap();
        assert_eq!(txn.id(), snapshot + last as u64, "{format:?}");
        let expected = if parent_rounds > 0 {
            (0, KEYS / 2)
        } else {
            (0, 0)
        };
        assert_eq!(differences(&txn, last), expected, "{format:?}");
    }

    assert_eq!(rtxn.id(), snapshot, "{format:?}");
    assert_eq!(
        differences(&rtxn, 0),
        (0, 0),
        "{format:?}: the parent's snapshot changed (changed values, missing keys)"
    );
    assert_eq!(rtxn.get(Dbi::MAIN, CHILD_KEY).unwrap(), None, "{format:?}");
}

/// A forked child closes the inherited environment, opens it again, reads
/// and writes. The parent's open read transaction is not affected. The
/// parent sees the child's commit and can write after it.
#[test]
fn child_reopen_reads_and_writes() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for format in FORMATS {
        child_reopens(format, 0);
    }
}

/// The same as [`child_reopen_reads_and_writes`], with four commits of
/// the parent after the child's work. The parent's snapshot must still be
/// pinned.
#[test]
fn child_reopen_keeps_parent_snapshot_pinned() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for format in FORMATS {
        child_reopens(format, 4);
    }
}

/// A child that opens the environment again without closing the
/// inherited handle first gets `EBUSY`, before any file is touched. The
/// registry of open environments is process-wide and was copied into the
/// child, so it still lists the environment. Once the child closes the
/// inherited handle, the open succeeds. The parent's read transaction
/// keeps its slot and its snapshot.
#[test]
fn child_open_without_close_is_busy() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), format, EnvironmentFlags::empty());
        write_round(&env, 0, false);
        let rtxn = env.begin_ro_txn().unwrap();
        let before = env.reader_list().unwrap();

        let Some(child) = fork() else {
            std::mem::forget(rtxn);
            exit_child(|| {
                let again = Environment::builder()
                    .format(format)
                    .map_size(64 << 20)
                    .flags(EnvironmentFlags::NO_SYNC)
                    .open(dir.path());
                assert!(matches!(again, Err(rlmdb::Error::EnvAlreadyOpened)));
                drop(env);
                let env = open(dir.path(), format, EnvironmentFlags::empty());
                let txn = env.begin_ro_txn().unwrap();
                assert_eq!(differences(&txn, 0), (0, 0));
            })
        };
        assert!(child_succeeded(child), "{format:?}: the child failed");

        assert_eq!(env.reader_list().unwrap(), before, "{format:?}");
        for round in 1..=4 {
            write_round(&env, round, round == 4);
        }
        assert_eq!(differences(&rtxn, 0), (0, 0), "{format:?}");
    }
}
