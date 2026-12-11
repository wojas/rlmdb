//! The environment: data file, lock file, memory map, meta pages.
//!
//! # Opening
//!
//! [`EnvironmentBuilder::open`] follows `mdb_env_open` (mdb.c line 5102).
//! The steps:
//!
//! 1. **Resolve the file names** (`mdb_fname_init`). They are
//!    `path/data.mdb` and `path/lock.mdb`. With `NO_SUB_DIR` they are
//!    `path` and `path-lock`.
//!
//! 2. **Claim the environment** in the process-wide registry
//!    (`registry`). C has no such step. The path is claimed first, then
//!    the data file, if it exists. The data file is opened read-only for
//!    that. It is claimed by device and inode, before the lock file is
//!    touched.
//!
//!    A second open of an environment with a lock file is refused here,
//!    also under another name such as a hard link or a bind mount. It
//!    could otherwise set up the lock file of the open handle again.
//!
//! 3. **Decide the data-file format.** [`sniff_format`] reads the magic
//!    and version of the first meta page from that descriptor. C has no
//!    such step, because it handles one format only.
//!
//!    An existing file keeps its format. A new file gets the requested
//!    format, or else [`EnvironmentBuilder::new_env_format`]. That is the
//!    first of these that is set:
//!
//!    * the process default of [`set_default_format`],
//!    * the experimental `RLMDB_DEFAULT_FORMAT` variable, if the builder
//!      reads the environment,
//!    * the fallback, which is LMDB 0.9 unless
//!      [`EnvironmentBuilder::fallback_format`] says otherwise.
//!
//!    This happens before the lock file is touched. So opening a file of
//!    the other format never initialises the lock file of a peer again.
//!
//! 4. **Set up the lock file**, unless the environment is read-only or
//!    has `NO_LOCK`. This is `LockRegion::open` (`mdb_env_setup_locks`),
//!    which claims the lock file in the registry before it locks it. The
//!    lock file is set up before the data file is opened for writing.
//!
//!    With `PREV_SNAPSHOT` the open fails with `MDB_ENV_BUSY` unless that
//!    got the exclusive lock. Otherwise another process has the
//!    environment open.
//!
//!    A read-only environment opens the data file first, which must
//!    exist, and the lock file second.
//!
//!    There is no lock file with `NO_LOCK`, or for a read-only
//!    environment on a read-only file system. The environment then tracks
//!    its read transactions in an in-memory table
//!    (`reader::LocalReaders`). So its writers never reuse pages that
//!    they read. C tracks none.
//!
//! 5. **Open the data file** with `O_RDWR|O_CREAT`, and claim it, unless
//!    it is the file claimed in step 2. A read-only environment uses the
//!    descriptor of step 2.
//!
//! 6. **Read the meta pages** (`mdb_env_open2`). Both are read with
//!    `pread` (`mdb_env_read_header`). The newer one is taken, or the
//!    older one with `PREV_SNAPSHOT`.
//!
//!    An empty file is a new environment. Its two meta pages are written
//!    immediately (`mdb_env_init_meta`). The page size is the OS page
//!    size, or in 1.0 the one set with `mdb_env_set_pagesize`. It is
//!    capped at the `MAX_PAGESIZE` of the format, which is 32 KiB for
//!    LMDB 0.9 and 64 KiB for 1.0.
//!
//!    An existing 1.0 file that uses encryption or page checksums is
//!    refused.
//!
//!    The map size is the configured one, or else the one recorded in the
//!    meta page, which is 1 MiB for a new file. It is raised to cover all
//!    pages in use. Then the file is mapped read-only.
//!
//! 7. **Open the `O_DSYNC` descriptor** that meta-page writes use
//!    (`me_mfd`).
//!
//! 8. **Publish the txnid.** If we initialised the lock table, publish
//!    the current txnid and downgrade to a shared lock
//!    (`mdb_env_share_locks`).
//!
//!    With `PREV_SNAPSHOT`, publish the txnid of the previous snapshot
//!    and keep the exclusive lock. A writer shares it after its first
//!    commit (`Environment::end_prev_snapshot`). A read-only environment
//!    keeps it until it is closed.
//!
//!    A read-only environment with `PREV_SNAPSHOT` that got a shared lock
//!    leaves the lock file alone. It takes the previous snapshot in each
//!    read transaction (`RoTxn::take_snapshot`). C publishes it in the
//!    lock file that every other process uses (`KNOWN_C_BUGS.md` row 68).
//!
//! # The format
//!
//! The data-file format of the environment ([`Format`]) decides the page
//! layout. The environment keeps its [`Layout`], and every transaction
//! reads and writes pages through it. The limits that depend on sizes
//! follow from the layout and the page size. They are `me_nodemax`, the
//! maximum key size and `me_maxfree_1pg`.
//!
//! The version of the lock file follows the format too
//! (`format::lockfile::LockLayout`). It is version 1 for 0.9 and version
//! 2 for 1.0.
//!
//! # Closing
//!
//! Dropping an [`Environment`] mirrors `mdb_env_close0`:
//!
//! 1. Unmap the data file.
//! 2. Close the descriptors.
//! 3. Clear any reader slots that this process still owns.
//! 4. Close the shared locks.
//! 5. Unmap and close the lock file.
//!
//! A handle that still has `PREV_SNAPSHOT` and the exclusive lock does
//! one thing before that. It publishes the txnid of the newest meta page
//! in place of that of the previous snapshot, see the `Drop`
//! implementation.
//!
//! Only at the end is the environment removed from the process-wide
//! registry of open environments (`registry`). The registry refuses a
//! second open of an environment with a lock file. It also lets the
//! `NO_LOCK` handles of one data file share their writer lock and reader
//! table.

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
    /// The default options. The map size comes from the file, and is 1 MiB
    /// for a new one. There are 126 readers and no named databases.
    pub fn new() -> Self {
        Self::default()
    }

    /// `mdb_env_set_mapsize`: the size of the memory map, which is the
    /// maximum size of the database. `0` means that the size recorded in
    /// the file is used.
    ///
    /// The size is used as given, because C 0.9 does not round it. It is
    /// raised if the file already holds more data.
    pub fn map_size(&mut self, size: usize) -> &mut Self {
        self.map_size = (size != 0).then_some(size);
        self
    }

    /// `mdb_env_set_maxreaders`: the size of the reader table when the
    /// lock file is created. An existing lock file keeps its size, also a
    /// larger one.
    ///
    /// The count must be at least 1 and at most [`MAX_READERS_LIMIT`]. The
    /// open fails with `EINVAL` otherwise. C takes any count above zero
    /// (`KNOWN_C_BUGS.md` row 60).
    pub fn max_readers(&mut self, readers: u32) -> &mut Self {
        self.max_readers = readers;
        self
    }

    /// `mdb_env_set_maxdbs`: the number of named databases that can be
    /// open at the same time.
    ///
    /// It is at most [`MAX_DBS_LIMIT`]. The open fails with `EINVAL`
    /// beyond it. C takes any count (`KNOWN_C_BUGS.md` row 54).
    pub fn max_dbs(&mut self, dbs: u32) -> &mut Self {
        self.max_dbs = dbs;
        self
    }

    /// Environment flags.
    ///
    /// The open accepts the environment flags of LMDB 0.9 and LMDB 1.0's
    /// `MDB_PREVSNAPSHOT` ([`EnvironmentFlags::PREV_SNAPSHOT`]), for
    /// either format. Any other bit makes the open fail with `EINVAL`. An
    /// example is LMDB 1.0's `MDB_ENCRYPT` (`0x2000`).
    pub fn flags(&mut self, flags: EnvironmentFlags) -> &mut Self {
        self.flags = flags;
        self
    }

    /// The data-file format to use: [`Format::V09`] (`MDB_DATA_VERSION 1`)
    /// or [`Format::V10`] (`MDB_DATA_VERSION 3`).
    ///
    /// An existing data file keeps its format. Opening it fails with
    /// `MDB_VERSION_MISMATCH` if this asks for the other one.
    /// [`sniff_format`] tells which it is.
    ///
    /// Without a request, an existing file is opened in its format. A new
    /// one is created in the first of these that is set
    /// ([`new_env_format`](Self::new_env_format)):
    ///
    /// 1. The process default ([`set_default_format`]).
    /// 2. The format that the experimental `RLMDB_DEFAULT_FORMAT` variable
    ///    ([`DEFAULT_FORMAT_ENV`]) names, if the builder [reads the
    ///    environment variables](Self::read_environment).
    /// 3. The [`fallback_format`](Self::fallback_format), which is LMDB
    ///    0.9 unless set.
    pub fn format(&mut self, format: Format) -> &mut Self {
        self.format = Some(format);
        self
    }

    /// The format of a new environment when nothing asks for one. It is
    /// LMDB 0.9 unless set.
    ///
    /// Nothing asks for one if neither [`format`](Self::format), nor the
    /// process default, nor the experimental variable does, see
    /// [`new_env_format`](Self::new_env_format).
    ///
    /// Unlike [`format`](Self::format), it never applies to an existing
    /// file. The LMDB 1.0 stub library of the C API sets it to
    /// [`Format::V10`] in its `mdb_env_create`. So a program built for C
    /// LMDB 1.0 creates 1.0 files.
    pub fn fallback_format(&mut self, format: Format) -> &mut Self {
        self.fallback_format = format;
        self
    }

    /// `mdb_env_set_pagesize` (LMDB 1.0): the page size of a new 1.0
    /// environment. It is any power of two from 256 to 65536. The default
    /// is the OS page size.
    ///
    /// An existing environment keeps the page size recorded in its file,
    /// as in C.
    ///
    /// LMDB 0.9 has no such call. Opening an environment that turns out to
    /// be 0.9 with a page size set fails with `EINVAL`. So does a size
    /// that is not a power of two in range.
    pub fn page_size(&mut self, size: usize) -> &mut Self {
        self.page_size = Some(size);
        self
    }

    /// Whether the open reads the environment variables of rlmdb. They are
    /// the experimental `RLMDB_DEFAULT_FORMAT` ([`DEFAULT_FORMAT_ENV`]) and
    /// `RLMDB_FEATURES` ([`FEATURES_ENV`]).
    ///
    /// It is off unless set. A Rust program configures rlmdb in code, and
    /// a library that reads the environment on its own surprises. The C
    /// API turns it on in `mdb_env_create`, and a C program turns it off
    /// with `rlmdb_env_read_environment`. The tools turn it on too.
    ///
    /// What the program sets explicitly always wins. A variable only fills
    /// in what the program did not set.
    ///
    /// Whatever this says, no variable is read in two cases:
    ///
    /// * `RLMDB_IGNORE_ENV` ([`IGNORE_ENV`]) is set to anything but the
    ///   empty string.
    /// * The process is setuid or setgid (`secure_getenv` semantics).
    ///
    /// The variables are read at the open.
    pub fn read_environment(&mut self, on: bool) -> &mut Self {
        self.read_environment = on;
        self
    }

    /// Enables the feature named `name` ([`crate::feature`]). This
    /// replaces an earlier request to disable it, and it wins over
    /// `RLMDB_FEATURES`. A fixed feature is on anyway.
    ///
    /// Returns [`Error::UnknownFeature`] for a name that this build does
    /// not know, and nothing changes. A program written for a later rlmdb
    /// gets that from an earlier one.
    ///
    /// This call is for names from configuration. A program that names a
    /// feature in code can use [`enable`](Self::enable).
    pub fn enable_feature(&mut self, name: &str) -> Result<&mut Self> {
        Ok(self.enable(Feature::lookup(name)?))
    }

    /// Disables the feature named `name` ([`crate::feature`]). This
    /// replaces an earlier request to enable it, and it wins over
    /// `RLMDB_FEATURES`.
    ///
    /// Returns [`Error::UnknownFeature`] for a name that this build does
    /// not know, and [`Error::FeatureIsFixed`] for a feature that cannot
    /// be disabled. Nothing changes for either.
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

    /// Replaces all feature requests with `requests`. This is for a layer
    /// that collects them elsewhere first, such as the `MDB_env` of the C
    /// API.
    pub fn set_feature_requests(&mut self, requests: FeatureRequests) -> &mut Self {
        self.features = requests;
        self
    }

    /// The format that a new environment opened with this builder gets, as
    /// things stand now. An existing file keeps its format.
    ///
    /// It is the first of these that is set:
    ///
    /// 1. The requested [`format`](Self::format).
    /// 2. The process default ([`set_default_format`]).
    /// 3. The format that the experimental `RLMDB_DEFAULT_FORMAT` variable
    ///    names, if the builder [reads the environment
    ///    variables](Self::read_environment).
    /// 4. The [`fallback_format`](Self::fallback_format).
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

/// An open LMDB environment (`MDB_env`). It is `Send + Sync`, so share it
/// with `Arc` or references. Dropping it closes the environment.
pub struct Environment {
    // The field order is the drop order. It mirrors mdb_env_close0: unmap
    // the data file, close its descriptors, then the lock file. Only then
    // leave the registry.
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
    /// `MDB_FATAL_ERROR`: a meta page write, or the sync after it, failed.
    /// Every new transaction then fails with `MDB_PANIC`.
    fatal: AtomicBool,
    /// The `errno` that the sync after the next meta page write is to fail
    /// with, or 0 for none. It is for tests, see
    /// [`Environment::fail_next_meta_sync`].
    meta_sync_fault: AtomicI32,
    /// What to run once the next meta page write of this handle has
    /// reached the file. It is for tests, see
    /// [`Environment::after_next_meta_write`].
    meta_write_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Writer state that lives in `MDB_env` in C (`me_pgoldest`).
    ///
    /// Its mutex also serialises write transactions within this process.
    /// The shared writer mutex does that across processes. Without a lock
    /// file this mutex is the only writer lock, and other processes are
    /// the business of the caller, as with C's `MDB_NOLOCK`.
    writer: Mutex<WriterState>,
    page_size: usize,
    map_size: AtomicUsize,
    /// `MDB_IDL_UM_MAX`: how many pages a write transaction may hold dirty
    /// before it spills some to disk. It is fixed in C. Unit tests lower
    /// it to exercise spilling with small transactions.
    dirty_limit: AtomicUsize,
    max_readers: u32,
    /// The page layout of the environment's data-file format.
    layout: &'static Layout,
    /// `true` if the environment was opened read-only with `PREV_SNAPSHOT`
    /// next to other processes. It then has a shared lock on the lock
    /// file.
    ///
    /// Read transactions take the older meta page under the writer lock
    /// (`RoTxn::take_snapshot`). The `mti_txnid` of the lock file is never
    /// touched.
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
    /// `me_pgoldest`: the snapshot of the oldest reader the last time a
    /// writer looked (`mdb_page_alloc`). It only grows. It is refreshed
    /// when it is in the way.
    ///
    /// Only handles with a lock file use it. `NO_LOCK` handles keep the
    /// value in the state they share (`LocalShared::pg_oldest`).
    pub(crate) pg_oldest: u64,
    /// The emptied containers of the last write transaction, kept for the
    /// next one, see `SpareTxn`. They come with the spare page buffers
    /// (`me_dpages`), a pool for the page size of the environment. A write
    /// transaction holds them while it runs.
    pub(crate) spare: Option<SpareTxn>,
    /// `me_pbuf->mp_pad`: the key size field of C's scratch page for
    /// `MDB_DUPSORT` puts. The scratch page outlives transactions.
    ///
    /// A sub-page made from a single item of a non-`MDB_DUPFIXED` database
    /// inherits the field, because C never sets it there. So the `mp_pad`
    /// that the sub-page gets depends on earlier puts, see
    /// `RwTxn::dup_prepare`.
    ///
    /// This is state, not a container. It is kept here whatever happens to
    /// `spare`.
    pub(crate) pbuf_pad: u16,
}

/// Which meta page [`Environment::meta_by`] picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// The newer one. It has the larger txnid. On a tie it is meta page 0.
    Newest,
    /// The older one, as `MDB_PREVSNAPSHOT` picks. It has the smaller
    /// txnid. On a tie it is meta page 1, as in `mdb_env_pick_meta`.
    Previous,
}

impl Drop for Environment {
    /// Publishes the txnid of the newest meta page, if this handle still
    /// has `PREV_SNAPSHOT` and the exclusive lock. That is a read-only
    /// handle, or a writer that did not commit. The fields are dropped
    /// afterwards, in their order.
    ///
    /// Such a handle published the txnid of the previous snapshot in
    /// `mti_txnid` at the open. A process that waited for the lock
    /// meanwhile gets a shared lock once it is released, and attaches to
    /// the table as it is. So the txnid of the newest meta page is
    /// published first, as the open of an exclusive opener would.
    ///
    /// C leaves that of the previous snapshot there. The waiting process
    /// then reads that snapshot, and its next commit overwrites the latest
    /// one (`KNOWN_C_BUGS.md` row 70).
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
        // Not in C. The variables of rlmdb are read, then the features are
        // resolved, before any file is touched. A feature error fails the
        // open as a bad flag would.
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

        // Declared first, so that it is dropped last on every error path.
        //
        // With a lock file this refuses a second open before the lock file
        // is touched. Closing the lock file would drop the locks of the
        // first handle.
        //
        // A NO_LOCK handle with PREV_SNAPSHOT claims the files for itself
        // until its first commit, as a handle with a lock file does.
        let mut registration = Registration::claim_path(path, no_sub_dir, no_lock && !prev)?;

        // The same for the data file under another name: claim it before
        // the lock file is touched.
        //
        // Otherwise a lock file that this process holds already would be
        // set up again, because the exclusive lock is granted within the
        // process. Its reader table would be initialised again under the
        // readers of the open handle.
        let mut local = None;
        let existing = match open_existing(&data_path, mode)? {
            Some(file) => {
                let (file, shared) = registration.claim_data_file(file)?;
                local = shared;
                Some(file)
            }
            None => None,
        };

        // Decide the format before the lock file is touched. C sets up the
        // lock file first, and would initialise a lock file of the other
        // version again (DUAL_FORMAT.md §4.2).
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

        // The version of the lock file follows the data format. It is
        // version 1 for 0.9 and version 2 for 1.0.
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
                // This is a new file, or the existing one again for
                // writing. It is another file only if the file was
                // replaced since. The NO_LOCK handles of one data file in
                // this process share a writer lock and a reader table.
                let (file, shared) = registration.claim_data_file(file)?;
                local = shared;
                // The probe is closed while its claim holds, because the
                // registration outlives it.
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
        // new file. Its size grows while the meta pages are written.
        //
        // If there is no complete header yet, wait for that under the
        // writer lock of the file and read again. An empty file is then
        // set up under the lock. So one handle writes the meta pages and
        // the others see them.
        //
        // A thread with a write transaction of the file in another handle
        // always finds a complete header, so it never waits here.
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
        // that of the format (`Layout::min_pagesize`). Smaller 0.9 pages
        // cannot hold its largest keys (`KNOWN_C_BUGS.md` row 48).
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
            // MDB_NOSYNC/MDB_NOMETASYNC, in case these get reset. It is
            // opened by name, as in C, so it is claimed like the data
            // file. It is that file unless the name now leads elsewhere.
            let file = os::sync_write_options(OpenOptions::new().write(true)).open(&data_path)?;
            Some(registration.claim_data_file(file)?.0)
        };

        let max_readers = lock.as_ref().map_or(opts.max_readers, |l| l.max_readers());
        let prev_shared = prev && lock.as_ref().is_some_and(|l| !l.is_exclusive());
        let readers = match (lock, local) {
            (Some(lock), _) => ReaderTable::Shared(lock),
            (None, local) => {
                // There is no lock file although NO_LOCK is not set: the
                // environment is read-only on a read-only file system.
                // This is the only handle of the file in the process.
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
                // until the first commit. Everyone is us, because we keep
                // the exclusive lock until then. A read-only environment
                // keeps it until it is closed.
                lock.set_txnid(meta.txnid);
            } else if lock.is_exclusive() {
                lock.downgrade(env.pick_meta()?.txnid)?;
            }
        }
        Ok(env)
    }

    // --- meta pages ---------------------------------------------------------

    /// Reads meta page `i` (0 or 1) with volatile reads into a private
    /// copy. Other processes may be rewriting it. The caller decides
    /// whether the copy is consistent, see the begin of `RoTxn`.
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

    /// Returns `mm_last_pg` and `mm_txnid` of meta page `i` (0 or 1), or
    /// `None` if the page is not readable. They are read with volatile
    /// reads and not validated.
    ///
    /// `mdb_env_write_meta` keeps these two of the meta page that it is
    /// about to overwrite (`metab`). It writes them back if that write
    /// fails.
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

    /// The meta page whose txnid belongs in the `mti_txnid` of the lock
    /// file. The repair of a writer lock whose owner died publishes it
    /// (`mdb_mutex_failed` with `mdb_env_pick_meta`).
    ///
    /// It is the newer one. While this handle holds the environment for
    /// itself with `PREV_SNAPSHOT`, it is the older one, which the handle
    /// published at the open.
    ///
    /// A read-only handle with `PREV_SNAPSHOT` that shares the environment
    /// publishes the newer one. C publishes the older one there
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

    /// `true` while the environment has `PREV_SNAPSHOT`. That is until its
    /// first commit of a write transaction. A read-only environment has it
    /// until it is closed.
    pub(crate) fn has_prev_snapshot(&self) -> bool {
        self.raw_flags() & MDB_PREVSNAPSHOT != 0
    }

    /// `true` if the environment was opened read-only with `PREV_SNAPSHOT`
    /// while other processes have it open, see the field.
    pub(crate) fn reads_prev_shared(&self) -> bool {
        self.prev_shared
    }

    /// Ends `PREV_SNAPSHOT`. Does nothing without the flag.
    ///
    /// It is called in two places:
    ///
    /// * After the first commit of a write transaction, when its meta page
    ///   is written and published. `txnid` is the txnid of the commit. The
    ///   commit is a plain one or that of a prepared transaction. In C
    ///   this is the end of `_mdb_txn_commit`.
    /// * After a rollback ([`Environment::rollback`]). `txnid` is the
    ///   snapshot before the one rolled back. C does not end the flag for
    ///   a rollback (`KNOWN_C_BUGS.md` row 71).
    ///
    /// With a lock file it shares the lock of the lock file
    /// (`mdb_env_share_locks`), which lets other processes in, and clears
    /// the flag. Without a lock file (`NO_LOCK`) it shares the data file
    /// with the other handles of the process instead
    /// ([`Registration::share`]).
    ///
    /// # What is published
    ///
    /// C publishes the txnid of the older meta page in `mti_txnid` here,
    /// because `mdb_env_share_locks` picks the meta page before the flag
    /// is cleared. The commit is then invisible to readers. The next write
    /// transaction, which begins from `mti_txnid`, overwrites it
    /// (`KNOWN_C_BUGS.md` row 67).
    ///
    /// This function publishes the txnid of the commit, as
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

    /// `MDB_Invalidate`: drops the copy that the map has of `len` bytes at
    /// `offset`, after they were written to the data file. It does so
    /// where the OS does not keep the two in step, which is OpenBSD
    /// (`os::MAP_NEEDS_INVALIDATE`). It does nothing elsewhere.
    #[inline]
    pub(crate) fn invalidate_map(&self, offset: u64, len: usize) {
        if os::MAP_NEEDS_INVALIDATE && len > 0 {
            self.data_map().invalidate(offset, len);
        }
    }

    /// Returns the map to use in place of `old`, or `None` if `old` is not
    /// shorter than the map size. It is never shorter on Unix.
    ///
    /// A short map covers the file only as it was when the map was made.
    /// That is the case for a read-only environment on Windows.
    ///
    /// The result is the map of the environment. It is made anew if the
    /// file has grown past it since. This also covers the case that
    /// another transaction renewed `old` already, at an older size.
    ///
    /// Read transactions keep the map they use, as with
    /// [`Environment::set_map_size`].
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

    /// Whether the environment writes through a writable map, with
    /// `MDB_WRITEMAP`. A read-only open drops the flag.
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

    /// Sets `MDB_FATAL_ERROR`. A meta page write or the sync after it
    /// failed (`mdb_env_write_meta`).
    pub(crate) fn set_fatal_error(&self) {
        self.fatal.store(true, Ordering::SeqCst);
    }

    /// Makes the sync after the next meta page write of this handle fail
    /// with `errno`, after the page has reached the file. The write may be
    /// that of a commit or of an incremental load. A failing disk does
    /// that to the `F_FULLFSYNC` after the write on macOS, or to the
    /// `O_DSYNC` write itself elsewhere.
    ///
    /// Not part of the API. It is for the tests of this crate, the
    /// integration tests included.
    #[doc(hidden)]
    pub fn fail_next_meta_sync(&self, errno: i32) {
        self.meta_sync_fault.store(errno, Ordering::Relaxed);
    }

    /// Runs `hook` on the committing thread once the next meta page write
    /// of this handle has reached the file. On macOS its sync is done by
    /// then too. The hook runs before the commit is published, or fails as
    /// [`Environment::fail_next_meta_sync`] asks.
    ///
    /// This stops a commit in flight, while it holds the writer lock.
    /// Tests use it to check what other processes see meanwhile.
    ///
    /// Not part of the API. It is for the tests of this crate, the
    /// integration tests included.
    #[doc(hidden)]
    pub fn after_next_meta_write(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .meta_write_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hook));
    }

    /// Runs the hook of [`Environment::after_next_meta_write`], then
    /// returns the failure that [`Environment::fail_next_meta_sync`] asked
    /// for before this write. Each happens once.
    ///
    /// A failure that the hook asks for applies to the next meta page
    /// write. A commit that split the pages it freed writes two
    /// (`RwTxn::write_meta`).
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
    /// later, so tests can make small transactions spill.
    ///
    /// Not part of the API. It is for the tests of this crate, the
    /// integration tests included.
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

    /// `me_mfd`: the `O_DSYNC` descriptor for meta page writes. It is
    /// `None` for a read-only environment.
    pub(crate) fn meta_file(&self) -> Option<&File> {
        self.meta_file.as_ref()
    }

    /// Locks the in-process writer state. A write transaction holds it for
    /// its whole life, which also makes `RwTxn` `!Send`.
    pub(crate) fn lock_writer_state(&self) -> MutexGuard<'_, WriterState> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`Environment::lock_writer_state`] if no thread holds it, `None`
    /// otherwise. A write transaction of this handle holds it, and so does
    /// `set_map_size`.
    pub(crate) fn try_lock_writer_state(&self) -> Option<MutexGuard<'_, WriterState>> {
        match self.writer.try_lock() {
            Ok(g) => Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Locks the current data map for the holder alone. While the guard
    /// lives:
    ///
    /// * No transaction of this handle begins or renews, because each
    ///   takes a share of the map first.
    /// * No meta page is read through the map. [`Environment::read_meta`]
    ///   and everything built on it wait.
    ///
    /// The holder must not call those itself.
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

    /// Returns the comparison functions installed on handle `db`, the key
    /// order first. `None` stands for an order that is the default.
    ///
    /// They are installed by [`Self::set_compare`] and
    /// [`Self::set_dupsort`], or by their [`Transaction`] forms. In C they
    /// are `me_dbxs[db].md_cmp` and `md_dcmp`, where the program set them.
    ///
    /// They belong to the handle:
    ///
    /// * Closing the handle forgets them. A handle is also closed by
    ///   dropping its database, or by the abort of the transaction that
    ///   created it.
    /// * The abort of a nested transaction that dropped the database
    ///   brings them back with the handle.
    ///
    /// Not part of the API. The C API (`rlmdb-capi`) answers `mdb_cmp` and
    /// `mdb_dcmp` with them.
    #[doc(hidden)]
    pub fn installed_comparators(&self, db: Dbi) -> (Option<CmpFn>, Option<CmpFn>) {
        self.dbis
            .read()
            .get(db.0 as usize)
            .map_or((None, None), |s| (s.custom_cmp, s.custom_dcmp))
    }

    /// `mdb_txn_begin(MDB_RDONLY)`: starts a read transaction on the
    /// latest snapshot. While the environment has
    /// [`EnvironmentFlags::PREV_SNAPSHOT`], it is the previous one.
    pub fn begin_ro_txn(&self) -> Result<RoTxn<'_>> {
        RoTxn::begin(self)
    }

    /// `mdb_txn_begin(env, NULL, 0)`: starts the write transaction. It
    /// waits for the writer lock, which another thread or process may
    /// hold. `EACCES` for a read-only environment.
    ///
    /// The transaction is bound to the calling thread (`!Send`), because
    /// the Linux writer mutex is owned by the thread that locked it.
    ///
    /// With [`EnvironmentFlags::PREV_SNAPSHOT`] the first write
    /// transaction begins from the previous snapshot. Its commit discards
    /// the latest one and ends the flag.
    pub fn begin_rw_txn(&self) -> Result<RwTxn<'_>> {
        RwTxn::begin(self)
    }

    /// `mdb_dbi_open` with `MDB_CREATE` in a short write transaction.
    /// Returns the handle of the database `name`, where `None` is the main
    /// DB. The database is created with `flags` if it does not exist yet.
    pub fn create_db(&self, name: Option<&str>, flags: DatabaseFlags) -> Result<Dbi> {
        let mut txn = self.begin_rw_txn()?;
        let db = txn.create_db(name, flags)?;
        txn.commit()?;
        Ok(db)
    }

    /// `mdb_env_sync`: flushes the data file to disk.
    ///
    /// It uses `fdatasync`, or `F_FULLFSYNC` on macOS. With
    /// [`WRITE_MAP`](EnvironmentFlags::WRITE_MAP) it calls `msync` on the
    /// map up to the last page of the newest snapshot, as C 1.0 does. That
    /// call is asynchronous with [`MAP_ASYNC`](EnvironmentFlags::MAP_ASYNC),
    /// unless `force` is set.
    ///
    /// The sync is skipped with `NO_SYNC`, unless `force` is set. A
    /// read-only environment gets `EACCES`.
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

    /// `mdb_env_sync0`: [`Environment::sync`] for a data file whose first
    /// `pages` pages may need it.
    ///
    /// With `WRITE_MAP` the map is synced that far. A commit passes its
    /// `next_pgno`.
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
        // C does the same. On macOS `msync` does not flush the drive's
        // cache. On Windows it does not flush the file's metadata.
        if !asynchronous && cfg!(any(target_vendor = "apple", windows)) {
            os::fdatasync(&self.data_file)?;
        }
        Ok(())
    }

    /// `mdb_env_stat`: statistics of the main DB in the latest snapshot.
    /// While the environment has [`EnvironmentFlags::PREV_SNAPSHOT`], it
    /// is the previous one.
    pub fn stat(&self) -> Result<Stat> {
        let meta = self.pick_meta()?;
        Ok(Stat::from_db(self.page_size, &meta.dbs[MAIN_DBI as usize]))
    }

    /// `mdb_env_info`. Without a lock file `num_readers` is 0, as in C,
    /// see [`Environment::in_memory_readers`].
    ///
    /// The last page and txnid are those of the latest snapshot. While the
    /// environment has [`EnvironmentFlags::PREV_SNAPSHOT`], they are those
    /// of the previous one, as in C.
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

    /// Returns the number of pages on the free list of the latest
    /// snapshot. That is the "Free pages" line of `mdb_stat -f`.
    /// `MDB_CORRUPTED` if the keys of the free DB do not ascend
    /// (`KNOWN_C_BUGS.md` row 50).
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
    /// `NO_MEM_INIT` can be changed on an open environment. Other flags
    /// are `EINVAL`.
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

    /// `mdb_env_get_maxkeysize`: the largest key that this environment
    /// writes. It is also the largest `DUP_SORT` data item.
    ///
    /// It is 511 for LMDB 0.9. For 1.0 it follows from the page size, as
    /// `me_nodemax - (NODESIZE + sizeof(MDB_db))`. That is 1978 on 4 KiB
    /// pages, 8122 on 16 KiB and 32698 on 64 KiB.
    pub fn max_key_size(&self) -> usize {
        self.max_key
    }

    /// Whether `feature` is on in this environment ([`crate::feature`]).
    /// The open resolved that from the default of the feature, from
    /// `RLMDB_FEATURES` if the builder read it, and from the requests of
    /// the builder.
    pub fn has_feature(&self, feature: Feature) -> bool {
        self.features.contains(feature)
    }

    /// [`has_feature`](Self::has_feature) of the feature named `name`.
    /// Returns [`Error::UnknownFeature`] for a name that this build does
    /// not know.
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

    /// `mdb_env_set_mapsize` on an open environment: maps the data file
    /// with `size` bytes. The size is raised to cover all pages in use.
    ///
    /// `0` stands for the size recorded in the newest meta page. With
    /// [`EnvironmentFlags::PREV_SNAPSHOT`] it is that of the previous one,
    /// as in C.
    ///
    /// The next commit persists the value. `mdb_env_write_meta` keeps the
    /// larger of the old and the new size.
    ///
    /// C requires that no transaction is active. Here read transactions
    /// may be live. They keep using the map they started with. Like C,
    /// this fails with `EINVAL` while this process has a write transaction
    /// active.
    ///
    /// This is also the way to adopt a larger size after another process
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

    /// `true` if the environment uses a lock file. It is `false` with
    /// [`EnvironmentFlags::NO_LOCK`]. It is also `false` for a read-only
    /// environment whose lock file could not be created because the file
    /// system is read-only (`EROFS`), which C allows.
    pub fn has_lock_file(&self) -> bool {
        self.lock_region().is_some()
    }

    /// Returns the number of read transactions of this process that pin a
    /// snapshot in the in-memory reader table. An environment without a
    /// lock file has that table, see [`Environment::has_lock_file`].
    /// Returns `None` with a lock file, whose table
    /// [`Environment::reader_list`] shows.
    ///
    /// Without a lock file the read transactions of this process are
    /// tracked in memory. So its write transactions never reuse pages that
    /// they read. C does not track them, because `MDB_NOLOCK` leaves that
    /// to the caller.
    ///
    /// Every `NO_LOCK` handle of the data file in the process shares the
    /// table, like the writer lock. Each handle may be opened with its own
    /// `Environment`. So this counts the read transactions of all of them.
    ///
    /// Other processes are not covered. With `NO_LOCK`, keeping them away
    /// while this one writes is the job of the caller, as in C.
    ///
    /// The functions that report C's lock-file table report what C does
    /// without one. They are [`Environment::info`],
    /// [`Environment::reader_list`] and [`Environment::reader_check`].
    pub fn in_memory_readers(&self) -> Option<usize> {
        self.local_shared().map(|local| local.readers.active())
    }

    /// `mdb_env_get_fd`-like access to the data file.
    pub fn data_file(&self) -> &File {
        &self.data_file
    }

    /// The active reader slots (`mdb_reader_list`). The list is empty if
    /// the environment has no lock file (`NO_LOCK`). C prints `(no reader
    /// locks)` then, see [`Environment::in_memory_readers`]. Use
    /// [`format_reader_list`](crate::core::format_reader_list) for C's text.
    pub fn reader_list(&self) -> Result<Vec<ReaderInfo>> {
        Ok(self
            .lock_region()
            .map_or_else(Vec::new, |l| l.reader_list()))
    }

    /// `mdb_reader_check`: clears the reader slots of dead processes and
    /// returns how many were cleared. It is 0 without a lock file, as in
    /// C. The in-memory table has no dead readers.
    pub fn reader_check(&self) -> Result<usize> {
        match self.lock_region() {
            Some(l) => l.reader_check(),
            None => Ok(0),
        }
    }

    /// `mdb_set_compare`: uses `cmp` to order the keys of `db`, or the
    /// default again with `None`. This holds for transactions that start
    /// using the handle after this call. A C process that shares the
    /// environment must use the same order.
    pub fn set_compare(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()> {
        self.dbis.set_comparator(db, cmp, false)
    }

    /// `mdb_set_dupsort`: as [`Self::set_compare`] for duplicate data items.
    pub fn set_dupsort(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()> {
        self.dbis.set_comparator(db, cmp, true)
    }
}

/// `rlmdb_sniff_format`: returns the data-file format of the environment
/// at `path`. `path` is a directory, or the data file with
/// [`NO_SUB_DIR`](EnvironmentFlags::NO_SUB_DIR).
///
/// The format is read from the magic and version of the first meta page.
/// The environment is not opened and its lock file is not touched.
///
/// * `None` if there is no data file yet or it is empty. Opening creates
///   a new environment then.
/// * `MDB_VERSION_MISMATCH` for the version 2 files of lmdb-js prerelease
///   builds.
/// * `MDB_INVALID` for anything else that is not an LMDB data file.
///
/// The file is not validated beyond that. Opening it may still fail.
pub fn sniff_format(path: impl AsRef<Path>, flags: EnvironmentFlags) -> Result<Option<Format>> {
    let no_sub_dir = flags.bits() & MDB_NOSUBDIR != 0;
    let (data_path, _) = file_names(path.as_ref(), no_sub_dir);
    sniff_data_file(&data_path)
}

/// [`sniff_format`] of the data file `data_path`. A missing file is a new
/// environment.
fn sniff_data_file(data_path: &Path) -> Result<Option<Format>> {
    let file = match File::open(data_path) {
        Ok(f) => f,
        Err(e) if os::is_missing(&e, data_path) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let found = sniff_file(&file);
    // The name may lead to the lock file of an environment that is open in
    // this process. Closing it would drop the record locks of that
    // environment.
    crate::core::registry::dispose(file);
    found
}

/// [`sniff_format`] of the open data file `file`.
fn sniff_file(file: &File) -> Result<Option<Format>> {
    let mut head = [0u8; SNIFF_LEN];
    let n = os::read_at(file, &mut head, 0)?;
    Ok(meta::sniff_format(&head[..n]).map_err(MdbError::from)?)
}

/// Opens the data file `data_path` read-only, with the options of the data
/// file of a read-only environment. Returns `None` if it does not exist.
fn open_existing(data_path: &Path, mode: u32) -> Result<Option<File>> {
    match os::env_file_options(OpenOptions::new().read(true), mode).open(data_path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if os::is_missing(&e, data_path) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Returns the format to open with.
///
/// * An existing file has the format `found`. It must be the one
///   `requested`, if any. Otherwise the result is `MDB_VERSION_MISMATCH`,
///   because there is no conversion in place.
/// * A new file gets the requested format, or else what `defaults` says.
///
/// The defaults never apply to an existing file.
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

/// The kill switch of the environment variables of rlmdb. If
/// `RLMDB_IGNORE_ENV` is set to anything but the empty string, no other
/// `RLMDB_*` variable is read.
///
/// That holds whatever the program asked for with
/// [`EnvironmentBuilder::read_environment`], which is on by default in the
/// C API. This variable is the only one that is read before that decision.
pub const IGNORE_ENV: &str = "RLMDB_IGNORE_ENV";

/// The environment variables of rlmdb as one open sees them. There are
/// none unless the builder reads them and [`IGNORE_ENV`] is unset or
/// empty. Each is read with `secure_getenv` semantics
/// ([`os::secure_var`]).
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
/// stray variable in the environment of a service silently creates LMDB
/// 1.0 files that C LMDB 0.9 cannot open. So programs and deployments
/// should prefer [`EnvironmentBuilder::format`] and
/// [`set_default_format`].
///
/// It is read at every open of a new environment whose builder reads the
/// environment variables ([`EnvironmentBuilder::read_environment`]). That
/// is off by default in Rust, and on in the C API and the tools.
/// [`IGNORE_ENV`] turns it off everywhere.
///
/// A value other than `0.9` or `1.0` is ignored. It is never an error.
pub const DEFAULT_FORMAT_ENV: &str = "RLMDB_DEFAULT_FORMAT";

/// The process default of [`set_default_format`]. It is 0 for none, or
/// else the [`format_code`].
static PROCESS_DEFAULT_FORMAT: AtomicU8 = AtomicU8::new(0);

/// The value [`PROCESS_DEFAULT_FORMAT`] stores for `format`.
const fn format_code(format: Format) -> u8 {
    match format {
        Format::V09 => 9,
        Format::V10 => 10,
    }
}

/// `rlmdb_set_default_format`: sets the format of new environments of this
/// process that do not ask for one with [`EnvironmentBuilder::format`].
/// `None` removes the process default again.
///
/// It takes precedence over the experimental [`DEFAULT_FORMAT_ENV`]
/// variable, see [`EnvironmentBuilder::new_env_format`].
///
/// An existing data file always keeps its format. The default only decides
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
/// implement, with the error codes of 1.0 (`mdb_env_open2`):
///
/// * Encryption is `MDB_ENV_ENCRYPTION`. It shows as `MDB_ENCRYPT` in the
///   `mm_flags` of meta page 0.
/// * Page checksums are `MDB_BAD_CHECKSUM`. C 1.0 records the checksum
///   size in the last two bytes of page 0. The error is returned if that
///   size is not 0, where C would compare it with its own checksum size.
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

/// `mdb_env_read_header`: reads both meta pages of the format that
/// `layout` describes with `pread`. Returns the one that `pick` picks and
/// the one of page 0, or `None` for an empty file, which is a new
/// environment.
///
/// `pick` picks the newer one, or with `MDB_PREVSNAPSHOT` the older one.
/// On a tie it is page 0 either way, as with C's `prev` argument.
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

/// Makes the data file as long as a map of `len` bytes needs, before the
/// file is mapped. Two cases need that ([`os::map_needs_file_length`]):
///
/// * A writable map, which `write_map` asks for with `MDB_WRITEMAP`. C's
///   `mdb_env_map` sets the length with `ftruncate` or `SetEndOfFile`.
/// * LMDB 0.9 on Windows. C's `mdb_env_map` sets the length there with
///   `SetEndOfFile`, with or without the flag.
///
/// The file is only extended, never shortened. With a lock file, the size
/// is read again and the file is extended while the writer mutex is held.
/// Pages are committed under that mutex. So no page can land past the end
/// that was just read, before the extension.
///
/// C sets the length outright, from a meta page it read earlier. That
/// also shortens a longer file and cuts such pages (`KNOWN_C_BUGS.md` row
/// 57).
///
/// An opener that holds the lock file exclusively has the environment to
/// itself. Without a lock file, other processes are the job of the caller,
/// as in C.
///
/// `newest_txnid` is for [`LockRegion::lock_writer`].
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

/// [`os::extend_file`] to `len`, while holding what `lock` returns. The
/// lock must keep others from committing pages past the end of the file
/// until it is dropped.
///
/// The size that is read before taking the lock only spares taking it. The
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

    /// The race of an opener that extends the data file from a stale size.
    /// While it waits for the writer mutex, another process with a larger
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

    /// Two threads stand for two processes, many times over. One grows the
    /// file past the map size of the other without the lock, as an opener
    /// with a larger map does, and commits a page at its new end under the
    /// lock. The other extends the file to its smaller map size. No commit
    /// may be lost.
    ///
    /// Without the lock a commit is lost only now and then, because the
    /// window is a few instructions wide. The test above catches that
    /// every time.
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
