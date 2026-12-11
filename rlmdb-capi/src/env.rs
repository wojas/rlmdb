//! `lmdb.h` section "Environment": `mdb_env_*`, plus `mdb_reader_list`
//! and `mdb_reader_check`.
//!
//! An `MDB_env` collects settings until `mdb_env_open`, which builds an
//! [`Environment`] with them. Functions that need an open environment and
//! would crash or misbehave in C before the open return `EINVAL`.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::atomic::Ordering;

use rlmdb::consts::{CHANGEABLE, CHANGELESS};
use rlmdb::{Environment, EnvironmentBuilder, EnvironmentFlags};

use crate::handles::{lock, EnvConfig, MDB_env};
use crate::types::*;
use crate::{rc, Profile, SUCCESS};

const EINVAL: c_int = libc::EINVAL;

/// The open environment behind `env`, or `EINVAL`.
///
/// # Safety
///
/// `env` is NULL or a live handle.
unsafe fn open_env<'a>(env: *mut MDB_env) -> Result<&'a Environment, c_int> {
    // SAFETY: per this function's contract.
    unsafe { MDB_env::from_ptr(env) }
        .and_then(MDB_env::open_env)
        .ok_or(EINVAL)
}

/// Turns `Result<(), code>` into a return code.
fn code(r: Result<(), c_int>) -> c_int {
    r.err().unwrap_or(SUCCESS)
}

/// The builder that `mdb_env_open` opens with. It holds the settings in
/// `config` and the flags given to `mdb_env_open`, `flags`.
///
/// [`mdb_env_get_maxkeysize`] uses the same builder before the open, to
/// find the format that a new environment would get.
fn builder_of(config: &EnvConfig, flags: c_uint) -> EnvironmentBuilder {
    let mut builder = Environment::builder();
    builder
        .map_size(config.map_size)
        .max_readers(config.max_readers)
        .max_dbs(config.max_dbs)
        .flags(EnvironmentFlags::from_bits_retain(flags | config.flags))
        .fallback_format(config.fallback_format)
        .read_environment(config.read_environment)
        .set_feature_requests(config.features);
    if let Some(format) = config.format {
        builder.format(format);
    }
    if let Some(page_size) = config.page_size {
        builder.page_size(page_size);
    }
    builder
}

/// `mdb_env_create` of the library of `profile`: create an LMDB
/// environment handle.
///
/// The profile decides the format of a new environment that is opened
/// through the handle, if nothing else does. That is the case when the
/// program asks for no format, the process has no default and
/// `RLMDB_DEFAULT_FORMAT` is not set. The format is then
/// [`Profile::default_format`]: LMDB 1.0 in the LMDB 1.0 stub, else 0.9.
///
/// The handle reads rlmdb's environment variables at the open
/// (`RLMDB_FEATURES`, `RLMDB_DEFAULT_FORMAT`). It does not read them if
/// the program turns that off with
/// [`rlmdb_env_read_environment`](crate::feature::rlmdb_env_read_environment),
/// or if `RLMDB_IGNORE_ENV` is set.
///
/// Each artifact exports this function as `mdb_env_create`
/// ([`artifact_symbols!`](crate::artifact_symbols)).
///
/// # Safety
///
/// `env` is NULL or writable.
pub unsafe fn env_create(profile: Profile, env: *mut *mut MDB_env) -> c_int {
    if env.is_null() {
        return EINVAL;
    }
    let handle = Box::into_raw(Box::new(MDB_env::new(profile.default_format())));
    // SAFETY: env is non-NULL and writable (lmdb.h).
    unsafe { *env = handle };
    SUCCESS
}

/// `mdb_env_open`: open an environment handle.
///
/// # Flags
///
/// Flags set earlier with `mdb_env_set_flags` are added to `flags`, as in
/// C.
///
/// * Unknown flags give `EINVAL`. LMDB 1.0's `MDB_ENCRYPT` and
///   `MDB_REMAP_CHUNKS` are among them.
/// * LMDB 1.0's `MDB_PREVSNAPSHOT` works for environments of either
///   format, as in C 1.0. A writer gets `MDB_ENV_BUSY` while another
///   process has the environment open. The differences from C are listed
///   at [`rlmdb::EnvironmentFlags::PREV_SNAPSHOT`]: the bugs of C 1.0 are
///   not ported (`KNOWN_C_BUGS.md` rows 67 to 71).
/// * `MDB_FIXEDMAP`, `MDB_MAPASYNC` and `MDB_NOMEMINIT` are accepted and
///   ignored.
/// * `MDB_WRITEMAP` is accepted. There is no writable map, but C's limits
///   apply: no nested transactions. On OpenBSD the flag is refused with
///   `ENOTSUP`, unless `MDB_RDONLY` drops it.
/// * `MDB_NOTLS` is accepted. This implementation always behaves that
///   way.
///
/// # Opening an environment twice
///
/// Opening an environment that this process already has open fails with
/// `EBUSY`. There is one exception: any number of `MDB_NOLOCK` handles
/// may open one environment. They share one in-process reader table and
/// writer lock.
///
/// The exception does not cover these handles, which refuse each other:
///
/// * a handle with a lock file and a `MDB_NOLOCK` handle;
/// * a `MDB_NOLOCK` handle opened with `MDB_PREVSNAPSHOT` and any other
///   handle, until the first commit of the former.
///
/// # Format
///
/// An existing data file is opened in its format, LMDB 0.9 or 1.0. If a
/// format was requested with `rlmdb_env_set_format` and the file has the
/// other one, the open fails with `MDB_VERSION_MISMATCH`.
///
/// A new data file is created in the first format that one of these
/// names:
///
/// 1. the format requested with `rlmdb_env_set_format`
///    ([`rlmdb::EnvironmentBuilder::format`]);
/// 2. the process default, set with `rlmdb_set_default_format`;
/// 3. the experimental `RLMDB_DEFAULT_FORMAT` variable;
/// 4. the library's format ([`env_create`],
///    [`rlmdb::EnvironmentBuilder::fallback_format`]): LMDB 1.0 in the
///    LMDB 1.0 stub, else 0.9.
///
/// A page size set with `mdb_env_set_pagesize` applies to a new 1.0
/// environment ([`rlmdb::EnvironmentBuilder::page_size`]).
///
/// `RLMDB_DEFAULT_FORMAT` and `RLMDB_FEATURES` are read only if the
/// handle reads rlmdb's environment variables. It does not read them
/// after `rlmdb_env_read_environment` turned that off, or when
/// `RLMDB_IGNORE_ENV` is set.
///
/// # Features
///
/// The features ([`crate::feature`]) are resolved first, before any file
/// is touched. An unknown name in `RLMDB_FEATURES` fails the open with
/// `RLMDB_UNKNOWN_FEATURE`. A `-` on a fixed feature there fails it with
/// `RLMDB_FEATURE_IS_FIXED`.
///
/// # After `mdb_modsetup`
///
/// The open returns `ENOTSUP` after `mdb_modsetup` asked for encryption or
/// checksums, which rlmdb does not implement
/// ([`crate::v10::mdb_modsetup`]). The program cannot see that
/// `mdb_modsetup` failed, and it must not get a plain environment instead.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_open(
    env: *mut MDB_env,
    path: *const c_char,
    flags: c_uint,
    mode: mdb_mode_t,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if e.open_env().is_some() || flags & !(CHANGEABLE | CHANGELESS) != 0 || path.is_null() {
        return EINVAL;
    }
    // SAFETY: path is a NUL-terminated string (lmdb.h).
    let path = unsafe { CStr::from_ptr(path) };
    // mdb_mode_t is u16 on macOS and with MinGW, u32 on Linux, i32 with MSVC.
    #[allow(clippy::unnecessary_cast)]
    let mode = mode as u32;
    let config = *e.config();
    if config.crypto_requested {
        return libc::ENOTSUP;
    }
    let builder = builder_of(&config, flags);
    match builder.open_with_permissions(crate::platform::path_from_c(path), mode) {
        Ok(opened) => {
            e.set_opened(opened, path.to_owned());
            SUCCESS
        }
        Err(err) => err.to_err_code(),
    }
}

/// `mdb_env_close`: close the environment and release the memory map.
/// All transactions and cursors must have been closed before (as in C).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_close(env: *mut MDB_env) {
    if !env.is_null() {
        // SAFETY: `env` came from `Box::into_raw` in `mdb_env_create`.
        // lmdb.h says that it is not used after this call.
        drop(unsafe { Box::from_raw(env) });
    }
}

/// `mdb_env_stat`: return statistics about the environment. They are
/// those of its main DB in the latest snapshot.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_stat(env: *mut MDB_env, stat: *mut MDB_stat) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) if !stat.is_null() => e,
        _ => return EINVAL,
    };
    match e.stat() {
        Ok(s) => {
            // SAFETY: stat is non-NULL and writable (lmdb.h).
            unsafe { *stat = s.into() };
            SUCCESS
        }
        Err(err) => err.to_err_code(),
    }
}

/// `mdb_env_info`: return information about the environment.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_info(env: *mut MDB_env, info: *mut MDB_envinfo) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) if !info.is_null() => e,
        _ => return EINVAL,
    };
    match e.info() {
        Ok(i) => {
            let out = MDB_envinfo {
                me_mapaddr: i.map_address as *mut c_void,
                me_mapsize: i.map_size,
                me_last_pgno: i.last_pgno,
                me_last_txnid: i.last_txnid,
                me_maxreaders: i.max_readers,
                // 0 without a lock file, as in C. The read transactions
                // are then tracked in memory, which C does not do
                // (KNOWN_C_BUGS.md row 35).
                me_numreaders: i.num_readers,
            };
            // SAFETY: info is non-NULL and writable (lmdb.h).
            unsafe { *info = out };
            SUCCESS
        }
        Err(err) => err.to_err_code(),
    }
}

/// `mdb_env_sync`: flush the data buffers to disk. `EACCES` for a
/// read-only environment.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_sync(env: *mut MDB_env, force: c_int) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    match unsafe { open_env(env) } {
        Ok(e) => rc(e.sync(force != 0)),
        Err(code) => code,
    }
}

/// `mdb_env_set_flags`: set environment flags.
///
/// Only `MDB_NOSYNC`, `MDB_NOMETASYNC`, `MDB_MAPASYNC` and `MDB_NOMEMINIT`
/// can be changed. Other flags give `EINVAL`. LMDB 1.0's `MDB_ENCRYPT` is
/// among them, because encryption is not implemented.
///
/// Before `mdb_env_open` the flags are remembered for the open.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_flags(
    env: *mut MDB_env,
    flags: c_uint,
    onoff: c_int,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if flags & !CHANGEABLE != 0 {
        return EINVAL;
    }
    if let Some(open) = e.open_env() {
        return rc(open.set_flags(EnvironmentFlags::from_bits_retain(flags), onoff != 0));
    }
    let mut config = e.config();
    if onoff != 0 {
        config.flags |= flags;
    } else {
        config.flags &= !flags;
    }
    SUCCESS
}

/// `mdb_env_get_flags`: get environment flags.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_get_flags(env: *mut MDB_env, flags: *mut c_uint) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if flags.is_null() {
        return EINVAL;
    }
    let value = match e.open_env() {
        Some(open) => open.flags().bits(),
        None => e.config().flags,
    };
    // SAFETY: flags is non-NULL and writable (lmdb.h).
    unsafe { *flags = value & (CHANGEABLE | CHANGELESS) };
    SUCCESS
}

/// `mdb_env_get_path`: return the path that was used in `mdb_env_open`
/// (NULL before the open).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_get_path(env: *mut MDB_env, path: *mut *const c_char) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if path.is_null() {
        return EINVAL;
    }
    let value = e.path().map_or(ptr::null(), |p| p.as_ptr());
    // SAFETY: path is non-NULL and writable (lmdb.h).
    unsafe { *path = value };
    SUCCESS
}

/// `mdb_env_get_fd`: return the file descriptor of the data file (-1
/// before the open).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_get_fd(env: *mut MDB_env, fd: *mut mdb_filehandle_t) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if fd.is_null() {
        return EINVAL;
    }
    let value = e.open_env().map_or(crate::platform::NO_HANDLE, |open| {
        crate::platform::raw_handle(open.data_file())
    });
    // SAFETY: fd is non-NULL and writable (lmdb.h).
    unsafe { *fd = value };
    SUCCESS
}

/// `mdb_env_set_mapsize`: set the size of the memory map.
///
/// Before `mdb_env_open` the size is remembered for the open.
///
/// On an open environment the data file is mapped again with the new
/// size, raised to cover the pages in use. A size of 0 means the size
/// recorded in the file. That is how a program recovers from
/// `MDB_MAP_RESIZED`.
///
/// Unlike C, read transactions may still be active. They keep the map
/// they started with. While a write transaction is active the call
/// returns `EINVAL`, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_mapsize(env: *mut MDB_env, size: usize) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if let Some(open) = e.open_env() {
        return rc(open.set_map_size(size));
    }
    e.config().map_size = size;
    SUCCESS
}

/// `mdb_env_set_maxreaders`: set the maximum number of threads/reader
/// slots.
///
/// Only before `mdb_env_open`. The count must be at least 1 and at most
/// `MAX_READERS_LIMIT` (1,048,576). A larger count gives `EINVAL`. C
/// takes any count above zero, and four billion make a 256 GiB lock file
/// (`KNOWN_C_BUGS.md` row 60, `DETAILS.md`).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_maxreaders(env: *mut MDB_env, readers: c_uint) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    match unsafe { MDB_env::from_ptr(env) } {
        Some(e)
            if e.open_env().is_none()
                && (1..=rlmdb::consts::MAX_READERS_LIMIT).contains(&readers) =>
        {
            e.config().max_readers = readers;
            SUCCESS
        }
        _ => EINVAL,
    }
}

/// `mdb_env_get_maxreaders`: get the maximum number of reader slots.
/// After the open this is the size of the lock file's table, which may be
/// larger than requested.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_get_maxreaders(env: *mut MDB_env, readers: *mut c_uint) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    if readers.is_null() {
        return EINVAL;
    }
    let value = match e.open_env() {
        Some(open) => open.max_readers(),
        None => e.config().max_readers,
    };
    // SAFETY: readers is non-NULL and writable (lmdb.h).
    unsafe { *readers = value };
    SUCCESS
}

/// `mdb_env_set_maxdbs`: set the maximum number of named databases.
///
/// Only before `mdb_env_open`, and at most `MAX_DBS_LIMIT` (1,048,576). A
/// larger count gives `EINVAL`. C takes any count and breaks above about
/// 35 million (`KNOWN_C_BUGS.md` row 54, `DETAILS.md`).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_maxdbs(env: *mut MDB_env, dbs: MDB_dbi) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    match unsafe { MDB_env::from_ptr(env) } {
        Some(e) if e.open_env().is_none() && dbs <= rlmdb::consts::MAX_DBS_LIMIT => {
            e.config().max_dbs = dbs;
            SUCCESS
        }
        _ => EINVAL,
    }
}

/// `mdb_env_get_maxkeysize`: the maximum size of keys and `MDB_DUPSORT`
/// data.
///
/// **For an open environment** this is its own limit
/// ([`rlmdb::Environment::max_key_size`]). The limit is 511 for LMDB 0.9.
/// For 1.0 it follows from the page size, for example 1978 on 4 KiB
/// pages.
///
/// **Before the open** this is the limit of a new environment as it would
/// be created now:
///
/// * 511 if it would be LMDB 0.9.
/// * If it would be LMDB 1.0, the 1.0 limit for the page size it would
///   get. That is the size set with `mdb_env_set_pagesize`, else the page
///   size of the OS.
///
/// The format it would get is the one requested with
/// `rlmdb_env_set_format`, else the process default, else the one that
/// the `RLMDB_DEFAULT_FORMAT` variable names, else the library's format
/// ([`rlmdb::EnvironmentBuilder::new_env_format`]).
///
/// An existing file of the other format or with another page size changes
/// the limit at the open.
///
/// C 1.0 returns 0 before the open, because it computes the limit only in
/// `mdb_env_open`.
///
/// **For a NULL handle** this is 511, as in C 0.9.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_get_maxkeysize(env: *mut MDB_env) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let size = match unsafe { MDB_env::from_ptr(env) } {
        Some(e) => match e.open_env() {
            Some(open) => open.max_key_size(),
            None => {
                let config = *e.config();
                let format = builder_of(&config, 0).new_env_format();
                match format {
                    rlmdb::Format::V10 => format
                        .layout()
                        .max_key_size(crate::format::new_page_size(format, config.page_size)),
                    rlmdb::Format::V09 => rlmdb::consts::MDB_MAXKEYSIZE,
                }
            }
        },
        None => rlmdb::consts::MDB_MAXKEYSIZE,
    };
    c_int::try_from(size).unwrap_or(c_int::MAX)
}

/// `mdb_env_set_userctx`: set application information associated with the
/// environment.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_userctx(env: *mut MDB_env, ctx: *mut c_void) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    match unsafe { MDB_env::from_ptr(env) } {
        Some(e) => {
            e.userctx.store(ctx, Ordering::Relaxed);
            SUCCESS
        }
        None => EINVAL,
    }
}

/// `mdb_env_get_userctx`: get the application information associated with
/// the environment (NULL for a NULL handle).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_get_userctx(env: *mut MDB_env) -> *mut c_void {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    unsafe { MDB_env::from_ptr(env) }.map_or(ptr::null_mut(), |e| e.userctx.load(Ordering::Relaxed))
}

/// `mdb_env_set_assert`: set or reset the assert() callback. The callback
/// is accepted and stored. The Rust implementation returns errors instead
/// of asserting, so the callback is never called.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_set_assert(
    env: *mut MDB_env,
    func: Option<MDB_assert_func>,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    match unsafe { MDB_env::from_ptr(env) } {
        Some(e) => {
            *lock(&e.assert_func) = func;
            SUCCESS
        }
        None => EINVAL,
    }
}

/// `mdb_reader_list`: dump the entries in the reader lock table. The
/// callback is called once per line, and the lines are formatted exactly
/// as C formats them.
///
/// Returns -1 for NULL arguments. Otherwise it returns the result of the
/// last call of the callback. A negative result stops the listing.
#[no_mangle]
pub unsafe extern "C" fn mdb_reader_list(
    env: *mut MDB_env,
    func: Option<MDB_msg_func>,
    ctx: *mut c_void,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let (Some(e), Some(func)) = (unsafe { MDB_env::from_ptr(env) }, func) else {
        return -1;
    };
    let text = match e.open_env() {
        Some(open) if open.has_lock_file() => match open.reader_list() {
            Ok(readers) => rlmdb::format_reader_list(&readers),
            Err(err) => return err.to_err_code(),
        },
        // As in C, there is no lock table to list in three cases:
        // MDB_NOLOCK, a read-only environment on a read-only file system,
        // and an environment that is not open yet. Such an environment
        // has an in-memory table here. It is not listed, because programs
        // may compare the output with C's.
        _ => "(no reader locks)\n".to_owned(),
    };
    let mut result = 0;
    for line in text.split_inclusive('\n') {
        let Ok(line) = CString::new(line) else {
            continue;
        };
        // SAFETY: `func` is the caller's message callback. `line` is a
        // valid NUL-terminated string for the duration of the call.
        result = crate::callback::call("the message function of mdb_reader_list", || unsafe {
            func(line.as_ptr(), ctx)
        });
        if result < 0 {
            break;
        }
    }
    result
}

/// `mdb_reader_check`: clear stale entries from the reader lock table.
/// The number of cleared entries is stored in `dead`, if `dead` is not
/// NULL.
#[no_mangle]
pub unsafe extern "C" fn mdb_reader_check(env: *mut MDB_env, dead: *mut c_int) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return EINVAL;
    };
    // SAFETY: dead is NULL or writable (lmdb.h).
    let dead = unsafe { dead.as_mut() };
    let mut cleared = 0;
    let result = match e.open_env() {
        Some(open) => open.reader_check().map(|n| cleared = n),
        None => Ok(()),
    };
    if let Some(dead) = dead {
        *dead = cleared as c_int;
    }
    code(result.map_err(|err| err.to_err_code()))
}
