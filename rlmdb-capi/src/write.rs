//! The write side of `lmdb.h`: `mdb_put`, `mdb_del`, `mdb_cursor_put`,
//! `mdb_cursor_del`, `mdb_drop` and `mdb_env_copy*`.
//!
//! # Checks
//!
//! Each function makes C's argument checks in C's order. Then it calls
//! the write transaction of the core ([`rlmdb::RwTxn`]). The core repeats
//! the checks at the level of the transaction, such as `MDB_BAD_TXN` and
//! `MDB_BAD_VALSIZE`, in C's order. Every write through a read-only
//! transaction fails with `EACCES`, as in C.
//!
//! # Output values
//!
//! Output values follow C:
//!
//! * `MDB_RESERVE` returns the reserved space in `data`. The space is
//!   valid until the next change in the transaction.
//! * A failed `MDB_NOOVERWRITE` put returns the existing data in `data`,
//!   together with `MDB_KEYEXIST`.
//! * `MDB_MULTIPLE` stores the number of items written in
//!   `data[1].mv_size`. It also advances `data[0].mv_data`, as C does.
//!
//! # Copies of keys and data
//!
//! Keys and data given to these functions may point into the pages of
//! the transaction itself. An example is a key that `mdb_cursor_get` has
//! just returned in the same write transaction, as `mtest.c` does. The
//! core changes those pages while it works, so such inputs are copied
//! first:
//!
//! * Keys are always copied.
//! * Data is copied up to the largest size that a leaf page can hold
//!   inline. Larger data lives on overflow pages. C also requires that
//!   such data is not passed back.
//!
//! The limits are those of the environment (`CopyLimits`):
//!
//! * Keys up to the maximum key size of the environment. That is 511
//!   bytes in LMDB 0.9. In LMDB 1.0 it is up to 32698 bytes, on 64 KiB
//!   pages.
//! * Data up to half a page.
//! * `MDB_MULTIPLE` items up to a page.
//!
//! A page here is the page of the environment or the largest page of
//! LMDB 0.9 (32 KiB), whichever is larger.
//!
//! For an LMDB 0.9 environment the limits are what they always were:
//! 511 bytes, 16 KiB and 32 KiB. Its keys are copied to the stack. The
//! longer keys of 1.0 environments are copied to the heap.

use std::os::raw::{c_char, c_int, c_uint};

use rlmdb::consts::{
    MAXDATASIZE, MDB_APPEND, MDB_APPENDDUP, MDB_CURRENT, MDB_DUPFIXED, MDB_DUPSORT, MDB_MAXKEYSIZE,
    MDB_MULTIPLE, MDB_NODUPDATA, MDB_NOOVERWRITE, MDB_RESERVE,
};
use rlmdb::{Dbi, MdbError, RwTxn, Transaction, WriteFlags};

use crate::handles::{bad_txn, CursorAccess, MDB_cursor, MDB_env, MDB_txn};
use crate::txn::WRITE_TXN_OPEN_ON_THIS_THREAD;
use crate::types::*;
use crate::SUCCESS;

const EINVAL: c_int = libc::EINVAL;

/// The flags that `mdb_put` accepts. Other flags give `EINVAL`, as in C.
const PUT_FLAGS: c_uint =
    MDB_NOOVERWRITE | MDB_NODUPDATA | MDB_RESERVE | MDB_APPEND | MDB_APPENDDUP;

/// The flags that `mdb_cursor_put` uses. C ignores all other bits.
const CURSOR_PUT_FLAGS: c_uint = PUT_FLAGS | MDB_CURRENT | MDB_MULTIPLE;

/// How much of a caller's key and data a write operation copies first.
/// The limits are per environment. See "Copies of keys and data" in the
/// module documentation.
#[derive(Debug, Clone, Copy)]
struct CopyLimits {
    /// Keys up to this size are copied. It is the maximum key size of the
    /// environment (`mdb_env_get_maxkeysize`). Longer keys are not copied,
    /// because the core refuses them before it changes anything.
    key: usize,
    /// Data up to this size is copied. It is half a page, an upper bound
    /// for the data of a node stored inline in a leaf page.
    data: usize,
    /// `MDB_MULTIPLE` items up to this size are copied. It is a page, the
    /// most that `MDB_GET_MULTIPLE` and `MDB_NEXT_MULTIPLE` return.
    multiple: usize,
}

impl CopyLimits {
    /// Returns the limits of the open environment of `env`.
    ///
    /// The page is the largest of LMDB 0.9 (`MAX_PAGESIZE`, 32 KiB), or
    /// the page of the environment if that is larger. LMDB 1.0 allows
    /// 64 KiB. So a 0.9 environment copies exactly what it did before 1.0
    /// existed.
    fn of(env: &MDB_env) -> CopyLimits {
        let Some(e) = env.open_env() else {
            // A transaction implies an open environment, so this is never
            // used.
            return CopyLimits::of_size(MDB_MAXKEYSIZE, rlmdb::consts::MAX_PAGESIZE);
        };
        CopyLimits::of_size(e.max_key_size(), e.page_size())
    }

    /// Returns the limits for keys up to `max_key` bytes and pages of
    /// `page_size`.
    fn of_size(max_key: usize, page_size: usize) -> CopyLimits {
        let page = page_size.max(rlmdb::consts::MAX_PAGESIZE);
        CopyLimits {
            key: max_key,
            data: page / 2,
            multiple: page,
        }
    }

    /// Copies `data` out of the caller's memory if it could live inline
    /// in a leaf page. Returns `None` for larger data.
    fn copy_data(&self, data: &[u8]) -> Option<Vec<u8>> {
        (data.len() <= self.data).then(|| data.to_vec())
    }
}

/// Makes C's `TXN_DBI_EXIST(txn, dbi, DB_USRVALID)` check for a read-only
/// transaction. Returns `false` unless `dbi` is a user database handle of
/// the active transaction.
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
        // Never a read-only transaction.
        |_| Err(EINVAL),
    )
    .is_ok()
}

/// A key copied out of the caller's memory. See "Copies of keys and data"
/// in the module documentation.
///
/// * A key of up to `MDB_MAXKEYSIZE` (511) bytes, the limit of LMDB 0.9,
///   is copied to the stack.
/// * A longer key, up to the limit of the environment, is copied to the
///   heap. The limit of LMDB 1.0 is larger than 511.
/// * A key above that limit is not copied. The core refuses it before it
///   changes anything.
pub(crate) struct KeyCopy {
    buf: [u8; MDB_MAXKEYSIZE],
    len: usize,
    /// The copy of a key longer than `buf`. Otherwise it is empty and has
    /// no allocation.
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

    /// Returns the key to pass on. That is the copy, or `original` if the
    /// key was too long to copy.
    pub(crate) fn get<'a>(&'a self, original: &'a [u8]) -> &'a [u8] {
        match self.buf.get(..self.len) {
            Some(k) => k,
            // Only keys longer than `buf` are copied there.
            None if !self.long.is_empty() => &self.long,
            None => original,
        }
    }
}

/// Returns the key of a write operation. Returns `EINVAL` if its pointer
/// is NULL with a non-zero size, where C would crash.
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

/// Stores the existing data item of `key` in `data`, as C does after
/// `MDB_KEYEXIST` from an `MDB_NOOVERWRITE` put. The item is the first
/// duplicate of the key.
///
/// C does not do this with two flags:
///
/// * `MDB_APPEND`, because the key was compared with the last key only.
/// * `MDB_CURRENT`, because nothing was looked up.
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
        // SAFETY: per this function's contract. The value lives in the
        // transaction until its next change, as in C.
        unsafe { output(data, existing) };
    }
}

/// Returns the result of a put. With `MDB_KEYEXIST` it also reports the
/// existing data, see [`report_existing`].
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
/// The flags:
///
/// * `MDB_NODUPDATA`.
/// * `MDB_NOOVERWRITE`. On `MDB_KEYEXIST`, `data` returns the existing
///   data.
/// * `MDB_RESERVE`. `data->mv_size` bytes are reserved, and
///   `data->mv_data` returns their address. The space is valid until the
///   next change in the transaction. The flag is not for `MDB_DUPSORT`
///   databases, which get `EINVAL`, see `KNOWN_C_BUGS.md` row 16.
/// * `MDB_APPEND`.
/// * `MDB_APPENDDUP`.
///
/// Other flags give `EINVAL`. A read-only transaction gives `EACCES`.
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

/// `mdb_del`: delete items from a database.
///
/// Without `data`, or for a database without `MDB_DUPSORT`, the call
/// deletes all items of `key`. Otherwise it deletes only the matching
/// data item.
///
/// Returns `MDB_NOTFOUND` if there is nothing to delete, and `EACCES` in
/// a read-only transaction.
///
/// As in C, `data` is not looked at unless the database has
/// `MDB_DUPSORT`. `lmdb.h` says that it is ignored. So `data` may be
/// anything for other databases.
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
        // Without MDB_DUPSORT, C drops `data` unread, after its handle and
        // transaction checks. A handle that fails those checks needs no
        // data either, because the delete fails on them.
        let dupsort = w.db_flags(db).is_ok_and(|f| f.bits() & MDB_DUPSORT != 0);
        let data_in = if dupsort {
            // SAFETY: data is NULL or a valid value. lmdb.h requires that,
            // because data is used with MDB_DUPSORT.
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
/// The flags are those of [`mdb_put`], plus two:
///
/// * `MDB_CURRENT` replaces the item at the cursor position. The key
///   must be the current one.
/// * `MDB_MULTIPLE` stores `data[1].mv_size` items of `data[0].mv_size`
///   bytes each, from `data[0].mv_data`, as duplicates of `key`. It is
///   for `MDB_DUPFIXED` databases only. On return, `data[1].mv_size` is
///   the number of items stored.
///
/// Unknown flag bits are ignored, as in C.
///
/// A read-only transaction gives `EACCES`. That comes after C's
/// `MDB_MULTIPLE` checks, which clear `data[1].mv_size`, as in C.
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
            // page of this transaction, and the put changes that page. So
            // items of a page's worth or less are copied, see "Copies of
            // keys and data" in the module documentation.
            let items_copy = (items.len() <= limits.multiple).then(|| items.to_vec());
            let items = items_copy.as_deref().unwrap_or(items);
            let stored = w
                .cursor_put_multiple(id, k, items, size, wflags)
                .map_err(|e| e.to_err_code())?;
            // As C does, store the count, and advance data[0] to the last
            // item stored. If not all items were stored, advance it to the
            // first one that was not.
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

/// `mdb_cursor_del`: delete the current key/data pair. With
/// `MDB_NODUPDATA`, delete all data items of the current key, in an
/// `MDB_DUPSORT` database. Other flag bits are ignored, as in C.
///
/// Returns `EINVAL` if the cursor is not positioned, `MDB_NOTFOUND` if it
/// is past the end, and `EACCES` in a read-only transaction.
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

/// `mdb_drop`: empty a database (`del == 0`), or delete and close it
/// (`del == 1`).
///
/// All pages of the database go to the free list. Cursors on it become
/// unpositioned.
///
/// With `del == 1` the handle is closed in the environment at once, also
/// if the transaction aborts later, as in C. The main DB cannot be
/// deleted and is only emptied.
///
/// Returns `EACCES` in a read-only transaction. Returns `EINVAL` for
/// other values of `del` and for the free DB, as in C.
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
    // A prepared transaction gets C's handle checks, then the
    // MDB_TXN_BLOCKED check of mdb_cursor_open. The handle checks include
    // `TXN_DBI_CHANGED`, which gives `MDB_BAD_DBI`.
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
    // With del = 1 the core closes the handle, as C does with
    // mdb_dbi_close, and forgets its comparators. This lasts until the
    // abort of a nested transaction reopens the handle.
    code(result)
}

/// The flag of `mdb_env_copy2` and `mdb_env_copyfd2` that compacts while
/// copying.
const MDB_CP_COMPACT: c_uint = 0x01;

/// Returns the open environment behind `env` for a copy, or an error
/// code.
///
/// * `EINVAL` if there is no open environment. C would crash on NULL, and
///   misbehave before `mdb_env_open`.
/// * [`WRITE_TXN_OPEN_ON_THIS_THREAD`] for a plain copy on a thread that
///   has a write transaction of the handle open. A plain copy waits for
///   the writer lock, which that thread holds. A compacting copy takes no
///   lock. See [`MDB_env::meta_read_would_deadlock`] for Windows.
///
/// # Safety
///
/// `env` is NULL or a live handle.
unsafe fn env_to_copy<'a>(
    env: *mut MDB_env,
    flags: c_uint,
) -> Result<&'a rlmdb::Environment, c_int> {
    // SAFETY: per this function's contract.
    let handle = unsafe { MDB_env::from_ptr(env) }.ok_or(EINVAL)?;
    let open = handle.open_env().ok_or(EINVAL)?;
    if flags & MDB_CP_COMPACT == 0 && handle.meta_read_would_deadlock(open) {
        return Err(WRITE_TXN_OPEN_ON_THIS_THREAD);
    }
    Ok(open)
}

/// `mdb_env_copy`: copy an environment to the specified path.
///
/// The path is a directory that exists, or the file name with
/// `MDB_NOSUBDIR`. It must not hold a data file yet. The copy is a
/// snapshot, and writers may continue. No lock file is created.
///
/// On the thread of a write transaction of the same handle, the copy
/// returns `EDEADLK`. See [`mdb_env_copy2`].
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copy(env: *mut MDB_env, path: *const c_char) -> c_int {
    // SAFETY: arguments as documented in lmdb.h.
    unsafe { mdb_env_copy2(env, path, 0) }
}

/// `mdb_env_copyfd`: copy an environment to the specified file
/// descriptor. The copy is written from the current position of the
/// descriptor. The descriptor is not closed and not synced.
///
/// On the thread of a write transaction of the same handle, the copy
/// returns `EDEADLK`. See [`mdb_env_copy2`].
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copyfd(env: *mut MDB_env, fd: mdb_filehandle_t) -> c_int {
    // SAFETY: arguments as documented in lmdb.h.
    unsafe { mdb_env_copyfd2(env, fd, 0) }
}

/// `mdb_env_copy2`: copy an environment to the specified path, with
/// options.
///
/// `MDB_CP_COMPACT` omits free pages and renumbers the others. The free
/// list of the copy is empty. Other flag bits are ignored, as in C.
///
/// # A write transaction on the calling thread
///
/// Without `MDB_CP_COMPACT`, the copy holds the writer lock while it reads
/// the meta pages. On a thread that has a write transaction of the same
/// handle open, it returns [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`)
/// and creates no file. C waits for ever there. With `MDB_NOLOCK`, C
/// takes no lock and copies.
///
/// On Windows, with a lock file, the copy works on that thread, as in C.
/// The writer lock there is a mutex that its owner may lock again.
///
/// A compacting copy takes no lock and works on that thread too.
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copy2(
    env: *mut MDB_env,
    path: *const c_char,
    flags: c_uint,
) -> c_int {
    if path.is_null() {
        return EINVAL;
    }
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { env_to_copy(env, flags) } {
        Ok(e) => e,
        Err(code) => return code,
    };
    // SAFETY: path is a NUL-terminated string (lmdb.h).
    let path = unsafe { std::ffi::CStr::from_ptr(path) };
    let path = crate::platform::path_from_c(path);
    crate::rc(e.copy_to_path(path, flags & MDB_CP_COMPACT != 0))
}

/// `mdb_env_copyfd2`: copy an environment to the specified file
/// descriptor, with options. See [`mdb_env_copy2`] for the options.
///
/// A descriptor that cannot be one gives the error that C's first write
/// gets. That is `EBADF`, and `ERROR_INVALID_HANDLE` on Windows. Such a
/// descriptor is -1, and on Windows NULL or `INVALID_HANDLE_VALUE`.
/// `EINVAL` is for the environment handle.
///
/// On the thread of a write transaction of the same handle, a copy without
/// `MDB_CP_COMPACT` returns [`WRITE_TXN_OPEN_ON_THIS_THREAD`] (`EDEADLK`),
/// before it looks at the descriptor. See [`mdb_env_copy2`].
#[no_mangle]
pub unsafe extern "C" fn mdb_env_copyfd2(
    env: *mut MDB_env,
    fd: mdb_filehandle_t,
    flags: c_uint,
) -> c_int {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let e = match unsafe { env_to_copy(env, flags) } {
        Ok(e) => e,
        Err(code) => return code,
    };
    // SAFETY: a descriptor other than -1 is an open file of the caller,
    // as lmdb.h requires. It stays open for the duration of the call, and
    // it is only borrowed. On Windows the descriptor is a handle.
    let Some(fd) = (unsafe { crate::platform::borrow_handle(fd) }) else {
        return crate::platform::BAD_HANDLE;
    };
    crate::rc(e.copy_to_fd(fd, flags & MDB_CP_COMPACT != 0))
}
