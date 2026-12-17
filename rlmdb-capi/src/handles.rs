//! The opaque handles of `lmdb.h`: `MDB_env`, `MDB_txn` and `MDB_cursor`.
//!
//! Each handle is allocated with `Box` by its constructor, handed to C as
//! a raw pointer and freed by its destructor:
//!
//! * An `MDB_env` is made by `mdb_env_create` and freed by
//!   `mdb_env_close`.
//! * An `MDB_txn` is made by `mdb_txn_begin` and freed by `mdb_txn_commit`
//!   or `mdb_txn_abort`.
//! * An `MDB_cursor` is made by `mdb_cursor_open` and freed by
//!   `mdb_cursor_close`.
//!
//! Between those calls the handles are only accessed through shared
//! references. State that changes uses interior mutability:
//!
//! * [`MDB_env`] may be used from several threads at once, as in C. Its
//!   mutable parts are behind a `Mutex`, a `OnceLock` or atomics.
//! * [`MDB_txn`] and [`MDB_cursor`] use `Cell` and `RefCell`. They follow
//!   C's rule that a transaction and its cursors are used by one thread
//!   at a time.
//!
//! # Cursor tracking
//!
//! Every cursor is registered with the transaction it is bound to.
//!
//! **Cursors of a read-only transaction.** When the transaction is reset,
//! committed or aborted, it first detaches its cursors:
//!
//! * The Rust cursor is dropped, because it borrows the transaction (see
//!   `crate::erased`).
//! * The transaction forgets the cursor, and the cursor no longer points
//!   to the transaction.
//! * The C handle stays allocated until `mdb_cursor_close`.
//!
//! A detached cursor can be renewed with `mdb_cursor_renew` or closed.
//! Every other operation returns `EINVAL`, and `mdb_cursor_txn` returns
//! NULL. `lmdb.h` allows nothing but renew and close for such a cursor.
//!
//! C does not track these cursors. After a reset, C returns `MDB_BAD_TXN`
//! until `mdb_txn_renew`, and after the renew it searches from a page of
//! the old snapshot. After a commit or abort, C reads freed memory.
//!
//! The cursors are detached at the reset already, not only at the end of
//! the transaction. A detached cursor shares no state with its old
//! transaction. So one thread may renew the cursor onto another
//! transaction while a second thread uses the old transaction, as with C.
//!
//! **Cursors of a write transaction.** They are tracked cursors of the
//! core ([`rlmdb::CursorId`]). The transaction frees their handles when
//! it ends, as C does. `mdb_txn_prepare` closes them in C. Here the
//! prepare drops the Rust cursor behind each handle: its operations
//! return `EINVAL`, and `mdb_cursor_close` frees the handle. Handles that
//! are not closed are freed when the prepared transaction ends.
//!
//! # Re-entrancy
//!
//! While a write operation runs, the transaction state is borrowed
//! mutably. A C comparison function may call back into the library during
//! such an operation. What happens depends on the call:
//!
//! * **A call with the same transaction** returns `EINVAL`. C would let
//!   it read inconsistent state.
//! * **A call that frees a handle the running operation is using** aborts
//!   the process with a message. Such calls are `mdb_txn_commit` and
//!   `mdb_txn_abort` of the operation's transaction or of an ancestor,
//!   and `mdb_cursor_close` of a cursor that may be in use. The
//!   alternative is a use after free, which is what C does.
//! * **`mdb_txn_reset` of a transaction in use** does nothing.
//! * **`mdb_txn_renew` of a transaction in use** returns `EINVAL`.
//!
//! `mdb_env_close` cannot be guarded this way. As in C, it must not be
//! called while transactions are alive.
//!
//! # Threads of write transactions
//!
//! Two thread mistakes make a writer wait for ever with C LMDB. Here they
//! return an error instead. Both are checked when a top-level write
//! transaction begins or ends, and the first also by the few calls that
//! take the writer lock for a moment. The calls in between check nothing,
//! and work from any thread, one call at a time.
//!
//! **A call that waits for the writer lock, on the thread that holds it.**
//! A thread has a write transaction open. In the same environment handle,
//! it calls a function that waits for the writer lock. It would wait for
//! a lock that it holds itself. These calls return
//! [`WRITE_TXN_OPEN_ON_THIS_THREAD`] instead:
//!
//! * `mdb_txn_begin` for a write transaction without a parent.
//! * `mdb_env_rollback`.
//! * `mdb_env_copy`, `mdb_env_copyfd`, `mdb_env_copy2` and
//!   `mdb_env_copyfd2` without `MDB_CP_COMPACT`. A plain copy holds the
//!   lock while it reads the meta pages. A compacting copy takes no lock
//!   and works.
//! * `mdb_env_incr_dump` and `mdb_env_incr_dumpfd` of an LMDB 1.0
//!   environment. They read the meta pages as a plain copy does.
//!
//! On Windows, the writer lock of an environment with a lock file is a
//! mutex that its owner thread may lock again. A plain copy and a dump
//! work there, in C and here, so they are not refused
//! (`MDB_env::meta_read_would_deadlock`). Rollback is refused there
//! too. It would wait for the in-process writer lock, which is not
//! recursive.
//!
//! To know this, the environment handle records the thread of its open
//! write transaction (`MDB_env::writer_is_this_thread`).
//!
//! `mdb_env_incr_loadfd` needs no check. It returns `EBUSY` while the
//! handle has a write transaction open, on any thread.
//!
//! One case is not caught. Two `MDB_NOLOCK` handles of one data file share
//! a writer lock. A write transaction in one of them and one of the calls
//! above in the other, on one thread, still wait for ever.
//!
//! **A write transaction ended on another thread.** On some systems the
//! writer lock belongs to the thread that locked it, and no other thread
//! can release it ([`WRITER_LOCK_BELONGS_TO_THREAD`]). On those systems,
//! in an environment with a lock file, a top-level write transaction
//! cannot be ended on another thread than the one that began it:
//!
//! * `mdb_txn_commit` returns [`WRITE_TXN_OF_OTHER_THREAD`] and commits
//!   nothing. It still ends the transaction and frees the handle, as every
//!   failed commit does. C frees the handle of a failed commit, so
//!   programs forget the handle whatever the commit returned. The lock
//!   stays held by the thread that began the transaction.
//! * `mdb_txn_prepare` returns the same code and leaves the transaction
//!   open for its own thread. After a failed prepare, C keeps the handle
//!   for the commit or abort that follows.
//! * `mdb_txn_abort` cannot return an error. It aborts the process with a
//!   message.
//!
//! After such a commit, the environment handle still records the thread
//! that holds the lock. A new write transaction on that thread is refused
//! as described above. Other threads wait for the lock, as in C. When the
//! thread that holds it exits, the lock reports its dead owner and the
//! next writer takes it over.
//!
//! On the other systems, and with `MDB_NOLOCK`, another thread may end
//! the transaction, as in C. A nested transaction holds no lock of its
//! own and may end on any thread.

use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::os::raw::{c_int, c_uint, c_void};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use rlmdb::consts::{DEFAULT_READERS, MDB_NOLOCK};
use rlmdb::{CursorId, Dbi, Environment, FeatureRequests, Format, PreparedTxn, RwTxn, Transaction};

use crate::erased::{
    ErasedInactiveTxn, ErasedPreparedTxn, ErasedRoCursor, ErasedRoTxn, ErasedRwTxn,
};
use crate::txn::WRITE_TXN_OF_OTHER_THREAD;
#[cfg(doc)]
use crate::txn::WRITE_TXN_OPEN_ON_THIS_THREAD;
use crate::types::{MDB_assert_func, MDB_dbi};

/// Whether the writer lock of an environment with a lock file belongs to
/// the thread that locked it. If it does, no other thread can release it.
///
/// What the lock is depends on the system. The core decides it in
/// `os::shared_lock`, following C:
///
/// * **Linux, FreeBSD, illumos and every Unix not named below:** a robust
///   process-shared pthread mutex. An unlock by another thread fails with
///   `EPERM`.
/// * **Windows:** a named mutex. `ReleaseMutex` fails for a thread that
///   does not own it.
/// * **Apple's systems, OpenBSD, NetBSD and DragonFly:** a semaphore.
///   Any thread may post it.
/// * **Android:** a plain process-shared pthread mutex, because Android
///   has no robust ones. Another thread can unlock it, and C relies on
///   that there. The tests check this against C in a Termux container.
///
/// The constant is true for the first two groups. There, a write
/// transaction ended on another thread leaves the lock held, and the next
/// writer of any process waits for ever.
///
/// Android must stay out for a second reason. Its mutex does not report a
/// dead owner, so a lock left held there would never be taken over.
///
/// The list must match `os::shared_lock`.
pub const WRITER_LOCK_BELONGS_TO_THREAD: bool = cfg!(any(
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

/// A number that identifies the calling thread. It is never 0.
///
/// No two threads of the process ever get the same number, also not after
/// one of them has exited. An address would not do: it can be given to a
/// new thread once its thread is gone.
///
/// The number is a counter kept in thread-local storage, so reading it is
/// cheap. The storage has no destructor. The number is therefore still
/// there while the destructors of a C thread run.
fn this_thread() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static THIS: u64 = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    THIS.with(|t| *t)
}

// ---------------------------------------------------------------------------
// MDB_env
// ---------------------------------------------------------------------------

/// The settings made before `mdb_env_open`. C keeps them in the `MDB_env`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EnvConfig {
    /// Set by `mdb_env_set_mapsize`. 0 means the size recorded in the
    /// file.
    pub(crate) map_size: usize,
    /// Set by `mdb_env_set_maxreaders`.
    pub(crate) max_readers: c_uint,
    /// The number of named databases, set by `mdb_env_set_maxdbs`. The two
    /// core databases are not counted.
    pub(crate) max_dbs: MDB_dbi,
    /// Flags set with `mdb_env_set_flags` before the open.
    pub(crate) flags: c_uint,
    /// The format requested for the open, set by `rlmdb_env_set_format`.
    pub(crate) format: Option<Format>,
    /// The format of a new environment that asks for none. It is used
    /// when the process default and the environment variable name no
    /// format either.
    ///
    /// It is the library's default format
    /// ([`crate::Profile::default_format`]). `mdb_env_create` sets it.
    pub(crate) fallback_format: Format,
    /// The page size of a new 1.0 environment, set by
    /// `mdb_env_set_pagesize` or `rlmdb_env_set_pagesize`.
    pub(crate) page_size: Option<usize>,
    /// Whether `mdb_modsetup` asked for encryption or checksums. They are
    /// not implemented, so `mdb_env_open` then fails with `ENOTSUP`.
    pub(crate) crypto_requested: bool,
    /// Whether the open reads rlmdb's environment variables, set by
    /// `rlmdb_env_read_environment`. It is on unless the program turns it
    /// off.
    pub(crate) read_environment: bool,
    /// The requests made with `rlmdb_env_enable_feature` and
    /// `rlmdb_env_disable_feature`.
    pub(crate) features: FeatureRequests,
}

/// `MDB_env`, the handle of an LMDB environment. It is opaque to C.
pub struct MDB_env {
    config: Mutex<EnvConfig>,
    env: OnceLock<Environment>,
    /// The path as a C string, for `mdb_env_get_path`. C's `me_path`.
    path: OnceLock<CString>,
    /// The pointer set by `mdb_env_set_userctx`.
    pub(crate) userctx: AtomicPtr<c_void>,
    /// The function set by `mdb_env_set_assert`. It is only stored and
    /// never called, because the Rust implementation reports errors
    /// instead of asserting.
    pub(crate) assert_func: Mutex<Option<MDB_assert_func>>,
    /// The thread that has this handle's top-level write transaction open,
    /// as a number from [`this_thread`]. 0 if there is none. See "Threads
    /// of write transactions" in the module documentation.
    ///
    /// Relaxed atomic accesses are enough. A thread only compares this
    /// field with its own number. Only that thread stores its number
    /// here, and only while it holds the writer lock.
    writer_thread: AtomicU64,
}

impl MDB_env {
    /// Makes a new, unopened environment handle for `mdb_env_create`. A
    /// new environment that asks for no format falls back to
    /// `fallback_format`.
    pub(crate) fn new(fallback_format: Format) -> MDB_env {
        MDB_env {
            config: Mutex::new(EnvConfig {
                map_size: 0,
                max_readers: DEFAULT_READERS,
                max_dbs: 0,
                flags: 0,
                format: None,
                fallback_format,
                page_size: None,
                crypto_requested: false,
                read_environment: true,
                features: FeatureRequests::new(),
            }),
            env: OnceLock::new(),
            path: OnceLock::new(),
            userctx: AtomicPtr::new(ptr::null_mut()),
            assert_func: Mutex::new(None),
            writer_thread: AtomicU64::new(0),
        }
    }

    /// Whether the calling thread has a top-level write transaction of
    /// this handle open. That thread holds the writer lock. A call that
    /// waits for the lock would wait for ever.
    ///
    /// The calls that check this are listed in "Threads of write
    /// transactions" in the module documentation.
    pub(crate) fn writer_is_this_thread(&self) -> bool {
        self.writer_thread.load(Ordering::Relaxed) == this_thread()
    }

    /// Whether a plain copy or an incremental dump of `open` would wait
    /// for ever on the calling thread. Both lock the writer lock while
    /// they read the meta pages.
    ///
    /// That is the case when this thread holds the writer lock, with one
    /// exception. On Windows, the writer lock of an environment with a
    /// lock file is a named mutex. Its owner thread can lock it again, so
    /// the copy works, as in C. Without a lock file, the copy waits for an
    /// in-process lock instead, which is not recursive.
    pub(crate) fn meta_read_would_deadlock(&self, open: &Environment) -> bool {
        let recursive = cfg!(windows) && open.flags().bits() & MDB_NOLOCK == 0;
        !recursive && self.writer_is_this_thread()
    }

    /// The handle behind a C pointer.
    ///
    /// # Safety
    ///
    /// `p` is NULL or a handle from `mdb_env_create` not yet closed.
    pub(crate) unsafe fn from_ptr<'a>(p: *const MDB_env) -> Option<&'a MDB_env> {
        // SAFETY: per this function's contract.
        unsafe { p.as_ref() }
    }

    /// The settings made before the open.
    pub(crate) fn config(&self) -> MutexGuard<'_, EnvConfig> {
        lock(&self.config)
    }

    /// The open environment, or `None` before a successful `mdb_env_open`.
    pub(crate) fn open_env(&self) -> Option<&Environment> {
        self.env.get()
    }

    /// Records a successful `mdb_env_open`.
    pub(crate) fn set_opened(&self, env: Environment, path: CString) {
        // mdb_env_open refuses an open handle, so both are still unset.
        let _ = self.env.set(env);
        let _ = self.path.set(path);
    }

    /// The path given to `mdb_env_open`, or `None` before the open. C's
    /// `me_path`.
    pub(crate) fn path(&self) -> Option<&CString> {
        self.path.get()
    }
}

/// Locks `m` and ignores poisoning. A panic in an `extern "C"` call aborts
/// the process anyway, so a poisoned lock cannot be observed in practice.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Aborts the process because `what` would free a handle that another
/// operation is still using. There are two ways to get here:
///
/// * Another thread is using the handle. The program broke the rule of
///   `lmdb.h` that a transaction is used by one thread at a time.
/// * The operation is further up the stack of this thread. Its callback,
///   a comparison function, called back into the library.
///
/// See "Re-entrancy" in the module documentation.
///
/// A handle that was already freed can also lead here. Examples are a
/// cursor closed twice, or a cursor of a write transaction closed after
/// the transaction ended. The check that calls this function then reads
/// freed memory, and that memory may happen to look like a handle in use.
/// This is chance, not a check. The same mistake may as well crash the
/// process or go unnoticed. The message names this cause too, because
/// it is the common one in programs without callbacks or threads.
#[cold]
fn abort_in_use(what: &str) -> ! {
    eprintln!(
        "lmdb: {what} called on a handle that is in use (by another thread, \
         or by the operation whose callback made this call) or already freed; aborting"
    );
    std::process::abort()
}

/// Aborts the process because `what` (`mdb_txn_abort`) was called on
/// another thread than the one that began the write transaction.
///
/// Only that thread can release the writer lock. `mdb_txn_abort` cannot
/// return an error. If it returned anyway, the lock would stay held and
/// every later writer would wait for ever. See "Threads of write
/// transactions" in the module documentation.
#[cold]
fn abort_other_thread(what: &str) -> ! {
    eprintln!(
        "lmdb: {what} called on another thread than the one that began the write \
         transaction (only that thread can release its writer lock); aborting"
    );
    std::process::abort()
}

// ---------------------------------------------------------------------------
// MDB_txn
// ---------------------------------------------------------------------------

/// What an `MDB_txn` holds.
pub(crate) enum TxnState {
    /// An active read-only transaction.
    Read(ErasedRoTxn),
    /// A read-only transaction after `mdb_txn_reset`. It keeps its reader
    /// slot for `mdb_txn_renew`.
    Reset(ErasedInactiveTxn),
    /// A read-only transaction whose `mdb_txn_renew` failed. It holds
    /// nothing, and the next renew begins afresh.
    Finished,
    /// An active write transaction.
    Write(ErasedRwTxn),
    /// A write transaction after `mdb_txn_prepare` (C's
    /// `MDB_TXN_PREPARE`). Only `mdb_txn_commit` and `mdb_txn_abort`
    /// finish it.
    ///
    /// The calls that check `MDB_TXN_BLOCKED` return `MDB_BAD_TXN` after
    /// their handle checks. A second prepare returns `MDB_TXN_PENDING`.
    Prepared(ErasedPreparedTxn),
    /// A write transaction that `mdb_txn_prepare` ended. The value says
    /// how:
    ///
    /// * `true` if the transaction had nothing to write. This is C's empty
    ///   commit. `mdb_txn_commit` returns 0, see `KNOWN_C_BUGS.md` row 61.
    /// * `false` if the prepare failed and aborted the transaction.
    ///   `mdb_txn_commit` returns `MDB_BAD_TXN`.
    ///
    /// Every handle check fails with `EINVAL`, and the calls that check no
    /// handle return `MDB_BAD_TXN`. C does the same: its `mdb_txn_end`
    /// sets `MDB_TXN_FINISHED` and clears `mt_numdbs`.
    WriteEnded(bool),
}

/// Returns `MDB_BAD_TXN`.
pub(crate) fn bad_txn() -> c_int {
    rlmdb::MdbError::BadTxn.to_err_code()
}

/// Makes C's `TXN_DBI_EXIST(txn, dbi, validity)` check on a write
/// transaction that `mdb_txn_prepare` is done with.
///
/// * `p` is the prepared transaction. It is `None` if the prepare ended
///   the transaction. C clears `mt_numdbs` of such a transaction, so the
///   check fails with `EINVAL`.
/// * `user` selects the validity. It is `DB_USRVALID` if `user` is set,
///   else `DB_VALID`.
pub(crate) fn prepared_dbi_check(
    p: Option<&PreparedTxn<'static>>,
    dbi: MDB_dbi,
    user: bool,
) -> Result<(), c_int> {
    let p = p.ok_or(libc::EINVAL)?;
    p.check_dbi(Dbi::from_raw(dbi), user)
        .map_err(|e| e.to_err_code())
}

/// `MDB_txn`, a transaction handle. It is opaque to C.
pub struct MDB_txn {
    env: NonNull<MDB_env>,
    state: RefCell<TxnState>,
    /// Whether this is a write transaction, that is, one without
    /// `MDB_TXN_RDONLY`.
    write: bool,
    /// The transaction ID, C's `mt_txnid`. It is kept across
    /// `mdb_txn_reset`, as in C.
    txnid: Cell<u64>,
    /// The cursors bound to this transaction. See "Cursor tracking" in the
    /// module documentation.
    cursors: RefCell<Vec<NonNull<MDB_cursor>>>,
    /// The parent of a nested transaction, else NULL. C's `mt_parent`.
    parent: *mut MDB_txn,
    /// The active nested transaction, else NULL. C's `mt_child`.
    ///
    /// While there is one, the child borrows the state of this
    /// transaction, which must not be touched (`crate::erased` rule 5).
    /// Every operation then fails with `MDB_BAD_TXN`, as with C's
    /// `MDB_TXN_HAS_CHILD`.
    child: Cell<*mut MDB_txn>,
    /// The thread that began this transaction, if it is a top-level write
    /// transaction that holds the writer lock. The environment handle
    /// records the same thread ([`MDB_env::writer_is_this_thread`]).
    ///
    /// 0 for every other transaction, and after the lock was released.
    writer_thread: Cell<u64>,
    /// Whether only `writer_thread` may end this transaction. True where
    /// the writer lock belongs to a thread
    /// ([`WRITER_LOCK_BELONGS_TO_THREAD`]) and the environment has a lock
    /// file.
    thread_bound: bool,
}

impl MDB_txn {
    /// Makes a handle for the read transaction `txn` of `env`.
    ///
    /// `env` is the pointer the caller passed to `mdb_txn_begin`. It is
    /// kept as it is, because `mdb_txn_env` hands it back.
    pub(crate) fn new_read(env: NonNull<MDB_env>, txn: ErasedRoTxn) -> MDB_txn {
        let txnid = rlmdb::Transaction::id(txn.txn());
        MDB_txn::new(env, TxnState::Read(txn), txnid, ptr::null_mut())
    }

    /// Makes a handle for the write transaction `txn` of `env`. For a
    /// nested transaction, `parent` is the handle of its parent. Otherwise
    /// it is NULL.
    pub(crate) fn new_write(
        env: NonNull<MDB_env>,
        txn: ErasedRwTxn,
        parent: *mut MDB_txn,
    ) -> MDB_txn {
        let txnid = rlmdb::Transaction::id(txn.txn());
        MDB_txn::new(env, TxnState::Write(txn), txnid, parent)
    }

    fn new(env: NonNull<MDB_env>, state: TxnState, txnid: u64, parent: *mut MDB_txn) -> MDB_txn {
        MDB_txn {
            env,
            write: matches!(state, TxnState::Write(_)),
            state: RefCell::new(state),
            txnid: Cell::new(txnid),
            cursors: RefCell::new(Vec::new()),
            parent,
            child: Cell::new(ptr::null_mut()),
            writer_thread: Cell::new(0),
            thread_bound: false,
        }
    }

    /// Makes the handle for `txn`, a top-level write transaction of `env`
    /// that this thread has just begun. The thread now holds the writer
    /// lock.
    ///
    /// `lock_file` says whether the environment has a lock file, that is,
    /// whether it was opened without `MDB_NOLOCK`.
    ///
    /// The thread is recorded in the transaction and in the environment
    /// handle. See "Threads of write transactions" in the module
    /// documentation.
    pub(crate) fn new_top_write(
        env: NonNull<MDB_env>,
        txn: ErasedRwTxn,
        lock_file: bool,
    ) -> MDB_txn {
        let mut t = MDB_txn::new_write(env, txn, ptr::null_mut());
        let thread = this_thread();
        t.writer_thread = Cell::new(thread);
        t.thread_bound = WRITER_LOCK_BELONGS_TO_THREAD && lock_file;
        t.env().writer_thread.store(thread, Ordering::Relaxed);
        t
    }

    /// Whether this is a top-level write transaction that the calling
    /// thread must not end. That is the case when the writer lock belongs
    /// to the thread that began the transaction, and the caller is
    /// another thread. Only the first thread can commit, prepare or abort
    /// it.
    fn of_other_thread(&self) -> bool {
        let thread = self.writer_thread.get();
        self.thread_bound && thread != 0 && thread != this_thread()
    }

    /// Forgets which thread holds the writer lock, in this transaction and
    /// in the environment handle. Called when the end of the transaction
    /// has released the lock or is about to.
    ///
    /// The environment handle is left alone if a newer write transaction
    /// has already recorded its own thread there.
    fn forget_writer_thread(&self) {
        let thread = self.writer_thread.replace(0);
        if thread != 0 {
            let _ = self.env().writer_thread.compare_exchange(
                thread,
                0,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }

    /// The handle behind a C pointer.
    ///
    /// # Safety
    ///
    /// `p` is NULL or a live handle from `mdb_txn_begin`.
    pub(crate) unsafe fn from_ptr<'a>(p: *const MDB_txn) -> Option<&'a MDB_txn> {
        // SAFETY: per this function's contract.
        unsafe { p.as_ref() }
    }

    /// The environment handle as a pointer, for `mdb_txn_env`.
    pub(crate) fn env_ptr(&self) -> *mut MDB_env {
        self.env.as_ptr()
    }

    /// The environment handle.
    pub(crate) fn env(&self) -> &MDB_env {
        // SAFETY: the environment outlives its transactions. `lmdb.h`
        // requires that of the program, see rule 1 in crate::erased.
        unsafe { self.env.as_ref() }
    }

    /// The transaction ID, C's `mt_txnid`.
    pub(crate) fn id(&self) -> u64 {
        self.txnid.get()
    }

    /// Borrows the transaction state for one call.
    ///
    /// Returns `None` in two cases:
    ///
    /// * The state is borrowed mutably already. That happens when a C
    ///   comparison function calls back into the library during a write.
    /// * The state is lent to an active child.
    fn state(&self) -> Option<std::cell::Ref<'_, TxnState>> {
        if self.has_child() {
            return None;
        }
        self.state.try_borrow().ok()
    }

    /// Whether a nested transaction is active. C's `MDB_TXN_HAS_CHILD`.
    pub(crate) fn has_child(&self) -> bool {
        !self.child.get().is_null()
    }

    /// Begins a nested transaction, for `mdb_txn_begin` with this
    /// transaction as the parent.
    ///
    /// The errors are C's:
    ///
    /// * `EINVAL` for a read-only parent.
    /// * `MDB_BAD_TXN` if `read_only` is asked for.
    /// * `MDB_BAD_TXN` if the parent is blocked, that is, if it has a
    ///   child or has failed.
    pub(crate) fn begin_child(&self, read_only: bool) -> Result<ErasedRwTxn, c_int> {
        if !self.write {
            return Err(libc::EINVAL);
        }
        if read_only || self.has_child() {
            return Err(bad_txn());
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Err(libc::EINVAL);
        };
        match &mut *state {
            // SAFETY: the caller records the child in `self.child` before
            // anything else can reach `self`. From then on, every access
            // to the parent's state is refused until the child has ended.
            // This is rule 5 of crate::erased.
            TxnState::Write(w) => unsafe { w.begin_nested() }.map_err(|e| e.to_err_code()),
            // C's MDB_TXN_PREPARE or MDB_TXN_FINISHED. Both block the
            // transaction.
            TxnState::Prepared(_) | TxnState::WriteEnded(_) => Err(bad_txn()),
            _ => Err(libc::EINVAL),
        }
    }

    /// Records the active child, C's `mt_child`.
    pub(crate) fn set_child(&self, child: *mut MDB_txn) {
        self.child.set(child);
    }

    /// Returns the innermost active nested transaction below this one, or
    /// NULL if this transaction has no child.
    ///
    /// C moves the cursors of an ancestor into that transaction for its
    /// lifetime (`mdb_cursor_shadow`), so they are used through it.
    pub(crate) fn innermost_child(&self) -> *mut MDB_txn {
        let mut innermost = ptr::null_mut();
        let mut next = self.child.get();
        // SAFETY: an active child is a live handle. It clears the `child`
        // of its parent before it is freed.
        while let Some(t) = unsafe { MDB_txn::from_ptr(next) } {
            innermost = next;
            next = t.child.get();
        }
        innermost
    }

    /// Runs `f` on the active read transaction.
    ///
    /// Returns `err` if the transaction is reset or finished, and `EINVAL`
    /// for a write transaction.
    pub(crate) fn with_read<T>(
        &self,
        err: c_int,
        f: impl FnOnce(&ErasedRoTxn) -> Result<T, c_int>,
    ) -> Result<T, c_int> {
        match self.state().as_deref() {
            Some(TxnState::Read(txn)) => f(txn),
            Some(TxnState::Reset(_) | TxnState::Finished) => Err(err),
            Some(TxnState::Write(_) | TxnState::Prepared(_) | TxnState::WriteEnded(_)) | None => {
                Err(libc::EINVAL)
            }
        }
    }

    /// Runs `f` on the active transaction, read or write, for an operation
    /// that only reads.
    ///
    /// Returns `err` for a reset or finished read transaction, and
    /// `MDB_BAD_TXN` for a write transaction with an active child.
    ///
    /// A write transaction that `mdb_txn_prepare` is done with goes to
    /// `prepared` instead of `f`. `prepared` gets the prepared transaction,
    /// or `None` if the prepare ended it. See [`TxnState::Prepared`] and
    /// [`TxnState::WriteEnded`].
    pub(crate) fn with_txn<T>(
        &self,
        err: c_int,
        f: impl FnOnce(&dyn Transaction) -> Result<T, c_int>,
        prepared: impl FnOnce(Option<&PreparedTxn<'static>>) -> Result<T, c_int>,
    ) -> Result<T, c_int> {
        if self.has_child() {
            return Err(bad_txn());
        }
        match self.state().as_deref() {
            Some(TxnState::Read(txn)) => f(txn.txn()),
            Some(TxnState::Write(w)) => f(w.txn()),
            Some(TxnState::Prepared(p)) => prepared(Some(p.txn())),
            Some(TxnState::WriteEnded(_)) => prepared(None),
            Some(TxnState::Reset(_) | TxnState::Finished) => Err(err),
            None => Err(libc::EINVAL),
        }
    }

    /// Makes C's `TXN_DBI_EXIST(txn, dbi, validity)` check for a write
    /// transaction that `mdb_txn_prepare` is done with. In C such a
    /// transaction has `MDB_TXN_PREPARE`, or `MDB_TXN_FINISHED` if the
    /// prepare ended it.
    ///
    /// `user` selects the validity. It is `DB_USRVALID` if `user` is set,
    /// else `DB_VALID`.
    ///
    /// Returns:
    ///
    /// * `Some(Err(code))` if the check fails.
    /// * `Some(Ok(()))` if it passes. The caller then makes the checks
    ///   that C makes before `MDB_TXN_BLOCKED`, and returns `MDB_BAD_TXN`.
    /// * `None` for any other transaction.
    pub(crate) fn prepared_dbi(&self, dbi: MDB_dbi, user: bool) -> Option<Result<(), c_int>> {
        match self.state().as_deref()? {
            TxnState::Prepared(p) => Some(prepared_dbi_check(Some(p.txn()), dbi, user)),
            TxnState::WriteEnded(_) => Some(Err(libc::EINVAL)),
            _ => None,
        }
    }

    /// Runs `f` on the write transaction.
    ///
    /// Returns `EACCES` for a read-only transaction. C checks
    /// `MDB_TXN_RDONLY` first, so a reset read transaction gets `EACCES`
    /// too. Returns `MDB_BAD_TXN` while a nested transaction is active.
    pub(crate) fn with_write<T>(
        &self,
        f: impl FnOnce(&mut RwTxn<'static>) -> Result<T, c_int>,
    ) -> Result<T, c_int> {
        if !self.write {
            return Err(libc::EACCES);
        }
        if self.has_child() {
            return Err(bad_txn());
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Err(libc::EINVAL);
        };
        match &mut *state {
            TxnState::Write(w) => f(w.txn_mut()),
            TxnState::Prepared(_) | TxnState::WriteEnded(_) => Err(bad_txn()),
            TxnState::Read(_) | TxnState::Reset(_) | TxnState::Finished => Err(libc::EACCES),
        }
    }

    /// Whether the transaction is read-only. C's `MDB_TXN_RDONLY`.
    pub(crate) fn is_read_only(&self) -> bool {
        !self.write
    }

    /// `mdb_txn_reset`: detaches the cursors and releases the snapshot.
    /// "Cursor tracking" in the module documentation says what detaching
    /// means. Write transactions are left alone, as in C.
    pub(crate) fn reset(&self) {
        if self.write {
            return;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        if let TxnState::Read(_) = &*state {
            self.release_cursors(true);
            if let TxnState::Read(txn) = std::mem::replace(&mut *state, TxnState::Finished) {
                *state = TxnState::Reset(txn.reset());
            }
        }
    }

    /// Renews a reset or finished read transaction, for `mdb_txn_renew`.
    /// Returns `EINVAL` for any other transaction, as in C.
    pub(crate) fn renew(&self) -> c_int {
        if self.write {
            return libc::EINVAL;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return libc::EINVAL;
        };
        let renewed = match std::mem::replace(&mut *state, TxnState::Finished) {
            TxnState::Reset(inactive) => inactive.renew(),
            TxnState::Finished => match self.env().open_env() {
                // SAFETY: the environment outlives its transactions
                // (crate::erased rule 1).
                Some(env) => unsafe { ErasedRoTxn::begin(env) },
                None => return libc::EINVAL,
            },
            active @ (TxnState::Read(_)
            | TxnState::Write(_)
            | TxnState::Prepared(_)
            | TxnState::WriteEnded(_)) => {
                *state = active;
                return libc::EINVAL;
            }
        };
        match renewed {
            Ok(txn) => {
                self.txnid.set(rlmdb::Transaction::id(txn.txn()));
                *state = TxnState::Read(txn);
                crate::SUCCESS
            }
            Err(e) => e.to_err_code(),
        }
    }

    /// Commits a write transaction or ends a read transaction, for
    /// `mdb_txn_commit`. The handle is freed either way.
    ///
    /// C frees the handle also when the commit fails. The transaction is
    /// aborted then.
    ///
    /// An active child is committed first. If that fails, this
    /// transaction is aborted.
    ///
    /// # Safety
    ///
    /// `p` is a live handle from `mdb_txn_begin`. It is invalid afterwards.
    pub(crate) unsafe fn commit_and_free(p: *mut MDB_txn) -> c_int {
        // SAFETY: per this function's contract.
        let txn = unsafe { &*p };
        if txn.of_other_thread() {
            // SAFETY: per this function's contract.
            unsafe { MDB_txn::end_on_other_thread(p) };
            return WRITE_TXN_OF_OTHER_THREAD;
        }
        txn.assert_not_in_use("mdb_txn_commit");
        let child = txn.child.get();
        if !child.is_null() {
            // SAFETY: the active child is a live handle.
            let rc = unsafe { MDB_txn::commit_and_free(child) };
            if rc != crate::SUCCESS {
                // SAFETY: per this function's contract.
                unsafe { MDB_txn::end_and_free(p) };
                return rc;
            }
        }
        txn.release_cursors(true);
        // Keep the state borrowed while the transaction commits, as every
        // other operation does. The commit calls the main database's
        // comparison function when it writes the records of named
        // databases. If that function calls back with this transaction,
        // the borrow makes the call return EINVAL. If the call would free
        // the handle, `assert_not_in_use` aborts the process.
        let mut state = txn.state.borrow_mut();
        let rc = match std::mem::replace(&mut *state, TxnState::Finished) {
            TxnState::Write(w) => crate::rc(w.commit()),
            TxnState::Prepared(p) => crate::rc(p.commit()),
            // The prepare was an empty commit, so nothing is left to do.
            // C returns MDB_BAD_TXN here (KNOWN_C_BUGS.md row 61).
            TxnState::WriteEnded(true) => crate::SUCCESS,
            // A failed prepare aborted the transaction. In C it is
            // finished, and the commit returns MDB_BAD_TXN.
            TxnState::WriteEnded(false) => bad_txn(),
            TxnState::Read(_) | TxnState::Reset(_) | TxnState::Finished => crate::SUCCESS,
        };
        drop(state);
        // The commit has released the writer lock, also if it failed. The
        // thread is forgotten only now. The commit may call a comparison
        // function, and a call from there that waits for the lock must
        // still see that this thread holds it.
        txn.forget_writer_thread();
        // SAFETY: p came from Box::into_raw in mdb_txn_begin. No reference
        // derived from it outlives this call: the cursors are freed or
        // detached, the child has ended, the transaction has ended, and
        // the borrow of its state was dropped above.
        let handle = unsafe { Box::from_raw(p) };
        let parent = handle.parent;
        drop(handle);
        // SAFETY: a parent outlives its child. The child's borrow of the
        // parent ended with the commit above.
        if let Some(parent) = unsafe { MDB_txn::from_ptr(parent) } {
            parent.set_child(ptr::null_mut());
        }
        rc
    }

    /// Ends a top-level write transaction that `mdb_txn_commit` was called
    /// for on the wrong thread. Another thread began the transaction, and
    /// the writer lock belongs to that thread
    /// ([`MDB_txn::of_other_thread`]).
    ///
    /// The transaction ends as after a failed commit (C:
    /// `_mdb_txn_abort`). The changes are discarded. The active child, the
    /// cursors and the handle are freed. `lmdb.h` lets a program forget
    /// the handle after any commit, so nothing may be left for the program
    /// to free.
    ///
    /// The writer lock cannot be released from this thread. It stays held
    /// by the thread that began the transaction, as in C. The environment
    /// handle keeps that thread recorded. A new write transaction on that
    /// thread therefore returns [`WRITE_TXN_OPEN_ON_THIS_THREAD`] and does
    /// not wait for ever for a lock the thread holds itself. Other threads
    /// wait for the lock, as in C.
    ///
    /// # Safety
    ///
    /// `p` is a live handle from `mdb_txn_begin`; it is invalid afterwards.
    unsafe fn end_on_other_thread(p: *mut MDB_txn) {
        // SAFETY: per this function's contract.
        let txn = unsafe { &*p };
        txn.assert_not_in_use("mdb_txn_commit");
        let child = txn.child.get();
        if !child.is_null() {
            // SAFETY: the active child is a live handle. A nested
            // transaction may end on any thread.
            unsafe { MDB_txn::end_and_free(child) };
        }
        txn.release_cursors(true);
        let state = std::mem::replace(&mut *txn.state.borrow_mut(), TxnState::Finished);
        match state {
            TxnState::Write(w) => w.abort_leaving_writer_mutex(),
            TxnState::Prepared(p) => p.abort_leaving_writer_mutex(),
            // The other states hold no writer lock. `of_other_thread` is
            // false for them, so they do not get here.
            other => drop(other),
        }
        // SAFETY: as in commit_and_free. A top-level transaction has no
        // parent to update.
        drop(unsafe { Box::from_raw(p) });
    }

    /// Prepares the transaction, for `mdb_txn_prepare`. In LMDB 1.0 that
    /// is `_mdb_txn_commit` with `MDB_TXN_PREPARE`.
    ///
    /// As in C, some transactions are not prepared:
    ///
    /// * A read-only or nested transaction is committed, and its handle
    ///   is freed.
    /// * A prepared transaction returns `MDB_TXN_PENDING`.
    /// * A transaction that the prepare ended returns `MDB_BAD_TXN`.
    ///
    /// For every other transaction, the steps are:
    ///
    /// 1. An active child is committed. If that fails, this transaction
    ///    is aborted.
    /// 2. The cursors of the transaction are closed. Here the Rust cursor
    ///    behind each handle is dropped, see "Cursor tracking" in the
    ///    module documentation.
    /// 3. Everything but the meta page is written.
    ///
    /// The handle then holds a [`TxnState::Prepared`] transaction. It holds
    /// a [`TxnState::WriteEnded`] one if the transaction had nothing to
    /// write, or if the prepare failed. A failed prepare aborts the
    /// transaction, as in C.
    ///
    /// The handle stays allocated for `mdb_txn_commit` or `mdb_txn_abort`,
    /// unless the transaction was committed.
    ///
    /// # Safety
    ///
    /// `p` is a live handle from `mdb_txn_begin`. It is invalid afterwards
    /// if the transaction was read-only or nested.
    pub(crate) unsafe fn prepare(p: *mut MDB_txn) -> c_int {
        // SAFETY: per this function's contract.
        let txn = unsafe { &*p };
        if txn.of_other_thread() {
            // A prepare can end the transaction: when there is nothing to
            // write, or when it fails. That releases the writer lock,
            // which only the transaction's own thread can do.
            return WRITE_TXN_OF_OTHER_THREAD;
        }
        txn.assert_not_in_use("mdb_txn_prepare");
        if !txn.write || !txn.parent.is_null() {
            // SAFETY: per this function's contract.
            return unsafe { MDB_txn::commit_and_free(p) };
        }
        match &*txn.state.borrow() {
            TxnState::Prepared(_) => return rlmdb::MdbError::TxnPending.to_err_code(),
            TxnState::WriteEnded(_) => return bad_txn(),
            _ => {}
        }
        let child = txn.child.get();
        let mut rc = crate::SUCCESS;
        if !child.is_null() {
            // SAFETY: the active child is a live handle.
            rc = unsafe { MDB_txn::commit_and_free(child) };
        }
        // C calls mdb_cursors_close here, which frees the cursors.
        txn.release_cursors(false);
        let mut state = txn.state.borrow_mut();
        let TxnState::Write(w) = std::mem::replace(&mut *state, TxnState::WriteEnded(false)) else {
            return libc::EINVAL;
        };
        if rc != crate::SUCCESS {
            // The child's commit failed, so this transaction is aborted.
            drop(w);
            txn.forget_writer_thread();
            return rc;
        }
        match w.prepare() {
            Ok(prepared) if prepared.txn().ended() => {
                *state = TxnState::WriteEnded(true);
                txn.forget_writer_thread();
                crate::SUCCESS
            }
            Ok(prepared) => {
                // `mdb_txn_id` reports the ID that the commit publishes.
                // The prepare may have raised it, with the feature
                // `split-freelist`.
                txn.txnid.set(prepared.txn().id());
                *state = TxnState::Prepared(prepared);
                crate::SUCCESS
            }
            Err(e) => {
                txn.forget_writer_thread();
                e.to_err_code()
            }
        }
    }

    /// Ends the transaction, for `mdb_txn_abort`, and frees the handle. An
    /// active child is ended first.
    ///
    /// # Safety
    ///
    /// `p` is a live handle from `mdb_txn_begin`. It is invalid afterwards.
    pub(crate) unsafe fn end_and_free(p: *mut MDB_txn) {
        // SAFETY: per this function's contract.
        let txn = unsafe { &*p };
        if txn.of_other_thread() {
            abort_other_thread("mdb_txn_abort");
        }
        txn.assert_not_in_use("mdb_txn_abort");
        let child = txn.child.get();
        if !child.is_null() {
            // SAFETY: the active child is a live handle.
            unsafe { MDB_txn::end_and_free(child) };
        }
        txn.release_cursors(true);
        txn.forget_writer_thread();
        // SAFETY: as in commit_and_free. Dropping the state aborts.
        let handle = unsafe { Box::from_raw(p) };
        let parent = handle.parent;
        drop(handle);
        // SAFETY: as in commit_and_free.
        if let Some(parent) = unsafe { MDB_txn::from_ptr(parent) } {
            parent.set_child(ptr::null_mut());
        }
    }

    /// Aborts the process if an operation further up the stack is using
    /// this transaction.
    ///
    /// That is the case when `what`, which frees the handle, was called
    /// from a callback of that operation, such as a comparison function.
    /// Freeing the handle would leave the running operation with dangling
    /// references. In C this is undefined behaviour.
    fn assert_not_in_use(&self, what: &str) {
        if self.state.try_borrow_mut().is_err() {
            abort_in_use(what);
        }
    }

    /// Registers a cursor bound to this transaction.
    pub(crate) fn register_cursor(&self, c: NonNull<MDB_cursor>) {
        self.cursors.borrow_mut().push(c);
    }

    /// Forgets a cursor that was closed or renewed onto another
    /// transaction.
    pub(crate) fn unregister_cursor(&self, c: NonNull<MDB_cursor>) {
        self.cursors.borrow_mut().retain(|&x| x != c);
    }

    /// Drops the Rust state of every cursor bound to this transaction.
    ///
    /// With `end`, the cursors are also unbound from the transaction, and
    /// the handles of write cursors are freed, as C closes them with their
    /// transaction. `end` is set when a read transaction is reset and when
    /// a transaction is about to be freed.
    ///
    /// Without `end`, the cursors stay bound. That is the case in
    /// `mdb_txn_prepare` of a write transaction, which closes the cursors
    /// in C.
    fn release_cursors(&self, end: bool) {
        let mut cursors = self.cursors.borrow_mut();
        for c in cursors.iter() {
            // SAFETY: registered cursors are live. mdb_cursor_close
            // unregisters a cursor before it frees it.
            let cursor = unsafe { c.as_ref() };
            cursor.inner.borrow_mut().take();
            if end {
                cursor.txn.set(ptr::null_mut());
                if self.write {
                    // SAFETY: the handle came from Box::into_raw in
                    // mdb_cursor_open. All cursors of a write transaction
                    // are write cursors. lmdb.h forbids using a write
                    // cursor after its transaction ended, and C frees
                    // the cursor here too.
                    drop(unsafe { Box::from_raw(c.as_ptr()) });
                }
            }
        }
        if end {
            cursors.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// MDB_cursor
// ---------------------------------------------------------------------------

/// The Rust side of a cursor handle.
// The value lives inside the boxed MDB_cursor. The read cursor is large
// because of its fixed cursor stacks. Boxing it would only add an
// allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum CursorInner {
    /// A cursor of a read-only transaction.
    Read(ErasedRoCursor),
    /// A tracked cursor of a write transaction. The value is a handle
    /// into that transaction.
    Write(CursorId),
}

/// What an operation on a cursor gets to work with.
pub(crate) enum CursorAccess<'a> {
    /// A cursor of a read-only transaction.
    Read(&'a mut ErasedRoCursor),
    /// A cursor of a write transaction: the transaction and the handle.
    Write(&'a mut RwTxn<'static>, CursorId),
}

/// `MDB_cursor`, a cursor handle. It is opaque to C.
pub struct MDB_cursor {
    /// The transaction that this cursor is bound to. It is NULL once that
    /// read-only transaction was reset, committed or aborted
    /// (`MDB_txn::release_cursors`), until `mdb_cursor_renew` binds the
    /// cursor again.
    txn: Cell<*mut MDB_txn>,
    dbi: MDB_dbi,
    /// The persistent flags of the database when the cursor was opened.
    /// They are kept because C checks `MDB_DUPSORT` and `MDB_DUPFIXED`
    /// before the transaction state in a few places.
    db_flags: c_uint,
    /// The Rust cursor. It is `None` once the transaction was reset or
    /// ended, and after `mdb_txn_prepare` of a write transaction
    /// (`MDB_txn::release_cursors`).
    inner: RefCell<Option<CursorInner>>,
}

impl MDB_cursor {
    /// Makes a new cursor handle bound to `txn`. It is not yet registered
    /// with the transaction.
    pub(crate) fn new(
        txn: *mut MDB_txn,
        dbi: MDB_dbi,
        db_flags: c_uint,
        inner: CursorInner,
    ) -> MDB_cursor {
        MDB_cursor {
            txn: Cell::new(txn),
            dbi,
            db_flags,
            inner: RefCell::new(Some(inner)),
        }
    }

    /// The handle behind a C pointer.
    ///
    /// # Safety
    ///
    /// `p` is NULL or a live handle from `mdb_cursor_open`.
    pub(crate) unsafe fn from_ptr<'a>(p: *const MDB_cursor) -> Option<&'a MDB_cursor> {
        // SAFETY: per this function's contract.
        unsafe { p.as_ref() }
    }

    /// Returns the pointer of the bound transaction, or NULL if the cursor
    /// is detached.
    ///
    /// For a cursor of a write transaction with an active nested
    /// transaction, this is the innermost nested transaction. The cursor
    /// works through it. In C, `mdb_cursor_shadow` sets `mc_txn` to the
    /// child.
    pub(crate) fn txn_ptr(&self) -> *mut MDB_txn {
        if let (Some(txn), Some(_)) = (self.txn(), self.write_id()) {
            let child = txn.innermost_child();
            if !child.is_null() {
                return child;
            }
        }
        self.txn.get()
    }

    /// The bound transaction, if any.
    pub(crate) fn txn(&self) -> Option<&MDB_txn> {
        // SAFETY: a bound transaction is live. It detaches its cursors
        // before it is freed.
        unsafe { MDB_txn::from_ptr(self.txn.get()) }
    }

    /// The database of the cursor, C's `mc_dbi`.
    pub(crate) fn dbi(&self) -> MDB_dbi {
        self.dbi
    }

    /// The database flags captured at open.
    pub(crate) fn db_flags(&self) -> c_uint {
        self.db_flags
    }

    /// Returns the cursor's handle in its write transaction, if this is a
    /// cursor of a write transaction. C marks such a cursor with
    /// `C_UNTRACK`.
    pub(crate) fn write_id(&self) -> Option<CursorId> {
        match self.inner.try_borrow().ok()?.as_ref()? {
            CursorInner::Write(id) => Some(*id),
            CursorInner::Read(_) => None,
        }
    }

    /// Runs `f` on the cursor. Returns `EINVAL` for a detached cursor,
    /// which includes every cursor of a reset transaction, and for a
    /// cursor that `mdb_txn_prepare` closed.
    pub(crate) fn with_cursor<T>(
        &self,
        f: impl FnOnce(CursorAccess<'_>) -> Result<T, c_int>,
    ) -> Result<T, c_int> {
        let txn = self.txn().ok_or(libc::EINVAL)?;
        if let Some(id) = self.write_id() {
            // A cursor of an ancestor works through the active child, as
            // in C. The core accepts the handles of ancestors there.
            // SAFETY: the innermost child is NULL or a live handle, see
            // MDB_txn::innermost_child.
            let active = unsafe { MDB_txn::from_ptr(txn.innermost_child()) }.unwrap_or(txn);
            return active.with_write(|w| f(CursorAccess::Write(w, id)));
        }
        txn.with_read(bad_txn(), |_| {
            let mut inner = self.inner.try_borrow_mut().map_err(|_| libc::EINVAL)?;
            match inner.as_mut() {
                Some(CursorInner::Read(cursor)) => f(CursorAccess::Read(cursor)),
                _ => Err(libc::EINVAL),
            }
        })
    }

    /// Binds this cursor to `txn` with a fresh Rust cursor, for
    /// `mdb_cursor_renew`.
    ///
    /// # Safety
    ///
    /// `this` is a live cursor handle and `txn` a live transaction handle.
    pub(crate) unsafe fn rebind(
        this: NonNull<MDB_cursor>,
        txn: *mut MDB_txn,
        inner: ErasedRoCursor,
    ) {
        // SAFETY: per this function's contract.
        let c = unsafe { this.as_ref() };
        if let Some(old) = c.txn() {
            old.unregister_cursor(this);
        }
        // The old Rust cursor, if there is one, is dropped before the new
        // one is stored.
        c.inner.borrow_mut().take();
        c.txn.set(txn);
        *c.inner.borrow_mut() = Some(CursorInner::Read(inner));
        // SAFETY: per this function's contract.
        unsafe { &*txn }.register_cursor(this);
    }

    /// Frees a cursor handle, for `mdb_cursor_close`.
    ///
    /// # Safety
    ///
    /// `p` is a live handle from `mdb_cursor_open`. It is invalid
    /// afterwards.
    pub(crate) unsafe fn close(p: NonNull<MDB_cursor>) {
        // SAFETY: per this function's contract.
        let c = unsafe { p.as_ref() };
        if c.inner.try_borrow_mut().is_err() {
            // A read operation on this cursor is running. This call came
            // from one of its callbacks.
            abort_in_use("mdb_cursor_close");
        }
        if let Some(txn) = c.txn() {
            if let Some(id) = c.write_id() {
                if txn.has_child() {
                    // In C the child shadows the cursor (mc_backup), and
                    // mdb_cursor_close ignores it.
                    return;
                }
                // An operation on the transaction may be using this cursor.
                txn.assert_not_in_use("mdb_cursor_close");
                let _ = txn.with_write(|w| {
                    w.close_cursor(id);
                    Ok(())
                });
            }
            txn.unregister_cursor(p);
        }
        c.inner.borrow_mut().take();
        // SAFETY: p came from Box::into_raw in mdb_cursor_open and is no
        // longer registered anywhere.
        drop(unsafe { Box::from_raw(p.as_ptr()) });
    }
}
