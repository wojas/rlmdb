//! The 13 functions that LMDB 1.0's `lmdb.h` declares and 0.9's does not.
//! With them, a program built for C LMDB 1.0 links against every rlmdb
//! library.
//!
//! The C side is in `tests/lmdb-c/1.0`, in `lmdb.h`, `mdb.c` and
//! `module.c`. rlmdb's `include/lmdb.h`, which is LMDB 1.0's header,
//! declares the functions.
//!
//! # Implemented
//!
//! These work as in C 1.0:
//!
//! * `mdb_env_set_pagesize`. It does what `rlmdb_env_set_pagesize` does.
//! * `mdb_txn_flags`.
//! * `mdb_cursor_is_db`, see [`rlmdb::RoCursor::is_db`].
//! * Two-phase commit. `mdb_txn_prepare` goes to
//!   [`rlmdb::RwTxn::prepare`], and `mdb_env_rollback` goes to
//!   [`rlmdb::Environment::rollback`].
//! * Incremental backups of LMDB 1.0 environments. `mdb_env_incr_dumpfd`,
//!   `mdb_env_incr_dump` and `mdb_env_incr_loadfd` go to
//!   [`rlmdb::Environment::incr_dump`] and its path and load forms. They
//!   return `ENOTSUP` for an LMDB 0.9 environment.
//!
//! # Not implemented
//!
//! * Encryption and checksums: `mdb_env_set_encrypt` and
//!   `mdb_env_set_checksum`.
//! * Crypto modules: `mdb_modload`, `mdb_modunload` and `mdb_modsetup`.
//!
//! See `DUAL_FORMAT.md` §7.
//!
//! The functions that return an error code make C 1.0's argument checks
//! first, in C's order. A failed check returns `EINVAL`. They also return
//! `EINVAL` for a NULL handle, where C would crash. Then they return
//! `ENOTSUP` without changing anything.
//!
//! The module functions behave as follows:
//!
//! * `mdb_modload` returns `NULL` and an error message.
//! * `mdb_modunload` does nothing.
//! * `mdb_modsetup` makes `mdb_env_open` refuse an environment that it
//!   asked to encrypt or checksum.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::ptr;

use rlmdb::consts::MDB_RDONLY;

use crate::handles::{CursorAccess, MDB_cursor, MDB_env, MDB_txn};
use crate::txn::WRITE_TXN_OPEN_ON_THIS_THREAD;
use crate::types::*;
use crate::SUCCESS;

const EINVAL: c_int = libc::EINVAL;

/// What the unimplemented functions return after their argument checks.
const ENOTSUP: c_int = libc::ENOTSUP;

/// The message `mdb_modload` stores in `*errmsg`.
const MODLOAD_MESSAGE: &std::ffi::CStr = c"rlmdb does not support LMDB crypto modules";

/// Returns the open environment behind `env`. Returns `EINVAL` for NULL
/// and for an environment that is not open, where C would crash.
///
/// # Safety
///
/// `env` is NULL or a live handle.
unsafe fn open_env<'a>(env: *mut MDB_env) -> Result<&'a MDB_env, c_int> {
    // SAFETY: per this function's contract.
    match unsafe { MDB_env::from_ptr(env) } {
        Some(e) if e.open_env().is_some() => Ok(e),
        _ => Err(EINVAL),
    }
}

/// `mdb_env_set_pagesize`: set the size of DB pages of a new LMDB 1.0
/// environment, as [`rlmdb_env_set_pagesize`] does.
///
/// The checks are C 1.0's. The call returns `EINVAL` for NULL, after the
/// open, for a size outside 256 .. 65536 and for a size that is not a
/// power of two.
///
/// LMDB 0.9 has no page-size setting. `mdb_env_open` fails with `EINVAL`
/// if the environment turns out to be 0.9. That is the case for an
/// existing 0.9 file. It is also the case for a new environment in
/// `librlmdb` or the 0.9 stub without a request for 1.0.
///
/// [`rlmdb_env_set_pagesize`]: crate::format::rlmdb_env_set_pagesize
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_pagesize(env: *mut MDB_env, size: c_int) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    unsafe { crate::format::set_pagesize(env, i64::from(size)) }
}

/// `mdb_txn_flags` (C 1.0, `mdb.c` line 3663): store the transaction's
/// `MDB_RDONLY` flag in `*flags`.
///
/// * A read-only transaction gives `MDB_RDONLY`, also when it is reset.
/// * A write transaction gives 0, also when it is nested.
///
/// Returns `EINVAL` for a NULL transaction. Returns `EINVAL` for NULL
/// `flags` too, where C would crash.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_flags(txn: *mut MDB_txn, flags: *mut c_uint) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let Some(t) = (unsafe { MDB_txn::from_ptr(txn) }) else {
        return EINVAL;
    };
    if flags.is_null() {
        return EINVAL;
    }
    let value = if t.is_read_only() { MDB_RDONLY } else { 0 };
    // SAFETY: flags is non-NULL and writable (lmdb.h).
    unsafe { *flags = value };
    SUCCESS
}

/// `mdb_cursor_is_db` (C 1.0, `mdb.c` line 9843): returns 1 if the cursor
/// is on the record of a named database, else 0.
///
/// Such a record is a node with `F_SUBDATA` and without `F_DUPDATA`. Only
/// the main DB has such nodes.
///
/// The call never returns an error. It returns 0 in these cases too:
///
/// * a NULL cursor,
/// * a cursor that is not positioned,
/// * a cursor whose transaction cannot be used, because it is reset,
///   ended, or blocked by a nested transaction.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_is_db(cursor: *mut MDB_cursor) -> c_int {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    let Some(c) = (unsafe { MDB_cursor::from_ptr(cursor) }) else {
        return 0;
    };
    let is_db = c.with_cursor(|access| match access {
        CursorAccess::Read(rc) => Ok(rc.current_is_db()),
        CursorAccess::Write(w, id) => w.cursor_is_db(id).map_err(|e| e.to_err_code()),
    });
    c_int::from(is_db.unwrap_or(false))
}

/// `mdb_txn_prepare` (two-phase commit, C 1.0 `mdb.c` line 4659): write
/// everything the transaction changed, except the meta page.
///
/// The data is synced as a commit syncs it, and the transaction keeps the
/// writer lock. After the prepare, only `mdb_txn_commit` and
/// `mdb_txn_abort` finish the transaction. The commit writes the meta
/// page. See [`rlmdb::RwTxn::prepare`].
///
/// As in C:
///
/// * **Cursors.** The cursors of the transaction are closed. C frees them
///   at once. Here their handles stay allocated but unusable (`EINVAL`),
///   until `mdb_cursor_close` or the end of the transaction.
/// * **Calls on the prepared transaction.** Every call that checks
///   `MDB_TXN_BLOCKED` returns `MDB_BAD_TXN` after its handle checks.
///   These calls are `mdb_get`, `mdb_put`, `mdb_del`, `mdb_drop`,
///   `mdb_cursor_open`, `mdb_dbi_open`, `mdb_stat` and `mdb_txn_begin` of
///   a child. `mdb_dbi_flags`, `mdb_set_compare`, `mdb_set_dupsort`,
///   `mdb_cmp`, `mdb_dcmp`, `mdb_txn_id` and `mdb_txn_flags` still work.
///   A second `mdb_txn_prepare` returns `MDB_TXN_PENDING`.
/// * **An active child** is committed first. If that fails, the
///   transaction is aborted.
/// * **A read-only or a nested transaction** is committed, as by
///   `mdb_txn_commit`, which frees its handle.
/// * **A transaction with nothing to write** ends as an empty commit
///   does, and the writer lock is released. `mdb_txn_commit` then returns
///   0. C's returns `MDB_BAD_TXN` and frees memory it does not own
///   (`KNOWN_C_BUGS.md` row 61).
/// * **A failed prepare** aborts the transaction. `mdb_txn_abort` then
///   frees the handle. `mdb_txn_commit` returns `MDB_BAD_TXN` and frees
///   the handle. C returns the same and frees memory it does not own
///   (row 61).
///
/// Returns `EINVAL` for NULL, where C would crash.
///
/// `EPERM` ([`crate::txn::WRITE_TXN_OF_OTHER_THREAD`]) for a top-level
/// write transaction on another thread than the one that began it, on
/// systems where the writer lock belongs to that thread. The reason is
/// the same as for `mdb_txn_commit`: a prepare may end the transaction,
/// which releases the lock. Unlike the commit, the prepare leaves the
/// transaction open for its own thread. C does the same after a failed
/// prepare: it keeps the handle for the `mdb_txn_commit` or
/// `mdb_txn_abort` that follows.
#[no_mangle]
pub unsafe extern "C" fn mdb_txn_prepare(txn: *mut MDB_txn) -> c_int {
    if txn.is_null() {
        return EINVAL;
    }
    // SAFETY: txn is a live handle (lmdb.h). A read-only or nested one is
    // freed, as mdb_txn_commit frees it.
    unsafe { MDB_txn::prepare(txn) }
}

/// `mdb_env_rollback` (two-phase commit, C 1.0 `mdb.c` line 4668): undo
/// the last commit, transaction `txnid`.
///
/// The call overwrites the meta page of that commit with one that holds
/// no snapshot, with the bytes that C writes. The previous snapshot is
/// then current again. The call runs under the writer lock. See
/// [`rlmdb::Environment::rollback`].
///
/// # Errors
///
/// * `MDB_CANT_ROLLBACK` if `txnid` is not the newest snapshot, or if
///   there is no snapshot before it, as in C.
/// * `MDB_CANT_ROLLBACK` if the previous meta page was itself rolled
///   back. This case is not in C (`KNOWN_C_BUGS.md` row 62).
/// * `MDB_CANT_ROLLBACK` if a read transaction still uses `txnid`. This
///   case is not in C either (row 63).
/// * `EACCES` for a read-only environment. C returns `EBADF`, and the
///   environment becomes unusable.
/// * `EINVAL` for NULL or an environment that is not open. C would crash.
/// * [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`) on a thread that has a
///   write transaction of the same handle open. Nothing is rolled back.
///   C waits for ever for the writer lock, which that thread holds. With
///   `MDB_NOLOCK`, and on Windows, C goes on. It rolls back the snapshot
///   that the open transaction is built on. The commit of that
///   transaction then lands on top of the rolled-back state.
///
/// # With `MDB_PREVSNAPSHOT`
///
/// Before the first commit of the environment, `mdb_env_info` reports the
/// txnid of the previous snapshot. The newest commit, the one to roll
/// back, is therefore that txnid plus one.
///
/// The rollback is C's. After it, the flag ends as it does after the
/// first commit:
///
/// * The lock is shared.
/// * `mdb_env_get_flags` no longer reports the flag.
/// * `mdb_env_info` and `mdb_env_stat` report the snapshot that is now
///   the newest.
///
/// C keeps the flag, which then reports the page the rollback wrote
/// (row 71).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_rollback(env: *mut MDB_env, txnid: usize) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) => e,
        Err(code) => return code,
    };
    if e.writer_is_this_thread() {
        // The rollback waits for the writer lock, which this thread holds.
        return WRITE_TXN_OPEN_ON_THIS_THREAD;
    }
    match e.open_env() {
        Some(open) => crate::rc(open.rollback(txnid as u64)),
        None => EINVAL,
    }
}

/// `mdb_env_set_encrypt`: not implemented.
///
/// The call makes C 1.0's checks first. It returns `EINVAL` if `env`,
/// `func` or `key` is NULL, or if the environment is open. Otherwise it
/// returns `ENOTSUP`, and the environment stays unencrypted.
/// `mdb_env_open` creates a plain environment, and refuses an encrypted
/// 1.0 file with `MDB_ENV_ENCRYPTION`.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_encrypt(
    env: *mut MDB_env,
    func: Option<MDB_enc_func>,
    key: *const MDB_val,
    _size: c_uint,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if func.is_none() || key.is_null() || e.open_env().is_some() {
        return EINVAL;
    }
    ENOTSUP
}

/// `mdb_env_set_checksum`: not implemented.
///
/// The call makes C 1.0's checks first. It returns `EINVAL` if `env` or
/// `func` is NULL, if `size` is 0, or if the environment is open.
/// Otherwise it returns `ENOTSUP`, and the environment stays without
/// checksums. `mdb_env_open` refuses a checksummed 1.0 file with
/// `MDB_BAD_CHECKSUM`.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_checksum(
    env: *mut MDB_env,
    func: Option<MDB_sum_func>,
    size: c_uint,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if func.is_none() || size == 0 || e.open_env().is_some() {
        return EINVAL;
    }
    ENOTSUP
}

/// The caller's descriptor for the duration of a call, as the file that a
/// dump writes or a load reads.
///
/// * `File` is a duplicate of the descriptor. It shares the position of
///   the original.
/// * `Unusable` stands for a descriptor that cannot be used. It holds the
///   error that C's first `write` or `read` on the descriptor gets. That
///   is `EBADF`, and `ERROR_INVALID_HANDLE` on Windows. As in C, the
///   error only matters once something is written or read.
enum Handle {
    File(File),
    Unusable(c_int),
}

impl Handle {
    /// Makes the `Handle` for the descriptor that the caller passed.
    ///
    /// # Safety
    ///
    /// Unless `fd` is -1, it is an open file of the caller, as `lmdb.h`
    /// requires. It stays open for the duration of the call. On Windows
    /// `fd` is a handle, and the exceptions are NULL and
    /// `INVALID_HANDLE_VALUE`.
    unsafe fn of(fd: mdb_filehandle_t) -> Handle {
        // SAFETY: per this function's contract. The handle is only
        // borrowed to duplicate it.
        let Some(fd) = (unsafe { crate::platform::borrow_handle(fd) }) else {
            return Handle::Unusable(crate::platform::BAD_HANDLE);
        };
        match fd.try_clone_to_owned() {
            Ok(owned) => Handle::File(File::from(owned)),
            Err(e) => Handle::Unusable(e.raw_os_error().unwrap_or(crate::platform::BAD_HANDLE)),
        }
    }
}

impl Write for Handle {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Handle::File(f) => f.write(buf),
            Handle::Unusable(code) => Err(io::Error::from_raw_os_error(*code)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Handle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Handle::File(f) => f.read(buf),
            Handle::Unusable(code) => Err(io::Error::from_raw_os_error(*code)),
        }
    }
}

/// `mdb_env_incr_dumpfd` (C 1.0, `mdb.c` line 11825): write an incremental
/// dump of the environment since transaction `txnid` to `fd`.
///
/// The dump is written from the current position of `fd`. `fd` is not
/// closed and not synced.
///
/// The dump holds the meta pages and the pages that later transactions
/// wrote. That is what C 1.0 writes, except for the stale pages that C
/// takes for pages (`KNOWN_C_BUGS.md` row 72). See
/// [`rlmdb::Environment::incr_dump`].
///
/// # Errors
///
/// * `EINVAL` for NULL or an environment that is not open. C would crash.
/// * `ENOTSUP` for an LMDB 0.9 environment.
/// * The error of the first write, for a descriptor that cannot be one,
///   as in C. If there is nothing to write, there is no error. Such a
///   descriptor is -1, and on Windows NULL or `INVALID_HANDLE_VALUE`.
/// * [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`) on a thread that has a
///   write transaction of the same handle open. The dump holds the writer
///   lock while it reads the meta pages, as a plain copy does. C waits for
///   ever there. With `MDB_NOLOCK`, C takes no lock and dumps. On
///   Windows, with a lock file, the dump works on that thread, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_incr_dumpfd(
    env: *mut MDB_env,
    fd: mdb_filehandle_t,
    txnid: usize,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) => e,
        Err(code) => return code,
    };
    let env = match env_to_dump(e) {
        Ok(env) => env,
        Err(code) => return code,
    };
    // SAFETY: fd is the caller's open descriptor for this call (lmdb.h).
    let out = unsafe { Handle::of(fd) };
    crate::rc(env.incr_dump(out, txnid as u64))
}

/// `mdb_env_incr_dump` (C 1.0, `mdb.c` line 11958): does what
/// [`mdb_env_incr_dumpfd`] does, into a new file `path`.
///
/// `path` names the file itself. The file must not exist yet, else the
/// call returns `EEXIST`. The file is created as `mdb_env_copy` creates
/// its file.
///
/// # Errors
///
/// * `EINVAL` for a NULL `env` or `path`, or an environment that is not
///   open. C would crash.
/// * `ENOTSUP` for an LMDB 0.9 environment, before any file is created.
/// * [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`) on a thread that has a
///   write transaction of the same handle open, before any file is
///   created. See [`mdb_env_incr_dumpfd`].
///
/// # A difference from C
///
/// C 1.0 also sets `MDB_NOSUBDIR` in the flags of the environment, for
/// good. A later `mdb_env_copy` then takes its path for the file. rlmdb
/// does not set the flag (`KNOWN_C_BUGS.md` row 74).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_incr_dump(
    env: *mut MDB_env,
    path: *const c_char,
    txnid: usize,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(_) if path.is_null() => return EINVAL,
        Ok(e) => e,
        Err(code) => return code,
    };
    let env = match env_to_dump(e) {
        Ok(env) => env,
        Err(code) => return code,
    };
    // SAFETY: path is a NUL-terminated string (lmdb.h).
    let path = unsafe { std::ffi::CStr::from_ptr(path) };
    let path = crate::platform::path_from_c(path);
    crate::rc(env.incr_dump_to_path(path, txnid as u64))
}

/// Returns the open environment of `e` for an incremental dump, or an
/// error code.
///
/// * `EINVAL` if the environment is not open.
/// * [`WRITE_TXN_OPEN_ON_THIS_THREAD`] on a thread that has a write
///   transaction of the handle open. The dump would wait for the writer
///   lock, which that thread holds. See
///   [`MDB_env::meta_read_would_deadlock`] for Windows.
///
/// An LMDB 0.9 environment is left to the dump, which returns `ENOTSUP`
/// without taking the lock. So that code comes first.
fn env_to_dump(e: &MDB_env) -> Result<&rlmdb::Environment, c_int> {
    let env = e.open_env().ok_or(EINVAL)?;
    if env.format() == rlmdb::Format::V10 && e.meta_read_would_deadlock(env) {
        return Err(WRITE_TXN_OPEN_ON_THIS_THREAD);
    }
    Ok(env)
}

/// `mdb_env_incr_loadfd` (C 1.0, `mdb.c` line 11978): apply the
/// incremental dump read from `fd` to the data file of the environment.
///
/// `fd` is read to its end. See [`rlmdb::Environment::incr_load`].
///
/// `lmdb.h` asks for an environment opened with `MDB_WRITEMAP`. Here the
/// environment need not be opened with that flag.
///
/// # Errors
///
/// * `EINVAL` for NULL or an environment that is not open. C would crash.
/// * `ENOTSUP` for an LMDB 0.9 environment.
/// * `EBUSY` while one of these exists. C loads under it.
///   * A transaction of this process: a read transaction that pins a
///     snapshot, or a write transaction.
///   * Without a lock file, also a reset transaction of this process, of
///     any handle of the file.
///   * A reader of another process that pins a snapshot.
///
/// # Checks of the input
///
/// The input is checked where C's is not (`KNOWN_C_BUGS.md` row 66).
/// These fail the load:
///
/// * a read error,
/// * an input that ends inside a page (`EIO`),
/// * a page that would land past the map (`MDB_CORRUPTED`),
/// * a descriptor that cannot be one. C takes it for an empty input.
///
/// # An interrupted load
///
/// The meta pages of each dump are written after its data pages, and
/// each step is synced. C writes the meta pages first and does not sync
/// (row 65).
///
/// An interrupted load keeps the meta pages of the base. The snapshot of
/// the base stays whole only if the dump spans at most two commits. A
/// stream cut at a record boundary cannot be detected.
///
/// Load onto a copy that can be thrown away, or keep the base until the
/// load has succeeded.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_incr_loadfd(env: *mut MDB_env, fd: mdb_filehandle_t) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) => e,
        Err(code) => return code,
    };
    let Some(env) = e.open_env() else {
        return EINVAL;
    };
    // SAFETY: fd is the caller's open descriptor for this call (lmdb.h).
    let input = unsafe { Handle::of(fd) };
    crate::rc(env.incr_load_shared(input))
}

/// `mdb_modload` (`module.c`): load a crypto module. Not supported.
///
/// The call loads nothing and returns NULL. If `errmsg` is not NULL, it
/// stores a static message there: "rlmdb does not support LMDB crypto
/// modules". C does the same when its `dlopen` fails. `*mcf_ptr` is not
/// touched, as in C.
///
/// C 1.0 would crash on a NULL `errmsg`.
#[no_mangle]
pub unsafe extern "C" fn mdb_modload(
    _file: *const c_char,
    _symname: *const c_char,
    _mcf_ptr: *mut *mut MDB_crypto_funcs,
    errmsg: *mut *mut c_char,
) -> *mut c_void {
    // SAFETY: errmsg is NULL or writable (lmdb.h).
    if let Some(out) = unsafe { errmsg.as_mut() } {
        // The caller must not modify or free the message. C's message
        // comes from dlerror() or is a literal.
        *out = MODLOAD_MESSAGE.as_ptr().cast_mut();
    }
    ptr::null_mut()
}

/// `mdb_modunload` (`module.c`): unload a crypto module. The call does
/// nothing, because [`mdb_modload`] never returns a handle.
#[no_mangle]
pub unsafe extern "C" fn mdb_modunload(_handle: *mut c_void) {}

/// `mdb_modsetup` (`module.c`): set an environment up with the functions
/// of a crypto module.
///
/// C does this with two calls, and ignores their results:
///
/// * `mdb_env_set_checksum`, if the module has a checksum function,
/// * `mdb_env_set_encrypt`, if the module has an encryption function and
///   `passphrase` is not NULL.
///
/// Neither is implemented, and this function cannot report that. So where
/// C would set either up on an environment that is not open, this
/// function records the request. `mdb_env_open` then fails with
/// `ENOTSUP`. It does not create or open an environment without the
/// encryption or checksums that the program asked for.
///
/// Nothing happens in these cases:
///
/// * A NULL `env` or `cf`. C would crash.
/// * An open environment. C's calls fail there.
/// * A module without such functions.
///
/// The `mcf_str2key` of the module is not called.
#[no_mangle]
pub unsafe extern "C" fn mdb_modsetup(
    env: *mut MDB_env,
    cf: *mut MDB_crypto_funcs,
    passphrase: *const c_char,
) {
    // SAFETY: env is NULL or a live handle. cf is NULL or points to a
    // valid MDB_crypto_funcs. lmdb.h requires both.
    let (Some(e), Some(cf)) = (unsafe { MDB_env::from_ptr(env) }, unsafe { cf.as_ref() }) else {
        return;
    };
    if e.open_env().is_some() {
        return;
    }
    // mdb_env_set_checksum refuses a size of 0. mdb_env_set_encrypt is
    // only called with a passphrase.
    let checksums = cf.mcf_sumfunc.is_some() && cf.mcf_sumsize != 0;
    let encryption = cf.mcf_encfunc.is_some() && !passphrase.is_null();
    if checksums || encryption {
        e.config().crypto_requested = true;
    }
}
