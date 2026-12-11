//! Operating system interface: the **only** module of the crate that
//! contains `unsafe` code.
//!
//! # What it wraps
//!
//! It wraps exactly the system facilities that `mdb.c` uses on Unix.
//!
//! [`unix`] holds:
//!
//! * the memory map of the data file (read-only, `MAP_SHARED`),
//! * the memory map of the lock file (read/write, `MAP_SHARED`),
//! * `fcntl` byte-range locks,
//! * `pread`, `pwrite` and `pwritev`,
//! * `fdatasync` and `F_FULLFSYNC`,
//! * the page size, the pid and the thread id,
//! * `strerror`.
//!
//! [`shared_lock`] holds the two inter-process locks that guard the reader
//! table and the writer. They are implemented the way the C build on the
//! same platform does it:
//!
//! * robust process-shared pthread mutexes on Linux, FreeBSD and illumos,
//! * POSIX named semaphores on macOS,
//! * on OpenBSD, NetBSD and DragonFly, named semaphores for LMDB 0.9 lock
//!   files and a SysV semaphore set for LMDB 1.0 ones.
//!
//! "macOS" in this module and below stands for every Apple system, also
//! iOS, tvOS, watchOS and visionOS. C builds them all alike
//! (`__APPLE__`), and so does rlmdb (`target_vendor = "apple"`).
//!
//! # Windows
//!
//! On Windows, `windows.rs` provides the same public surface (`DataMap`,
//! `LockMap`, `lock_byte`, `SharedMutex`, …). It follows the `_WIN32`
//! paths of mdb.c: file mappings, `LockFileEx` on the lock file, named
//! mutexes. Its module documentation lists every decision that is
//! specific to Windows.
//!
//! # Safety
//!
//! Every `unsafe` block carries a `// SAFETY:` comment. Higher layers only
//! see safe types: byte slices with lifetimes, atomics on the lock file,
//! and `io::Result`s.
//!
//! # `MDB_WRITEMAP` on OpenBSD: refused
//!
//! rlmdb never writes through a writable map. With `MDB_WRITEMAP` it
//! writes pages with `pwrite`, as without the flag. It keeps the limits
//! that the flag sets through the API, which is no nested transactions.
//!
//! That is safe next to a C process that does use the map, where the OS
//! has one page cache for the maps of a file and its descriptors. Linux,
//! macOS, the other BSDs and Windows have that.
//!
//! OpenBSD keeps the mapped pages of a file apart from what `pwrite` and
//! `pread` see ([`MAP_NEEDS_INVALIDATE`]). `KNOWN_C_BUGS.md` row 52 shows
//! the effect on the meta page. A process that accepted the flag but
//! writes with `pwrite` would be a process without `MDB_WRITEMAP` mixed
//! with C processes that use it. `lmdb.h` forbids that: "Do not mix
//! processes with and without MDB_WRITEMAP on the same environment".
//!
//! So on OpenBSD an open for writing with the flag fails with `ENOTSUP`
//! ([`check_write_map`]), until rlmdb implements a writable map. A
//! read-only open drops the flag silently, as C does, and writes nothing.
//!
//! The error is `ENOTSUP`, not C's `EINVAL` for a bad flag. A program can
//! then tell "not supported here" from a wrong flag. The unimplemented
//! LMDB 1.0 functions of the C API do the same.

#![allow(unsafe_code)]

#[cfg(unix)]
pub mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
pub mod shared_lock;

// Windows, with MSVC and MinGW. `windows.rs` also holds the shared locks,
// as `windows::shared_lock`. They are exported again here as
// `os::shared_lock`.
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(any(unix, windows)))]
compile_error!("lmdb: only Unix and Windows are implemented");

/// Writes the dirty pages of the maps of `file` to the file, where the OS
/// keeps them apart until they are synced. That is OpenBSD
/// ([`MAP_NEEDS_INVALIDATE`]). It does nothing elsewhere.
///
/// It is for tests that read the file of an environment through a
/// descriptor while processes have it mapped. After the call, `read` sees
/// what was stored through the maps. The pages are written with
/// `msync(MS_SYNC)` through a map of the whole file.
///
/// It is also for a write through a descriptor to such a file. When this
/// is done first, the invalidation after the write ([`invalidate_file`])
/// cannot write a dirty page back over it.
///
/// `file` must be open for reading. Not part of the API.
#[doc(hidden)]
pub fn flush_file_maps(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "openbsd")]
    {
        unix::msync_file(file, libc::MS_SYNC)
    }
    #[cfg(not(target_os = "openbsd"))]
    {
        let _ = file;
        Ok(())
    }
}

/// Drops the cached copy of `len` bytes at `offset` of `file`, where a map
/// does not see writes through a descriptor by itself. That is OpenBSD
/// ([`MAP_NEEDS_INVALIDATE`]). It does nothing elsewhere. In fact the copy
/// of the whole file is dropped.
///
/// It is for tests that write to the file of an environment through a
/// descriptor behind its back, as another process could. An LMDB process
/// does the same after its own writes (`MDB_Invalidate`).
///
/// `file` must be open for reading, because the invalidation goes through
/// a read-only map of it. Not part of the API.
#[doc(hidden)]
pub fn invalidate_file(file: &std::fs::File, offset: u64, len: usize) -> std::io::Result<()> {
    let _ = offset;
    if len == 0 {
        return Ok(());
    }
    #[cfg(target_os = "openbsd")]
    {
        unix::msync_file(file, libc::MS_INVALIDATE)
    }
    #[cfg(not(target_os = "openbsd"))]
    {
        let _ = file;
        Ok(())
    }
}

/// `MDB_WRITEMAP` on an open for writing. On OpenBSD it is refused with
/// `ENOTSUP`, until rlmdb implements a writable map. OpenBSD keeps the
/// maps of a file apart from its descriptors, see the module
/// documentation.
#[cfg(target_os = "openbsd")]
pub fn check_write_map() -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// `MDB_WRITEMAP` on an open for writing. It is accepted where maps and
/// descriptors share one page cache, which is everywhere but OpenBSD. Its
/// writable map is not used. See the module documentation.
#[cfg(not(target_os = "openbsd"))]
pub fn check_write_map() -> std::io::Result<()> {
    Ok(())
}

/// Returns the value of the environment variable `name` with
/// `secure_getenv` semantics.
///
/// It returns `None` in a process that runs with privileges that its user
/// does not have, such as setuid, setgid or file capabilities. So whoever
/// starts the process cannot steer it through the variables of rlmdb.
/// Otherwise it returns [`std::env::var_os`].
///
/// How the privileges are detected:
///
/// * On Linux and Android with `AT_SECURE`, which is what glibc's
///   `secure_getenv` checks.
/// * On macOS and the BSDs with `issetugid`.
/// * Elsewhere on Unix by comparing the real and effective ids.
/// * Windows has no such processes.
pub fn secure_var(name: &str) -> Option<std::ffi::OsString> {
    if runs_privileged() {
        None
    } else {
        std::env::var_os(name)
    }
}

/// Whether the process runs with privileges its user does not have (see
/// [`secure_var`]).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn runs_privileged() -> bool {
    // SAFETY: getauxval reads the auxiliary vector of the process. It
    // takes and returns plain integers, and returns 0 for an unknown type.
    unsafe { libc::getauxval(libc::AT_SECURE) != 0 }
}

/// Whether the process runs with privileges its user does not have (see
/// [`secure_var`]).
#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn runs_privileged() -> bool {
    // SAFETY: issetugid takes no arguments and only reports process state.
    unsafe { libc::issetugid() != 0 }
}

/// Whether the process runs with privileges its user does not have (see
/// [`secure_var`]).
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))
))]
fn runs_privileged() -> bool {
    // SAFETY: the id getters take no arguments and cannot fail.
    unsafe { libc::getuid() != libc::geteuid() || libc::getgid() != libc::getegid() }
}

/// Whether the process runs with privileges its user does not have, see
/// [`secure_var`]. Never on Windows.
#[cfg(windows)]
fn runs_privileged() -> bool {
    false
}

#[cfg(test)]
mod tests {
    /// The `MDB_WRITEMAP` policy: refused on OpenBSD, accepted elsewhere.
    #[test]
    fn write_map_policy() {
        let checked = super::check_write_map();
        if cfg!(target_os = "openbsd") {
            assert_eq!(checked.unwrap_err().raw_os_error(), Some(libc::ENOTSUP));
        } else {
            checked.unwrap();
        }
    }

    /// A test process runs without extra privileges, so `secure_var`
    /// reads the environment as `var_os` does. (That a setuid process
    /// reads nothing needs a setuid binary, which tests cannot make.)
    #[test]
    fn secure_var_in_an_unprivileged_process() {
        assert!(!super::runs_privileged());
        let path = std::env::var_os("PATH");
        assert_eq!(super::secure_var("PATH"), path);
        assert_eq!(super::secure_var("RLMDB_NO_SUCH_VARIABLE_EVER"), None);
    }
}
