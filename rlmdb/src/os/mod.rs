//! Operating system interface: the **only** module of the crate that contains
//! `unsafe` code.
//!
//! It wraps exactly the system facilities `mdb.c` uses on Unix:
//!
//! * [`unix`]: memory maps of the data file (read-only, `MAP_SHARED`) and of
//!   the lock file (read/write, `MAP_SHARED`), `fcntl` byte-range locks,
//!   `pread`/`pwrite`/`pwritev`, `fdatasync`/`F_FULLFSYNC`, page size, pid and
//!   thread id, `strerror`.
//! * [`shared_lock`]: the two inter-process locks guarding the reader table
//!   and the writer, implemented the way the C build on the same platform does
//!   it (robust process-shared pthread mutexes on Linux/FreeBSD/illumos, POSIX named
//!   semaphores on macOS; on OpenBSD, NetBSD and DragonFly named semaphores
//!   for LMDB 0.9 lock files and a SysV semaphore set for LMDB 1.0 ones).
//!
//! "macOS" in this module and below stands for every Apple system (iOS,
//! tvOS, watchOS, visionOS): C builds them all alike (`__APPLE__`), and so
//! does rlmdb (`target_vendor = "apple"`).
//!
//! On Windows, `windows.rs` provides the same public surface (`DataMap`,
//! `LockMap`, `lock_byte`, `SharedMutex`, …) after mdb.c's `_WIN32` paths:
//! file mappings, `LockFileEx` on the lock file, named mutexes; its module
//! documentation lists every Windows-specific decision.
//!
//! Every `unsafe` block carries a `// SAFETY:` comment. Higher layers only see
//! safe types: byte slices with lifetimes, atomics on the lock file, and
//! `io::Result`s.
//!
//! # `MDB_WRITEMAP`
//!
//! With `MDB_WRITEMAP` the data file is mapped for writing too
//! ([`DataMap::map`] with `writable`), and a write transaction's dirty
//! pages are pages of that map ([`MapPage`]) instead of buffers written
//! with `pwrite` at commit; the meta page is written through the map
//! ([`DataMap::write_meta`]) and both are synced with `msync`
//! ([`DataMap::sync`]). That is also what makes the flag usable on OpenBSD,
//! which keeps a file's mapped pages apart from what `pwrite` and `pread`
//! see ([`MAP_NEEDS_INVALIDATE`]): processes with the flag, C or Rust, all
//! write through their maps, and `lmdb.h` forbids mixing them with
//! processes without it.

#![allow(unsafe_code)]

use std::sync::Arc;

#[cfg(unix)]
pub mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
pub mod shared_lock;

// Windows (MSVC and MinGW): `windows.rs` also holds the shared locks, as
// `windows::shared_lock`, re-exported here as `os::shared_lock`.
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(any(unix, windows)))]
compile_error!("lmdb: only Unix and Windows are implemented");

/// For tests that read an environment's file through a descriptor while
/// processes have it mapped: where the OS keeps a map's dirty pages apart
/// from the file until they are synced (OpenBSD, [`MAP_NEEDS_INVALIDATE`]),
/// writes them to it (`msync(MS_SYNC)` through a map of the whole file), so
/// that `read` sees what was stored through the maps; nothing elsewhere.
/// Also for a write through a descriptor to such a file: done first, the
/// invalidation after the write ([`invalidate_file`]) cannot write a dirty
/// page back over it. `file` must be open for reading. Not part of the API.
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

/// For tests that write to an environment's file through a descriptor
/// behind its back, as another process could: drops the cached copy of
/// `len` bytes at `offset` of `file` (of the whole file, in fact) where a
/// map does not see such writes by itself (OpenBSD,
/// [`MAP_NEEDS_INVALIDATE`]), as an LMDB process does after its own writes
/// (`MDB_Invalidate`); nothing elsewhere. `file` must be open for reading
/// (the invalidation goes through a read-only map of it). Not part of the
/// API.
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

/// A page, or an overflow run of pages, of a writable data map
/// (`MDB_WRITEMAP`) that a write transaction dirtied: C's dirty page
/// pointer into `me_map`. It reads and writes like the owned buffer a
/// dirty page has without the flag, and keeps the map alive.
///
/// # Soundness
///
/// A `MapPage` hands out `&mut [u8]` into memory that the process shares
/// with the rest of the map, so no other reference may reach its bytes
/// while it lives. [`MapPage::claim`] checks what it can: the range lies
/// inside the map and the file, past the meta pages (which are only
/// written with volatile writes), and away from the one slice its caller
/// copies from. The rest is the contract of its only caller, the dirty
/// list of a write transaction (`core::dirty`), in the same way as
/// [`DataMap::slice`]'s callers promise to read only pages of a pinned
/// snapshot:
///
/// * it claims a page only for a page number the transaction owns: one it
///   allocated (a page of the free list, which LMDB's MVCC invariant keeps
///   out of every live snapshot, or a new page past the end of the last
///   snapshot) or one it wrote earlier and spilled (`mdb_page_spill`), so
///   no read transaction, of this process or another, reads it;
/// * it holds at most one `MapPage` for each page: it refuses a page, or
///   run, that overlaps one it holds, and reads the pages it holds only
///   through their `MapPage`s (`TxnCore::page` looks in the dirty list
///   before the map).
///
/// A free list that names a live page breaks the first point for C and
/// for us alike (see [`DataMap`]); the dirty list's checks keep it from
/// making two `MapPage`s of one page, and the allocation refuses to make
/// the page it copies from its own copy target.
pub struct MapPage {
    /// The map, kept alive as long as the page.
    _map: Arc<DataMap>,
    ptr: std::ptr::NonNull<u8>,
    len: usize,
}

// SAFETY: a `MapPage` is the only handle to its bytes (see the type
// documentation), as a `Box<[u8]>` is to its own, and the map it points
// into is `Send` and `Sync` and kept alive by the `Arc`.
unsafe impl Send for MapPage {}
// SAFETY: as above; `&MapPage` only gives `&[u8]`.
unsafe impl Sync for MapPage {}

impl MapPage {
    /// Claims `len` bytes at `offset` of the writable map `map` for a
    /// write transaction's dirty page (see the type documentation for the
    /// caller's part). `None` if the map is not writable, the range is
    /// empty, overlaps the meta pages, reaches past the map or the end of
    /// the file, or overlaps `apart` (the page a new dirty page is about
    /// to be copied from, `mdb_page_touch`).
    pub fn claim(
        map: &Arc<DataMap>,
        offset: usize,
        len: usize,
        apart: Option<&[u8]>,
    ) -> Option<MapPage> {
        let ptr = map.writable_ptr(offset, len)?;
        if let Some(src) = apart {
            let (a, b) = (src.as_ptr() as usize, ptr as usize);
            if a < b + len && b < a + src.len() {
                return None;
            }
        }
        Some(MapPage {
            _map: Arc::clone(map),
            ptr: std::ptr::NonNull::new(ptr)?,
            len,
        })
    }
}

impl std::ops::Deref for MapPage {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr`/`len` lie inside the map (checked by `claim`),
        // which `_map` keeps mapped; nothing else refers to these bytes
        // while the page lives (type documentation), and `&self` keeps
        // `&mut` access out for the lifetime of the slice.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl std::ops::DerefMut for MapPage {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as for `deref`, and the map is writable (`claim`);
        // `&mut self` makes this the only access while the slice lives.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl std::fmt::Debug for MapPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapPage")
            .field("ptr", &self.ptr)
            .field("len", &self.len)
            .finish()
    }
}

/// The value of the environment variable `name` with `secure_getenv`
/// semantics: `None` in a process that runs with privileges its user does
/// not have (setuid or setgid, file capabilities: what glibc's
/// `secure_getenv` checks, `AT_SECURE`, on Linux and Android; `issetugid`
/// on macOS and the BSDs; real and effective ids elsewhere on Unix), so
/// that whoever starts it cannot steer it through rlmdb's variables;
/// otherwise [`std::env::var_os`]. Windows has no such processes.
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
    // SAFETY: getauxval reads the process's auxiliary vector; it takes and
    // returns plain integers (0 for an unknown type).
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

/// Whether the process runs with privileges its user does not have (see
/// [`secure_var`]): never on Windows.
#[cfg(windows)]
fn runs_privileged() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::layout::Format;
    use std::io::Write;

    /// A writable map: pages are claimed only inside the map and the file,
    /// past the meta pages and away from the page they are copied from;
    /// what is written through them is in the file, and the meta pages are
    /// written with `write_meta` only.
    #[test]
    fn map_pages() {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(&[1u8; 4 * 4096]).unwrap();
        let ro = Arc::new(DataMap::map_readonly(f.try_clone().unwrap(), 1 << 20, false).unwrap());
        assert!(MapPage::claim(&ro, 8192, 4096, None).is_none());
        assert!(!ro.write_meta(0, &[1]));
        let m = Arc::new(
            map_data(f.try_clone().unwrap(), 1 << 20, false, Format::V09, true)
                .unwrap()
                .with_meta_pages(8192),
        );
        assert!(MapPage::claim(&m, 4096, 4096, None).is_none());
        assert!(MapPage::claim(&m, 8192, 0, None).is_none());
        assert!(
            MapPage::claim(&m, 12288, 8192, None).is_none(),
            "past the file"
        );
        assert!(MapPage::claim(&m, usize::MAX - 10, 20, None).is_none());
        let src = m.slice(12288, 4096).unwrap();
        assert!(MapPage::claim(&m, 8192, 8192, Some(src)).is_none());
        let mut page = MapPage::claim(&m, 8192, 4096, Some(src)).unwrap();
        drop(m.clone());
        assert_eq!(page[0], 1);
        page.fill(7);
        assert!(m.write_meta(16, &[9, 9]));
        assert!(!m.write_meta(8190, &[9, 9, 9]), "past the meta pages");
        m.sync(0, 1 << 30, true).unwrap();
        m.sync(0, 4 * 4096, false).unwrap();
        drop(page);
        let mut back = [0u8; 4096];
        read_at(&f, &mut back, 8192).unwrap();
        assert_eq!(back, [7u8; 4096]);
        read_at(&f, &mut back[..4], 15).unwrap();
        assert_eq!(&back[..4], [1, 9, 9, 1]);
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
