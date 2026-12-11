//! [`Environment::rollback`]: LMDB 1.0's `mdb_env_rollback` (mdb.c 1.0
//! line 4668). It undoes the last commit, for two-phase commit protocols.
//! The first phase of such a protocol is
//! [`RwTxn::prepare`](crate::core::RwTxn::prepare).
//!
//! # What a rollback writes
//!
//! The two meta pages hold the two newest snapshots. Transaction `N` is
//! on page `N % 2` (`format::meta`). A rollback of `N` overwrites page
//! `N % 2` with a meta page that holds no snapshot. The other page, with
//! `N - 1`, is then the newest again. For every reader and writer that
//! comes later, the commit of `N` never happened. That holds for C's
//! readers and writers of either release, and for rlmdb's.
//!
//! The page written is C's, byte for byte. It is the tail that
//! `mdb_env_write_meta` writes, from `mm_mapsize` on, for a transaction
//! with these values:
//!
//! * The `MDB_db` records are zero. The exceptions are the page size and
//!   the environment flags, which are kept in the record of the free DB
//!   (`mm_psize`, `mm_flags`).
//! * `mm_last_pg` is `(pgno_t)-1`. C computes it as `mt_next_pgno - 1`
//!   with an `mt_next_pgno` of 0.
//! * `mm_txnid` is `N & 1`. This is C's `txn.mt_txnid = txnid & 1`, which
//!   selects the page.
//! * The map size is that of a commit.
//!
//! Magic and version stay. After the rollback, `mti_txnid` names `N - 1`.
//!
//! # Checks that C does not make
//!
//! rlmdb adds two checks to C's (`KNOWN_C_BUGS.md` rows 62 and 63):
//!
//! * The previous meta page must hold a committed snapshot. After the
//!   rollback of an odd `N`, the meta page that C wrote has an `mm_txnid`
//!   of 1, and C's check takes that for a snapshot.
//! * No reader may still use `N`.
//!
//! # With `MDB_PREVSNAPSHOT`
//!
//! An environment opened with `MDB_PREVSNAPSHOT` that has not committed
//! yet presents `N - 1` already. The rollback of `N` writes the same page
//! and publishes the same txnid. Then it ends the flag, as the first
//! commit would.
//!
//! C keeps the flag. The rule of the flag is to take the older meta page,
//! and that rule then picks the page the rollback wrote (`KNOWN_C_BUGS.md`
//! row 71).
//!
//! # The order of the steps
//!
//! The order is chosen for readers that begin meanwhile. They take no
//! lock.
//!
//! 1. `mti_txnid` is set to `N - 1`. New readers then take that snapshot,
//!    whose meta page is not touched.
//! 2. The reader table is checked for `N`.
//! 3. Only then is page `N % 2` written.
//!
//! A reader stores the txnid it read in its slot, and reads `mti_txnid`
//! again before it uses the snapshot (ITS#7970,
//! `LockRegion::publish_current_txnid`). All of these accesses are
//! sequentially consistent. So a reader that ends up using `N` stored it
//! before `mti_txnid` changed, and the check sees it. The check then puts
//! `mti_txnid` back.
//!
//! C writes the page first, and publishes `N & 1` on the way
//! (`mdb_env_write_meta`). A reader that begins at that moment takes
//! `N & 1` for its snapshot (`KNOWN_C_BUGS.md` row 64).
//!
//! The files and the lock file end up as C leaves them.

use crate::consts::{MDB_MAGIC, NUM_METAS};
use crate::core::commit::write_meta_page;
use crate::core::env::Environment;
use crate::core::reader::ReaderTable;
use crate::core::txn_rw::WriterLock;
use crate::error::{Error, MdbError, Result};
use crate::format::meta::{pick_newest, Meta};
use crate::format::Db;

impl Environment {
    /// `mdb_env_rollback` (LMDB 1.0): undo the last commit, transaction
    /// `txnid`, so that the snapshot before it is the current one again.
    ///
    /// This exists for two-phase commit protocols. The local transaction
    /// has committed, after [`RwTxn::prepare`] and
    /// [`PreparedTxn::commit`]. Another participant that had prepared
    /// then fails to commit. This call takes the local commit back.
    ///
    /// `txnid` is the ID of the committed transaction. It comes from
    /// [`PreparedTxn::id`], or from
    /// [`Transaction::id`](crate::Transaction::id) of the `RwTxn`.
    ///
    /// # Limits
    ///
    /// `lmdb.h` warns about two things:
    ///
    /// * The function may not be called twice in a row.
    /// * No other operation, by any process, may happen on the
    ///   environment between the commit of `txnid` and this call.
    ///
    /// In particular nothing may have read the new snapshot or written
    /// after it. Once the snapshot is rolled back, its pages are free
    /// again:
    ///
    /// * Pages it took from the free list are on the free list of the
    ///   previous snapshot.
    /// * Pages it added at the end of the file lie past the last page of
    ///   the previous snapshot.
    ///
    /// The next writer overwrites those pages, and the next commit gets
    /// `txnid` again.
    ///
    /// Handles of databases that the rolled-back transaction created stay
    /// open. They name a database that does not exist, as after another
    /// process deleted it.
    ///
    /// # What is written
    ///
    /// The meta page of `txnid` is overwritten with one that holds no
    /// snapshot. The bytes are C's, see the module documentation of
    /// `rollback`. The page is synced as the meta page of a commit is.
    /// So it is not synced with
    /// [`NO_SYNC`](crate::EnvironmentFlags::NO_SYNC) or
    /// [`NO_META_SYNC`](crate::EnvironmentFlags::NO_META_SYNC). Then new
    /// read transactions take the previous snapshot. The previous meta
    /// page and the data pages are not touched.
    ///
    /// # Locking
    ///
    /// The call takes the writer lock for its duration, like a write
    /// transaction. It waits while another process writes. It also waits
    /// while an [`RwTxn`] or a [`PreparedTxn`] of this environment is open
    /// on another thread.
    ///
    /// One that is open on the calling thread deadlocks the call, as a
    /// second [`Environment::begin_rw_txn`] would. Roll back after the
    /// commit, not from within another transaction.
    ///
    /// Without a lock file ([`NO_LOCK`](crate::EnvironmentFlags::NO_LOCK))
    /// the writer lock and the reader check cover this process only, as
    /// for write transactions.
    ///
    /// # Errors
    ///
    /// `MdbError::CantRollback` changes nothing.
    ///
    /// * `MdbError::CantRollback` if the newest snapshot is not `txnid`.
    ///   Either another transaction committed since, or `txnid` is wrong.
    /// * `MdbError::CantRollback` if there is no snapshot before `txnid`.
    ///   That is the case for the first commit of a new environment. It
    ///   is also the case when the previous snapshot was rolled back,
    ///   which makes this a second rollback in a row.
    ///
    ///   C's check is that the previous meta page has a txnid other than
    ///   0. A rollback leaves `txnid & 1` there. So after the rollback of
    ///   an odd txnid, C would roll back again and leave no snapshot at
    ///   all (`KNOWN_C_BUGS.md` row 62). Here the previous meta page must
    ///   also hold a snapshot that a commit wrote.
    /// * `MdbError::CantRollback` if the previous meta page holds the same
    ///   snapshot as the newest one, that is, the same trees and the same
    ///   last page. The rollback would change no data.
    ///
    ///   A commit that split its free pages leaves the meta pages like
    ///   this (feature [`split-freelist`](crate::Feature::SplitFreelist)).
    ///   Such a commit cannot be undone. The refusal keeps a two-phase
    ///   commit from taking a rollback for an undo. C 1.0 rolls back to
    ///   the same data and reports success.
    ///
    ///   A program that needs the undo aborts the prepared transaction
    ///   when [`PreparedTxn::id`] is higher than the ID of the
    ///   transaction was.
    /// * `MdbError::CantRollback` if a read transaction still reads
    ///   `txnid`. Rolling back under it would let the next writer
    ///   overwrite pages that it reads. The check covers the read
    ///   transactions of every process that uses the lock file. Without a
    ///   lock file it covers those of this process.
    ///
    ///   C does not check this. `lmdb.h` forbids the situation
    ///   (`KNOWN_C_BUGS.md` row 63). The reader slot of a process that
    ///   died counts until [`Environment::reader_check`] clears it.
    /// * `EACCES` for a read-only environment. C fails when it writes the
    ///   page, with `EBADF`, and makes the environment unusable.
    /// * An I/O error if the meta page cannot be written or synced. The
    ///   old meta page is then written back. As after a failed commit,
    ///   every later transaction of this process fails with
    ///   [`MdbError::Panic`]. C writes back only the txnid and the last
    ///   page of the old meta page, over the zeroed records
    ///   (`KNOWN_C_BUGS.md` row 64).
    ///
    /// # With `PREV_SNAPSHOT`
    ///
    /// With [`PREV_SNAPSHOT`](crate::EnvironmentFlags::PREV_SNAPSHOT),
    /// before the first commit of the environment, the environment reads
    /// the previous snapshot and reports its txnid
    /// ([`Environment::info`]). That txnid is one less than the newest
    /// commit, because the meta pages hold consecutive txnids. So the
    /// txnid to roll back is the reported one plus one. A rollback of the
    /// reported txnid fails, as it is not the newest commit.
    ///
    /// The rollback is the one without the flag. It makes the same
    /// checks, writes the same page and publishes the previous txnid.
    /// After it, the flag ends as after the first commit:
    ///
    /// * The exclusive lock on the lock file becomes a shared lock.
    /// * The environment reports and reads the snapshot that is now the
    ///   newest. That is the one it read already.
    ///
    /// C keeps the flag. The flag then picks the page that the rollback
    /// wrote, which holds no snapshot, until the next commit
    /// (`KNOWN_C_BUGS.md` row 71).
    ///
    /// [`RwTxn`]: crate::RwTxn
    /// [`RwTxn::prepare`]: crate::RwTxn::prepare
    /// [`PreparedTxn`]: crate::PreparedTxn
    /// [`PreparedTxn::id`]: crate::PreparedTxn::id
    /// [`PreparedTxn::commit`]: crate::PreparedTxn::commit
    pub fn rollback(&self, txnid: u64) -> Result<()> {
        if self.is_read_only() {
            return Err(Error::errno(libc::EACCES));
        }
        let _lock = WriterLock::acquire(self)?;
        let metas = [self.read_meta(0)?, self.read_meta(1)?];
        let newest = pick_newest(&metas);
        let (current, previous) = (metas[newest], metas[newest ^ 1]);
        // C's check.
        if previous.txnid == 0 || current.txnid != txnid {
            return Err(MdbError::CantRollback.into());
        }
        // These two checks are not in C.
        //
        // The previous page must be a snapshot, and not the page that a
        // rollback wrote (row 62).
        //
        // The newest page must be where its txnid puts it. A damaged file
        // could hold equal txnids, and the page written would then be the
        // previous one.
        if !holds_snapshot(&previous) || newest != (txnid & 1) as usize {
            return Err(MdbError::CantRollback.into());
        }
        // This check is not in C. A commit that split the pages it freed
        // wrote its snapshot into both meta pages (feature
        // `split-freelist`, `RwTxn::write_meta`). Rolling it back would
        // publish the previous page and leave the data as it is. That is
        // not an undo, but a two-phase commit would take it for one. C's
        // rollback does just that. Rolling back any commit that changed
        // nothing is refused in the same way.
        if previous.dbs == current.dbs && previous.last_pgno == current.last_pgno {
            return Err(MdbError::CantRollback.into());
        }
        // From here on, new readers take the previous snapshot. After
        // that, no reader may be left on `txnid`, see "The order of the
        // steps" in the module documentation. A failure puts back what
        // was published. That is `txnid`. With PREV_SNAPSHOT it is the
        // previous txnid already.
        let published = self.published_txnid();
        self.publish_txnid(previous.txnid);
        if self.readers().pins(txnid) {
            self.publish_txnid(published);
            return Err(MdbError::CantRollback.into());
        }
        let free = current.dbs[0];
        let rolled_back = Meta {
            magic: MDB_MAGIC,
            version: self.layout().data_version,
            address: 0,
            // As in mdb_env_write_meta: the map size of the other page,
            // or that of this process if it is larger.
            map_size: previous.map_size.max(self.map_size() as u64),
            dbs: [
                Db {
                    pad: free.pad,
                    flags: free.flags,
                    ..Db::default()
                },
                Db::default(),
            ],
            // mt_next_pgno - 1 with mt_next_pgno 0.
            last_pgno: u64::MAX,
            txnid: txnid & 1,
        };
        if let Err(e) = write_meta_page(self, newest, &rolled_back, Some(&current), false) {
            self.publish_txnid(published);
            return Err(e);
        }
        // With PREV_SNAPSHOT the environment stepped back from `txnid`
        // already, and now `txnid` is gone. The flag has done its work.
        // End it as the first commit does: share the lock and report the
        // newest meta page. C keeps the flag (row 71).
        self.end_prev_snapshot(previous.txnid)
    }

    /// Returns the last committed txnid, which new read transactions
    /// take. It is `mti_txnid`. Without a lock file it is the state that
    /// the handles of the file in this process share.
    fn published_txnid(&self) -> u64 {
        match self.readers() {
            ReaderTable::Shared(lock) => lock.txnid(),
            ReaderTable::Local(local) => local.txnid(),
        }
    }

    /// Sets the last committed txnid, which new read transactions take.
    /// It is `mti_txnid`. Without a lock file it is the state that the
    /// handles of the file in this process share. The caller holds the
    /// writer lock.
    pub(crate) fn publish_txnid(&self, txnid: u64) {
        match self.readers() {
            ReaderTable::Shared(lock) => lock.set_txnid(txnid),
            ReaderTable::Local(local) => local.set_txnid(txnid),
        }
    }
}

/// Whether `meta` holds a snapshot that a commit wrote.
///
/// That is the case if its last page covers the meta pages and is not
/// `(pgno_t)-1`, the value in a page that a rollback wrote.
/// `TxnCore::set_snapshot` takes a snapshot under the same condition
/// (`KNOWN_C_BUGS.md` row 49).
fn holds_snapshot(meta: &Meta) -> bool {
    meta.last_pgno >= NUM_METAS as u64 - 1 && meta.last_pgno != u64::MAX
}
