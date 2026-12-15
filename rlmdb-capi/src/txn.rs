//! `lmdb.h` section "Transactions": `mdb_txn_*`.
//!
//! Read transactions are not bound to a thread. C's rule "one read
//! transaction per thread", which applies without `MDB_NOTLS`, is not
//! enforced. This allows everything that C allows. Every transaction owns
//! its reader slot from begin to abort, as with `MDB_NOTLS` in C.
//!
//! Write transactions follow C's thread rule: a write transaction must be
//! committed or aborted on the thread that began it. The reason is the
//! environment's writer lock, which the transaction holds. On Linux that
//! lock is a process-shared pthread mutex owned by the thread that locked
//! it. On macOS it is a POSIX semaphore, which accepts another thread, but
//! programs must not rely on that. Only one write transaction exists per
//! environment at a time, across all processes: `mdb_txn_begin` waits for
//! the lock.
//!
//! Two thread mistakes make C wait for ever. Here they return an error:
//!
//! * A second write transaction on a thread that already has one open in
//!   the same environment handle: [`WRITE_TXN_OPEN_ON_THIS_THREAD`].
//! * `mdb_txn_commit` or `mdb_txn_prepare` of a top-level write
//!   transaction on another thread than the one that began it, where the
//!   writer lock belongs to a thread: [`WRITE_TXN_OF_OTHER_THREAD`]. The
//!   commit still ends the transaction. `mdb_txn_abort` cannot return an
//!   error and aborts the process.
//!
//! Both are checked only when a write transaction begins or ends. The
//! details are under "Threads of write transactions" in `crate::handles`.

use std::os::raw::{c_int, c_uint};
use std::ptr::{self, NonNull};

use rlmdb::consts::{MDB_NOLOCK, MDB_RDONLY};

use crate::erased::{ErasedRoTxn, ErasedRwTxn};
use crate::handles::{MDB_env, MDB_txn};
use crate::SUCCESS;

const EINVAL: c_int = libc::EINVAL;

/// What a call that waits for the writer lock returns on a thread that
/// has a write transaction open in the same environment handle: `EDEADLK`,
/// "Resource deadlock avoided".
///
/// That thread holds the writer lock, so waiting for it would never end.
/// C waits for ever. The calls are listed in "Threads of write
/// transactions" in the documentation of [`crate::handles`].
///
/// The first of them is `mdb_txn_begin` for a write transaction without a
/// parent. With `MDB_NOLOCK`, C returns the handle of the open
/// transaction a second time there.
pub const WRITE_TXN_OPEN_ON_THIS_THREAD: c_int = libc::EDEADLK;

/// What `mdb_txn_commit` and `mdb_txn_prepare` return for a top-level
/// write transaction on another thread than the one that began it:
/// `EPERM`, "Operation not permitted". `pthread_mutex_unlock` returns the
/// same code to a thread that does not own the mutex.
///
/// This applies where the writer lock belongs to a thread
/// ([`crate::handles::WRITER_LOCK_BELONGS_TO_THREAD`]) and the
/// environment has a lock file.
///
/// * The commit ends the transaction without committing it, as a failed
///   commit does. The lock stays held by the thread that began the
///   transaction.
/// * The prepare leaves the transaction open for its own thread.
///
/// C commits in this case, but the lock stays held, and the next writer
/// of any process waits for ever.
pub const WRITE_TXN_OF_OTHER_THREAD: c_int = libc::EPERM;

/// C's `MDB_TXN_BEGIN_FLAGS` in 0.9.37. It holds the only flag that
/// `mdb_txn_begin` uses.
const TXN_BEGIN_FLAGS: c_uint = MDB_RDONLY;

/// `mdb_txn_begin`: create a transaction for use with the environment.
///
/// # Flags
///
/// With `MDB_RDONLY` the call begins a read transaction. Without it, the
/// call begins the write transaction, and waits for the writer lock
/// first. In a read-only environment that returns `EACCES`. Other flags
/// are ignored, as in C.
///
/// # Threads
///
/// A write transaction must end on the thread that began it, see the
/// module documentation.
///
/// On a thread that already has a write transaction of this handle open,
/// a second one returns [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`). C
/// waits for ever there.
///
/// # Nested transactions
///
/// With a `parent`, the call begins a nested write transaction. It sees
/// the changes of the parent. Its own changes become the parent's when it
/// commits, and are discarded when it aborts.
///
/// While the nested transaction is active, the parent cannot be used and
/// returns `MDB_BAD_TXN`. A parent therefore has at most one child.
///
/// The errors:
///
/// * `EINVAL` for a read-only parent, as in C.
/// * `MDB_BAD_TXN` with `MDB_RDONLY` or a blocked parent, as in C.
/// * `EINVAL` for a parent that belongs to another environment. C begins
///   a child that mixes the two environments.
///
/// Cursors of the parent and of further ancestors work through the child
/// while it is active, as in C:
///
/// * `mdb_cursor_txn` returns the child.
/// * When the child commits, they keep the position the child leaves
///   them at.
/// * When the child aborts, they get their old position back.
/// * `mdb_cursor_close` ignores them.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_begin(
    env: *mut MDB_env,
    parent: *mut MDB_txn,
    flags: c_uint,
    txn: *mut *mut MDB_txn,
) -> c_int {
    let Some(env_ptr) = NonNull::new(env) else {
        return EINVAL;
    };
    // SAFETY: env is a live handle (lmdb.h).
    let e = unsafe { env_ptr.as_ref() };
    let Some(open) = e.open_env() else {
        return EINVAL;
    };
    if txn.is_null() {
        return EINVAL;
    }
    let flags = flags & TXN_BEGIN_FLAGS;
    if open.flags().bits() & MDB_RDONLY & !flags != 0 {
        // Write txn in a read-only environment.
        return libc::EACCES;
    }
    // SAFETY: parent is NULL or a live handle (lmdb.h).
    if let Some(p) = unsafe { MDB_txn::from_ptr(parent) } {
        if !ptr::eq(p.env(), e) {
            return EINVAL;
        }
        // Nested transactions: write parents only, one child at a time.
        return match p.begin_child(flags & MDB_RDONLY != 0) {
            Ok(child) => {
                let handle = Box::into_raw(Box::new(MDB_txn::new_write(env_ptr, child, parent)));
                p.set_child(handle);
                // SAFETY: txn is non-NULL and writable (lmdb.h).
                unsafe { *txn = handle };
                SUCCESS
            }
            Err(code) => code,
        };
    }
    let begun = if flags & MDB_RDONLY == 0 {
        if e.writer_is_this_thread() {
            // This thread holds the writer lock. Waiting for it would
            // never end.
            return WRITE_TXN_OPEN_ON_THIS_THREAD;
        }
        let lock_file = open.flags().bits() & MDB_NOLOCK == 0;
        // SAFETY: the environment lives in `e` until mdb_env_close, which
        // lmdb.h forbids while transactions are alive.
        unsafe { ErasedRwTxn::begin(open) }.map(|rw| MDB_txn::new_top_write(env_ptr, rw, lock_file))
    } else {
        // SAFETY: as above.
        unsafe { ErasedRoTxn::begin(open) }.map(|ro| MDB_txn::new_read(env_ptr, ro))
    };
    match begun {
        Ok(t) => {
            let handle = Box::into_raw(Box::new(t));
            // SAFETY: txn is non-NULL and writable (lmdb.h).
            unsafe { *txn = handle };
            SUCCESS
        }
        Err(err) => err.to_err_code(),
    }
}

/// `mdb_txn_env`: returns the transaction's environment. Returns NULL for
/// a NULL transaction.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_env(txn: *mut MDB_txn) -> *mut MDB_env {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    unsafe { MDB_txn::from_ptr(txn) }.map_or(ptr::null_mut(), MDB_txn::env_ptr)
}

/// `mdb_txn_id`: returns the transaction's ID. Returns 0 for NULL.
///
/// For a read transaction, the ID is that of the snapshot it reads. It is
/// kept after `mdb_txn_reset`.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_id(txn: *mut MDB_txn) -> usize {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    unsafe { MDB_txn::from_ptr(txn) }.map_or(0, |t| t.id() as usize)
}

/// `mdb_txn_commit`: commit all the operations of a transaction and free
/// the handle. The handle is freed also when the commit fails, as in C. A
/// failed commit aborts the transaction.
///
/// **A write transaction.** Its cursors are closed and freed. Databases
/// that it created become visible to other transactions. If the
/// transaction hit an error that left it unusable, the commit returns
/// `MDB_BAD_TXN`. Such errors are `MDB_MAP_FULL`, `MDB_TXN_FULL`,
/// `MDB_PAGE_FULL`, I/O errors and others.
///
/// **A read-only transaction.** The commit ends it, whether it is active
/// or reset. Database handles opened in it stay valid.
///
/// A top-level write transaction on the wrong thread returns
/// [`WRITE_TXN_OF_OTHER_THREAD`] (`EPERM`). The wrong thread is any thread
/// but the one that began the transaction, on systems where the writer
/// lock belongs to that thread. The transaction ends without being
/// committed, and its thread keeps the writer lock. That thread's next
/// write transaction in this handle returns
/// [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`). Other threads wait for
/// the lock until that thread exits.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_commit(txn: *mut MDB_txn) -> c_int {
    if txn.is_null() {
        return EINVAL;
    }
    // SAFETY: txn is a live handle. lmdb.h forbids using it afterwards.
    unsafe { MDB_txn::commit_and_free(txn) }
}

/// `mdb_txn_abort`: abandon all the operations of the transaction and free
/// the handle. NULL is ignored.
///
/// Cursors of a write transaction are closed and freed with it. Cursors
/// of a read-only transaction stay allocated until `mdb_cursor_close`,
/// and can be renewed, as in C.
///
/// On the wrong thread, the process aborts with a message. This applies
/// to a top-level write transaction on systems where the writer lock
/// belongs to the thread that began it: the lock would stay held.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_abort(txn: *mut MDB_txn) {
    if !txn.is_null() {
        // SAFETY: txn is a live handle. lmdb.h forbids using it
        // afterwards.
        unsafe { MDB_txn::end_and_free(txn) };
    }
}

/// `mdb_txn_reset`: reset a read-only transaction. The call releases the
/// snapshot but keeps the reader slot for `mdb_txn_renew`. It does
/// nothing for NULL and for write transactions.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_reset(txn: *mut MDB_txn) {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    if let Some(t) = unsafe { MDB_txn::from_ptr(txn) } {
        t.reset();
    }
}

/// `mdb_txn_renew`: renew a read-only transaction that was reset. The
/// transaction then reads the latest snapshot.
///
/// The errors:
///
/// * `EINVAL` unless the transaction is a read transaction that was
///   reset, or one whose last renew failed. Write transactions therefore
///   get `EINVAL` too.
/// * `MDB_MAP_RESIZED` if another process grew the database beyond the
///   map of this environment.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_renew(txn: *mut MDB_txn) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    match unsafe { MDB_txn::from_ptr(txn) } {
        Some(t) => t.renew(),
        None => EINVAL,
    }
}
