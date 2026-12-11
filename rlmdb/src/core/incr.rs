//! Incremental backups of LMDB 1.0 environments.
//!
//! * [`Environment::incr_dump`] is `mdb_env_incr_dumpfd` (mdb.c 1.0 line
//!   11825).
//! * [`Environment::incr_dump_to_path`] is `mdb_env_incr_dump` (line
//!   11958).
//! * [`Environment::incr_load`] is `mdb_env_incr_loadfd` (line 11978).
//!
//! # The dump
//!
//! An incremental dump is a run of page records without any other
//! framing. Each record is a page, or an overflow run, as the data file
//! holds it. It starts with its page header. The page number in the
//! header (`mp_pgno`) is where the load writes the record.
//!
//! The order of the records:
//!
//! 1. The meta pages whose `mm_txnid` is above the given txnid, page 0
//!    before page 1.
//! 2. The pages from 2 to the last page of the snapshot, in file order.
//!
//! What a dump holds depends on the txnid:
//!
//! * From txnid 0, the dump holds every page that has been written. That
//!   is a full backup. `lmdb.h` asks for a txnid above zero, and `mdb.c`
//!   takes 0.
//! * From the txnid of an earlier backup, the dump holds the pages
//!   written since. They turn a copy of the file as it was then into the
//!   file as it is.
//!
//! LMDB 0.9 pages have no `mp_txnid`. So a 0.9 environment cannot be
//! dumped, and the call returns `ENOTSUP`, as the load does.
//!
//! ## How the pages are read
//!
//! The meta pages are copied while the writer lock is held, after the
//! read transaction that pins the snapshot has started. A plain copy does
//! the same (`Environment::begin_with_meta_pages`). The pages follow
//! without the lock.
//!
//! The pages are read with `pread` and not borrowed from the map. The
//! dump reads free pages too, and writers may change those while it
//! reads them.
//!
//! ## Which pages become records
//!
//! Every record is the file's own bytes at their own position. So
//! applying one is never wrong: it makes those bytes of the target equal
//! to the source's.
//!
//! The dump looks at every page position `pg` of the snapshot, up to the
//! end of the file. Past the end of the file nothing was ever written.
//! It takes the page at `pg` for a record if all of this holds:
//!
//! * The header names the page: `mp_pgno == pg`.
//! * `txnid < mp_txnid <= snapshot`. The page was written after `txnid`
//!   and is part of the snapshot that this dump pins. A larger `mp_txnid`
//!   is a free page that a writer rewrote since, or a page of an aborted
//!   transaction. With `PREV_SNAPSHOT` it is also a page of the latest
//!   commit. The meta page of that commit is left out too, because the
//!   dump is one of the previous snapshot, as a plain copy is.
//! * For an overflow header, its run of `mp_pages` pages is not empty,
//!   and ends by the last page of the snapshot and by the end of the
//!   file.
//! * The record reaches past what earlier records hold. It is then
//!   written whole, and overlaps an earlier record where it begins
//!   inside one.
//!
//! The meta pages follow the same bound (`mm_txnid <= snapshot`).
//!
//! Every page of the snapshot that was written after `txnid` is in the
//! dump. C 1.0 and rlmdb stamp each page they write with the txnid of the
//! writing transaction. So such a page carries a txnid in the range and
//! its own number, and the body of an overflow run comes with its header.
//!
//! Records for other pages only add bytes that the file of the source
//! holds there, and that the snapshot does not use. Such pages are free
//! pages, stale headers of freed runs and, by a remote chance, a page of
//! a value that looks like a header naming its own position.
//!
//! ## How C's dump differs
//!
//! C 1.0 steps from header to header instead, by one page or by
//! `mp_pages`, and takes the headers from whatever free pages hold
//! (`KNOWN_C_BUGS.md` row 72). After an overflow run is freed and partly
//! reused, C takes the bytes of the old value for headers. It then dumps
//! them under the page numbers they give, steps over live pages, or
//! fails with `EFAULT` or an endless loop.
//!
//! Where no such page is involved, and no page of a transaction after
//! the snapshot, the two dumps are the same bytes.
//!
//! # The load
//!
//! [`Environment::incr_load`] reads such page records up to the end of
//! the input. A record is a page header, then the rest of the page, or of
//! the run of `mp_pages` pages. The load writes each record at
//! `mp_pgno * page size` into the data file, as C does through the
//! descriptor of the environment.
//!
//! ## The order of the writes
//!
//! The load does not write in the order of the stream. C does: it writes
//! the meta pages first, which come first in a dump, and does not sync.
//! So a C load that stops early leaves meta pages that name pages which
//! were never written.
//!
//! Here the meta pages of a dump are held back until its data pages are
//! written and synced. Then they are written and synced in turn, as a
//! commit writes its meta page. A meta page that follows data pages
//! begins the next dump of a stream of several. The meta pages of that
//! dump are then held back in the same way. The finished file is the
//! same bytes.
//!
//! ## An interrupted load
//!
//! An interrupted load leaves the meta pages of the base. It leaves the
//! base snapshot whole only if the dump spans at most two commits after
//! the base. From the third commit on, a commit may reuse pages that the
//! base tree still names, and the dump holds their new bytes.
//!
//! Loading the dump again completes the load, because each record is
//! written at its own position.
//!
//! A stream cut at a record boundary cannot be told from a whole one.
//! C's format has neither a count nor a checksum.
//!
//! ## Other users of the environment
//!
//! C checks nothing, and `lmdb.h` asks that no other task use the
//! environment meanwhile. Here the load does three things:
//!
//! * It holds the writer lock.
//! * It makes sure that no transaction of this process can see the file
//!   change under it, see the method.
//! * Afterwards it publishes the loaded snapshot as the current one. It
//!   does so in the lock file (`mti_txnid`), or without a lock file to
//!   the other handles of the file in this process. The next
//!   transaction, here or in another process, reads the loaded snapshot.
//!
//! C leaves `mti_txnid` as it was. The next transaction of the loading
//! handle then mixes the old txnid with the new meta pages
//! (`KNOWN_C_BUGS.md` row 65).
//!
//! ## Checks of the input
//!
//! The input is checked where C fails to check it (`KNOWN_C_BUGS.md` row
//! 66):
//!
//! * The end of the input inside a page is an error. C stops at a short
//!   header and reports success, and loops for ever inside a page.
//! * A read error is an error. C ignores read errors in a header.
//! * A record with `mp_pages` 0 is `MDB_CORRUPTED`. C overruns its
//!   buffer.
//! * A record that would end past a limit is `MDB_CORRUPTED`. The limit
//!   is the largest of the map size, the size of the file and the map
//!   size of the meta pages loaded so far. C writes the record wherever
//!   its header says, also exabytes into the file.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, MutexGuard, RwLockWriteGuard};

use crate::consts::NUM_METAS;
use crate::core::copy::{read_exact_at, AlignedBuf};
use crate::core::env::{Environment, WriterState};
use crate::core::reader::{LocalReadersGuard, LockRegion};
use crate::core::txn::Transaction;
use crate::error::{Error, MdbError, Result};
use crate::format::layout::{Format, Layout, META_TXNID, V10};
use crate::format::meta::{pick_newest, Meta};
use crate::format::page::{P_META, P_OVERFLOW};
use crate::format::{get_u16, get_u32, get_u64};
use crate::os::{self, DataMap};

/// The read size of the walk of the dump. C reads its map. The size here
/// only affects speed.
const DUMP_CHUNK: usize = 4 << 20;

/// The write size of the load for the rest of an overflow run. C reads a
/// whole run into memory first. This size bounds the memory that a
/// crafted `mp_pages` takes.
const LOAD_CHUNK: usize = 1 << 20;

/// The read-ahead of the input of the load. C reads the header and the
/// rest of each page with separate `read`s.
const LOAD_BUFFER: usize = 1 << 16;

impl Environment {
    /// `mdb_env_incr_dumpfd`: write an incremental dump of the environment
    /// since transaction `txnid` to `out`.
    ///
    /// The dump holds the meta pages and the pages written by
    /// transactions after `txnid`, as they are in the data file. The
    /// module documentation of `incr` says which pages, and where the dump
    /// differs from C 1.0's.
    ///
    /// `txnid` is normally the txnid of an earlier backup. That is the
    /// `last_txnid` of [`Environment::info`] at that time, or that of the
    /// copy that the chain starts from. A `txnid` of 0 dumps every page.
    /// `lmdb.h` asks for more than 0, and C takes 0.
    ///
    /// [`Environment::incr_load`], or C 1.0's `mdb_env_incr_loadfd`,
    /// applies the dump to a copy of the file at `txnid`.
    ///
    /// # Writers
    ///
    /// Writers may continue while the dump runs. The dump shows the
    /// snapshot that was current when it began. It pins that snapshot
    /// with a read transaction. So a long dump keeps freed pages from
    /// being reused, as any reader does.
    ///
    /// Before that, the dump waits for a write transaction that is
    /// active, as C does with a lock file. Without a lock file it waits
    /// for the write transactions of the `NO_LOCK` handles of the file in
    /// this process. So a thread must not call it while it has a write
    /// transaction of the environment open.
    ///
    /// # With `PREV_SNAPSHOT`
    ///
    /// While the environment has
    /// [`PREV_SNAPSHOT`](crate::EnvironmentFlags::PREV_SNAPSHOT), the dump
    /// is one of the previous snapshot. It holds neither the meta page nor
    /// the pages of the latest commit. C 1.0's dump holds them, cut off
    /// at the end of the previous snapshot (`KNOWN_C_BUGS.md` row 72).
    ///
    /// # Errors
    ///
    /// The dump is for LMDB 1.0 environments only. It returns `ENOTSUP`
    /// for an LMDB 0.9 one, whose pages do not record the transaction
    /// that wrote them.
    ///
    /// A write to `out` that writes nothing is `MDB_SHORT_WRITE`, as in C.
    ///
    /// `out` is flushed at the end.
    pub fn incr_dump(&self, mut out: impl Write, txnid: u64) -> Result<()> {
        if self.format() != Format::V10 {
            return Err(Error::errno(libc::ENOTSUP));
        }
        let ps = self.page_size();
        let l = self.layout();
        let mut buf = AlignedBuf::new(DUMP_CHUNK.max(2 * ps));
        // Pins the snapshot until the walk is done.
        let txn = self.begin_with_meta_pages(&mut buf.as_mut()[..2 * ps])?;
        let snapshot = txn.id();
        for i in 0..NUM_METAS {
            let page = &buf.as_mut()[i * ps..(i + 1) * ps];
            let meta_txnid = get_u64(page, l.meta_offset() + META_TXNID).unwrap_or(0);
            // A newer meta page names pages that the dump does not hold.
            // Such a page comes from a commit whose meta page write
            // failed, or without a lock file from a commit of another
            // process.
            if txnid < meta_txnid && meta_txnid <= snapshot {
                write_all(&mut out, page)?;
            }
        }
        let range = Range {
            since: txnid,
            snapshot,
        };
        let mut file = FileView::new(self.data_file(), ps, buf)?;
        walk(l, &mut file, txn.core().next_pgno, range, &mut out)?;
        drop(txn);
        out.flush()?;
        Ok(())
    }

    /// `mdb_env_incr_dump`: [`Environment::incr_dump`] into a new file
    /// `path`.
    ///
    /// `path` names the file itself. C sets `MDB_NOSUBDIR` for it in the
    /// flags of the environment, which rlmdb leaves alone
    /// (`KNOWN_C_BUGS.md` row 74).
    ///
    /// The file must not exist yet. It is created as the file of a copy
    /// is, see [`Environment::copy_to_path`]: with `O_EXCL`, with mode
    /// `0666` before the umask, and not cached. If the dump fails, the
    /// file stays, with what was written.
    ///
    /// Returns `ENOTSUP` for an LMDB 0.9 environment, before the file is
    /// created.
    pub fn incr_dump_to_path(&self, path: impl AsRef<Path>, txnid: u64) -> Result<()> {
        if self.format() != Format::V10 {
            return Err(Error::errno(libc::ENOTSUP));
        }
        let nocache = self.page_size() >= os::os_page_size();
        let file = os::open_copy_target(path.as_ref(), nocache)?;
        let rc = self.incr_dump(&file, txnid);
        let closed = os::close(file);
        rc?;
        Ok(closed?)
    }

    /// `mdb_env_incr_loadfd`: apply an incremental dump read from `input`
    /// to the data file. `input` may hold several dumps, back to back.
    /// Each page is written where its header says, up to the end of the
    /// input.
    ///
    /// The dump is applied to a copy of the file at the `txnid` of the
    /// dump. That is a plain copy, or the result of the earlier loads of
    /// a chain. The load makes the file that of the dumped environment as
    /// it was when the dump began. There is one exception: a dump of C
    /// 1.0 that holds stale pages which its walk took for headers
    /// (`KNOWN_C_BUGS.md` row 72).
    ///
    /// Nothing checks that the dump fits the file. C checks nothing
    /// either.
    ///
    /// # Order and syncing
    ///
    /// The meta pages of each dump are written after its data pages. Each
    /// step is synced, whatever
    /// [`NO_SYNC`](crate::EnvironmentFlags::NO_SYNC) says. C writes the
    /// meta pages first and does not sync (row 65).
    ///
    /// An interrupted load, by an error or a crash, leaves the meta pages
    /// of the base. It leaves the snapshot of the base whole only if the
    /// dump spans at most two commits after the base. A third commit may
    /// reuse pages that the base tree still names. Loading the same dump
    /// again completes the load.
    ///
    /// A stream cut at a record boundary cannot be told from a whole one,
    /// and loads as if it were whole. C's format has neither a count nor
    /// a checksum.
    ///
    /// So load onto a copy that can be thrown away. Or keep a copy of the
    /// base, or at least have the base synced, until the load has
    /// succeeded.
    ///
    /// # Other users of the environment
    ///
    /// `lmdb.h` asks that no other task access the environment while the
    /// load runs. It also asks that the environment be opened with
    /// `MDB_WRITEMAP`. Neither C's load nor this one needs the flag. Both
    /// write through the file, with the flag or without. With
    /// [`WRITE_MAP`](crate::EnvironmentFlags::WRITE_MAP), rlmdb first syncs
    /// the map on systems that keep a file's maps apart from its
    /// descriptors.
    ///
    /// Here the rules are:
    ///
    /// * The method takes `&mut self`. No transaction of this handle can
    ///   be open, because transactions borrow the handle. So this does
    ///   not compile:
    ///
    ///   ```compile_fail
    ///   # fn f(mut env: rlmdb::Environment) -> rlmdb::Result<()> {
    ///   let txn = env.begin_ro_txn()?;
    ///   env.incr_load(std::io::empty())?;
    ///   drop(txn);
    ///   # Ok(())
    ///   # }
    ///   ```
    ///
    ///   Other handles of the file in this process exist without a lock
    ///   file, see [`Environment::in_memory_readers`]. They are checked
    ///   when the load begins. The load fails with `EBUSY` while one of
    ///   them has a read transaction, also a reset one, or a write
    ///   transaction. Their new transactions wait until the load is done.
    /// * With a lock file, the load fails with `EBUSY` while a reader of
    ///   another live process pins a snapshot. It waits for a write
    ///   transaction of another process to end, and holds the writer lock
    ///   until it is done.
    ///
    ///   C checks neither. Processes that open the environment or begin a
    ///   transaction meanwhile are still the business of the caller, as
    ///   in C.
    ///
    /// # After the load
    ///
    /// After a load that wrote meta pages, the newest of the two meta
    /// pages in the file is the current snapshot. It is published in the
    /// lock file (`mti_txnid`), so the next transaction of every process
    /// reads it. C publishes nothing (`KNOWN_C_BUGS.md` row 65).
    /// [`PREV_SNAPSHOT`](crate::EnvironmentFlags::PREV_SNAPSHOT) ends as
    /// at a commit, and the lock file is shared again.
    ///
    /// A load that wrote no meta pages leaves both alone.
    ///
    /// A load that needs a larger map fails with `MDB_MAP_RESIZED`.
    /// [`Environment::set_map_size`] with 0 adopts the loaded map size.
    ///
    /// # Errors
    ///
    /// * `ENOTSUP` for an LMDB 0.9 environment.
    /// * The error of the first write for a read-only environment, as in
    ///   C. That is `EBADF` on Unix.
    /// * The read errors of the input.
    /// * `EIO` if the input ends inside a page. It is an
    ///   [`io::ErrorKind::UnexpectedEof`].
    /// * `MDB_CORRUPTED` for a record with an overflow header of 0 pages.
    /// * `MDB_CORRUPTED` for a record that would end past the largest of
    ///   the map size, the size of the file and the map size of the meta
    ///   pages loaded so far.
    ///
    /// After an error, the pages before it stay written, as in C. The
    /// meta pages are published as they then are.
    pub fn incr_load(&mut self, input: impl Read) -> Result<()> {
        self.incr_load_shared(input)
    }

    /// [`Environment::incr_load`] through a shared reference. It is for
    /// the C API (`mdb_env_incr_loadfd`), whose handles cannot borrow the
    /// environment exclusively. It is not part of the API.
    ///
    /// It also fails with `EBUSY` if this handle has a write transaction,
    /// or a read transaction that pins a snapshot. A reset read
    /// transaction may stay, because it renews after the load. New
    /// transactions of this handle wait until the load is done.
    #[doc(hidden)]
    pub fn incr_load_shared(&self, input: impl Read) -> Result<()> {
        if self.format() != Format::V10 {
            return Err(Error::errno(libc::ENOTSUP));
        }
        let mut excl = Exclusive::take(self)?;
        let mut input = BufReader::with_capacity(LOAD_BUFFER, input);
        let mut loaded = Loaded::default();
        let rc = load(self, &excl.map, &mut input, &mut loaded);
        let published = excl.publish(self, loaded);
        rc.and(published)
    }
}

/// Writes all of `buf` to `out`, as C's `DO_WRITE` loops do for the data
/// pages. C writes the meta pages once, short or not (`KNOWN_C_BUGS.md`
/// row 73).
///
/// A write that takes nothing is `MDB_SHORT_WRITE`, which is C 1.0's code
/// for it.
fn write_all(out: &mut impl Write, mut buf: &[u8]) -> Result<()> {
    while !buf.is_empty() {
        match out.write(buf) {
            Ok(0) => return Err(MdbError::ShortWrite.into()),
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// The data file as the dump reads it: a window of it read with `pread`.
struct FileView<'f> {
    file: &'f File,
    ps: usize,
    buf: AlignedBuf,
    /// The file offset of `buf[0]`.
    start: u64,
    /// How many bytes of `buf` hold the file's.
    len: usize,
    /// The size of the file when the dump began. The snapshot of the dump
    /// lies all below it.
    size: u64,
}

impl<'f> FileView<'f> {
    fn new(file: &'f File, ps: usize, buf: AlignedBuf) -> Result<FileView<'f>> {
        Ok(FileView {
            file,
            ps,
            buf,
            start: 0,
            len: 0,
            size: os::file_size(file)?,
        })
    }

    /// The number of whole pages of the file.
    fn pages(&self) -> u64 {
        self.size / self.ps as u64
    }

    /// Returns `n` bytes of the file at `pos`. `pos + n` is at most the
    /// size of the file, and `n` is at most the size of the buffer.
    fn bytes(&mut self, pos: u64, n: usize) -> Result<&[u8]> {
        let held = self.start + self.len as u64;
        if pos < self.start || pos + n as u64 > held {
            let len = (self.buf.len() as u64).min(self.size - pos) as usize;
            read_exact_at(self.file, &mut self.buf.as_mut()[..len], pos)?;
            self.start = pos;
            self.len = len;
        }
        let off = (pos - self.start) as usize;
        Ok(&self.buf.as_mut()[off..off + n])
    }

    /// Writes the bytes of the file from `pos` to `end` to `out`. Both
    /// lie within the file.
    fn copy(&mut self, mut pos: u64, end: u64, out: &mut impl Write) -> Result<()> {
        while pos < end {
            let n = (end - pos).min(self.buf.len() as u64) as usize;
            write_all(out, self.bytes(pos, n)?)?;
            pos += n as u64;
        }
        Ok(())
    }
}

/// The transactions whose pages a dump holds. They come after `since` and
/// are at most `snapshot`, the snapshot that the dump pins.
#[derive(Debug, Clone, Copy)]
struct Range {
    since: u64,
    snapshot: u64,
}

/// The page walk of the dump, see "Which pages become records" in the
/// module documentation.
///
/// It visits every page position from 2 to `next_pgno - 1`, or to the end
/// of the file. It writes to `out` the records that [`record_pages`]
/// finds, if they reach past the records before.
fn walk(
    l: &Layout,
    file: &mut FileView<'_>,
    next_pgno: u64,
    range: Range,
    out: &mut impl Write,
) -> Result<()> {
    let ps = file.ps as u64;
    // Pages past the end of the file were never written, so no page of
    // the snapshot is there. C reads them as zeros, or dies of SIGBUS.
    let last = next_pgno.min(file.pages());
    // The first page the records so far do not hold.
    let mut covered = NUM_METAS as u64;
    for pg in NUM_METAS as u64..last {
        let mut hdr = [0u8; V10.page_hdr];
        hdr[..l.page_hdr].copy_from_slice(file.bytes(pg * ps, l.page_hdr)?);
        let Some(pages) = record_pages(l, &hdr, pg, last, range) else {
            continue;
        };
        let end = pg + pages;
        if end > covered {
            file.copy(pg * ps, end * ps, out)?;
            covered = end;
        }
    }
    Ok(())
}

/// Returns the length in pages of the record that the page at `pg` with
/// header `hdr` starts, if it starts one. It does if all of this holds:
///
/// * Its header names it (`mp_pgno`).
/// * Its `mp_txnid` is in `range`.
/// * If it is an overflow run, the run is not empty and ends by page
///   `last`. `last` is the end of the snapshot or of the file.
///
/// Returns `None` for any other page. That is a free page that holds
/// something else, such as a page of the value of a freed run or a
/// header from a later transaction. It is also a page of the snapshot
/// that was not written in the range.
fn record_pages(l: &Layout, hdr: &[u8], pg: u64, last: u64, range: Range) -> Option<u64> {
    if get_u64(hdr, 0)? != pg {
        return None;
    }
    let txnid = get_u64(hdr, l.txnid_offset()?)?;
    if txnid <= range.since || txnid > range.snapshot {
        return None;
    }
    if get_u16(hdr, l.flags_offset())? & P_OVERFLOW == 0 {
        return Some(1);
    }
    let pages = u64::from(get_u32(hdr, l.pages_offset())?);
    (pages >= 1 && pg.checked_add(pages)? <= last).then_some(pages)
}

/// What the load holds while it runs, see [`Environment::incr_load`]. The
/// field order is the drop order.
struct Exclusive<'e> {
    /// Without a lock file, the reader table of the handles of the file
    /// in this process. It is locked, and no entry is owned.
    _local_readers: Option<LocalReadersGuard<'e>>,
    /// The map of this handle, held so that none of its transactions
    /// begins.
    map: RwLockWriteGuard<'e, Arc<DataMap>>,
    /// The writer lock that every process takes. Without a lock file, it
    /// is the one that every handle of the file in this process takes.
    _writer: SharedWriter<'e>,
    /// The writer state of this handle. No write transaction of the
    /// handle runs.
    state: MutexGuard<'e, WriterState>,
}

/// The writer lock of the lock file, or the in-process one without a lock
/// file. It is released on drop.
enum SharedWriter<'e> {
    Lock(&'e LockRegion),
    Local(#[allow(dead_code)] MutexGuard<'e, ()>),
}

impl Drop for SharedWriter<'_> {
    fn drop(&mut self) {
        if let SharedWriter::Lock(lock) = self {
            lock.unlock_writer();
        }
    }
}

impl<'e> Exclusive<'e> {
    /// Takes the locks of a load, or fails with `EBUSY` (see
    /// [`Environment::incr_load_shared`]).
    fn take(env: &'e Environment) -> Result<Exclusive<'e>> {
        let busy = || Error::errno(libc::EBUSY);
        // A write transaction of this handle holds it. Waiting for it on
        // its own thread would never end.
        let state = env.try_lock_writer_state().ok_or_else(busy)?;
        let writer = match (env.lock_region(), env.local_shared()) {
            (Some(lock), _) => {
                lock.lock_writer(|| env.published_meta().map(|m| m.txnid))?;
                SharedWriter::Lock(lock)
            }
            // Held by a write transaction of another handle, maybe on this
            // thread.
            (None, Some(local)) => SharedWriter::Local(local.try_lock_writer().ok_or_else(busy)?),
            (None, None) => return Err(busy()),
        };
        // From here on no transaction of this handle begins or reads a
        // meta page, so one that has not published a snapshot yet reads
        // the loaded one.
        let map = env.lock_map();
        let local_readers = match (env.lock_region(), env.local_shared()) {
            (Some(lock), _) => {
                let (own, others) = lock.pinning_readers();
                if own + others > 0 {
                    return Err(busy());
                }
                None
            }
            (None, Some(local)) => Some(local.readers.lock_if_unowned().ok_or_else(busy)?),
            (None, None) => None,
        };
        // The load writes through the descriptor, as C's does. On some
        // systems, such as OpenBSD, a map does not share the pages of the
        // descriptor. There, what earlier commits wrote through a writable
        // map must reach the file first. Otherwise writing those pages
        // back later would undo the load.
        if os::MAP_NEEDS_INVALIDATE && env.write_map() {
            map.sync(0, map.len(), false)?;
        }
        Ok(Exclusive {
            _local_readers: local_readers,
            map,
            _writer: writer,
            state,
        })
    }

    /// After a load that wrote meta pages, publishes the newest meta page
    /// in the file as the current snapshot, and ends `PREV_SNAPSHOT` as a
    /// commit does. It publishes only if both meta pages are valid.
    /// Otherwise the next transaction fails on them.
    ///
    /// After a load that wrote pages, it also forgets the oldest reader that
    /// the writers saw. Without a lock file that value is shared, so this
    /// covers the writers of every handle of the file in this process.
    fn publish(&mut self, env: &Environment, loaded: Loaded) -> Result<()> {
        if loaded.pages || loaded.metas {
            // It only grows otherwise, and the loaded txnids may be lower.
            // `NO_LOCK` handles share the value, so this resets it for all
            // of them.
            self.state.pg_oldest = 0;
            if let Some(local) = env.local_shared() {
                local.set_pg_oldest(0);
            }
        }
        if !loaded.metas {
            return Ok(());
        }
        let Ok(newest) = newest_meta_on_file(env) else {
            return Ok(());
        };
        match (env.lock_region(), env.local_shared()) {
            (Some(lock), _) => lock.set_txnid(newest.txnid),
            (None, Some(local)) => local.set_txnid(newest.txnid),
            (None, None) => {}
        }
        env.end_prev_snapshot(newest.txnid)
    }
}

/// Returns the newer of the two meta pages of the data file. They are
/// read with `pread`, as an open reads them, because the load holds the
/// map through which `Environment::newest_meta` reads. Returns an error
/// if either page is not a valid meta page.
fn newest_meta_on_file(env: &Environment) -> Result<Meta> {
    let l = env.layout();
    let ps = env.page_size();
    let mut page = vec![0u8; l.meta_offset() + crate::format::layout::META_SIZE];
    let mut metas = [Meta::default(); NUM_METAS];
    for (i, meta) in metas.iter_mut().enumerate() {
        read_exact_at(env.data_file(), &mut page, (i * ps) as u64)?;
        *meta = Meta::read_page_with_layout(&page, l).map_err(MdbError::from)?;
    }
    Ok(metas[pick_newest(&metas)])
}

/// What a load wrote.
#[derive(Debug, Default, Clone, Copy)]
struct Loaded {
    /// Data pages.
    pages: bool,
    /// Meta pages. They are those of at least one dump of the stream,
    /// written after all of its data pages.
    metas: bool,
}

/// The record loop of `mdb_env_incr_loadfd`. The module documentation
/// says what is checked, and gives the order of the writes. `loaded` says
/// what the loop wrote, also when it fails.
fn load(
    env: &Environment,
    map: &DataMap,
    input: &mut impl Read,
    loaded: &mut Loaded,
) -> Result<()> {
    let l = env.layout();
    let ps = env.page_size();
    let file = env.data_file();
    let corrupted = || Error::from(MdbError::Corrupted);
    let mut limit = (env.map_size() as u64).max(os::file_size(file)?);
    let mut buf = vec![0u8; LOAD_CHUNK.max(ps)];
    let mut metas = HeldMetas::default();
    loop {
        let hdr = l.page_hdr;
        match read_full(input, &mut buf[..hdr])? {
            0 => break,
            n if n < hdr => return Err(truncated()),
            _ => {}
        }
        let pgno = get_u64(&buf, 0).unwrap_or(0);
        let flags = get_u16(&buf, l.flags_offset()).unwrap_or(0);
        let pages = if flags & P_OVERFLOW != 0 {
            u64::from(get_u32(&buf, l.pages_offset()).unwrap_or(0))
        } else {
            1
        };
        // No run is empty, and none starts at a meta page.
        if pages == 0 || (pgno < NUM_METAS as u64 && pages != 1) {
            return Err(corrupted());
        }
        let pos = pgno.checked_mul(ps as u64).ok_or_else(corrupted)?;
        let end = pages
            .checked_mul(ps as u64)
            .and_then(|n| pos.checked_add(n))
            .ok_or_else(corrupted)?;
        if end > limit {
            return Err(corrupted());
        }
        read_exact(input, &mut buf[hdr..ps])?;
        if pgno < NUM_METAS as u64 {
            // The pages of a dump whose meta pages raise the map size lie
            // past the map and the file. The meta pages come first.
            if flags & P_META != 0 {
                if let Ok(meta) = Meta::read_page_with_layout(&buf[..ps], l) {
                    limit = limit.max(meta.map_size);
                }
            }
            // A meta page after data pages begins the next dump of the
            // stream, so the one before is complete.
            if metas.data_since {
                metas.commit(env, map, loaded)?;
            }
            metas.pages[pgno as usize] = Some(buf[..ps].to_vec());
            continue;
        }
        write_page_bytes(file, map, &buf[..ps], pos)?;
        loaded.pages = true;
        metas.data_since = true;
        let mut at = pos + ps as u64;
        while at < end {
            let n = (end - at).min(buf.len() as u64) as usize;
            read_exact(input, &mut buf[..n])?;
            write_page_bytes(file, map, &buf[..n], at)?;
            at += n as u64;
        }
    }
    metas.commit(env, map, loaded)
}

/// The meta pages of the dump being loaded, held back until its data pages
/// are written (`KNOWN_C_BUGS.md` row 65).
#[derive(Default)]
struct HeldMetas {
    /// Meta pages 0 and 1, as the dump holds them.
    pages: [Option<Vec<u8>>; NUM_METAS],
    /// Whether data pages were written since the meta pages arrived.
    data_since: bool,
}

impl HeldMetas {
    /// Writes the held meta pages as a commit writes its meta page. The
    /// data pages written before them are synced first. Then the meta
    /// pages are written and synced in turn, whatever `NO_SYNC` says.
    ///
    /// It sets `loaded.metas` when it writes the first meta page. The
    /// snapshot in the file is then published also when a later write or
    /// the last sync fails.
    fn commit(&mut self, env: &Environment, map: &DataMap, loaded: &mut Loaded) -> Result<()> {
        self.data_since = false;
        if self.pages.iter().all(Option::is_none) {
            return Ok(());
        }
        let file = env.data_file();
        let ps = env.page_size();
        os::fdatasync(file)?;
        for (i, page) in self.pages.iter_mut().enumerate() {
            if let Some(page) = page.take() {
                // From here on the file's meta pages may have changed,
                // even if this write fails part way.
                loaded.metas = true;
                write_page_bytes(file, map, &page, (i * ps) as u64)?;
            }
        }
        os::fdatasync(file)?;
        env.injected_meta_sync_error()?;
        Ok(())
    }
}

/// `pwrite`s `bytes` at `pos` of the data file. Where the map does not
/// see such writes by itself, it also drops the copy of the bytes in the
/// map. That is the case on OpenBSD (`MDB_Invalidate`). C's load does not
/// do this, and its process normally exits.
fn write_page_bytes(file: &File, map: &DataMap, bytes: &[u8], pos: u64) -> Result<()> {
    os::write_all_at(file, bytes, pos)?;
    if os::MAP_NEEDS_INVALIDATE {
        map.invalidate(pos, bytes.len());
    }
    Ok(())
}

/// Reads until `buf` is full or the input ends. Returns how much was
/// read.
fn read_full(input: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match input.read(&mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(done)
}

/// Fills `buf` from the input. The end of the input is [`truncated`].
fn read_exact(input: &mut impl Read, buf: &mut [u8]) -> Result<()> {
    if read_full(input, buf)? < buf.len() {
        return Err(truncated());
    }
    Ok(())
}

/// The input of a load ends inside a page (`EIO` to C callers).
fn truncated() -> Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "incremental dump ends inside a page",
    )
    .into()
}
