//! Robustness of the C API's handle rules, called from Rust through the
//! `rlmdb_capi` rlib (the same functions C programs link against).
//!
//! * A read cursor outlives its transaction safely. After a reset, commit
//!   or abort of the transaction, the cursor is detached: its operations
//!   return `EINVAL` and `mdb_cursor_txn` returns NULL. It stays so until
//!   it is renewed or closed, also after `mdb_txn_renew` of the reset
//!   transaction.
//! * `mdb_txn_begin` with a parent of another environment returns
//!   `EINVAL`.
//! * A comparison function that calls back into the library with the
//!   transaction being written gets `EINVAL`, and the operation completes.
//! * The same holds for the comparison function that `mdb_txn_commit`
//!   calls. That is the main database's, when the commit writes the
//!   records of named databases.
//! * A comparison function that frees a handle the running operation uses
//!   (`mdb_txn_abort`, `mdb_txn_commit`, `mdb_cursor_close`) aborts the
//!   process with a message. Without that, the handle would be used
//!   after it was freed. This also holds during `mdb_txn_commit`.
//! * A callback that unwinds aborts the process where the library called
//!   it, with the message of rlmdb. The signal is the same whatever the
//!   platform, toolchain and optimisation level. On Windows it is an exit
//!   code. Here the callback is a Rust panic, which stands in for a C++
//!   exception: the callback types are `extern "C-unwind"`. The test
//!   covers a comparison function called by the core and by `mdb_cmp`,
//!   and the message function of `mdb_reader_list`.
//!
//!   Relying on the abort-on-unwind of the `extern "C"` functions
//!   themselves made the process die however the unwinder ends a search
//!   that a frame of the caller stops. With MinGW-w64 at opt-level 1 that
//!   was exit code 3 from its C runtime.
//!
//! The aborting cases run in a child process. The test binary re-runs
//! itself with `ROBUST_CAPI_CHILD=<scenario>`. The parent makes the
//! directory of the child's environment and removes it after the child
//! has ended.

use std::ffi::CString;
use std::os::raw::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};

use tempfile::TempDir;

use rlmdb::consts::*;
use rlmdb_capi::cursor::*;
use rlmdb_capi::dbi::*;
use rlmdb_capi::env::*;
use rlmdb_capi::txn::*;
use rlmdb_capi::write::*;
use rlmdb_capi::{MDB_cursor, MDB_env, MDB_txn, MDB_val, Profile};

/// The variable that names the directory for the environment of a child
/// process.
///
/// The parent makes the directory and removes it after the child has
/// ended. The child cannot remove it itself, because it aborts.
const CHILD_DIR: &str = "ROBUST_CAPI_DIR";

/// A new directory for the environment of one test. It is removed when
/// dropped.
///
/// It is under `$RLMDB_TEST_SCRATCH` if that is set, which CI points at a
/// file system in memory. Else it is under `target/tmp`. No test here
/// copies an environment, so none of them needs a disk.
fn scratch(name: &str) -> TempDir {
    let root = match std::env::var_os("RLMDB_TEST_SCRATCH") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(env!("CARGO_TARGET_TMPDIR")),
    };
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix(&format!("robust-capi-{name}-"))
        .tempdir_in(root)
        .unwrap()
}

fn val(bytes: &[u8]) -> MDB_val {
    MDB_val {
        mv_size: bytes.len(),
        mv_data: bytes.as_ptr() as *mut _,
    }
}

fn empty() -> MDB_val {
    MDB_val {
        mv_size: 0,
        mv_data: ptr::null_mut(),
    }
}

/// An open environment with a named database holding `keys`.
struct Fixture {
    env: *mut MDB_env,
    dbi: u32,
    /// The directory of the environment, if the fixture owns it. It is
    /// removed after the environment is closed. A child process uses the
    /// directory of its parent, which removes it ([`CHILD_DIR`]).
    _dir: Option<TempDir>,
}

impl Fixture {
    /// A fixture in a new directory of its own.
    fn new(name: &str, keys: &[&[u8]]) -> Fixture {
        let dir = scratch(name);
        let mut f = Fixture::open(dir.path(), keys);
        f._dir = Some(dir);
        f
    }

    /// A fixture in `dir`, which the caller removes.
    fn open(dir: &Path, keys: &[&[u8]]) -> Fixture {
        let path = CString::new(dir.to_str().unwrap()).unwrap();
        let mut env = ptr::null_mut();
        let mut txn = ptr::null_mut();
        let mut dbi = 0;
        // SAFETY: the lmdb.h contract: valid output pointers, live handles.
        unsafe {
            assert_eq!(env_create(Profile::Rlmdb, &mut env), 0);
            assert_eq!(mdb_env_set_maxdbs(env, 4), 0);
            assert_eq!(mdb_env_open(env, path.as_ptr(), MDB_NOSYNC, 0o644), 0);
            assert_eq!(mdb_txn_begin(env, ptr::null_mut(), 0, &mut txn), 0);
            let name = CString::new("db").unwrap();
            assert_eq!(mdb_dbi_open(txn, name.as_ptr(), MDB_CREATE, &mut dbi), 0);
            for k in keys {
                let (mut kv, mut dv) = (val(k), val(b"data"));
                assert_eq!(mdb_put(txn, dbi, &mut kv, &mut dv, 0), 0);
            }
            assert_eq!(mdb_txn_commit(txn), 0);
        }
        Fixture {
            env,
            dbi,
            _dir: None,
        }
    }

    fn begin(&self, flags: u32) -> *mut MDB_txn {
        let mut txn = ptr::null_mut();
        // SAFETY: live environment, valid output pointer.
        assert_eq!(
            unsafe { mdb_txn_begin(self.env, ptr::null_mut(), flags, &mut txn) },
            0
        );
        txn
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: every transaction of the fixture has ended.
        unsafe { mdb_env_close(self.env) };
        // The directory is removed after this, when the fields drop.
    }
}

/// The handles that the comparison functions below act on. The aborting
/// scenarios run one per process at a time. The others use their own.
static TXN: AtomicPtr<MDB_txn> = AtomicPtr::new(ptr::null_mut());
static CURSOR: AtomicPtr<MDB_cursor> = AtomicPtr::new(ptr::null_mut());
static REENTRANT_RC: AtomicI32 = AtomicI32::new(0);
/// A test sets this to make a comparison function call back into the
/// library once. The functions below that check it are also called before
/// the operation under test, and must not call back then.
static ARMED: AtomicBool = AtomicBool::new(false);
/// The two return codes `cmp_reenters_commit` got back: from `mdb_stat`,
/// and from the `mdb_txn_begin` of a child.
static COMMIT_RCS: [AtomicI32; 2] = [AtomicI32::new(-1), AtomicI32::new(-1)];

fn order(a: *const MDB_val, b: *const MDB_val) -> c_int {
    // SAFETY: the library passes two valid values.
    let (a, b) = unsafe {
        (
            std::slice::from_raw_parts((*a).mv_data as *const u8, (*a).mv_size),
            std::slice::from_raw_parts((*b).mv_data as *const u8, (*b).mv_size),
        )
    };
    a.cmp(b) as c_int
}

unsafe extern "C-unwind" fn cmp_reads_back(a: *const MDB_val, b: *const MDB_val) -> c_int {
    let txn = TXN.load(Ordering::SeqCst);
    let (mut k, mut d) = (val(b"k1"), empty());
    // SAFETY: TXN is a live handle while the test runs.
    let rc = unsafe { mdb_get(txn, 2, &mut k, &mut d) };
    REENTRANT_RC.store(rc, Ordering::SeqCst);
    order(a, b)
}

unsafe extern "C-unwind" fn cmp_aborts_txn(a: *const MDB_val, b: *const MDB_val) -> c_int {
    // SAFETY: deliberately wrong: frees the transaction being written.
    unsafe { mdb_txn_abort(TXN.load(Ordering::SeqCst)) };
    order(a, b)
}

unsafe extern "C-unwind" fn cmp_reenters_commit(a: *const MDB_val, b: *const MDB_val) -> c_int {
    if ARMED.swap(false, Ordering::SeqCst) {
        let txn = TXN.load(Ordering::SeqCst);
        // SAFETY: TXN is a live handle while the test runs.
        unsafe {
            let mut st = std::mem::zeroed();
            COMMIT_RCS[0].store(mdb_stat(txn, MAIN_DBI, &mut st), Ordering::SeqCst);
            let (env, mut child) = (mdb_txn_env(txn), ptr::null_mut());
            COMMIT_RCS[1].store(mdb_txn_begin(env, txn, 0, &mut child), Ordering::SeqCst);
        }
    }
    order(a, b)
}

unsafe extern "C-unwind" fn cmp_aborts_armed_txn(a: *const MDB_val, b: *const MDB_val) -> c_int {
    if ARMED.swap(false, Ordering::SeqCst) {
        // SAFETY: deliberately wrong: frees the transaction being
        // committed.
        unsafe { mdb_txn_abort(TXN.load(Ordering::SeqCst)) };
    }
    order(a, b)
}

/// Begins a write transaction of `f` whose commit calls `cmp`.
///
/// `cmp` becomes the comparison function of the main database. The
/// transaction creates a named database with one item. Its commit then
/// writes the record of that database into the main database, and for
/// that it calls `cmp`.
///
/// # Safety
///
/// `cmp` must be a valid comparison function for the main database.
unsafe fn txn_comparing_at_commit(f: &Fixture, cmp: rlmdb_capi::MDB_cmp_func) -> *mut MDB_txn {
    let txn = f.begin(0);
    let (mut dbi, name) = (0, CString::new("x").unwrap());
    let (mut k, mut d) = (val(b"k"), val(b"v"));
    // SAFETY: lmdb.h contract.
    unsafe {
        assert_eq!(mdb_set_compare(txn, MAIN_DBI, Some(cmp)), 0);
        assert_eq!(mdb_dbi_open(txn, name.as_ptr(), MDB_CREATE, &mut dbi), 0);
        assert_eq!(mdb_put(txn, dbi, &mut k, &mut d, 0), 0);
    }
    txn
}

unsafe extern "C-unwind" fn cmp_commits_txn(a: *const MDB_val, b: *const MDB_val) -> c_int {
    // SAFETY: deliberately wrong: frees the transaction being read.
    unsafe { mdb_txn_commit(TXN.load(Ordering::SeqCst)) };
    order(a, b)
}

unsafe extern "C-unwind" fn cmp_closes_cursor(a: *const MDB_val, b: *const MDB_val) -> c_int {
    // SAFETY: deliberately wrong: frees the cursor being used.
    unsafe { mdb_cursor_close(CURSOR.load(Ordering::SeqCst)) };
    order(a, b)
}

unsafe extern "C-unwind" fn cmp_resets_txn(a: *const MDB_val, b: *const MDB_val) -> c_int {
    // SAFETY: TXN is live; resetting a transaction in use does nothing.
    unsafe { mdb_txn_reset(TXN.load(Ordering::SeqCst)) };
    order(a, b)
}

unsafe extern "C-unwind" fn cmp_panics(_: *const MDB_val, _: *const MDB_val) -> c_int {
    panic!("comparator unwinds");
}

unsafe extern "C-unwind" fn msg_panics(_: *const std::os::raw::c_char, _: *mut c_void) -> c_int {
    panic!("message function unwinds");
}

#[test]
fn robust_read_cursor_outlives_its_transaction() {
    let f = Fixture::new("cursor", &[b"a", b"b", b"c"]);
    let (mut k, mut d) = (empty(), empty());
    // SAFETY: lmdb.h contract. The cursor is used after its transaction
    // ended on purpose. That is allowed for read cursors: renew or close.
    unsafe {
        let txn = f.begin(MDB_RDONLY);
        let mut c = ptr::null_mut();
        assert_eq!(mdb_cursor_open(txn, f.dbi, &mut c), 0);
        assert_eq!(mdb_cursor_get(c, &mut k, &mut d, MDB_FIRST), 0);
        // Reset: the cursor is detached (C: MDB_BAD_TXN).
        mdb_txn_reset(txn);
        assert_eq!(mdb_cursor_get(c, &mut k, &mut d, MDB_NEXT), libc::EINVAL);
        assert!(mdb_cursor_txn(c).is_null());
        assert_eq!(mdb_cursor_dbi(c), f.dbi);
        // Renewed: the cursor stays detached until mdb_cursor_renew.
        assert_eq!(mdb_txn_renew(txn), 0);
        assert_eq!(mdb_cursor_get(c, &mut k, &mut d, MDB_FIRST), libc::EINVAL);
        assert!(mdb_cursor_txn(c).is_null());
        assert_eq!(mdb_cursor_renew(txn, c), 0);
        assert_eq!(mdb_cursor_txn(c), txn);
        assert_eq!(mdb_cursor_get(c, &mut k, &mut d, MDB_FIRST), 0);
        // Ended: detached, EINVAL everywhere, no transaction.
        assert_eq!(mdb_txn_commit(txn), 0);
        assert_eq!(mdb_cursor_get(c, &mut k, &mut d, MDB_NEXT), libc::EINVAL);
        let mut n = 0usize;
        assert_eq!(
            mdb_cursor_count(c, &mut n),
            rlmdb::MdbError::Incompatible.to_err_code()
        );
        assert!(mdb_cursor_txn(c).is_null());
        // Renew onto a new transaction, then abort that one and close.
        let txn2 = f.begin(MDB_RDONLY);
        assert_eq!(mdb_cursor_renew(txn2, c), 0);
        let mut key = val(b"b");
        assert_eq!(mdb_cursor_get(c, &mut key, &mut d, MDB_SET_KEY), 0);
        assert_eq!(
            std::slice::from_raw_parts(key.mv_data as *const u8, key.mv_size),
            b"b"
        );
        mdb_txn_abort(txn2);
        assert_eq!(
            mdb_cursor_get(c, &mut k, &mut d, MDB_GET_CURRENT),
            libc::EINVAL
        );
        mdb_cursor_close(c);
    }
}

#[test]
fn robust_parent_of_another_environment_is_refused() {
    let (f1, f2) = (
        Fixture::new("parent1", &[b"a"]),
        Fixture::new("parent2", &[b"b"]),
    );
    // SAFETY: lmdb.h contract, apart from the parent of another
    // environment, which is refused.
    unsafe {
        let parent = f1.begin(0);
        for flags in [0, MDB_RDONLY] {
            let mut child = ptr::null_mut();
            assert_eq!(
                mdb_txn_begin(f2.env, parent, flags, &mut child),
                libc::EINVAL
            );
            assert!(child.is_null());
        }
        // The parent is still usable and has no child; the other
        // environment's writer lock is free.
        let (mut k, mut d) = (val(b"k"), val(b"v"));
        assert_eq!(mdb_put(parent, f1.dbi, &mut k, &mut d, 0), 0);
        let mut child = ptr::null_mut();
        assert_eq!(mdb_txn_begin(f1.env, parent, 0, &mut child), 0);
        assert_eq!(mdb_txn_commit(child), 0);
        assert_eq!(mdb_txn_commit(parent), 0);
        let other = f2.begin(0);
        mdb_txn_abort(other);
    }
}

#[test]
fn robust_reentrant_read_gets_einval() {
    let f = Fixture::new("reentrant", &[b"k1", b"k3"]);
    // SAFETY: lmdb.h contract.
    unsafe {
        let txn = f.begin(0);
        TXN.store(txn, Ordering::SeqCst);
        assert_eq!(f.dbi, 2);
        assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_reads_back)), 0);
        let (mut k, mut d) = (val(b"k2"), val(b"v"));
        assert_eq!(mdb_put(txn, f.dbi, &mut k, &mut d, 0), 0);
        assert_eq!(REENTRANT_RC.load(Ordering::SeqCst), libc::EINVAL);
        // Reset of a write transaction from a callback: ignored.
        assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_resets_txn)), 0);
        let (mut k, mut d) = (val(b"k4"), val(b"v"));
        assert_eq!(mdb_put(txn, f.dbi, &mut k, &mut d, 0), 0);
        assert_eq!(mdb_txn_commit(txn), 0);
        TXN.store(ptr::null_mut(), Ordering::SeqCst);
    }
}

#[test]
fn robust_reentrant_call_during_commit_gets_einval() {
    let f = Fixture::new("reentrant-commit", &[b"k1"]);
    // SAFETY: lmdb.h contract.
    unsafe {
        let txn = txn_comparing_at_commit(&f, cmp_reenters_commit);
        TXN.store(txn, Ordering::SeqCst);
        ARMED.store(true, Ordering::SeqCst);
        assert_eq!(mdb_txn_commit(txn), 0);
        assert!(!ARMED.load(Ordering::SeqCst), "the commit compared nothing");
        TXN.store(ptr::null_mut(), Ordering::SeqCst);
        // mdb_stat and a child's begin from the comparison function.
        assert_eq!(COMMIT_RCS[0].load(Ordering::SeqCst), libc::EINVAL);
        assert_eq!(COMMIT_RCS[1].load(Ordering::SeqCst), libc::EINVAL);
        // The commit is complete.
        let rtxn = f.begin(MDB_RDONLY);
        let (mut dbi, name) = (0, CString::new("x").unwrap());
        assert_eq!(mdb_dbi_open(rtxn, name.as_ptr(), 0, &mut dbi), 0);
        let (mut k, mut d) = (val(b"k"), empty());
        assert_eq!(mdb_get(rtxn, dbi, &mut k, &mut d), 0);
        mdb_txn_abort(rtxn);
    }
}

/// The aborting scenarios, run in a child process.
fn child_scenario(name: &str) {
    let dir = std::env::var_os(CHILD_DIR).expect(CHILD_DIR);
    let f = Fixture::open(Path::new(&dir), &[b"a", b"c"]);
    // SAFETY: lmdb.h contract, except for what the comparator does.
    unsafe {
        let (mut k, mut d) = (val(b"b"), val(b"v"));
        match name {
            "txn_abort" => {
                let txn = f.begin(0);
                TXN.store(txn, Ordering::SeqCst);
                assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_aborts_txn)), 0);
                mdb_put(txn, f.dbi, &mut k, &mut d, 0);
            }
            "txn_abort_in_commit" => {
                let txn = txn_comparing_at_commit(&f, cmp_aborts_armed_txn);
                TXN.store(txn, Ordering::SeqCst);
                ARMED.store(true, Ordering::SeqCst);
                mdb_txn_commit(txn);
            }
            "txn_commit_read" => {
                let txn = f.begin(MDB_RDONLY);
                TXN.store(txn, Ordering::SeqCst);
                assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_commits_txn)), 0);
                mdb_get(txn, f.dbi, &mut k, &mut d);
            }
            "write_cursor_close" => {
                let txn = f.begin(0);
                let mut c = ptr::null_mut();
                assert_eq!(mdb_cursor_open(txn, f.dbi, &mut c), 0);
                CURSOR.store(c, Ordering::SeqCst);
                assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_closes_cursor)), 0);
                mdb_cursor_put(c, &mut k, &mut d, 0);
            }
            "read_cursor_close" => {
                let txn = f.begin(MDB_RDONLY);
                // A cursor opened before would use it as well, as in C.
                assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_closes_cursor)), 0);
                let mut c = ptr::null_mut();
                assert_eq!(mdb_cursor_open(txn, f.dbi, &mut c), 0);
                CURSOR.store(c, Ordering::SeqCst);
                mdb_cursor_get(c, &mut k, &mut d, MDB_SET);
            }
            "panic" => {
                let txn = f.begin(0);
                assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_panics)), 0);
                mdb_put(txn, f.dbi, &mut k, &mut d, 0);
            }
            "panic_mdb_cmp" => {
                let txn = f.begin(0);
                assert_eq!(mdb_set_compare(txn, f.dbi, Some(cmp_panics)), 0);
                mdb_cmp(txn, f.dbi, &k, &d);
            }
            "panic_reader_list" => {
                mdb_reader_list(f.env, Some(msg_panics), ptr::null_mut());
            }
            _ => unreachable!(),
        }
    }
    // Reaching this line is the failure: the operation should have aborted.
    eprintln!("ROBUST_CAPI_CHILD survived");
    std::process::exit(3);
}

/// Entry point of the child process. It does nothing in a normal run.
#[test]
fn robust_child_entry() {
    if let Ok(name) = std::env::var("ROBUST_CAPI_CHILD") {
        child_scenario(&name);
    }
}

/// How a child process of [`run_child`] ended.
struct ChildEnd {
    /// The scenario.
    name: String,
    /// [`abort_signal`] of its status.
    signal: Option<i32>,
    /// Its exit status.
    status: std::process::ExitStatus,
    /// What it wrote on stderr.
    stderr: String,
}

impl std::fmt::Display for ChildEnd {
    /// For failure messages: the scenario, the exit status and stderr. The
    /// exit code is also given in hex, for Windows status codes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = self
            .status
            .code()
            .map_or_else(|| "none".to_owned(), |c| format!("{:#010x}", c as u32));
        write!(
            f,
            "child {}: {} (exit code {code}), stderr:\n{}",
            self.name, self.status, self.stderr
        )
    }
}

/// Runs scenario `name` of [`child_scenario`] in a child process. The
/// directory of its environment is removed when the child has ended.
fn run_child(name: &str) -> ChildEnd {
    let dir = scratch(name);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "robust_child_entry",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("ROBUST_CAPI_CHILD", name)
        .env(CHILD_DIR, dir.path())
        .output()
        .unwrap();
    ChildEnd {
        name: name.to_owned(),
        signal: abort_signal(&out.status),
        status: out.status,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// The signal that ended the process (Unix).
#[cfg(unix)]
fn abort_signal(status: &std::process::ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

/// `SIGABRT` if the process ended the way an aborting Rust program ends on
/// Windows. `std::process::abort` fails fast there, which exits with
/// `STATUS_STACK_BUFFER_OVERRUN` (`0xC0000409`).
#[cfg(windows)]
fn abort_signal(status: &std::process::ExitStatus) -> Option<i32> {
    (status.code() == Some(0xC000_0409_u32 as i32)).then_some(libc::SIGABRT)
}

#[test]
fn robust_callback_freeing_its_handle_aborts() {
    for name in [
        "txn_abort",
        "txn_abort_in_commit",
        "txn_commit_read",
        "write_cursor_close",
        "read_cursor_close",
    ] {
        let child = run_child(name);
        assert_eq!(child.signal, Some(libc::SIGABRT), "{child}");
        assert!(
            child.stderr.contains(
                "called on a handle that is in use (by another thread, \
                 or by the operation whose callback made this call) or already freed; \
                 aborting"
            ),
            "{child}"
        );
    }
}

/// A callback that unwinds (here a Rust panic) aborts the process where
/// the library called it (`callback::call` of `rlmdb_capi`). The signal or
/// exit code is the same on every platform and toolchain, whatever the
/// frames of the caller say. The test covers the comparator of the core,
/// `mdb_cmp`, and the message function of `mdb_reader_list`.
#[test]
fn robust_unwinding_callback_aborts_at_the_boundary() {
    for (name, message, callback) in [
        ("panic", "comparator unwinds", "a comparison function"),
        (
            "panic_mdb_cmp",
            "comparator unwinds",
            "a comparison function",
        ),
        (
            "panic_reader_list",
            "message function unwinds",
            "the message function of mdb_reader_list",
        ),
    ] {
        let child = run_child(name);
        assert_eq!(child.signal, Some(libc::SIGABRT), "{child}");
        assert!(child.stderr.contains(message), "{child}");
        let aborted = format!("rlmdb: {callback} unwound into the library; aborting");
        assert!(child.stderr.contains(&aborted), "{child}");
    }
}
