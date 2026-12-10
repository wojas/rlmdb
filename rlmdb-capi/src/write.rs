//! The write side of `lmdb.h`: `mdb_put`, `mdb_del`, `mdb_cursor_put`,
//! `mdb_cursor_del`, `mdb_drop` and `mdb_env_copy*`.
//!
//! Each function performs C's argument checks in C's order and then calls
//! the write transaction of the core ([`rlmdb::RwTxn`]), which repeats
//! the transaction-level checks (`MDB_BAD_TXN`, `MDB_BAD_VALSIZE`, ...) in
//! C's order. Every write through a read-only transaction fails with
//! `EACCES`, as in C.
//!
//! Output values follow C: `MDB_RESERVE` returns the reserved space in
//! `data` (valid until the next change in the transaction), a failed
//! `MDB_NOOVERWRITE` put returns the existing data in `data` together with
//! `MDB_KEYEXIST`, and `MDB_MULTIPLE` stores the number of items written in
//! `data[1].mv_size` (and advances `data[0].mv_data` as C does).
//!
//! Keys and data given to these functions may point into the
//! transaction's own pages (for example a key just returned by
//! `mdb_cursor_get` in the same write transaction, as `mtest.c` does). The
//! core changes those pages while it works, so such inputs are first copied
//! (keys always, data up to the largest size a leaf page can hold inline;
//! larger data lives on overflow pages, which C also requires not to be
//! passed back). The limits are the environment's (`CopyLimits`): keys up
//! to its maximum key size (511 bytes in LMDB 0.9; in 1.0 up to 32698 on
//! 64 KiB pages), data up to half a page and `MDB_MULTIPLE` items up to a
//! page, where a page is the environment's or 0.9's largest (32 KiB),
//! whichever is larger. For an LMDB 0.9 environment they are what they
//! always were (511, 16 KiB and 32 KiB), and keys are copied to the stack;
//! longer keys of 1.0 environments are copied to the heap.

use std::os::raw::{c_char, c_int, c_uint};

use rlmdb::consts::{
    MAXDATASIZE, MDB_APPEND, MDB_APPENDDUP, MDB_CURRENT, MDB_DUPFIXED, MDB_DUPSORT, MDB_MAXKEYSIZE,
    MDB_MULTIPLE, MDB_NODUPDATA, MDB_NOOVERWRITE, MDB_RESERVE,
};
use rlmdb::{Dbi, MdbError, RwTxn, Transaction, WriteFlags};

use crate::handles::{bad_txn, CursorAccess, MDB_cursor, MDB_env, MDB_txn};
use crate::types::*;
use crate::SUCCESS;

const EINVAL: c_int = libc::EINVAL;

/// Flags `mdb_put` accepts (others give `EINVAL`, as in C).
const PUT_FLAGS: c_uint =
    MDB_NOOVERWRITE | MDB_NODUPDATA | MDB_RESERVE | MDB_APPEND | MDB_APPENDDUP;

/// Flags `mdb_cursor_put` uses; C ignores all other bits.
const CURSOR_PUT_FLAGS: c_uint = PUT_FLAGS | MDB_CURRENT | MDB_MULTIPLE;

/// How much of a caller's key and data a write operation copies first
/// (see the module documentation), per environment.
#[derive(Debug, Clone, Copy)]
struct CopyLimits {
    /// Keys up to this size are copied: the environment's maximum key
    /// size (`mdb_env_get_maxkeysize`). Longer keys are not copied: the
    /// core refuses them before it changes anything.
    key: usize,
    /// Data up to this size is copied: half a page, an upper bound for the
    /// data of a node stored inline in a leaf page.
    data: usize,
    /// `MDB_MULTIPLE` items up to this size are copied: a page, the most
    /// that `MDB_GET_MULTIPLE` / `MDB_NEXT_MULTIPLE` return.
    multiple: usize,
}

impl CopyLimits {
    /// The limits of `env`'s open environment. The page is LMDB 0.9's
    /// largest (`MAX_PAGESIZE`, 32 KiB), or the environment's own if it is
    /// larger (LMDB 1.0 allows 64 KiB), so 0.9 environments copy exactly what
    /// they did before 1.0 existed.
    fn of(env: &MDB_env) -> CopyLimits {
        let Some(e) = env.open_env() else {
            // A transaction implies an open environment; this is never used.
            return CopyLimits::of_size(MDB_MAXKEYSIZE, rlmdb::consts::MAX_PAGESIZE);
        };
        CopyLimits::of_size(e.max_key_size(), e.page_size())
    }

    /// The limits for keys up to `max_key` bytes and pages of `page_size`.
    fn of_size(max_key: usize, page_size: usize) -> CopyLimits {
        let page = page_size.max(rlmdb::consts::MAX_PAGESIZE);
        CopyLimits {
            key: max_key,
            data: page / 2,
            multiple: page,
        }
    }

    /// Data copied out of the caller's memory if it could live inline in
    /// a leaf page.
    fn copy_data(&self, data: &[u8]) -> Option<Vec<u8>> {
        (data.len() <= self.data).then(|| data.to_vec())
    }
}

/// `TXN_DBI_EXIST(txn, dbi, DB_USRVALID)` of a read-only transaction:
/// `false` unless `dbi` is a user database handle of the active
/// transaction.
fn user_dbi_exists(txn: &MDB_txn, dbi: MDB_dbi) -> bool {
    txn.with_txn(
        EINVAL,
        |rt| {
            match rt.db_flags(Dbi::from_raw(dbi)) {
                // C does not check for closed/reused handles here.
                Ok(_) | Err(rlmdb::Error::Mdb(MdbError::BadDbi)) => Ok(()),
                Err(_) => Err(EINVAL),
            }
        },
        // (Never a read-only transaction.)
        |_| Err(EINVAL),
    )
    .is_ok()
}

/// A key copied out of the caller's memory (see the module documentation):
/// on the stack up to `MDB_MAXKEYSIZE` (511) bytes, the limit of LMDB 0.9,
/// on the heap up to the environment's limit (LMDB 1.0's is larger). Longer
/// keys are not copied: the core refuses them before it changes anything.
pub(crate) struct KeyCopy {
    buf: [u8; MDB_MAXKEYSIZE],
    len: usize,
    /// The copy of a key longer than `buf`; empty (no allocation) otherwise.
    long: Vec<u8>,
}

impl KeyCopy {
    /// Copies `key` if it is at most `max_key` bytes long.
    pub(crate) fn new(key: &[u8], max_key: usize) -> KeyCopy {
        let mut k = KeyCopy {
            buf: [0; MDB_MAXKEYSIZE],
            len: usize::MAX,
            long: Vec::new(),
        };
        if let Some(dst) = k.buf.get_mut(..key.len()) {
            dst.copy_from_slice(key);
            k.len = key.len();
        } else if key.len() <= max_key {
            k.long = key.to_vec();
        }
        k
    }

    /// The key to pass on: the copy, or `original` if it was too long.
    pub(crate) fn get<'a>(&'a self, original: &'a [u8]) -> &'a [u8] {
        match self.buf.get(..self.len) {
            Some(k) => k,
            // Only keys longer than `buf` are copied there.
            None if !self.long.is_empty() => &self.long,
            None => original,
        }
    }
}

/// The key of a write operation (`EINVAL` if its pointer is NULL with a
/// non-zero size; C would crash).
///
/// # Safety
///
/// `key` points to a valid value.
unsafe fn key_input<'a>(key: *const MDB_val) -> Result<&'a [u8], c_int> {
    // SAFETY: per this function's contract.
    unsafe { input(key) }.map(Option::unwrap_or_default)
}

/// The key of a put, as a slice.
///
/// A put refuses an empty key and a key longer than `max_key` with
/// `MDB_BAD_VALSIZE`. C refuses them after its other checks and without
/// reading the key (`_mdb_cursor_put`: `key->mv_size-1 >= ENV_MAXKEY`).
///
/// To do the same, this function returns an empty key in place of such a
/// key. The core refuses the empty key at the point where C refuses the
/// original. No slice is ever built over a key of a wrong size.
///
/// Every other key is handled as in [`key_input`].
///
/// # Safety
///
/// `key` points to a valid value.
unsafe fn put_key_input<'a>(key: *const MDB_val, max_key: usize) -> Result<&'a [u8], c_int> {
    // SAFETY: per this function's contract.
    let v = unsafe { &*key };
    if v.mv_size.wrapping_sub(1) >= max_key {
        return Ok(&[]);
    }
    if v.mv_data.is_null() {
        return Err(EINVAL);
    }
    // SAFETY: mv_data is not NULL and mv_size is at most max_key (both
    // checked above). Per this function's contract, mv_data covers
    // mv_size readable bytes.
    Ok(unsafe { std::slice::from_raw_parts(v.mv_data as *const u8, v.mv_size) })
}

/// The data of a put without `MDB_RESERVE` or `MDB_MULTIPLE`, as a slice.
///
/// C refuses data longer than `MAXDATASIZE` with `MDB_BAD_VALSIZE` and
/// does not read it (`_mdb_cursor_put`). Here there are two cases:
///
/// * Usually such data goes to the core as a slice. The core looks only
///   at its length and refuses it at the point where C does.
/// * Rust cannot build a slice over data that has no buffer, or whose
///   size is above `isize::MAX`. That data is refused here.
///
/// The second case comes earlier than in C. The core has not yet checked
/// the database handle, the flags and the transaction's state, which C
/// checks first. So a put that is also wrong in one of those ways returns
/// `MDB_BAD_VALSIZE` where C returns the other error.
///
/// # Safety
///
/// `data` points to a valid value.
unsafe fn put_data_input<'a>(data: *const MDB_val) -> Result<&'a [u8], c_int> {
    // SAFETY: per this function's contract.
    let v = unsafe { &*data };
    // The second case of the doc comment: the data is too long, and no
    // slice can be built over it.
    if v.mv_size > MAXDATASIZE && (v.mv_data.is_null() || v.mv_size > isize::MAX as usize) {
        return Err(MdbError::BadValSize.to_err_code());
    }
    // SAFETY: per this function's contract. The size the caller gives is
    // trusted, as every size is: the library cannot know how large the
    // caller's buffer really is. Data longer than MAXDATASIZE is never
    // read. The core refuses it by its length.
    unsafe { input(data) }.map(Option::unwrap_or_default)
}

/// Turns `Result<(), code>` into a return code.
fn code(r: Result<(), c_int>) -> c_int {
    r.err().unwrap_or(SUCCESS)
}

/// After `MDB_KEYEXIST` from an `MDB_NOOVERWRITE` put, C returns the
/// existing data item of the key (the first duplicate) in `data`. Not with
/// `MDB_APPEND` (the key was compared with the last key only) or
/// `MDB_CURRENT` (nothing was looked up).
///
/// # Safety
///
/// `data` is writable.
unsafe fn report_existing(
    w: &RwTxn<'static>,
    db: Dbi,
    key: &[u8],
    flags: c_uint,
    data: *mut MDB_val,
) {
    if flags & MDB_NOOVERWRITE == 0 || flags & (MDB_APPEND | MDB_CURRENT) != 0 {
        return;
    }
    if let Ok(Some(existing)) = w.get(db, key) {
        // SAFETY: per this function's contract; the value lives in the
        // transaction until its next change, as in C.
        unsafe { output(data, existing) };
    }
}

/// The result of a put, with `MDB_KEYEXIST` reporting the existing data.
///
/// # Safety
///
/// `data` is writable.
unsafe fn put_result(
    w: &RwTxn<'static>,
    db: Dbi,
    key: &[u8],
    flags: c_uint,
    data: *mut MDB_val,
    result: rlmdb::Result<()>,
) -> Result<(), c_int> {
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            if matches!(e, rlmdb::Error::Mdb(MdbError::KeyExist)) {
                // SAFETY: per this function's contract.
                unsafe { report_existing(w, db, key, flags, data) };
            }
            Err(e.to_err_code())
        }
    }
}

/// `mdb_put`: store items into a database.
///
/// Flags: `MDB_NODUPDATA`, `MDB_NOOVERWRITE` (on `MDB_KEYEXIST`, `data`
/// returns the existing data), `MDB_RESERVE` (`data->mv_size` bytes are
/// reserved and `data->mv_data` returns their address, valid until the
/// next change in the transaction; not for `MDB_DUPSORT` databases, which
/// get `EINVAL`, see `KNOWN_C_BUGS.md` row 16), `MDB_APPEND`,
/// `MDB_APPENDDUP`. Other flags give `EINVAL`. `EACCES` in a read-only
/// transaction.
#[no_mangle]
pub unsafe extern "C" fn mdb_put(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    key: *mut MDB_val,
    data: *mut MDB_val,
    flags: c_uint,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { MDB_txn::from_ptr(txn) } {
        Some(t) if !key.is_null() && !data.is_null() => t,
        _ => return EINVAL,
    };
    if t.is_read_only() {
        if !user_dbi_exists(t, dbi) || flags & !PUT_FLAGS != 0 {
            return EINVAL;
        }
        return libc::EACCES;
    }
    // A prepared transaction: C's handle and flag checks, then
    // MDB_TXN_BLOCKED.
    if let Some(checked) = t.prepared_dbi(dbi, true) {
        return match checked {
            Err(code) => code,
            Ok(()) if flags & !PUT_FLAGS != 0 => EINVAL,
            Ok(()) => bad_txn(),
        };
    }
    let limits = CopyLimits::of(t.env());
    // SAFETY: key and data point to valid values (lmdb.h).
    let (key_in, value) = match unsafe { (put_key_input(key, limits.key), &mut *data) } {
        (Ok(k), v) => (k, v),
        (Err(code), _) => return code,
    };
    let key_copy = KeyCopy::new(key_in, limits.key);
    let k = key_copy.get(key_in);
    let db = Dbi::from_raw(dbi);
    let wflags = WriteFlags::from_bits_retain(flags);
    code(t.with_write(|w| {
        if flags & MDB_RESERVE != 0 {
            let result = w.reserve(db, k, value.mv_size, wflags).map(|space| {
                value.mv_data = space.as_mut_ptr().cast();
            });
            // SAFETY: data is writable (lmdb.h).
            return unsafe { put_result(w, db, k, flags, data, result) };
        }
        // SAFETY: data points to a valid value (lmdb.h).
        let d = unsafe { put_data_input(data) }?;
        let d_copy = limits.copy_data(d);
        let result = w.put(db, k, d_copy.as_deref().unwrap_or(d), wflags);
        // SAFETY: data is writable (lmdb.h).
        unsafe { put_result(w, db, k, flags, data, result) }
    }))
}

/// `mdb_del`: delete items from a database. Without `data` (or for a
/// database without `MDB_DUPSORT`) all items of `key`; else only the
/// matching data item. `MDB_NOTFOUND` if there is nothing to delete,
/// `EACCES` in a read-only transaction.
///
/// As in C, `data` is not looked at unless the database has `MDB_DUPSORT`
/// (`lmdb.h`: it is ignored), so it may be anything for other databases.
#[no_mangle]
pub unsafe extern "C" fn mdb_del(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    key: *mut MDB_val,
    data: *mut MDB_val,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { MDB_txn::from_ptr(txn) } {
        Some(t) if !key.is_null() => t,
        _ => return EINVAL,
    };
    if t.is_read_only() {
        return if user_dbi_exists(t, dbi) {
            libc::EACCES
        } else {
            EINVAL
        };
    }
    // A prepared transaction: C's handle check, then MDB_TXN_BLOCKED.
    if let Some(checked) = t.prepared_dbi(dbi, true) {
        return checked.err().unwrap_or_else(bad_txn);
    }
    // SAFETY: key points to a valid value (lmdb.h).
    let key_in = match unsafe { key_input(key) } {
        Ok(k) => k,
        Err(code) => return code,
    };
    let limits = CopyLimits::of(t.env());
    let key_copy = KeyCopy::new(key_in, limits.key);
    let db = Dbi::from_raw(dbi);
    code(t.with_write(|w| {
        // Without MDB_DUPSORT, C drops `data` unread (after its handle and
        // transaction checks). A handle that fails the checks needs no
        // data either: the delete fails on them.
        let dupsort = w.db_flags(db).is_ok_and(|f| f.bits() & MDB_DUPSORT != 0);
        let data_in = if dupsort {
            // SAFETY: data is NULL or a valid value (lmdb.h: it is used
            // with MDB_DUPSORT).
            unsafe { input(data) }?
        } else {
            None
        };
        let data_copy = data_in.and_then(|d| limits.copy_data(d));
        match w.del(db, key_copy.get(key_in), data_copy.as_deref().or(data_in)) {
            Ok(true) => Ok(()),
            Ok(false) => Err(MdbError::NotFound.to_err_code()),
            Err(e) => Err(e.to_err_code()),
        }
    }))
}

/// `mdb_cursor_put`: store by cursor, leaving the cursor on the new item.
///
/// Flags as [`mdb_put`], plus `MDB_CURRENT` (replace the item at the cursor
/// position; the key must be the current one) and `MDB_MULTIPLE` (store
/// `data[1].mv_size` items of `data[0].mv_size` bytes each from
/// `data[0].mv_data` as duplicates of `key`, `MDB_DUPFIXED` only; on return
/// `data[1].mv_size` is the number stored). Unknown flag bits are ignored,
/// as in C. `EACCES` in a read-only transaction, after C's `MDB_MULTIPLE`
/// checks (which, as in C, clear `data[1].mv_size`).
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_put(
    cursor: *mut MDB_cursor,
    key: *mut MDB_val,
    data: *mut MDB_val,
    flags: c_uint,
) -> c_int {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    let c = match unsafe { MDB_cursor::from_ptr(cursor) } {
        Some(c) if !key.is_null() && !data.is_null() => c,
        _ => return EINVAL,
    };
    let Some(t) = c.txn() else {
        return EINVAL;
    };
    let flags = flags & CURSOR_PUT_FLAGS;
    let mut multiple = None;
    if flags & MDB_MULTIPLE != 0 {
        // SAFETY: with MDB_MULTIPLE, data points to an array of two values
        // (lmdb.h).
        let (first, second) = unsafe { (&*data, &mut *data.add(1)) };
        let count = second.mv_size;
        if count == 0 {
            return EINVAL;
        }
        second.mv_size = 0;
        if c.db_flags() & MDB_DUPFIXED == 0 {
            return MdbError::Incompatible.to_err_code();
        }
        if first.mv_size.checked_mul(count).is_none() {
            return MdbError::BadValSize.to_err_code();
        }
        multiple = Some((first.mv_size, count));
    }
    if t.is_read_only() {
        return libc::EACCES;
    }
    let limits = CopyLimits::of(t.env());
    // SAFETY: key and data point to valid values (lmdb.h).
    let (key_in, value) = match unsafe { (put_key_input(key, limits.key), &mut *data) } {
        (Ok(k), v) => (k, v),
        (Err(code), _) => return code,
    };
    let key_copy = KeyCopy::new(key_in, limits.key);
    let k = key_copy.get(key_in);
    let wflags = WriteFlags::from_bits_retain(flags);
    code(c.with_cursor(|access| {
        let CursorAccess::Write(w, id) = access else {
            return Err(libc::EACCES);
        };
        let db = Dbi::from_raw(c.dbi());
        if let Some((size, count)) = multiple {
            if size.wrapping_sub(1) >= limits.key {
                // The items are empty, or longer than the maximum key size.
                // C refuses both with MDB_BAD_VALSIZE in its size checks,
                // which come after MDB_BAD_TXN and the key checks, and it
                // does not read the items. A put of empty data fails the
                // same checks, so that is what runs here.
                let flags = WriteFlags::from_bits_retain(flags & !MDB_MULTIPLE);
                return w.cursor_put(id, k, &[], flags).map_err(|e| e.to_err_code());
            }
            // No buffer holds more than isize::MAX bytes. C would read
            // past the caller's buffer here.
            if value.mv_data.is_null() || size * count > isize::MAX as usize {
                return Err(EINVAL);
            }
            // SAFETY: data[0] covers count items of size bytes (lmdb.h).
            // The product does not overflow and is at most isize::MAX
            // (both checked above).
            let items =
                unsafe { std::slice::from_raw_parts(value.mv_data as *const u8, size * count) };
            // The items may be what MDB_GET_MULTIPLE returned from a dirty
            // page of this transaction, which the put changes: copy a
            // page's worth or less (see the module documentation).
            let items_copy = (items.len() <= limits.multiple).then(|| items.to_vec());
            let items = items_copy.as_deref().unwrap_or(items);
            let stored = w
                .cursor_put_multiple(id, k, items, size, wflags)
                .map_err(|e| e.to_err_code())?;
            // C: the count, and data[0] advanced to the last item stored
            // (or to the first one not stored).
            let advanced = if stored == count { stored - 1 } else { stored };
            value.mv_data = value
                .mv_data
                .cast::<u8>()
                .wrapping_add(advanced * size)
                .cast();
            // SAFETY: data points to an array of two values (lmdb.h).
            unsafe { (*data.add(1)).mv_size = stored };
            return Ok(());
        }
        if flags & MDB_RESERVE != 0 {
            let result = w
                .cursor_reserve(id, k, value.mv_size, wflags)
                .map(|space| value.mv_data = space.as_mut_ptr().cast());
            // SAFETY: data is writable (lmdb.h).
            return unsafe { put_result(w, db, k, flags, data, result) };
        }
        // SAFETY: data points to a valid value (lmdb.h).
        let d = unsafe { put_data_input(data) }?;
        let d_copy = limits.copy_data(d);
        let result = w.cursor_put(id, k, d_copy.as_deref().unwrap_or(d), wflags);
        // SAFETY: data is writable (lmdb.h).
        unsafe { put_result(w, db, k, flags, data, result) }
    }))
}

/// `mdb_cursor_del`: delete the current key/data pair; with
/// `MDB_NODUPDATA`, all data items of the current key (`MDB_DUPSORT`).
/// Other flag bits are ignored, as in C. `EINVAL` if the cursor is not
/// positioned, `MDB_NOTFOUND` if it is past the end, `EACCES` in a
/// read-only transaction.
#[no_mangle]
pub unsafe extern "C" fn mdb_cursor_del(cursor: *mut MDB_cursor, flags: c_uint) -> c_int {
    // SAFETY: cursor is NULL or a live handle (lmdb.h).
    let Some(c) = (unsafe { MDB_cursor::from_ptr(cursor) }) else {
        return EINVAL;
    };
    match c.txn() {
        Some(t) if t.is_read_only() => return libc::EACCES,
        Some(_) => {}
        None => return EINVAL,
    }
    let wflags = WriteFlags::from_bits_retain(flags & MDB_NODUPDATA);
    code(c.with_cursor(|access| match access {
        CursorAccess::Write(w, id) => w.cursor_del(id, wflags).map_err(|e| e.to_err_code()),
        CursorAccess::Read(_) => Err(libc::EACCES),
    }))
}

/// `mdb_drop`: empty (`del == 0`) or delete and close (`del == 1`) a
/// database. All its pages go to the free list; cursors on it become
/// unpositioned. With `del == 1` the handle is closed in the environment at
/// once (also if the transaction aborts later), as in C; the main DB cannot
/// be deleted and is only emptied. `EACCES` in a read-only transaction,
/// `EINVAL` for other `del` values or the free DB, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_drop(txn: *mut MDB_txn, dbi: MDB_dbi, del: c_int) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { MDB_txn::from_ptr(txn) } {
        Some(t) if (del as c_uint) <= 1 => t,
        _ => return EINVAL,
    };
    if t.is_read_only() {
        return if user_dbi_exists(t, dbi) {
            libc::EACCES
        } else {
            EINVAL
        };
    }
    // A prepared transaction: C's handle checks (`TXN_DBI_CHANGED`:
    // `MDB_BAD_DBI`), then mdb_cursor_open's MDB_TXN_BLOCKED.
    if let Some(checked) = t.prepared_dbi(dbi, true) {
        return checked.err().unwrap_or_else(bad_txn);
    }
    let db = Dbi::from_raw(dbi);
    let result = t.with_write(|w| {
        if del == 1 {
            w.drop_db(db)
        } else {
            w.clear_db(db)
        }
        .map_err(|e| e.to_err_code())
    });
    // With del = 1 the core closes the handle (C: mdb_dbi_close) and
    // forgets its comparators (until a nested transaction's abort reopens
    // it).
    code(result)
}

/// `mdb_env_copy2`/`mdb_env_copyfd2` flag: compact while copying.
const MDB_CP_COMPACT: c_uint = 0x01;

/// The open environment behind `env`, or `EINVAL` (C would crash on NULL
/// or misbehave before `mdb_env_open`).
///
/// # Safety
///
/// `env` is NULL or a live handle.
unsafe fn open_env<'a>(env: *mut MDB_env) -> Result<&'a rlmdb::Environment, c_int> {
    // SAFETY: per this function's contract.
    unsafe { MDB_env::from_ptr(env) }
        .and_then(MDB_env::open_env)
        .ok_or(EINVAL)
}

/// `mdb_env_copy`: copy an environment to the specified path (a directory
/// that exists, or with `MDB_NOSUBDIR` the file name), which must not hold
/// a data file yet. The copy is a snapshot; writers may continue. No lock
/// file is created.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copy(env: *mut MDB_env, path: *const c_char) -> c_int {
    // SAFETY: arguments as documented in lmdb.h.
    unsafe { mdb_env_copy2(env, path, 0) }
}

/// `mdb_env_copyfd`: copy an environment to the specified file
/// descriptor (written from its current position; not closed, not synced).
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copyfd(env: *mut MDB_env, fd: mdb_filehandle_t) -> c_int {
    // SAFETY: arguments as documented in lmdb.h.
    unsafe { mdb_env_copyfd2(env, fd, 0) }
}

/// `mdb_env_copy2`: copy an environment to the specified path, with
/// options: `MDB_CP_COMPACT` omits free pages and renumbers the others (the
/// copy's free list is empty). Other flag bits are ignored, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copy2(
    env: *mut MDB_env,
    path: *const c_char,
    flags: c_uint,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) if !path.is_null() => e,
        _ => return EINVAL,
    };
    // SAFETY: path is a NUL-terminated string (lmdb.h).
    let path = unsafe { std::ffi::CStr::from_ptr(path) };
    let path = crate::platform::path_from_c(path);
    crate::rc(e.copy_to_path(path, flags & MDB_CP_COMPACT != 0))
}

/// `mdb_env_copyfd2`: copy an environment to the specified file
/// descriptor, with options (see [`mdb_env_copy2`]). A descriptor that
/// cannot be one (-1; on Windows NULL or `INVALID_HANDLE_VALUE`) gives the
/// error C's first write gets, `EBADF` (Windows: `ERROR_INVALID_HANDLE`);
/// `EINVAL` is for the environment handle.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copyfd2(
    env: *mut MDB_env,
    fd: mdb_filehandle_t,
    flags: c_uint,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { open_env(env) } {
        Ok(e) => e,
        Err(code) => return code,
    };
    // SAFETY: a descriptor (on Windows a handle) other than -1 is an open
    // file of the caller (lmdb.h), which stays open for the duration of
    // the call; it is only borrowed.
    let Some(fd) = (unsafe { crate::platform::borrow_handle(fd) }) else {
        return crate::platform::BAD_HANDLE;
    };
    crate::rc(e.copy_to_fd(fd, flags & MDB_CP_COMPACT != 0))
}
