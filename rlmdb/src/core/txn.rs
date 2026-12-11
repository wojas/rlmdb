//! Read transactions: pinning a snapshot in the reader table.
//!
//! # Beginning a read transaction
//!
//! This is `mdb_txn_begin(MDB_RDONLY)` → `mdb_txn_renew0` (mdb.c line
//! 2758):
//!
//! 1. Claim a reader slot (`LockRegion::acquire_slot`). Like C with
//!    `MDB_NOTLS`, every transaction owns its slot. [`RoTxn::reset`] keeps
//!    it for a later [`InactiveTxn::renew`].
//! 2. Publish the last committed txnid (`mti_txnid`) in the slot, and read
//!    it again until it is stable. From then on writers will not reuse
//!    pages that this snapshot needs.
//! 3. Read the meta page of that txnid (`txnid & 1`) and take the free DB
//!    record, the main DB record and `last_pgno` from it. C's read-only
//!    handles take the newest meta page instead while `mti_txnid` is 0.
//!    This crate does not (`KNOWN_C_BUGS.md` row 45).
//!
//! # The race with writers
//!
//! Step 3 races with writers: a writer that commits txn `N+2` rewrites the
//! meta page that our txn `N` uses. C accepts that torn read, which is
//! very unlikely.
//!
//! Here `mti_txnid` is checked again after the meta is copied. If it is
//! still `N`, no writer can have started to rewrite that page, so the
//! copy is consistent. Otherwise the transaction tries again with the
//! newer snapshot.
//!
//! The same holds for a copy that fails validation. A commit can have
//! torn it only if `mti_txnid` moved, and then the transaction tries
//! again too, a bounded number of times. If `mti_txnid` did not move, the
//! page is bad and the begin fails.
//!
//! # A snapshot past the map
//!
//! If the pages of the snapshot extend past our map, the begin fails with
//! `MDB_MAP_RESIZED`. That happens when another process grew the database
//! beyond our `map_size`.
//!
//! # `MDB_PREVSNAPSHOT`
//!
//! With `MDB_PREVSNAPSHOT` the snapshot is the previous one, the older of
//! the two meta pages. There are two cases:
//!
//! * **The environment holds the lock file exclusively.** That is so for
//!   an environment opened with the flag for writing, which must be the
//!   only user, and for a read-only handle that happens to be alone. At
//!   the open it published the txnid of that snapshot in `mti_txnid`, so
//!   the steps above find it.
//! * **A read-only handle shares the environment with other processes.**
//!   It does not touch `mti_txnid`, which the others use
//!   (`KNOWN_C_BUGS.md` row 68). It copies the older meta page while it
//!   holds the writer lock, because the next commit rewrites that page.
//!   Then it pins the txnid of the page (`RoTxn::take_previous`).
//!
//! # Without a lock file
//!
//! Without a lock file there is no `mti_txnid`, and C does not track
//! readers. C's `mdb_txn_renew0` just takes the newest meta page, and may
//! copy a page that a writer of the process is rewriting.
//!
//! Here the transaction takes an entry of the in-memory reader table of
//! the environment (`reader::LocalReaders`) instead of a slot. Steps 2
//! and 3 use the last committed txnid that the `NO_LOCK` handles of the
//! file in this process share (`registry::LocalShared`). Their writers
//! set it as they would set `mti_txnid`. See `RoTxn::take_snapshot`.
//! Writers of the process then keep the pages of the snapshot, as they
//! would for a slot in the lock file.

use std::cell::RefCell;
use std::sync::Arc;

use crate::cmp::{CmpFn, Comparator};
use crate::consts::*;
use crate::core::cursor::{self, Cursor, RoCursor};
use crate::core::dbi::{init_txn_dbs, Dbi, TxnDb, DB_USRVALID, DB_VALID};
use crate::core::dirty::{DirtyPages, Layer, PageSlot, SpillSet};
use crate::core::env::{pick_index, Environment, Pick, WriterMutex};
use crate::core::reader::{LocalSlot, LockRegion, ReaderTable};
use crate::core::registry::LocalShared;
use crate::core::Stat;
use crate::error::{Error, MdbError, Result};
use crate::flags::DatabaseFlags;
use crate::format::meta::Meta;
use crate::format::{Layout, PageRef};
use crate::os::DataMap;

/// Capacity of the page stacks of the temporary cursors of
/// [`Transaction::get`] (`mdb_get`). See [`TxnCore::get`].
///
/// Only trees of very long keys on small pages get deeper. With 16-byte
/// keys, a tree of 4 KiB pages has 4 levels at a million entries. With
/// 511-byte keys, 7 per branch page, it passes 8 levels at a few hundred
/// thousand entries.
const GET_STACK: usize = 8;

/// Operations shared by read and write transactions.
pub trait Transaction {
    /// The environment this transaction belongs to (`mdb_txn_env`).
    fn env(&self) -> &Environment;

    /// The transaction id (`mdb_txn_id`). For a read transaction this is
    /// the id of the snapshot it reads.
    fn id(&self) -> u64;

    /// `mdb_dbi_open` without `MDB_CREATE`: the handle of an existing
    /// database. `None` names the main DB. Returns `MdbError::NotFound` if
    /// the database does not exist in the snapshot of this transaction.
    fn open_db(&self, name: Option<&str>) -> Result<Dbi> {
        self.open_db_bytes(name.map(str::as_bytes))
    }

    /// [`Transaction::open_db`] for a name given as bytes. C database
    /// names are arbitrary bytes without NUL, not necessarily UTF-8. A
    /// name with a NUL byte gives `EINVAL`.
    fn open_db_bytes(&self, name: Option<&[u8]>) -> Result<Dbi>;

    /// `mdb_set_compare(txn, db, cmp)`: order the keys of `db` with `cmp`.
    /// `None` restores the default order.
    ///
    /// As in C, the setting belongs to the environment's handle. Unlike
    /// [`Environment::set_compare`] it also takes effect in this
    /// transaction at once, also for cursors that were opened before.
    ///
    /// Use it before anything is read or written with the handle, and use
    /// the same order in every process (`lmdb.h`). Returns `EINVAL` for
    /// the free DB or an invalid handle.
    fn set_compare(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()>;

    /// `mdb_set_dupsort(txn, db, cmp)`: as [`Transaction::set_compare`],
    /// for the order of duplicate data items (`DUP_SORT` databases).
    ///
    /// As in C, a cursor opened earlier uses the new order for a key's
    /// single data item, but keeps the order it started with for a key's
    /// duplicates. C copies that order into the cursor when it opens it.
    fn set_dupsort(&self, db: Dbi, cmp: Option<CmpFn>) -> Result<()>;

    /// The comparators this transaction uses for `db`: the key order and,
    /// for `DUP_SORT` databases, the duplicate order. These are what
    /// `mdb_cmp` and `mdb_dcmp` call.
    fn comparators(&self, db: Dbi) -> Result<(Comparator, Option<Comparator>)>;

    /// `mdb_get`: the value stored under `key`, or `None`. For `DUP_SORT`
    /// databases, the first data item of the key.
    fn get<'txn>(&'txn self, db: Dbi, key: &[u8]) -> Result<Option<&'txn [u8]>>;

    /// `mdb_cursor_open`: a cursor over `db`.
    fn cursor<'txn>(&'txn self, db: Dbi) -> Result<RoCursor<'txn>>;

    /// `mdb_dbi_flags`: the persistent flags of `db`.
    fn db_flags(&self, db: Dbi) -> Result<DatabaseFlags>;

    /// `mdb_stat`: statistics of `db` in this transaction.
    fn stat(&self, db: Dbi) -> Result<Stat>;
}

/// The state that every transaction has: its snapshot and its view of the
/// DBI table. It is `MDB_txn` without the write-only parts.
///
/// All page access goes through `TxnCore::page` and
/// `TxnCore::overflow_data`. A write transaction keeps its dirty pages in
/// `dirty`, and both functions look there first (`mdb_page_get`). So
/// cursors work unchanged on read and write transactions. A read
/// transaction has no written pages, so both go straight to the map.
pub(crate) struct TxnCore<'env> {
    pub(crate) env: &'env Environment,
    /// `true` for a read transaction (`MDB_RDONLY`): `dirty`, `spilled`
    /// and `parents` stay empty, and page lookups skip them.
    read_only: bool,
    /// The environment's page size (`me_psize`), used on every lookup.
    page_size: usize,
    /// The environment's page layout, given to every page this
    /// transaction hands out.
    pub(crate) layout: &'static Layout,
    /// The data map current when the transaction began. Kept alive by the
    /// transaction so that [`Environment::set_map_size`] cannot invalidate
    /// the slices it hands out.
    pub(crate) map: Arc<DataMap>,
    /// `mt_txnid`.
    pub(crate) txnid: u64,
    /// `mt_next_pgno`: the first page that is not in this snapshot. In a
    /// write transaction it is the first page that was never allocated.
    pub(crate) next_pgno: u64,
    /// `mt_dbs` + `mt_dbflags` (+ seqs and comparators), one per DBI slot.
    pub(crate) dbs: RefCell<Vec<TxnDb>>,
    /// `mt_u.dirty_list`: pages written by a write transaction. Always
    /// empty for read transactions.
    pub(crate) dirty: DirtyPages,
    /// `mt_spill_pgs`: pages this write transaction wrote to the data file
    /// before commit to make room in the dirty list (`mdb_page_spill`).
    pub(crate) spilled: SpillSet,
    /// For a nested transaction: the dirty and spilled pages of its parent,
    /// grandparent, …, nearest first. They are consulted after its own.
    pub(crate) parents: Vec<Layer>,
    /// The number of pages that a write transaction and its committed
    /// children allocated so far. Each run is counted once. It is part of
    /// [`TxnCore::walk_limit`].
    pub(crate) allocations: u64,
}

/// Where `mdb_page_get` finds a page of a write transaction, and at which
/// `level` (1 = this transaction, 2 = its parent, …).
pub(crate) enum PageSource<'a> {
    /// In the dirty list of the transaction at `level`. For overflow pages
    /// the buffer is the whole run.
    Dirty(&'a [u8], usize),
    /// Spilled by the transaction at `level`: read it from the map.
    Spilled(usize),
    /// Not written by this transaction or an ancestor (level 0): the map.
    Clean,
}

impl<'env> TxnCore<'env> {
    pub(crate) fn new(env: &'env Environment, dbs: Vec<TxnDb>) -> TxnCore<'env> {
        TxnCore {
            env,
            read_only: false,
            page_size: env.page_size(),
            layout: env.layout(),
            map: env.data_map(),
            txnid: 0,
            next_pgno: 0,
            dbs: RefCell::new(dbs),
            dirty: DirtyPages::new(),
            spilled: SpillSet::new(),
            parents: Vec::new(),
            allocations: 0,
        }
    }

    /// [`TxnCore::new`] for a read transaction.
    fn new_read_only(env: &'env Environment, dbs: Vec<TxnDb>) -> TxnCore<'env> {
        TxnCore {
            read_only: true,
            ..TxnCore::new(env, dbs)
        }
    }

    /// The `mt_parent` walk of `mdb_page_get`. At each level the spill
    /// list is checked before the dirty list. So a page that this
    /// transaction spilled is read from the map, even if a parent still
    /// has an older dirty copy.
    #[inline]
    pub(crate) fn locate(&self, pgno: u64) -> PageSource<'_> {
        self.locate_in(pgno, true)
    }

    /// [`TxnCore::locate`], searching this transaction's own dirty list
    /// only if `own_dirty`.
    #[inline]
    fn locate_in(&self, pgno: u64, own_dirty: bool) -> PageSource<'_> {
        if !self.spilled.is_empty() && self.spilled.contains(&pgno) {
            return PageSource::Spilled(1);
        }
        if own_dirty {
            if let Some(buf) = self.dirty.get(pgno) {
                return PageSource::Dirty(buf, 1);
            }
        }
        for (i, layer) in self.parents.iter().enumerate() {
            if !layer.spilled.is_empty() && layer.spilled.contains(&pgno) {
                return PageSource::Spilled(i + 2);
            }
            if let Some(buf) = layer.dirty.get(pgno) {
                return PageSource::Dirty(buf, i + 2);
            }
        }
        PageSource::Clean
    }

    /// The `level` output of `mdb_page_get` (see [`PageSource`]).
    pub(crate) fn page_level(&self, pgno: u64) -> usize {
        match self.locate(pgno) {
            PageSource::Dirty(_, level) | PageSource::Spilled(level) => level,
            PageSource::Clean => 0,
        }
    }

    /// The written buffer of `pgno` (dirty here or in an ancestor), if any.
    #[inline]
    fn dirty_buf(&self, pgno: u64) -> Option<&[u8]> {
        match self.locate(pgno) {
            PageSource::Dirty(buf, _) => Some(buf),
            _ => None,
        }
    }

    /// Whether the run of `pages` pages at `pgno` can exist. It can if
    /// this transaction or an ancestor wrote it (it is a dirty buffer),
    /// or if it ends within the data file.
    ///
    /// A run that is read from the map was written to the file before its
    /// snapshot was published. A length that reaches past the end of the
    /// file is therefore damage. The meta page's `mm_last_pg` does not
    /// bound the length, because a damaged meta page can claim any number
    /// of pages.
    pub(crate) fn run_written_or_in_file(&self, pgno: u64, pages: u64) -> bool {
        if self.dirty_buf(pgno).is_some() {
            return true;
        }
        pgno.checked_add(pages)
            .and_then(|end| end.checked_mul(self.page_size as u64))
            .is_some_and(|end| self.map.within_file(end))
    }

    /// How many leaf pages a cursor may step onto in one direction before
    /// its walk counts as a walk over a damaged tree ([`Walk`]).
    ///
    /// The limit is the number of pages of the snapshot, plus the
    /// allocations of a write transaction. Each allocation may put a leaf
    /// ahead of a walking cursor again. No sound tree has more leaves than
    /// the snapshot has pages. A damaged tree overshoots the limit by
    /// powers of the fan-out.
    ///
    /// [`Walk`]: crate::core::cursor::Walk
    #[inline]
    pub(crate) fn walk_limit(&self) -> u64 {
        self.next_pgno.saturating_add(self.allocations)
    }

    /// `me_maxpg` for this transaction's map: the number of pages it holds.
    pub(crate) fn max_pgno(&self) -> u64 {
        (self.map.len() / self.env.page_size()) as u64
    }

    /// Installs the snapshot described by `meta` (the tail of
    /// `mdb_txn_renew0`).
    pub(crate) fn set_snapshot(&mut self, txnid: u64, meta: &Meta) -> Result<()> {
        self.txnid = txnid;
        self.next_pgno = meta.last_pgno.wrapping_add(1);
        init_txn_dbs(&self.env.dbis, self.dbs.get_mut(), &meta.dbs);
        if self.env.has_fatal_error() {
            return Err(MdbError::Panic.into());
        }
        // C takes `mm_last_pg + 1` as it is. Every snapshot holds the meta
        // pages. With a smaller last page, a writer would hand out meta
        // page 1 as a new page and overwrite it at commit. With `u64::MAX`
        // it would do that to page 0. The open checks the meta page that
        // it reads, but a transaction may take one written since
        // (`KNOWN_C_BUGS.md` row 49).
        if meta.last_pgno < NUM_METAS as u64 - 1 || meta.last_pgno == u64::MAX {
            return Err(MdbError::Corrupted.into());
        }
        let mut max_pgno = self.max_pgno();
        if max_pgno < self.next_pgno {
            // A map can be shorter than the map size: it then covers the
            // file as it was when the map was made. That is a read-only
            // environment on Windows, see `os::windows`. A map of the file
            // as it is now holds every page of the snapshot, because they
            // were written before the snapshot was published.
            //
            // The file may still end before `next_pgno`. Pages that were
            // allocated and freed again were never written, and the
            // snapshot does not use them. So the limit is then the map
            // size, C's `me_maxpg`.
            if let Some(map) = self.env.renew_short_map(&self.map)? {
                self.map = map;
                max_pgno = (self.env.map_size() / self.env.page_size()) as u64;
            }
        }
        if max_pgno < self.next_pgno {
            return Err(MdbError::MapResized.into());
        }
        Ok(())
    }

    /// `mdb_page_get`: page `pgno` of this snapshot. It is a dirty page of
    /// this transaction or of an ancestor, else the mapped page.
    ///
    /// Meta pages are never returned, because they change under readers.
    /// Pages past the end of the snapshot are not returned either
    /// (`MDB_PAGE_NOTFOUND`).
    #[inline]
    pub(crate) fn page(&self, pgno: u64) -> Result<PageRef<'_>> {
        if self.read_only {
            self.mapped_page(pgno)
        } else {
            self.written_or_mapped_page(pgno)
        }
    }

    /// [`TxnCore::page`] for a page of a write cursor, whose slot in the
    /// dirty list of this transaction may be known. `slot` is a hint that
    /// is checked against `pgno` (see `super::dirty`).
    ///
    /// A page found there is the one that `mdb_page_get` returns, because
    /// a page in a transaction's own dirty list is never in its spill
    /// set.
    #[inline]
    pub(crate) fn page_by_slot(&self, pgno: u64, slot: PageSlot) -> Result<PageRef<'_>> {
        match self.dirty.at(slot, pgno) {
            Some(buf) => PageRef::with_layout(&buf[..self.page_size], self.layout)
                .ok_or_else(|| MdbError::Corrupted.into()),
            None => self.page(pgno),
        }
    }

    /// [`TxnCore::page_by_slot`] that also returns the slot of the page in
    /// the dirty list of this transaction, for a write cursor to
    /// remember. The slot is `hint` if `hint` still holds the page, else
    /// the slot that the search finds, and [`PageSlot::NONE`] if the page
    /// is not in the list. For a write transaction only.
    #[inline]
    pub(crate) fn page_and_slot(
        &self,
        pgno: u64,
        hint: PageSlot,
    ) -> Result<(PageRef<'_>, PageSlot)> {
        let found = match self.dirty.at(hint, pgno) {
            Some(buf) => Some((buf, hint)),
            None => self
                .dirty
                .find(pgno)
                .and_then(|s| Some((self.dirty.at(s, pgno)?, s))),
        };
        match found {
            Some((buf, slot)) => {
                let page = PageRef::with_layout(&buf[..self.page_size], self.layout)
                    .ok_or(MdbError::Corrupted)?;
                Ok((page, slot))
            }
            // A page of this transaction's own list is never in its own
            // spill set. So looking in the list first gives the order of
            // `mdb_page_get`. For a page that is not in the list, the
            // rest of `locate` finds it.
            None => Ok((self.page_not_dirty_here(pgno)?, PageSlot::NONE)),
        }
    }

    /// [`TxnCore::page`] in a write transaction, for a page that the
    /// caller already looked for in the dirty list of this transaction
    /// and did not find. It returns the same page without searching that
    /// list again.
    pub(crate) fn page_not_dirty_here(&self, pgno: u64) -> Result<PageRef<'_>> {
        match self.locate_in(pgno, false) {
            PageSource::Dirty(buf, _) => PageRef::with_layout(&buf[..self.page_size], self.layout)
                .ok_or_else(|| MdbError::Corrupted.into()),
            _ => self.mapped_page_to_write(pgno),
        }
    }

    /// [`TxnCore::page`] for a write transaction.
    fn written_or_mapped_page(&self, pgno: u64) -> Result<PageRef<'_>> {
        if let Some(buf) = self.dirty_buf(pgno) {
            return PageRef::with_layout(&buf[..self.page_size], self.layout)
                .ok_or_else(|| MdbError::Corrupted.into());
        }
        self.mapped_page_to_write(pgno)
    }

    /// [`TxnCore::mapped_page`] for a write transaction. The page must
    /// carry its own number in its header (`mp_pgno`), else the result is
    /// `MDB_CORRUPTED`.
    ///
    /// Every page a writer leaves in the file carries its own number. A
    /// write cursor takes a page's number from the header, as C's
    /// `mdb_page_touch` does. With a damaged header the writer would copy
    /// and free the page the header names, not the page the tree
    /// references (`KNOWN_C_BUGS.md` row 79).
    ///
    /// Read transactions do not use the header's number, so they are not
    /// checked.
    #[inline]
    fn mapped_page_to_write(&self, pgno: u64) -> Result<PageRef<'_>> {
        let page = self.mapped_page(pgno)?;
        if page.pgno() != pgno {
            return Err(MdbError::Corrupted.into());
        }
        Ok(page)
    }

    /// The mapped page `pgno` of the snapshot: the end of `mdb_page_get`.
    #[inline]
    fn mapped_page(&self, pgno: u64) -> Result<PageRef<'_>> {
        if pgno < NUM_METAS as u64 {
            return Err(MdbError::Corrupted.into());
        }
        if pgno >= self.next_pgno {
            return Err(MdbError::PageNotFound.into());
        }
        let ps = self.page_size;
        let off = usize::try_from(pgno)
            .ok()
            .and_then(|p| p.checked_mul(ps))
            .ok_or(MdbError::PageNotFound)?;
        let bytes = self.map.slice(off, ps).ok_or(MdbError::PageNotFound)?;
        PageRef::with_layout(bytes, self.layout).ok_or_else(|| MdbError::Corrupted.into())
    }

    /// The data of an `F_BIGDATA` node: `len` bytes starting right after
    /// the page header of the overflow run at `pgno` (`mdb_node_read`).
    pub(crate) fn overflow_data(&self, pgno: u64, len: usize) -> Result<&[u8]> {
        let ps = self.page_size;
        let npages = self.layout.overflow_pages_for(len, ps) as u64;
        let written = if self.read_only {
            None
        } else {
            self.dirty_buf(pgno)
        };
        let bytes = match written {
            Some(buf) => buf,
            None => {
                if pgno < NUM_METAS as u64 {
                    return Err(MdbError::Corrupted.into());
                }
                if pgno
                    .checked_add(npages)
                    .is_none_or(|end| end > self.next_pgno)
                {
                    return Err(MdbError::PageNotFound.into());
                }
                let off = (pgno as usize)
                    .checked_mul(ps)
                    .ok_or(MdbError::PageNotFound)?;
                self.map
                    .slice(off, npages as usize * ps)
                    .ok_or(MdbError::PageNotFound)?
            }
        };
        let page = PageRef::with_layout(bytes, self.layout).ok_or(MdbError::Corrupted)?;
        if !page.is_overflow() {
            return Err(MdbError::Corrupted.into());
        }
        page.overflow_data(len)
            .ok_or_else(|| MdbError::Corrupted.into())
    }

    /// `mdb_cursor_open`.
    pub(crate) fn cursor(&self, dbi: Dbi) -> Result<RoCursor<'_>> {
        let entry = self.fresh_dbi(dbi, DB_VALID)?;
        Ok(RoCursor::new(self, dbi, &entry))
    }

    /// `mdb_get`: a `MDB_SET` on a temporary cursor.
    ///
    /// For a tree of at most [`GET_STACK`] levels (`md_depth`), the cursor
    /// gets stacks of that size instead of C's [`CURSOR_STACK`]. So does
    /// the sub-cursor of a `MDB_DUPSORT` database. That spares filling the
    /// unused slots on every call (see [`Cursor`]).
    ///
    /// The search with short stacks fails with `MDB_CURSOR_FULL` in two
    /// cases: a tree that is deeper than its record says, which is a
    /// corrupt tree, and a sub-DB of duplicates that is deeper than the
    /// short stack. The lookup is then repeated with full stacks. The
    /// result is exactly C's, because the search only reads the snapshot.
    pub(crate) fn get(&self, dbi: Dbi, key: &[u8]) -> Result<Option<&[u8]>> {
        let entry = self.fresh_dbi(dbi, DB_USRVALID)?;
        if usize::from(entry.db.depth) <= GET_STACK {
            match self.get_with_stack::<GET_STACK>(&entry, key) {
                Err(Error::Mdb(MdbError::CursorFull)) => {}
                rc => return rc,
            }
        }
        self.get_deep(&entry, key)
    }

    /// [`TxnCore::get`] with full stacks.
    #[cold]
    #[inline(never)]
    fn get_deep(&self, entry: &TxnDb, key: &[u8]) -> Result<Option<&[u8]>> {
        self.get_with_stack::<CURSOR_STACK>(entry, key)
    }

    /// The lookup of [`TxnCore::get`] with cursors of `N` levels.
    #[inline]
    fn get_with_stack<const N: usize>(&self, entry: &TxnDb, key: &[u8]) -> Result<Option<&[u8]>> {
        let mut mc = Cursor::<N>::unpositioned(entry.db, entry.key_cmp, 0, self.layout);
        let mut mx = cursor::new_xcursor::<N>(entry, self.layout);
        match cursor::cursor_set(
            self,
            &mut mc,
            mx.as_mut(),
            entry.dup_cmp,
            key,
            None,
            cursor::CursorOp::Set,
            true,
        ) {
            Ok((kv, _)) => Ok(Some(kv.data)),
            Err(e) if e.not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// A read transaction's place in its environment's reader table
/// (`mt_u.reader`).
enum ReaderSlot<'env> {
    /// Slot `index` of the lock file's table.
    Shared {
        lock: &'env LockRegion,
        index: usize,
    },
    /// An entry of the in-memory table of `shared`, for an environment
    /// without a lock file. It is released when dropped.
    Local {
        shared: &'env LocalShared,
        slot: LocalSlot,
    },
    /// No slot. It was given to the [`InactiveTxn`] by a reset, or it was
    /// taken from us (`MDB_BAD_RSLOT`).
    None,
}

impl std::fmt::Debug for ReaderSlot<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReaderSlot::Shared { index, .. } => f.debug_tuple("Shared").field(index).finish(),
            ReaderSlot::Local { .. } => f.write_str("Local"),
            ReaderSlot::None => f.write_str("None"),
        }
    }
}

impl ReaderSlot<'_> {
    /// Unpins the snapshot but keeps the slot (`mdb_txn_reset`).
    fn reset(&self) {
        match self {
            ReaderSlot::Shared { lock, index } => lock.reset_slot(*index),
            ReaderSlot::Local { slot, .. } => slot.reset(),
            ReaderSlot::None => {}
        }
    }

    /// Gives the slot back (`mdb_txn_end` with `MDB_END_SLOT`).
    fn release(&mut self) {
        match std::mem::replace(self, ReaderSlot::None) {
            ReaderSlot::Shared { lock, index } => lock.release_slot(index),
            // Dropping the entry releases it.
            ReaderSlot::Local { .. } | ReaderSlot::None => {}
        }
    }
}

/// Whether the data file holds a commit newer than snapshot `txnid`.
/// `meta` is our copy of the meta page of that snapshot.
///
/// There is a newer commit if that page holds another txnid, or if the
/// other meta page holds a newer one. This is only possible without a
/// lock file, where other processes do not publish their commits to us.
fn newer_commit_on_file(env: &Environment, txnid: u64, meta: &Meta) -> bool {
    let other = ((txnid & 1) ^ 1) as usize;
    meta.txnid != txnid || env.meta_ids(other).is_some_and(|(_, t)| t > txnid)
}

/// Takes the snapshot of a read transaction that reads the previous
/// snapshot next to other processes. That is a transaction of a read-only
/// environment with `MDB_PREVSNAPSHOT` that shares the environment
/// ([`Environment::reads_prev_shared`]). `index` is the lock-file slot of
/// the transaction. The snapshot is the older meta page, as
/// `mdb_env_pick_meta` picks it with the flag.
///
/// The next commit rewrites that page. A reader slot protects the page of
/// `mti_txnid`, but not this one. So the page is copied while the writer
/// lock is held, as a plain copy snapshots the meta pages
/// (`mdb_env_copyfd0`). This function takes the lock with `lock_writer`,
/// unless `writer_held` says that the caller holds it. While the lock is
/// held, nothing changes either meta page or `mti_txnid`.
///
/// The slot pins the txnid of the snapshot, or `mti_txnid` if that is
/// older. `mti_txnid` can be older after damage, or after an opener that
/// failed reset the lock file. Pinning the older txnid is enough: every
/// page of the older snapshot is in the newer one, or on the free list
/// under a later txnid, and no writer reuses such a page while a reader
/// pins the older txnid.
///
/// C instead publishes the txnid of the older snapshot in `mti_txnid` at
/// the open. That moves every other process back a snapshot
/// (`KNOWN_C_BUGS.md` row 68).
fn take_previous(
    env: &Environment,
    lock: &LockRegion,
    index: usize,
    writer_held: bool,
    mut copy_meta: impl FnMut(&Environment, usize) -> Result<Meta>,
) -> Result<(u64, Meta)> {
    let _writer = if writer_held {
        None
    } else {
        lock.lock_writer(|| env.published_meta().map(|m| m.txnid))?;
        Some(WriterMutex(lock))
    };
    let metas = [copy_meta(env, 0)?, copy_meta(env, 1)?];
    let meta = metas[pick_index(&metas, Pick::Previous)];
    lock.set_slot_txnid(index, meta.txnid.min(lock.txnid()));
    // Seen by every writer that locks the writer mutex after we unlock it.
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok((meta.txnid, meta))
}

/// How many copies of a meta page that fail validation one
/// [`RoTxn::take_snapshot`] makes before it gives up (see [`TornCopies`]).
const MAX_TORN_COPIES: u32 = 16;

/// The copies of a meta page that failed validation during one
/// [`RoTxn::take_snapshot`].
///
/// A reader copies the meta page of the txnid that it published. That
/// txnid is `mti_txnid`, or without a lock file the committed txnid that
/// the handles of the file share. A commit rewrites that page only once
/// the published txnid has moved past it. So a copy can be torn only if
/// the txnid moved by the time the copy is done.
///
/// A copy that fails validation is therefore handled like this:
///
/// * If the txnid moved, the copy is made again, as it is after a
///   consistent copy.
/// * If the txnid did not move, the error is reported: the page really is
///   bad.
///
/// So far validation checks the magic and the version. No writer, ours
/// or C's, rewrites those, so a torn copy still passes it. The rule keeps
/// a check of rewritten fields from failing on a race.
#[derive(Debug, Default)]
struct TornCopies(u32);

impl TornCopies {
    /// Judges one copy of a meta page.
    ///
    /// * `Ok(Some(meta))` if `copy` validated.
    /// * `Ok(None)`, which means "copy again", if it did not validate and
    ///   the published txnid `moved` since it was published.
    /// * The validation error if the txnid did not move, or after
    ///   [`MAX_TORN_COPIES`] failed copies.
    fn check(&mut self, copy: Result<Meta>, moved: impl FnOnce() -> bool) -> Result<Option<Meta>> {
        match copy {
            Ok(meta) => Ok(Some(meta)),
            Err(_) if self.0 + 1 < MAX_TORN_COPIES && moved() => {
                self.0 += 1;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

/// A read-only transaction (`MDB_txn` with `MDB_RDONLY`).
///
/// It pins one snapshot until it is dropped, [`aborted`](RoTxn::abort),
/// [`committed`](RoTxn::commit) or [`reset`](RoTxn::reset). It is not tied
/// to a thread and may be sent to another thread (`Send`).
pub struct RoTxn<'env> {
    core: TxnCore<'env>,
    /// Our reader slot: in the lock file, or in the environment's in-memory
    /// table if it has none.
    slot: ReaderSlot<'env>,
}

impl std::fmt::Debug for RoTxn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoTxn")
            .field("txnid", &self.core.txnid)
            .field("slot", &self.slot)
            .finish()
    }
}

impl<'env> RoTxn<'env> {
    /// `mdb_txn_begin(env, NULL, MDB_RDONLY)`.
    pub(crate) fn begin(env: &'env Environment) -> Result<RoTxn<'env>> {
        RoTxn::begin_with(env, Environment::read_meta)
    }

    /// [`RoTxn::begin`], where `copy_meta` copies and validates the meta
    /// page. See [`RoTxn::take_snapshot`].
    fn begin_with(
        env: &'env Environment,
        copy_meta: impl FnMut(&Environment, usize) -> Result<Meta>,
    ) -> Result<RoTxn<'env>> {
        let slot = match env.readers() {
            ReaderTable::Shared(lock) => ReaderSlot::Shared {
                lock,
                index: lock.acquire_slot()?,
            },
            ReaderTable::Local(shared) => ReaderSlot::Local {
                shared,
                slot: shared.readers.acquire(),
            },
        };
        // Built before the snapshot is taken so that Drop releases the slot
        // if anything below fails.
        let mut txn = RoTxn {
            core: TxnCore::new_read_only(env, Vec::new()),
            slot,
        };
        txn.take_snapshot(copy_meta, false)?;
        Ok(txn)
    }

    /// The read-only branch of `mdb_txn_renew0`.
    ///
    /// `copy_meta` copies and validates a meta page. Normally it is
    /// `Environment::read_meta`. Tests pass one that fails as a torn copy
    /// would.
    ///
    /// `writer_held` says that the caller holds the writer mutex of the
    /// lock file. A plain copy does.
    fn take_snapshot(
        &mut self,
        mut copy_meta: impl FnMut(&Environment, usize) -> Result<Meta>,
        writer_held: bool,
    ) -> Result<()> {
        let env = self.core.env;
        let mut torn = TornCopies::default();
        let (txnid, meta) = match &self.slot {
            ReaderSlot::Shared { lock, index } if env.reads_prev_shared() => {
                take_previous(env, lock, *index, writer_held, copy_meta)?
            }
            ReaderSlot::Shared { lock, index } => loop {
                // Take the snapshot that `mti_txnid` names, also while it
                // is 0. C's read-only handles take the newest meta page
                // instead while it is 0. That page can be the one of the
                // first commit, which may be written but not yet published,
                // or may have failed. Writers build on `mti_txnid`
                // (`KNOWN_C_BUGS.md` row 45).
                let txnid = lock.publish_current_txnid(*index);
                let copy = copy_meta(env, (txnid & 1) as usize);
                let Some(meta) = torn.check(copy, || lock.txnid() != txnid)? else {
                    continue;
                };
                // If no commit happened while we copied the meta page, no
                // writer can have been rewriting it (see module docs).
                if lock.txnid() == txnid {
                    break (txnid, meta);
                }
            },
            ReaderSlot::Local { shared, slot } => loop {
                // No lock file: the same protocol. The txnid is the one
                // that the writers of the file in this process set where
                // they would set `mti_txnid` (`LocalShared`).
                //
                // That txnid never goes back. While a writer of ours
                // rewrites a meta page, it names the snapshot that the
                // writer began from, which is on the other meta page
                // (`RwTxn::write_meta`).
                //
                // So if the txnid did not move, two things hold:
                //
                // * No writer of ours touched our meta page while we
                //   copied it.
                // * Every writer that may reuse the pages of the snapshot
                //   begins after the second check and sees our
                //   publication. Such a writer has txnid + 3 or more, see
                //   `find_oldest`.
                let txnid = shared.publish_current_txnid(slot);
                let copy = copy_meta(env, (txnid & 1) as usize);
                let Some(meta) = torn.check(copy, || shared.txnid() != txnid)? else {
                    continue;
                };
                if shared.txnid() != txnid {
                    continue;
                }
                if !newer_commit_on_file(env, txnid, &meta) {
                    break (txnid, meta);
                }
                // The file holds a newer commit. It is one of another
                // process, or one of ours that is being written. `NO_LOCK`
                // leaves it to the caller to keep other processes apart
                // from ours, as in C.
                //
                // Without a writer of ours, nobody in this process writes
                // meta pages: adopt the newer commit and start over.
                //
                // With a writer of ours, keep this snapshot. The copy is
                // consistent. If our meta page holds a newer snapshot of
                // another process, that snapshot is newer than the one we
                // pin, so its pages are kept too. The writer builds on the
                // newest commit and publishes its own commit when it is
                // done.
                let Some(writer) = shared.try_lock_writer() else {
                    break (txnid, meta);
                };
                if !shared.adopt_txnid(&writer, env.pick_meta()?.txnid) {
                    break (txnid, meta);
                }
            },
            ReaderSlot::None => return Err(MdbError::BadRslot.into()),
        };
        self.core.set_snapshot(txnid, &meta)
    }

    /// `mdb_txn_abort`: end the transaction and release its reader slot.
    /// Same as dropping it.
    pub fn abort(self) {}

    /// `mdb_txn_commit` for a read-only transaction: ends it. Handles
    /// opened in it stay valid. They always do, see [`crate::core::dbi`].
    pub fn commit(self) -> Result<()> {
        Ok(())
    }

    /// `mdb_txn_reset`: release the snapshot but keep the reader slot, so
    /// that [`InactiveTxn::renew`] is cheap.
    pub fn reset(mut self) -> InactiveTxn<'env> {
        let slot = std::mem::replace(&mut self.slot, ReaderSlot::None);
        slot.reset();
        let dbs = std::mem::take(self.core.dbs.get_mut());
        InactiveTxn {
            env: self.core.env,
            slot,
            dbs,
        }
    }

    /// The transaction's snapshot state.
    pub(crate) fn core(&self) -> &TxnCore<'env> {
        &self.core
    }

    /// The index of the lock-file reader slot that this transaction
    /// occupies, if any. `None` without a lock file: the transaction is
    /// then tracked in the in-memory table of the environment, see
    /// [`Environment::in_memory_readers`].
    pub fn reader_slot(&self) -> Option<usize> {
        match self.slot {
            ReaderSlot::Shared { index, .. } => Some(index),
            ReaderSlot::Local { .. } | ReaderSlot::None => None,
        }
    }
}

impl Drop for RoTxn<'_> {
    /// `mdb_txn_end(MDB_END_ABORT|MDB_END_SLOT)`: clear the slot's txnid and
    /// give the slot back.
    fn drop(&mut self) {
        self.slot.release();
    }
}

impl Transaction for RoTxn<'_> {
    fn env(&self) -> &Environment {
        self.core.env
    }

    fn id(&self) -> u64 {
        self.core.txnid
    }

    fn open_db_bytes(&self, name: Option<&[u8]>) -> Result<Dbi> {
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
        self.core.get(db, key)
    }

    fn cursor<'txn>(&'txn self, db: Dbi) -> Result<RoCursor<'txn>> {
        self.core.cursor(db)
    }

    fn db_flags(&self, db: Dbi) -> Result<DatabaseFlags> {
        self.core.db_flags(db)
    }

    fn stat(&self, db: Dbi) -> Result<Stat> {
        self.core.db_stat(db)
    }
}

/// A reset read transaction (`mdb_txn_reset`). It owns a reader slot but
/// no snapshot. [`renew`](InactiveTxn::renew) it to read the latest
/// snapshot.
pub struct InactiveTxn<'env> {
    env: &'env Environment,
    slot: ReaderSlot<'env>,
    dbs: Vec<TxnDb>,
}

impl std::fmt::Debug for InactiveTxn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InactiveTxn")
            .field("slot", &self.slot)
            .finish()
    }
}

impl<'env> InactiveTxn<'env> {
    /// `mdb_txn_renew`: start reading the latest snapshot again, reusing the
    /// reader slot. Returns `MdbError::BadRslot` if the slot was taken from
    /// us, for example cleared by a reader check in another process.
    pub fn renew(self) -> Result<RoTxn<'env>> {
        self.renew_with(false)
    }

    /// [`InactiveTxn::renew`] by a caller that holds the writer mutex of
    /// the lock file. A plain copy does: it snapshots the meta pages under
    /// that mutex.
    pub(crate) fn renew_holding_writer(self) -> Result<RoTxn<'env>> {
        self.renew_with(true)
    }

    fn renew_with(mut self, writer_held: bool) -> Result<RoTxn<'env>> {
        let slot = std::mem::replace(&mut self.slot, ReaderSlot::None);
        let dbs = std::mem::take(&mut self.dbs);
        let mut txn = RoTxn {
            core: TxnCore::new_read_only(self.env, dbs),
            slot,
        };
        if let ReaderSlot::Shared { lock, index } = txn.slot {
            if !lock.slot_is_idle_and_ours(index) {
                // Not ours any more: do not release it on drop.
                txn.slot = ReaderSlot::None;
                return Err(MdbError::BadRslot.into());
            }
        }
        txn.take_snapshot(Environment::read_meta, writer_held)?;
        Ok(txn)
    }

    /// End for good, releasing the reader slot. Same as dropping it.
    pub fn abort(self) {}
}

impl Drop for InactiveTxn<'_> {
    fn drop(&mut self) {
        self.slot.release();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;

    use super::*;
    use crate::flags::{EnvironmentFlags, WriteFlags};
    use crate::format::layout::META_MAGIC;

    /// An environment with a lock file or without one (`no_lock`), after
    /// one commit (txnid 1).
    fn open(dir: &Path, no_lock: bool) -> Environment {
        let mut flags = EnvironmentFlags::NO_SYNC;
        if no_lock {
            flags |= EnvironmentFlags::NO_LOCK;
        }
        let env = Environment::builder().flags(flags).open(dir).unwrap();
        commit(&env, 1);
        env
    }

    /// Commits the value `[n]` under the key `n`.
    fn commit(env: &Environment, n: u8) {
        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(Dbi::MAIN, b"n", &[n], WriteFlags::empty()).unwrap();
        txn.commit().unwrap();
    }

    /// What `Environment::read_meta` returns for a page that fails
    /// validation.
    fn invalid_meta() -> Error {
        MdbError::Corrupted.into()
    }

    fn is_corrupted(e: &Error) -> bool {
        e.to_err_code() == MdbError::Corrupted.to_err_code()
    }

    /// A copy that fails validation while a commit lands is torn, not
    /// bad. "A commit lands" means that the published txnid moves. The
    /// begin copies again and reads the new snapshot.
    #[test]
    fn a_torn_copy_is_retried_when_the_txnid_moved() {
        for no_lock in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let env = open(dir.path(), no_lock);
            let copies = Cell::new(0);
            let txn = RoTxn::begin_with(&env, |env: &Environment, i: usize| {
                copies.set(copies.get() + 1);
                if copies.get() == 1 {
                    // A commit lands during the copy, which comes out torn.
                    commit(env, 2);
                    return Err(invalid_meta());
                }
                env.read_meta(i)
            })
            .unwrap();
            assert_eq!(copies.get(), 2, "no_lock {no_lock}");
            assert_eq!(txn.id(), 2, "no_lock {no_lock}");
            assert_eq!(txn.get(Dbi::MAIN, b"n").unwrap(), Some(&[2][..]));
        }
    }

    /// A copy that fails validation while the published txnid stays is a
    /// copy of a bad page. The begin fails after that one copy, with the
    /// validation error, as it did before torn copies were retried. It
    /// gives its reader slot back.
    #[test]
    fn a_bad_copy_fails_when_the_txnid_did_not_move() {
        for no_lock in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let env = open(dir.path(), no_lock);
            let copies = Cell::new(0);
            let e = RoTxn::begin_with(&env, |_: &Environment, _: usize| {
                copies.set(copies.get() + 1);
                Err(invalid_meta())
            })
            .unwrap_err();
            assert!(is_corrupted(&e), "no_lock {no_lock}: {e}");
            assert_eq!(copies.get(), 1, "no_lock {no_lock}");

            // The same with a real bad page: the magic of meta page 1, the
            // page of txnid 1, overwritten.
            let off = env.page_size() + env.layout().meta_offset() + META_MAGIC;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(dir.path().join("data.mdb"))
                .unwrap();
            crate::os::write_all_at(&file, &[0; 4], off as u64).unwrap();
            let e = env.begin_ro_txn().unwrap_err();
            assert!(is_corrupted(&e), "no_lock {no_lock}: {e}");
            assert_eq!(env.in_memory_readers().unwrap_or(0), 0);
            assert!(env.reader_list().unwrap().is_empty());
        }
    }

    /// Torn copies are retried a bounded number of times. If every copy
    /// fails while a commit lands, the begin gives up after
    /// [`MAX_TORN_COPIES`] copies with the validation error.
    #[test]
    fn torn_copies_are_retried_a_bounded_number_of_times() {
        for no_lock in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let env = open(dir.path(), no_lock);
            let copies = Cell::new(0u32);
            let e = RoTxn::begin_with(&env, |env: &Environment, _: usize| {
                copies.set(copies.get() + 1);
                commit(env, copies.get() as u8 + 1);
                Err(invalid_meta())
            })
            .unwrap_err();
            assert!(is_corrupted(&e), "no_lock {no_lock}: {e}");
            assert_eq!(copies.get(), MAX_TORN_COPIES, "no_lock {no_lock}");
            // The environment is fine: the next begin reads the last commit.
            let txn = env.begin_ro_txn().unwrap();
            assert_eq!(txn.id(), u64::from(MAX_TORN_COPIES) + 1);
        }
    }
}
