//! Write transactions and threads in the C API.
//!
//! The tests call the C API from Rust through the `rlmdb_capi` rlib, which
//! holds the functions C programs link against. They run on LMDB 0.9 and
//! 1.0 environments, with and without `MDB_NOLOCK`.
//!
//! **A second write transaction on one thread.** A thread has a write
//! transaction open and begins another one in the same environment handle.
//!
//! * `mdb_txn_begin` returns `EDEADLK`. C waits for ever.
//! * A read-only transaction and a nested one still begin.
//! * A write transaction on another thread waits for the first, as before.
//! * Once the first transaction has ended, the thread may begin another.
//!   An `mdb_txn_prepare` with nothing to write also ends it.
//!
//! **Other calls that wait for the writer lock, on the same thread.** They
//! also return `EDEADLK`, and C waits for ever:
//!
//! * `mdb_env_rollback`,
//! * the copy functions without `MDB_CP_COMPACT`,
//! * `mdb_env_incr_dump` and `mdb_env_incr_dumpfd`.
//!
//! A compacting copy takes no lock and works. On Windows, with a lock
//! file, a plain copy and a dump work too, as in C. On another thread, the
//! calls wait for the write transaction and then work.
//!
//! **A write transaction ended on another thread.** This is refused where
//! the writer lock belongs to the thread that took it (`LOCK_OF_THREAD`),
//! in an environment with a lock file.
//!
//! * `mdb_txn_commit` returns `EPERM` and ends the transaction, as every
//!   failed commit does. Nothing is committed. The lock stays held by the
//!   thread that began the transaction. That thread's next write
//!   transaction gets `EDEADLK`, and other threads wait until it exits.
//! * `mdb_txn_prepare` returns `EPERM`, and the transaction stays open for
//!   its own thread.
//! * On the other systems and with `MDB_NOLOCK`, both calls work, as in C.
//! * Nested transactions end on any thread.
//!
//! **The texts** that `mdb_strerror` returns for both codes.
//!
//! One case is in `capi_misuse.rs` instead: `mdb_txn_abort` on the wrong
//! thread, which aborts the process where the lock belongs to the thread.

mod common;

use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::raw::{c_int, c_uint};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use rlmdb::consts::*;
use rlmdb_capi::cursor::{mdb_cursor_open, mdb_get};
use rlmdb_capi::env::*;
use rlmdb_capi::format::rlmdb_env_set_format;
use rlmdb_capi::txn::*;
use rlmdb_capi::v10::{
    mdb_env_incr_dump, mdb_env_incr_dumpfd, mdb_env_incr_loadfd, mdb_env_rollback, mdb_txn_prepare,
};
use rlmdb_capi::version::mdb_strerror;
use rlmdb_capi::write::*;
use rlmdb_capi::{mdb_filehandle_t, MDB_env, MDB_txn, MDB_val, Profile};

use common::builder;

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

/// A handle that a test moves to another thread. The C API allows that,
/// but the C types are not `Send`.
struct Moved<T>(*mut T);
impl<T> Clone for Moved<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Moved<T> {}
// SAFETY: the tests use a moved handle on one thread at a time.
unsafe impl<T> Send for Moved<T> {}

impl<T> Moved<T> {
    /// The handle. This is a method so that a closure captures the whole
    /// `Moved`, not only the pointer inside it.
    fn ptr(self) -> *mut T {
        self.0
    }
}

/// Runs `f` on a new thread and returns its result.
fn on_other_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::spawn(f).join().unwrap()
}

/// An open environment: LMDB `format` (9 or 10), with `flags`.
struct Env {
    env: *mut MDB_env,
}

impl Env {
    fn open(name: &str, format: c_uint, flags: c_uint) -> Env {
        let dir = builder().scratch(&format!("{name}-{format}-{flags:x}"));
        let path = CString::new(dir.to_str().unwrap()).unwrap();
        let mut env = ptr::null_mut();
        // SAFETY: the lmdb.h contract: valid output pointers, live handles.
        unsafe {
            assert_eq!(env_create(Profile::Rlmdb, &mut env), 0);
            assert_eq!(rlmdb_env_set_format(env, format), 0);
            assert_eq!(
                mdb_env_open(env, path.as_ptr(), flags | MDB_NOSYNC, 0o644),
                0
            );
        }
        Env { env }
    }

    fn try_begin(&self, parent: *mut MDB_txn, flags: c_uint) -> Result<*mut MDB_txn, c_int> {
        try_begin(self.env, parent, flags)
    }

    fn begin(&self, flags: c_uint) -> *mut MDB_txn {
        self.try_begin(ptr::null_mut(), flags).unwrap()
    }

    /// The value of `key` in a new read transaction.
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let txn = self.begin(MDB_RDONLY);
        let mut k = val(key);
        let mut d = val(b"");
        // SAFETY: live transaction, valid MDB_vals.
        let rc = unsafe { mdb_get(txn, 1, &mut k, &mut d) };
        let found = (rc == 0).then(|| {
            // SAFETY: mdb_get returned d pointing at d.mv_size bytes of the
            // map, valid while the transaction lives.
            unsafe { std::slice::from_raw_parts(d.mv_data as *const u8, d.mv_size) }.to_vec()
        });
        assert!(rc == 0 || rc == MDB_NOTFOUND, "mdb_get: {rc}");
        // SAFETY: live transaction, not used afterwards.
        unsafe { mdb_txn_abort(txn) };
        found
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // SAFETY: every transaction of the environment has ended.
        unsafe { mdb_env_close(self.env) };
    }
}

/// `mdb_txn_begin` in `env`.
fn try_begin(
    env: *mut MDB_env,
    parent: *mut MDB_txn,
    flags: c_uint,
) -> Result<*mut MDB_txn, c_int> {
    let mut txn = ptr::null_mut();
    // SAFETY: live handles, valid output pointer.
    match unsafe { mdb_txn_begin(env, parent, flags, &mut txn) } {
        0 => Ok(txn),
        rc => Err(rc),
    }
}

fn val(bytes: &[u8]) -> MDB_val {
    MDB_val {
        mv_size: bytes.len(),
        mv_data: bytes.as_ptr() as *mut _,
    }
}

fn put(txn: *mut MDB_txn, key: &[u8], data: &[u8]) {
    let (mut k, mut d) = (val(key), val(data));
    // SAFETY: live transaction, valid MDB_vals.
    assert_eq!(unsafe { mdb_put(txn, 1, &mut k, &mut d, 0) }, 0);
}

/// Every combination the tests run: both formats, with and without a
/// lock file.
fn each_env(name: &str, f: impl Fn(&Env, bool)) {
    for format in [9, 10] {
        for flags in [0, MDB_NOLOCK] {
            let env = Env::open(name, format, flags);
            f(&env, flags & MDB_NOLOCK == 0);
        }
    }
}

#[test]
fn second_write_txn_on_one_thread_is_refused() {
    each_env("twice", |env, _| {
        let t1 = env.begin(0);
        put(t1, b"k", b"1");
        assert_eq!(env.try_begin(ptr::null_mut(), 0), Err(libc::EDEADLK));
        assert_eq!(WRITE_TXN_OPEN_ON_THIS_THREAD, libc::EDEADLK);
        // A read-only transaction and a nested one are fine.
        let r = env.begin(MDB_RDONLY);
        let child = env.try_begin(t1, 0).unwrap();
        put(child, b"c", b"1");
        // SAFETY: live handles, not used afterwards.
        unsafe {
            mdb_txn_abort(r);
            assert_eq!(mdb_txn_commit(child), 0);
            assert_eq!(mdb_txn_commit(t1), 0);
        }
        assert_eq!(env.get(b"c").as_deref(), Some(&b"1"[..]));
        // Once it has ended, the thread may begin another one.
        let t2 = env.begin(0);
        // SAFETY: live handle, not used afterwards.
        unsafe { mdb_txn_abort(t2) };
        let t3 = env.begin(0);
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(t3) }, 0);
    });
}

#[test]
fn second_write_txn_after_an_ending_prepare() {
    each_env("prepare", |env, _| {
        // A prepare with nothing to write ends the transaction and
        // releases the writer lock. Its handle stays until the commit.
        let ended = env.begin(0);
        // SAFETY: live handle.
        assert_eq!(unsafe { mdb_txn_prepare(ended) }, 0);
        let t2 = env.begin(0);
        put(t2, b"k", b"2");
        // Freeing the handle of the ended transaction must not clear the
        // record of the new one. A third write transaction on this thread
        // is still refused.
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(ended) }, 0);
        assert_eq!(env.try_begin(ptr::null_mut(), 0), Err(libc::EDEADLK));
        // After a prepare that keeps the writer lock, a second write
        // transaction is still refused.
        // SAFETY: live handle.
        assert_eq!(unsafe { mdb_txn_prepare(t2) }, 0);
        assert_eq!(env.try_begin(ptr::null_mut(), 0), Err(libc::EDEADLK));
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(t2) }, 0);
        assert_eq!(env.get(b"k").as_deref(), Some(&b"2"[..]));
        let t3 = env.begin(0);
        // SAFETY: live handle, not used afterwards.
        unsafe { mdb_txn_abort(t3) };
    });
}

#[test]
fn write_txn_on_another_thread_waits() {
    each_env("waits", |env, _| {
        let t1 = env.begin(0);
        put(t1, b"k", b"main");
        let e = Moved(env.env);
        let (tx, rx) = std::sync::mpsc::channel();
        let other = std::thread::spawn(move || {
            let mut txn = ptr::null_mut();
            // SAFETY: live environment, valid output pointer.
            let rc = unsafe { mdb_txn_begin(e.ptr(), ptr::null_mut(), 0, &mut txn) };
            tx.send(rc).unwrap();
            if rc == 0 {
                put(txn, b"k", b"other");
                // SAFETY: live handle, not used afterwards.
                assert_eq!(unsafe { mdb_txn_commit(txn) }, 0);
            }
        });
        // The other thread waits for this one's transaction.
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(t1) }, 0);
        assert_eq!(rx.recv_timeout(Duration::from_secs(60)), Ok(0));
        other.join().unwrap();
        assert_eq!(env.get(b"k").as_deref(), Some(&b"other"[..]));
    });
}

/// The calls that take the writer lock for a moment, on the thread of an
/// open write transaction: rollback, plain copies and incremental dumps.
#[test]
fn writer_lock_calls_on_the_writer_thread_are_refused() {
    for format in [9, 10] {
        for flags in [0, MDB_NOLOCK] {
            let env = Env::open("lockcalls", format, flags);
            let out = builder().disk_scratch(&format!("lockcalls-{format}-{flags:x}"));
            writer_lock_calls(&env, format == 10, flags & MDB_NOLOCK == 0, &out);
        }
    }
}

/// [`writer_lock_calls_on_the_writer_thread_are_refused`] for one
/// environment. `out` is an empty directory for the copies and dumps.
fn writer_lock_calls(env: &Env, v10: bool, lock_file: bool, out: &Path) {
    let t1 = env.begin(0);
    put(t1, b"k", b"1");
    // SAFETY: live handle, not used afterwards.
    assert_eq!(unsafe { mdb_txn_commit(t1) }, 0);

    let t2 = env.begin(0);
    put(t2, b"k", b"2");
    // SAFETY: live handle.
    let t2_id = unsafe { mdb_txn_id(t2) };
    on_writer_thread(env, v10, lock_file, &out.join("open"), t2_id);
    // A prepared transaction still holds the writer lock.
    // SAFETY: live handle.
    assert_eq!(unsafe { mdb_txn_prepare(t2) }, 0);
    on_writer_thread(env, v10, lock_file, &out.join("prepared"), t2_id);

    // Another thread waits for the lock, and then copies.
    let e = Moved(env.env);
    let target = c_path(&out.join("other-thread"));
    std::fs::create_dir(out.join("other-thread")).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let other = std::thread::spawn(move || {
        // SAFETY: live environment, NUL-terminated path.
        tx.send(unsafe { mdb_env_copy(e.ptr(), target.as_ptr()) })
            .unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    // SAFETY: live handle, not used afterwards.
    assert_eq!(unsafe { mdb_txn_commit(t2) }, 0);
    assert_eq!(rx.recv_timeout(Duration::from_secs(60)), Ok(0));
    other.join().unwrap();
    assert!(out.join("other-thread").join("data.mdb").exists());

    // Once the transaction has ended, its thread may roll it back.
    // SAFETY: live environment.
    assert_eq!(unsafe { mdb_env_rollback(env.env, t2_id) }, 0);
    assert_eq!(env.get(b"k").as_deref(), Some(&b"1"[..]));
}

/// Checks the calls on the thread that holds the writer lock, through the
/// write transaction `txn_id`. They write into the new directory `dir`.
///
/// The rollback is always refused. A plain copy and a dump are refused
/// too, and create nothing. The exception is Windows with a lock file.
/// There the writer lock is a mutex that its owner may lock again, so
/// they work, as in C.
fn on_writer_thread(env: &Env, v10: bool, lock_file: bool, dir: &Path, txn_id: usize) {
    const DEADLK: c_int = libc::EDEADLK;
    let copy_rc = if cfg!(windows) && lock_file {
        0
    } else {
        DEADLK
    };
    // An LMDB 0.9 environment has no incremental dump. ENOTSUP comes
    // first, because such a dump takes no lock.
    let dump_rc = if v10 { copy_rc } else { libc::ENOTSUP };
    std::fs::create_dir_all(dir).unwrap();
    let new_dir = |name: &str| {
        std::fs::create_dir(dir.join(name)).unwrap();
        c_path(&dir.join(name))
    };
    let new_file = |name: &str| File::create(dir.join(name)).unwrap();
    let (copy, copy2) = (new_dir("copy"), new_dir("copy2"));
    let (copyfd, copyfd2, dumpfd) = (new_file("copyfd"), new_file("copyfd2"), new_file("dumpfd"));
    let load = new_file("load");
    let dump = c_path(&dir.join("dump"));
    let e = env.env;
    // SAFETY: live environment, NUL-terminated paths, open descriptors.
    unsafe {
        assert_eq!(mdb_env_rollback(e, txn_id), DEADLK);
        assert_eq!(mdb_env_copy(e, copy.as_ptr()), copy_rc);
        assert_eq!(mdb_env_copy2(e, copy2.as_ptr(), 0), copy_rc);
        assert_eq!(mdb_env_copyfd(e, handle_of(&copyfd)), copy_rc);
        assert_eq!(mdb_env_copyfd2(e, handle_of(&copyfd2), 0), copy_rc);
        assert_eq!(mdb_env_incr_dump(e, dump.as_ptr(), 0), dump_rc);
        assert_eq!(mdb_env_incr_dumpfd(e, handle_of(&dumpfd), 0), dump_rc);
        if v10 {
            // Unchanged: the load refuses any open write transaction.
            assert_eq!(mdb_env_incr_loadfd(e, handle_of(&load)), libc::EBUSY);
        }
    }
    let copied = copy_rc == 0;
    assert_eq!(dir.join("copy").join("data.mdb").exists(), copied);
    assert_eq!(dir.join("copy2").join("data.mdb").exists(), copied);
    assert_eq!(copyfd.metadata().unwrap().len() > 0, copied);
    assert_eq!(copyfd2.metadata().unwrap().len() > 0, copied);
    let dumped = dump_rc == 0;
    assert_eq!(dir.join("dump").exists(), dumped);
    assert_eq!(dumpfd.metadata().unwrap().len() > 0, dumped);
    // The newest commit is still there. The open transaction does not
    // show in a read transaction.
    assert_eq!(env.get(b"k").as_deref(), Some(&b"1"[..]));

    // A compacting copy takes no lock, so it works on this thread.
    let compact = new_dir("compact");
    // SAFETY: live environment, NUL-terminated path.
    let rc = unsafe { mdb_env_copy2(e, compact.as_ptr(), MDB_CP_COMPACT) };
    assert_eq!(rc, 0);
    assert!(dir.join("compact").join("data.mdb").exists());
}

/// `path` for a C call.
fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().unwrap()).unwrap()
}

/// The `mdb_filehandle_t` of `file`: a descriptor, or on Windows a
/// `HANDLE`.
fn handle_of(file: &File) -> mdb_filehandle_t {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        file.as_raw_fd()
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        file.as_raw_handle()
    }
}

#[test]
fn write_txn_ended_on_another_thread() {
    each_env("commit", |env, lock_file| {
        let refused = LOCK_OF_THREAD && lock_file;
        let expected = if refused { libc::EPERM } else { 0 };
        assert_eq!(WRITE_TXN_OF_OTHER_THREAD, libc::EPERM);

        if refused {
            // The commit ends the transaction. The lock stays with its
            // thread until that thread exits.
            commit_ends_txn_of_other_thread(env, false);
        } else {
            let t1 = Moved(env.begin(0));
            put(t1.0, b"k", b"1");
            // SAFETY: live handle, freed by the commit.
            let rc = on_other_thread(move || unsafe { mdb_txn_commit(t1.ptr()) });
            assert_eq!(rc, 0);
            assert_eq!(env.get(b"k").as_deref(), Some(&b"1"[..]));
        }

        // mdb_txn_prepare is refused, and the transaction stays open for
        // its own thread. C 1.0 also keeps the handle after a failed
        // prepare, for the commit or abort that follows.
        let t2 = Moved(env.begin(0));
        put(t2.0, b"k", b"2");
        // SAFETY: live handle.
        let rc = on_other_thread(move || unsafe { mdb_txn_prepare(t2.ptr()) });
        assert_eq!(rc, expected);
        if refused {
            // Unchanged and usable.
            put(t2.0, b"k2", b"2");
        }
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(t2.0) }, 0);
        assert_eq!(env.get(b"k").as_deref(), Some(&b"2"[..]));

        // A prepared transaction's commit.
        if refused {
            commit_ends_txn_of_other_thread(env, true);
        } else {
            let t3 = Moved(env.begin(0));
            put(t3.0, b"k", b"3");
            // SAFETY: live handle.
            assert_eq!(unsafe { mdb_txn_prepare(t3.0) }, 0);
            // SAFETY: live handle, freed by the commit.
            let rc = on_other_thread(move || unsafe { mdb_txn_commit(t3.ptr()) });
            assert_eq!(rc, 0);
            assert_eq!(env.get(b"k").as_deref(), Some(&b"3"[..]));
        }

        // Nested transactions hold no lock, so they end on any thread.
        let parent = env.begin(0);
        let child = Moved(env.try_begin(parent, 0).unwrap());
        put(child.0, b"k", b"4");
        // SAFETY: live handle, not used afterwards.
        assert_eq!(
            on_other_thread(move || unsafe { mdb_txn_commit(child.ptr()) }),
            0
        );
        let child = Moved(env.try_begin(parent, 0).unwrap());
        put(child.0, b"k", b"lost");
        // SAFETY: live handle, not used afterwards.
        on_other_thread(move || unsafe { mdb_txn_abort(child.ptr()) });
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(parent) }, 0);
        assert_eq!(env.get(b"k").as_deref(), Some(&b"4"[..]));

        // A read-only transaction ends on any thread.
        let r = Moved(env.begin(MDB_RDONLY));
        // SAFETY: live handle, not used afterwards.
        assert_eq!(
            on_other_thread(move || unsafe { mdb_txn_commit(r.ptr()) }),
            0
        );

        // The environment still works: a writer on this thread, then one
        // on another thread.
        let t = env.begin(0);
        // SAFETY: live handle, not used afterwards.
        assert_eq!(unsafe { mdb_txn_commit(t) }, 0);
        let e = Moved(env.env);
        on_other_thread(move || {
            let mut t = ptr::null_mut();
            // SAFETY: live environment and handle.
            unsafe {
                assert_eq!(mdb_txn_begin(e.ptr(), ptr::null_mut(), 0, &mut t), 0);
                assert_eq!(mdb_txn_commit(t), 0);
            }
        });
    });
}

/// A commit on the wrong thread, where the writer lock belongs to the
/// thread.
///
/// A thread, "the owner", begins a write transaction with a cursor and a
/// nested transaction. With `prepared`, it prepares the transaction
/// instead. Then this thread commits it. The test checks:
///
/// * The commit returns `EPERM` and ends the transaction. Nothing is
///   committed, and the handles are freed. The sanitizer runs check the
///   freeing.
/// * The lock stays held by the owner. The owner's next write transaction
///   is refused with `EDEADLK`, and a read-only one begins.
/// * A writer on a third thread waits until the owner exits. Then the lock
///   reports its dead owner, and the writer takes it over.
fn commit_ends_txn_of_other_thread(env: &Env, prepared: bool) {
    let e = Moved(env.env);
    let (handed, txn) = std::sync::mpsc::channel();
    let (go, wait_go) = std::sync::mpsc::channel::<()>();
    let owner = std::thread::spawn(move || {
        let t = try_begin(e.ptr(), ptr::null_mut(), 0).unwrap();
        put(t, b"lost", b"1");
        if prepared {
            // SAFETY: live handle.
            assert_eq!(unsafe { mdb_txn_prepare(t) }, 0);
        } else {
            let mut cursor = ptr::null_mut();
            // SAFETY: live handle, valid output pointer.
            assert_eq!(unsafe { mdb_cursor_open(t, 1, &mut cursor) }, 0);
            let child = try_begin(e.ptr(), t, 0).unwrap();
            put(child, b"lost-child", b"1");
        }
        handed.send(Moved(t)).unwrap();
        wait_go.recv().unwrap();
        assert_eq!(try_begin(e.ptr(), ptr::null_mut(), 0), Err(libc::EDEADLK));
        let r = try_begin(e.ptr(), ptr::null_mut(), MDB_RDONLY).unwrap();
        // SAFETY: live handle, not used afterwards.
        unsafe { mdb_txn_abort(r) };
    });
    let t = txn.recv().unwrap();
    // SAFETY: live handle, freed by the commit (also when it fails).
    assert_eq!(unsafe { mdb_txn_commit(t.ptr()) }, libc::EPERM);
    assert_eq!(env.get(b"lost"), None);
    assert_eq!(env.get(b"lost-child"), None);

    let (began, began_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let rc = try_begin(e.ptr(), ptr::null_mut(), 0);
        began.send(rc.err().unwrap_or(0)).unwrap();
        if let Ok(t) = rc {
            put(t, b"after", if prepared { b"2" } else { b"1" });
            // SAFETY: live handle, not used afterwards.
            assert_eq!(unsafe { mdb_txn_commit(t) }, 0);
        }
    });
    // The owner still holds the lock.
    assert!(began_rx.recv_timeout(Duration::from_millis(300)).is_err());
    go.send(()).unwrap();
    owner.join().unwrap();
    // The owner has exited, so the writer takes the lock over.
    assert_eq!(began_rx.recv_timeout(Duration::from_secs(60)), Ok(0));
    writer.join().unwrap();
    let after: &[u8] = if prepared { b"2" } else { b"1" };
    assert_eq!(env.get(b"after").as_deref(), Some(after));
    assert_eq!(env.get(b"lost"), None);
}

/// The texts of the two codes the checks above return.
///
/// On Unix, `mdb_strerror` passes both codes to the C library's
/// `strerror`, as C LMDB does. The texts differ between systems: illumos
/// says "Not owner" for `EPERM`, where most systems say "Operation not
/// permitted". The test therefore compares with `strerror`.
///
/// On Windows, rlmdb has fixed texts for both codes. They are those of
/// the C runtimes (see `system_strerror` in `src/platform.rs`).
#[test]
fn error_texts() {
    // SAFETY: mdb_strerror returns a static NUL-terminated string.
    let text = |rc| {
        unsafe { CStr::from_ptr(mdb_strerror(rc)) }
            .to_str()
            .unwrap()
            .to_owned()
    };
    #[cfg(not(windows))]
    for rc in [libc::EPERM, libc::EDEADLK] {
        // SAFETY: strerror accepts any int and returns a NUL-terminated
        // string. It is copied before the next call.
        let system = unsafe { CStr::from_ptr(libc::strerror(rc)) }
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(text(rc), system, "code {rc}");
    }
    #[cfg(windows)]
    {
        assert_eq!(text(libc::EPERM), "Operation not permitted");
        assert_eq!(text(libc::EDEADLK), "Resource deadlock avoided");
    }
}
