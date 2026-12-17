//! Runs `tests/c/capi_misuse.c`: C programs that misuse the C API, one
//! case per process.
//!
//! Each case runs against the Rust library, on LMDB 0.9 and on LMDB 1.0
//! environments. Where C's result is defined, it also runs against C LMDB
//! 0.9.
//!
//! The cases are mistakes a C program can make: NULL handles and
//! arguments, handles used after they ended, a second `mdb_env_open` of
//! one environment, stale database handles, keys of the wrong size,
//! transactions moved between threads, and comparison functions that call
//! back into the library.
//!
//! # The table
//!
//! [`CASES`] has one entry per case. An entry says two things.
//!
//! **What the case does with rlmdb** ([`Rlmdb`]):
//!
//! * Either the case has a defined result. It prints given lines, one per
//!   misused call (see `capi_misuse.c`), and the environment still works
//!   afterwards. Or it aborts (`SIGABRT`) with a given message. The test
//!   runs these cases and checks the result exactly.
//! * Or the case is not run, and the entry gives the reason. Its
//!   behaviour is undefined (a handle used after it was freed, two threads
//!   in one transaction, a wait for ever), or it shows a known defect.
//!   Such a case stays in the program. A change that defines the
//!   behaviour or fixes the defect then only has to edit the entry.
//!
//! **What the case does with C LMDB 0.9** ([`C`]), where C does not crash
//! or read freed memory: the same as rlmdb, or other given lines. Where C
//! crashes there is no oracle, and the entry pins rlmdb's own result.
//! `DETAILS.md` lists those cases under "Differences from C LMDB 0.9.37".
//!
//! # Sanitizer runs
//!
//! `scripts/sanitizer-test.sh` runs this test too. There, a case with a
//! defined result must also leave no sanitizer report. `linux-test.sh`
//! collects the reports of every process.
//!
//! # Running one case by hand
//!
//! This runs a case against the Rust library and prints how it ended. It
//! also works for the cases that are not run by default:
//!
//! ```sh
//! CAPI_MISUSE_CASE=read_txn_double_abort cargo test -p rlmdb-capi \
//!     --test capi_misuse -- --nocapture run_named_case
//! ```
//!
//! `CAPI_MISUSE_FORMAT=10` runs it on an LMDB 1.0 environment. A case that
//! does not end within [`TIMEOUT`] is killed.

mod common;

use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use common::*;

/// What a case does with the Rust library.
#[derive(Debug, Clone, Copy)]
enum Rlmdb {
    /// Runs to its end and prints these lines, written here with `"; "`
    /// between them. The environment still works afterwards.
    Prints(&'static str),
    /// The process aborts (`SIGABRT`) with this text on stderr.
    Aborts(&'static str),
    /// Not run, because the behaviour is undefined. The text says why.
    Undefined(&'static str),
    /// Not run, because the case shows a known defect. The text names it.
    Defect(&'static str),
    /// A case that the program leaves out. The text says why.
    Omitted(&'static str),
}

/// What a case does with C LMDB 0.9.37.
#[derive(Debug, Clone, Copy)]
enum C {
    /// Prints what the Rust library prints.
    Same,
    /// Runs to its end and prints these lines.
    Prints(&'static str),
    /// Not run: C crashes, reads freed memory, or its behaviour is
    /// undefined in another way.
    None,
}

/// One case of `capi_misuse.c`.
struct Case {
    name: &'static str,
    rlmdb: Rlmdb,
    c: C,
}

macro_rules! cases {
    ($($name:ident: $rlmdb:expr, c: $c:expr;)*) => {
        &[$(Case { name: stringify!($name), rlmdb: $rlmdb, c: $c }),*]
    };
}

use Rlmdb::{Aborts, Defect, Omitted, Undefined};

/// Short for [`Rlmdb::Prints`], to keep the table narrow.
const fn prints(lines: &'static str) -> Rlmdb {
    Rlmdb::Prints(lines)
}

const IN_USE_ABORT: &str = "lmdb: mdb_txn_abort called on a handle that is in use (by another \
                            thread, or by the operation whose callback made this call) or already freed; aborting";
const IN_USE_CLOSE: &str = "lmdb: mdb_cursor_close called on a handle that is in use (by another \
                            thread, or by the operation whose callback made this call) or already freed; aborting";
/// Whether the writer lock of an environment with a lock file belongs to
/// the thread that took it. Only that thread can then end its write
/// transaction.
///
/// True on Windows (a named mutex) and on the Unix systems that use a
/// robust pthread mutex. False on the systems that use semaphores, and on
/// Android, whose plain mutex any thread may unlock.
///
/// This repeats `rlmdb_capi::handles::WRITER_LOCK_BELONGS_TO_THREAD` on
/// purpose, so that the test does not depend on the constant it checks.
const LOCK_OF_THREAD: bool = cfg!(any(
    windows,
    all(
        unix,
        not(any(
            target_vendor = "apple",
            target_os = "android",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))
    )
));
const OTHER_THREAD_ABORT: &str = "lmdb: mdb_txn_abort called on another thread than the one that \
                                  began the write transaction (only that thread can release its \
                                  writer lock); aborting";
const FREED: &str = "a handle used after it was freed (the library frees an ended handle at once)";
const THREADS: &str = "two threads in one transaction at the same time";
const DBI_OPEN: &str = "mdb_dbi_open waits for ever when the main database's comparison function \
                        calls back into the library: a documented limit (DETAILS.md)";
const FORK: &str = "a forked child that closes the inherited environment clears the parent's \
                    reader slots: being fixed";

/// The cases, in the order of `capi_misuse.c`.
#[rustfmt::skip]
const CASES: &[Case] = cases! {
    // NULL handles and arguments.
    null_env: prints("mdb_env_create(NULL): EINVAL; mdb_env_open(NULL): EINVAL; mdb_env_stat(NULL): EINVAL; mdb_env_info(NULL): EINVAL; mdb_env_sync(NULL): EINVAL; mdb_env_copy(NULL): EINVAL; mdb_env_get_path(NULL): EINVAL; mdb_env_get_flags(NULL): EINVAL; mdb_env_set_mapsize(NULL): EINVAL; mdb_env_close(NULL): returned"), c: C::None;
    env_not_open: prints("mdb_env_stat: EINVAL; mdb_env_info: EINVAL; mdb_txn_begin: EINVAL; mdb_env_sync: EINVAL; mdb_env_copy: EINVAL"), c: C::None;
    null_txn: prints("mdb_txn_commit(NULL): EINVAL; mdb_txn_renew(NULL): EINVAL; mdb_txn_id(NULL): 0; mdb_txn_env(NULL): NULL; mdb_txn_reset(NULL): returned; mdb_txn_abort(NULL): returned"), c: C::Same;
    null_txn_args: prints("mdb_txn_begin(NULL env): EINVAL; mdb_txn_begin(NULL out): EINVAL; mdb_dbi_open(NULL txn): EINVAL; mdb_get(NULL txn): EINVAL; mdb_put(NULL txn): EINVAL; mdb_del(NULL txn): EINVAL; mdb_stat(NULL txn): EINVAL; mdb_dbi_flags(NULL txn): EINVAL; mdb_drop(NULL txn): EINVAL; mdb_dbi_open(NULL out): EINVAL; mdb_stat(NULL out): EINVAL; mdb_dbi_flags(NULL out): EINVAL"), c: C::None;
    null_vals: prints("mdb_get(NULL key): EINVAL; mdb_get(NULL data): EINVAL; mdb_put(NULL key): EINVAL; mdb_put(NULL data): EINVAL; mdb_del(NULL key): EINVAL"), c: C::Same;
    null_val_data: prints("mdb_get(key {NULL, 4}): EINVAL; mdb_put(key {NULL, 4}): EINVAL; mdb_put(data {NULL, 4}): EINVAL; mdb_del(key {NULL, 4}): EINVAL"), c: C::None;
    null_cursor_args: prints("mdb_cursor_open(NULL out): EINVAL; mdb_cursor_get(NULL): EINVAL; mdb_cursor_put(NULL): EINVAL; mdb_cursor_count(NULL): EINVAL; mdb_cursor_renew(NULL cursor): EINVAL; mdb_cursor_txn(NULL): NULL; mdb_cursor_close(NULL): returned; mdb_cursor_put(NULL key): EINVAL"), c: C::Same;
    null_cursor_handles: prints("mdb_cursor_open(NULL txn): EINVAL; mdb_cursor_del(NULL): EINVAL; mdb_cursor_dbi(NULL): 0; mdb_cursor_put(NULL data): EINVAL; mdb_cursor_count(NULL out): EINVAL"), c: C::None;
    // Read cursors after their transaction.
    read_cursor_after_abort: prints("mdb_cursor_get(MDB_FIRST): EINVAL; mdb_cursor_get(MDB_NEXT): EINVAL; mdb_cursor_txn: NULL; mdb_cursor_close: returned"), c: C::None;
    read_cursor_after_commit: prints("mdb_cursor_get(MDB_FIRST): EINVAL; mdb_cursor_get(MDB_NEXT): EINVAL; mdb_cursor_txn: NULL; mdb_cursor_close: returned"), c: C::None;
    read_cursor_after_reset: prints("reset: mdb_cursor_get(MDB_GET_CURRENT): EINVAL; renewed: mdb_cursor_get(MDB_GET_CURRENT): EINVAL; renewed: mdb_cursor_get(MDB_NEXT): EINVAL"), c: C::None;
    // Opening environments.
    env_open_twice_same_path: prints("second mdb_env_open: EBUSY"), c: C::None;
    env_open_twice_nolock: prints("second mdb_env_open: 0; second handle: mdb_get: 0"), c: C::Same;
    env_open_on_open_handle: prints("mdb_env_open again: EINVAL"), c: C::Same;
    env_open_after_failed_open: prints("mdb_env_open(missing directory): ENOENT; mdb_env_open(dir): 0"), c: C::None;
    set_mapsize_with_write_txn: prints("mdb_env_set_mapsize: EINVAL; value still read: 1"), c: C::Same;
    set_mapsize_with_read_txn: prints("mdb_env_set_mapsize: 0; value still read: 1"), c: C::None;
    // Database handles.
    dbi_closed_then_new_txn: prints("mdb_get(closed handle): EINVAL"), c: C::Same;
    dbi_closed_under_txn: prints("mdb_get before the close: 0 named1-val; mdb_get after the close: MDB_BAD_DBI"), c: C::Prints("mdb_get before the close: 0 named1-val; mdb_get after the close: 0 named1-val");
    dbi_number_reused: prints("old txn: mdb_get before the close: 0 named1-val; named2 has the old number: 1; old txn: mdb_get(old number): MDB_BAD_DBI; new txn: mdb_get(old number): 0 named2-val"), c: C::Prints("old txn: mdb_get before the close: 0 named1-val; named2 has the old number: 1; old txn: mdb_get(old number): 0 named1-val; new txn: mdb_get(old number): 0 named2-val");
    // rlmdb keeps the first handle of a database open however its
    // transaction ends. C closes it at an abort and at mdb_txn_reset
    // (DETAILS.md, diff-dbi-published).
    dbi_first_open_txn_ends: prints("read txn reset and renewed: mdb_get: 0 named2-val; read txn aborted: mdb_get: 0 named2-val; write txn aborted: mdb_get: 0 named2-val; read txn committed: mdb_get: 0 named2-val"), c: C::Prints("read txn reset and renewed: mdb_get: EINVAL; read txn aborted: mdb_get: EINVAL; write txn aborted: mdb_get: EINVAL; read txn committed: mdb_get: 0 named2-val");
    // Keys and items of the wrong size. C reads a byte outside the 3- and
    // 5-byte keys, which rlmdb takes from the page or as zero
    // (KNOWN_C_BUGS.md row 7). put_get in capi_misuse.c says why the
    // result is the same on every host and in both formats.
    intkey_bad_size: prints("mdb_put(3-byte key): 0; mdb_get(3-byte key): 0; mdb_put(5-byte key): 0; mdb_get(5-byte key): 0; mdb_put(4-byte key at an odd address): 0; mdb_get(4-byte key at an odd address): 0; mdb_put(4-byte item): 0; mdb_put(another 4-byte item): 0; mdb_put(3-byte item): MDB_BAD_VALSIZE; mdb_txn_commit: 0"), c: C::None;
    // Threads.
    read_txn_across_threads: prints("thread B: mdb_get: 0; thread B: value ok: 1; thread C: mdb_txn_abort: returned"), c: C::Same;
    write_txn_used_on_other_thread: prints("thread 2: 0 put errors; main: mdb_txn_commit: 0; main: 200 of 200 values are thread 2's"), c: C::Same;
    dbi_open_concurrent: prints("errors 0, wrong values 0"), c: C::None;
    // Write transactions on the wrong thread. C waits for ever in two
    // cases: at a second write transaction on one thread, and, where the
    // writer lock belongs to a thread, at the next write transaction
    // after one was ended on another thread.
    write_txn_commit_on_other_thread: if LOCK_OF_THREAD {
        prints("thread 2: mdb_txn_commit: EPERM; thread 1: mdb_txn_begin: EDEADLK; extra committed: 0")
    } else {
        prints("thread 2: mdb_txn_commit: 0; thread 1: mdb_txn_begin: 0; extra committed: 1")
    }, c: if LOCK_OF_THREAD { C::None } else { C::Same };
    write_txn_commit_on_other_thread_nolock: prints("thread 2: mdb_txn_commit: 0; thread 1: mdb_txn_begin: 0; extra committed: 1"), c: C::Same;
    write_txn_abort_on_other_thread: if LOCK_OF_THREAD {
        Aborts(OTHER_THREAD_ABORT)
    } else {
        prints("thread 2: mdb_txn_abort: returned; extra committed: 0")
    }, c: if LOCK_OF_THREAD { C::None } else { C::Same };
    write_txn_abort_on_other_thread_nolock: prints("thread 2: mdb_txn_abort: returned; extra committed: 0"), c: C::Same;
    nested_txn_ended_on_other_thread: prints("thread 2: mdb_txn_commit(child): 0; thread 2: mdb_txn_abort(child): returned; main: mdb_txn_commit: 0; extra committed: 1"), c: C::Same;
    write_txn_twice_on_one_thread: prints("second mdb_txn_begin: EDEADLK; mdb_txn_begin(MDB_RDONLY): 0"), c: C::None;
    write_txn_twice_on_one_thread_nolock: prints("second mdb_txn_begin: EDEADLK; mdb_txn_begin(MDB_RDONLY): 0"), c: C::Prints("second mdb_txn_begin: 0; second handle is the first: 1; mdb_txn_begin(MDB_RDONLY): 0");
    // Comparison functions that call back into the library.
    cmp_reads_txn_during_put: prints("cmp: mdb_get: EINVAL; mdb_put: 0; mdb_txn_commit: 0"), c: C::None;
    cmp_aborts_txn_during_get: Aborts(IN_USE_ABORT), c: C::None;
    cmp_closes_cursor_during_get: Aborts(IN_USE_CLOSE), c: C::None;
    cmp_resets_txn_during_get: prints("cmp: mdb_txn_reset: returned; cmp: mdb_txn_renew: EINVAL; mdb_get: 0"), c: C::None;
    cmp_renews_cursor_during_get: Defect("panics (RefCell already borrowed, handles.rs) and aborts, without the \"handle in use\" message: a documented limit (DETAILS.md)"), c: C::None;
    cmp_aborts_txn_during_commit: Aborts(IN_USE_ABORT), c: C::None;
    cmp_stats_txn_during_commit: prints("cmp: mdb_stat: EINVAL; mdb_txn_commit: 0"), c: C::None;
    cmp_begins_child_during_commit: prints("cmp: mdb_txn_begin(child): EINVAL; mdb_txn_commit: 0"), c: C::None;
    // The commit still holds the writer lock while it calls the function.
    // C waits for ever, except on Windows, where its mutex is recursive.
    cmp_begins_write_txn_during_commit: prints("cmp: mdb_txn_begin: EDEADLK; mdb_txn_commit: 0"), c: C::None;
    cmp_calls_mdb_cmp_during_dbi_open: Defect(DBI_OPEN), c: C::None;
    cmp_begins_txn_during_dbi_open: Defect(DBI_OPEN), c: C::None;
    cmp_reads_txn_during_dbi_create: Defect(DBI_OPEN), c: C::None;
    // Cursors renewed across threads. Sizes that no buffer has.
    cursor_renew_race: prints(""), c: C::Same;
    huge_val_size: prints("mdb_put(key size SIZE_MAX): MDB_BAD_VALSIZE; mdb_put(data size SIZE_MAX): MDB_BAD_VALSIZE"), c: C::Same;
    // Undefined: handles used after they ended.
    read_txn_double_abort: Undefined(FREED), c: C::None;
    write_txn_double_abort: Undefined(FREED), c: C::None;
    write_txn_abort_after_commit: Undefined(FREED), c: C::None;
    read_txn_abort_after_commit: Undefined(FREED), c: C::None;
    write_txn_use_after_commit: Undefined(FREED), c: C::None;
    read_txn_use_after_abort: Undefined(FREED), c: C::None;
    write_cursor_close_after_commit: Undefined(FREED), c: C::None;
    write_cursor_close_after_abort: Undefined(FREED), c: C::None;
    write_cursor_use_after_commit: Undefined(FREED), c: C::None;
    read_cursor_double_close: Undefined(FREED), c: C::None;
    env_close_with_read_txn: Undefined(FREED), c: C::None;
    env_close_with_write_txn: Undefined(FREED), c: C::None;
    env_close_with_write_txn_left: Undefined("mdb_env_close while a transaction is alive"), c: C::None;
    env_double_close: Undefined(FREED), c: C::None;
    env_use_after_close: Undefined(FREED), c: C::None;
    dbi_close_after_env_close: Undefined(FREED), c: C::None;
    txn_as_env: Undefined("a handle of another type: handles carry no type tag"), c: C::None;
    env_as_txn: Undefined("a handle of another type: handles carry no type tag"), c: C::None;
    cursor_as_txn: Undefined("a handle of another type: handles carry no type tag"), c: C::None;
    val_after_read_txn: Undefined("a value read after its transaction ended"), c: C::None;
    val_after_env_close: Undefined("a value read after the environment was closed: the map is gone"), c: C::None;
    write_through_val: Undefined("a write into the read-only map: SIGSEGV or SIGBUS"), c: C::None;
    write_through_val_writemap: Undefined("a write into the map, read-only also with MDB_WRITEMAP: SIGSEGV or SIGBUS"), c: C::None;
    // Undefined: threads.
    read_txn_shared_gets: Undefined(THREADS), c: C::None;
    read_txn_shared_cursors: Undefined(THREADS), c: C::None;
    // A parent of another environment. C mixes the two environments.
    parent_of_other_env: prints("mdb_txn_begin(env2, parent of env): EINVAL"), c: C::None;
    // Processes: not in the program.
    fork_child_closes_env: Omitted(FORK), c: C::None;
    fork_child_aborts_txn: Omitted(FORK), c: C::None;
    fork_child_reads: Omitted(FORK), c: C::None;
    fork_child_writes: Omitted(FORK), c: C::None;
};

/// How long a case may run. A case that hangs is killed after this time.
/// The limit is generous because the sanitizer runs are slow.
const TIMEOUT: Duration = Duration::from_secs(120);

/// How a run of a case ended.
struct Run {
    name: String,
    /// `None` if the case was killed after [`TIMEOUT`].
    status: Option<ExitStatus>,
    stdout: String,
    stderr: String,
}

impl std::fmt::Display for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status = self
            .status
            .map_or_else(|| "killed after the timeout".to_owned(), |s| s.to_string());
        write!(
            f,
            "case {}: {status}\n--- stdout:\n{}--- stderr:\n{}",
            self.name, self.stdout, self.stderr
        )
    }
}

impl Run {
    /// The lines the case printed before `done`, joined with `"; "`.
    /// `None` if the case did not run to its end.
    fn printed(&self) -> Option<String> {
        let lines: Vec<&str> = self.stdout.lines().collect();
        let (last, before) = lines.split_last()?;
        (*last == "done").then(|| before.join("; "))
    }

    /// The signal that ended the process. On Windows, Rust's abort fails
    /// fast with `STATUS_STACK_BUFFER_OVERRUN`. That counts as `SIGABRT`
    /// here.
    fn signal(&self) -> Option<i32> {
        let status = self.status?;
        #[cfg(unix)]
        {
            std::os::unix::process::ExitStatusExt::signal(&status)
        }
        #[cfg(windows)]
        {
            (status.code() == Some(0xC000_0409_u32 as i32)).then_some(libc::SIGABRT)
        }
    }

    /// The first line of a sanitizer report on stderr, if there is one.
    /// This matters where the reports do not go to files.
    fn sanitizer_report(&self) -> Option<&str> {
        self.stderr
            .lines()
            .find(|l| l.contains("Sanitizer") && (l.contains("ERROR") || l.contains("WARNING")))
    }
}

/// Runs `exe <name> <dir> [<format>]` in a fresh scratch directory.
fn run(exe: &Path, name: &str, tag: &str, format: Option<u32>) -> Run {
    let dir = builder().scratch(&format!("misuse-{name}-{tag}"));
    let mut cmd = Command::new(exe);
    cmd.arg(name).arg(&dir);
    if let Some(f) = format {
        cmd.arg(f.to_string());
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    // Read both pipes while waiting, so that a full pipe cannot stop it.
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_pipe.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let _ = std::fs::remove_dir_all(&dir);
    Run {
        name: format!("{name} ({tag})"),
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}

/// Runs `cases` in parallel, a few at a time. Returns the failures: for
/// each one a description with the output of the run.
fn run_all<'a>(
    cases: &[&'a Case],
    check: impl Fn(&'a Case, &Run) -> Result<(), String> + Sync,
    one: impl Fn(&'a Case) -> Run + Sync,
) -> Vec<String> {
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(case) = cases.get(i) else { break };
                let run = one(case);
                if let Err(why) = check(case, &run) {
                    failures.lock().unwrap().push(format!("{why}\n{run}"));
                }
            });
        }
    });
    failures.into_inner().unwrap()
}

/// Checks `run` against `expected`, which is a [`Rlmdb::Prints`] or an
/// [`Rlmdb::Aborts`].
fn check(expected: Rlmdb, run: &Run) -> Result<(), String> {
    if let Some(line) = run.sanitizer_report() {
        return Err(format!("sanitizer report: {line}"));
    }
    match expected {
        Rlmdb::Prints(lines) => {
            let printed = run.printed();
            if run.status.is_some_and(|s| s.success()) && printed.as_deref() == Some(lines) {
                Ok(())
            } else {
                Err(format!(
                    "expected it to print {lines:?} and succeed; it printed {:?}",
                    printed.unwrap_or_else(|| run.stdout.lines().collect::<Vec<_>>().join("; "))
                ))
            }
        }
        Rlmdb::Aborts(message) => {
            if run.signal() == Some(libc::SIGABRT) && run.stderr.contains(message) {
                Ok(())
            } else {
                Err(format!("expected SIGABRT and {message:?} on stderr"))
            }
        }
        other => unreachable!("{other:?} is not run"),
    }
}

/// The cases that need a writer mutex that recovers when the thread that
/// holds it exits. They apply only where [`LOCK_OF_THREAD`] is true.
const NEEDS_ROBUST_MUTEX: &[&str] = &["write_txn_commit_on_other_thread"];

/// Whether the writer mutex recovers when the thread that holds it exits.
///
/// It does not under QEMU user emulation, which has no robust futexes.
/// The next writer then waits for ever. `scripts/linux-test.sh` sets
/// `INTEROP_NO_ROBUST_MUTEX` there, for these tests as for the interop
/// tests.
fn robust_mutex() -> bool {
    std::env::var_os("INTEROP_NO_ROBUST_MUTEX").is_none()
}

/// The cases with a defined result for rlmdb that can run on this system.
fn defined() -> Vec<&'static Case> {
    CASES
        .iter()
        .filter(|c| matches!(c.rlmdb, Rlmdb::Prints(_) | Rlmdb::Aborts(_)))
        .filter(|c| {
            let skip = LOCK_OF_THREAD && !robust_mutex() && NEEDS_ROBUST_MUTEX.contains(&c.name);
            if skip {
                eprintln!("SKIPPED {}: the writer mutex is not robust here", c.name);
            }
            !skip
        })
        .collect()
}

/// Runs every defined case against the Rust library on `format`
/// environments.
fn rlmdb_cases(format: u32) {
    let exe = builder().test_program("capi_misuse", Lib::Rust);
    let tag = format!("rust-{format}");
    let cases = defined();
    let failures = run_all(
        &cases,
        |case, run| check(case.rlmdb, run),
        |case| run(&exe, case.name, &tag, Some(format)),
    );
    assert!(
        failures.is_empty(),
        "{} of {} cases failed:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
}

#[test]
fn misuse_rlmdb_09() {
    rlmdb_cases(9);
}

#[test]
fn misuse_rlmdb_10() {
    rlmdb_cases(10);
}

/// Runs the cases that have a C result against C LMDB 0.9, the oracle.
/// The C library is not instrumented in the sanitizer runs.
#[test]
fn misuse_c_oracle() {
    let exe = builder().test_program("capi_misuse", Lib::C);
    let cases: Vec<&Case> = CASES.iter().filter(|c| !matches!(c.c, C::None)).collect();
    let failures = run_all(
        &cases,
        |case, run| {
            let expected = match (case.c, case.rlmdb) {
                (C::Prints(lines), _) => Rlmdb::Prints(lines),
                (C::Same, rlmdb @ (Rlmdb::Prints(_) | Rlmdb::Aborts(_))) => rlmdb,
                _ => panic!("{}: C::Same needs a defined rlmdb result", case.name),
            };
            check(expected, run)
        },
        |case| run(&exe, case.name, "c", None),
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The table and the program list the same cases in the same order,
/// apart from the omitted ones. Every reason is given.
#[test]
fn misuse_table_matches_program() {
    let exe = builder().test_program("capi_misuse", Lib::Rust);
    let out = run_ok(Command::new(&exe).arg("list"));
    let program: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let table: Vec<String> = CASES
        .iter()
        .filter(|c| !matches!(c.rlmdb, Rlmdb::Omitted(_)))
        .map(|c| c.name.to_owned())
        .collect();
    assert_eq!(program, table);
    for case in CASES {
        if let Rlmdb::Undefined(why) | Rlmdb::Defect(why) | Rlmdb::Omitted(why) = case.rlmdb {
            assert!(!why.is_empty(), "{}", case.name);
        }
    }
}

/// Runs the case named in `CAPI_MISUSE_CASE` against the Rust library
/// and prints how it ended. It checks nothing. `CAPI_MISUSE_FORMAT`
/// chooses the format (default 9). Without `CAPI_MISUSE_CASE` the test
/// does nothing.
#[test]
fn run_named_case() {
    let Ok(name) = std::env::var("CAPI_MISUSE_CASE") else {
        return;
    };
    let format = std::env::var("CAPI_MISUSE_FORMAT").map_or(9, |f| f.parse().unwrap());
    let exe = builder().test_program("capi_misuse", Lib::Rust);
    let run = run(&exe, &name, &format!("rust-{format}"), Some(format));
    let entry = CASES.iter().find(|c| c.name == name).map(|c| c.rlmdb);
    eprintln!("table: {entry:?}\n{run}");
}
