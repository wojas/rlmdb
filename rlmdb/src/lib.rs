//! LMDB rewritten in Rust.
//!
//! This library reads and writes the data file (`data.mdb`) and the lock
//! file (`lock.mdb`) of [LMDB](http://www.lmdb.tech/) exactly as the C
//! library does. C and Rust processes can therefore use one environment
//! at the same time, reading and writing, with the same reader table and
//! the same writer lock.
//!
//! It is a rewrite, not a binding: no C code is linked. It handles the
//! files of both C releases, LMDB 0.9 (0.9.37) and LMDB 1.0 (1.0.3), each
//! with its own lock file ([`Format`]).
//!
//! This crate is the engine and its Rust API. Two other crates are built
//! on it:
//!
//! * `rlmdb-capi` is the C API: `librlmdb`, and stubs named `liblmdb` that
//!   stand in for C LMDB 0.9 and 1.0.
//! * `rlmdb-tools` has the command line tools.
//!
//! The guides are at <https://rlmdb.wojas.nl/>: getting started, locking
//! and the opt-in features. `COMPATIBILITY.md` in the repository has the
//! exact compatibility contract.
//!
//! # Layers
//!
//! * [`core`]: the byte-level API. It has the [`Environment`], read
//!   transactions ([`RoTxn`]), write transactions ([`RwTxn`], nested ones
//!   included), database handles ([`Dbi`]) and cursors. The cursors are
//!   [`RoCursor`], [`RwCursor`] and the handle-based [`CursorId`] cursors
//!   that the C API uses. The API follows the C API closely, with
//!   lifetimes instead of "do not use after" rules. Its items are
//!   re-exported at the crate root. A typed layer that mirrors the `heed`
//!   crate is designed in `DESIGN.md` but not implemented.
//! * [`format`](mod@format): parsing and writing the on-disk structures
//!   over byte slices. These are pages, nodes, meta pages, `MDB_db`
//!   records and the lock file layout.
//! * [`consts`], [`flags`], [`error`]: the C numbers, the typed flag sets
//!   and the error codes. The flag sets are [`EnvironmentFlags`],
//!   [`DatabaseFlags`] and [`WriteFlags`], with the C bit values. The
//!   error types are [`MdbError`] and [`Error`].
//! * [`cmp`]: LMDB's comparison functions. They define the sort order on
//!   disk and therefore must match C bit for bit.
//! * [`idl`]: sorted page-number lists (free lists, dirty lists).
//! * [`feature`]: opt-in features, enabled by name
//!   ([`EnvironmentBuilder::enable_feature`], [`features`]).
//! * [`version`]: which rlmdb this is, and the C release that each format
//!   matches ([`version_info`]).
//!
//! # Data formats
//!
//! C LMDB 0.9 and 1.0 store data in different formats, and each opens
//! only its own. This crate opens both. An existing environment opens in
//! its format, and [`sniff_format`] tells which one that is. A new one is
//! LMDB 0.9 unless the program asks for 1.0
//! ([`EnvironmentBuilder::format`]).
//!
//! An LMDB 1.0 environment allows longer keys and page sizes from 256
//! bytes to 64 KiB ([`EnvironmentBuilder::page_size`]).
//!
//! Of LMDB 1.0's API, these parts are implemented:
//!
//! * Two-phase commit ([`RwTxn::prepare`], [`Environment::rollback`]) and
//!   [`EnvironmentFlags::PREV_SNAPSHOT`], for environments of both
//!   formats.
//! * Incremental backups ([`Environment::incr_dump`]), for 1.0
//!   environments.
//!
//! Encryption and page checksums are not implemented, and files that use
//! them are refused. `MDB_VL32` is not implemented either.
//!
//! # Environment variables
//!
//! The Rust API reads no environment variable unless the program asks for
//! it, per environment, with [`EnvironmentBuilder::read_environment`].
//! The C API and the tools read them by default. An open that reads them
//! reads these, in this order:
//!
//! * `RLMDB_IGNORE_ENV` ([`IGNORE_ENV`]). If it is set to anything but the
//!   empty string, none of the others is read, whatever the program asked
//!   for.
//! * `RLMDB_FEATURES` ([`FEATURES_ENV`]): features to enable or disable
//!   ([`feature`]).
//! * `RLMDB_DEFAULT_FORMAT` ([`DEFAULT_FORMAT_ENV`], experimental): the
//!   format of a new environment that asks for none.
//!
//! What the program sets explicitly always wins over a variable. A setuid
//! or setgid process reads none of them (`secure_getenv` semantics).
//!
//! # Example
//!
//! ```
//! use rlmdb::{DatabaseFlags, Environment, Transaction, WriteFlags};
//!
//! let dir = tempfile::tempdir()?;
//! let env = Environment::builder()
//!     .map_size(16 << 20)
//!     .max_dbs(4)
//!     .open(dir.path())?;
//!
//! // A write transaction: create a named database and store some pairs.
//! let mut txn = env.begin_rw_txn()?;
//! let db = txn.create_db(Some("users"), DatabaseFlags::CREATE)?;
//! txn.put(db, b"alice", b"1", WriteFlags::empty())?;
//! txn.put(db, b"bob", b"2", WriteFlags::empty())?;
//!
//! // A nested transaction borrows its parent; its changes become the
//! // parent's when it commits ...
//! let mut child = txn.begin_nested_txn()?;
//! child.put(db, b"carol", b"3", WriteFlags::empty())?;
//! child.commit()?;
//! // ... and vanish when it aborts (or is dropped).
//! let mut child = txn.begin_nested_txn()?;
//! child.del(db, b"alice", None)?;
//! child.abort();
//!
//! // A write cursor borrows the transaction mutably.
//! let mut cursor = txn.cursor_mut(db)?;
//! cursor.put(b"dave", b"4", WriteFlags::empty())?;
//! drop(cursor);
//! txn.commit()?;
//!
//! // A read transaction pins a snapshot; the slices it returns borrow it
//! // and point straight into the memory map.
//! let txn = env.begin_ro_txn()?;
//! assert_eq!(txn.get(db, b"alice")?, Some(&b"1"[..]));
//! let mut cursor = txn.cursor(db)?;
//! let mut keys = Vec::new();
//! while let Some((key, _value)) = cursor.next()? {
//!     keys.push(key);
//! }
//! assert_eq!(keys, [&b"alice"[..], b"bob", b"carol", b"dave"]);
//! assert_eq!(cursor.set_range(b"c")?, Some((&b"carol"[..], &b"3"[..])));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Rules the types enforce
//!
//! The paragraphs of `lmdb.h` that say "do not ..." are compile-time or
//! run-time checks here:
//!
//! * Transactions borrow the [`Environment`], so it cannot be closed
//!   (dropped) while one is alive.
//! * Opening the same environment twice in one process fails with
//!   `EBUSY`. POSIX record locks belong to the process, and a second
//!   handle would release the locks of the first one.
//! * With [`EnvironmentFlags::NO_LOCK`] there is no lock file and no
//!   cross-process locking, as in C. Within the process, write
//!   transactions are still serialised and read transactions are tracked
//!   in memory, so a writer never reuses pages that a live [`RoTxn`]
//!   reads. C tracks no readers then. Any number of `NO_LOCK` handles may
//!   open one environment, as in C. They share that writer lock and
//!   reader table. Keeping other processes away stays the caller's job,
//!   as in C.
//! * Slices returned by a [`RoTxn`] or its [`RoCursor`]s borrow the
//!   transaction and stay valid until it ends. Slices returned by a
//!   [`RwTxn`] borrow it immutably, and every change ([`RwTxn::put`],
//!   [`RwTxn::del`], ...) needs `&mut`. So no slice into a dirty page
//!   can outlive the change that moves the page:
//!
//!   ```compile_fail,E0502
//!   # use rlmdb::{Environment, Transaction, WriteFlags};
//!   # fn f(env: &Environment, db: rlmdb::Dbi) -> rlmdb::Result<()> {
//!   let mut txn = env.begin_rw_txn()?;
//!   let value = txn.get(db, b"key")?.unwrap();
//!   txn.put(db, b"other", b"x", WriteFlags::empty())?; // `txn` is borrowed by `value`
//!   println!("{value:?}");
//!   # Ok(()) }
//!   ```
//! * A nested transaction borrows its parent mutably, so the parent cannot
//!   be used until the child has ended. An [`RwCursor`] borrows its
//!   transaction, so it cannot cross into a child. The handle-based
//!   cursors ([`RwTxn::open_cursor`], [`CursorId`]) behave like C's
//!   cursors across a child: they are usable through it, kept on commit
//!   and restored on abort (see [`RwTxn::begin_nested_txn`]).
//! * Dropping a transaction aborts it.
//! * A [`Dbi`] is a plain `Copy` handle, as in C. A closed or unknown handle
//!   gives `MdbError::BadDbi` or `EINVAL`, never undefined behaviour.
//! * Read transactions are not bound to a thread: [`RoTxn`] is `Send`, and
//!   a thread may hold several. This is C's `MDB_NOTLS` behaviour. A C
//!   peer cannot tell the difference, because the lock file does not
//!   record it.
//! * An [`RwTxn`] is `!Send`. On Linux the writer lock is a pthread mutex
//!   owned by the thread that took it, and so is the mutex on Windows.
//! * Corrupt or truncated files give `MdbError::Corrupted` or
//!   `MdbError::PageNotFound`, never a panic or an out-of-bounds read.
//!
//! # `unsafe` policy
//!
//! All `unsafe` code lives in the private `os` module. That module has:
//!
//! * the memory maps of the data and lock files;
//! * the file locks;
//! * positional I/O and syncing;
//! * the locks that processes share. These are robust pthread mutexes on
//!   Linux and FreeBSD, POSIX named semaphores on macOS, those or SysV
//!   semaphores on the other BSDs, and named mutexes on Windows.
//!
//! Every `unsafe` block has a `// SAFETY:` comment.
//!
//! Every other module is `#[forbid(unsafe_code)]`. Page parsing, B-tree
//! logic, the free list and the reader table are safe Rust over byte
//! slices and atomics.
//!
//! The safe code relies on one invariant, which is LMDB's own: no
//! process, C or Rust, modifies a page that is reachable from a pinned
//! snapshot. A snapshot is pinned by a reader slot. Without a lock file
//! it is pinned by an entry of the environment's in-memory reader table.
//!
//! # Platforms
//!
//! 64-bit targets only. Other targets get a `compile_error!`, because the
//! file format depends on the size of `size_t`.
//!
//! The lock file is the one that C LMDB builds on the same platform. So
//! an environment is shared between programs of one platform ABI, in C or
//! Rust.
//!
//! * **Tested in CI:**
//!   * Linux with glibc on x86-64 and arm64 (robust pthread mutexes,
//!     4 KiB pages);
//!   * macOS on arm64 (POSIX named semaphores, 16 KiB pages);
//!   * Windows on x86-64 with MSVC and MinGW-w64 (named mutexes);
//!   * big-endian Linux (s390x) under emulation.
//! * **Tested by hand:** FreeBSD (robust pthread mutexes) and OpenBSD
//!   (POSIX named semaphores, and SysV semaphores for LMDB 1.0 lock
//!   files). FreeBSD also runs in CI every week.
//! * **Untested:** NetBSD, DragonFly and Android. They use the locks, sync
//!   calls and layouts of C's build there (`COMPATIBILITY.md`).
//!
//! `MDB_FIXEDMAP`, `MDB_MAPASYNC` and `MDB_NOMEMINIT` are accepted and
//! ignored. `MDB_WRITEMAP` is accepted without a writable map and with
//! C's limits (no nested transactions). On OpenBSD it is refused for
//! writing. See [`EnvironmentFlags`].

// No unsafe code outside `os`, which opts back in with
// `#![allow(unsafe_code)]`. Every other module additionally forbids it.
#![deny(unsafe_code)]
#![warn(missing_docs, clippy::all)]

#[forbid(unsafe_code)]
pub mod cmp;
#[forbid(unsafe_code)]
pub mod consts;
#[forbid(unsafe_code)]
pub mod core;
#[forbid(unsafe_code)]
pub mod error;
#[forbid(unsafe_code)]
pub mod feature;
#[forbid(unsafe_code)]
pub mod flags;
#[forbid(unsafe_code)]
pub mod format;
#[forbid(unsafe_code)]
pub mod idl;
mod os;
#[forbid(unsafe_code)]
pub mod version;

pub use crate::core::*;
pub use crate::error::{strerror, BoxedError};
pub use crate::feature::{
    features, Feature, FeatureDefault, FeatureInfo, FeatureRequests, FEATURES_ENV,
};
pub use crate::format::Format;
#[doc(hidden)]
pub use crate::os::{flush_file_maps, invalidate_file};
pub use crate::version::{version_info, VersionInfo};

/// What `mdb_version` reports where rlmdb stands in for C LMDB 0.9, as
/// `(major, minor, patch)`. That is in the tools' `-V` and in the C API's
/// LMDB 0.9 stub.
///
/// The value is `(0, 9, 85)`: the 0.9 series with a patch level above
/// every real 0.9 release, so that a program can tell rlmdb from C LMDB.
/// The C API's `librlmdb` reports the rlmdb version instead.
///
/// The C releases that the formats match and the rlmdb version are in
/// [`version_info`].
pub fn lmdb_version() -> (i32, i32, i32) {
    (
        consts::MDB_VERSION_MAJOR,
        consts::MDB_VERSION_MINOR,
        consts::MDB_VERSION_PATCH,
    )
}
