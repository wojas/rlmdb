//! `lmdb.h` sections "mdb_get" and "Cursors", the read side: `mdb_get`,
//! `mdb_cursor_open`, `mdb_cursor_close`, `mdb_cursor_renew`,
//! `mdb_cursor_txn`, `mdb_cursor_dbi`, `mdb_cursor_get`,
//! `mdb_cursor_count`.
//!
//! # Returned values
//!
//! Returned keys and data point into the memory map, without a copy. They
//! stay valid until the transaction ends, as in C.
//!
//! In a write transaction they are valid only until the next change in
//! that transaction, as in C. They may point into the dirty pages of the
//! transaction.
//!
//! # Output parameters
//!
//! On success, `mdb_cursor_get` writes `key` and `data`, when they are not
//! NULL, exactly where C does. In particular it leaves `key` untouched in
//! these cases:
//!
//! * the exact-match lookups,
//! * `MDB_GET_MULTIPLE`,
//! * `MDB_FIRST_DUP` and `MDB_LAST_DUP` on a key with duplicates,
//! * `MDB_PREV_MULTIPLE` on a positioned cursor.

use std::os::raw::{c_int, c_uint};
use std::ptr::{self, NonNull};

use rlmdb::consts::{FREE_DBI, MDB_DUPSORT};
use rlmdb::{CursorOp, Dbi, Transaction};

use crate::handles::{bad_txn, prepared_dbi_check, CursorAccess, CursorInner, MDB_cursor, MDB_txn};
use crate::types::*;
use crate::SUCCESS;

const EINVAL: c_int = libc::EINVAL;

fn not_found() -> c_int {
    rlmdb::MdbError::NotFound.to_err_code()
}

/// `mdb_get`: get items from a database. In an `MDB_DUPSORT` database it
/// gets the first data item of the key.
#[no_mangle]
pub unsafe extern "C" fn mdb_get(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    key: *mut MDB_val,
    data: *mut MDB_val,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { MDB_txn::from_ptr(txn) } {
        Some(t) if !key.is_null() && !data.is_null() => t,
        _ => return EINVAL,
    };
    // SAFETY: key points to a valid value (lmdb.h).
    let key = match unsafe { input(key) } {
        Ok(Some(k)) => k,
        Ok(None) => return EINVAL,
        Err(code) => return code,
    };
    let result = t.with_txn(
        EINVAL,
        |rt| {
            match rt.get(Dbi::from_raw(dbi), key) {
                Ok(Some(value)) => {
                    // SAFETY: data is non-NULL and writable (lmdb.h). The
                    // value lives in the map until the transaction ends.
                    unsafe { output(data, value) };
                    Ok(())
                }
                Ok(None) => Err(not_found()),
                Err(e) => Err(e.to_err_code()),
            }
        },
        |p| prepared_dbi_check(p, dbi, true).and(Err(bad_txn())),
    );
    result.err().unwrap_or(SUCCESS)
}

/// Returns the persistent flags of `dbi` for a new cursor. The free DB
/// has none that matter here.
fn cursor_db_flags(txn: &dyn Transaction, dbi: MDB_dbi) -> c_uint {
    if dbi == FREE_DBI {
        return 0;
    }
    txn.db_flags(Dbi::from_raw(dbi)).map_or(0, |f| f.bits())
}

/// `mdb_cursor_open`: create a cursor handle.
///
/// Returns `EINVAL` in two cases:
///
/// * A reset transaction. In C, `TXN_DBI_EXIST` fails for it.
/// * The free DB in a write transaction, as in C.
///
/// A cursor of a write transaction is closed and freed when the
/// transaction ends, unless `mdb_cursor_close` closed it before, as in C.
/// It stays valid across all changes made in the transaction.
///
/// A cursor of a read-only transaction must be closed explicitly, also
/// after its transaction ended.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_open(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    cursor: *mut *mut MDB_cursor,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { MDB_txn::from_ptr(txn) } {
        Some(t) if !cursor.is_null() => t,
        _ => return EINVAL,
    };
    // A prepared transaction: C's handle check, then MDB_TXN_BLOCKED.
    if let Some(checked) = t.prepared_dbi(dbi, false) {
        return checked.err().unwrap_or_else(bad_txn);
    }
    let opened = if t.is_read_only() {
        t.with_read(EINVAL, |rt| {
            // SAFETY: the cursor is registered with `t` below, which drops
            // it before resetting or ending the read transaction.
            let inner = unsafe { rt.cursor(Dbi::from_raw(dbi)) }.map_err(|e| e.to_err_code())?;
            let flags = cursor_db_flags(rt.txn(), dbi);
            Ok(MDB_cursor::new(txn, dbi, flags, CursorInner::Read(inner)))
        })
    } else {
        t.with_write(|w| {
            let id = w
                .open_cursor(Dbi::from_raw(dbi))
                .map_err(|e| e.to_err_code())?;
            let flags = cursor_db_flags(w, dbi);
            Ok(MDB_cursor::new(txn, dbi, flags, CursorInner::Write(id)))
        })
    };
    match opened {
        Ok(c) => {
            let handle = NonNull::from(Box::leak(Box::new(c)));
            t.register_cursor(handle);
            // SAFETY: cursor is non-NULL and writable (lmdb.h).
            unsafe { *cursor = handle.as_ptr() };
            SUCCESS
        }
        Err(code) => code,
    }
}

/// `mdb_cursor_close`: close a cursor handle.
///
/// A cursor of a read-only transaction may be closed before or after the
/// transaction ended. A cursor of a write transaction must be closed
/// before the transaction ends, because it is freed with the
/// transaction, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_close(cursor: *mut MDB_cursor) {
    if let Some(c) = NonNull::new(cursor) {
        // SAFETY: a live handle from mdb_cursor_open. lmdb.h forbids using
        // it afterwards.
        unsafe { MDB_cursor::close(c) };
    }
}

/// `mdb_cursor_renew`: renew a cursor handle on a read-only transaction,
/// for the same database. The transaction may be a new one. The previous
/// transaction may be live or ended.
///
/// Returns `EINVAL` for a cursor of a write transaction, and for a write
/// transaction `txn`, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_renew(txn: *mut MDB_txn, cursor: *mut MDB_cursor) -> c_int {
    let Some(handle) = NonNull::new(cursor) else {
        return EINVAL;
    };
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let Some(t) = (unsafe { MDB_txn::from_ptr(txn) }) else {
        return EINVAL;
    };
    // SAFETY: cursor is a live handle (lmdb.h).
    let c = unsafe { handle.as_ref() };
    let dbi = c.dbi();
    let of_write_txn = c.txn().is_some_and(|o| !o.is_read_only());
    if c.write_id().is_some() || of_write_txn || !t.is_read_only() {
        // In C this is a C_UNTRACK cursor, or a transaction with
        // mt_cursors. A cursor that mdb_txn_prepare closed is a C_UNTRACK
        // cursor too.
        return EINVAL;
    }
    let result = t.with_read(EINVAL, |rt| {
        // SAFETY: rebind registers the cursor with `t`, which drops it
        // before resetting or ending the read transaction.
        let inner = unsafe { rt.cursor(Dbi::from_raw(dbi)) }.map_err(|e| e.to_err_code())?;
        // SAFETY: both handles are live (lmdb.h).
        unsafe { MDB_cursor::rebind(handle, txn, inner) };
        Ok(())
    });
    result.err().unwrap_or(SUCCESS)
}

/// `mdb_cursor_txn`: returns the cursor's transaction handle. Returns NULL
/// once that read-only transaction was reset, committed or aborted, until
/// `mdb_cursor_renew` binds the cursor again.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_txn(cursor: *mut MDB_cursor) -> *mut MDB_txn {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    unsafe { MDB_cursor::from_ptr(cursor) }.map_or(ptr::null_mut(), MDB_cursor::txn_ptr)
}

/// `mdb_cursor_dbi`: returns the cursor's database handle. Returns 0 for
/// NULL, where C would crash.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_dbi(cursor: *mut MDB_cursor) -> MDB_dbi {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    unsafe { MDB_cursor::from_ptr(cursor) }.map_or(0, MDB_cursor::dbi)
}

/// Whether C's `mdb_cursor_get` stores the key for `op`.
///
/// C leaves the caller's key alone in these cases:
///
/// * The exact-match lookups and `MDB_GET_MULTIPLE`.
/// * `MDB_FIRST_DUP` and `MDB_LAST_DUP` when the item has duplicates.
///   `has_dups` says so. It is asked after the operation, which does not
///   change the item.
/// * `MDB_PREV_MULTIPLE` when the cursor was positioned before the
///   operation. `was_init` says so.
fn writes_key(
    op: CursorOp,
    was_init: impl FnOnce() -> bool,
    has_dups: impl FnOnce() -> bool,
) -> bool {
    match op {
        CursorOp::Set | CursorOp::GetBoth | CursorOp::GetBothRange | CursorOp::GetMultiple => false,
        CursorOp::FirstDup | CursorOp::LastDup => !has_dups(),
        CursorOp::PrevMultiple => !was_init(),
        _ => true,
    }
}

/// Whether `op` needs a `data` argument. A NULL `data` then gives
/// `EINVAL`.
fn requires_data(op: CursorOp) -> bool {
    matches!(
        op,
        CursorOp::GetBoth
            | CursorOp::GetBothRange
            | CursorOp::GetMultiple
            | CursorOp::NextMultiple
            | CursorOp::PrevMultiple
            | CursorOp::FirstDup
            | CursorOp::LastDup
    )
}

/// A found key/data pair as `MDB_val`s.
fn raw_entry(e: Option<(&[u8], &[u8])>) -> Option<(MDB_val, MDB_val)> {
    e.map(|(k, d)| (MDB_val::from_slice(k), MDB_val::from_slice(d)))
}

/// `mdb_cursor_get`: retrieve by cursor.
///
/// `MDB_SET`, `MDB_SET_KEY`, `MDB_SET_RANGE`, `MDB_GET_BOTH` and
/// `MDB_GET_BOTH_RANGE` read `key`. The two `GET_BOTH` operations also
/// read `data`. Every operation stores its results in the arguments that
/// are not NULL.
///
/// Returns `MDB_BAD_TXN` if the transaction was reset or failed. That is
/// checked before the operation, as in C. Returns `EINVAL` if the
/// transaction ended.
///
/// A cursor of a transaction with an active child works through that
/// child, see `MDB_cursor::with_cursor`. (comment review: this comment
/// listed "has an active child" under `MDB_BAD_TXN`. Check it against C
/// and the tests.)
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_get(
    cursor: *mut MDB_cursor,
    key: *mut MDB_val,
    data: *mut MDB_val,
    op: MDB_cursor_op,
) -> c_int {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    let Some(c) = (unsafe { MDB_cursor::from_ptr(cursor) }) else {
        return EINVAL;
    };
    let result = c.with_cursor(|access| {
        // C checks MDB_TXN_BLOCKED before the operation and its arguments.
        // with_cursor has checked for a reset read transaction, and has
        // picked the innermost active child for a write cursor. Whether a
        // write transaction has failed is for the core to say.
        if let CursorAccess::Write(w, _) = &access {
            w.check_usable().map_err(|e| e.to_err_code())?;
        }
        let op = CursorOp::from_raw(op).ok_or(EINVAL)?;
        if data.is_null() && requires_data(op) {
            return Err(EINVAL);
        }
        let key_in = match op {
            // SAFETY: key is NULL or a valid value (lmdb.h).
            CursorOp::Set
            | CursorOp::SetKey
            | CursorOp::SetRange
            | CursorOp::GetBoth
            | CursorOp::GetBothRange => unsafe { input(key) }?,
            _ => None,
        };
        let data_in = match op {
            // SAFETY: data is a valid value (checked non-NULL above).
            CursorOp::GetBoth | CursorOp::GetBothRange => unsafe { input(data) }?,
            _ => None,
        };
        // The values point into the map or the transaction's pages and stay
        // valid after the borrows below end, as in C.
        let (got, store_key) = match access {
            CursorAccess::Read(rc) => {
                let was_init = rc.is_initialized();
                let got = rc.get(key_in, data_in, op).map(raw_entry);
                (got, writes_key(op, || was_init, || rc.current_has_dups()))
            }
            CursorAccess::Write(w, id) => {
                // Only MDB_PREV_MULTIPLE uses the answer (see `writes_key`),
                // so the lookup is skipped for every other operation.
                let was_init =
                    op == CursorOp::PrevMultiple && w.cursor_is_initialized(id).unwrap_or(false);
                let got = w.cursor_get(id, key_in, data_in, op).map(raw_entry);
                let store = writes_key(
                    op,
                    || was_init,
                    || w.cursor_current_has_dups(id).unwrap_or(false),
                );
                (got, store)
            }
        };
        match got {
            Ok(Some((k, d))) => {
                if store_key && !key.is_null() {
                    // SAFETY: key is non-NULL and writable (lmdb.h).
                    unsafe { *key = k };
                }
                // When MDB_GET_MULTIPLE has nothing to fetch, C returns
                // success and leaves `data` untouched (KNOWN_C_BUGS.md
                // row 8).
                if !(op == CursorOp::GetMultiple && d.mv_size == 0) && !data.is_null() {
                    // SAFETY: data is non-NULL and writable (lmdb.h).
                    unsafe { *data = d };
                }
                Ok(())
            }
            Ok(None) => Err(not_found()),
            Err(e) => Err(e.to_err_code()),
        }
    });
    result.err().unwrap_or(SUCCESS)
}

/// `mdb_cursor_count`: return the count of duplicates for the current key.
/// This is for `MDB_DUPSORT` databases only. Other databases give
/// `MDB_INCOMPATIBLE`.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_count(cursor: *mut MDB_cursor, countp: *mut usize) -> c_int {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    let c = match unsafe { MDB_cursor::from_ptr(cursor) } {
        Some(c) if !countp.is_null() => c,
        _ => return EINVAL,
    };
    if c.db_flags() & MDB_DUPSORT == 0 {
        return rlmdb::MdbError::Incompatible.to_err_code();
    }
    let result = c.with_cursor(|access| {
        match access {
            CursorAccess::Read(rc) => rc.count(),
            CursorAccess::Write(w, id) => w.cursor_count(id),
        }
        .map_err(|e| e.to_err_code())
    });
    match result {
        Ok(n) => {
            // SAFETY: countp is non-NULL and writable (lmdb.h).
            unsafe { *countp = n as usize };
            SUCCESS
        }
        Err(code) => code,
    }
}
