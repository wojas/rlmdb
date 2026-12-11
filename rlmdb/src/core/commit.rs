//! Committing a write transaction: `mdb_txn_commit` (mdb.c line 3791),
//! `mdb_page_flush` (line 3394) and `mdb_env_write_meta` (line 3935).
//!
//! The module also holds LMDB 1.0's two-phase commit, which splits
//! `_mdb_txn_commit` before the meta page write (`mdb_txn_prepare`, mdb.c
//! 1.0 line 4659). See [`RwTxn::prepare`].
//!
//! # The steps of a commit
//!
//! The order matters for crash safety and for concurrent readers. It is
//! C's:
//!
//! 1. Store the `MDB_db` record of every named DB that this transaction
//!    changed in the main DB (`F_SUBDATA` nodes).
//! 2. Save the free list (`RwTxn::freelist_save`).
//! 3. Write all dirty pages with `pwritev`, in page order, with up to
//!    `MDB_COMMIT_PAGES` (64) contiguous pages per call.
//! 4. `fdatasync` the data file, unless `NO_SYNC` is set. On macOS this
//!    is `F_FULLFSYNC`.
//! 5. Write the tail of the meta page `txnid % 2`, from `mm_mapsize` on.
//!    The write goes through the `O_DSYNC` descriptor, unless `NO_SYNC`
//!    or `NO_META_SYNC` is set. On macOS an `F_FULLFSYNC` follows. Only
//!    now does the new snapshot exist on disk. If the write or the sync
//!    fails, the old txnid is written back and the environment is
//!    unusable (`MDB_FATAL_ERROR`).
//! 6. Publish the txnid in the lock file, so that new readers pick it
//!    up. Without a lock file it is published in the state that the
//!    `NO_LOCK` handles of the file share.
//! 7. With `MDB_PREVSNAPSHOT`, share the exclusive lock and clear the
//!    flag (`Environment::end_prev_snapshot`).
//!
//! A transaction without dirty pages commits without writing anything
//! (`MDB_END_EMPTY_COMMIT`).
//!
//! # A commit that split the pages it freed
//!
//! Such a commit saved its freed pages in several free-list records
//! (feature `split-freelist`, see `freelist`). It does steps 5 and 6
//! twice:
//!
//! * First it writes its meta page under its txnid `P`. The page is
//!   synced also with `NO_META_SYNC`.
//! * Then it writes the same snapshot once more under `P + 1` into the
//!   other meta page. That page is synced too.
//!
//! The two meta pages then hold consecutive txnids, and both describe
//! the committed state, as after two ordinary commits
//! ([`RwTxn::write_meta`]).
//!
//! # The two phases
//!
//! Steps 1 to 4 are the prepare phase (`RwTxn::prepare0`). That is what
//! `mdb_txn_prepare` does. Steps 5 to 7 are the meta phase
//! (`RwTxn::write_meta`). That is what `mdb_txn_commit` of a prepared
//! transaction does. A plain commit runs both.
//!
//! Between the phases the transaction keeps the writer lock. The file
//! then holds what a commit that stopped before its meta page write
//! leaves: the new pages, which no meta page refers to.

use crate::cmp::CmpFn;
use crate::consts::*;
use crate::core::cursor_put::PutData;
use crate::core::dbi::{Dbi, DB_DIRTY, DB_USRVALID, DB_VALID};
use crate::core::dirty::PageSlot;
use crate::core::env::Environment;
use crate::core::page_ops;
use crate::core::txn::Transaction;
use crate::core::txn_rw::{RwTxn, TXN_DIRTY, TXN_SPILLS};
use crate::core::wcursor::CRef;
use crate::error::{Error, MdbError, Result};
use crate::flags::DatabaseFlags;
use crate::format::layout::{Layout, META_MAPSIZE, META_SIZE};
use crate::format::meta::Meta;
use crate::format::node::F_SUBDATA;
use crate::format::page::{P_DIRTY, P_KEEP, P_LOOSE, P_OVERFLOW};
use crate::os;

/// `MDB_COMMIT_PAGES`: max number of pages to write in one `pwritev` call.
/// It is below `IOV_MAX` on every supported platform.
const COMMIT_PAGES: usize = 64;

/// `MAX_WRITE`: max bytes to write in one call.
const MAX_WRITE: usize = 0x4000_0000;

impl<'env> RwTxn<'env> {
    /// `_mdb_txn_commit` for a top-level transaction, up to `mdb_txn_end`
    /// but not including it. It runs the prepare phase, then the meta
    /// phase.
    pub(crate) fn commit0(&mut self) -> Result<()> {
        if self.prepare0()? {
            self.write_meta()
        } else {
            Ok(())
        }
    }

    /// The prepare phase of `_mdb_txn_commit` for a top-level transaction.
    /// It is everything before `mdb_env_write_meta`, steps 1 to 4 of the
    /// module documentation.
    ///
    /// Returns `false` for a transaction without changes, which has
    /// nothing to write. That is C's `goto done`, an empty commit.
    pub(crate) fn prepare0(&mut self) -> Result<bool> {
        // TXN_HAS_CHILD is still set if a nested transaction was leaked
        // with `mem::forget`. The pages of this transaction are then with
        // the child, so nothing may be written.
        self.check_usable()?;
        // mdb_cursors_close. No user cursor can be alive, because they
        // borrow the transaction. Handle-based cursors may be alive.
        self.w.cursors.clear();

        if self.core.dirty.is_empty() && self.w.flags & (TXN_DIRTY | TXN_SPILLS) == 0 {
            return Ok(false);
        }

        self.update_db_records()?;
        self.freelist_save()?;
        self.w.pghead = None;

        self.page_flush()?;
        self.core.env.sync_pages(false, self.core.next_pgno)?;
        Ok(true)
    }

    /// Update DB root pointers: write the record of each named DB this
    /// transaction changed into the main DB.
    fn update_db_records(&mut self) -> Result<()> {
        let n = self.core.dbs.get_mut().len();
        if n <= CORE_DBS as usize {
            return Ok(());
        }
        // C uses an untracked cursor. Tracking it is equivalent here and
        // keeps it consistent after nested splits (KNOWN_C_BUGS.md row 11).
        let slot = self.open_slot(MAIN_DBI as usize, true);
        let rc = self.update_db_records_with(CRef::main(slot), n);
        self.close_slot(slot);
        rc
    }

    fn update_db_records_with(&mut self, mc: CRef, n: usize) -> Result<()> {
        for i in CORE_DBS as usize..n {
            let e = self.core.dbs.get_mut()[i];
            if e.state & DB_DIRTY == 0 {
                continue;
            }
            if e.seq != self.core.env.dbis.seq_of(i) {
                return Err(MdbError::BadDbi.into());
            }
            let name = self.core.env.dbis.name_of(i).ok_or(MdbError::BadDbi)?;
            let rec: [u8; 48] = e.db.to_bytes();
            self.put_at(mc, &name, PutData::bytes(&rec), u32::from(F_SUBDATA))?;
        }
        Ok(())
    }

    /// `mdb_page_flush(txn, 0)` at commit: write every dirty page to the
    /// data file, clearing `P_DIRTY` in each first.
    ///
    /// Loose pages stay dirty and stay in the list. So do `P_KEEP` pages,
    /// which lose the mark. Written pages leave the list.
    ///
    /// As in C, one pass over the list prepares the pages, and then they
    /// are written. Each page is reached through its slot, without a
    /// search.
    pub(crate) fn page_flush(&mut self) -> Result<()> {
        let l = self.layout();
        let ps = self.psize();
        let txnid = self.core.txnid;
        let mut runs = std::mem::take(&mut self.w.flush);
        runs.clear();
        self.core.dirty.for_each_mut(|pgno, slot, page| {
            let flags = page_ops::flags(l, page);
            // Don't flush this page yet.
            if flags & (P_LOOSE | P_KEEP) != 0 {
                page_ops::set_flags(l, page, flags & !P_KEEP);
            } else {
                runs.push((pgno, slot, prepare_page(l, ps, page, flags, txnid)));
            }
        });
        let rc = self.write_runs(&runs);
        self.w.flush = runs;
        rc
    }

    /// The writing part of `mdb_page_flush` for the dirty pages `pgnos`,
    /// which are in ascending order. `mdb_page_spill` uses it.
    ///
    /// It clears `P_DIRTY` in each page and finalises its header for the
    /// format. Then it writes the pages and drops them from the dirty
    /// list, see [`RwTxn::page_flush`].
    pub(crate) fn write_pages(&mut self, pgnos: &[u64]) -> Result<()> {
        let l = self.layout();
        let ps = self.psize();
        let txnid = self.core.txnid;
        let mut runs = Vec::with_capacity(pgnos.len());
        for &pgno in pgnos {
            let slot = self.core.dirty.find(pgno).ok_or(MdbError::Corrupted)?;
            let page = self
                .core
                .dirty
                .at_mut(slot, pgno)
                .ok_or(MdbError::Corrupted)?;
            let flags = page_ops::flags(l, page);
            runs.push((pgno, slot, prepare_page(l, ps, page, flags, txnid)));
        }
        self.write_runs(&runs)
    }

    /// Writes the prepared dirty pages `runs`, then drops them from the
    /// dirty list. `mt_dirty_room` grows accordingly.
    ///
    /// Each entry of `runs` is a page number, a slot in the dirty list
    /// and the bytes, in ascending order. Contiguous runs are batched
    /// into one `pwritev` of up to `MDB_COMMIT_PAGES` buffers. That is
    /// C's `iov` array, which is on the stack here too.
    ///
    /// With `MDB_WRITEMAP` the pages are in the map already, so nothing is
    /// written. C's `mdb_page_flush` only clears the dirty flags then.
    /// `Environment::sync_pages` takes the pages to the disk.
    fn write_runs(&mut self, runs: &[(u64, PageSlot, usize)]) -> Result<()> {
        if !self.core.dirty.is_mapped() {
            self.write_batches(runs)?;
        }

        // Drop the written pages from the dirty list. Both lists are
        // ascending.
        let mut next = runs.iter().map(|w| w.0).peekable();
        self.core.dirty.retain(|pgno, _| {
            while next.peek().is_some_and(|&w| w < pgno) {
                next.next();
            }
            next.peek() != Some(&pgno)
        });
        self.w.dirty_room += runs.len();
        Ok(())
    }

    /// The writing part of [`RwTxn::write_runs`].
    fn write_batches(&self, runs: &[(u64, PageSlot, usize)]) -> Result<()> {
        let ps = self.psize();
        let env = self.core.env;
        let file = env.data_file();
        let dirty = &self.core.dirty;
        let mut batch: [&[u8]; COMMIT_PAGES] = [&[]; COMMIT_PAGES];
        let mut n = 0;
        let mut wpos = 0u64;
        let mut wsize = 0usize;
        let mut next_pos = u64::MAX;
        for &(pgno, slot, size) in runs {
            let pos = pgno * ps as u64;
            if pos != next_pos || n == COMMIT_PAGES || wsize + size > MAX_WRITE {
                write_batch(file, &batch[..n], wpos, wsize)?;
                env.invalidate_map(wpos, wsize);
                n = 0;
                wpos = pos;
                wsize = 0;
            }
            let buf = dirty.at(slot, pgno).ok_or(MdbError::Corrupted)?;
            batch[n] = buf.get(..size).ok_or(MdbError::Corrupted)?;
            n += 1;
            next_pos = pos + size as u64;
            wsize += size;
        }
        write_batch(file, &batch[..n], wpos, wsize)?;
        env.invalidate_map(wpos, wsize);
        Ok(())
    }

    /// `mdb_env_write_meta`: write the new meta page (`txnid % 2`) and
    /// publish the txnid.
    ///
    /// # Failures
    ///
    /// A failed write makes the environment unusable (`MDB_FATAL_ERROR`).
    /// Later transactions fail with `MDB_PANIC`. Before that, the old
    /// txnid is put back if possible, so that the half-written page is
    /// not used.
    ///
    /// A failed sync after the write is the same failure. On macOS that
    /// is the `F_FULLFSYNC` after the `O_DSYNC` write. The new page is in
    /// the file but the commit is not, so it gets the same treatment. C
    /// returns the error and leaves the page (`KNOWN_C_BUGS.md` row 41).
    ///
    /// The txnid is published only after both succeeded.
    ///
    /// # Without a lock file
    ///
    /// Without a lock file the txnid is published in the state that the
    /// `NO_LOCK` handles of the file share (`registry::LocalShared`).
    /// Readers copy the meta page of the txnid they find there and check
    /// the txnid again afterwards, as with `mti_txnid`
    /// (`RoTxn::take_snapshot`). So the published txnid must not name the
    /// page that is being rewritten.
    ///
    /// For that, the published txnid is first set to the snapshot that
    /// this transaction began from, which is on the other meta page. It
    /// stays there if the write or the sync fails. It already has that
    /// value, unless another process committed since this process last
    /// published a commit.
    ///
    /// # A commit that split the pages it freed
    ///
    /// The txnid is the one that the transaction commits as. That is its
    /// own txnid, or a higher one `P` of the same parity if the free-list
    /// save split the pages it freed (feature `split-freelist`, see the
    /// module documentation of `freelist`). Such a commit does this:
    ///
    /// 1. It writes its meta page under `P` through the synchronous
    ///    descriptor, also with `NO_META_SYNC`.
    /// 2. It publishes `P`.
    /// 3. It writes the same snapshot once more, under `P + 1`, into the
    ///    other meta page. That is the page that held the snapshot it
    ///    began from. This write is synced too.
    /// 4. It publishes `P + 1`.
    ///
    /// The order matters. `P` is published before the other page is
    /// rewritten, so that a reader that copies that page notices. The
    /// reader checks the published txnid again.
    ///
    /// Both writes are synced. A writer that takes over after this
    /// process dies then finds the new snapshot on disk before it may
    /// reuse the pages of the old snapshot. If this process died between
    /// the writes, the old snapshot is still on the other page until the
    /// commit of that writer (`docs/split-freelist-details.md`, section
    /// 5.2).
    ///
    /// If the second write fails, the commit stands and returns success,
    /// because `P` is durable and published. The page is not written
    /// back. If the duplicate reached the file, it is as good as `P`, and
    /// it is published. The environment is marked unusable in this
    /// process, as after any failed meta write. The file is consistent
    /// either way, and the commit of the next writer replaces the page
    /// (`docs/split-freelist-details.md`).
    pub(crate) fn write_meta(&mut self) -> Result<()> {
        let env = self.core.env;
        let txnid = self.core.txnid;
        let began_as = self.w.split_from.unwrap_or(txnid);
        let toggle = (txnid & 1) as usize;
        // Persist any increases of mapsize config. Meta page `toggle ^ 1`
        // is the one that this transaction began from, and it holds
        // `began_as - 1`. Only a writer changes meta pages, so the map
        // size of that page is still the one read at begin.
        let mapsize = self.w.base_mapsize.max(env.map_size() as u64);
        let dbs = self.core.dbs.borrow();
        let meta = Meta {
            magic: MDB_MAGIC,
            version: env.layout().data_version,
            address: 0,
            map_size: mapsize,
            dbs: [dbs[FREE_DBI as usize].db, dbs[MAIN_DBI as usize].db],
            last_pgno: self.core.next_pgno - 1,
            txnid,
        };
        drop(dbs);
        // `metab` is what to write back if the write or the sync fails.
        // It is the new page with the old `mm_last_pg` and `mm_txnid`, as
        // in C.
        let restore = env.meta_ids(toggle).map(|(last_pgno, txnid)| Meta {
            last_pgno,
            txnid,
            ..meta
        });
        if let Some(local) = env.local_shared() {
            local.set_txnid(began_as.wrapping_sub(1));
        }
        let split = self.w.split_from.is_some();
        write_meta_page(env, toggle, &meta, restore.as_ref(), split)?;
        env.publish_txnid(txnid);
        let mut published = txnid;
        if split {
            // The other meta page still holds the snapshot that this
            // transaction began from. The split records list the pages of
            // that snapshot, which the next writer may reuse. Replace it
            // with this snapshot under the next txnid, so that nothing
            // names it any more.
            debug_assert_eq!(
                env.meta_ids(toggle ^ 1).map(|(_, t)| t),
                Some(began_as.wrapping_sub(1))
            );
            let dup = Meta {
                txnid: txnid + 1,
                ..meta
            };
            if write_duplicate_meta(env, &dup) {
                env.publish_txnid(dup.txnid);
                published = dup.txnid;
            }
        }
        // C reaches this after the meta page write of a plain commit, and
        // after that of a prepared transaction (`prepared:` in
        // `_mdb_txn_commit`).
        env.end_prev_snapshot(published)
    }

    /// Returns the txnid that the commit of this transaction publishes.
    /// That is its txnid, or one more if the free-list save split the
    /// pages it freed. In that case it is the txnid of the second meta
    /// page (feature `split-freelist`, see [`RwTxn::write_meta`]).
    pub(crate) fn commit_id(&self) -> u64 {
        self.core.txnid + u64::from(self.w.split_from.is_some())
    }

    /// `mdb_txn_prepare` (LMDB 1.0's two-phase commit): write everything
    /// this transaction changed to the data file, but not the meta page.
    ///
    /// The data is synced as a commit syncs it. The meta page is what
    /// makes the changes the current snapshot. [`PreparedTxn::commit`]
    /// writes it. [`PreparedTxn::abort`], or dropping the prepared
    /// transaction, gives the changes up.
    ///
    /// The prepared transaction holds the writer lock until then. So no
    /// other writer, in this process or another, can commit in between.
    /// The meta page write is all that is left, and `lmdb.h` assumes that
    /// it cannot fail once the data pages are written. Until the commit,
    /// read transactions see the snapshot that this transaction began
    /// from, as they would during a commit.
    ///
    /// # What is written
    ///
    /// This is the commit up to the meta page, see the module
    /// documentation of `commit`:
    ///
    /// * The database records of changed named databases are stored.
    /// * The free list is saved.
    /// * The dirty pages are written.
    /// * The data file is synced, unless
    ///   [`NO_SYNC`](crate::EnvironmentFlags::NO_SYNC) is set.
    ///
    /// Prepare and commit together write exactly what a
    /// [`commit`](RwTxn::commit) writes.
    ///
    /// Nothing changes for other processes before the commit. A crash or
    /// an abort in between leaves the data file as a commit that stopped
    /// before its meta page write leaves it. The new pages are in the
    /// file, and may have made it longer. No meta page refers to them,
    /// and the next writer reuses them.
    ///
    /// # The transaction afterwards
    ///
    /// The transaction is consumed. Its cursors borrow it, so they are
    /// gone already. Nothing but [`PreparedTxn::commit`] and
    /// [`PreparedTxn::abort`] can use it any more. On failure the
    /// transaction is aborted, as a commit that fails is.
    ///
    /// A transaction without changes has nothing to write. It ends here,
    /// as an empty commit does: nothing is written, the writer lock is
    /// released, and the commit and abort of the [`PreparedTxn`] have
    /// nothing left to do. C's `mdb_txn_prepare` does the same. Its
    /// `mdb_txn_commit` then fails (`KNOWN_C_BUGS.md` row 61).
    ///
    /// A nested transaction cannot be prepared. The call returns `EINVAL`
    /// and aborts the transaction. The changes of a nested transaction
    /// are written with its top-level transaction. C's `mdb_txn_prepare`
    /// commits a nested transaction into its parent.
    ///
    /// # Example
    ///
    /// ```
    /// # let dir = tempfile::tempdir().unwrap();
    /// # let env = rlmdb::Environment::builder().open(dir.path()).unwrap();
    /// # let db = rlmdb::Dbi::MAIN;
    /// use rlmdb::{Transaction, WriteFlags};
    /// # let mut txn = env.begin_rw_txn()?;
    /// # txn.put(db, b"key", b"old", WriteFlags::empty())?;
    /// # txn.commit()?;
    /// let mut txn = env.begin_rw_txn()?;
    /// txn.put(db, b"key", b"new", WriteFlags::empty())?;
    /// let prepared = txn.prepare()?;
    /// // The data pages are on disk; the other participants prepare too.
    /// // The ID the commit will publish:
    /// let id = prepared.id();
    /// prepared.commit()?;
    /// // If another participant fails now, the commit can be rolled back:
    /// env.rollback(id)?;
    /// assert_eq!(env.begin_ro_txn()?.get(db, b"key")?, Some(&b"old"[..]));
    /// # Ok::<(), rlmdb::Error>(())
    /// ```
    pub fn prepare(mut self) -> Result<PreparedTxn<'env>> {
        let id = self.core.txnid;
        if self.nested.is_some() {
            return Err(Error::einval());
        }
        match self.prepare0() {
            // The ID that the commit publishes. The free-list save may
            // have raised it (feature `split-freelist`).
            Ok(true) => Ok(PreparedTxn {
                id: self.commit_id(),
                txn: Some(self),
            }),
            Ok(false) => {
                self.end(true);
                Ok(PreparedTxn { txn: None, id })
            }
            Err(e) => Err(e),
        }
    }
}

/// A write transaction whose changes are written to the data file but not
/// committed yet.
///
/// [`RwTxn::prepare`] makes one. That is the first phase of LMDB 1.0's
/// two-phase commit (`mdb_txn_prepare`). The second phase is
/// [`commit`](PreparedTxn::commit) or [`abort`](PreparedTxn::abort).
/// Dropping it aborts.
///
/// It holds the writer lock of the environment until it ends, as the
/// [`RwTxn`] did. No other write transaction, of this process or
/// another, begins before that. [`Environment::rollback`] and
/// [`Environment::set_map_size`] wait or fail as they do while a write
/// transaction is open.
///
/// Like an [`RwTxn`], it must end on the thread that began it, so it is
/// not `Send`:
///
/// ```compile_fail
/// fn assert_send<T: Send>() {}
/// assert_send::<rlmdb::PreparedTxn<'static>>();
/// ```
///
/// Nothing can be read or written through it, and it cannot be prepared
/// again. It has no such methods. In C, `MDB_TXN_PREPARE` makes every
/// other operation fail with `MDB_BAD_TXN`, and a second prepare returns
/// `MDB_TXN_PENDING`.
#[derive(Debug)]
pub struct PreparedTxn<'env> {
    /// The transaction after its prepare phase. It is `None` if the
    /// prepare ended the transaction, because it had nothing to write.
    txn: Option<RwTxn<'env>>,
    /// The txnid that its commit publishes. If the transaction has
    /// nothing to write, it is the txnid it began with.
    id: u64,
}

impl PreparedTxn<'_> {
    /// The ID of the transaction (`mdb_txn_id`). It is the txnid that the
    /// commit publishes. Where the commit can be rolled back, it is the
    /// ID that [`Environment::rollback`] takes. A transaction with
    /// nothing to write publishes nothing, and this is the ID it had.
    ///
    /// This is the final ID. With the feature
    /// [`split-freelist`](crate::Feature::SplitFreelist) it may be higher
    /// than the [`Transaction::id`](crate::Transaction::id) that the
    /// transaction had before the prepare. A transaction that freed many
    /// pages saves them in several free-list records, with one ID each,
    /// and commits under a higher ID.
    ///
    /// Only the prepare decides this. A program may need the ID that its
    /// commit publishes, to tell its own commits from those of other
    /// writers. Such a program prepares and then commits, and does not
    /// commit at once.
    ///
    /// Such a commit cannot be undone with [`Environment::rollback`]
    /// afterwards. A program that needs the undo aborts the prepared
    /// transaction when the ID is higher than it was.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// `mdb_txn_commit` of a prepared transaction: the meta phase.
    ///
    /// It writes the meta page, which makes the changes the current
    /// snapshot. The page is synced unless
    /// [`NO_SYNC`](crate::EnvironmentFlags::NO_SYNC) or
    /// [`NO_META_SYNC`](crate::EnvironmentFlags::NO_META_SYNC) is set.
    /// Then it publishes the txnid to readers and releases the writer
    /// lock. Databases created in the transaction become visible to other
    /// transactions, as with [`RwTxn::commit`].
    ///
    /// # Failures
    ///
    /// If the write, or the sync after it, fails, the error is returned
    /// and the transaction is aborted. Then:
    ///
    /// * The meta page is put back as far as the disk allows. Its old
    ///   txnid is written, as C does.
    /// * The data file keeps the new pages, which nothing refers to.
    /// * The environment is unusable in this process. Every later
    ///   transaction fails with [`MdbError::Panic`] (`MDB_FATAL_ERROR`)
    ///   until the environment is opened again.
    ///
    /// # A commit that split the pages it freed
    ///
    /// A transaction that split the pages it freed (feature
    /// [`split-freelist`](crate::Feature::SplitFreelist)) writes two meta
    /// pages. Both are synced, also with `NO_META_SYNC`. It publishes
    /// [`id`](PreparedTxn::id) with the second page.
    ///
    /// If the second write fails, the commit stands under the first txnid
    /// and returns success. The environment is unusable in this process
    /// all the same. See `RwTxn::write_meta` and
    /// `docs/split-freelist-details.md`.
    pub fn commit(mut self) -> Result<()> {
        let Some(mut txn) = self.txn.take() else {
            return Ok(());
        };
        let rc = txn.write_meta();
        txn.end(rc.is_ok());
        rc
    }

    /// `mdb_txn_abort` of a prepared transaction: give the changes up.
    ///
    /// The meta page is not written. So the file holds what a crash
    /// between the phases leaves, see [`RwTxn::prepare`], and the next
    /// writer reuses the pages. This is the same as dropping the prepared
    /// transaction.
    pub fn abort(self) {}

    /// The same as [`RwTxn::abort_leaving_writer_mutex`], for a prepared
    /// transaction. For the C API only; not part of the API.
    #[doc(hidden)]
    pub fn abort_leaving_writer_mutex(self) {
        if let Some(txn) = self.txn {
            txn.abort_leaving_writer_mutex();
        }
    }

    /// Whether the prepare ended the transaction, because it had nothing
    /// to write. Commit and abort then do nothing.
    ///
    /// Not part of the API. The handle of the C API uses it to answer as
    /// C's ended transaction does.
    #[doc(hidden)]
    pub fn ended(&self) -> bool {
        self.txn.is_none()
    }

    /// Makes the checks of the transaction for handle `db`. An operation
    /// makes them before it looks at the state of the transaction. With
    /// `user` the operation needs a user database (C's `DB_USRVALID`),
    /// otherwise any valid one (`DB_VALID`).
    ///
    /// Returns `EINVAL` if `db` names no database of the transaction,
    /// also once the prepare ended the transaction. Returns
    /// `MdbError::BadDbi` if the handle was closed since.
    ///
    /// Not part of the API. C's operations on a prepared transaction
    /// make these checks before they fail with `MDB_BAD_TXN`.
    #[doc(hidden)]
    pub fn check_dbi(&self, db: Dbi, user: bool) -> Result<()> {
        let txn = self.txn.as_ref().ok_or_else(Error::einval)?;
        let validity = if user { DB_USRVALID } else { DB_VALID };
        txn.core.dbi_entry(db, validity).map(drop)
    }

    /// [`Transaction::db_flags`] of the transaction. Returns `EINVAL` once
    /// the prepare ended it.
    ///
    /// Not part of the API. It exists because C's `mdb_dbi_flags`,
    /// `mdb_cmp` and `mdb_dcmp` still work on a prepared transaction.
    #[doc(hidden)]
    pub fn db_flags(&self, db: Dbi) -> Result<DatabaseFlags> {
        let txn = self.txn.as_ref().ok_or_else(Error::einval)?;
        txn.db_flags(db)
    }

    /// [`Transaction::set_compare`] of the transaction, or with `dup`
    /// [`Transaction::set_dupsort`]. Returns `EINVAL` once the prepare
    /// ended the transaction.
    ///
    /// Not part of the API. It exists because C's `mdb_set_compare` and
    /// `mdb_set_dupsort` still work on a prepared transaction. They set
    /// the function of the handle.
    #[doc(hidden)]
    pub fn set_comparator(&self, db: Dbi, cmp: Option<CmpFn>, dup: bool) -> Result<()> {
        let txn = self.txn.as_ref().ok_or_else(Error::einval)?;
        if dup {
            txn.set_dupsort(db, cmp)
        } else {
            txn.set_compare(db, cmp)
        }
    }
}

/// `mdb_env_write_meta` for the meta page `toggle` (0 or 1), whose new
/// contents are `meta`. The commit and [`Environment::rollback`] use it.
///
/// It writes the tail of the page, from `mm_mapsize` on. The write goes
/// through the `O_DSYNC` descriptor, with two exceptions: the environment
/// has `NO_SYNC`, or it has `NO_META_SYNC` and `force_sync` is not set.
/// On macOS an `F_FULLFSYNC` follows the synced write. `force_sync` is
/// for a commit that split its free pages (feature `split-freelist`, see
/// `freelist`).
///
/// If the write or that sync fails:
///
/// 1. `restore`, if there is one, is written over the page with the plain
///    descriptor, so that the page in the page cache is not used.
/// 2. The environment is marked unusable (`MDB_FATAL_ERROR`).
/// 3. The error is returned.
///
/// Publishing a txnid is the business of the caller.
pub(crate) fn write_meta_page(
    env: &Environment,
    toggle: usize,
    meta: &Meta,
    restore: Option<&Meta>,
    force_sync: bool,
) -> Result<()> {
    if env.write_map() {
        return write_meta_mapped(env, toggle, meta, restore, force_sync);
    }
    let ps = env.page_size();
    let flags = env.raw_flags();
    let off = (toggle * ps + env.layout().meta_offset() + META_MAPSIZE) as u64;
    let mut buf = [0u8; META_SIZE];
    meta.write(&mut buf);
    // Write to the SYNC fd unless NO_SYNC/NO_META_SYNC. The meta fd goes
    // to the same file, but writing to it also syncs to disk.
    let no_sync = if force_sync {
        MDB_NOSYNC
    } else {
        MDB_NOSYNC | MDB_NOMETASYNC
    };
    let sync_fd = flags & no_sync == 0;
    let fd = match (sync_fd, env.meta_file()) {
        (true, Some(f)) => f,
        _ => env.data_file(),
    };
    let written = os::write_all_at(fd, &buf[META_MAPSIZE..], off).and_then(|()| {
        if cfg!(target_vendor = "apple") && sync_fd {
            // O_DSYNC does not flush the drive cache on macOS.
            if let Some(f) = env.meta_file() {
                os::fdatasync(f)?;
            }
        }
        env.injected_meta_sync_error()
    });
    if let Err(e) = written {
        // On a failure, the page cache still contains the new data.
        // Write some old data back, to prevent it from being used.
        if let Some(old) = restore {
            old.write(&mut buf);
            let _ = os::write_all_at(env.data_file(), &buf[META_MAPSIZE..], off);
        }
        env.set_fatal_error();
        return Err(e.into());
    }
    env.invalidate_map((toggle * ps) as u64, ps);
    Ok(())
}

/// [`write_meta_page`] with `MDB_WRITEMAP`, as in the `MDB_WRITEMAP`
/// branch of `mdb_env_write_meta`.
///
/// The tail of the meta page, from `mm_mapsize` on, is written through
/// the map, with `mm_txnid` last. C stores the other fields, then issues a
/// barrier, then stores the txnid. The page is then synced with
/// [`sync_meta_mapped`], unless the flags say not to.
///
/// If the sync fails, these steps follow:
///
/// 1. `restore` is written over the page in the map, as the failed write
///    is put back without the flag. C leaves the new page there
///    (`KNOWN_C_BUGS.md` row 41).
/// 2. The environment is marked unusable.
/// 3. The error is returned.
fn write_meta_mapped(
    env: &Environment,
    toggle: usize,
    meta: &Meta,
    restore: Option<&Meta>,
    force_sync: bool,
) -> Result<()> {
    if !store_meta_mapped(env, toggle, meta) {
        env.set_fatal_error();
        return Err(MdbError::Corrupted.into());
    }
    let synced =
        sync_meta_mapped(env, toggle, force_sync).and_then(|()| env.injected_meta_sync_error());
    if let Err(e) = synced {
        if let Some(old) = restore {
            store_meta_mapped(env, toggle, old);
        }
        env.set_fatal_error();
        return Err(e.into());
    }
    Ok(())
}

/// Stores the tail of `meta`, from `mm_mapsize` on, in meta page `toggle`
/// of the writable map. `mm_txnid` comes last, after a fence, as C does
/// with `MDB_WRITEMAP`.
///
/// Returns `false` and stores nothing if the map cannot take it. That is
/// so if the map is not writable, or if the file is shorter than the meta
/// pages.
fn store_meta_mapped(env: &Environment, toggle: usize, meta: &Meta) -> bool {
    let map = env.data_map();
    let off = toggle * env.page_size() + env.layout().meta_offset() + META_MAPSIZE;
    let mut buf = [0u8; META_SIZE];
    meta.write(&mut buf);
    let tail = &buf[META_MAPSIZE..];
    let (fields, txnid) = tail.split_at(tail.len() - 8);
    let stored = map.write_meta(off, fields);
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    stored && map.write_meta(off + fields.len(), txnid)
}

/// Syncs meta page `toggle` of the writable map, as `mdb_env_write_meta`
/// does with `MDB_WRITEMAP`.
///
/// * With `NO_SYNC` it does nothing. Without `force_sync`,
///   `NO_META_SYNC` has the same effect.
/// * Otherwise it calls `msync`. With `MAP_ASYNC` that is `MS_ASYNC`,
///   which promises as little as `NO_SYNC`.
/// * On macOS an `F_FULLFSYNC` follows. On Windows a synchronous sync is
///   followed by `FlushFileBuffers`.
fn sync_meta_mapped(env: &Environment, toggle: usize, force_sync: bool) -> std::io::Result<()> {
    let flags = env.raw_flags();
    let no_sync = if force_sync {
        MDB_NOSYNC
    } else {
        MDB_NOSYNC | MDB_NOMETASYNC
    };
    if flags & no_sync != 0 {
        return Ok(());
    }
    let ps = env.page_size();
    let asynchronous = flags & MDB_MAPASYNC != 0;
    env.data_map().sync(toggle * ps, ps, asynchronous)?;
    // `msync` does not flush the drive's cache on macOS, so C adds an
    // `F_FULLFSYNC` there. On Windows, `FlushViewOfFile` leaves the pages
    // in the cache of the file system. C 0.9 does not flush them there
    // (`KNOWN_C_BUGS.md` row 83).
    if cfg!(target_vendor = "apple") || (cfg!(windows) && !asynchronous) {
        os::fdatasync(env.data_file())?;
    }
    Ok(())
}

/// Writes the second meta page of a commit that split the pages it freed
/// (feature `split-freelist`, [`RwTxn::write_meta`]). Returns whether the
/// page holds `meta` afterwards.
///
/// `meta` is the snapshot of the newest meta page once more, under the
/// next txnid. It goes into meta page `meta.txnid & 1`, through the
/// synchronous descriptor unless the environment has `NO_SYNC`. On macOS
/// an `F_FULLFSYNC` follows.
///
/// With `MDB_WRITEMAP` the page is written through the map instead. It is
/// then synced as [`sync_meta_mapped`] syncs with `force_sync`.
///
/// The caller has published `meta.txnid - 1`, the newest snapshot. So no
/// reader copies this page unchecked while it is written.
///
/// Unlike [`write_meta_page`], a failure writes nothing back. The page
/// then holds either the old snapshot or this one. Both are valid, and
/// this one is the better content, because the pages of the old snapshot
/// may be reused. If the page reads back with `meta.txnid`, the write
/// reached the file and the caller may publish it.
///
/// After a failure the environment is marked unusable in this process
/// either way (`MDB_FATAL_ERROR`), as after any failed meta page write.
/// The disk failed a write.
pub(crate) fn write_duplicate_meta(env: &Environment, meta: &Meta) -> bool {
    let ps = env.page_size();
    let toggle = (meta.txnid & 1) as usize;
    let off = (toggle * ps + env.layout().meta_offset() + META_MAPSIZE) as u64;
    let mut buf = [0u8; META_SIZE];
    meta.write(&mut buf);
    let sync_fd = env.raw_flags() & MDB_NOSYNC == 0;
    let fd = match (sync_fd, env.meta_file()) {
        (true, Some(f)) => f,
        _ => env.data_file(),
    };
    let written = if env.write_map() {
        // Through the map, as the commit's first meta page.
        if store_meta_mapped(env, toggle, meta) {
            sync_meta_mapped(env, toggle, true).and_then(|()| env.injected_meta_sync_error())
        } else {
            Err(std::io::Error::other("meta page outside the map"))
        }
    } else {
        let written = os::write_all_at(fd, &buf[META_MAPSIZE..], off).and_then(|()| {
            if cfg!(target_vendor = "apple") && sync_fd {
                if let Some(f) = env.meta_file() {
                    os::fdatasync(f)?;
                }
            }
            env.injected_meta_sync_error()
        });
        env.invalidate_map((toggle * ps) as u64, ps);
        written
    };
    match written {
        Ok(()) => true,
        Err(_) => {
            env.set_fatal_error();
            env.meta_ids(toggle).is_some_and(|(_, t)| t == meta.txnid)
        }
    }
}

/// Prepares dirty page `page` for writing, as `mdb_page_flush` does. The
/// page has the flags `flags`, and pages are `ps` bytes.
///
/// It clears `P_DIRTY` and finalises the header for the format
/// ([`Layout::stamp_clean_page`](crate::format::Layout::stamp_clean_page)).
/// Returns how many bytes to write. For an overflow page that is the
/// whole run.
fn prepare_page(l: &Layout, ps: usize, page: &mut [u8], flags: u16, txnid: u64) -> usize {
    page_ops::set_flags(l, page, flags & !P_DIRTY);
    l.stamp_clean_page(page, txnid);
    let npages = if flags & P_OVERFLOW != 0 {
        page_ops::overflow_pages(l, page).unwrap_or(1) as usize
    } else {
        1
    };
    npages * ps
}

/// Writes one batch of contiguous pages at `pos`, with `pwritev`, or with
/// `pwrite` for a single buffer. A short write is `EIO`, as in C.
fn write_batch(file: &std::fs::File, bufs: &[&[u8]], pos: u64, size: usize) -> Result<()> {
    match bufs.len() {
        0 => Ok(()),
        1 => Ok(os::write_all_at(file, bufs[0], pos)?),
        _ => {
            let n = os::pwritev(file, bufs, pos)?;
            if n != size {
                return Err(crate::error::Error::errno(libc::EIO));
            }
            Ok(())
        }
    }
}
