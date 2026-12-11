//! Write transactions: [`RwTxn`] and [`RwCursor`].
//!
//! # Life cycle
//!
//! Each step names its C function and the line in mdb.c.
//!
//! **Begin.** [`Environment::begin_rw_txn`] is `mdb_txn_begin` with the
//! write branch of `mdb_txn_renew0` (line 2758):
//!
//! 1. Lock the in-process writer state, see `WriterState`.
//! 2. Lock the shared writer mutex.
//! 3. Take the last committed txnid from the lock file (`mti_txnid`).
//! 4. Read the meta page of that txnid.
//! 5. Start transaction `last + 1` from it.
//!
//! **Changes.** Changes go to owned copies of pages (`super::dirty`).
//! Every read of the transaction sees them, because `TxnCore::page` looks
//! there first.
//!
//! **Commit.** [`RwTxn::commit`] is `mdb_txn_commit` (line 3791, see
//! `super::commit`):
//!
//! 1. Write the records of the named DBs into the main DB.
//! 2. Save the free list.
//! 3. Write the dirty pages.
//! 4. Sync.
//! 5. Write the meta page.
//! 6. Publish the txnid.
//!
//! [`RwTxn::prepare`] is LMDB 1.0's `mdb_txn_prepare`. It does all but the
//! last two steps. [`PreparedTxn::commit`](crate::core::PreparedTxn::commit)
//! does those later.
//!
//! **Abort.** [`RwTxn::abort`], or dropping the transaction, is
//! `mdb_txn_abort` and `mdb_txn_end`. It discards the dirty pages, closes
//! the handles of databases that the transaction created, and unlocks.
//!
//! **Nested transactions.** [`RwTxn::begin_nested_txn`] is `mdb_txn_begin`
//! with a parent, see `super::nested`. The changes of the child
//! transaction become those of the parent when it commits. They vanish
//! when it aborts.
//!
//! **Spilling.** When the dirty list approaches `MDB_IDL_UM_MAX` pages,
//! some dirty pages are written to the data file early (`mdb_page_spill`,
//! see `super::spill`). So transactions of any size can commit.
//!
//! # Threads
//!
//! An `RwTxn` is `!Send`. On Linux the writer mutex is a pthread mutex
//! that the locking thread owns. So the transaction must end on the
//! thread that began it.

use std::sync::{Arc, MutexGuard};

use crate::cmp::{CmpFn, Comparator};
use crate::consts::*;
use crate::core::cursor::C_SUB;
use crate::core::cursor_put::{PutData, MDB_NOSPILL};
use crate::core::dbi::{
    db_name_key, name_id, Dbi, DbiRegistry, DbiSlot, NamedDb, TxnDb, DB_DIRTY, DB_NEW, DB_STALE,
    DB_USRVALID, DB_VALID,
};
use crate::core::dirty::{DirtyPages, PagePool, PageSlot};
use crate::core::env::{Environment, WriterState};
use crate::core::nested::{End, Nested};
use crate::core::reader::LockRegion;
use crate::core::ro_cursor::{CursorOp, Entry, RoCursor};
use crate::core::txn::{Transaction, TxnCore};
use crate::core::wcursor::{read_cursors, step_in_place, write_back, Arena, CRef};
use crate::core::Stat;
use crate::error::{Error, MdbError, Result};
use crate::flags::{DatabaseFlags, WriteFlags};
use crate::format::Db;
use crate::idl::Idl;

/// `MDB_TXN_FINISHED`: the transaction ended.
pub(crate) const TXN_FINISHED: u32 = 0x01;
/// `MDB_TXN_ERROR`: an operation failed half-way. Only abort is allowed.
pub(crate) const TXN_ERROR: u32 = 0x02;
/// `MDB_TXN_DIRTY`: the commit must write a meta page, also without dirty
/// pages.
pub(crate) const TXN_DIRTY: u32 = 0x04;
/// `MDB_TXN_SPILLS`: the transaction or a parent spilled pages.
pub(crate) const TXN_SPILLS: u32 = 0x08;
/// `MDB_TXN_HAS_CHILD`: a nested transaction is active.
pub(crate) const TXN_HAS_CHILD: u32 = 0x10;
/// `MDB_TXN_BLOCKED`: most operations are illegal.
pub(crate) const TXN_BLOCKED: u32 = TXN_FINISHED | TXN_ERROR | TXN_HAS_CHILD;

/// The part of `MDB_txn` that only write transactions use. It also holds
/// the free-page state that C keeps in `MDB_env` while a writer runs
/// (`me_pghead`, `me_pglast`).
#[derive(Debug, Default)]
pub(crate) struct WriteState {
    /// `mt_flags` (`TXN_*`).
    pub(crate) flags: u32,
    /// `mt_free_pgs`: pages this transaction stopped using. The list is
    /// unsorted until `mdb_freelist_save` writes it under the id of this
    /// transaction.
    pub(crate) free_pgs: Idl,
    /// `mt_loose_pgs`: dirty pages that this transaction freed again.
    /// `mdb_page_alloc` reuses them first, the last freed one first. They
    /// stay in the dirty list, marked `P_LOOSE`.
    pub(crate) loose: Vec<u64>,
    /// `mt_dirty_room`: how many more pages may become dirty.
    pub(crate) dirty_room: usize,
    /// `me_pghead`: pages reclaimed from the free DB, in descending order.
    /// It is `None` until the first record is read. That is C's `NULL`,
    /// which some code tests.
    pub(crate) pghead: Option<Idl>,
    /// `me_pglast`: id of the last free DB record merged into `pghead`.
    pub(crate) pglast: u64,
    /// `me_pgoldest`, copied from the environment for the transaction.
    pub(crate) pg_oldest: u64,
    /// `me_pbuf->mp_pad`, copied from the environment for the transaction,
    /// see `WriterState::pbuf_pad`. It is handed back when the transaction
    /// ends, committed or not. C's scratch page keeps it the same way.
    pub(crate) pbuf_pad: u16,
    /// The cursors of this transaction (`mt_cursors`).
    pub(crate) cursors: Arena,
    /// The main DB record of the snapshot that a top-level transaction
    /// began on. It tells which named DBs exist again after an abort.
    pub(crate) base_main: Option<Db>,
    /// `mm_mapsize` of the meta page that a top-level transaction began
    /// from. `mdb_env_write_meta` needs it.
    pub(crate) base_mapsize: u64,
    /// The txnid that a top-level transaction began with, or `None`.
    ///
    /// It is set if the free-list save split the pages it freed over
    /// several records. The transaction then commits under a higher txnid.
    /// This is the feature `split-freelist`, see
    /// `RwTxn::save_split_free_pgs`.
    pub(crate) split_from: Option<u64>,
    /// Handles that `drop_db` closed in this transaction or in its
    /// committed children.
    ///
    /// Each entry holds the slot index, the slot of the environment and
    /// its sequence number before the close. With these, a nested
    /// transaction that aborts can reopen the handles.
    pub(crate) dropped: Vec<(usize, DbiSlot, u32)>,
    /// Spare byte buffers for the temporary pages and node data of puts
    /// and splits, see [`RwTxn::take_scratch`]. C uses `me_pbuf` and stack
    /// buffers for these. A nested transaction borrows them.
    pub(crate) scratch: Vec<Vec<u8>>,
    /// The pages that `RwTxn::page_flush` writes at commit, each with page
    /// number, slot and bytes. The list is kept so that its memory is
    /// reused.
    pub(crate) flush: Vec<(u64, PageSlot, usize)>,
}

/// How many spare buffers [`WriteState::scratch`] keeps. A `DUPSORT` put
/// needs two. Splitting a leaf and its parent needs two each. This is
/// enough for a put that does both.
const SCRATCH_BUFS: usize = 8;

/// How many entries the lists of a [`SpareTxn`] keep room for. The
/// allocations of an ordinary transaction are kept. Those of a huge one,
/// with more pages than this, go back to the allocator.
const SPARE_ENTRIES: usize = 4096;

/// How many cursor slots a [`SpareTxn`] keeps.
const SPARE_CURSORS: usize = 16;

/// The containers of a top-level write transaction. The environment keeps
/// them between write transactions (`WriterState::spare`, under the
/// writer lock).
///
/// [`RwTxn::begin`] takes them. The end of the transaction empties them
/// and gives them back. So the next write transaction fills the same
/// memory and does not allocate it again. Before this, a small
/// transaction allocated a dozen vectors and freed them again.
///
/// C allocates its write transaction once per environment, with its dirty
/// list and free list (`me_txn0`, `me_dirty_list`, `me_free_pgs`). The
/// dirty list brings its spare page buffers, which are C's `me_dpages`.
///
/// What is kept is bounded:
///
/// * Lists keep room for up to `SPARE_ENTRIES` entries.
/// * The cursor arena keeps up to `SPARE_CURSORS` slots.
/// * The page buffers follow the policy of the page pool
///   (`PagePool::trim`).
#[derive(Debug, Default)]
pub(crate) struct SpareTxn {
    /// The DBI table (`TxnCore::dbs`).
    dbs: Vec<TxnDb>,
    /// The dirty list, empty, with its spare page buffers.
    dirty: DirtyPages,
    /// `mt_free_pgs`.
    free_pgs: Idl,
    /// `mt_loose_pgs`.
    loose: Vec<u64>,
    /// The cursor arena, every slot free.
    cursors: Arena,
    /// The scratch buffers of puts and splits.
    scratch: Vec<Vec<u8>>,
    /// The list of pages to write at commit.
    flush: Vec<(u64, PageSlot, usize)>,
}

impl SpareTxn {
    /// Nothing kept yet, for an environment with pages of `page_size`
    /// bytes.
    pub(crate) fn new(page_size: usize) -> SpareTxn {
        let mut dirty = DirtyPages::new();
        dirty.give_pool(PagePool::new(page_size));
        SpareTxn {
            dirty,
            ..SpareTxn::default()
        }
    }
}

/// Wraps a write transaction for an operation that changes it. If the
/// operation panics, the transaction is marked failed (`MDB_TXN_ERROR`).
///
/// A user comparator can panic (`set_compare`, `set_dupsort`). The tree
/// may then be half changed. Dropping the guard while unwinding sets the
/// mark. A caller that catches the panic can then only abort. A commit
/// fails with `MdbError::BadTxn`.
pub(crate) struct FailOnPanic<'a, 'env>(pub(crate) &'a mut RwTxn<'env>);

impl Drop for FailOnPanic<'_, '_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.w.flags |= TXN_ERROR;
        }
    }
}

impl<'env> std::ops::Deref for FailOnPanic<'_, 'env> {
    type Target = RwTxn<'env>;
    fn deref(&self) -> &RwTxn<'env> {
        self.0
    }
}

impl std::ops::DerefMut for FailOnPanic<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

/// The writer locks that a write transaction holds.
/// [`Environment::rollback`] holds them too.
///
/// * With a lock file: the in-process writer state of its handle and the
///   shared writer mutex.
/// * With `MDB_NOLOCK`: the in-process writer state of its handle and the
///   writer lock of every handle of the data file in the process.
///
/// Dropping it unlocks in the reverse order. `Drop` runs first, then the
/// fields are dropped in their order.
pub(crate) struct WriterLock<'env> {
    state: MutexGuard<'env, WriterState>,
    /// With `NO_LOCK`, the in-process writer lock of the file
    /// (`registry::LocalShared`). It is only held.
    _file: Option<MutexGuard<'env, ()>>,
    shared: Option<&'env LockRegion>,
}

impl<'env> WriterLock<'env> {
    /// Takes the writer locks of `env`. It waits for other writers of this
    /// process and, with a lock file, of other processes.
    ///
    /// The locks are taken in this order:
    ///
    /// 1. Without a lock file, the writer lock of every handle of the file
    ///    in this process.
    /// 2. The writer state of the handle.
    /// 3. The shared writer mutex (`LOCK_MUTEX(env->me_wmutex)`).
    pub(crate) fn acquire(env: &'env Environment) -> Result<WriterLock<'env>> {
        let file = env.local_shared().map(|l| l.lock_writer());
        let state = env.lock_writer_state();
        let shared = env.lock_region();
        if let Some(lock) = shared {
            lock.lock_writer(|| env.published_meta().map(|m| m.txnid))?;
        }
        Ok(WriterLock {
            state,
            _file: file,
            shared,
        })
    }
}

impl Drop for WriterLock<'_> {
    fn drop(&mut self) {
        if let Some(lock) = self.shared {
            lock.unlock_writer();
        }
    }
}

/// A read-write transaction (`MDB_txn` without `MDB_RDONLY`).
///
/// Only one top-level write transaction exists per environment at a time,
/// across all processes. It ends with [`commit`](RwTxn::commit),
/// [`abort`](RwTxn::abort) or a drop, which aborts.
///
/// All read operations of [`Transaction`] work, and they see the changes
/// of the transaction itself. A nested transaction
/// ([`RwTxn::begin_nested_txn`]) is an `RwTxn` too.
///
/// It must end on the thread that began it, so it is not `Send`:
///
/// ```compile_fail
/// fn assert_send<T: Send>() {}
/// assert_send::<rlmdb::RwTxn<'static>>();
/// ```
pub struct RwTxn<'env> {
    pub(crate) core: TxnCore<'env>,
    pub(crate) w: WriteState,
    /// The writer locks (top-level transactions only).
    lock: Option<WriterLock<'env>>,
    /// The parent of a nested transaction and what ending it needs.
    pub(crate) nested: Option<Nested<'env>>,
}

impl std::fmt::Debug for RwTxn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RwTxn")
            .field("txnid", &self.core.txnid)
            .field("depth", &self.w.cursors.depth())
            .field("dirty_pages", &self.core.dirty.len())
            .field("spilled_pages", &self.core.spilled.len())
            .field("flags", &self.w.flags)
            .finish()
    }
}

/// A cursor handle of a write transaction, for the handle-based cursor API
/// ([`RwTxn::open_cursor`] and the functions next to it). The C API binds
/// that API.
///
/// A stale handle is rejected with `EINVAL`. That is a handle that was
/// closed, or one of another transaction.
///
/// A handle names three things:
///
/// * The cursor arena of the transaction, by an identity that no other
///   transaction of the process shares. A nested transaction shares the
///   arena of its parent, so the handles of the parent work through it.
/// * The slot in the arena.
/// * The generation of the slot, which changes when the cursor is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CursorId {
    arena: u64,
    slot: u32,
    gen: u32,
}

/// Refuses `MDB_RESERVE` for an `MDB_DUPSORT` database. `db_flags` are the
/// flags of the database.
///
/// The combination is documented as not allowed. C does not check it and
/// misbehaves.
fn check_reserve(db_flags: u16, flags: u32) -> Result<()> {
    if flags & MDB_RESERVE != 0 && u32::from(db_flags) & MDB_DUPSORT != 0 {
        return Err(Error::einval());
    }
    Ok(())
}

/// Where the data of a put landed (for `MDB_RESERVE`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct DataLoc {
    pub(crate) pgno: u64,
    pub(crate) start: usize,
    pub(crate) len: usize,
}

impl<'env> RwTxn<'env> {
    /// `mdb_txn_begin(env, NULL, 0)` (see the module documentation).
    pub(crate) fn begin(env: &'env Environment) -> Result<RwTxn<'env>> {
        if env.is_read_only() {
            return Err(Error::errno(libc::EACCES));
        }
        // From here on, dropping `lock` unlocks again.
        let mut lock = WriterLock::acquire(env)?;
        let (last, meta) = match env.lock_region() {
            Some(l) => {
                let t = l.txnid();
                (t, env.read_meta((t & 1) as usize)?)
            }
            None => {
                // With PREV_SNAPSHOT this is the older meta page, as in C.
                //
                // Name it in the state that the handles of the file in
                // this process share. That is where `mti_txnid` would be.
                // Do so before this transaction reuses any page.
                //
                // Another process may have committed since this process
                // last did. `NO_LOCK` leaves keeping the processes apart
                // to the caller. A reader of ours starts from the txnid it
                // last saw. It must not land on a snapshot whose pages
                // this transaction may reuse.
                //
                // With ordinary commits that cannot happen. The page it
                // copies holds one of the two newest snapshots, and every
                // writer keeps the pages of those.
                //
                // It can happen after a split commit of another process
                // that stopped between its two meta writes. The old
                // snapshot on that page is then several txnids behind, see
                // `RoTxn::take_snapshot` and
                // `docs/split-freelist-details.md`.
                let m = env.pick_meta()?;
                if let Some(local) = env.local_shared() {
                    local.set_txnid(m.txnid);
                }
                (m.txnid, m)
            }
        };
        // The spare containers and page buffers of the environment belong
        // to the transaction until it ends.
        let mut spare = lock
            .state
            .spare
            .take()
            .unwrap_or_else(|| SpareTxn::new(env.page_size()));
        let mut core = TxnCore::new(env, std::mem::take(&mut spare.dbs));
        if let Err(e) = core.set_snapshot(last.wrapping_add(1), &meta) {
            spare.dbs = std::mem::take(core.dbs.get_mut());
            lock.state.spare = Some(spare);
            return Err(e);
        }
        core.dirty = spare.dirty;
        // With MDB_WRITEMAP the dirty pages are pages of the map. C's
        // `mdb_page_alloc` takes `me_map + pgno * psize` then. C 1.0 also
        // keeps no dirty list with the flag. So it never runs out of room
        // and never spills.
        let write_map = env.write_map();
        if write_map {
            core.dirty
                .use_map(Some((Arc::clone(&core.map), env.page_size())));
        }
        let dirty_room = if write_map && !env.layout().spills_with_write_map() {
            usize::MAX / 2
        } else {
            env.dirty_limit()
        };
        let pg_oldest = match env.local_shared() {
            Some(local) => local.pg_oldest(),
            None => lock.state.pg_oldest,
        };
        let pbuf_pad = lock.state.pbuf_pad;
        Ok(RwTxn {
            core,
            w: WriteState {
                dirty_room,
                pg_oldest,
                pbuf_pad,
                free_pgs: spare.free_pgs,
                loose: spare.loose,
                cursors: spare.cursors,
                scratch: spare.scratch,
                flush: spare.flush,
                base_main: Some(meta.dbs[MAIN_DBI as usize]),
                base_mapsize: meta.map_size,
                ..WriteState::default()
            },
            lock: Some(lock),
            nested: None,
        })
    }

    /// Assembles a nested transaction (see `super::nested`).
    pub(crate) fn from_parts(core: TxnCore<'env>, w: WriteState, nested: Nested<'env>) -> Self {
        RwTxn {
            core,
            w,
            lock: None,
            nested: Some(nested),
        }
    }

    /// `mdb_txn_end`. For a top-level write transaction:
    ///
    /// 1. Export or close the handles of databases that this transaction
    ///    created (`mdb_dbis_update`). `keep` says which.
    /// 2. Drop the dirty pages and cursors.
    /// 3. Unlock.
    ///
    /// A nested transaction hands its state back to its parent instead.
    pub(crate) fn end(&mut self, keep: bool) {
        if self.w.flags & TXN_FINISHED != 0 {
            return;
        }
        if self.nested.is_some() {
            self.end_nested(if keep { End::Commit } else { End::Abort });
            return;
        }
        // A nested transaction that was leaked with `mem::forget`, at any
        // depth, took the dirty list with the page pool of the
        // environment. It also took the tables of the databases created
        // below this transaction. It cannot have committed, so `keep` is
        // false.
        let leaked_child = self.w.flags & TXN_HAS_CHILD != 0;
        let registry = &self.core.env.dbis;
        for (i, e) in self
            .core
            .dbs
            .get_mut()
            .iter()
            .enumerate()
            .skip(CORE_DBS as usize)
        {
            if e.state & DB_NEW != 0 {
                registry.finish_new(i, keep, e.db.flags);
            }
        }
        if leaked_child {
            registry.close_unpublished();
        }
        self.w.cursors.clear();
        self.core.dirty.clear();
        self.core.spilled.clear();
        if !keep {
            if let Some(main) = self.w.base_main {
                self.close_vanished_handles(main, None);
            }
        }
        self.w.free_pgs.clear();
        self.w.loose.clear();
        self.w.pghead = None;
        self.w.pglast = 0;
        self.w.flags = TXN_FINISHED;
        if let Some(mut lock) = self.lock.take() {
            match self.core.env.local_shared() {
                Some(local) => local.set_pg_oldest(self.w.pg_oldest),
                None => lock.state.pg_oldest = self.w.pg_oldest,
            }
            lock.state.pbuf_pad = self.w.pbuf_pad;
            // The dirty list that is left after a leak keeps no buffers.
            // The next transaction had better start afresh.
            if !leaked_child {
                lock.state.spare = Some(self.spare());
            }
        }
    }

    /// Returns the emptied containers of this top-level transaction, for
    /// the environment to keep, see [`SpareTxn`].
    fn spare(&mut self) -> SpareTxn {
        let mut dirty = std::mem::take(&mut self.core.dirty);
        dirty.recycle(SPARE_ENTRIES);
        let mut dbs = std::mem::take(self.core.dbs.get_mut());
        dbs.clear();
        let mut free_pgs = std::mem::take(&mut self.w.free_pgs);
        free_pgs.clear();
        free_pgs.shrink_to(SPARE_ENTRIES);
        let mut loose = std::mem::take(&mut self.w.loose);
        loose.clear();
        loose.shrink_to(SPARE_ENTRIES);
        let mut cursors = std::mem::take(&mut self.w.cursors);
        if cursors.len() > SPARE_CURSORS {
            cursors = Arena::default();
        }
        let mut flush = std::mem::take(&mut self.w.flush);
        flush.clear();
        flush.shrink_to(SPARE_ENTRIES);
        SpareTxn {
            dbs,
            dirty,
            free_pgs,
            loose,
            cursors,
            scratch: std::mem::take(&mut self.w.scratch),
            flush,
        }
    }

    /// Closes the handles that name a database which does not exist after
    /// an abort.
    ///
    /// It runs after the abort, when the pages of this transaction are
    /// already dropped. Reads then see the state that the transaction
    /// reverts to. `main` is the main DB record of that state.
    ///
    /// C closes only the handles of databases that the transaction created
    /// (`DB_NEW`). Take a database that the transaction, or a committed
    /// child, created after the first handle was closed (`drop_db`), and a
    /// handle that the transaction opened for it. In C that handle would
    /// stay open and refer to nothing, and `create_db` would return it
    /// (`KNOWN_C_BUGS.md` row 19).
    ///
    /// # Nested transactions
    ///
    /// A nested transaction reverts to the state of its parent. `parent`
    /// is the DB table of the parent, and `None` for a top-level
    /// transaction.
    ///
    /// The parent may have a live view of a database under the same
    /// registration ([`TxnDb::is_live_view`]). That database is the
    /// parent's, so its handle is kept without a lookup, as C keeps it.
    ///
    /// That is more than a saved search. The main DB can be out of order,
    /// after a comparator changed between opens or in a damaged file. A
    /// search could then miss a database that the parent changed. Closing
    /// its handle would make the commit of the parent fail with
    /// `MDB_BAD_DBI`. Or, once a new database took the slot, it would lose
    /// the changes of the parent to it and leak its pages, where C writes
    /// them.
    ///
    /// Every other handle is still looked up, also one registered before
    /// the child began. Its database may have been deleted by another
    /// process. Row 19 says what remains of the difference to C.
    pub(crate) fn close_vanished_handles(&mut self, main: Db, parent: Option<&[TxnDb]>) {
        let registry = &self.core.env.dbis;
        let candidates: Vec<usize> = self
            .core
            .dbs
            .get_mut()
            .iter()
            .enumerate()
            .skip(CORE_DBS as usize)
            .filter(|(i, e)| {
                e.state & DB_VALID != 0
                    && e.state & DB_NEW == 0
                    && e.seq == registry.seq_of(*i)
                    && !parent
                        .and_then(|p| p.get(*i))
                        .is_some_and(|pe| pe.is_live_view(e.seq))
            })
            .map(|(i, _)| i)
            .collect();
        if candidates.is_empty() {
            return;
        }
        self.core.dbs.get_mut()[MAIN_DBI as usize].db = main;
        for i in candidates {
            let Some(name) = registry.name_of(i) else {
                continue;
            };
            if !matches!(self.core.find_named_db(&name), Ok(NamedDb::Found(_))) {
                registry.close(Dbi(i as u32));
            }
        }
    }

    /// `mdb_txn_abort`: discard all changes. Same as dropping the
    /// transaction.
    pub fn abort(self) {}

    /// Discards all changes as [`abort`](RwTxn::abort) does, but leaves the
    /// writer mutex of the lock file locked. For the C API only; not part
    /// of the API.
    ///
    /// The C API lets a program end a top-level write transaction on
    /// another thread than the one that began it. On some systems the
    /// writer mutex belongs to the thread that locked it (a robust pthread
    /// mutex, a Windows mutex), and no other thread may unlock it. There
    /// the mutex stays held by the thread that began the transaction, as
    /// it does in C after an end on the wrong thread.
    ///
    /// The writer lock inside the process is released as usual.
    ///
    /// A Rust program cannot get into this situation, because an `RwTxn`
    /// is `!Send`.
    #[doc(hidden)]
    pub fn abort_leaving_writer_mutex(mut self) {
        if let Some(lock) = &mut self.lock {
            lock.shared = None;
        }
    }

    /// `mdb_txn_commit`: makes all changes visible to new transactions,
    /// and durable unless `NO_SYNC` is set. On failure the transaction is
    /// aborted, and nothing changes on disk that a reader could see.
    ///
    /// A nested transaction makes its changes part of the parent. Nothing
    /// is written. If it failed earlier (`MdbError::BadTxn`), it is
    /// aborted instead, and the parent is marked failed too, as in C.
    ///
    /// A transaction whose nested transaction was leaked with
    /// `mem::forget` fails with `MdbError::BadTxn`, at any depth. So do
    /// its ancestors, see [`RwTxn::begin_nested_txn`].
    pub fn commit(mut self) -> Result<()> {
        if self.nested.is_some() {
            if let Err(e) = self.check_usable() {
                self.end_nested(End::Failed);
                return Err(e);
            }
            self.end_nested(End::Commit);
            return Ok(());
        }
        let rc = self.commit0();
        self.end(rc.is_ok());
        rc
    }

    /// Returns an empty buffer for temporary bytes, such as a sub-page
    /// being built or a copy of a page being split.
    ///
    /// The buffer belongs to the caller, so it cannot alias a page. Give
    /// it back with [`RwTxn::give_scratch`] when done. The next operation
    /// then reuses its memory and does not allocate.
    pub(crate) fn take_scratch(&mut self) -> Vec<u8> {
        self.w.scratch.pop().unwrap_or_default()
    }

    /// Returns a buffer from [`RwTxn::take_scratch`] for reuse.
    pub(crate) fn give_scratch(&mut self, mut buf: Vec<u8>) {
        if buf.capacity() > 0 && self.w.scratch.len() < SCRATCH_BUFS {
            buf.clear();
            self.w.scratch.push(buf);
        }
    }

    /// The state check of every operation and of the commit, nested or
    /// not. Returns `MdbError::BadTxn` if a flag of `MDB_TXN_BLOCKED` is
    /// set.
    ///
    /// The error flag is set when an operation failed half-way, with
    /// `MapFull`, `TxnFull`, an I/O error or the like. The operation may
    /// have left a tree half changed, so the transaction can only be
    /// aborted.
    ///
    /// `TXN_HAS_CHILD` can only be set here if a nested transaction was
    /// leaked with `mem::forget`, because a live one borrows this
    /// transaction. Its pages went with it.
    ///
    /// The function is public for a caller whose own argument checks come
    /// after it in C. The C API's `mdb_cursor_get` checks its operation
    /// after it.
    pub fn check_usable(&self) -> Result<()> {
        if self.w.flags & TXN_BLOCKED != 0 {
            return Err(MdbError::BadTxn.into());
        }
        Ok(())
    }

    /// Marks the transaction failed (`MDB_TXN_ERROR`) after a put or
    /// delete failed with `e`, unless `e` is a clean error. A failed
    /// transaction may only be aborted.
    ///
    /// A clean error is one that is returned before anything changed, or
    /// with the change complete. After any other error the tree may be
    /// half changed.
    ///
    /// C sets the flag on these paths too, or, on a corrupt page, asserts
    /// or crashes. Some Rust paths that detect a corrupt page part-way
    /// through once did not set it.
    pub(crate) fn fail_unless_clean(&mut self, e: &Error) {
        let clean = matches!(
            e,
            Error::Mdb(
                MdbError::KeyExist
                    | MdbError::NotFound
                    | MdbError::BadValSize
                    | MdbError::Incompatible
                    | MdbError::BadTxn
                    | MdbError::BadDbi
            )
        ) || e.to_err_code() == libc::EINVAL;
        if !clean {
            self.w.flags |= TXN_ERROR;
        }
    }

    /// `TXN_DBI_EXIST(txn, dbi, DB_USRVALID)` for a write operation, then
    /// the stale-record refresh of `mdb_cursor_init`. Returns the
    /// persistent flags of the record. They are resolved once for the
    /// whole operation.
    fn user_dbi(&self, db: Dbi) -> Result<u16> {
        self.core.check_dbi(db, DB_USRVALID)?;
        self.check_usable()?;
        Ok(self.core.fresh_order(db)?.0)
    }

    // --- databases ---------------------------------------------------------------

    /// `mdb_dbi_open` (mdb.c line 9955) in a write transaction. Returns
    /// the handle of database `name`, where `None` is the main DB.
    ///
    /// The database is created if it does not exist and `flags` contains
    /// [`DatabaseFlags::CREATE`]. It gets the persistent bits of `flags`.
    /// For the main DB, persistent flags are added to its record and
    /// committed.
    ///
    /// # Errors
    ///
    /// The errors are C's:
    ///
    /// * `MDB_NOTFOUND` if the database does not exist and `CREATE` is not
    ///   given.
    /// * `MDB_DBS_FULL`.
    /// * `MDB_INCOMPATIBLE` if the name holds plain data, or if the main
    ///   DB is `DUP_SORT` or `INTEGER_KEY` and so cannot hold names.
    /// * `EINVAL` for unknown flags.
    ///
    /// # When the handle is valid
    ///
    /// A database created here becomes visible to the handles of other
    /// transactions at commit. An abort closes its handle. A handle of an
    /// existing database is valid immediately and stays valid, see
    /// [`crate::core::dbi`].
    pub fn create_db(&mut self, name: Option<&str>, flags: DatabaseFlags) -> Result<Dbi> {
        self.create_db_bytes(name.map(str::as_bytes), flags)
    }

    /// [`RwTxn::create_db`] for a name given as bytes. C database names
    /// are arbitrary bytes without NUL, not necessarily UTF-8. A name with
    /// a NUL byte is `EINVAL`.
    pub fn create_db_bytes(&mut self, name: Option<&[u8]>, flags: DatabaseFlags) -> Result<Dbi> {
        let flags = flags.bits();
        if flags & !VALID_FLAGS != 0 {
            return Err(Error::einval());
        }
        self.check_usable()?;
        let Some(name) = name else {
            self.update_main_flags(flags);
            return Ok(Dbi::MAIN);
        };
        let key = db_name_key(self.layout(), name)?;
        let name: &[u8] = &key;
        let env = self.core.env;
        // The registry stays locked until the slot is registered. Nothing
        // below touches the registry, because the main DB is never stale.
        let mut slots = env.dbis.write();
        let mut unused = None;
        for (i, slot) in slots.iter().enumerate().skip(CORE_DBS as usize) {
            match &slot.name {
                None => {
                    unused.get_or_insert(i);
                }
                Some(n) if &**n == name => {
                    drop(slots);
                    if !self.core.adopt_registration(i, name) && flags & MDB_CREATE != 0 {
                        // The database was dropped in this transaction
                        // while the name stayed open elsewhere. Create it
                        // again in this slot.
                        self.recreate_db(i, name, flags)?;
                    }
                    return Ok(Dbi(i as u32));
                }
                Some(_) => {}
            }
        }
        if let Some(dbi) = self.core.reopen_live_view(&mut slots, name) {
            return Ok(dbi);
        }
        if unused.is_none() && slots.len() >= env.dbis.capacity() {
            return Err(MdbError::DbsFull.into());
        }
        let main = self.core.dbs.borrow()[MAIN_DBI as usize];
        if u32::from(main.db.flags) & (MDB_DUPSORT | MDB_INTEGERKEY) != 0 {
            return Err(if flags & MDB_CREATE != 0 {
                MdbError::Incompatible
            } else {
                MdbError::NotFound
            }
            .into());
        }
        let (db, state) = self.find_or_create_named_db(name, flags)?;
        // Got info, register DBI in this txn and the environment.
        let entry = DbiSlot {
            name: Some(name.into()),
            flags: (u32::from(db.flags) & PERSISTENT_FLAGS) as u16,
            valid: state & DB_NEW == 0,
            custom_cmp: None,
            custom_dcmp: None,
        };
        let i = match unused {
            Some(i) => {
                slots[i] = entry;
                i
            }
            None => {
                slots.push(entry);
                slots.len() - 1
            }
        };
        let seq = env.dbis.bump_seq(i);
        let (key_cmp, dup_cmp) = DbiRegistry::comparators(&slots[i], i, db.flags);
        drop(slots);
        self.core.dbs.get_mut()[i] = TxnDb {
            db,
            state,
            seq,
            key_cmp,
            dup_cmp,
            name_id: name_id(name),
        };
        Ok(Dbi(i as u32))
    }

    /// The create branch of `mdb_dbi_open` for a name that is open in slot
    /// `i` although this transaction dropped the database. It stores an
    /// empty record again, if the name is not in the main DB, and takes a
    /// new view of the slot.
    fn recreate_db(&mut self, i: usize, name: &[u8], flags: u32) -> Result<()> {
        let (db, state) = self.find_or_create_named_db(name, flags)?;
        let registry = &self.core.env.dbis;
        let slots = registry.read();
        let (key_cmp, dup_cmp) = DbiRegistry::comparators(&slots[i], i, db.flags);
        drop(slots);
        self.core.dbs.get_mut()[i] = TxnDb {
            db,
            state,
            seq: registry.seq_of(i),
            key_cmp,
            dup_cmp,
            name_id: name_id(name),
        };
        Ok(())
    }

    /// The search and the create branch of `mdb_dbi_open` (mdb.c 0.9 lines
    /// 10020 and 10045, 1.0 lines 12356 and 12381). Returns the record of
    /// database `name` in the main DB, with the state bits of the view.
    ///
    /// If there is no record:
    ///
    /// * Without [`DatabaseFlags::CREATE`] in `flags`, the result is
    ///   `MDB_NOTFOUND`.
    /// * With it, an empty record with the persistent bits of `flags` is
    ///   stored in the main DB (`DB_NEW | DB_DIRTY`).
    ///
    /// # Where the record is put
    ///
    /// As in C, the record is put with the cursor that the search left
    /// where it ended. The put does not search again. Its `mdb_cursor_set`
    /// then starts on that leaf (0.9 line 6187, 1.0 line 8073) and
    /// compares `name` with the first and last keys of the leaf. A name
    /// before the first key goes to index 0 of a root leaf.
    ///
    /// In a main DB that is in order, a new search puts the record there
    /// too. In one out of order it can be another place, and the page must
    /// be C's. A main DB is out of order after a comparator changed
    /// between opens, or in a damaged file.
    fn find_or_create_named_db(&mut self, name: &[u8], flags: u32) -> Result<(Db, u8)> {
        let slot = self.open_slot(MAIN_DBI as usize, true);
        let rc = self.find_or_create_at(CRef::main(slot), name, flags);
        self.close_slot(slot);
        rc
    }

    /// [`RwTxn::find_or_create_named_db`] with the main-DB cursor `mc`.
    fn find_or_create_at(&mut self, mc: CRef, name: &[u8], flags: u32) -> Result<(Db, u8)> {
        match self.read_op(mc, |txn, c, _| txn.find_named_db_at(c, name)) {
            Ok(NamedDb::Found(db)) => return Ok((db, DB_VALID | DB_USRVALID)),
            Ok(NamedDb::Missing) => {}
            Err(e) if e.not_found() => {}
            Err(e) => return Err(e),
        }
        if flags & MDB_CREATE == 0 {
            return Err(MdbError::NotFound.into());
        }
        let db = Db::empty((flags & PERSISTENT_FLAGS) as u16);
        self.put_at(
            mc,
            name,
            PutData::bytes(&db.to_bytes()),
            u32::from(crate::format::node::F_SUBDATA),
        )?;
        Ok((db, DB_NEW | DB_VALID | DB_USRVALID | DB_DIRTY))
    }

    /// `mdb_drop(txn, db, 1)`: deletes database `db` from the environment
    /// and closes its handle.
    ///
    /// * All its pages go on the free list. That includes overflow pages
    ///   and the sub-DBs of a `DUP_SORT` database.
    /// * Its record is removed from the main DB.
    /// * Cursors on it become unpositioned.
    ///
    /// The handle is closed in the environment at once, for every
    /// transaction, whether or not this one commits, as in C. Later use of
    /// it fails with `MdbError::BadDbi`.
    ///
    /// The main DB cannot be deleted. For [`Dbi::MAIN`] this is
    /// [`RwTxn::clear_db`]. The free DB or an unknown handle is `EINVAL`.
    pub fn drop_db(&mut self, db: Dbi) -> Result<()> {
        let dbi = self.drop_checks(db)?;
        self.mdb_drop(dbi, true)
    }

    /// `mdb_drop(txn, db, 0)`: empties database `db`.
    ///
    /// * All its pages go on the free list, as for [`RwTxn::drop_db`].
    /// * Its record is reset to an empty tree with the same flags, and
    ///   written at commit.
    /// * Cursors on it become unpositioned.
    ///
    /// The handle stays valid.
    ///
    /// # The main DB of an environment with named databases
    ///
    /// Emptying it differs between the formats, as between C 0.9 and C
    /// 1.0:
    ///
    /// * LMDB 0.9 removes the records of the named databases but frees
    ///   none of their pages, which leak (`KNOWN_C_BUGS.md` row 21).
    /// * LMDB 1.0 deletes every named database first
    ///   ([`RwTxn::drop_db`]), so their pages are freed. It fails with
    ///   `MdbError::DbisBusy` while a handle of a named database is open
    ///   in the environment. It does not fail so if the main DB is
    ///   `DUP_SORT` or `INTEGER_KEY`, which rules out named databases.
    pub fn clear_db(&mut self, db: Dbi) -> Result<()> {
        let dbi = self.drop_checks(db)?;
        self.mdb_drop(dbi, false)
    }

    /// The argument checks of `mdb_drop` and its `mdb_cursor_open`.
    fn drop_checks(&self, db: Dbi) -> Result<usize> {
        self.core.dbi_entry(db, DB_USRVALID)?;
        self.check_usable()?;
        self.core.fresh_dbi(db, DB_VALID)?;
        Ok(db.0 as usize)
    }

    /// The main-DB branch of `mdb_dbi_open`. It adds persistent flags to
    /// the record of the main DB, and `MDB_TXN_DIRTY` makes sure they get
    /// committed. Then it picks the comparators of the main DB again
    /// (`mdb_default_cmp`).
    fn update_main_flags(&mut self, flags: u32) {
        let f2 = (flags & PERSISTENT_FLAGS) as u16;
        let main = MAIN_DBI as usize;
        let e = &mut self.core.dbs.get_mut()[main];
        if e.db.flags | f2 != e.db.flags {
            e.db.flags |= f2;
            self.w.flags |= TXN_DIRTY;
        }
        let new_flags = e.db.flags;
        let slots = self.core.env.dbis.read();
        let (key_cmp, dup_cmp) = DbiRegistry::comparators(&slots[main], main, new_flags);
        drop(slots);
        let e = &mut self.core.dbs.get_mut()[main];
        e.key_cmp = key_cmp;
        e.dup_cmp = dup_cmp;
    }

    // --- writes --------------------------------------------------------------------

    /// `mdb_put`: stores `data` under `key` in `db`.
    ///
    /// # Flags
    ///
    /// * With [`WriteFlags::NO_OVERWRITE`] the put fails with
    ///   `MdbError::KeyExist` if the key exists.
    /// * With [`WriteFlags::NO_DUP_DATA`] it fails with `KeyExist` if the
    ///   pair exists. This flag is for `DUP_SORT` only.
    /// * With [`WriteFlags::APPEND`] or [`WriteFlags::APPEND_DUP`] the key
    ///   or the data must sort after all existing ones. Otherwise the put
    ///   fails with `KeyExist`.
    ///
    /// Other flags give `EINVAL`. Use [`RwTxn::reserve`] for
    /// `MDB_RESERVE`.
    ///
    /// # Size limits
    ///
    /// The limits are C's. A key has 1 to 511 bytes. The data of a
    /// `DUP_SORT` database has 1 to 511 bytes, and all items have the same
    /// size for `DUP_FIXED`. Anything else is `MdbError::BadValSize`.
    pub fn put(&mut self, db: Dbi, key: &[u8], data: &[u8], flags: WriteFlags) -> Result<()> {
        if flags.bits() & MDB_RESERVE != 0 {
            return Err(Error::einval());
        }
        self.mdb_put(db, key, PutData::bytes(data), flags.bits())
            .map(|_| ())
    }

    /// `mdb_put` with `MDB_RESERVE`: makes room for `len` bytes of data
    /// under `key` and returns them for the caller to fill in. The slice
    /// is valid until the next change in this transaction. The borrow
    /// enforces that.
    ///
    /// Not for `DUP_SORT` databases, which give `EINVAL`, as documented
    /// for C.
    pub fn reserve(
        &mut self,
        db: Dbi,
        key: &[u8],
        len: usize,
        flags: WriteFlags,
    ) -> Result<&mut [u8]> {
        let loc = self.mdb_put(db, key, PutData::reserve(len), flags.bits() | MDB_RESERVE)?;
        let loc = loc.ok_or_else(|| Error::from(MdbError::Corrupted))?;
        self.loc_mut(loc)
    }

    /// `mdb_put` (mdb.c line 9231): a temporary tracked cursor and
    /// `mdb_cursor_put`. Returns where the data went for `MDB_RESERVE`.
    fn mdb_put(
        &mut self,
        db: Dbi,
        key: &[u8],
        data: PutData<'_>,
        flags: u32,
    ) -> Result<Option<DataLoc>> {
        self.core.check_dbi(db, DB_USRVALID)?;
        if flags & !(MDB_NOOVERWRITE | MDB_NODUPDATA | MDB_RESERVE | MDB_APPEND | MDB_APPENDDUP)
            != 0
        {
            return Err(Error::einval());
        }
        self.check_usable()?;
        let (db_flags, dup_order) = self.core.fresh_order(db)?;
        check_reserve(db_flags, flags)?;
        let slot = self.w.cursors.open(db.0 as usize, dup_order, true);
        let c = CRef::main(slot);
        let rc = self.put_at(c, key, data, flags);
        let loc = match rc {
            Ok(_) if flags & MDB_RESERVE != 0 => self.data_loc(c).map(Some),
            Ok(_) => Ok(None),
            Err(e) => Err(e),
        };
        self.close_slot(slot);
        loc
    }

    /// Returns the location of the data of the node under cursor `c`.
    /// After a put that is the item just written. The data is inline in a
    /// dirty leaf, or on its overflow pages.
    pub(crate) fn data_loc(&self, c: CRef) -> Result<DataLoc> {
        let page = self.top_page(c)?;
        let ki = self.cur(c).ki_top();
        let node = page.node(ki).ok_or(MdbError::Corrupted)?;
        let l = page.layout();
        if node.is_bigdata() {
            return Ok(DataLoc {
                pgno: node.overflow_pgno().ok_or(MdbError::Corrupted)?,
                // METADATA(omp): the data follows the page header.
                start: l.page_hdr,
                len: node.data_size(),
            });
        }
        let range = crate::core::page_ops::node_data_range(l, page.bytes(), ki)
            .ok_or(MdbError::Corrupted)?;
        Ok(DataLoc {
            pgno: self.cur(c).pg_top(),
            start: range.start,
            len: range.len(),
        })
    }

    /// The bytes at a [`DataLoc`] (in a dirty page).
    pub(crate) fn loc_mut(&mut self, loc: DataLoc) -> Result<&mut [u8]> {
        self.dirty_mut(loc.pgno)?
            .get_mut(loc.start..loc.start + loc.len)
            .ok_or_else(|| MdbError::Corrupted.into())
    }

    /// `mdb_del`: deletes `key` from `db`. For a `DUP_SORT` database it
    /// deletes only the pair `key`/`data` if `data` is given, and all
    /// items of the key otherwise. Returns `false` if there was nothing to
    /// delete (`MDB_NOTFOUND`).
    pub fn del(&mut self, db: Dbi, key: &[u8], data: Option<&[u8]>) -> Result<bool> {
        let db_flags = self.user_dbi(db)?;
        let dupsort = u32::from(db_flags) & MDB_DUPSORT != 0;
        // Must ignore any data unless DUP_SORT.
        let data = if dupsort { data } else { None };
        match self.del0(db.0 as usize, key, data, 0) {
            Ok(()) => Ok(true),
            Err(e) if e.not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    // --- cursors ------------------------------------------------------------------

    /// `mdb_cursor_open` in a write transaction: a cursor over `db` that
    /// can write. It borrows the transaction mutably. Use the handle-based
    /// [`RwTxn::open_cursor`] API for several cursors at once.
    pub fn cursor_mut(&mut self, db: Dbi) -> Result<RwCursor<'_>> {
        let id = self.open_cursor(db)?;
        Ok(RwCursor {
            txn: self,
            id,
            dbi: db,
        })
    }

    /// `mdb_cursor_open`: a tracked cursor on `db`, named by a handle.
    ///
    /// The cursor stays valid across all changes made through this
    /// transaction, until [`RwTxn::close_cursor`] or the end of the
    /// transaction. It is adjusted as C adjusts `mt_cursors`. The free DB
    /// is `EINVAL`, as in C.
    ///
    /// While a nested transaction of this one runs, the handle can be used
    /// through the nested transaction, as in C, see
    /// [`RwTxn::begin_nested_txn`].
    pub fn open_cursor(&mut self, db: Dbi) -> Result<CursorId> {
        self.core.dbi_entry(db, DB_VALID)?;
        self.check_usable()?;
        if db == Dbi::FREE {
            return Err(Error::einval());
        }
        self.core.fresh_dbi(db, DB_VALID)?;
        let slot = self.open_slot(db.0 as usize, true);
        let gen = self.w.cursors.slot(slot).map_or(0, |s| s.gen);
        Ok(CursorId {
            arena: self.w.cursors.id(),
            slot: slot as u32,
            gen,
        })
    }

    /// `mdb_cursor_close`. Closing a cursor of an ancestor transaction
    /// through a nested one does nothing, as in C. The cursor stays the
    /// ancestor's. C's `mdb_cursor_close` skips cursors with an
    /// `mc_backup`.
    pub fn close_cursor(&mut self, id: CursorId) {
        if let Ok(slot) = self.cursor_slot(id) {
            let owner = self.w.cursors.slot(slot).map_or(0, |s| s.owner);
            if owner == self.w.cursors.depth() {
                self.close_slot(slot);
            }
        }
    }

    /// Returns the slot of a cursor handle that is usable in this
    /// transaction. That is one opened by it, or, in a nested transaction,
    /// by one of its ancestors.
    ///
    /// As in C (`mdb_cursor_shadow`), a cursor of an ancestor then works
    /// on the data of this transaction. What it does is kept when this
    /// transaction commits. When this transaction aborts it is undone, and
    /// the cursor is put back where it was when this transaction began.
    ///
    /// `EINVAL` for:
    ///
    /// * a handle of another transaction, which names another arena,
    /// * a closed cursor, which has another generation,
    /// * a cursor of a nested transaction of this one that ended.
    pub(crate) fn cursor_slot(&self, id: CursorId) -> Result<usize> {
        if id.arena != self.w.cursors.id() {
            return Err(Error::einval());
        }
        let depth = self.w.cursors.depth();
        match self.w.cursors.slot(id.slot as usize) {
            Some(s) if s.gen == id.gen && s.tracked && s.owner <= depth => Ok(id.slot as usize),
            _ => Err(Error::einval()),
        }
    }

    /// `mdb_cursor_get` on a handle (see [`RwCursor::get`]).
    pub fn cursor_get(
        &mut self,
        id: CursorId,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Option<Entry<'_>>> {
        let slot = self.cursor_slot(id)?;
        self.check_usable()?;
        if matches!(
            op,
            CursorOp::Next
                | CursorOp::NextDup
                | CursorOp::NextNoDup
                | CursorOp::Prev
                | CursorOp::PrevDup
                | CursorOp::PrevNoDup
        ) {
            // Try the step in place first. It is the common case of a
            // scan, and it builds no read cursors for the whole stack.
            //
            // The check below is the one `check_cursor_db` makes. It is
            // made here on the borrowed table entry, because the step
            // uses that entry too. Copying the entry out of the table
            // would cost as much as the step itself.
            let dbi = self.cur(CRef::main(slot)).dbi;
            let dbs = self.core.dbs.borrow();
            let e = &dbs[dbi];
            if e.state & DB_STALE != 0 && e.seq != self.core.env.dbis.seq_of(dbi) {
                return Err(MdbError::BadDbi.into());
            }
            if let Some(kv) = step_in_place(&self.core, &mut self.w.cursors, slot, e, op) {
                #[cfg(test)]
                FAST_STEPS.with(|n| n.set(n.get() + 1));
                return Ok(Some(kv));
            }
        } else if !matches!(
            op,
            CursorOp::GetCurrent | CursorOp::FirstDup | CursorOp::LastDup | CursorOp::GetMultiple
        ) {
            self.check_cursor_db(slot)?;
        }
        cursor_get_general(&self.core, &mut self.w.cursors, slot, key, data, op)
    }

    /// [`RwTxn::cursor_get`] without its step in place: the same checks,
    /// then always the general path. The tests compare the two.
    #[cfg(test)]
    pub(crate) fn cursor_get_reference(
        &mut self,
        id: CursorId,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Option<Entry<'_>>> {
        let slot = self.cursor_slot(id)?;
        self.check_usable()?;
        if !matches!(
            op,
            CursorOp::GetCurrent | CursorOp::FirstDup | CursorOp::LastDup | CursorOp::GetMultiple
        ) {
            self.check_cursor_db(slot)?;
        }
        cursor_get_general(&self.core, &mut self.w.cursors, slot, key, data, op)
    }

    /// `mdb_cursor_is_db` (LMDB 1.0) on a handle: `true` if the cursor is
    /// on the record of a named database (see [`RoCursor::is_db`]).
    pub fn cursor_is_db(&self, id: CursorId) -> Result<bool> {
        let slot = self.cursor_slot(id)?;
        let c = CRef::main(slot);
        let dbi = self.cur(c).dbi;
        let dcmp = self.core.dbs.borrow()[dbi].dup_cmp;
        let core = &self.core;
        let (mc, mx) = read_cursors(core, &self.w.cursors, c)?;
        Ok(RoCursor::from_parts(core, Dbi(dbi as u32), mc, mx, dcmp).is_db())
    }

    /// `mdb_cursor_put` on a handle (see [`RwCursor::put`]).
    pub fn cursor_put(
        &mut self,
        id: CursorId,
        key: &[u8],
        data: &[u8],
        flags: WriteFlags,
    ) -> Result<()> {
        if flags.bits() & (MDB_RESERVE | MDB_MULTIPLE) != 0 {
            return Err(Error::einval());
        }
        let slot = self.cursor_slot(id)?;
        self.cursor_put_checked(slot, key, PutData::bytes(data), flags.bits())
            .map(|_| ())
    }

    /// `mdb_cursor_put` with `MDB_RESERVE` on a handle.
    pub fn cursor_reserve(
        &mut self,
        id: CursorId,
        key: &[u8],
        len: usize,
        flags: WriteFlags,
    ) -> Result<&mut [u8]> {
        if flags.bits() & MDB_MULTIPLE != 0 {
            return Err(Error::einval());
        }
        let slot = self.cursor_slot(id)?;
        check_reserve(self.db_of(CRef::main(slot)).flags, MDB_RESERVE)?;
        self.cursor_put_checked(slot, key, PutData::reserve(len), flags.bits() | MDB_RESERVE)?;
        let loc = self.data_loc(CRef::main(slot))?;
        self.loc_mut(loc)
    }

    /// `mdb_cursor_put` with `MDB_MULTIPLE` on a handle: stores `count`
    /// items of `size` bytes each, packed in `items`, as duplicates of
    /// `key`. For `DUP_FIXED` only. Returns how many were stored.
    pub fn cursor_put_multiple(
        &mut self,
        id: CursorId,
        key: &[u8],
        items: &[u8],
        size: usize,
        flags: WriteFlags,
    ) -> Result<usize> {
        if flags.bits() & MDB_RESERVE != 0 {
            return Err(Error::einval());
        }
        let count = items.len().checked_div(size).unwrap_or(0);
        let slot = self.cursor_slot(id)?;
        self.cursor_put_checked(
            slot,
            key,
            PutData::multiple(items, size, count),
            flags.bits() | MDB_MULTIPLE,
        )
    }

    fn cursor_put_checked(
        &mut self,
        slot: usize,
        key: &[u8],
        data: PutData<'_>,
        flags: u32,
    ) -> Result<usize> {
        let valid = MDB_NOOVERWRITE
            | MDB_NODUPDATA
            | MDB_CURRENT
            | MDB_RESERVE
            | MDB_APPEND
            | MDB_APPENDDUP
            | MDB_MULTIPLE;
        if flags & !valid != 0 {
            return Err(Error::einval());
        }
        if flags & MDB_CURRENT == 0 {
            self.check_cursor_db(slot)?;
        }
        self.put_at(CRef::main(slot), key, data, flags & !MDB_NOSPILL)
    }

    /// Fails with `MDB_BAD_DBI` if the handle of the database of a cursor
    /// was closed, e.g. by [`RwTxn::drop_db`].
    ///
    /// Operations that would search its tree call this. C's
    /// `mdb_page_search` fails the same way for a `DB_STALE` handle whose
    /// sequence number changed. The other operations fail anyway, because
    /// the cursor is unpositioned.
    fn check_cursor_db(&self, slot: usize) -> Result<()> {
        let dbi = self.cur(CRef::main(slot)).dbi;
        let e = self.core.dbs.borrow()[dbi];
        if e.state & DB_STALE != 0 && e.seq != self.core.env.dbis.seq_of(dbi) {
            return Err(MdbError::BadDbi.into());
        }
        Ok(())
    }

    /// `mdb_cursor_del` on a handle (see [`RwCursor::del`]).
    pub fn cursor_del(&mut self, id: CursorId, flags: WriteFlags) -> Result<()> {
        let slot = self.cursor_slot(id)?;
        if flags.bits() & !MDB_NODUPDATA != 0 {
            return Err(Error::einval());
        }
        self.del_at(CRef::main(slot), flags.bits())
    }

    /// `mdb_cursor_count` on a handle.
    pub fn cursor_count(&mut self, id: CursorId) -> Result<u64> {
        let slot = self.cursor_slot(id)?;
        self.check_usable()?;
        let c = CRef::main(slot);
        let dbi = self.cur(c).dbi;
        let dcmp = self.core.dbs.borrow()[dbi].dup_cmp;
        let core = &self.core;
        let (mc, mx) = read_cursors(core, &self.w.cursors, c)?;
        let mut ro = RoCursor::from_parts(core, Dbi(dbi as u32), mc, mx, dcmp);
        let res = ro.count();
        let (mc, mx) = ro.parts();
        write_back(&mut self.w.cursors, c, mc, mx);
        res
    }

    /// [`RoCursor::is_initialized`] for a cursor handle.
    pub fn cursor_is_initialized(&self, id: CursorId) -> Result<bool> {
        let slot = self.cursor_slot(id)?;
        Ok(self.cur(CRef::main(slot)).is_init())
    }

    /// [`RoCursor::current_has_dups`] for a cursor handle.
    pub fn cursor_current_has_dups(&self, id: CursorId) -> Result<bool> {
        let slot = self.cursor_slot(id)?;
        let c = CRef::main(slot);
        let (mc, _) = read_cursors(&self.core, &self.w.cursors, c)?;
        Ok(crate::core::ro_cursor::current_has_dups(&mc))
    }

    /// `mdb_cursor_dbi` of a handle.
    pub fn cursor_dbi(&self, id: CursorId) -> Result<Dbi> {
        let slot = self.cursor_slot(id)?;
        Ok(Dbi(self.cur(CRef::main(slot)).dbi as u32))
    }

    /// `true` if `c` is a sub-cursor (for debug assertions).
    #[allow(dead_code)]
    pub(crate) fn is_sub(&self, c: CRef) -> bool {
        self.cur(c).flags & C_SUB != 0
    }
}

impl Drop for RwTxn<'_> {
    /// `mdb_txn_abort` unless committed.
    fn drop(&mut self) {
        self.end(false);
    }
}

impl Transaction for RwTxn<'_> {
    fn env(&self) -> &Environment {
        self.core.env
    }

    fn id(&self) -> u64 {
        self.core.txnid
    }

    fn open_db_bytes(&self, name: Option<&[u8]>) -> Result<Dbi> {
        self.check_usable()?;
        self.core.open_db(name)
    }

    fn set_compare(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()> {
        self.core.set_comparator(db, cmp, false)
    }

    fn set_dupsort(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()> {
        self.core.set_comparator(db, cmp, true)
    }

    fn comparators(&self, db: Dbi) -> Result<(Comparator, Option<Comparator>)> {
        self.core.comparators(db)
    }

    fn get<'txn>(&'txn self, db: Dbi, key: &[u8]) -> Result<Option<&'txn [u8]>> {
        self.core.dbi_entry(db, DB_USRVALID)?;
        self.check_usable()?;
        self.core.get(db, key)
    }

    /// `mdb_cursor_open` for reading only. `EINVAL` for the free DB, which
    /// C does not let write transactions open cursors on.
    fn cursor<'txn>(&'txn self, db: Dbi) -> Result<RoCursor<'txn>> {
        self.core.dbi_entry(db, DB_VALID)?;
        self.check_usable()?;
        if db == Dbi::FREE {
            return Err(Error::einval());
        }
        self.core.cursor(db)
    }

    fn db_flags(&self, db: Dbi) -> Result<DatabaseFlags> {
        self.core.db_flags(db)
    }

    fn stat(&self, db: Dbi) -> Result<Stat> {
        self.core.dbi_entry(db, DB_VALID)?;
        self.check_usable()?;
        self.core.db_stat(db)
    }
}

#[cfg(test)]
thread_local! {
    /// How many steps [`RwTxn::cursor_get`] took in place on this thread.
    /// The tests use it to see that they really exercise the step in
    /// place.
    static FAST_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// See `FAST_STEPS`.
#[cfg(test)]
pub(crate) fn fast_steps() -> u64 {
    FAST_STEPS.with(|n| n.get())
}

/// The general path of [`RwTxn::cursor_get`], after its checks.
///
/// Builds read cursors from the state of the cursor in `slot` of `arena`
/// and of its sub-cursor, runs `op` on them, and stores their state back.
///
/// This is a function over the transaction's parts, like `step_in_place`,
/// so that the caller can try `step_in_place` first.
fn cursor_get_general<'t>(
    core: &'t TxnCore<'_>,
    arena: &mut Arena,
    slot: usize,
    key: Option<&[u8]>,
    data: Option<&[u8]>,
    op: CursorOp,
) -> Result<Option<Entry<'t>>> {
    let c = CRef::main(slot);
    let dbi = arena.cur(c).dbi;
    let dcmp = core.dbs.borrow()[dbi].dup_cmp;
    let (mc, mx) = read_cursors(core, arena, c)?;
    let mut ro = RoCursor::from_parts(core, Dbi(dbi as u32), mc, mx, dcmp);
    let res = ro.get(key, data, op);
    let (mc, mx) = ro.parts();
    write_back(arena, c, mc, mx);
    res
}

/// A cursor of a write transaction (`MDB_cursor` opened in a write txn).
///
/// It borrows the transaction mutably, so while it exists the transaction
/// can only be changed through it. Values returned by [`get`](RwCursor::get)
/// borrow the cursor. They may live in dirty pages that the next
/// [`put`](RwCursor::put) or [`del`](RwCursor::del) moves.
///
/// Closing (dropping) the cursor removes it from the transaction.
pub struct RwCursor<'txn> {
    txn: &'txn mut dyn CursorHost,
    id: CursorId,
    dbi: Dbi,
}

impl std::fmt::Debug for RwCursor<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RwCursor")
            .field("dbi", &self.dbi)
            .field("id", &self.id)
            .finish()
    }
}

/// What [`RwCursor`] needs from its transaction. With it the cursor
/// carries one lifetime, not the two of the transaction.
trait CursorHost {
    fn get(
        &mut self,
        id: CursorId,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Option<Entry<'_>>>;
    fn put(&mut self, id: CursorId, key: &[u8], data: &[u8], flags: WriteFlags) -> Result<()>;
    fn reserve(
        &mut self,
        id: CursorId,
        key: &[u8],
        len: usize,
        flags: WriteFlags,
    ) -> Result<&mut [u8]>;
    fn put_multiple(
        &mut self,
        id: CursorId,
        key: &[u8],
        items: &[u8],
        size: usize,
        flags: WriteFlags,
    ) -> Result<usize>;
    fn del(&mut self, id: CursorId, flags: WriteFlags) -> Result<()>;
    fn count(&mut self, id: CursorId) -> Result<u64>;
    fn is_db(&self, id: CursorId) -> Result<bool>;
    fn close(&mut self, id: CursorId);
}

impl CursorHost for RwTxn<'_> {
    fn get(
        &mut self,
        id: CursorId,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Option<Entry<'_>>> {
        self.cursor_get(id, key, data, op)
    }

    fn put(&mut self, id: CursorId, key: &[u8], data: &[u8], flags: WriteFlags) -> Result<()> {
        self.cursor_put(id, key, data, flags)
    }

    fn reserve(
        &mut self,
        id: CursorId,
        key: &[u8],
        len: usize,
        flags: WriteFlags,
    ) -> Result<&mut [u8]> {
        self.cursor_reserve(id, key, len, flags)
    }

    fn put_multiple(
        &mut self,
        id: CursorId,
        key: &[u8],
        items: &[u8],
        size: usize,
        flags: WriteFlags,
    ) -> Result<usize> {
        self.cursor_put_multiple(id, key, items, size, flags)
    }

    fn del(&mut self, id: CursorId, flags: WriteFlags) -> Result<()> {
        self.cursor_del(id, flags)
    }

    fn count(&mut self, id: CursorId) -> Result<u64> {
        self.cursor_count(id)
    }

    fn is_db(&self, id: CursorId) -> Result<bool> {
        self.cursor_is_db(id)
    }

    fn close(&mut self, id: CursorId) {
        self.close_cursor(id)
    }
}

impl RwCursor<'_> {
    /// The database this cursor works on (`mdb_cursor_dbi`).
    pub fn dbi(&self) -> Dbi {
        self.dbi
    }

    /// `mdb_cursor_get`: perform `op` (see [`RoCursor::get`]).
    pub fn get(
        &mut self,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Option<Entry<'_>>> {
        self.txn.get(self.id, key, data, op)
    }

    /// `mdb_cursor_put`: stores `data` under `key` and leaves the cursor on
    /// the new item. The flags are those of [`RwTxn::put`], plus
    /// [`WriteFlags::CURRENT`].
    ///
    /// `CURRENT` replaces the item at the cursor position. The key must
    /// match. A key that does not match is ignored, and the item keeps the
    /// key of the cursor (`KNOWN_C_BUGS.md` row 58). For `DUP_SORT` the
    /// new data must sort like the old.
    pub fn put(&mut self, key: &[u8], data: &[u8], flags: WriteFlags) -> Result<()> {
        self.txn.put(self.id, key, data, flags)
    }

    /// `mdb_cursor_put` with `MDB_RESERVE` (see [`RwTxn::reserve`]).
    pub fn reserve(&mut self, key: &[u8], len: usize, flags: WriteFlags) -> Result<&mut [u8]> {
        self.txn.reserve(self.id, key, len, flags)
    }

    /// `mdb_cursor_put` with `MDB_MULTIPLE`: stores the items packed in
    /// `items`, each of `size` bytes, as duplicates of `key`. For
    /// `DUP_FIXED` only. Returns how many were stored.
    pub fn put_multiple(
        &mut self,
        key: &[u8],
        items: &[u8],
        size: usize,
        flags: WriteFlags,
    ) -> Result<usize> {
        self.txn.put_multiple(self.id, key, items, size, flags)
    }

    /// `mdb_cursor_del`: deletes the item at the cursor position. With
    /// [`WriteFlags::NO_DUP_DATA`] it deletes all duplicates of the current
    /// key.
    pub fn del(&mut self, flags: WriteFlags) -> Result<()> {
        self.txn.del(self.id, flags)
    }

    /// `mdb_cursor_count` (see [`RoCursor::count`]).
    pub fn count(&mut self) -> Result<u64> {
        self.txn.count(self.id)
    }

    /// `mdb_cursor_is_db` (LMDB 1.0): `true` if the cursor is on the record
    /// of a named database, never an error (see [`RoCursor::is_db`]).
    pub fn is_db(&self) -> bool {
        // The cursor borrows its transaction. So its handle stays valid
        // and no nested transaction blocks it. The lookup cannot fail.
        self.txn.is_db(self.id).unwrap_or(false)
    }

    /// `MDB_FIRST`.
    pub fn first(&mut self) -> Result<Option<Entry<'_>>> {
        self.get(None, None, CursorOp::First)
    }

    /// `MDB_LAST`.
    pub fn last(&mut self) -> Result<Option<Entry<'_>>> {
        self.get(None, None, CursorOp::Last)
    }

    /// `MDB_NEXT`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Entry<'_>>> {
        self.get(None, None, CursorOp::Next)
    }

    /// `MDB_PREV`.
    pub fn prev(&mut self) -> Result<Option<Entry<'_>>> {
        self.get(None, None, CursorOp::Prev)
    }

    /// `MDB_SET_KEY`: position at `key` (exact match).
    pub fn set_key(&mut self, key: &[u8]) -> Result<Option<Entry<'_>>> {
        self.get(Some(key), None, CursorOp::SetKey)
    }

    /// `MDB_SET_RANGE`: position at the first key `>= key`.
    pub fn set_range(&mut self, key: &[u8]) -> Result<Option<Entry<'_>>> {
        self.get(Some(key), None, CursorOp::SetRange)
    }

    /// `MDB_GET_CURRENT`.
    pub fn get_current(&mut self) -> Result<Option<Entry<'_>>> {
        self.get(None, None, CursorOp::GetCurrent)
    }
}

impl Drop for RwCursor<'_> {
    /// `mdb_cursor_close`.
    fn drop(&mut self) {
        self.txn.close(self.id);
    }
}
