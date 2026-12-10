//! The environment: data file, lock file, memory map, meta pages.
//!
//! [`EnvironmentBuilder::open`] follows `mdb_env_open` (mdb.c line 5102):
//!
//! 1. Resolve file names (`mdb_fname_init`): `path/data.mdb` and
//!    `path/lock.mdb`, or with `NO_SUB_DIR` `path` and `path-lock`.
//! 2. Claim the environment in the process-wide registry (`registry`; not
//!    in C): its path, then the data file, if it exists, which is opened
//!    read-only for that and claimed by device and inode before the lock
//!    file is touched. A second open of an environment with a lock file is
//!    refused there, also under another name (a hard link, a bind mount),
//!    before it could set up the open handle's lock file again.
//! 3. Decide the data-file format ([`sniff_format`] of that descriptor: the
//!    magic and version of the first meta page; not in C, which handles one
//!    format only). An existing file keeps its format, a new one gets the
//!    requested format or [`EnvironmentBuilder::new_env_format`] (the
//!    process default of [`set_default_format`], the experimental
//!    `RLMDB_DEFAULT_FORMAT` variable if the builder reads the environment,
//!    the fallback: LMDB 0.9 unless
//!    [`EnvironmentBuilder::fallback_format`] says otherwise). This
//!    happens before the lock file is touched, so
//!    opening a file of the other format never re-initialises a peer's lock
//!    file.
//! 4. Unless read-only or `NO_LOCK`, set up the lock file *first*
//!    (`LockRegion::open`, `mdb_env_setup_locks`; it claims the lock file in
//!    the registry before it locks it); with `PREV_SNAPSHOT` the open fails
//!    with `MDB_ENV_BUSY` unless that got the exclusive lock (another
//!    process has the environment open). Read-only environments open the
//!    data file first (it must exist) and the lock file second. Without a
//!    lock file (`NO_LOCK`, or read-only on a read-only file system) the
//!    environment tracks its read transactions in an in-memory table
//!    instead (`reader::LocalReaders`; C tracks none), so that its writers
//!    never reuse pages they read.
//! 5. Open the data file (`O_RDWR|O_CREAT`; read-only, the descriptor of
//!    step 2) and claim it, unless it is the file claimed in step 2.
//! 6. `mdb_env_open2`: read both meta pages with `pread`
//!    (`mdb_env_read_header`) and take the newer one, with `PREV_SNAPSHOT`
//!    the older one; an empty file is a new environment whose two
//!    meta pages are written immediately (`mdb_env_init_meta`), with the OS
//!    page size (1.0: or the one set with `mdb_env_set_pagesize`) capped at
//!    the format's `MAX_PAGESIZE` (32 KiB for LMDB 0.9, 64 KiB for 1.0).
//!    An existing 1.0 file that uses encryption or page checksums is
//!    refused. The map size is the configured one, else the one recorded
//!    in the meta (1 MiB for a new file), raised to cover all pages in use.
//!    Then map the file read-only.
//! 7. Open the `O_DSYNC` descriptor used for meta-page writes (`me_mfd`).
//! 8. If we initialised the lock table, publish the current txnid and
//!    downgrade to a shared lock (`mdb_env_share_locks`). With
//!    `PREV_SNAPSHOT`, publish the previous snapshot's txnid instead and
//!    keep the exclusive lock: a writer shares it after its first commit
//!    (`Environment::end_prev_snapshot`), a read-only environment keeps it
//!    until it is closed. A read-only environment that got a shared lock
//!    leaves the lock file alone and takes the previous snapshot in each
//!    read transaction (`RoTxn::take_snapshot`), where C publishes it in
//!    the lock file every other process uses (`KNOWN_C_BUGS.md` row 68).
//!
//! The data-file format of the environment ([`Format`]) decides the page
//! layout; the environment keeps its [`Layout`] and every transaction reads
//! and writes pages through it. The size-derived limits (`me_nodemax`, the
//! maximum key size, `me_maxfree_1pg`) follow from the layout and the page
//! size. The lock file version follows the format too
//! (`format::lockfile::LockLayout`): version 1 for 0.9, version 2 for 1.0.
//!
//! Dropping an [`Environment`] mirrors `mdb_env_close0`: unmap the data
//! file, close the descriptors, clear any reader slots this process still
//! owns, close the shared locks, unmap and close the lock file. A handle
//! that still has `PREV_SNAPSHOT` and the exclusive lock first publishes
//! the newest meta page's txnid in place of the previous snapshot's (see
//! the `Drop` implementation). Only then is
//! the environment removed from the process-wide registry of open
//! environments (`registry`), which refuses a second open of an environment
//! with a lock file and lets `NO_LOCK` handles of one data file share their
//! writer lock and reader table.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockWriteGuard};

use crate::cmp::CmpFn;
use crate::consts::*;
use crate::core::dbi::{Dbi, DbiRegistry};
use crate::core::freelist::next_txnid_key;
use crate::core::reader::{LockRegion, ReaderInfo, ReaderTable};
use crate::core::registry::{LocalShared, Registration};
use crate::core::txn::{RoTxn, Transaction};
use crate::core::txn_rw::{RwTxn, SpareTxn};
use crate::core::{Info, Stat};
use crate::error::{Error, MdbError, Result};
use crate::feature::{self, Feature, FeatureRequests, FeatureSet, FEATURES_ENV};
use crate::flags::{DatabaseFlags, EnvironmentFlags};
use crate::format::get_u64;
use crate::format::layout::{Format, Layout, META_LAST_PGNO, META_SIZE, V10};
use crate::format::meta::{self, pick_newest, Meta, SNIFF_LEN};
use crate::idl::Idl;
use crate::os::{self, DataMap};

/// Default file mode for [`EnvironmentBuilder::open`].
const DEFAULT_MODE: u32 = 0o644;

/// `mdb_fname_init` + `mdb_suffixes`: (data file, lock file) names.
fn file_names(path: &Path, no_sub_dir: bool) -> (PathBuf, PathBuf) {
    if no_sub_dir {
        let mut lock = path.as_os_str().to_owned();
        lock.push("-lock");
        (path.to_path_buf(), PathBuf::from(lock))
    } else {
        (path.join("data.mdb"), path.join("lock.mdb"))
    }
}

// ---------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------

/// Options for opening an [`Environment`] (`mdb_env_create` +
/// `mdb_env_set_*` + `mdb_env_open`).
#[derive(Debug, Clone)]
pub struct EnvironmentBuilder {
    map_size: Option<usize>,
    max_readers: u32,
    max_dbs: u32,
    flags: EnvironmentFlags,
    format: Option<Format>,
    fallback_format: Format,
    page_size: Option<usize>,
    read_environment: bool,
    features: FeatureRequests,
}

impl Default for EnvironmentBuilder {
    fn default() -> Self {
        EnvironmentBuilder {
            map_size: None,
            max_readers: DEFAULT_READERS,
            max_dbs: 0,
            flags: EnvironmentFlags::empty(),
            format: None,
            fallback_format: Format::V09,
            page_size: None,
            read_environment: false,
            features: FeatureRequests::new(),
        }
    }
}

impl EnvironmentBuilder {
    /// Default options: map size from the file (1 MiB for a new one), 126
    /// readers, no named databases.
    pub fn new() -> Self {
        Self::default()
    }

    /// `mdb_env_set_mapsize`: size of the memory map, i.e. the maximum size
    /// of the database. Used as given (C 0.9 does not round it); raised if
    /// the file already holds more data. `0` means "use the size recorded in
    /// the file".
    pub fn map_size(&mut self, size: usize) -> &mut Self {
        self.map_size = (size != 0).then_some(size);
        self
    }

    /// `mdb_env_set_maxreaders`: reader table size when creating the lock
    /// file (an existing lock file keeps its size, also a larger one).
    /// Must be at least 1 and at most [`MAX_READERS_LIMIT`] (the open fails
    /// with `EINVAL` otherwise; C takes any count above zero,
    /// `KNOWN_C_BUGS.md` row 60).
    pub fn max_readers(&mut self, readers: u32) -> &mut Self {
        self.max_readers = readers;
        self
    }

    /// `mdb_env_set_maxdbs`: number of named databases that can be open at
    /// the same time, at most [`MAX_DBS_LIMIT`] (the open fails with
    /// `EINVAL` beyond it; C takes any count, `KNOWN_C_BUGS.md` row 54).
    pub fn max_dbs(&mut self, dbs: u32) -> &mut Self {
        self.max_dbs = dbs;
        self
    }

    /// Environment flags. Bits that are not environment flags of LMDB 0.9
    /// make the open fail with `EINVAL`, for either format; among them are
    /// LMDB 1.0's `MDB_PREVSNAPSHOT` (`0x2000000`, not implemented: rlmdb
    /// always opens the newest snapshot) and `MDB_ENCRYPT` (`0x2000`).
    pub fn flags(&mut self, flags: EnvironmentFlags) -> &mut Self {
        self.flags = flags;
        self
    }

    /// The data-file format to use: [`Format::V09`] (`MDB_DATA_VERSION 1`)
    /// or [`Format::V10`] (`MDB_DATA_VERSION 3`). An existing data file
    /// keeps its format: opening it fails with `MDB_VERSION_MISMATCH` if
    /// this asks for the other one ([`sniff_format`] tells which it is).
    /// Without a request an existing file is opened in its format and a new
    /// one is created in the process default ([`set_default_format`]),
    /// else, if the builder [reads the environment
    /// variables](Self::read_environment), the format the experimental
    /// `RLMDB_DEFAULT_FORMAT` variable ([`DEFAULT_FORMAT_ENV`]) names, else
    /// the [`fallback_format`](Self::fallback_format), LMDB 0.9 unless set
    /// ([`new_env_format`](Self::new_env_format)).
    pub fn format(&mut self, format: Format) -> &mut Self {
        self.format = Some(format);
        self
    }

    /// The format of a new environment when nothing asks for one: neither
    /// [`format`](Self::format), nor the process default, nor the
    /// experimental variable ([`new_env_format`](Self::new_env_format)).
    /// LMDB 0.9 unless set.
    /// Unlike [`format`](Self::format) it never applies to an existing
    /// file. The C API's LMDB 1.0 stub library sets it to [`Format::V10`]
    /// (its `mdb_env_create`), so that a program built for C LMDB 1.0
    /// creates 1.0 files.
    pub fn fallback_format(&mut self, format: Format) -> &mut Self {
        self.fallback_format = format;
        self
    }

    /// `mdb_env_set_pagesize` (LMDB 1.0): the page size of a new 1.0
    /// environment, any power of two from 256 to 65536 (the default is the
    /// OS page size). An existing environment keeps the page size recorded
    /// in its file, as in C. LMDB 0.9 has no such call: opening an
    /// environment that turns out to be 0.9 with a page size set fails with
    /// `EINVAL`, as does a size that is not a power of two in range.
    pub fn page_size(&mut self, size: usize) -> &mut Self {
        self.page_size = Some(size);
        self
    }

    /// Whether the open reads rlmdb's environment variables: the
    /// experimental `RLMDB_DEFAULT_FORMAT` ([`DEFAULT_FORMAT_ENV`]) and
    /// `RLMDB_FEATURES` ([`FEATURES_ENV`]). Off unless set: a Rust program
    /// configures rlmdb in code, and a library that reads the environment
    /// on its own surprises. The C API turns it on (`mdb_env_create`; a C
    /// program turns it off with `rlmdb_env_read_environment`), as do the
    /// tools.
    ///
    /// What the program sets explicitly always wins; a variable only fills
    /// in what the program did not set. Whatever this says, no variable is
    /// read if `RLMDB_IGNORE_ENV` ([`IGNORE_ENV`]) is set to anything but
    /// the empty string, nor in a setuid or setgid process (`secure_getenv`
    /// semantics). The variables are read at the open.
    pub fn read_environment(&mut self, on: bool) -> &mut Self {
        self.read_environment = on;
        self
    }

    /// Enables the feature named `name` ([`crate::feature`]), replacing an
    /// earlier request to disable it. This wins over `RLMDB_FEATURES`. A
    /// fixed feature is on anyway. [`Error::UnknownFeature`] for a name
    /// this build does not know (and nothing changes): a program written
    /// for a later rlmdb gets that from an earlier one. For names from
    /// configuration; a program that names a feature in code can use
    /// [`enable`](Self::enable).
    pub fn enable_feature(&mut self, name: &str) -> Result<&mut Self> {
        Ok(self.enable(Feature::lookup(name)?))
    }

    /// Disables the feature named `name` ([`crate::feature`]), replacing an
    /// earlier request to enable it. This wins over `RLMDB_FEATURES`.
    /// [`Error::UnknownFeature`] for a name this build does not know,
    /// [`Error::FeatureIsFixed`] for a feature that cannot be disabled
    /// (nothing changes for either).
    pub fn disable_feature(&mut self, name: &str) -> Result<&mut Self> {
        self.disable(Feature::lookup(name)?)
    }

    /// [`enable_feature`](Self::enable_feature) of `feature`.
    pub fn enable(&mut self, feature: Feature) -> &mut Self {
        self.features.enable(feature);
        self
    }

    /// [`disable_feature`](Self::disable_feature) of `feature`.
    pub fn disable(&mut self, feature: Feature) -> Result<&mut Self> {
        self.features.disable(feature)?;
        Ok(self)
    }

    /// What the program asked for, feature by feature (the calls above).
    pub fn feature_requests(&self) -> FeatureRequests {
        self.features
    }

    /// Replaces all feature requests with `requests` (for a layer that
    /// collects them elsewhere first, such as the C API's `MDB_env`).
    pub fn set_feature_requests(&mut self, requests: FeatureRequests) -> &mut Self {
        self.features = requests;
        self
    }

    /// The format a new environment opened with this builder gets, as
    /// things stand now: the requested [`format`](Self::format), else the
    /// process default ([`set_default_format`]), else, if the builder
    /// [reads the environment variables](Self::read_environment), the
    /// format the experimental `RLMDB_DEFAULT_FORMAT` variable names, else
    /// the [`fallback_format`](Self::fallback_format). An existing file
    /// keeps its format.
    pub fn new_env_format(&self) -> Format {
        self.format
            .unwrap_or_else(|| self.defaults(&Variables::new(self.read_environment)))
    }

    /// The format of a new environment that asks for none, with the
    /// variables `vars`.
    fn defaults(&self, vars: &Variables) -> Format {
        process_default_format()
            .or_else(|| {
                vars.get(DEFAULT_FORMAT_ENV)
                    .and_then(|v| Format::from_name(v.as_encoded_bytes()))
            })
            .unwrap_or(self.fallback_format)
    }

    /// Opens the environment with file mode `0o644`.
    pub fn open(&self, path: impl AsRef<Path>) -> Result<Environment> {
        self.open_with_permissions(path, DEFAULT_MODE)
    }

    /// Opens the environment, creating files with mode `mode`.
    pub fn open_with_permissions(&self, path: impl AsRef<Path>, mode: u32) -> Result<Environment> {
        Environment::open(self, path.as_ref(), mode)
    }
}

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

/// An open LMDB environment (`MDB_env`). `Send + Sync`; share it with `Arc`
/// or references. Dropping it closes the environment.
pub struct Environment {
    // Field order is drop order and mirrors mdb_env_close0: unmap the data
    // file, close its descriptors, then the lock file, and only then leave
    // the registry.
    /// The current data map. Transactions keep an `Arc` of the map that was
    /// current when they began, so [`Environment::set_map_size`] can install
    /// a new map without invalidating slices held by live transactions.
    map: RwLock<Arc<DataMap>>,
    meta_file: Option<File>,
    data_file: File,
    /// The lock file's reader table, or without a lock file the in-memory
    /// table of this process's read transactions.
    readers: ReaderTable,
    pub(crate) dbis: DbiRegistry,
    flags: AtomicU32,
    /// `MDB_FATAL_ERROR`: a meta page write (or the sync after it) failed;
    /// every new transaction fails with `MDB_PANIC`.
    fatal: AtomicBool,
    /// The `errno` the sync after the next meta page write is to fail with
    /// (0: none), for tests ([`Environment::fail_next_meta_sync`]).
    meta_sync_fault: AtomicI32,
    /// What to run once the next meta page write of this handle reached the
    /// file, for tests ([`Environment::after_next_meta_write`]).
    meta_write_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Writer state that lives in `MDB_env` in C (`me_pgoldest`). Its mutex
    /// also serialises write transactions within this process (the shared
    /// writer mutex does that across processes; without a lock file it is
    /// the only writer lock, and other processes are the caller's business,
    /// as with C's `MDB_NOLOCK`).
    writer: Mutex<WriterState>,
    page_size: usize,
    map_size: AtomicUsize,
    /// `MDB_IDL_UM_MAX`: how many pages a write transaction may hold dirty
    /// before it spills some to disk. Fixed in C; lowered by unit tests to
    /// exercise spilling with small transactions.
    dirty_limit: AtomicUsize,
    max_readers: u32,
    /// The page layout of the environment's data-file format.
    layout: &'static Layout,
    /// Opened read-only with `PREV_SNAPSHOT` next to other processes (a
    /// shared lock on the lock file): read transactions take the older
    /// meta page under the writer lock (`RoTxn::take_snapshot`), and the
    /// lock file's `mti_txnid` is never touched.
    prev_shared: bool,
    node_max: usize,
    /// `me_maxkey` / `ENV_MAXKEY`: checked on every put.
    max_key: usize,
    /// The features on in this handle ([`crate::feature`]).
    features: FeatureSet,
    path: PathBuf,
    registration: Registration,
}

/// Per-environment state of the (single) write transaction.
#[derive(Debug, Default)]
pub(crate) struct WriterState {
    /// `me_pgoldest`: the oldest reader's snapshot the last time a writer
    /// looked (`mdb_page_alloc`). Only grows; refreshed when it is in the
    /// way.
    pub(crate) pg_oldest: u64,
    /// The containers of the last write transaction, emptied, with the
    /// spare page buffers (`me_dpages`, a pool for the environment's page
    /// size), kept for the next one (a write transaction holds them while
    /// it runs; see `SpareTxn`).
    pub(crate) spare: Option<SpareTxn>,
    /// `me_pbuf->mp_pad`: the key size field of C's scratch page for
    /// `MDB_DUPSORT` puts, which outlives transactions. A sub-page made from
    /// a single item of a non-`MDB_DUPFIXED` database inherits it (C never
    /// sets it there), so the `mp_pad` it gets depends on earlier puts
    /// (see `RwTxn::dup_prepare`). State, not a container: it is kept here
    /// whatever happens to `spare`.
    pub(crate) pbuf_pad: u16,
}

/// Which meta page [`Environment::meta_by`] picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// The newer one (the larger txnid; meta page 0 on a tie).
    Newest,
    /// The older one, as `MDB_PREVSNAPSHOT` does (the smaller txnid; meta
    /// page 1 on a tie, as `mdb_env_pick_meta`).
    Previous,
}

impl Drop for Environment {
    /// A handle that still has `PREV_SNAPSHOT` and the exclusive lock (a
    /// read-only one, or a writer that did not commit) published the
    /// previous snapshot's txnid in `mti_txnid` at the open. A process
    /// that waited for the lock meanwhile gets a shared lock once it is
    /// released and attaches to the table as it is, so publish the newest
    /// meta page's txnid first, as the open of an exclusive opener would.
    /// C leaves the previous snapshot's there: the waiting process reads
    /// that snapshot, and its next commit overwrites the latest one
    /// (`KNOWN_C_BUGS.md` row 70). The fields are dropped afterwards, in
    /// their order.
    ///
    /// A child that inherited the handle through `fork()` skips this. It
    /// holds no lock, and its parent still reads the previous snapshot, so
    /// the child must leave `mti_txnid` alone.
    fn drop(&mut self) {
        if !self.has_prev_snapshot() {
            return;
        }
        if let Some(lock) = self
            .lock_region()
            .filter(|l| l.opened_here() && l.is_exclusive())
        {
            if let Ok(newest) = self.newest_meta() {
                lock.set_txnid(newest.txnid);
            }
        }
    }
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment")
            .field("path", &self.path)
            .field("format", &self.layout.format)
            .field("page_size", &self.page_size)
            .field("map_size", &self.map_size())
            .finish_non_exhaustive()
    }
}

impl Environment {
    /// Options for opening an environment.
    pub fn builder() -> EnvironmentBuilder {
        EnvironmentBuilder::new()
    }

    /// `mdb_env_open` (see the module documentation for the sequence).
    fn open(opts: &EnvironmentBuilder, path: &Path, mode: u32) -> Result<Environment> {
        let mut flags = opts.flags.bits();
        if flags & !(CHANGEABLE | CHANGELESS) != 0
            || opts.max_readers < 1
            || opts.max_readers > MAX_READERS_LIMIT
            || opts.max_dbs > MAX_DBS_LIMIT
        {
            return Err(Error::einval());
        }
        // Not C: rlmdb's variables, then the features, before any file is
        // touched (a feature error fails the open as a bad flag would).
        let vars = Variables::new(opts.read_environment);
        let feature_var = vars.get(FEATURES_ENV);
        let features = feature::resolve(
            opts.features,
            feature_var
                .as_deref()
                .map(|v| v.to_string_lossy())
                .as_deref(),
        )?;
        let read_only = flags & MDB_RDONLY != 0;
        let prev = flags & MDB_PREVSNAPSHOT != 0;
        if read_only {
            // Silently ignore WRITEMAP when we're only getting read access.
            flags &= !MDB_WRITEMAP;
        }
        let write_map = flags & MDB_WRITEMAP != 0;
        let no_sub_dir = flags & MDB_NOSUBDIR != 0;
        let no_lock = flags & MDB_NOLOCK != 0;
        let (data_path, lock_path) = file_names(path, no_sub_dir);

        // Declared first so that it is dropped last on every error path.
        // With a lock file this refuses a second open before the lock file
        // is touched (closing it would drop the first handle's locks). A
        // NO_LOCK handle with PREV_SNAPSHOT claims the files for itself
        // until its first commit, as a handle with a lock file does.
        let mut registration = Registration::claim_path(path, no_sub_dir, no_lock && !prev)?;

        // The same for the data file under another name: claim it before
        // the lock file is touched. A lock file this process holds already
        // would be set up again (the exclusive lock is granted within the
        // process) and its reader table re-initialised under the open
        // handle's readers.
        let mut local = None;
        let existing = match open_existing(&data_path, mode)? {
            Some(file) => {
                let (file, shared) = registration.claim_data_file(file)?;
                local = shared;
                Some(file)
            }
            None => None,
        };

        // Decide the format before the lock file is touched: C sets up the
        // lock file first and would re-initialise a lock file of the other
        // version (DUAL_FORMAT.md §4.2).
        let found = match &existing {
            Some(file) => sniff_file(file)?,
            None => None,
        };
        let layout = choose_format(found, opts.format, || opts.defaults(&vars))?.layout();
        let new_page_size = match opts.page_size {
            None => None,
            Some(ps) if layout.format == Format::V10 && valid_set_pagesize(ps, layout) => Some(ps),
            Some(_) => return Err(Error::einval()),
        };

        // Lock-file version (dual-format stage 3): it follows the data
        // format, version 1 for 0.9 and version 2 for 1.0.
        let lock_layout = layout.lock();
        let mut lock = None;
        if !read_only && !no_lock {
            lock = LockRegion::open(
                &lock_path,
                mode,
                opts.max_readers,
                false,
                lock_layout,
                &mut registration,
            )?;
            // A writer on the previous snapshot must be the only user.
            if prev && lock.as_ref().is_some_and(|l| !l.is_exclusive()) {
                return Err(MdbError::EnvBusy.into());
            }
        }
        let data_file = match existing {
            Some(file) if read_only => file,
            probe => {
                let mut options = OpenOptions::new();
                options.read(true);
                if !read_only {
                    options.write(true).create(true);
                }
                let file = os::env_file_options(&mut options, mode).open(&data_path)?;
                // A new file, or the existing one again for writing (another
                // file only if it was replaced since). The NO_LOCK handles
                // of one data file in this process share a writer lock and a
                // reader table.
                let (file, shared) = registration.claim_data_file(file)?;
                local = shared;
                // Closed while its claim holds (registration outlives it).
                drop(probe);
                file
            }
        };
        if read_only && !no_lock {
            // For RDONLY, get the lock file after we know the data file exists.
            lock = LockRegion::open(
                &lock_path,
                mode,
                opts.max_readers,
                true,
                lock_layout,
                &mut registration,
            )?;
        }

        // mdb_env_open2
        let pick = if prev { Pick::Previous } else { Pick::Newest };
        let mut header = read_header(&data_file, layout, pick);
        // Another NO_LOCK handle of the process may be setting up the same
        // new file (its size grows while the meta pages are written). If
        // there is no complete header yet, wait for that under the file's
        // writer lock and read again; an empty file is then set up under
        // the lock, so one handle writes the meta pages and the others see
        // them. (A thread with a write transaction of the file in another
        // handle always finds a complete header, so it never waits here.)
        let setup = match local.as_deref() {
            Some(local) if !matches!(header, Ok(Some(_))) => {
                let guard = local.lock_writer();
                header = read_header(&data_file, layout, pick);
                Some(guard)
            }
            _ => None,
        };
        let (min_pagesize, max_pagesize) = (layout.min_pagesize, layout.max_pagesize);
        let (page_size, mut meta, new_env, meta0_flags) = match header? {
            Some((meta, meta0)) => (meta.page_size() as usize, meta, false, meta0.env_flags()),
            None => {
                // me_os_psize, which mdb_env_set_pagesize replaces in 1.0.
                let ps = new_page_size
                    .unwrap_or_else(os::os_page_size)
                    .min(max_pagesize);
                (
                    ps,
                    Meta::new_env_with_layout(layout, ps as u32, DEFAULT_MAPSIZE as u64, flags),
                    true,
                    0,
                )
            }
        };
        // C does not check the page size of an existing file. The range is
        // the format's (`Layout::min_pagesize`): smaller 0.9 pages cannot
        // hold its largest keys (`KNOWN_C_BUGS.md` row 48).
        if !page_size.is_power_of_two() || !(min_pagesize..=max_pagesize).contains(&page_size) {
            return Err(MdbError::Invalid.into());
        }
        if layout.format == Format::V10 && !new_env {
            check_v10_features(&data_file, page_size, meta0_flags)?;
        }
        let mut map_size = opts.map_size.unwrap_or(meta.map_size as usize);
        // Make sure mapsize >= committed data size, even when using
        // mm_mapsize, which could be broken in old files (ITS#7789).
        let min_size = (meta.last_pgno as usize)
            .checked_add(1)
            .and_then(|n| n.checked_mul(page_size))
            .ok_or(MdbError::Invalid)?;
        map_size = map_size.max(min_size);
        meta.map_size = map_size as u64;

        if new_env {
            // mdb_env_init_meta: write both meta pages before mapping, so the
            // file is valid even if the rest of the open fails.
            let mut buf = vec![0u8; 2 * page_size];
            meta.write_initial_pages_with_layout(&mut buf, page_size, layout);
            os::write_all_at(&data_file, &buf, 0)?;
        }
        drop(setup);

        if !read_only {
            let format = layout.format;
            extend_for_map(
                &data_file,
                map_size,
                format,
                write_map,
                lock.as_ref(),
                || {
                    let newest =
                        read_header(&data_file, layout, Pick::Newest)?.ok_or(MdbError::Invalid)?;
                    Ok(newest.0.txnid)
                },
            )?;
        }
        let random = flags & MDB_NORDAHEAD != 0;
        let map = os::map_data(
            data_file.try_clone()?,
            map_size,
            random,
            layout.format,
            write_map,
        )?
        .with_meta_pages(NUM_METAS * page_size);

        let meta_file = if read_only {
            None
        } else {
            // Synchronous fd for meta writes. Needed even with
            // MDB_NOSYNC/MDB_NOMETASYNC, in case these get reset. Opened by
            // name, as in C, so claimed like the data file (it is that file
            // unless the name now leads elsewhere).
            let file = os::sync_write_options(OpenOptions::new().write(true)).open(&data_path)?;
            Some(registration.claim_data_file(file)?.0)
        };

        let max_readers = lock.as_ref().map_or(opts.max_readers, |l| l.max_readers());
        let prev_shared = prev && lock.as_ref().is_some_and(|l| !l.is_exclusive());
        let readers = match (lock, local) {
            (Some(lock), _) => ReaderTable::Shared(lock),
            (None, local) => {
                // No lock file without NO_LOCK (read-only on a read-only
                // file system): the only handle of the file in the process.
                let local = local.unwrap_or_default();
                // The last commit, from the header read above, unless an
                // earlier handle of the file knows it already.
                local.init_txnid(meta.txnid);
                ReaderTable::Local(local)
            }
        };
        let env = Environment {
            map: RwLock::new(Arc::new(map)),
            meta_file,
            data_file,
            readers,
            dbis: DbiRegistry::new(opts.max_dbs),
            flags: AtomicU32::new(flags),
            fatal: AtomicBool::new(false),
            meta_sync_fault: AtomicI32::new(0),
            meta_write_hook: Mutex::new(None),
            writer: Mutex::new(WriterState {
                pbuf_pad: 0,
                pg_oldest: 0,
                spare: Some(SpareTxn::new(page_size)),
            }),
            page_size,
            map_size: AtomicUsize::new(map_size),
            dirty_limit: AtomicUsize::new(MDB_IDL_UM_MAX),
            max_readers,
            layout,
            prev_shared,
            node_max: layout.node_max(page_size),
            max_key: layout.max_key_size(page_size),
            features,
            path: path.to_path_buf(),
            registration,
        };

        if let Some(lock) = env.lock_region() {
            if prev && lock.is_exclusive() {
                // The previous snapshot is the current one for everyone
                // until the first commit, and everyone is us: we keep the
                // exclusive lock until then (a read-only environment until
                // it is closed).
                lock.set_txnid(meta.txnid);
            } else if lock.is_exclusive() {
                lock.downgrade(env.pick_meta()?.txnid)?;
            }
        }
        Ok(env)
    }

    // --- meta pages ---------------------------------------------------------

    /// Reads meta page `i` (0 or 1) with volatile reads into a private copy.
    /// Other processes may be rewriting it; the caller decides whether the
    /// copy is consistent (see `RoTxn` begin).
    pub(crate) fn read_meta(&self, i: usize) -> Result<Meta> {
        let mut buf = [0u8; META_SIZE];
        if !self
            .data_map()
            .read_volatile(i * self.page_size + self.layout.meta_offset(), &mut buf)
        {
            return Err(MdbError::Corrupted.into());
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        let meta = Meta::read(&buf).ok_or(MdbError::Corrupted)?;
        meta.validate_with_layout(self.layout)
            .map_err(|_| MdbError::Corrupted)?;
        Ok(meta)
    }

    /// `mm_last_pg` and `mm_txnid` of meta page `i` (0 or 1), read with
    /// volatile reads and not validated: what `mdb_env_write_meta` keeps
    /// of the meta page it is about to overwrite (`metab`), to write back
    /// if that write fails. `None` if the page is not readable.
    pub(crate) fn meta_ids(&self, i: usize) -> Option<(u64, u64)> {
        let mut buf = [0u8; 16];
        let off = i * self.page_size + self.layout.meta_offset() + META_LAST_PGNO;
        if !self.data_map().read_volatile(off, &mut buf) {
            return None;
        }
        Some((get_u64(&buf, 0)?, get_u64(&buf, 8)?))
    }

    /// `mdb_env_pick_meta`: the newer of the two meta pages, or while the
    /// environment has `PREV_SNAPSHOT` the older one.
    pub(crate) fn pick_meta(&self) -> Result<Meta> {
        self.meta_by(if self.has_prev_snapshot() {
            Pick::Previous
        } else {
            Pick::Newest
        })
    }

    /// The newer of the two meta pages, whatever the environment's flags.
    pub(crate) fn newest_meta(&self) -> Result<Meta> {
        self.meta_by(Pick::Newest)
    }

    /// The meta page whose txnid belongs in the lock file's `mti_txnid`,
    /// which the repair of a writer lock whose owner died publishes
    /// (`mdb_mutex_failed` with `mdb_env_pick_meta`): the newer one, or
    /// while this handle holds the environment for itself with
    /// `PREV_SNAPSHOT` the older one, which it published at the open. A
    /// read-only handle with `PREV_SNAPSHOT` that shares the environment
    /// publishes the newer one, where C publishes the older one
    /// (`KNOWN_C_BUGS.md` row 68).
    pub(crate) fn published_meta(&self) -> Result<Meta> {
        if self.prev_shared {
            self.newest_meta()
        } else {
            self.pick_meta()
        }
    }

    /// The meta page `pick` picks of the two.
    fn meta_by(&self, pick: Pick) -> Result<Meta> {
        let metas = [self.read_meta(0)?, self.read_meta(1)?];
        Ok(metas[pick_index(&metas, pick)])
    }

    /// `true` while the environment has `PREV_SNAPSHOT`: until its first
    /// commit of a write transaction, read-only until it is closed.
    pub(crate) fn has_prev_snapshot(&self) -> bool {
        self.raw_flags() & MDB_PREVSNAPSHOT != 0
    }

    /// Opened read-only with `PREV_SNAPSHOT` while other processes have the
    /// environment open (see the field).
    pub(crate) fn reads_prev_shared(&self) -> bool {
        self.prev_shared
    }

    /// The end of `PREV_SNAPSHOT` after the first commit of a write
    /// transaction (txnid `txnid`, its meta page written and published; a
    /// plain commit's or a prepared transaction's), the end of
    /// `_mdb_txn_commit`, or after a rollback ([`Environment::rollback`],
    /// `txnid` the snapshot before the one rolled back, which C does not
    /// end it for: `KNOWN_C_BUGS.md` row 71): share the lock file's lock
    /// (`mdb_env_share_locks`), letting other processes in, and clear the
    /// flag. Without a lock file (`NO_LOCK`), share the data file with the
    /// process's other handles instead ([`Registration::share`]). Nothing
    /// without the flag.
    ///
    /// C publishes the older meta page's txnid in `mti_txnid` here, as
    /// `mdb_env_share_locks` picks the meta page before the flag is
    /// cleared: the commit is then invisible to readers, and the next
    /// write transaction, which begins from `mti_txnid`, overwrites it
    /// (`KNOWN_C_BUGS.md` row 67). This publishes the commit's txnid, as
    /// `mdb_env_write_meta` did a moment before.
    pub(crate) fn end_prev_snapshot(&self, txnid: u64) -> Result<()> {
        if !self.has_prev_snapshot() {
            return Ok(());
        }
        match &self.readers {
            ReaderTable::Shared(lock) => {
                if lock.is_exclusive() {
                    // C fails the commit if this fails, and keeps the flag.
                    lock.downgrade(txnid)?;
                }
            }
            ReaderTable::Local(local) => self.registration.share(local),
        }
        self.flags.fetch_and(!MDB_PREVSNAPSHOT, Ordering::SeqCst);
        Ok(())
    }

    // --- internals used by transactions --------------------------------------

    /// The current data map. A transaction keeps the `Arc` it got at
    /// begin for its whole life.
    pub(crate) fn data_map(&self) -> Arc<DataMap> {
        Arc::clone(&self.map.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// `MDB_Invalidate`: after `len` bytes at `offset` were written to the
    /// data file, drops the map's copy of them where the OS does not keep
    /// the two in step (OpenBSD, `os::MAP_NEEDS_INVALIDATE`); nothing
    /// elsewhere.
    #[inline]
    pub(crate) fn invalidate_map(&self, offset: u64, len: usize) {
        if os::MAP_NEEDS_INVALIDATE && len > 0 {
            self.data_map().invalidate(offset, len);
        }
    }

    /// The map to use in place of `old`, if `old` is shorter than the map
    /// size (it then covers the file only as it was when it was made: a
    /// read-only environment on Windows): the environment's map, made anew
    /// if the file has grown past it since (also when another transaction
    /// renewed `old` already, at an older size); `None` if `old` is not
    /// short (always on Unix). Read transactions keep the map they use, as
    /// with [`Environment::set_map_size`].
    pub(crate) fn renew_short_map(&self, old: &Arc<DataMap>) -> Result<Option<Arc<DataMap>>> {
        let size = self.map_size.load(Ordering::SeqCst);
        if old.len() >= size {
            return Ok(None);
        }
        let mut current = self.map.write().unwrap_or_else(|e| e.into_inner());
        let file_size = self.data_file.metadata()?.len();
        if current.len() < size && file_size > current.len() as u64 {
            let random = self.raw_flags() & MDB_NORDAHEAD != 0;
            let map = os::map_data(
                self.data_file.try_clone()?,
                size,
                random,
                self.layout.format,
                self.write_map(),
            )?
            .with_meta_pages(NUM_METAS * self.page_size);
            *current = Arc::new(map);
        }
        Ok(Some(Arc::clone(&current)))
    }

    /// The lock file's table, `None` without a lock file.
    pub(crate) fn lock_region(&self) -> Option<&LockRegion> {
        match &self.readers {
            ReaderTable::Shared(lock) => Some(lock),
            ReaderTable::Local(_) => None,
        }
    }

    /// Where read transactions advertise their snapshots.
    pub(crate) fn readers(&self) -> &ReaderTable {
        &self.readers
    }

    /// Without a lock file, the writer lock and reader table this handle
    /// shares with the file's other `NO_LOCK` handles in the process.
    pub(crate) fn local_shared(&self) -> Option<&LocalShared> {
        match &self.readers {
            ReaderTable::Shared(_) => None,
            ReaderTable::Local(local) => Some(local),
        }
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & MDB_RDONLY != 0
    }

    /// Whether the environment writes through a writable map
    /// (`MDB_WRITEMAP`, which a read-only open drops).
    #[inline]
    pub(crate) fn write_map(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & MDB_WRITEMAP != 0
    }

    /// `me_flags & MDB_*` as raw bits (including `MDB_RDONLY`).
    pub(crate) fn raw_flags(&self) -> u32 {
        self.flags.load(Ordering::Relaxed)
    }

    /// `me_flags & MDB_FATAL_ERROR`.
    pub(crate) fn has_fatal_error(&self) -> bool {
        self.fatal.load(Ordering::SeqCst)
    }

    /// Sets `MDB_FATAL_ERROR` (a meta page write or the sync after it
    /// failed, `mdb_env_write_meta`).
    pub(crate) fn set_fatal_error(&self) {
        self.fatal.store(true, Ordering::SeqCst);
    }

    /// Makes the sync after the next meta page write of this handle (by a
    /// commit or an incremental load) fail with `errno`, after the page
    /// has reached the file: what a failing disk does to the `F_FULLFSYNC`
    /// after the write on macOS, or to the `O_DSYNC` write itself
    /// elsewhere. Not part of the API: for this crate's tests (including
    /// the integration tests).
    #[doc(hidden)]
    pub fn fail_next_meta_sync(&self, errno: i32) {
        self.meta_sync_fault.store(errno, Ordering::Relaxed);
    }

    /// Runs `hook` on the committing thread once the next meta page write
    /// of this handle has reached the file (and, on macOS, its sync is
    /// done), before the commit is published or fails as
    /// [`Environment::fail_next_meta_sync`] asks: a commit stopped in
    /// flight, holding the writer lock, for tests of what other processes
    /// see meanwhile. Not part of the API: for this crate's tests
    /// (including the integration tests).
    #[doc(hidden)]
    pub fn after_next_meta_write(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .meta_write_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hook));
    }

    /// Runs the hook of [`Environment::after_next_meta_write`], then returns
    /// the failure [`Environment::fail_next_meta_sync`] asked for before
    /// this write; each once. A failure the hook asks for applies to the
    /// next meta page write (a commit that split the pages it freed writes
    /// two, `RwTxn::write_meta`).
    pub(crate) fn injected_meta_sync_error(&self) -> std::io::Result<()> {
        let fault = self.meta_sync_fault.swap(0, Ordering::Relaxed);
        let hook = self
            .meta_write_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
        match fault {
            0 => Ok(()),
            errno => Err(std::io::Error::from_raw_os_error(errno)),
        }
    }

    /// `MDB_IDL_UM_MAX`: the dirty list's capacity (see the field).
    pub(crate) fn dirty_limit(&self) -> usize {
        self.dirty_limit.load(Ordering::Relaxed)
    }

    /// Lowers the dirty-list capacity for write transactions that begin
    /// later, so tests can make small transactions spill. Not part of the
    /// API: for this crate's tests (including the integration tests).
    #[doc(hidden)]
    pub fn set_dirty_limit(&self, pages: usize) {
        self.dirty_limit.store(pages.max(16), Ordering::Relaxed);
    }

    /// `me_nodemax`: largest node that stays inline in a page.
    pub(crate) fn node_max(&self) -> usize {
        self.node_max
    }

    /// The page layout of the environment's data-file format.
    #[inline]
    pub(crate) fn layout(&self) -> &'static Layout {
        self.layout
    }

    /// `me_mfd`: the `O_DSYNC` descriptor for meta page writes (`None` for
    /// a read-only environment).
    pub(crate) fn meta_file(&self) -> Option<&File> {
        self.meta_file.as_ref()
    }

    /// Locks the in-process writer state. Held by a write transaction for
    /// its whole life (which also makes `RwTxn` `!Send`).
    pub(crate) fn lock_writer_state(&self) -> MutexGuard<'_, WriterState> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`Environment::lock_writer_state`] if no thread holds it (a write
    /// transaction of this handle, `set_map_size`), `None` otherwise.
    pub(crate) fn try_lock_writer_state(&self) -> Option<MutexGuard<'_, WriterState>> {
        match self.writer.try_lock() {
            Ok(g) => Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Locks the current data map for the holder alone: while the guard
    /// lives, no transaction of this handle begins or renews (each takes a
    /// share of the map first) and no meta page is read through the map
    /// ([`Environment::read_meta`] and everything built on it wait). The
    /// holder must not call those itself.
    pub(crate) fn lock_map(&self) -> RwLockWriteGuard<'_, Arc<DataMap>> {
        self.map.write().unwrap_or_else(|e| e.into_inner())
    }

    // --- public API -------------------------------------------------------

    /// `mdb_dbi_open(NULL or name, 0)` in a short read transaction: the
    /// handle of an existing database. `MdbError::NotFound` if there is no
    /// such database.
    pub fn open_db(&self, name: Option<&str>) -> Result<Dbi> {
        let txn = self.begin_ro_txn()?;
        txn.open_db(name)
    }

    /// `mdb_dbi_close`: forget a handle. Later use of it in any transaction
    /// fails with `MdbError::BadDbi`.
    pub fn close_db(&self, db: Dbi) {
        self.dbis.close(db)
    }

    /// The comparison functions installed on handle `db` (by
    /// [`Self::set_compare`] / [`Self::set_dupsort`] or their
    /// [`Transaction`] forms), key order first; `None` for an order that is
    /// the default: C's `me_dbxs[db].md_cmp` and `md_dcmp` where the
    /// program set them. They belong to the handle: closing it (also by
    /// dropping its database, or by the abort of the transaction that
    /// created it) forgets them, and the abort of a nested transaction
    /// that dropped the database brings them back with the handle. Not
    /// part of the API: the C API (`rlmdb-capi`) answers `mdb_cmp` and
    /// `mdb_dcmp` with them.
    #[doc(hidden)]
    pub fn installed_comparators(&self, db: Dbi) -> (Option<CmpFn>, Option<CmpFn>) {
        self.dbis
            .read()
            .get(db.0 as usize)
            .map_or((None, None), |s| (s.custom_cmp, s.custom_dcmp))
    }

    /// `mdb_txn_begin(MDB_RDONLY)`: start a read transaction on the latest
    /// snapshot (with [`EnvironmentFlags::PREV_SNAPSHOT`], while the
    /// environment has it, the previous one).
    pub fn begin_ro_txn(&self) -> Result<RoTxn<'_>> {
        RoTxn::begin(self)
    }

    /// `mdb_txn_begin(env, NULL, 0)`: start the write transaction, waiting
    /// for the writer lock (held by another thread or process). `EACCES`
    /// for a read-only environment. The transaction is bound to the calling
    /// thread (`!Send`), because the Linux writer mutex is owned by the
    /// thread that locked it. With [`EnvironmentFlags::PREV_SNAPSHOT`] the
    /// first one begins from the previous snapshot; its commit discards the
    /// latest one and ends the flag.
    pub fn begin_rw_txn(&self) -> Result<RwTxn<'_>> {
        RwTxn::begin(self)
    }

    /// `mdb_dbi_open` with `MDB_CREATE` in a short write transaction: the
    /// handle of the database `name` (`None` = the main DB), created with
    /// `flags` if it does not exist yet.
    pub fn create_db(&self, name: Option<&str>, flags: DatabaseFlags) -> Result<Dbi> {
        let mut txn = self.begin_rw_txn()?;
        let db = txn.create_db(name, flags)?;
        txn.commit()?;
        Ok(db)
    }

    /// `mdb_env_sync`: flush the data file to disk (`fdatasync`, or
    /// `F_FULLFSYNC` on macOS; with
    /// [`WRITE_MAP`](EnvironmentFlags::WRITE_MAP) `msync` of the map up to
    /// the newest snapshot's last page, asynchronous with
    /// [`MAP_ASYNC`](EnvironmentFlags::MAP_ASYNC) unless `force`, as C
    /// 1.0 does). Skipped with `NO_SYNC` unless `force`. `EACCES` for a
    /// read-only environment.
    pub fn sync(&self, force: bool) -> Result<()> {
        if self.is_read_only() {
            return Err(Error::errno(libc::EACCES));
        }
        let pages = if self.write_map() {
            self.newest_meta()?.last_pgno.saturating_add(1)
        } else {
            0
        };
        self.sync_pages(force, pages)
    }

    /// `mdb_env_sync0`: [`Environment::sync`] where the data file holds
    /// `pages` pages that may need it (with `WRITE_MAP`: the map is synced
    /// that far; a commit passes its `next_pgno`).
    pub(crate) fn sync_pages(&self, force: bool, pages: u64) -> Result<()> {
        let flags = self.flags.load(Ordering::Relaxed);
        if flags & MDB_RDONLY != 0 {
            return Err(Error::errno(libc::EACCES));
        }
        if !force && flags & MDB_NOSYNC != 0 {
            return Ok(());
        }
        if flags & MDB_WRITEMAP == 0 {
            os::fdatasync(&self.data_file)?;
            return Ok(());
        }
        let asynchronous = flags & MDB_MAPASYNC != 0 && !force;
        let len = usize::try_from(pages)
            .ok()
            .and_then(|n| n.checked_mul(self.page_size))
            .unwrap_or(usize::MAX);
        self.data_map().sync(0, len, asynchronous)?;
        // C: `msync` does not flush the drive's cache on macOS (nor the
        // file's metadata on Windows).
        if !asynchronous && cfg!(any(target_vendor = "apple", windows)) {
            os::fdatasync(&self.data_file)?;
        }
        Ok(())
    }

    /// `mdb_env_stat`: statistics of the main DB in the latest snapshot
    /// (the previous one while the environment has
    /// [`EnvironmentFlags::PREV_SNAPSHOT`]).
    pub fn stat(&self) -> Result<Stat> {
        let meta = self.pick_meta()?;
        Ok(Stat::from_db(self.page_size, &meta.dbs[MAIN_DBI as usize]))
    }

    /// `mdb_env_info`. Without a lock file `num_readers` is 0, as in C
    /// (see [`Environment::in_memory_readers`]). The last page and txnid
    /// are those of the latest snapshot, or as in C of the previous one
    /// while the environment has [`EnvironmentFlags::PREV_SNAPSHOT`].
    pub fn info(&self) -> Result<Info> {
        let meta = self.pick_meta()?;
        Ok(Info {
            map_size: self.map_size(),
            last_pgno: meta.last_pgno as usize,
            last_txnid: meta.txnid as usize,
            max_readers: self.max_readers,
            num_readers: self.lock_region().map_or(0, |l| l.raw_num_readers()),
            map_address: meta.address as usize,
        })
    }

    /// Number of pages on the free list of the latest snapshot (the
    /// "Free pages" line of `mdb_stat -f`). `MDB_CORRUPTED` if the free
    /// DB's keys do not ascend (`KNOWN_C_BUGS.md` row 50).
    pub fn freelist(&self) -> Result<usize> {
        let txn = self.begin_ro_txn()?;
        let mut cursor = txn.cursor(Dbi::FREE)?;
        let mut pages = 0usize;
        let mut prev = None;
        while let Some((key, data)) = cursor.next()? {
            prev = Some(next_txnid_key(prev, key)?);
            let n = Idl::encoded_len(data).ok_or(MdbError::Corrupted)?;
            pages = usize::try_from(n)
                .ok()
                .and_then(|n| pages.checked_add(n))
                .ok_or(MdbError::Corrupted)?;
        }
        Ok(pages)
    }

    /// `mdb_env_get_flags`. [`EnvironmentFlags::PREV_SNAPSHOT`] is among
    /// them until the first commit of a write transaction.
    pub fn flags(&self) -> EnvironmentFlags {
        EnvironmentFlags::from_bits_retain(
            self.flags.load(Ordering::Relaxed) & (CHANGEABLE | CHANGELESS),
        )
    }

    /// `mdb_env_set_flags`: only `NO_SYNC`, `NO_META_SYNC`, `MAP_ASYNC` and
    /// `NO_MEM_INIT` can be changed on an open environment (`EINVAL`
    /// otherwise).
    pub fn set_flags(&self, flags: EnvironmentFlags, on: bool) -> Result<()> {
        let bits = flags.bits();
        if bits & !CHANGEABLE != 0 {
            return Err(Error::einval());
        }
        if on {
            self.flags.fetch_or(bits, Ordering::Relaxed);
        } else {
            self.flags.fetch_and(!bits, Ordering::Relaxed);
        }
        Ok(())
    }

    /// `mdb_env_get_path`: the path given to `open`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `mdb_env_get_maxreaders`: size of the reader table.
    pub fn max_readers(&self) -> u32 {
        self.max_readers
    }

    /// `mdb_env_get_maxkeysize`: the largest key (and `DUP_SORT` data
    /// item) this environment writes: 511 for LMDB 0.9; for 1.0 it follows
    /// from the page size (`me_nodemax - (NODESIZE + sizeof(MDB_db))`: 1978
    /// on 4 KiB pages, 8122 on 16 KiB, 32698 on 64 KiB).
    pub fn max_key_size(&self) -> usize {
        self.max_key
    }

    /// Whether `feature` is on in this environment ([`crate::feature`]):
    /// its default, `RLMDB_FEATURES` if the builder read it, and the
    /// builder's requests, as the open resolved them.
    pub fn has_feature(&self, feature: Feature) -> bool {
        self.features.contains(feature)
    }

    /// [`has_feature`](Self::has_feature) of the feature named `name`;
    /// [`Error::UnknownFeature`] for a name this build does not know.
    pub fn feature_enabled(&self, name: &str) -> Result<bool> {
        Ok(self.has_feature(Feature::lookup(name)?))
    }

    /// The data-file format of the environment.
    pub fn format(&self) -> Format {
        self.layout.format
    }

    /// The page size of the database (`ms_psize`).
    pub fn page_size(&self) -> usize {
        self.page_size
    }

    /// The size of the memory map (`me_mapsize`).
    pub fn map_size(&self) -> usize {
        self.map_size.load(Ordering::SeqCst)
    }

    /// `mdb_env_set_mapsize` on an open environment: map the data file
    /// with `size` bytes (`0` = the size recorded in the newest meta page,
    /// with [`EnvironmentFlags::PREV_SNAPSHOT`] the previous one's, as in
    /// C), raised to cover all pages in use. The value is persisted by the next
    /// commit (`mdb_env_write_meta` keeps the larger of the old and the new
    /// size).
    ///
    /// C requires that no transaction is active. Here read transactions may
    /// be live: they keep using the map they started with. Like C, this
    /// fails with `EINVAL` while this process has a write transaction
    /// active. Also the way to adopt a larger size after another process
    /// grew the database (`MDB_MAP_RESIZED`).
    pub fn set_map_size(&self, size: usize) -> Result<()> {
        // C: `if (env->me_txn) return EINVAL;`
        let _writer = match self.writer.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(Error::einval()),
        };
        let meta = self.pick_meta()?;
        let mut size = if size == 0 {
            meta.map_size as usize
        } else {
            size
        };
        // Silently round up to minimum if the size is too small.
        let min_size = (meta.last_pgno as usize)
            .checked_add(1)
            .and_then(|n| n.checked_mul(self.page_size))
            .ok_or(MdbError::Invalid)?;
        size = size.max(min_size);
        if !self.is_read_only() {
            extend_for_map(
                &self.data_file,
                size,
                self.layout.format,
                self.write_map(),
                self.lock_region(),
                || self.published_meta().map(|m| m.txnid),
            )?;
        }
        let random = self.raw_flags() & MDB_NORDAHEAD != 0;
        let map = os::map_data(
            self.data_file.try_clone()?,
            size,
            random,
            self.layout.format,
            self.write_map(),
        )?
        .with_meta_pages(NUM_METAS * self.page_size);
        let mut current = self.map.write().unwrap_or_else(|e| e.into_inner());
        *current = Arc::new(map);
        self.map_size.store(size, Ordering::SeqCst);
        Ok(())
    }

    /// `true` if the environment uses a lock file. `false` with
    /// [`EnvironmentFlags::NO_LOCK`], and for a read-only environment whose
    /// lock file could not be created because the file system is read-only
    /// (`EROFS`, as C allows).
    pub fn has_lock_file(&self) -> bool {
        self.lock_region().is_some()
    }

    /// The number of read transactions of this process that pin a snapshot
    /// in the in-memory reader table of an environment without a lock file
    /// (see [`Environment::has_lock_file`]); `None` with a lock file, whose
    /// table [`Environment::reader_list`] shows.
    ///
    /// Without a lock file the read transactions of this process are
    /// tracked in memory, so that its write transactions never reuse pages
    /// they read; C does not track them (`MDB_NOLOCK` leaves that to the
    /// caller). The table, like the writer lock, is shared by every
    /// `NO_LOCK` handle of the data file in the process (each may be opened
    /// with its own `Environment`), so this counts the read transactions of
    /// all of them. Other processes are not covered: with `NO_LOCK`,
    /// keeping them away while this one writes is the caller's job, as in
    /// C. The
    /// functions that report C's lock-file table ([`Environment::info`],
    /// [`Environment::reader_list`], [`Environment::reader_check`]) report
    /// what C does without one.
    pub fn in_memory_readers(&self) -> Option<usize> {
        self.local_shared().map(|local| local.readers.active())
    }

    /// `mdb_env_get_fd`-like access to the data file.
    pub fn data_file(&self) -> &File {
        &self.data_file
    }

    /// The active reader slots (`mdb_reader_list`). Empty if the
    /// environment has no lock file (`NO_LOCK`; C prints `(no reader
    /// locks)` then, see [`Environment::in_memory_readers`]). Use
    /// [`format_reader_list`](crate::core::format_reader_list) for C's text.
    pub fn reader_list(&self) -> Result<Vec<ReaderInfo>> {
        Ok(self
            .lock_region()
            .map_or_else(Vec::new, |l| l.reader_list()))
    }

    /// `mdb_reader_check`: clear reader slots of dead processes; returns how
    /// many were cleared. 0 without a lock file, as in C (the in-memory
    /// table has no dead readers).
    pub fn reader_check(&self) -> Result<usize> {
        match self.lock_region() {
            Some(l) => l.reader_check(),
            None => Ok(0),
        }
    }

    /// `mdb_set_compare`: use `cmp` (or the default again with `None`) to
    /// order keys of `db` in transactions that start using the handle after
    /// this call. A C process sharing the environment must use the same
    /// order.
    pub fn set_compare(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()> {
        self.dbis.set_comparator(db, cmp, false)
    }

    /// `mdb_set_dupsort`: as [`Self::set_compare`] for duplicate data items.
    pub fn set_dupsort(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()> {
        self.dbis.set_comparator(db, cmp, true)
    }
}

/// `rlmdb_sniff_format`: the data-file format of the environment at `path`
/// (a directory, or with [`NO_SUB_DIR`](EnvironmentFlags::NO_SUB_DIR) the
/// data file), from the magic and version of its first meta page, without
/// opening the environment or touching its lock file. `None` if there is
/// no data file yet or it is empty (opening creates a new environment);
/// `MDB_VERSION_MISMATCH` for the version 2 files of lmdb-js prerelease
/// builds; `MDB_INVALID` for anything else that is not an LMDB data file.
/// The file is not validated beyond that: opening it may still fail.
pub fn sniff_format(path: impl AsRef<Path>, flags: EnvironmentFlags) -> Result<Option<Format>> {
    let no_sub_dir = flags.bits() & MDB_NOSUBDIR != 0;
    let (data_path, _) = file_names(path.as_ref(), no_sub_dir);
    sniff_data_file(&data_path)
}

/// [`sniff_format`] of the data file `data_path`: a missing file is a new
/// environment.
fn sniff_data_file(data_path: &Path) -> Result<Option<Format>> {
    let file = match File::open(data_path) {
        Ok(f) => f,
        Err(e) if os::is_missing(&e, data_path) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let found = sniff_file(&file);
    // The name may lead to the lock file of an environment open in this
    // process, whose record locks closing it would drop.
    crate::core::registry::dispose(file);
    found
}

/// [`sniff_format`] of the open data file `file`.
fn sniff_file(file: &File) -> Result<Option<Format>> {
    let mut head = [0u8; SNIFF_LEN];
    let n = os::read_at(file, &mut head, 0)?;
    Ok(meta::sniff_format(&head[..n]).map_err(MdbError::from)?)
}

/// The data file `data_path` opened read-only (with the options of the
/// data file of a read-only environment), or `None` if it does not exist.
fn open_existing(data_path: &Path, mode: u32) -> Result<Option<File>> {
    match os::env_file_options(OpenOptions::new().read(true), mode).open(data_path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if os::is_missing(&e, data_path) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The format to open with: the existing file's (`found`), which must be
/// the one `requested` if any (`MDB_VERSION_MISMATCH` otherwise: there is
/// no conversion in place), else the requested one, else what `defaults`
/// says. The defaults never apply to an existing file.
fn choose_format(
    found: Option<Format>,
    requested: Option<Format>,
    defaults: impl FnOnce() -> Format,
) -> Result<Format> {
    match (found, requested) {
        (Some(f), Some(r)) if f != r => Err(MdbError::VersionMismatch.into()),
        (Some(f), _) | (None, Some(f)) => Ok(f),
        (None, None) => Ok(defaults()),
    }
}

// ---------------------------------------------------------------------------
// rlmdb's environment variables
// ---------------------------------------------------------------------------

/// The kill switch of rlmdb's environment variables: if
/// `RLMDB_IGNORE_ENV` is set to anything but the empty string, no other
/// `RLMDB_*` variable is read, whatever the program asked for
/// ([`EnvironmentBuilder::read_environment`], the C API's default). It is
/// the only one read before that decision.
pub const IGNORE_ENV: &str = "RLMDB_IGNORE_ENV";

/// rlmdb's environment variables as one open sees them: none unless the
/// builder reads them and [`IGNORE_ENV`] is unset or empty, each read with
/// `secure_getenv` semantics ([`os::secure_var`]).
struct Variables {
    read: bool,
}

impl Variables {
    /// The variables of an open whose builder has `read_environment`
    /// `read`.
    fn new(read: bool) -> Variables {
        let ignored = || os::secure_var(IGNORE_ENV).is_some_and(|v| !v.is_empty());
        Variables {
            read: read && !ignored(),
        }
    }

    /// The variable `name`, if it is read and set.
    fn get(&self, name: &str) -> Option<std::ffi::OsString> {
        self.read.then(|| os::secure_var(name)).flatten()
    }
}

// ---------------------------------------------------------------------------
// The format of new environments
// ---------------------------------------------------------------------------

/// The environment variable that sets the format of new environments that
/// do not ask for one: `RLMDB_DEFAULT_FORMAT=0.9` or `=1.0`
/// ([`Format::name`]).
///
/// **Experimental**: it may be removed or restricted in a later release. A
/// stray variable in a service's environment silently creates LMDB 1.0
/// files that C LMDB 0.9 cannot open, so programs and deployments should
/// prefer [`EnvironmentBuilder::format`] and [`set_default_format`]. It is
/// read at every open of a new environment whose builder reads the
/// environment variables ([`EnvironmentBuilder::read_environment`]: off by
/// default in Rust, on in the C API and the tools; [`IGNORE_ENV`] turns it
/// off everywhere). A value other than `0.9` or `1.0` is ignored, never an
/// error.
pub const DEFAULT_FORMAT_ENV: &str = "RLMDB_DEFAULT_FORMAT";

/// The process default of [`set_default_format`]: 0 = none, else
/// [`format_code`].
static PROCESS_DEFAULT_FORMAT: AtomicU8 = AtomicU8::new(0);

/// The value [`PROCESS_DEFAULT_FORMAT`] stores for `format`.
const fn format_code(format: Format) -> u8 {
    match format {
        Format::V09 => 9,
        Format::V10 => 10,
    }
}

/// `rlmdb_set_default_format`: the format of new environments of this
/// process that do not ask for one with [`EnvironmentBuilder::format`];
/// `None` removes the process default again. It takes precedence over the
/// experimental [`DEFAULT_FORMAT_ENV`] variable
/// ([`EnvironmentBuilder::new_env_format`]).
///
/// An existing data file always keeps its format; the default only decides
/// what a new environment is created as. The setting applies to every
/// environment opened afterwards, by any thread, and to the C API.
pub fn set_default_format(format: Option<Format>) {
    PROCESS_DEFAULT_FORMAT.store(format.map_or(0, format_code), Ordering::SeqCst);
}

/// The process default of [`set_default_format`], if one is set.
pub fn process_default_format() -> Option<Format> {
    match PROCESS_DEFAULT_FORMAT.load(Ordering::SeqCst) {
        9 => Some(Format::V09),
        10 => Some(Format::V10),
        _ => None,
    }
}

/// The checks of 1.0's `mdb_env_set_pagesize`: a power of two from 256 to
/// `MAX_PAGESIZE`.
fn valid_set_pagesize(size: usize, layout: &Layout) -> bool {
    size.is_power_of_two() && (layout.min_pagesize..=layout.max_pagesize).contains(&size)
}

/// Refuses an existing 1.0 environment that uses what this crate does not
/// implement, with 1.0's error codes (`mdb_env_open2`): encryption
/// (`MDB_ENCRYPT` in meta page 0's `mm_flags`, `MDB_ENV_ENCRYPTION`) and
/// page checksums (C 1.0 records the checksum size in the last two bytes of
/// page 0; `MDB_BAD_CHECKSUM` if it is not 0, where C would compare it with
/// its own checksum size).
fn check_v10_features(file: &File, page_size: usize, meta0_flags: u16) -> Result<()> {
    if u32::from(meta0_flags) & MDB_ENCRYPT != 0 {
        return Err(MdbError::EnvEncryption.into());
    }
    let mut sumsize = [0u8; 2];
    if os::read_at(file, &mut sumsize, page_size as u64 - 2)? != sumsize.len() {
        return Err(MdbError::Invalid.into());
    }
    if u16::from_ne_bytes(sumsize) != 0 {
        return Err(MdbError::BadChecksum.into());
    }
    Ok(())
}

/// `mdb_env_read_header`: read both meta pages of the format `layout`
/// describes with `pread` and return the one `pick` picks (the newer one,
/// or with `MDB_PREVSNAPSHOT` the older one; page 0 on a tie either way, as
/// C's `prev` argument) and the one of page 0, or `None` for an empty file
/// (a new environment).
fn read_header(file: &File, layout: &Layout, pick: Pick) -> Result<Option<(Meta, Meta)>> {
    // sizeof(MDB_metabuf): the page header and the meta. The buffer is
    // sized for the largest header (1.0's).
    let size = layout.meta_offset() + META_SIZE;
    let mut storage = [0u8; V10.page_hdr + META_SIZE];
    let buf = storage.get_mut(..size).ok_or(MdbError::Invalid)?;
    let mut best: Option<Meta> = None;
    let mut first: Option<Meta> = None;
    let mut off = 0u64;
    for _ in 0..NUM_METAS {
        let n = os::read_at(file, buf, off)?;
        if n != size {
            if n == 0 && off == 0 {
                return Ok(None);
            }
            return Err(MdbError::Invalid.into());
        }
        let meta = Meta::read_page_with_layout(buf, layout).map_err(MdbError::from)?;
        first.get_or_insert(meta);
        match (best, pick) {
            (Some(b), Pick::Newest) if meta.txnid <= b.txnid => {}
            (Some(b), Pick::Previous) if meta.txnid >= b.txnid => {}
            _ => best = Some(meta),
        }
        // As C: the second meta page is at the first one's page size.
        off += u64::from(best.map_or(0, |b| b.page_size()));
    }
    Ok(best.zip(first))
}

/// The index (0 or 1) of the meta page `pick` picks of `metas`, as
/// `mdb_env_pick_meta`: `metas[(metas[0].txnid < metas[1].txnid) ^ prev]`.
pub(crate) fn pick_index(metas: &[Meta; 2], pick: Pick) -> usize {
    match pick {
        Pick::Newest => pick_newest(metas),
        Pick::Previous => pick_newest(metas) ^ 1,
    }
}

/// Makes the data file as long as a map of `len` bytes for writing needs
/// before it is mapped ([`os::map_needs_file_length`]: with `write_map`
/// (`MDB_WRITEMAP`), where `mdb_env_map` sets it with `ftruncate` or
/// `SetEndOfFile`, and for LMDB 0.9 on Windows, where it sets it with
/// `SetEndOfFile` either way). The file is
/// only extended, never shortened, and with a lock file the size is read
/// again and the file extended holding the writer mutex: pages are
/// committed under it, so none can land past the end just read before the
/// extension. C sets the length outright, from a meta page read earlier,
/// which also shortens a longer file and cuts such pages
/// (`KNOWN_C_BUGS.md` row 57). An opener that holds the lock file exclusively
/// has the environment to itself; without a lock file other processes are
/// the caller's job, as in C. `newest_txnid` is for [`LockRegion::lock_writer`].
fn extend_for_map(
    file: &File,
    len: usize,
    format: Format,
    write_map: bool,
    lock: Option<&LockRegion>,
    newest_txnid: impl FnOnce() -> Result<u64>,
) -> Result<()> {
    if !os::map_needs_file_length(format, write_map) {
        return Ok(());
    }
    extend_under(file, len as u64, || {
        Ok(match lock.filter(|l| !l.is_exclusive()) {
            Some(lock) => {
                lock.lock_writer(newest_txnid)?;
                Some(WriterMutex(lock))
            }
            None => None,
        })
    })
}

/// [`os::extend_file`] to `len`, holding what `lock` returns: it must keep
/// others from committing pages past the end of the file until it is
/// dropped. The size read before taking it only spares taking it; the
/// extension reads the size again.
fn extend_under<G>(file: &File, len: u64, lock: impl FnOnce() -> Result<G>) -> Result<()> {
    if os::file_size(file)? >= len {
        return Ok(());
    }
    let _held = lock()?;
    os::extend_file(file, len)?;
    Ok(())
}

/// The lock file's writer mutex, held until dropped.
pub(crate) struct WriterMutex<'a>(pub(crate) &'a LockRegion);

impl Drop for WriterMutex<'_> {
    fn drop(&mut self) {
        self.0.unlock_writer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_rw(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap()
    }

    /// The race of an opener that extends the data file from a stale size:
    /// while it waits for the writer mutex, another process with a larger
    /// map grows the file and commits a page at its end. Under the mutex
    /// the size is read again, and the file is left as it is.
    #[test]
    fn extending_reads_the_size_again_under_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.mdb");
        let f = open_rw(&path);
        f.set_len(4096).unwrap();
        let other = open_rw(&path);
        extend_under(&f, 1 << 20, || {
            other.set_len(3 << 20).unwrap();
            os::write_all_at(&other, &[9u8; 4096], (3 << 20) - 4096).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(f.metadata().unwrap().len(), 3 << 20);
        let mut last = [0u8; 1];
        os::read_at(&f, &mut last, (3 << 20) - 1).unwrap();
        assert_eq!(last[0], 9);
        // A long file: not even the lock is taken.
        extend_under(&f, 1 << 20, || -> Result<()> { panic!("locked") }).unwrap();
        // A short one is extended.
        let short = open_rw(&dir.path().join("short.mdb"));
        extend_under(&short, 1 << 20, || Ok(())).unwrap();
        assert_eq!(short.metadata().unwrap().len(), 1 << 20);
    }

    /// Two threads for two processes, many times: one grows the file past
    /// the other's map size without the lock (an opener with a larger
    /// map) and commits a page at its new end under the lock; the other
    /// extends the file to its smaller map size. No commit may be lost.
    /// Without the lock one is lost only now and then (the window is a few
    /// instructions wide); the test above catches that every time.
    #[test]
    fn extending_under_the_lock_never_cuts_a_commit() {
        use std::sync::atomic::AtomicBool;
        const MAP: u64 = 1 << 20;
        const ROUNDS: u64 = 1_000;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.mdb");
        let f = open_rw(&path);
        f.set_len(4096).unwrap();
        let writer = Mutex::new(());
        let done = AtomicBool::new(false);
        let lost = std::thread::scope(|s| {
            let other = s.spawn(|| {
                let g = open_rw(&path);
                let (mut lost, mut last) = (0, None);
                for i in 1..=ROUNDS {
                    let held = writer.lock().unwrap();
                    if let Some(end) = last {
                        let mut got = [0u8; 8];
                        let n = os::read_at(&g, &mut got, end - 8).unwrap();
                        if n < 8 || got != (i - 1).to_ne_bytes() {
                            lost += 1;
                        }
                    }
                    // Short again, so that the extension has work to do.
                    g.set_len(4096).unwrap();
                    drop(held);
                    let end = MAP + (i % 64 + 1) * 4096;
                    g.set_len(end).unwrap();
                    let _held = writer.lock().unwrap();
                    os::write_all_at(&g, &i.to_ne_bytes(), end - 8).unwrap();
                    last = Some(end);
                }
                done.store(true, Ordering::Relaxed);
                lost
            });
            while !done.load(Ordering::Relaxed) {
                extend_under(&f, MAP, || Ok(writer.lock().unwrap())).unwrap();
            }
            other.join().unwrap()
        });
        assert_eq!(lost, 0, "{lost} of {ROUNDS} commits cut");
    }
}
