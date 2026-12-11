//! Cursors of a write transaction, and how the write path reaches pages.
//!
//! # Why write cursors hold page numbers
//!
//! A C cursor is a stack of page *pointers*. Writes move pages around: a
//! clean page is copied to a dirty buffer (`mdb_page_touch`), a page is
//! split or merged, a node moves. C keeps every open cursor of the
//! transaction valid. After each such change it walks
//! `txn->mt_cursors[dbi]` and patches the `mc_pg` and `mc_ki` of the
//! cursors. These are the "cursor fixups".
//!
//! In safe Rust a cursor cannot hold a reference into a buffer that the
//! same transaction then mutates. So a write cursor ([`WCursor`]) stores
//! page *numbers*. Within one transaction they identify pages exactly as
//! C's pointers do: a touched page gets a new number, just as it gets a
//! new pointer in C.
//!
//! Every access looks the page up again. It looks in the dirty list
//! first, then in the map (`TxnCore::page`). If the cursor knows the slot
//! of the page in the dirty list, it goes there directly, see below.
//!
//! One page has no number: a `P_SUBP` sub-page, which is stored inside a
//! leaf node. A sub-cursor on it records [`SUBPAGE`], and the page is
//! found through the current node of its main cursor. That makes C's
//! `XCURSOR_REFRESH` implicit, which points a sub-cursor at its node
//! again after the node moved.
//!
//! # Dirty-list slots
//!
//! Next to each page number a write cursor keeps the slot of the page in
//! the dirty list (`WCursor::pg_slot`, a [`PageSlot`]). The slot is the
//! stable place of the buffer of the page in the list of the transaction,
//! see `super::dirty`.
//!
//! The accessors here try that slot first. They then reach a page of the
//! transaction's own list in O(1), where C follows a pointer. The
//! accessors are [`RwTxn::page_of`], [`RwTxn::page_mut_of`],
//! [`RwTxn::page_touch`] and the reload of read cursors.
//!
//! The slot is a hint. It is checked against the page number on every
//! use, so it needs no upkeep for correctness. A page number can change
//! without the slot: in a split, in a merge, in a fixup that copies the
//! stack of another cursor, or in a read operation that moves the cursor.
//! The old slot then simply misses, and the page is searched by number.
//! That is exactly what happened before slots existed.
//!
//! Slots are recorded where they are known for free:
//!
//! * `mdb_page_touch` finds or creates the dirty page of every level of a
//!   cursor before each change, and stores its slot. It also stores it in
//!   the other cursors that it moves to a new page.
//! * A write through a cursor stores the slot it found.
//!
//! Spills, nested transactions and commits need no special handling, see
//! the invalidation rules in `super::dirty`.
//!
//! # Tracking
//!
//! All cursors of a write transaction live in an [`Arena`] that the
//! transaction owns. A cursor is named by a [`CRef`]: the index of a slot,
//! and whether it is the main cursor or the sub-cursor.
//!
//! A slot is *tracked* when C would link it into `mt_cursors[dbi]`. That
//! holds for:
//!
//! * user cursors ([`RwCursor`](crate::core::RwCursor)),
//! * the temporary cursor of `mdb_put`,
//! * the temporary copies that `WITH_CURSOR_TRACKING` links in during
//!   splits and rebalances.
//!
//! Fixup loops iterate the tracked slots of a DBI, exactly like C walks
//! the list.
//!
//! A [`CursorId`](crate::core::txn_rw::CursorId) handed out for the C API
//! carries two things: the identity of the arena, which is unique in the
//! process, and a generation number of its slot. So an id of another
//! transaction, of any environment, cannot reach a slot. Neither can an
//! id of a closed cursor.
//!
//! # Reading through a write cursor
//!
//! Searching and moving are the job of the read path (`super::cursor`,
//! faithful ports of `mdb_cursor_set` and its relatives).
//! [`RwTxn::read_op`] does three things:
//!
//! 1. It rebuilds a read `Cursor` from the state of a write cursor, and
//!    resolves each page number for that.
//! 2. It runs the operation.
//! 3. It stores the resulting positions back. The page numbers are taken
//!    from the page headers.
//!
//! Values that a read operation returns borrow the transaction, so write
//! code copies what it keeps.
//!
//! The most common read operation is a step to the next or previous item
//! on the same page: `MDB_NEXT`, `MDB_PREV` and their `_DUP` and `_NODUP`
//! forms in a scan. For that step, building read cursors for the whole
//! stacks and storing them back would be most of the cost. So the step
//! runs on the write cursor's own state instead ([`step_in_place`]):
//!
//! * It reads only the leaf. For a step to the next duplicate of a key it
//!   reads the sub-cursor's page too.
//! * It changes only the index that moves. For a step into a key's
//!   duplicates on a sub-page it also sets the few fields of the
//!   sub-cursor.
//! * It uses the read path's own step within a page, on a one-level
//!   cursor over that page.
//!
//! Every other case is left to the general path.
//!
//! The positioning of every `mdb_put` and `mdb_del` runs on the stack of
//! the write cursor itself too ([`RwTxn::seek_key`],
//! [`RwTxn::seek_last`]). That positioning is `MDB_SET`, and
//! `mdb_cursor_last` for `MDB_APPEND`, on the fresh cursor.
//!
//! It takes the same steps as the read path and leaves the same state.
//! But it does not build a read cursor and store it back, and it finds
//! the page of each level through its slot.
//!
//! Only on a node with duplicates is the sub-cursor set up as the read
//! path does it, with a read operation on the sub-cursor alone.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::cmp::Comparator;
use crate::consts::*;
use crate::core::cursor::{
    corrupted, cursor_first, cursor_last, empty_page, enter_subpage, node_read, search_page,
    single_neighbour_on_page, step_on_page, Cursor, Walk, C_DEL, C_EOF, C_INITIALIZED, C_SUB,
};
use crate::core::dbi::{TxnDb, DB_DIRTY, DB_DUPDATA, DB_USRVALID, DB_VALID};
use crate::core::dirty::PageSlot;
use crate::core::page_ops;
use crate::core::ro_cursor::{CursorOp, Entry};
use crate::core::txn::TxnCore;
use crate::core::txn_rw::{RwTxn, TXN_ERROR, TXN_SPILLS};
use crate::error::{MdbError, Result};
use crate::format::node::{F_DUPDATA, F_SUBDATA};
use crate::format::page::P_DIRTY;
use crate::format::{Db, Layout, PageRef};

/// The page number recorded in `pg[0]` of a sub-cursor whose tree is a
/// `P_SUBP` sub-page. The page lives in the current leaf node of the main
/// cursor.
pub(crate) const SUBPAGE: u64 = P_INVALID - 1;

/// Where the `MDB_db` record of a cursor lives (`mc_db`). That is the
/// table of the transaction, or the `mx_db` of the sub-cursor of a slot.
/// Copies of a cursor (`mdb_cursor_copy`) share the record, as in C.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DbRef {
    /// `&txn->mt_dbs[dbi]`.
    Txn(usize),
    /// `&mc->mc_xcursor->mx_db` of the slot.
    Sub(usize),
}

/// The state of a write cursor (`MDB_cursor` with page numbers instead of
/// page pointers).
#[derive(Clone, Debug)]
pub(crate) struct WCursor {
    /// `mc_dbi`.
    pub(crate) dbi: usize,
    /// `mc_db`.
    pub(crate) db: DbRef,
    /// `mc_pg`, as page numbers (`SUBPAGE` for a sub-page root).
    pub(crate) pg: [u64; CURSOR_STACK],
    /// Where each page of `pg` was last found in the dirty list. This is a
    /// hint that is checked before use, see the module documentation.
    pub(crate) pg_slot: [PageSlot; CURSOR_STACK],
    /// `mc_ki`.
    pub(crate) ki: [u16; CURSOR_STACK],
    /// `mc_snum`.
    pub(crate) snum: usize,
    /// `mc_top`.
    pub(crate) top: usize,
    /// `mc_flags` (`C_*`).
    pub(crate) flags: u8,
    /// The tree is a `P_SUBP` sub-page (sub-cursors only).
    pub(crate) subp: bool,
    /// The walk of the read cursor this one is loaded into
    /// ([`Cursor::walk`]), kept from one read operation to the next.
    pub(crate) walk: Walk,
}

impl WCursor {
    /// `mdb_cursor_init` / `mdb_xcursor_init0`: an unpositioned cursor.
    pub(crate) fn new(dbi: usize, db: DbRef, flags: u8) -> WCursor {
        WCursor {
            dbi,
            db,
            pg: [P_INVALID; CURSOR_STACK],
            pg_slot: [PageSlot::NONE; CURSOR_STACK],
            ki: [0; CURSOR_STACK],
            snum: 0,
            top: 0,
            flags,
            subp: false,
            walk: Walk::default(),
        }
    }

    /// Makes this cursor what [`WCursor::new`] returns, in place. Cursors
    /// are large, and building one and moving it into its arena slot was
    /// a measurable part of every `mdb_put`.
    ///
    /// The slot hints are left as they are, because they are checked
    /// before use.
    fn reset(&mut self, dbi: usize, db: DbRef, flags: u8) {
        self.dbi = dbi;
        self.db = db;
        self.pg.fill(P_INVALID);
        self.ki.fill(0);
        self.snum = 0;
        self.top = 0;
        self.flags = flags;
        self.subp = false;
        self.walk = Walk::default();
    }

    /// `C_INITIALIZED`.
    #[inline]
    pub(crate) fn is_init(&self) -> bool {
        self.flags & C_INITIALIZED != 0
    }

    /// `C_SUB`.
    #[inline]
    pub(crate) fn is_sub(&self) -> bool {
        self.flags & C_SUB != 0
    }

    /// `mc_ki[mc_top]`.
    #[inline]
    pub(crate) fn ki_top(&self) -> usize {
        usize::from(self.ki[self.top])
    }

    /// `mc_pg[mc_top]`.
    #[inline]
    pub(crate) fn pg_top(&self) -> u64 {
        self.pg[self.top]
    }

    /// `mdb_cursor_push` for a page number.
    pub(crate) fn push(&mut self, pgno: u64) -> Result<()> {
        if self.snum >= CURSOR_STACK {
            return Err(MdbError::CursorFull.into());
        }
        self.top = self.snum;
        self.snum += 1;
        self.pg[self.top] = pgno;
        self.ki[self.top] = 0;
        Ok(())
    }

    /// `mdb_cursor_pop`.
    pub(crate) fn pop(&mut self) {
        if self.snum > 0 {
            self.snum -= 1;
            if self.snum > 0 {
                self.top -= 1;
            } else {
                self.flags &= !C_INITIALIZED;
            }
        }
    }
}

/// The sub-cursor of a `MDB_DUPSORT` cursor (`MDB_xcursor`).
#[derive(Clone, Debug)]
pub(crate) struct XState {
    /// `mx_cursor`.
    pub(crate) c: WCursor,
    /// `mx_db`.
    pub(crate) db: Db,
    /// `mx_dbflag`.
    pub(crate) dbflag: u8,
    /// `mx_dbx.md_cmp`: the duplicate order.
    pub(crate) cmp: Comparator,
}

/// One cursor of the arena: a main cursor and, for `MDB_DUPSORT`
/// databases, its sub-cursor.
#[derive(Clone, Debug)]
pub(crate) struct Slot {
    pub(crate) main: WCursor,
    pub(crate) x: Option<XState>,
    /// Linked into `mt_cursors[dbi]`.
    pub(crate) tracked: bool,
    live: bool,
    /// Bumped whenever the slot is freed, for [`CursorId`](crate::core::CursorId) validation.
    pub(crate) gen: u32,
    /// Nesting depth of the transaction that opened the cursor (0 = the
    /// top-level transaction).
    ///
    /// A nested transaction keeps the cursors of its ancestors up to date
    /// (C's `mdb_cursor_shadow`), and they are usable through it
    /// (`RwTxn::cursor_slot`). It closes only its own
    /// (`RwTxn::close_cursor`).
    pub(crate) owner: u32,
}

/// Names a cursor in the arena: the main cursor of a slot or its
/// sub-cursor (`&mc->mc_xcursor->mx_cursor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CRef {
    pub(crate) slot: usize,
    pub(crate) sub: bool,
}

impl CRef {
    /// The main cursor of `slot`.
    pub(crate) fn main(slot: usize) -> CRef {
        CRef { slot, sub: false }
    }

    /// The sub-cursor of `slot`.
    pub(crate) fn sub(slot: usize) -> CRef {
        CRef { slot, sub: true }
    }
}

/// The cursors of a write transaction. A nested transaction takes over
/// the arena of its parent while it runs (`mdb_cursor_shadow`) and gives
/// it back when it ends (`mdb_cursors_close`).
///
/// Every arena has an identity ([`Arena::id`]) that no other arena of the
/// process has had. A new arena gets a fresh one. So does an arena that is
/// emptied at the end of a top-level transaction ([`Arena::clear`]). The
/// environment then keeps that arena for the next write transaction.
///
/// A nested transaction works in the arena of its parent, identity
/// included. So the identity names one top-level transaction and its
/// children. A [`CursorId`](crate::core::CursorId) that carries it cannot
/// reach a cursor of any other transaction, of this environment or
/// another one.
#[derive(Debug)]
pub(crate) struct Arena {
    slots: Vec<Slot>,
    free: Vec<usize>,
    /// Nesting depth of the transaction currently using the arena.
    depth: u32,
    /// The arena's identity (see above).
    id: u64,
}

impl Default for Arena {
    /// An empty arena with a fresh identity.
    fn default() -> Arena {
        Arena {
            slots: Vec::new(),
            free: Vec::new(),
            depth: 0,
            id: next_arena_id(),
        }
    }
}

/// Returns a fresh [`Arena`] identity from a counter of the process. Its
/// 64 bits do not wrap. 0 is never handed out.
fn next_arena_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl XState {
    /// `mdb_xcursor_init0`: the unpositioned sub-cursor of slot `slot` on
    /// `dbi`, ordering duplicates by `cmp`.
    fn new(dbi: usize, slot: usize, cmp: Comparator) -> XState {
        XState {
            c: WCursor::new(dbi, DbRef::Sub(slot), C_SUB),
            db: Db::empty(0),
            dbflag: 0,
            cmp,
        }
    }

    /// [`XState::new`] in place (see [`WCursor::reset`]).
    fn reset(&mut self, dbi: usize, slot: usize, cmp: Comparator) {
        self.c.reset(dbi, DbRef::Sub(slot), C_SUB);
        self.db = Db::empty(0);
        self.dbflag = 0;
        self.cmp = cmp;
    }
}

impl Arena {
    /// `mdb_cursor_init`: a new slot holding an unpositioned cursor on
    /// `dbi`. For a `MDB_DUPSORT` database it also holds the sub-cursor,
    /// and `dup_cmp` is the duplicate order. A free slot is reset in
    /// place.
    pub(crate) fn open(&mut self, dbi: usize, dup_cmp: Option<Comparator>, tracked: bool) -> usize {
        let i = match self.free.pop() {
            Some(i) => {
                self.slots[i].main.reset(dbi, DbRef::Txn(dbi), 0);
                i
            }
            None => {
                self.slots.push(Slot {
                    main: WCursor::new(dbi, DbRef::Txn(dbi), 0),
                    x: None,
                    tracked,
                    live: true,
                    gen: 0,
                    owner: self.depth,
                });
                self.slots.len() - 1
            }
        };
        let s = &mut self.slots[i];
        match (dup_cmp, &mut s.x) {
            (Some(cmp), Some(x)) => x.reset(dbi, i, cmp),
            (Some(cmp), None) => s.x = Some(XState::new(dbi, i, cmp)),
            (None, _) => s.x = None,
        }
        s.tracked = tracked;
        s.live = true;
        s.owner = self.depth;
        i
    }

    /// Stores a new cursor and returns its slot.
    pub(crate) fn alloc(&mut self, main: WCursor, x: Option<XState>, tracked: bool) -> usize {
        let owner = self.depth;
        match self.free.pop() {
            Some(i) => {
                let s = &mut self.slots[i];
                s.main = main;
                s.x = x;
                s.tracked = tracked;
                s.live = true;
                s.owner = owner;
                i
            }
            None => {
                self.slots.push(Slot {
                    main,
                    x,
                    tracked,
                    live: true,
                    gen: 0,
                    owner,
                });
                self.slots.len() - 1
            }
        }
    }

    /// Nesting depth of the transaction using the arena.
    pub(crate) fn depth(&self) -> u32 {
        self.depth
    }

    /// The arena's identity, for [`CursorId`](crate::core::CursorId)
    /// validation (see [`Arena`]).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Hands the arena to a transaction at nesting depth `depth`.
    pub(crate) fn set_depth(&mut self, depth: u32) {
        self.depth = depth;
    }

    /// Copies of the live slots (`mc_backup` of `mdb_cursor_shadow`), to
    /// put back with [`Arena::restore`] if a nested transaction aborts.
    pub(crate) fn backup(&self) -> Vec<(usize, Slot)> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.live)
            .map(|(i, s)| (i, s.clone()))
            .collect()
    }

    /// Puts slots saved by [`Arena::backup`] back (`*mc = *bk` in
    /// `mdb_cursors_close` without merge). Their generation numbers have
    /// not changed, because a slot is only freed by the transaction that
    /// owns it.
    pub(crate) fn restore(&mut self, backup: Vec<(usize, Slot)>) {
        for (i, s) in backup {
            if let Some(dst) = self.slots.get_mut(i) {
                *dst = s;
            }
        }
    }

    /// Frees every slot opened at nesting depth `depth`. Those are the
    /// cursors of a nested transaction that ends.
    pub(crate) fn release_owned(&mut self, depth: u32) {
        for i in 0..self.slots.len() {
            if self.slots[i].owner == depth {
                self.release(i);
            }
        }
    }

    /// Frees a slot (`mdb_cursor_close`, or the end of a temporary cursor).
    pub(crate) fn release(&mut self, slot: usize) {
        if let Some(s) = self.slots.get_mut(slot) {
            if s.live {
                s.live = false;
                s.tracked = false;
                s.gen = s.gen.wrapping_add(1);
                self.free.push(slot);
            }
        }
    }

    /// Frees every slot (`mdb_cursors_close` at the end of a top-level
    /// transaction) and gives the arena a fresh identity. The ids of the
    /// cursors of the transaction are void from here on, also in the next
    /// transaction that reuses the arena.
    pub(crate) fn clear(&mut self) {
        for i in 0..self.slots.len() {
            self.release(i);
        }
        self.id = next_arena_id();
    }

    /// Number of slots, live or not (bounds for fixup loops).
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// The slot, if it is live.
    pub(crate) fn slot(&self, i: usize) -> Option<&Slot> {
        self.slots.get(i).filter(|s| s.live)
    }

    /// Mutable access to a live slot.
    pub(crate) fn slot_mut(&mut self, i: usize) -> Option<&mut Slot> {
        self.slots.get_mut(i).filter(|s| s.live)
    }

    /// The cursor `c`. Panics on a dangling `CRef`, which would be a bug in
    /// the write path. Ids from users are validated before use.
    pub(crate) fn cur(&self, c: CRef) -> &WCursor {
        let s = &self.slots[c.slot];
        if c.sub {
            &s.x.as_ref().expect("sub-cursor of a non-DUPSORT cursor").c
        } else {
            &s.main
        }
    }

    /// Mutable access to the cursor `c`.
    pub(crate) fn cur_mut(&mut self, c: CRef) -> &mut WCursor {
        let s = &mut self.slots[c.slot];
        if c.sub {
            &mut s.x.as_mut().expect("sub-cursor of a non-DUPSORT cursor").c
        } else {
            &mut s.main
        }
    }

    /// The sub-cursor of slot `slot`, for its record (`mc_db` of a
    /// sub-cursor). Panics if there is none, which would be a bug in the
    /// write path, because only sub-cursors refer to it.
    fn sub_record(&self, slot: usize) -> &XState {
        self.slots[slot].x.as_ref().expect("sub-cursor record")
    }

    /// For a fixup loop over `mt_cursors[dbi]`: returns the cursor of
    /// tracked slot `i` to adjust (`m3`), if slot `i` is tracked on `dbi`.
    /// With `sub` the loop runs on behalf of a cursor with `C_SUB`, and
    /// the result is the sub-cursor of the slot.
    pub(crate) fn peer(&self, i: usize, dbi: usize, sub: bool) -> Option<CRef> {
        let s = self.slot(i)?;
        if !s.tracked || s.main.dbi != dbi {
            return None;
        }
        if sub {
            s.x.as_ref().map(|_| CRef::sub(i))
        } else {
            Some(CRef::main(i))
        }
    }
}

/// The identity of the page of a cursor at one level, for C's
/// `mc_pg[i] == mp` comparisons. It is a page number, or the sub-page in
/// leaf `leaf` at node `idx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageId {
    Pg(u64),
    Sub { leaf: u64, idx: u16 },
}

/// Returns the sub-page that a sub-cursor of `slot` walks. That is the
/// data of the current node of the main cursor.
///
/// Returns `None` if that node holds no sub-page. The sub-cursor is then
/// left over from an earlier key, which C allows. The read operations set
/// the sub-cursor up again before they use it.
fn subpage_of<'t>(
    core: &'t TxnCore<'_>,
    arena: &Arena,
    slot: usize,
) -> Result<Option<PageRef<'t>>> {
    let m = &arena.slots[slot].main;
    if m.snum == 0 || m.pg[m.top] == SUBPAGE {
        return Ok(None);
    }
    let leaf = core.page_by_slot(m.pg[m.top], m.pg_slot[m.top])?;
    match leaf.node(usize::from(m.ki[m.top])) {
        Some(n) if n.flags() & (F_DUPDATA | F_SUBDATA) == F_DUPDATA => {
            let data = n.inline_data().ok_or_else(corrupted)?;
            Ok(Some(
                PageRef::with_layout(data, n.layout()).ok_or_else(corrupted)?,
            ))
        }
        _ => Ok(None),
    }
}

/// The bytes of clean (mapped) page `pgno` of `map`.
fn clean_page(map: &crate::os::DataMap, ps: usize, pgno: u64) -> Result<&[u8]> {
    let off = usize::try_from(pgno)
        .ok()
        .and_then(|p| p.checked_mul(ps))
        .ok_or(MdbError::PageNotFound)?;
    map.slice(off, ps)
        .ok_or_else(|| MdbError::PageNotFound.into())
}

/// Rebuilds the read cursor for `c`.
fn build_read<'t>(
    core: &'t TxnCore<'_>,
    arena: &Arena,
    c: CRef,
    db: Db,
    cmp: Comparator,
) -> Result<Cursor<'t>> {
    let mut rc = Cursor::new(db, cmp, 0, core.layout);
    load_read(core, arena, c, &mut rc)?;
    Ok(rc)
}

/// Loads the state of cursor `c` into `out`, a fresh read cursor for its
/// tree (see [`build_read`]).
fn load_read<'t>(
    core: &'t TxnCore<'_>,
    arena: &Arena,
    c: CRef,
    out: &mut Cursor<'t>,
) -> Result<()> {
    let w = arena.cur(c);
    let sub = if w.subp {
        Some(
            subpage_of(core, arena, c.slot)?
                .unwrap_or_else(|| PageRef::from_parts(empty_page(), core.layout)),
        )
    } else {
        None
    };
    let snum = w.snum.min(CURSOR_STACK);
    out.walk = w.walk;
    out.load(w.flags, &w.ki, snum, w.top, sub, |i| match sub {
        Some(sp) if i == 0 => Ok(sp),
        _ => core.page_by_slot(w.pg[i], w.pg_slot[i]),
    })
}

/// Stores a read cursor's position back into `w`.
fn store_back(w: &mut WCursor, rc: &Cursor<'_>) {
    w.flags = rc.flags;
    w.snum = rc.depth();
    w.top = rc.top_level();
    w.ki = *rc.ki_array();
    w.subp = rc.subpage().is_some();
    w.walk = rc.walk;
    for i in 0..w.snum {
        w.pg[i] = if i == 0 && w.subp {
            SUBPAGE
        } else {
            rc.page_at(i).pgno()
        };
    }
}

/// Builds the read cursors of slot `c.slot` (main and sub-cursor) for an
/// operation on the main cursor `c`, or only the sub-cursor if `c` is one.
pub(crate) fn read_cursors<'t>(
    core: &'t TxnCore<'_>,
    arena: &Arena,
    c: CRef,
) -> Result<(Cursor<'t>, Option<Cursor<'t>>)> {
    let (db, cmp) = db_and_cmp(core, arena, c);
    let mc = build_read(core, arena, c, db, cmp)?;
    let mx = match (&arena.slots[c.slot].x, c.sub) {
        (Some(x), false) => Some(build_read(core, arena, CRef::sub(c.slot), x.db, x.cmp)?),
        _ => None,
    };
    Ok((mc, mx))
}

/// Stores the state of read cursors built by [`read_cursors`] back.
pub(crate) fn write_back(arena: &mut Arena, c: CRef, mc: &Cursor<'_>, mx: Option<&Cursor<'_>>) {
    store_back(arena.cur_mut(c), mc);
    if let (Some(mx), Some(x)) = (mx, arena.slots[c.slot].x.as_mut()) {
        store_back(&mut x.c, mx);
        x.db = mx.db;
        x.cmp = mx.cmp;
    }
}

/// `mdb_page_search` and `mdb_page_search_root` (mdb.c line 5630) on the
/// stack of the unpositioned write cursor `w` itself, see
/// [`RwTxn::seeks_in_place`].
///
/// It puts the root of the tree on the stack and descends to the leaf for
/// `key`. With `None` it descends to the last leaf (`MDB_PS_LAST`). `db`
/// is the record of the tree, whose root must not be `P_INVALID`, and
/// `cmp` is its key order. Returns the leaf.
///
/// # The same result as the read path
///
/// These are the steps that `Cursor::page_search` takes for an
/// unpositioned cursor, in the same order. So the stack, the indices and
/// the flags end up as [`RwTxn::read_op`] would store them back, also
/// when a step fails. Page numbers are taken from the page headers, as
/// there.
///
/// # What is saved
///
/// Building the read cursor and storing it back is saved, and so are most
/// page lookups.
///
/// The page of each level is first looked for through the slot that the
/// cursor has for that level, from its last position. The cursor of
/// `mdb_put` keeps the slots from put to put, and consecutive operations
/// mostly pass the same root and branch pages. The slot that is found is
/// stored, so the `mdb_page_touch` that follows needs no search either.
#[inline(always)]
fn descend<'t>(
    core: &'t TxnCore<'_>,
    w: &mut WCursor,
    db: &Db,
    cmp: Comparator,
    key: Option<&[u8]>,
) -> Result<PageRef<'t>> {
    let (mut mp, slot) = core.page_and_slot(db.root, w.pg_slot[0])?;
    w.walk = Walk::default();
    w.pg[0] = mp.pgno();
    w.pg_slot[0] = slot;
    w.snum = 1;
    w.top = 0;
    while mp.is_branch() {
        let nkeys = mp.num_keys();
        if nkeys == 0 {
            return Err(corrupted());
        }
        let i = match key {
            None => nkeys - 1,
            Some(key) => {
                let (i, found, exact) = search_page(mp, cmp, db.pad as usize, key)?;
                w.ki[w.top] = i as u16;
                let i = w.ki_top();
                if !found {
                    nkeys - 1
                } else if exact {
                    i
                } else {
                    i.checked_sub(1).ok_or_else(corrupted)?
                }
            }
        };
        let node = mp.node(i).ok_or_else(corrupted)?;
        let level = w.snum;
        let hint = w.pg_slot.get(level).copied().unwrap_or(PageSlot::NONE);
        let (child, slot) = core.page_and_slot(node.child_pgno(), hint)?;
        w.ki[w.top] = i as u16;
        // mdb_cursor_push
        if level >= CURSOR_STACK {
            return Err(MdbError::CursorFull.into());
        }
        w.pg[level] = child.pgno();
        w.pg_slot[level] = slot;
        w.ki[level] = 0;
        w.top = level;
        w.snum = level + 1;
        mp = child;
    }
    if !mp.is_leaf() {
        return Err(corrupted());
    }
    w.flags |= C_INITIALIZED;
    w.flags &= !C_EOF;
    Ok(mp)
}

/// Returns the key of item `ki` of leaf `mp`. `ksize` is the `P_LEAF2` key
/// size of the leaf.
///
/// The item is read as `read_position` and the end of `cursor_set` read
/// it for a main cursor. So the data is read too, following `F_BIGDATA`,
/// for its checks.
///
/// Returns `None` for a node with duplicates. The caller reads its key
/// after it has set up the sub-cursor ([`RwTxn::enter_dups`]), as those
/// functions do.
fn read_item<'t>(
    core: &'t TxnCore<'_>,
    mp: PageRef<'t>,
    ki: usize,
    ksize: usize,
) -> Result<Option<&'t [u8]>> {
    if !mp.is_leaf() {
        return Err(corrupted());
    }
    if mp.is_leaf2() {
        return mp.leaf2_key(ki, ksize).ok_or_else(corrupted).map(Some);
    }
    let leaf = mp.node(ki).ok_or_else(corrupted)?;
    if leaf.is_dupdata() {
        return Ok(None);
    }
    node_read(core, leaf)?;
    leaf.key().ok_or_else(corrupted).map(Some)
}

/// Steps the main cursor of `slot` in place: `MDB_NEXT`, `MDB_PREV` and
/// their `_DUP` and `_NODUP` forms (`op`), when the step stays on the
/// cursor's leaf. In a tree with duplicates, the step may instead stay on
/// the sub-cursor's page.
///
/// The result is what [`RwTxn::read_op`] with `cursor_next` or
/// `cursor_prev` gives in these cases. The difference is the cost: no read
/// cursors are built for the whole stacks and stored back.
///
/// * Only the leaf is looked up. That goes through its slot in the dirty
///   list, which is kept for the next step.
/// * Only the index that moves is changed. After such a step the read
///   path stores the flags, the other levels and the walks back
///   unchanged, so there is nothing else to store.
///
/// Returns `None`, with nothing changed, when the step cannot be made in
/// place. The caller then takes the general path from the same state.
/// Such cases are: a cursor that is not on an item, a cursor after a
/// delete or past an end, the end of a page, an item on overflow pages, a
/// step into a key's duplicates in a sub-DB, and a page that cannot be
/// read.
///
/// # Trees without duplicates
///
/// The step is the read path's step within a page (`next_in_page`,
/// `prev_in_page`), through [`step_on_page`].
///
/// # Trees with duplicates
///
/// The steps are those of `cursor_next` and `cursor_prev`:
///
/// * **On a key with duplicates.** `MDB_NEXT`, `MDB_PREV` and the `_DUP`
///   forms move the sub-cursor to the next or previous duplicate on its
///   page. That page is the sub-page inside the leaf node, or the
///   sub-cursor's leaf in a sub-DB. The `_NODUP` forms move the main
///   cursor to the neighbouring key.
/// * **On a key with a single data item.** `MDB_NEXT`, `MDB_PREV` and the
///   `_NODUP` forms move the main cursor to the neighbouring key. The
///   `_DUP` forms take the general path.
///
/// A move of the main cursor to the neighbouring key is made in place in
/// two cases:
///
/// * The neighbour has a single data item. If the cursor came from a key
///   with a single data item too, the sub-cursor is marked unpositioned,
///   as the read path does with `reset_sub`. If it came from a key with
///   duplicates, the sub-cursor is left alone.
/// * The neighbour has its duplicates on a sub-page. The sub-cursor is set
///   up on that sub-page, on its first duplicate for a forward step and on
///   its last for a backward step, as `read_position` does. See
///   [`enter_subpage`].
///
/// # Difference from the general path
///
/// The general path re-reads the page number of every level of both
/// stacks from the page headers, and fails if one of those pages cannot
/// be read. This function makes the same check for the pages it steps on.
/// It does not read the other levels at all, and it does not read a
/// sub-cursor that it marks unpositioned or sets up anew.
///
/// That matters only in a damaged file: a page whose header names another
/// page, or a sub-cursor's page that cannot be read. There this function
/// keeps the cursor's page numbers as they are. The general path would
/// replace them with what the headers say, or fail.
///
/// # Arguments
///
/// `e` is the transaction's view of the cursor's database: `mc_db` and
/// `mc_dbx` of a main cursor, as `db_and_cmp` reads them.
///
/// This is a function over the transaction's parts and not a method. The
/// item it returns then borrows only `core`, and the caller can still
/// change the cursors when the result is `None`.
#[inline]
pub(crate) fn step_in_place<'t>(
    core: &'t TxnCore<'_>,
    arena: &mut Arena,
    slot: usize,
    e: &TxnDb,
    op: CursorOp,
) -> Option<Entry<'t>> {
    let forward = matches!(op, CursorOp::Next | CursorOp::NextDup | CursorOp::NextNoDup);
    let s = arena.slots.get_mut(slot)?;
    let w = &mut s.main;
    let top = w.top;
    if w.flags & (C_INITIALIZED | C_EOF | C_DEL) != C_INITIALIZED
        || w.subp
        || w.db != DbRef::Txn(w.dbi)
        || top >= w.snum
    {
        return None;
    }
    let pgno = *w.pg.get(top)?;
    let (leaf, found) = core.page_and_slot(pgno, w.pg_slot[top]).ok()?;
    if leaf.pgno() != pgno {
        return None;
    }
    if u32::from(e.db.flags) & MDB_DUPSORT == 0 {
        let (kv, ki) = step_on_page(leaf, w.ki[top], w.flags, e.db, e.key_cmp, forward)?;
        w.ki[top] = ki;
        // Keep the leaf's slot in the dirty list. The next step finds a
        // dirty leaf through it.
        w.pg_slot[top] = found;
        return Some((kv.key, kv.data));
    }
    let x = s.x.as_mut()?;
    let w = &mut s.main;
    if !leaf.is_leaf() || leaf.is_leaf2() {
        return None;
    }
    let node = leaf.node(usize::from(w.ki[top]))?;
    let dups_op = matches!(op, CursorOp::NextDup | CursorOp::PrevDup);
    let nodup_op = matches!(op, CursorOp::NextNoDup | CursorOp::PrevNoDup);
    if node.is_dupdata() && !nodup_op {
        // Move the sub-cursor to the next or previous duplicate on its
        // page.
        let key = node.key()?;
        let xc = &mut x.c;
        let xtop = xc.top;
        if xc.flags & C_INITIALIZED == 0 || xc.db != DbRef::Sub(slot) || xtop >= xc.snum {
            return None;
        }
        let (xpage, xfound) = if xc.subp {
            if xtop != 0 || node.flags() & (F_DUPDATA | F_SUBDATA) != F_DUPDATA {
                return None;
            }
            let sub = PageRef::with_layout(node.inline_data()?, node.layout())?;
            (sub, PageSlot::NONE)
        } else {
            let xpgno = *xc.pg.get(xtop)?;
            let (p, f) = core.page_and_slot(xpgno, xc.pg_slot[xtop]).ok()?;
            if p.pgno() != xpgno {
                return None;
            }
            (p, f)
        };
        let (dup, xki) = step_on_page(xpage, xc.ki[xtop], xc.flags, x.db, x.cmp, forward)?;
        xc.ki[xtop] = xki;
        if !xc.subp {
            xc.pg_slot[xtop] = xfound;
        }
        w.pg_slot[top] = found;
        return Some((key, dup.key));
    }
    if !node.is_dupdata() && dups_op {
        return None;
    }
    // Move the main cursor to the neighbouring key, if that key has a
    // single data item.
    if let Some((kv, ki)) =
        single_neighbour_on_page(leaf, w.ki[top], w.flags, e.db, e.key_cmp, forward)
    {
        if !node.is_dupdata() {
            // As `reset_sub` does: the sub-cursor is no longer on an item.
            x.c.flags &= !(C_INITIALIZED | C_EOF);
        }
        w.ki[top] = ki;
        w.pg_slot[top] = found;
        return Some((kv.key, kv.data));
    }
    // Otherwise move the main cursor to a neighbouring key whose
    // duplicates are on a sub-page. The sub-cursor goes to their first
    // duplicate (`forward`) or to their last.
    let ki = if forward {
        usize::from(w.ki[top]) + 1
    } else {
        usize::from(w.ki[top]).checked_sub(1)?
    };
    let next = leaf.node(ki)?;
    let (xdb, xcmp, xki, xflags, dup) = enter_subpage(next, e.db.flags, x.cmp, forward)?;
    let key = next.key()?;
    // Set the sub-cursor to the state the general path leaves there.
    // On that path, `read_position` runs `mdb_xcursor_init1` and then
    // `cursor_first` or `cursor_last`, and `write_back` stores the result.
    // After a step from a key with a single data item, this takes the
    // place of `reset_sub`.
    let xc = &mut x.c;
    xc.flags = xflags;
    xc.snum = 1;
    xc.top = 0;
    xc.ki[0] = xki;
    xc.subp = true;
    xc.pg[0] = SUBPAGE;
    xc.walk = Walk::default();
    x.db = xdb;
    x.cmp = xcmp;
    // `ki < NUMKEYS`, so it fits an `indx_t`.
    w.ki[top] = ki as u16;
    w.pg_slot[top] = found;
    Some((key, dup))
}

/// The record and key order of cursor `c`.
fn db_and_cmp(core: &TxnCore<'_>, arena: &Arena, c: CRef) -> (Db, Comparator) {
    match arena.cur(c).db {
        DbRef::Txn(dbi) => {
            let dbs = core.dbs.borrow();
            let e = &dbs[dbi];
            (e.db, e.key_cmp)
        }
        DbRef::Sub(slot) => {
            let x = arena.sub_record(slot);
            (x.db, x.cmp)
        }
    }
}

impl<'env> RwTxn<'env> {
    // --- cursor state --------------------------------------------------------

    /// The state of cursor `c`.
    pub(crate) fn cur(&self, c: CRef) -> &WCursor {
        self.w.cursors.cur(c)
    }

    /// Mutable state of cursor `c`.
    pub(crate) fn cur_mut(&mut self, c: CRef) -> &mut WCursor {
        self.w.cursors.cur_mut(c)
    }

    /// `*mc->mc_db` (a copy).
    pub(crate) fn db_of(&self, c: CRef) -> Db {
        match self.cur(c).db {
            DbRef::Txn(dbi) => self.core.dbs.borrow()[dbi].db,
            DbRef::Sub(slot) => self.w.cursors.sub_record(slot).db,
        }
    }

    /// `mc->mc_db`, for updating the record.
    pub(crate) fn db_mut(&mut self, c: CRef) -> &mut Db {
        match self.cur(c).db {
            DbRef::Txn(dbi) => &mut self.core.dbs.get_mut()[dbi].db,
            DbRef::Sub(slot) => {
                &mut self
                    .w
                    .cursors
                    .slot_mut(slot)
                    .and_then(|s| s.x.as_mut())
                    .expect("sub-cursor record")
                    .db
            }
        }
    }

    /// `mc->mc_dbx->md_cmp`.
    pub(crate) fn cmp_of(&self, c: CRef) -> Comparator {
        match self.cur(c).db {
            DbRef::Txn(dbi) => self.core.dbs.borrow()[dbi].key_cmp,
            DbRef::Sub(slot) => self.w.cursors.sub_record(slot).cmp,
        }
    }

    /// `mc->mc_dbx->md_dcmp` of a main cursor.
    pub(crate) fn dcmp_of(&self, c: CRef) -> Option<Comparator> {
        self.core.dbs.borrow()[self.cur(c).dbi].dup_cmp
    }

    /// `*mc->mc_dbflag`.
    pub(crate) fn dbflag(&self, c: CRef) -> u8 {
        if c.sub {
            self.w
                .cursors
                .slot(c.slot)
                .and_then(|s| s.x.as_ref())
                .map_or(0, |x| x.dbflag)
        } else {
            self.core.dbs.borrow()[self.cur(c).dbi].state
        }
    }

    /// `*mc->mc_dbflag |= bits` for a main cursor.
    pub(crate) fn set_dbflag(&mut self, c: CRef, bits: u8) {
        if !c.sub {
            let dbi = self.cur(c).dbi;
            self.core.dbs.get_mut()[dbi].state |= bits;
        }
    }

    /// `mdb_cursor_init`: a new cursor slot on `dbi`. It is linked into
    /// the tracked list if `tracked` is set, as for `mdb_cursor_open` and
    /// `mdb_put`. The record of the DBI must be fresh.
    pub(crate) fn open_slot(&mut self, dbi: usize, tracked: bool) -> usize {
        let dup_cmp = self.core.dbs.borrow()[dbi].dup_order();
        self.w.cursors.open(dbi, dup_cmp, tracked)
    }

    /// Frees a cursor slot.
    pub(crate) fn close_slot(&mut self, slot: usize) {
        self.w.cursors.release(slot);
    }

    /// `mdb_cursor_copy(mc, &mn)` with `mn.mc_xcursor = NULL`: a temporary
    /// copy of `mc`. It is tracked if `tracked` is set
    /// (`WITH_CURSOR_TRACKING`). A copy of a sub-cursor is reached through
    /// a dummy main cursor, as in C.
    pub(crate) fn copy_cursor(&mut self, mc: CRef, tracked: bool) -> CRef {
        let copy = self.cur(mc).clone();
        if copy.is_sub() {
            let dummy = WCursor::new(copy.dbi, DbRef::Txn(copy.dbi), C_INITIALIZED);
            let x = XState {
                c: copy,
                db: Db::empty(0),
                dbflag: 0,
                cmp: Comparator::Memn,
            };
            CRef::sub(self.w.cursors.alloc(dummy, Some(x), tracked))
        } else {
            CRef::main(self.w.cursors.alloc(copy, None, tracked))
        }
    }

    /// Copies the state of `src` into `dst` (`mdb_cursor_copy(src, dst)`).
    pub(crate) fn copy_state(&mut self, src: CRef, dst: CRef) {
        let s = self.cur(src).clone();
        let d = self.cur_mut(dst);
        d.dbi = s.dbi;
        d.db = s.db;
        d.snum = s.snum;
        d.top = s.top;
        d.flags = s.flags;
        d.subp = s.subp;
        d.pg[..s.snum].copy_from_slice(&s.pg[..s.snum]);
        d.pg_slot[..s.snum].copy_from_slice(&s.pg_slot[..s.snum]);
        d.ki[..s.snum].copy_from_slice(&s.ki[..s.snum]);
    }

    // --- pages -----------------------------------------------------------------

    /// The page size.
    #[inline]
    pub(crate) fn psize(&self) -> usize {
        self.core.env.page_size()
    }

    /// The page layout of the environment. It is a `&'static`, so it can
    /// be held across a mutable borrow of a page.
    ///
    /// It is derived again from the format. The page edits that it is
    /// passed to then fold its numbers into constants, see `PageRef::l`.
    #[inline]
    pub(crate) fn layout(&self) -> &'static Layout {
        self.core.layout.format.layout()
    }

    /// Identity of the page of `c` at `level` (`mc->mc_pg[level]`).
    pub(crate) fn page_id(&self, c: CRef, level: usize) -> PageId {
        let w = self.cur(c);
        if level == 0 && w.subp {
            match self.w.cursors.slot(c.slot) {
                Some(s) if s.main.snum > 0 => PageId::Sub {
                    leaf: s.main.pg[s.main.top],
                    idx: s.main.ki[s.main.top],
                },
                _ => PageId::Sub {
                    leaf: P_INVALID,
                    idx: 0,
                },
            }
        } else {
            PageId::Pg(w.pg[level])
        }
    }

    /// The page of `c` at `level`, for reading.
    pub(crate) fn page_of(&self, c: CRef, level: usize) -> Result<PageRef<'_>> {
        let w = self.cur(c);
        if level == 0 && w.subp {
            return subpage_of(&self.core, &self.w.cursors, c.slot)?.ok_or_else(corrupted);
        }
        self.core.page_by_slot(w.pg[level], w.pg_slot[level])
    }

    /// The top page of `c` (`mc->mc_pg[mc->mc_top]`), for reading.
    pub(crate) fn top_page(&self, c: CRef) -> Result<PageRef<'_>> {
        self.page_of(c, self.cur(c).top)
    }

    /// The bytes of the page of `c` at `level`, for writing. The page must
    /// be dirty, that is, touched. A sub-page is written inside its dirty
    /// leaf. The slot of the page is stored back into the cursor.
    pub(crate) fn page_mut_of(&mut self, c: CRef, level: usize) -> Result<&mut [u8]> {
        let ps = self.psize();
        let l = self.layout();
        let w = self.w.cursors.cur(c);
        if level == 0 && w.subp {
            let m = &mut self.w.cursors.slot_mut(c.slot).ok_or_else(corrupted)?.main;
            let (leaf, idx) = (m.pg[m.top], usize::from(m.ki[m.top]));
            let slot = self
                .core
                .dirty
                .resolve(m.pg_slot[m.top], leaf)
                .ok_or_else(corrupted)?;
            m.pg_slot[m.top] = slot;
            let buf = self.core.dirty.at_mut(slot, leaf).ok_or_else(corrupted)?;
            let range = page_ops::node_data_range(l, &buf[..ps], idx).ok_or_else(corrupted)?;
            return Ok(&mut buf[range]);
        }
        let pgno = w.pg[level];
        let slot = self
            .core
            .dirty
            .resolve(w.pg_slot[level], pgno)
            .ok_or_else(corrupted)?;
        self.cur_mut(c).pg_slot[level] = slot;
        let buf = self.core.dirty.at_mut(slot, pgno).ok_or_else(corrupted)?;
        Ok(&mut buf[..ps])
    }

    /// The top page of `c`, for writing.
    pub(crate) fn top_page_mut(&mut self, c: CRef) -> Result<&mut [u8]> {
        let top = self.cur(c).top;
        self.page_mut_of(c, top)
    }

    /// A dirty page by number, for writing (`ps` bytes, or the whole run).
    pub(crate) fn dirty_mut(&mut self, pgno: u64) -> Result<&mut [u8]> {
        self.core.dirty.get_mut(pgno).ok_or_else(corrupted)
    }

    // --- read operations on write cursors ----------------------------------------

    /// Runs a read-path operation on cursor `c` and, for a main cursor, on
    /// its sub-cursor. Then it stores the resulting positions back.
    ///
    /// The state is stored back even if the operation fails. C cursors
    /// keep the position that a failed search left them at, and
    /// `mdb_cursor_put` relies on that to find the insertion point.
    pub(crate) fn read_op<R>(
        &mut self,
        c: CRef,
        f: impl for<'t> FnOnce(&'t TxnCore<'env>, &mut Cursor<'t>, Option<&mut Cursor<'t>>) -> Result<R>,
    ) -> Result<R> {
        // `read_cursors`, with both cursors built in place on this stack
        // frame. They are large, and moving them is measurably slow.
        let core = &self.core;
        let arena = &self.w.cursors;
        let (db, cmp) = db_and_cmp(core, arena, c);
        let mut mc = Cursor::new(db, cmp, 0, core.layout);
        load_read(core, arena, c, &mut mc)?;
        let mut x_store;
        let mut mx = match (&arena.slots[c.slot].x, c.sub) {
            (Some(x), false) => {
                x_store = Cursor::new(x.db, x.cmp, 0, core.layout);
                load_read(core, arena, CRef::sub(c.slot), &mut x_store)?;
                Some(&mut x_store)
            }
            _ => None,
        };
        let res = f(core, &mut mc, mx.as_deref_mut());
        write_back(&mut self.w.cursors, c, &mc, mx.as_deref());
        res
    }

    // --- positioning on a write cursor's own stack -------------------------------

    /// Whether `mc` can be positioned on its own stack
    /// ([`RwTxn::seek_key`], [`RwTxn::seek_last`]) and need not go through
    /// [`RwTxn::read_op`].
    ///
    /// That holds for an unpositioned main cursor whose sub-cursor, if it
    /// has one, holds no pages, as `mdb_cursor_init` leaves it. That is
    /// the cursor that `mdb_put` and `mdb_del` open for every call.
    /// Everything else takes the read path.
    #[inline]
    pub(crate) fn seeks_in_place(&self, mc: CRef) -> bool {
        let s = &self.w.cursors.slots[mc.slot];
        !mc.sub
            && !s.main.is_init()
            && matches!(s.main.db, DbRef::Txn(_))
            && s.x.as_ref().is_none_or(|x| x.c.snum == 0 && !x.c.subp)
    }

    /// The `reset_sub` that `cursor_set` and `cursor_last` begin with, for
    /// a cursor that [`RwTxn::seeks_in_place`]. Afterwards the sub-cursor
    /// is no longer on an item. The read path stores the rest of the state
    /// of such a sub-cursor back unchanged.
    fn reset_sub_in_place(&mut self, mc: CRef) {
        if let Some(x) = self.w.cursors.slot_mut(mc.slot).and_then(|s| s.x.as_mut()) {
            x.c.flags &= !(C_INITIALIZED | C_EOF);
        }
    }

    /// The duplicates branch of `cursor_set` and `cursor_last`, for a main
    /// cursor `mc` that was positioned in place on a node with duplicates.
    /// Returns the key of the node.
    ///
    /// It points the sub-cursor at the duplicates
    /// ([`RwTxn::xcursor_init1`]). Then it puts the sub-cursor on the
    /// first of them, or with `last` on the last. It uses the
    /// `cursor_first` or `cursor_last` of the read path for that, on the
    /// sub-cursor alone.
    ///
    /// The sub-cursor and its record end up as through [`RwTxn::read_op`]
    /// on the main cursor. `mx_dbflag` is also set, as C's
    /// `mdb_xcursor_init1` sets it.
    ///
    /// # A sub-DB record without a root
    ///
    /// Such a record is `MDB_CORRUPTED`. C never writes one, because the
    /// node of a key goes with its last duplicate.
    ///
    /// Through the read path, the `cursor_first` on it fails with
    /// `MDB_NOTFOUND`. `mdb_put` takes that for a missing key and inserts
    /// the key a second time. C does the same, in `_mdb_cursor_put` after
    /// `mdb_cursor_set`. In place, the put fails and changes nothing.
    fn enter_dups(&mut self, mc: CRef, last: bool) -> Result<&[u8]> {
        if self.w.cursors.slots[mc.slot].x.is_none() {
            // A node with duplicates in a tree without them.
            return Err(corrupted());
        }
        self.xcursor_init1(mc)?;
        let x = self.w.cursors.slots[mc.slot]
            .x
            .as_ref()
            .ok_or_else(corrupted)?;
        if !x.c.subp && x.db.root == P_INVALID {
            return Err(corrupted());
        }
        if x.c.subp && !last {
            // `cursor_first` on a sub-page. `xcursor_init1` left the
            // sub-cursor initialised on its first item, so it does not
            // move. Only `read_position` reads the item, for its checks.
            // A sub-cursor reads no data.
            let ksize = x.db.pad as usize;
            let sp = self.page_of(CRef::sub(mc.slot), 0)?;
            let item = if !sp.is_leaf() {
                None
            } else if sp.is_leaf2() {
                sp.leaf2_key(0, ksize)
            } else {
                sp.node(0).filter(|n| !n.is_dupdata()).and_then(|n| n.key())
            };
            item.ok_or_else(corrupted)?;
        } else {
            self.read_op(CRef::sub(mc.slot), |txn, x, _| {
                let dup = if last {
                    cursor_last(txn, x, None)
                } else {
                    cursor_first(txn, x, None)
                };
                dup.map(|_| ())
            })?;
        }
        let leaf = self.top_page(mc)?;
        leaf.node(self.cur(mc).ki_top())
            .and_then(|n| n.key())
            .ok_or_else(corrupted)
    }

    /// `mdb_cursor_set` with `MDB_SET` for a cursor that
    /// [`RwTxn::seeks_in_place`], in a tree with record `db` and key order
    /// `cmp`.
    ///
    /// It does what `cursor_set(.., CursorOp::Set, true)` through
    /// [`RwTxn::read_op`] does for such a cursor, step for step, see
    /// [`descend`]. The errors are the same, and so is the cursor state
    /// afterwards, also when it fails.
    ///
    /// Returns `false` where that returns `MDB_NOTFOUND`. The cursor then
    /// sits where `key` would go.
    pub(crate) fn seek_key(
        &mut self,
        mc: CRef,
        db: &Db,
        cmp: Comparator,
        key: &[u8],
    ) -> Result<bool> {
        if key.is_empty() {
            return Err(MdbError::BadValSize.into());
        }
        self.reset_sub_in_place(mc);
        if db.root == P_INVALID {
            return Ok(false);
        }
        let core = &self.core;
        let w = self.w.cursors.cur_mut(mc);
        let mp = descend(core, w, db, cmp, Some(key))?;
        let ksize = db.pad as usize;
        let (i, _, exact) = search_page(mp, cmp, ksize, key)?;
        w.ki[w.top] = i as u16;
        if !exact {
            return Ok(false);
        }
        // set1: the descent left C_INITIALIZED set and C_EOF clear. Read
        // the item as `cursor_set` does, for its checks.
        if read_item(core, mp, w.ki_top(), ksize)?.is_none() {
            self.enter_dups(mc, false)?;
        }
        Ok(true)
    }

    /// `mdb_cursor_last` as `mdb_cursor_put` uses it for `MDB_APPEND`, for
    /// a cursor that [`RwTxn::seeks_in_place`], in a tree with record
    /// `db`.
    ///
    /// It does what `cursor_last_for_append` through [`RwTxn::read_op`]
    /// does for such a cursor, see [`RwTxn::seek_key`].
    ///
    /// Returns `f` of the last key, or of `None` for an empty leaf. For an
    /// empty leaf, the cursor is left before the first slot of the leaf
    /// (`mc_ki` 0xffff), as there.
    pub(crate) fn seek_last<R>(
        &mut self,
        mc: CRef,
        db: &Db,
        cmp: Comparator,
        f: impl FnOnce(Option<&[u8]>) -> R,
    ) -> Result<R> {
        self.reset_sub_in_place(mc);
        if db.root == P_INVALID {
            return Err(MdbError::NotFound.into());
        }
        let core = &self.core;
        let w = self.w.cursors.cur_mut(mc);
        let mp = descend(core, w, db, cmp, None)?;
        let nkeys = mp.num_keys();
        if nkeys == 0 {
            if !mp.is_leaf() {
                return Err(corrupted());
            }
            w.ki[w.top] = u16::MAX;
            w.flags |= C_INITIALIZED | C_EOF;
            return Ok(f(None));
        }
        w.ki[w.top] = (nkeys - 1) as u16;
        w.flags |= C_INITIALIZED | C_EOF;
        match read_item(core, mp, w.ki_top(), db.pad as usize)? {
            Some(last) => Ok(f(Some(last))),
            None => Ok(f(Some(self.enter_dups(mc, true)?))),
        }
    }

    /// `mdb_page_search` with `MDB_PS_MODIFY`: descends to the leaf for
    /// `key`, or to the first or last leaf with `PS_FIRST` or `PS_LAST`.
    /// It touches every page on the way, root first, as C does while
    /// descending.
    pub(crate) fn page_search_modify(
        &mut self,
        mc: CRef,
        key: Option<&[u8]>,
        flags: u8,
    ) -> Result<()> {
        if self.w.flags & crate::core::txn_rw::TXN_BLOCKED != 0 {
            return Err(MdbError::BadTxn.into());
        }
        self.read_op(mc, |txn, c, _| c.page_search(txn, key, flags))?;
        let snum = self.cur(mc).snum;
        for level in 0..snum {
            self.cur_mut(mc).top = level;
            self.page_touch(mc)?;
        }
        self.cur_mut(mc).top = snum.saturating_sub(1);
        Ok(())
    }

    // --- touching ------------------------------------------------------------------

    /// `mdb_page_touch` (mdb.c line 2494): makes the top page of `mc`
    /// writable.
    ///
    /// For a clean page:
    ///
    /// 1. The page is copied to a newly allocated page number.
    /// 2. The old number goes on the free list of the transaction.
    /// 3. The parent branch node, or the DB root, is pointed at the copy.
    /// 4. Every other cursor on the old page moves to the copy.
    ///
    /// # Pages that keep their number
    ///
    /// * Sub-pages live inside a dirty leaf and are always `P_DIRTY` in C,
    ///   so touching them is a no-op.
    /// * A page that this transaction or an ancestor spilled is copied
    ///   back under its own number (`mdb_page_unspill`).
    /// * In a nested transaction, a page that is dirty in an ancestor is
    ///   copied into the dirty list of this transaction under its own
    ///   number.
    ///
    /// The last two move no cursor. Cursors hold page numbers, which do
    /// not change. C's fixups only replace the page pointer there.
    ///
    /// # Slots
    ///
    /// The slot of the page in the dirty list is stored in the cursor, and
    /// in the cursors moved to a copy. So later accesses through the
    /// cursor need no search. A page that is already in the list of this
    /// transaction is the common case. It is recognised through the slot
    /// that the cursor already has, without a search.
    #[inline]
    pub(crate) fn page_touch(&mut self, mc: CRef) -> Result<()> {
        let top = self.cur(mc).top;
        match self.touch_needed(mc, top) {
            None => Ok(()),
            Some(in_list) => self.page_touch_slow(mc, in_list),
        }
    }

    /// The common case of `mdb_page_touch` for the page of `mc` at
    /// `level`.
    ///
    /// Returns `None` if there is nothing to do. That is the case for a
    /// sub-page, and for a page that is already dirty in the list of this
    /// transaction itself. Such a page is found through the slot of the
    /// cursor, which is then stored. A page there is what `TxnCore::page`
    /// returns for it.
    ///
    /// Otherwise it returns whether the page is in that list, for
    /// [`RwTxn::page_touch_slow`].
    #[inline]
    fn touch_needed(&mut self, mc: CRef, level: usize) -> Option<bool> {
        let l = self.layout();
        let w = self.w.cursors.cur_mut(mc);
        if level == 0 && w.subp {
            return None;
        }
        match self.core.dirty.lookup(w.pg_slot[level], w.pg[level]) {
            Some((slot, page)) if page_ops::flags(l, page) & P_DIRTY != 0 => {
                w.pg_slot[level] = slot;
                None
            }
            found => Some(found.is_some()),
        }
    }

    /// [`RwTxn::page_touch`] for a page that is not dirty in the list of
    /// this transaction itself yet. `in_list` says whether it is in that
    /// list at all, as [`RwTxn::touch_needed`] found.
    #[inline(never)]
    fn page_touch_slow(&mut self, mc: CRef, in_list: bool) -> Result<()> {
        let (top, mp, snum, is_sub) = {
            let w = self.cur(mc);
            if w.top == 0 && w.subp {
                return Ok(());
            }
            (w.top, w.pg[w.top], w.snum, w.is_sub())
        };
        let page = if in_list {
            self.core.page(mp)?
        } else {
            self.core.page_not_dirty_here(mp)?
        };
        if page.flags() & P_DIRTY != 0 {
            if self.has_parent() && !in_list {
                // If txn has a parent, make sure the page is in our dirty
                // list. No - copy it (it is already counted in the parent's
                // dirty room).
                let slot = self.copy_ancestor_page(mp)?;
                self.cur_mut(mc).pg_slot[top] = slot;
            }
            return Ok(());
        }
        if self.w.flags & TXN_SPILLS != 0 {
            match self.page_unspill(mp) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(e) => {
                    self.w.flags |= TXN_ERROR;
                    return Err(e);
                }
            }
        }
        // The new page starts as a copy of the clean one. The allocation
        // does this `mdb_page_copy`, see `page_alloc_copy`.
        let map = std::sync::Arc::clone(&self.core.map);
        let src = clean_page(&map, self.psize(), mp)?;
        let (np, np_slot) = match self.page_alloc_copy(src) {
            Ok(p) => p,
            Err(e) => {
                self.w.flags |= TXN_ERROR;
                return Err(e);
            }
        };
        // A corrupt file can hand us the page we are copying: a free-DB
        // record naming a live page, or a root on the free list. C goes on
        // and later reuses the live page. We refuse.
        if np == mp {
            self.w.flags |= TXN_ERROR;
            return Err(corrupted());
        }
        self.w.free_pgs.append(mp);
        // Update the parent page, if any, to point to the new page.
        if top > 0 {
            let pki = usize::from(self.cur(mc).ki[top - 1]);
            let l = self.layout();
            let parent = self.page_mut_of(mc, top - 1)?;
            page_ops::set_node_pgno(l, parent, pki, np).ok_or_else(corrupted)?;
        } else {
            self.db_mut(mc).root = np;
        }
        self.own_copied_page(np, np_slot)?;

        // Adjust cursors pointing to mp.
        let w = self.cur_mut(mc);
        w.pg[top] = np;
        w.pg_slot[top] = np_slot;
        let dbi = w.dbi;
        for i in 0..self.w.cursors.len() {
            let Some(m3) = self.w.cursors.peer(i, dbi, is_sub) else {
                continue;
            };
            if !is_sub && m3 == mc {
                continue;
            }
            let w3 = self.w.cursors.cur_mut(m3);
            if w3.snum < snum {
                continue;
            }
            if w3.pg[top] == mp && !(top == 0 && w3.subp) {
                w3.pg[top] = np;
                w3.pg_slot[top] = np_slot;
            }
        }
        Ok(())
    }

    /// The nested branch of `mdb_page_touch`: copies the page that an
    /// ancestor has dirty into the dirty list of this transaction, under
    /// the same number. The copy has `ps` bytes, or the whole overflow
    /// run. Returns its slot.
    pub(crate) fn copy_ancestor_page(&mut self, pgno: u64) -> Result<PageSlot> {
        let crate::core::txn::PageSource::Dirty(_, level) = self.core.locate(pgno) else {
            return Err(corrupted());
        };
        // Level 2 is the layer of the parent. It cannot be level 1, our
        // own list, because the callers checked.
        let core = &mut self.core;
        let src = level
            .checked_sub(2)
            .and_then(|i| core.parents.get(i))
            .and_then(|layer| layer.dirty.get(pgno))
            .ok_or_else(corrupted)?;
        let buf = core.dirty.alloc_copy(src);
        core.dirty.insert(pgno, buf).ok_or_else(corrupted)
    }

    /// The tail of `mdb_page_touch` for the new dirty page `dst` in
    /// `slot`. The page holds a copy of the clean page
    /// (`page_alloc_copy`). The tail is
    /// `np->mp_pgno = pgno; np->mp_flags |= P_DIRTY`.
    fn own_copied_page(&mut self, dst: u64, slot: PageSlot) -> Result<()> {
        let l = self.layout();
        let to = self.core.dirty.at_mut(slot, dst).ok_or_else(corrupted)?;
        page_ops::set_pgno(to, dst);
        let f = page_ops::flags(l, to);
        page_ops::set_flags(l, to, f | P_DIRTY);
        Ok(())
    }

    /// `mdb_cursor_touch` (mdb.c line 6650): touches every page on the
    /// stack of the cursor, root first.
    ///
    /// For a named DB that is not yet written in this transaction, it
    /// first touches the path to its record in the main DB, so that the
    /// record can be updated at commit. It marks the DB `DB_DIRTY`.
    pub(crate) fn cursor_touch(&mut self, mc: CRef) -> Result<()> {
        let dbi = self.cur(mc).dbi;
        if dbi >= CORE_DBS as usize && self.dbflag(mc) & (DB_DIRTY | DB_DUPDATA) == 0 {
            // Touch DB record of named DB.
            let entry = self.core.dbs.borrow()[dbi];
            if entry.seq != self.core.env.dbis.seq_of(dbi) {
                return Err(MdbError::BadDbi.into());
            }
            let name = self.core.env.dbis.name_of(dbi).ok_or(MdbError::BadDbi)?;
            let slot = self.open_slot(MAIN_DBI as usize, false);
            let rc = self.page_search_modify(CRef::main(slot), Some(&name), 0);
            self.close_slot(slot);
            rc?;
            self.set_dbflag(mc, DB_DIRTY);
        }
        let snum = self.cur(mc).snum;
        self.cur_mut(mc).top = 0;
        if snum > 0 {
            // Most of the time every page on the stack is already dirty in
            // the list of this transaction, and the slots of the cursor
            // say where. Check that in one pass over the stack.
            //
            // From the first level where it does not hold, take the
            // general path. The levels before it are exactly those for
            // which `touch_needed` would have found nothing to do.
            let first = {
                let l = self.layout();
                let dirty = &self.core.dirty;
                let w = self.w.cursors.cur(mc);
                let n = snum.min(CURSOR_STACK);
                (0..n)
                    .find(|&level| {
                        let subpage = level == 0 && w.subp;
                        let dirty_here = dirty
                            .at(w.pg_slot[level], w.pg[level])
                            .is_some_and(|page| page_ops::flags(l, page) & P_DIRTY != 0);
                        !subpage && !dirty_here
                    })
                    .unwrap_or(snum)
            };
            let mut rc = Ok(());
            for level in first..snum {
                // `page_touch` with `mc_top` at each level in turn. The
                // common case does not look at `mc_top`.
                let Some(in_list) = self.touch_needed(mc, level) else {
                    continue;
                };
                self.cur_mut(mc).top = level;
                rc = self.page_touch_slow(mc, in_list);
                if rc.is_err() {
                    break;
                }
            }
            self.cur_mut(mc).top = snum - 1;
            rc?;
        }
        Ok(())
    }

    /// `mdb_xcursor_init1` (mdb.c line 7735) for the write path: points
    /// the sub-cursor of main cursor `mc` at the duplicates in its current
    /// node.
    pub(crate) fn xcursor_init1(&mut self, mc: CRef) -> Result<()> {
        let parent_flags = u32::from(self.db_of(mc).flags);
        let (sub_db, subpage) = {
            let leaf = self.top_page(mc)?;
            let node = leaf.node(self.cur(mc).ki_top()).ok_or_else(corrupted)?;
            let data = node.inline_data().ok_or_else(corrupted)?;
            if node.is_subdata() {
                (Db::read(data).ok_or_else(corrupted)?, false)
            } else {
                // A sub-page has the layout of the page it is stored in.
                let fp = PageRef::with_layout(data, node.layout()).ok_or_else(corrupted)?;
                let mut db = Db {
                    pad: 0,
                    flags: 0,
                    depth: 1,
                    branch_pages: 0,
                    leaf_pages: 1,
                    overflow_pages: 0,
                    entries: fp.num_keys() as u64,
                    root: fp.pgno(),
                };
                if parent_flags & MDB_DUPFIXED != 0 {
                    db.flags = MDB_DUPFIXED as u16;
                    db.pad = u32::from(fp.pad());
                    if parent_flags & MDB_INTEGERDUP != 0 {
                        db.flags |= MDB_INTEGERKEY as u16;
                    }
                }
                (db, true)
            }
        };
        let slot = mc.slot;
        let x = self
            .w
            .cursors
            .slot_mut(slot)
            .and_then(|s| s.x.as_mut())
            .ok_or_else(corrupted)?;
        x.db = sub_db;
        x.c.snum = 0;
        x.c.top = 0;
        x.c.flags = C_SUB;
        x.c.subp = false;
        x.c.walk = Walk::default();
        if subpage {
            x.c.snum = 1;
            x.c.flags = C_INITIALIZED | C_SUB;
            x.c.pg[0] = SUBPAGE;
            x.c.ki[0] = 0;
            x.c.subp = true;
        }
        x.dbflag = DB_VALID | DB_USRVALID | DB_DUPDATA;
        // `#if UINT_MAX < SIZE_MAX`: 8-byte integer duplicates.
        if x.cmp.is_int() && x.db.pad == 8 {
            x.cmp = Comparator::Clong;
        }
        Ok(())
    }

    /// Reads the record of the duplicates of the node at main cursor `mc`
    /// again into its sub-cursor (`mx_db`). The position of the sub-cursor
    /// is kept.
    ///
    /// C trusts the cached copy, which goes stale when another cursor
    /// changes the duplicates of the same key (`KNOWN_C_BUGS.md` row 14).
    pub(crate) fn refresh_xdb(&mut self, mc: CRef) -> Result<()> {
        let parent_flags = u32::from(self.db_of(mc).flags);
        let db = {
            let leaf = self.top_page(mc)?;
            let Some(node) = leaf.node(self.cur(mc).ki_top()) else {
                return Ok(());
            };
            if !node.is_dupdata() {
                return Ok(());
            }
            let data = node.inline_data().ok_or_else(corrupted)?;
            if node.is_subdata() {
                Db::read(data).ok_or_else(corrupted)?
            } else {
                // A sub-page has the layout of the page it is stored in.
                let fp = PageRef::with_layout(data, node.layout()).ok_or_else(corrupted)?;
                let mut db = Db {
                    pad: 0,
                    flags: 0,
                    depth: 1,
                    branch_pages: 0,
                    leaf_pages: 1,
                    overflow_pages: 0,
                    entries: fp.num_keys() as u64,
                    root: fp.pgno(),
                };
                if parent_flags & MDB_DUPFIXED != 0 {
                    db.flags = MDB_DUPFIXED as u16;
                    db.pad = u32::from(fp.pad());
                    if parent_flags & MDB_INTEGERDUP != 0 {
                        db.flags |= MDB_INTEGERKEY as u16;
                    }
                }
                db
            }
        };
        if let Some(x) = self.w.cursors.slot_mut(mc.slot).and_then(|s| s.x.as_mut()) {
            x.db = db;
        }
        Ok(())
    }

    /// Gives the new record to every other tracked cursor on the same key
    /// whose sub-cursor is set up. It is called after the duplicates of
    /// the current key of `mc` changed.
    ///
    /// The fixups keep the positions of those cursors up to date. C leaves
    /// their `mx_db` stale (`KNOWN_C_BUGS.md` row 14).
    pub(crate) fn share_xdb(&mut self, mc: CRef) {
        let (dbi, top, pg, ki) = {
            let w = self.cur(mc);
            (w.dbi, w.top, w.pg[w.top], w.ki[w.top])
        };
        let Some(db) = self
            .w
            .cursors
            .slot(mc.slot)
            .and_then(|s| s.x.as_ref())
            .map(|x| x.db)
        else {
            return;
        };
        for s in 0..self.w.cursors.len() {
            if s == mc.slot {
                continue;
            }
            let Some(m2) = self.w.cursors.peer(s, dbi, false) else {
                continue;
            };
            let w2 = self.cur(m2);
            if !w2.is_init() || w2.top != top || w2.pg[top] != pg || w2.ki[top] != ki {
                continue;
            }
            if let Some(x) = self.w.cursors.slot_mut(s).and_then(|sl| sl.x.as_mut()) {
                if x.c.is_init() {
                    x.db = db;
                }
            }
        }
    }

    /// `mdb_xcursor_init2` (mdb.c line 7786): brings the sub-cursor of
    /// `m2` up to date with that of `src`, after `src` changed the
    /// duplicates that both cursors are on.
    pub(crate) fn xcursor_init2(&mut self, m2: usize, src: usize, new_dupdata: bool) {
        let Some(sx) = self.w.cursors.slot(src).and_then(|s| s.x.clone()) else {
            return;
        };
        let Some(slot) = self.w.cursors.slot_mut(m2) else {
            return;
        };
        let main_flags = slot.main.flags;
        let Some(x) = slot.x.as_mut() else {
            return;
        };
        if new_dupdata {
            x.c.snum = 1;
            x.c.top = 0;
            // The sub-cursor is on the first item of the key now.
            //
            // C ORs in C_INITIALIZED. A C_DEL or C_EOF left from an
            // earlier delete or move then makes the next MDB_NEXT return
            // the item again (KNOWN_C_BUGS.md row 29). Here the flags are
            // set anew. Only the C_DEL of the main cursor is kept: a main
            // cursor that sits before the item after a delete must not
            // skip it.
            x.c.flags = C_SUB | C_INITIALIZED | (main_flags & C_DEL);
            x.c.ki[0] = 0;
            x.dbflag = DB_VALID | DB_USRVALID | DB_DUPDATA;
            x.cmp = sx.cmp;
        } else if !x.c.is_init() {
            return;
        }
        x.db = sx.db;
        x.c.pg[0] = sx.c.pg[0];
        x.c.pg_slot[0] = sx.c.pg_slot[0];
        x.c.subp = sx.c.subp;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::cursor::{cursor_last_for_append, cursor_set, CursorOp};
    use crate::core::{Dbi, Environment, Transaction};
    use crate::flags::{DatabaseFlags, EnvironmentFlags, WriteFlags};
    use crate::format::layout::Format;

    /// Keys of 400 bytes, ordered by `i`. A few thousand of them make a
    /// three-level tree on any page size.
    fn key(i: u32) -> Vec<u8> {
        let mut k = vec![b'k'; 400];
        k[..4].copy_from_slice(&i.to_be_bytes());
        k
    }

    fn same_state(a: &WCursor, b: &WCursor) {
        assert_eq!(
            (a.snum, a.top, a.flags, a.subp),
            (b.snum, b.top, b.flags, b.subp)
        );
        assert_eq!(a.ki, b.ki);
        assert_eq!(a.pg[..a.snum], b.pg[..b.snum]);
    }

    /// Asserts that the main cursors of slots `a` and `b` and their
    /// sub-cursors are in the same state. That includes the records and
    /// the order of the duplicates.
    fn same_slots(txn: &RwTxn<'_>, a: usize, b: usize) {
        same_state(txn.cur(CRef::main(a)), txn.cur(CRef::main(b)));
        let x = |i: usize| txn.w.cursors.slot(i).unwrap().x.as_ref();
        match (x(a), x(b)) {
            (None, None) => {}
            (Some(xa), Some(xb)) => {
                same_state(&xa.c, &xb.c);
                assert_eq!(xa.db, xb.db);
                assert_eq!(format!("{:?}", xa.cmp), format!("{:?}", xb.cmp));
            }
            _ => panic!("one slot has a sub-cursor, the other not"),
        }
    }

    /// Positions two fresh cursors of `dbi`, one on its own stack and one
    /// through the read path. It does so for `MDB_SET` on `probe` and for
    /// `mdb_cursor_last`, and checks that the results and the cursor
    /// states agree.
    fn check(txn: &mut RwTxn<'_>, dbi: usize, probe: &[u8]) {
        // Resolve the record of the DBI as `mdb_put` does on first use in
        // a transaction. `open_slot` reads the entry as it is.
        txn.core.fresh_dbi(Dbi(dbi as u32), DB_USRVALID).unwrap();
        let (a, b) = (txn.open_slot(dbi, false), txn.open_slot(dbi, false));
        let (ca, cb) = (CRef::main(a), CRef::main(b));
        assert!(txn.seeks_in_place(ca));
        let (db, cmp) = (txn.db_of(ca), txn.cmp_of(ca));
        let got = txn
            .seek_key(ca, &db, cmp, probe)
            .map_err(|e| e.to_err_code());
        let want = match txn.read_op(cb, |t, c, mx| {
            cursor_set(t, c, mx, None, probe, None, CursorOp::Set, true).map(|_| ())
        }) {
            Ok(()) => Ok(true),
            Err(e) if e.not_found() => Ok(false),
            Err(e) => Err(e.to_err_code()),
        };
        assert_eq!(got, want, "MDB_SET {:?}", &probe[..probe.len().min(4)]);
        same_slots(txn, a, b);
        txn.close_slot(a);
        txn.close_slot(b);

        let (a, b) = (txn.open_slot(dbi, false), txn.open_slot(dbi, false));
        let (ca, cb) = (CRef::main(a), CRef::main(b));
        assert!(txn.seeks_in_place(ca));
        let got = txn
            .seek_last(ca, &db, cmp, |k| k.map(<[u8]>::to_vec))
            .map_err(|e| e.to_err_code());
        let want = txn
            .read_op(cb, |t, c, mx| {
                cursor_last_for_append(t, c, mx).map(|kv| kv.map(|kv| kv.key.to_vec()))
            })
            .map_err(|e| e.to_err_code());
        assert_eq!(got, want, "last");
        same_slots(txn, a, b);
        txn.close_slot(a);
        txn.close_slot(b);
    }

    fn probes() -> Vec<Vec<u8>> {
        let mut p: Vec<Vec<u8>> = [0, 1, 2, 777, 1500, 3001, 5998, 5999, 6000, 9999]
            .into_iter()
            .map(key)
            .collect();
        // Keys with a sub-page and with a sub-DB in the MDB_DUPSORT tree.
        p.push(key(2));
        p.push(key(1204));
        p.push(Vec::new());
        p.push(b"a".to_vec());
        p.push(vec![0]);
        p
    }

    fn check_all(txn: &mut RwTxn<'_>) {
        check_db(txn, Dbi::MAIN);
    }

    fn check_db(txn: &mut RwTxn<'_>, db: Dbi) {
        for probe in probes() {
            check(txn, db.0 as usize, &probe);
        }
    }

    #[test]
    fn positioning_in_place_matches_the_read_path() {
        positioning_matches(Format::V09);
        // LMDB 1.0 (its layout and page header), on 4 KiB pages.
        positioning_matches(Format::V10);
    }

    fn positioning_matches(format: Format) {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = Environment::builder();
        builder
            .map_size(256 << 20)
            .flags(EnvironmentFlags::NO_SYNC)
            .format(format);
        if format == Format::V10 {
            builder.page_size(4096);
        }
        let env = builder.open(dir.path()).unwrap();
        assert_eq!(env.layout().format, format);
        let mut txn = env.begin_rw_txn().unwrap();
        let db = txn.create_db(None, DatabaseFlags::empty()).unwrap();
        // An empty tree.
        check_all(&mut txn);
        for i in 0..3000u32 {
            txn.put(db, &key(2 * i), b"v", WriteFlags::empty()).unwrap();
        }
        let depth = txn.stat(db).unwrap().depth;
        assert!(depth >= 3, "depth {depth}");
        // Dirty pages.
        check_all(&mut txn);
        txn.commit().unwrap();

        // Clean pages, then some dirty again.
        let mut txn = env.begin_rw_txn().unwrap();
        check_all(&mut txn);
        for i in 0..300u32 {
            txn.put(db, &key(20 * i + 1), b"w", WriteFlags::empty())
                .unwrap();
        }
        check_all(&mut txn);
        // Pages dirty in the parent, then in the child too.
        {
            let mut child = txn.begin_nested_txn().unwrap();
            check_all(&mut child);
            child.put(db, &key(3), b"c", WriteFlags::empty()).unwrap();
            check_all(&mut child);
        }
        txn.abort();

        // Spilled pages.
        env.set_dirty_limit(64);
        let mut txn = env.begin_rw_txn().unwrap();
        for i in 0..3000u32 {
            txn.put(db, &key(2 * i), b"spill", WriteFlags::empty())
                .unwrap();
        }
        assert!(!txn.core.spilled.is_empty());
        check_all(&mut txn);
    }
    #[test]
    fn positioning_in_place_matches_the_read_path_with_duplicates() {
        dup_positioning_matches(Format::V09);
        dup_positioning_matches(Format::V10);
    }

    /// Puts the items of key `i` of the `MDB_DUPSORT` test tree:
    ///
    /// * one item for every third key,
    /// * a sub-DB for one key in 300, and so for the first key with
    ///   duplicates, key(4),
    /// * otherwise a sub-page of two or three items.
    fn put_dups(txn: &mut RwTxn<'_>, db: Dbi, i: u32, tag: &[u8]) {
        let count = match i % 3 {
            0 => 1,
            _ if i % 300 == 2 => 200,
            r => r + 1,
        };
        for d in 0..count {
            let mut v = vec![tag[0]; 100];
            v[..4].copy_from_slice(&d.to_be_bytes());
            txn.put(db, &key(2 * i), &v, WriteFlags::empty()).unwrap();
        }
    }

    fn dup_positioning_matches(format: Format) {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = Environment::builder();
        builder
            .map_size(256 << 20)
            .max_dbs(2)
            .flags(EnvironmentFlags::NO_SYNC)
            .format(format);
        if format == Format::V10 {
            builder.page_size(4096);
        }
        let env = builder.open(dir.path()).unwrap();
        let mut txn = env.begin_rw_txn().unwrap();
        let db = txn
            .create_db(
                Some("dups"),
                DatabaseFlags::DUP_SORT | DatabaseFlags::CREATE,
            )
            .unwrap();
        // An empty tree.
        check_db(&mut txn, db);
        for i in 0..3000u32 {
            put_dups(&mut txn, db, i, b"v");
            if i == 2 {
                // The last key holds a sub-DB.
                check_db(&mut txn, db);
            }
        }
        assert!(txn.stat(db).unwrap().depth >= 3);
        // Dirty pages; the last key holds a sub-page.
        check_db(&mut txn, db);
        txn.commit().unwrap();

        // Clean pages, then some dirty again.
        let mut txn = env.begin_rw_txn().unwrap();
        check_db(&mut txn, db);
        for i in (0..3000u32).step_by(7) {
            put_dups(&mut txn, db, i, b"w");
        }
        check_db(&mut txn, db);
        // Pages dirty in the parent, then in the child too.
        {
            let mut child = txn.begin_nested_txn().unwrap();
            check_db(&mut child, db);
            put_dups(&mut child, db, 1, b"c");
            check_db(&mut child, db);
        }
        txn.abort();

        // Spilled pages.
        env.set_dirty_limit(64);
        let mut txn = env.begin_rw_txn().unwrap();
        for i in 0..3000u32 {
            put_dups(&mut txn, db, i, b"s");
        }
        assert!(!txn.core.spilled.is_empty());
        check_db(&mut txn, db);
    }

    /// A sub-page whose first item is damaged. Positioning on its key in
    /// place fails as through the read path, and leaves the same state.
    #[test]
    fn positioning_on_a_damaged_sub_page_matches_the_read_path() {
        use crate::format::page::P_LEAF;
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::builder()
            .map_size(64 << 20)
            .max_dbs(2)
            .flags(EnvironmentFlags::NO_SYNC)
            .format(Format::V09)
            .open(dir.path())
            .unwrap();
        let mut txn = env.begin_rw_txn().unwrap();
        let db = txn
            .create_db(
                Some("dups"),
                DatabaseFlags::DUP_SORT | DatabaseFlags::CREATE,
            )
            .unwrap();
        txn.commit().unwrap();
        let l = env.layout();
        // Each damages the sub-page of key(2), which holds the three items
        // of that key.
        let damages: [fn(&Layout, &mut [u8]); 3] = [
            // Not a leaf.
            |l, sp| page_ops::set_flags(l, sp, page_ops::flags(l, sp) & !P_LEAF),
            // The first item has duplicates of its own.
            |l, sp| {
                let off = page_ops::ptr(l, sp, 0).unwrap() + 4;
                sp[off..off + 2].copy_from_slice(&F_DUPDATA.to_ne_bytes());
            },
            // The first item's key runs past the sub-page.
            |l, sp| {
                let off = page_ops::ptr(l, sp, 0).unwrap() + 6;
                sp[off..off + 2].copy_from_slice(&u16::MAX.to_ne_bytes());
            },
        ];
        for damage in damages {
            let mut txn = env.begin_rw_txn().unwrap();
            for i in 0..3 {
                put_dups(&mut txn, db, i, b"v");
            }
            let dbi = db.0 as usize;
            let a = txn.open_slot(dbi, false);
            let ca = CRef::main(a);
            let (rec, cmp) = (txn.db_of(ca), txn.cmp_of(ca));
            assert!(txn.seek_key(ca, &rec, cmp, &key(2)).unwrap());
            let ki = txn.cur(ca).ki_top();
            let leaf = txn.top_page_mut(ca).unwrap();
            let range = page_ops::node_data_range(l, leaf, ki).unwrap();
            damage(l, &mut leaf[range]);
            txn.close_slot(a);
            check(&mut txn, dbi, &key(2));
        }
    }

    /// A sub-DB record without a root. Positioning on its key in place
    /// fails with `MDB_CORRUPTED`, and `mdb_put` and `mdb_del` on the key
    /// change nothing. Through the read path the put would insert the key
    /// a second time, as C does.
    #[test]
    fn a_sub_db_record_without_a_root_is_corrupt() {
        use crate::format::layout::DB_ROOT;
        for format in [Format::V09, Format::V10] {
            let dir = tempfile::tempdir().unwrap();
            let mut builder = Environment::builder();
            builder
                .map_size(64 << 20)
                .max_dbs(2)
                .flags(EnvironmentFlags::NO_SYNC)
                .format(format);
            if format == Format::V10 {
                builder.page_size(4096);
            }
            let env = builder.open(dir.path()).unwrap();
            let l = env.layout();
            let mut txn = env.begin_rw_txn().unwrap();
            let db = txn
                .create_db(
                    Some("dups"),
                    DatabaseFlags::DUP_SORT | DatabaseFlags::CREATE,
                )
                .unwrap();
            // Keys 0 (one item), 2 (a sub-page) and 4 (a sub-DB).
            for i in 0..3 {
                put_dups(&mut txn, db, i, b"v");
            }
            let dbi = db.0 as usize;
            let a = txn.open_slot(dbi, false);
            let ca = CRef::main(a);
            let (rec, cmp) = (txn.db_of(ca), txn.cmp_of(ca));
            assert!(txn.seek_key(ca, &rec, cmp, &key(4)).unwrap());
            let ki = txn.cur(ca).ki_top();
            let leaf = txn.top_page_mut(ca).unwrap();
            let num_keys = page_ops::num_keys(l, leaf);
            let range = page_ops::node_data_range(l, leaf, ki).unwrap();
            let root = range.start + DB_ROOT;
            leaf[root..root + 8].copy_from_slice(&P_INVALID.to_ne_bytes());
            txn.close_slot(a);
            txn.commit().unwrap();

            // A failed put leaves the transaction unusable, as in C: each
            // operation gets its own.
            let mut txn = env.begin_rw_txn().unwrap();
            txn.core.fresh_dbi(db, DB_USRVALID).unwrap();
            let a = txn.open_slot(dbi, false);
            let ca = CRef::main(a);
            let (rec, cmp) = (txn.db_of(ca), txn.cmp_of(ca));
            let got = txn
                .seek_key(ca, &rec, cmp, &key(4))
                .map_err(|e| e.to_err_code());
            assert_eq!(got, Err(MDB_CORRUPTED), "{format:?}");
            txn.close_slot(a);
            let got = txn
                .put(db, &key(4), &[b'x'; 100], WriteFlags::empty())
                .map_err(|e| e.to_err_code());
            assert_eq!(got, Err(MDB_CORRUPTED), "put, {format:?}");
            txn.abort();
            let mut txn = env.begin_rw_txn().unwrap();
            let got = txn.del(db, &key(4), None).map_err(|e| e.to_err_code());
            assert_eq!(got, Err(MDB_CORRUPTED), "del, {format:?}");
            txn.abort();
            // Nothing changed: the leaf still holds the same keys, and the
            // other keys are still reachable.
            let mut txn = env.begin_rw_txn().unwrap();
            txn.core.fresh_dbi(db, DB_USRVALID).unwrap();
            let a = txn.open_slot(dbi, false);
            let ca = CRef::main(a);
            let (rec, cmp) = (txn.db_of(ca), txn.cmp_of(ca));
            assert!(txn.seek_key(ca, &rec, cmp, &key(2)).unwrap());
            let leaf = txn.top_page(ca).unwrap();
            assert_eq!(leaf.num_keys(), num_keys);
            assert!(leaf.node(ki).unwrap().is_subdata());
            txn.close_slot(a);
        }
    }

    /// A small deterministic generator for the mixed sequences below.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % n
        }
    }

    /// The kinds of tree the mixed sequences run on.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Kind {
        /// No duplicates; some values on overflow pages.
        Plain,
        /// `MDB_DUPSORT`. Some keys have one item, some a sub-page and
        /// some a sub-DB.
        Dups,
        /// `MDB_DUPSORT | MDB_DUPFIXED` with 8-byte items.
        DupFixed,
        /// `MDB_DUPSORT | MDB_DUPFIXED | MDB_INTEGERDUP` with 8-byte
        /// items. The sub-cursor's order becomes `Clong`.
        IntDupFixed,
    }

    /// Key `i` of the mixed sequences: 6 to 60 bytes, ordered by `i`.
    fn mixed_key(i: u64) -> Vec<u8> {
        let mut k = format!("k{i:05}").into_bytes();
        k.resize(6 + (i % 19) as usize * 3, b'.');
        k
    }

    /// A value for `kind`. Most values are small. For `Plain`, some are
    /// as large as a page, so they go on overflow pages.
    fn mixed_value(kind: Kind, rng: &mut Rng, page_size: usize) -> Vec<u8> {
        match kind {
            Kind::Plain if rng.below(40) == 0 => vec![b'o'; page_size],
            Kind::Plain => vec![b'v'; rng.below(200) as usize],
            Kind::Dups => {
                let mut v = rng.below(1 << 20).to_be_bytes().to_vec();
                v.resize(8 + rng.below(50) as usize, b'd');
                v
            }
            Kind::DupFixed | Kind::IntDupFixed => rng.below(1 << 20).to_be_bytes().to_vec(),
        }
    }

    /// A cursor operation's result, owned, with the error as its code.
    type Got = std::result::Result<Option<(Vec<u8>, Vec<u8>)>, i32>;

    fn owned(r: Result<Option<crate::core::Entry<'_>>>) -> Got {
        r.map(|e| e.map(|(k, d)| (k.to_vec(), d.to_vec())))
            .map_err(|e| e.to_err_code())
    }

    /// Asserts that the cursors of slots `a` and `b` are in the same
    /// state. That includes the walks of the main cursors and of the
    /// sub-cursors.
    fn same_cursors(txn: &RwTxn<'_>, a: CursorId, b: CursorId) {
        let (a, b) = (txn.cursor_slot(a).unwrap(), txn.cursor_slot(b).unwrap());
        same_slots(txn, a, b);
        let walk = |i: usize| format!("{:?}", txn.cur(CRef::main(i)).walk);
        assert_eq!(walk(a), walk(b));
        let sub_walk = |i: usize| {
            let x = txn.w.cursors.slot(i).unwrap().x.as_ref();
            x.map(|x| format!("{:?}", x.c.walk))
        };
        assert_eq!(sub_walk(a), sub_walk(b));
    }

    /// Gives the cursor of slot `to` the state of the cursor of slot
    /// `from`. Used after an operation that changed the tree through
    /// `from`.
    fn copy_slot(txn: &mut RwTxn<'_>, from: CursorId, to: CursorId) {
        let (from, to) = (txn.cursor_slot(from).unwrap(), txn.cursor_slot(to).unwrap());
        let src = txn.w.cursors.slot(from).unwrap().clone();
        let dst = txn.w.cursors.slot_mut(to).unwrap();
        dst.main = src.main;
        dst.x = src.x;
        if let Some(x) = dst.x.as_mut() {
            x.c.db = DbRef::Sub(to);
        }
    }

    use crate::core::txn_rw::CursorId;

    const STEPS: [CursorOp; 6] = [
        CursorOp::Next,
        CursorOp::Prev,
        CursorOp::NextDup,
        CursorOp::PrevDup,
        CursorOp::NextNoDup,
        CursorOp::PrevNoDup,
    ];

    /// Runs `count` random operations and returns how many steps were
    /// taken in place.
    ///
    /// * Steps. Cursor `a` steps through `RwTxn::cursor_get`, which steps
    ///   in place where it can. Cursor `b` takes the same step from the
    ///   same state through the general path. Both must give the same
    ///   result and end in the same state.
    /// * Searches, on both cursors.
    /// * Changes to the tree: through the transaction, through a third
    ///   cursor `c`, and through `a` itself. After a change through `a`,
    ///   `b` takes over the state of `a`.
    /// * With `nest`, nested transactions, committed or aborted.
    #[allow(clippy::too_many_arguments)]
    fn mixed_ops(
        txn: &mut RwTxn<'_>,
        db: Dbi,
        kind: Kind,
        rng: &mut Rng,
        ids: [CursorId; 3],
        nkeys: u64,
        count: usize,
        nest: bool,
    ) -> u64 {
        let [a, b, c] = ids;
        let ps = txn.psize();
        let mut fast = 0;
        for _ in 0..count {
            let r = rng.below(100);
            if r < 70 {
                let op = STEPS[rng.below(6) as usize];
                let before = fast_steps();
                let got = owned(txn.cursor_get(a, None, None, op));
                fast += fast_steps() - before;
                let want = owned(txn.cursor_get_reference(b, None, None, op));
                assert_eq!(got, want, "{kind:?} {op:?}");
            } else if r < 76 {
                let k = mixed_key(rng.below(nkeys));
                let (key, op) = match rng.below(5) {
                    0 => (None, CursorOp::First),
                    1 => (None, CursorOp::Last),
                    2 => (None, CursorOp::GetCurrent),
                    3 => (Some(&k[..]), CursorOp::Set),
                    _ => (Some(&k[..]), CursorOp::SetRange),
                };
                let got = owned(txn.cursor_get(a, key, None, op));
                let want = owned(txn.cursor_get_reference(b, key, None, op));
                assert_eq!(got, want, "{kind:?} {op:?}");
            } else if r < 86 {
                let k = mixed_key(rng.below(nkeys));
                let v = mixed_value(kind, rng, ps);
                txn.put(db, &k, &v, WriteFlags::empty()).unwrap();
            } else if r < 92 {
                let k = mixed_key(rng.below(nkeys));
                txn.del(db, &k, None).unwrap();
            } else if r < 96 {
                let k = mixed_key(rng.below(nkeys));
                if owned(txn.cursor_get(c, Some(&k), None, CursorOp::SetRange))
                    .unwrap()
                    .is_some()
                {
                    if rng.below(2) == 0 {
                        txn.cursor_del(c, WriteFlags::empty()).unwrap();
                    } else {
                        let v = mixed_value(kind, rng, ps);
                        txn.cursor_put(c, &k, &v, WriteFlags::empty()).unwrap();
                    }
                }
            } else if r < 99 || !nest {
                let on_item = matches!(
                    owned(txn.cursor_get_reference(a, None, None, CursorOp::GetCurrent)),
                    Ok(Some(_))
                );
                if on_item && rng.below(2) == 0 {
                    txn.cursor_del(a, WriteFlags::empty()).unwrap();
                } else {
                    let k = mixed_key(rng.below(nkeys));
                    let v = mixed_value(kind, rng, ps);
                    txn.cursor_put(a, &k, &v, WriteFlags::empty()).unwrap();
                }
                copy_slot(txn, a, b);
            } else {
                let commit = rng.below(2) == 0;
                let mut child = txn.begin_nested_txn().unwrap();
                fast += mixed_ops(&mut child, db, kind, rng, ids, nkeys, 200, false);
                if commit {
                    child.commit().unwrap();
                } else {
                    child.abort();
                }
            }
            same_cursors(txn, a, b);
        }
        fast
    }

    /// Steps in place give the same results as the general path and leave
    /// the same cursor state. A step in place is what `RwTxn::cursor_get`
    /// does for `MDB_NEXT`, `MDB_PREV` and their `_DUP` and `_NODUP`
    /// forms where it can.
    ///
    /// The test runs mixed sequences of steps, searches, puts and deletes
    /// by the same cursor and by other cursors, with nested transactions
    /// and spilled pages. It covers trees with and without duplicates, in
    /// both formats.
    #[test]
    fn steps_in_place_match_the_general_path() {
        let configs: &[(Format, Option<usize>)] = &[
            (Format::V09, None),
            (Format::V10, Some(4096)),
            (Format::V10, Some(512)),
        ];
        for &(format, page_size) in configs {
            for kind in [Kind::Plain, Kind::Dups, Kind::DupFixed, Kind::IntDupFixed] {
                mixed_steps_match(format, page_size, kind);
            }
        }
    }

    fn mixed_steps_match(format: Format, page_size: Option<usize>, kind: Kind) {
        let dir = scratch();
        let mut builder = Environment::builder();
        builder
            .map_size(256 << 20)
            .max_dbs(2)
            .flags(EnvironmentFlags::NO_SYNC)
            .format(format);
        if let Some(ps) = page_size {
            builder.page_size(ps);
        }
        let env = builder.open(dir.path()).unwrap();
        let flags = match kind {
            Kind::Plain => DatabaseFlags::empty(),
            Kind::Dups => DatabaseFlags::DUP_SORT,
            Kind::DupFixed => DatabaseFlags::DUP_SORT | DatabaseFlags::DUP_FIXED,
            Kind::IntDupFixed => {
                DatabaseFlags::DUP_SORT | DatabaseFlags::DUP_FIXED | DatabaseFlags::INTEGER_DUP
            }
        };
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (kind as u64) ^ (env.page_size() as u64));
        let nkeys = 3000;
        let mut txn = env.begin_rw_txn().unwrap();
        let db = txn
            .create_db(Some("db"), flags | DatabaseFlags::CREATE)
            .unwrap();
        for i in 0..nkeys {
            // In a tree with duplicates, every 50th key gets many
            // duplicates, which puts them in a sub-DB. The other keys get
            // one or a few.
            let dups = match kind {
                Kind::Plain => 1,
                _ if i % 50 == 7 => 300,
                _ => 1 + rng.below(4),
            };
            for _ in 0..dups {
                let v = mixed_value(kind, &mut rng, env.page_size());
                txn.put(db, &mixed_key(i), &v, WriteFlags::empty()).unwrap();
            }
        }
        txn.commit().unwrap();

        let mut fast = 0;
        for round in 0..3 {
            let spill = round == 2;
            if spill {
                // Spilled pages: the dirty list is small enough for the
                // trees to outgrow it, also on 16 KiB pages. Nested
                // transactions are left out here. They would have to fit
                // in the list too, or fail with MDB_TXN_FULL.
                env.set_dirty_limit(32);
            }
            let mut txn = env.begin_rw_txn().unwrap();
            let ids = [(); 3].map(|_| txn.open_cursor(db).unwrap());
            for id in ids {
                txn.cursor_get(id, None, None, CursorOp::First).unwrap();
            }
            fast += mixed_ops(&mut txn, db, kind, &mut rng, ids, nkeys, 4000, !spill);
            if spill {
                assert!(!txn.core.spilled.is_empty(), "{format:?} {kind:?}");
            }
            txn.commit().unwrap();
        }
        // Check that steps were really taken in place.
        assert!(fast > 1000, "{format:?} {kind:?}: {fast} steps in place");
    }

    /// A directory for a test environment. It is in
    /// `$RLMDB_TEST_SCRATCH` if that is set, as with the helpers of the
    /// integration tests.
    fn scratch() -> tempfile::TempDir {
        match std::env::var_os("RLMDB_TEST_SCRATCH") {
            Some(d) if !d.is_empty() => {
                std::fs::create_dir_all(&d).unwrap();
                tempfile::tempdir_in(d).unwrap()
            }
            _ => tempfile::tempdir().unwrap(),
        }
    }

    use crate::core::txn_rw::fast_steps;
}
