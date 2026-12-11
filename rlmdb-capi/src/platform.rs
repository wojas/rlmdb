//! What differs between Unix and Windows at the C boundary:
//!
//! * how a path argument is read,
//! * what an `mdb_filehandle_t` is,
//! * the OS page size,
//! * the text of system error codes.
//!
//! On Windows the library follows C LMDB's `_WIN32` paths:
//!
//! * A path is UTF-8. `mdb_fname_init` converts it to UTF-16 with
//!   `MultiByteToWideChar`, and invalid sequences become U+FFFD.
//! * `mdb_filehandle_t` is a `HANDLE`.
//! * `mdb_strerror` gives the C runtime's text for the `errno` values
//!   LMDB uses, and the system's message for every other code (a
//!   `GetLastError` value).
//!
//! Three codes are the exception. Only rlmdb returns them, and as system
//! error codes their numbers mean something unrelated. `mdb_strerror`
//! gives them the text they have on Unix:
//!
//! * `ENOTSUP` (129), for LMDB 1.0's functions that rlmdb does not
//!   implement: "Operation not supported". The system's message for 129
//!   is "The %1 application cannot be run in Win32 mode".
//! * `EPERM` (1) and `EDEADLK` (36), for the two thread mistakes with
//!   write transactions (see `crate::txn`): "Operation not permitted" and
//!   "Resource deadlock avoided". The system's messages for 1 and 36 are
//!   "Incorrect function." and one about sharing buffers.

use std::borrow::Cow;
use std::ffi::CStr;
use std::fs::File;
use std::path::Path;

use crate::types::mdb_filehandle_t;

/// Returns the path that a C string names. On Unix the path is the bytes
/// of the string as they are.
#[cfg(unix)]
pub(crate) fn path_from_c(s: &CStr) -> Cow<'_, Path> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(Path::new(std::ffi::OsStr::from_bytes(s.to_bytes())))
}

/// Returns the path that a C string names. On Windows the string is
/// UTF-8, see the module documentation.
#[cfg(windows)]
pub(crate) fn path_from_c(s: &CStr) -> Cow<'_, Path> {
    match s.to_string_lossy() {
        Cow::Borrowed(p) => Cow::Borrowed(Path::new(p)),
        Cow::Owned(p) => Cow::Owned(p.into()),
    }
}

/// Returns the OS page size, C's `me_os_psize`. On Unix it comes from
/// `sysconf(_SC_PAGESIZE)`.
#[cfg(unix)]
pub(crate) fn os_page_size() -> usize {
    // SAFETY: sysconf has no preconditions. _SC_PAGESIZE is always valid.
    let os = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(os).unwrap_or(4096)
}

/// Returns the OS page size, C's `me_os_psize`. On Windows it is the
/// `dwPageSize` that `GetSystemInfo` reports.
#[cfg(windows)]
pub(crate) fn os_page_size() -> usize {
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    let mut si = SYSTEM_INFO::default();
    // SAFETY: GetSystemInfo only fills the struct it is given. It cannot
    // fail.
    unsafe { GetSystemInfo(&mut si) };
    match si.dwPageSize {
        0 => 4096,
        n => n as usize,
    }
}

/// The `env->me_fd` of an environment that is not open. It is `-1` on
/// Unix and `INVALID_HANDLE_VALUE` on Windows.
#[cfg(unix)]
pub(crate) const NO_HANDLE: mdb_filehandle_t = -1;

/// The `env->me_fd` of an environment that is not open. It is `-1` on
/// Unix and `INVALID_HANDLE_VALUE` on Windows.
#[cfg(windows)]
pub(crate) const NO_HANDLE: mdb_filehandle_t = -1isize as mdb_filehandle_t;

/// What C's `mdb_env_copyfd` returns for a negative number, which cannot
/// be a descriptor. It is `EBADF`, the error of C's first `write`.
#[cfg(unix)]
pub(crate) const BAD_HANDLE: std::os::raw::c_int = libc::EBADF;

/// What C's `mdb_env_copyfd` returns for a handle that cannot name a
/// file, that is, NULL or `INVALID_HANDLE_VALUE`. It is
/// `ERROR_INVALID_HANDLE`, the error of C's first `WriteFile`.
#[cfg(windows)]
pub(crate) const BAD_HANDLE: std::os::raw::c_int = 6;

/// Returns the `mdb_filehandle_t` of an open file. It is only borrowed,
/// and the file keeps it.
#[cfg(unix)]
pub(crate) fn raw_handle(file: &File) -> mdb_filehandle_t {
    use std::os::fd::AsRawFd;
    file.as_raw_fd()
}

/// Returns the `mdb_filehandle_t` of an open file. It is only borrowed,
/// and the file keeps it.
#[cfg(windows)]
pub(crate) fn raw_handle(file: &File) -> mdb_filehandle_t {
    use std::os::windows::io::AsRawHandle;
    file.as_raw_handle()
}

/// Borrows the descriptor that a C caller passed, for the call. Returns
/// `None` for a negative number, which cannot be a descriptor.
///
/// # Safety
///
/// A non-negative `fd` must be an open descriptor. It must stay open for
/// the lifetime `'a`, which is the duration of the call.
#[cfg(unix)]
pub(crate) unsafe fn borrow_handle<'a>(
    fd: mdb_filehandle_t,
) -> Option<std::os::fd::BorrowedFd<'a>> {
    // SAFETY: the caller guarantees that a non-negative fd is open for 'a.
    (fd >= 0).then(|| unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) })
}

/// Borrows the handle that a C caller passed, for the call. Returns
/// `None` for a value that cannot name a file, that is, NULL or
/// `INVALID_HANDLE_VALUE`.
///
/// # Safety
///
/// Any other `fd` must be an open handle. It must stay open for the
/// lifetime `'a`, which is the duration of the call.
#[cfg(windows)]
pub(crate) unsafe fn borrow_handle<'a>(
    fd: mdb_filehandle_t,
) -> Option<std::os::windows::io::BorrowedHandle<'a>> {
    if fd.is_null() || fd == NO_HANDLE {
        return None;
    }
    // SAFETY: the caller guarantees that fd is an open handle for 'a.
    Some(unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(fd) })
}

/// Returns the text of `mdb_strerror` for a positive code that is not
/// LMDB's. On Unix it is the `strerror` of the C library, and the C
/// library owns the string.
#[cfg(unix)]
pub(crate) fn system_strerror(err: i32) -> *mut std::os::raw::c_char {
    // SAFETY: strerror accepts any int and returns a NUL-terminated string
    // owned by the C library.
    unsafe { libc::strerror(err) }
}

/// Returns the text of `mdb_strerror` for a positive code that is not
/// LMDB's. On Windows it is what C gives there:
///
/// * the text of the C runtime for `ENOENT`, `EIO`, `ENOMEM`, `EACCES`,
///   `EBUSY`, `EINVAL` and `ENOSPC`,
/// * the message of the system for every other code.
///
/// [`rlmdb::strerror`] makes both. C formats the message into a buffer on
/// its stack. Here the text of each code is made once and kept for the
/// life of the process.
///
/// Three codes get a fixed text (see the module documentation):
/// `ENOTSUP` is "Operation not supported", where the C runtimes say "not
/// supported" or "Unknown error". `EPERM` and `EDEADLK` have the texts of
/// the C runtimes, which are also the Unix texts.
#[cfg(windows)]
pub(crate) fn system_strerror(err: i32) -> *mut std::os::raw::c_char {
    match err {
        libc::ENOTSUP => return c"Operation not supported".as_ptr().cast_mut(),
        libc::EPERM => return c"Operation not permitted".as_ptr().cast_mut(),
        libc::EDEADLK => return c"Resource deadlock avoided".as_ptr().cast_mut(),
        _ => {}
    }
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::sync::{Mutex, OnceLock};
    static TEXTS: OnceLock<Mutex<BTreeMap<i32, &'static CStr>>> = OnceLock::new();
    let mut texts = TEXTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let text = texts.entry(err).or_insert_with(|| {
        let s = CString::new(rlmdb::strerror(err).replace('\0', "")).unwrap_or_default();
        Box::leak(s.into_boxed_c_str())
    });
    text.as_ptr() as *mut std::os::raw::c_char
}
