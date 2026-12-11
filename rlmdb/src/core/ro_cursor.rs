//! The public read cursor: [`RoCursor`] and [`CursorOp`].
//!
//! [`RoCursor::get`] is `mdb_cursor_get` (mdb.c line 6458). It validates
//! the operation against the database type and dispatches to the movement
//! functions in `super::cursor`.
//!
//! Values that it returns borrow the transaction (`'txn`), because pages
//! of a read snapshot never move or change while the transaction is
//! alive.
//!
//! Differences from the C signature:
//!
//! * C's `key` and `data` are in/out parameters. Here the inputs are
//!   `Option<&[u8]>`, and the position is returned as `Some((key, data))`.
//! * `MDB_NOTFOUND` becomes `Ok(None)`.
//! * Some operations leave `key` untouched in C (`MDB_SET`,
//!   `MDB_GET_BOTH`, `MDB_GET_MULTIPLE`, …). Here they return the key that
//!   is stored in the database.

use crate::cmp::Comparator;
use crate::consts::*;
use crate::core::cursor::{
    corrupted, cursor_first, cursor_get_current, cursor_last, cursor_next, cursor_next_any,
    cursor_prev, cursor_prev_any, cursor_set, new_xcursor, next_in_page, node_read, not_found,
    prev_in_page, Cursor, Kv, C_DEL, C_EOF, C_INITIALIZED,
};
use crate::core::dbi::{Dbi, TxnDb, DB_VALID};
use crate::core::txn::TxnCore;
use crate::error::{Error, MdbError, Result};

/// Cursor operations (`MDB_cursor_op`), with the C enum values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CursorOp {
    /// `MDB_FIRST`: position at the first key/data item.
    First = MDB_FIRST,
    /// `MDB_FIRST_DUP`: position at the first data item of the current key
    /// (`DUP_SORT` only).
    FirstDup = MDB_FIRST_DUP,
    /// `MDB_GET_BOTH`: position at the key/data pair (`DUP_SORT` only).
    GetBoth = MDB_GET_BOTH,
    /// `MDB_GET_BOTH_RANGE`: position at the key, nearest data item
    /// (`DUP_SORT` only).
    GetBothRange = MDB_GET_BOTH_RANGE,
    /// `MDB_GET_CURRENT`: return the key/data at the cursor position.
    GetCurrent = MDB_GET_CURRENT,
    /// `MDB_GET_MULTIPLE`: return up to a page of duplicate data items of
    /// the current key (`DUP_FIXED` only).
    GetMultiple = MDB_GET_MULTIPLE,
    /// `MDB_LAST`: position at the last key/data item.
    Last = MDB_LAST,
    /// `MDB_LAST_DUP`: position at the last data item of the current key.
    LastDup = MDB_LAST_DUP,
    /// `MDB_NEXT`: position at the next data item.
    Next = MDB_NEXT,
    /// `MDB_NEXT_DUP`: position at the next data item of the current key.
    NextDup = MDB_NEXT_DUP,
    /// `MDB_NEXT_MULTIPLE`: return the next page of duplicates of the
    /// current key (`DUP_FIXED` only).
    NextMultiple = MDB_NEXT_MULTIPLE,
    /// `MDB_NEXT_NODUP`: position at the first data item of the next key.
    NextNoDup = MDB_NEXT_NODUP,
    /// `MDB_PREV`: position at the previous data item.
    Prev = MDB_PREV,
    /// `MDB_PREV_DUP`: position at the previous data item of the current key.
    PrevDup = MDB_PREV_DUP,
    /// `MDB_PREV_NODUP`: position at the last data item of the previous key.
    PrevNoDup = MDB_PREV_NODUP,
    /// `MDB_SET`: position at the given key.
    Set = MDB_SET,
    /// `MDB_SET_KEY`: position at the given key, return key and data.
    SetKey = MDB_SET_KEY,
    /// `MDB_SET_RANGE`: position at the first key greater than or equal to
    /// the given key.
    SetRange = MDB_SET_RANGE,
    /// `MDB_PREV_MULTIPLE`: return the previous page of duplicates
    /// (`DUP_FIXED` only).
    PrevMultiple = MDB_PREV_MULTIPLE,
}

impl CursorOp {
    /// The `MDB_cursor_op` value.
    pub fn to_raw(self) -> u32 {
        self as u32
    }

    /// The operation for an `MDB_cursor_op` value, if valid.
    pub fn from_raw(op: u32) -> Option<CursorOp> {
        use CursorOp::*;
        const ALL: [CursorOp; 19] = [
            First,
            FirstDup,
            GetBoth,
            GetBothRange,
            GetCurrent,
            GetMultiple,
            Last,
            LastDup,
            Next,
            NextDup,
            NextMultiple,
            NextNoDup,
            Prev,
            PrevDup,
            PrevNoDup,
            Set,
            SetKey,
            SetRange,
            PrevMultiple,
        ];
        ALL.get(op as usize).copied()
    }
}

/// A key/data pair borrowed from a transaction.
pub type Entry<'txn> = (&'txn [u8], &'txn [u8]);

/// A read cursor (`MDB_cursor`) over one database of a transaction.
///
/// It is also usable on a write transaction, where the values that it
/// returns may live in dirty pages. The transaction cannot be modified
/// while the cursor or anything it returned is alive.
pub struct RoCursor<'txn> {
    txn: &'txn TxnCore<'txn>,
    dbi: Dbi,
    /// The main cursor.
    mc: Cursor<'txn>,
    /// The sub-cursor over duplicates (`MDB_DUPSORT` only).
    mx: Option<Cursor<'txn>>,
    /// `md_dcmp`: the duplicate order.
    dcmp: Option<Comparator>,
}

impl std::fmt::Debug for RoCursor<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoCursor")
            .field("dbi", &self.dbi)
            .field("depth", &self.mc.depth())
            .field("initialized", &self.mc.is_initialized())
            .finish()
    }
}

impl<'txn> RoCursor<'txn> {
    /// `mdb_cursor_init` for `entry` (a fresh, non-stale record of `dbi`).
    pub(crate) fn new(txn: &'txn TxnCore<'txn>, dbi: Dbi, entry: &TxnDb) -> RoCursor<'txn> {
        RoCursor {
            txn,
            dbi,
            mc: Cursor::new(entry.db, entry.key_cmp, 0, txn.layout),
            mx: new_xcursor(entry, txn.layout),
            dcmp: entry.dup_cmp,
        }
    }

    /// A cursor over existing positions. It is used to run read operations
    /// on the state of a write cursor, see `wcursor`.
    pub(crate) fn from_parts(
        txn: &'txn TxnCore<'txn>,
        dbi: Dbi,
        mc: Cursor<'txn>,
        mx: Option<Cursor<'txn>>,
        dcmp: Option<Comparator>,
    ) -> RoCursor<'txn> {
        RoCursor {
            txn,
            dbi,
            mc,
            mx,
            dcmp,
        }
    }

    /// The main cursor and sub-cursor, for writing their state back.
    pub(crate) fn parts(&self) -> (&Cursor<'txn>, Option<&Cursor<'txn>>) {
        (&self.mc, self.mx.as_ref())
    }

    /// The database this cursor reads (`mdb_cursor_dbi`).
    pub fn dbi(&self) -> Dbi {
        self.dbi
    }

    /// `true` once the cursor has been positioned (C's `C_INITIALIZED`).
    /// That is after a successful positioning operation, and also after a
    /// failed search that left the cursor on a page. C still has the flag
    /// set then.
    pub fn is_initialized(&self) -> bool {
        self.mc.is_initialized()
    }

    /// `true` if the cursor is on an item whose key has its duplicates in
    /// a sub-page or sub-DB. That is an `F_DUPDATA` node of a `DUP_SORT`
    /// database. For such a key, C's `MDB_FIRST_DUP` and `MDB_LAST_DUP`
    /// leave the caller's `key` untouched, and so do `MDB_GET_MULTIPLE` &
    /// co.
    pub fn current_has_dups(&self) -> bool {
        current_has_dups(&self.mc)
    }

    /// `mdb_cursor_is_db` (LMDB 1.0): `true` if the cursor is on the record
    /// of a named database.
    ///
    /// A named database is one opened by name
    /// ([`Environment::open_db`](crate::Environment::open_db) with
    /// `Some(name)`). The main DB stores the record of each one under its
    /// name, in a node with the sub-database flag (`F_SUBDATA`) and
    /// without the duplicates flag (`F_DUPDATA`). The sub-DB of a
    /// `DUP_SORT` key has both flags. Only a cursor on the main DB can
    /// see such a record.
    ///
    /// `mdb_dump -a` and `mdb_stat -a` of 1.0 use this function to list
    /// the named databases. The tools of 0.9 try to open every key of the
    /// main DB instead, or look for values of 48 bytes, the size of a
    /// record. Plain values may have that size too.
    ///
    /// This is never an error. The result is `false` for any other item,
    /// and for a cursor that is not on a page: one that was never
    /// positioned, or one that got `None` from an empty database. As in
    /// C, a cursor that a failed move left on a page reports the node it
    /// is still on. Such a move is one past either end, or a
    /// [`set`](RoCursor::set) of a missing key. The behaviour is the same
    /// in both formats.
    pub fn is_db(&self) -> bool {
        let mc = &self.mc;
        if !mc.is_initialized() || mc.depth() == 0 {
            return false;
        }
        let page = mc.top_page();
        !page.is_leaf2()
            && page.node(mc.ki_top()).is_some_and(|n| {
                n.flags() & (crate::format::node::F_DUPDATA | crate::format::node::F_SUBDATA)
                    == crate::format::node::F_SUBDATA
            })
    }

    /// `mdb_cursor_get`: perform `op`.
    ///
    /// `key` is required by `Set`, `SetKey`, `SetRange`, `GetBoth` and
    /// `GetBothRange`. `data` is required by `GetBoth` and `GetBothRange`.
    /// A missing one gives `EINVAL`. Returns `Ok(None)` for
    /// `MDB_NOTFOUND`.
    pub fn get(
        &mut self,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Option<Entry<'txn>>> {
        let rc = self.get_inner(key, data, op);
        self.finish(rc)
    }

    /// The tail of [`RoCursor::get`]: clear `C_DEL`, turn `MDB_NOTFOUND`
    /// into `None`.
    #[inline]
    fn finish(&mut self, rc: Result<Kv<'txn>>) -> Result<Option<Entry<'txn>>> {
        if self.mc.flags & C_DEL != 0 {
            self.mc.flags ^= C_DEL;
        }
        match rc {
            Ok(kv) => Ok(Some((kv.key, kv.data))),
            Err(e) if e.not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn require_dupfixed(&self) -> Result<()> {
        if u32::from(self.mc.db.flags) & MDB_DUPFIXED == 0 || self.mx.is_none() {
            return Err(MdbError::Incompatible.into());
        }
        Ok(())
    }

    /// The key at the main cursor's position.
    fn current_key(&self) -> Result<&'txn [u8]> {
        self.mc.current_node()?.key().ok_or_else(corrupted)
    }

    /// Takes the key order and the order of a key's single data item from
    /// the transaction before a search.
    ///
    /// C's cursor reaches them through `mc_dbx`, the entry of the handle
    /// in the environment's `me_dbxs`. So an `mdb_set_compare` or
    /// `mdb_set_dupsort` after the cursor was opened applies to its next
    /// search.
    ///
    /// The order of the sub-cursor, which is the order of a key's
    /// duplicates, is different. It is copied when the cursor is opened
    /// (`mdb_xcursor_init0`) and stays, as in C.
    ///
    /// Only searches compare, so moves skip this.
    fn refresh_orders(&mut self) {
        let dbs = self.txn.dbs.borrow();
        if let Some(e) = dbs.get(self.dbi.0 as usize) {
            // An entry that the transaction forgot belongs to a closed
            // handle. It is not the entry of this database, so keep what
            // the cursor has.
            if e.state & DB_VALID != 0 {
                self.mc.cmp = e.key_cmp;
                self.dcmp = e.dup_cmp;
            }
        }
    }

    fn get_inner(
        &mut self,
        key: Option<&[u8]>,
        data: Option<&[u8]>,
        op: CursorOp,
    ) -> Result<Kv<'txn>> {
        use CursorOp::*;
        let txn = self.txn;
        match op {
            GetCurrent => cursor_get_current(txn, &mut self.mc, self.mx.as_mut()),
            GetBoth | GetBothRange => {
                let data = data.ok_or_else(Error::einval)?;
                if self.mx.is_none() {
                    return Err(MdbError::Incompatible.into());
                }
                let key = key.ok_or_else(Error::einval)?;
                self.refresh_orders();
                let (kv, _) = cursor_set(
                    txn,
                    &mut self.mc,
                    self.mx.as_mut(),
                    self.dcmp,
                    key,
                    Some(data),
                    op,
                    true,
                )?;
                Ok(kv)
            }
            Set | SetKey | SetRange => {
                let key = key.ok_or_else(Error::einval)?;
                self.refresh_orders();
                let (kv, _) = cursor_set(
                    txn,
                    &mut self.mc,
                    self.mx.as_mut(),
                    self.dcmp,
                    key,
                    data,
                    op,
                    op != SetRange,
                )?;
                Ok(kv)
            }
            GetMultiple => {
                if !self.mc.is_initialized() {
                    return Err(Error::einval());
                }
                self.require_dupfixed()?;
                let key = self.current_key().unwrap_or(&[]);
                // The sub-cursor stays initialised when the cursor moves
                // from a key with duplicates onto one without. C then
                // returns the duplicates of the other key
                // (KNOWN_C_BUGS.md row 27). So only fetch for a key that
                // has duplicates.
                let dups = current_has_dups(&self.mc);
                let mx = self.mx.as_mut().ok_or(MdbError::Incompatible)?;
                // C tests C_EOF here and fetches nothing when it is set
                // (KNOWN_C_BUGS.md row 28). But MDB_LAST & co. also set
                // C_EOF on the last item, and it stays set when more
                // duplicates are added after that item.
                //
                // We fetch when the sub-cursor is on an item. Past the end
                // of the page we fetch only without C_EOF, as C does. That
                // case exists: a failed MDB_GET_BOTH whose datum sorts
                // after all duplicates of the key leaves the sub-cursor
                // there, and C returns that last page, which is valid.
                let fetch = mx.depth() > 0 && {
                    let nkeys = mx.top_page().num_keys();
                    mx.ki_top() < nkeys || (nkeys > 0 && mx.flags & C_EOF == 0)
                };
                if dups && mx.is_initialized() && fetch {
                    Ok(Kv {
                        key,
                        data: mx.fetch_multiple()?,
                    })
                } else {
                    // There is nothing to fetch: the key has a single
                    // item, or the sub-cursor is past its end. C returns
                    // success and leaves `data` untouched. We return empty
                    // data.
                    Ok(Kv { key, data: &[] })
                }
            }
            NextMultiple => {
                self.require_dupfixed()?;
                let kv = cursor_next(txn, &mut self.mc, self.mx.as_mut(), NextDup)?;
                match self.mx.as_mut() {
                    Some(mx) if mx.is_initialized() => Ok(Kv {
                        key: kv.key,
                        data: mx.fetch_multiple()?,
                    }),
                    _ => Err(not_found()),
                }
            }
            PrevMultiple => {
                self.require_dupfixed()?;
                if !self.mc.is_initialized() {
                    cursor_last(txn, &mut self.mc, self.mx.as_mut())?;
                }
                // C does not read the key here. A failed MDB_SET can leave
                // a cursor past the end of its page. Its sub-cursor is
                // then uninitialised, because mdb_cursor_set clears it,
                // and C returns MDB_NOTFOUND. So only read the key once
                // there is a node with duplicates under the cursor.
                let dups = current_has_dups(&self.mc);
                match self.mx.as_mut() {
                    Some(mx) if dups && mx.is_initialized() => {
                        let key = self.mc.current_node()?.key().ok_or_else(corrupted)?;
                        mx.step(txn, false)?;
                        Ok(Kv {
                            key,
                            data: mx.fetch_multiple()?,
                        })
                    }
                    _ => Err(not_found()),
                }
            }
            Next | NextDup | NextNoDup => cursor_next(txn, &mut self.mc, self.mx.as_mut(), op),
            Prev | PrevDup | PrevNoDup => cursor_prev(txn, &mut self.mc, self.mx.as_mut(), op),
            First => cursor_first(txn, &mut self.mc, self.mx.as_mut()),
            Last => cursor_last(txn, &mut self.mc, self.mx.as_mut()),
            FirstDup | LastDup => self.move_in_dups(op == FirstDup),
        }
    }

    /// `MDB_FIRST_DUP` / `MDB_LAST_DUP` (`mmove` in `mdb_cursor_get`).
    fn move_in_dups(&mut self, first: bool) -> Result<Kv<'txn>> {
        if !self.mc.is_initialized() {
            return Err(Error::einval());
        }
        if self.mx.is_none() {
            return Err(MdbError::Incompatible.into());
        }
        let nkeys = self.mc.top_page().num_keys();
        if self.mc.ki_top() >= nkeys {
            self.mc.set_ki_top(nkeys);
            return Err(not_found());
        }
        self.mc.flags &= !C_EOF;
        let leaf = self.mc.current_node()?;
        let key = leaf.key().ok_or_else(corrupted)?;
        if !leaf.is_dupdata() {
            return Ok(Kv {
                key,
                data: node_read(self.txn, leaf)?,
            });
        }
        let mx = self.mx.as_mut().ok_or(MdbError::Incompatible)?;
        if mx.flags & C_INITIALIZED == 0 {
            return Err(Error::einval());
        }
        let dup = if first {
            cursor_first(self.txn, mx, None)?
        } else {
            cursor_last(self.txn, mx, None)?
        };
        Ok(Kv { key, data: dup.key })
    }

    /// `mdb_cursor_count`: the number of data items for the current key.
    /// It is 1 for a key without duplicates. Returns
    /// `MdbError::Incompatible` unless the database is `DUP_SORT`, and
    /// `MdbError::NotFound` if the cursor is not on an item.
    pub fn count(&mut self) -> Result<u64> {
        if self.mx.is_none() {
            return Err(MdbError::Incompatible.into());
        }
        if !self.mc.is_initialized() {
            return Err(Error::einval());
        }
        if self.mc.depth() == 0 {
            return Err(not_found());
        }
        if self.mc.flags & C_EOF != 0 {
            if self.mc.ki_top() >= self.mc.top_page().num_keys() {
                return Err(not_found());
            }
            self.mc.flags ^= C_EOF;
        }
        // C only checks the index under C_EOF. Otherwise it reads
        // NODEPTR(mp, ki) unchecked, and typically reports 1 for a cursor
        // that a failed MDB_SET left past the end. We report MDB_NOTFOUND
        // (KNOWN_C_BUGS.md).
        if self.mc.ki_top() >= self.mc.top_page().num_keys() {
            return Err(not_found());
        }
        let leaf = self.mc.current_node()?;
        if !leaf.is_dupdata() {
            return Ok(1);
        }
        match &self.mx {
            Some(mx) if mx.is_initialized() => Ok(mx.db.entries),
            _ => Err(Error::einval()),
        }
    }

    // --- convenience wrappers -------------------------------------------------

    /// `MDB_FIRST`.
    pub fn first(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::First)
    }

    /// `MDB_LAST`.
    pub fn last(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::Last)
    }

    /// `MDB_NEXT` (the first item if the cursor is not positioned).
    ///
    /// The method is named after the C operation. A cursor is not an
    /// `Iterator`, because each step can fail.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Entry<'txn>>> {
        // This is `self.get(None, None, CursorOp::Next)` without the
        // dispatch on the operation, because scans call it once per item.
        // A step within the page returns at once. It leaves `C_DEL`
        // clear, so `finish` would have nothing to do.
        if let Some(kv) = next_in_page(&mut self.mc) {
            return Ok(Some((kv.key, kv.data)));
        }
        self.next_any()
    }

    /// [`RoCursor::next`] in the cases that `next_in_page` leaves to the
    /// general path: the end of a page, duplicates, overflow pages, … The
    /// function is out of line, so that the step within a page needs no
    /// stack frame.
    #[inline(never)]
    fn next_any(&mut self) -> Result<Option<Entry<'txn>>> {
        let rc = cursor_next_any(self.txn, &mut self.mc, self.mx.as_mut(), CursorOp::Next);
        self.finish(rc)
    }

    /// `MDB_PREV` (the last item if the cursor is not positioned).
    pub fn prev(&mut self) -> Result<Option<Entry<'txn>>> {
        // As `next`: `self.get(None, None, CursorOp::Prev)`.
        if let Some(kv) = prev_in_page(&mut self.mc) {
            return Ok(Some((kv.key, kv.data)));
        }
        self.prev_any()
    }

    /// [`RoCursor::prev`] in the cases that `prev_in_page` leaves to the
    /// general path. Out of line, as [`RoCursor::next_any`] is.
    #[inline(never)]
    fn prev_any(&mut self) -> Result<Option<Entry<'txn>>> {
        let rc = cursor_prev_any(self.txn, &mut self.mc, self.mx.as_mut(), CursorOp::Prev);
        self.finish(rc)
    }

    /// `MDB_NEXT_DUP`.
    pub fn next_dup(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::NextDup)
    }

    /// `MDB_PREV_DUP`.
    pub fn prev_dup(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::PrevDup)
    }

    /// `MDB_NEXT_NODUP`.
    pub fn next_nodup(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::NextNoDup)
    }

    /// `MDB_PREV_NODUP`.
    pub fn prev_nodup(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::PrevNoDup)
    }

    /// `MDB_FIRST_DUP`.
    pub fn first_dup(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::FirstDup)
    }

    /// `MDB_LAST_DUP`.
    pub fn last_dup(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::LastDup)
    }

    /// `MDB_GET_CURRENT`.
    pub fn get_current(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::GetCurrent)
    }

    /// `MDB_SET`: position at `key` (exact match).
    pub fn set(&mut self, key: &[u8]) -> Result<Option<Entry<'txn>>> {
        self.get(Some(key), None, CursorOp::Set)
    }

    /// `MDB_SET_KEY`: position at `key` (exact match).
    pub fn set_key(&mut self, key: &[u8]) -> Result<Option<Entry<'txn>>> {
        self.get(Some(key), None, CursorOp::SetKey)
    }

    /// `MDB_SET_RANGE`: position at the first key `>= key`.
    pub fn set_range(&mut self, key: &[u8]) -> Result<Option<Entry<'txn>>> {
        self.get(Some(key), None, CursorOp::SetRange)
    }

    /// `MDB_GET_BOTH`: position at the exact key/data pair (`DUP_SORT`).
    pub fn get_both(&mut self, key: &[u8], data: &[u8]) -> Result<Option<Entry<'txn>>> {
        self.get(Some(key), Some(data), CursorOp::GetBoth)
    }

    /// `MDB_GET_BOTH_RANGE`: position at `key` and its first data item
    /// `>= data` (`DUP_SORT`).
    pub fn get_both_range(&mut self, key: &[u8], data: &[u8]) -> Result<Option<Entry<'txn>>> {
        self.get(Some(key), Some(data), CursorOp::GetBothRange)
    }

    /// `MDB_GET_MULTIPLE`: the duplicates on the current page of the
    /// sub-cursor, concatenated (`DUP_FIXED`). The data is empty if there
    /// is nothing to fetch. C reports success then but leaves `data`
    /// untouched.
    pub fn get_multiple(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::GetMultiple)
    }

    /// `MDB_NEXT_MULTIPLE` (`DUP_FIXED`).
    pub fn next_multiple(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::NextMultiple)
    }

    /// `MDB_PREV_MULTIPLE` (`DUP_FIXED`).
    pub fn prev_multiple(&mut self) -> Result<Option<Entry<'txn>>> {
        self.get(None, None, CursorOp::PrevMultiple)
    }
}

/// See [`RoCursor::current_has_dups`].
pub(crate) fn current_has_dups(mc: &Cursor<'_>) -> bool {
    if !mc.is_initialized() || mc.depth() == 0 {
        return false;
    }
    let page = mc.top_page();
    !page.is_leaf2() && page.node(mc.ki_top()).is_some_and(|n| n.is_dupdata())
}

#[cfg(test)]
mod tests {
    use super::CursorOp;

    #[test]
    fn op_values_match_c() {
        assert_eq!(CursorOp::First.to_raw(), 0);
        assert_eq!(CursorOp::GetMultiple.to_raw(), 5);
        assert_eq!(CursorOp::NextNoDup.to_raw(), 11);
        assert_eq!(CursorOp::SetRange.to_raw(), 17);
        assert_eq!(CursorOp::PrevMultiple.to_raw(), 18);
        for v in 0..19 {
            assert_eq!(CursorOp::from_raw(v).unwrap().to_raw(), v);
        }
        assert_eq!(CursorOp::from_raw(19), None);
    }
}
