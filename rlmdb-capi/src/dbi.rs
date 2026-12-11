//! `lmdb.h` section "Database handles": `mdb_dbi_open`, `mdb_stat`,
//! `mdb_dbi_flags`, `mdb_dbi_close`, `mdb_set_compare`, `mdb_set_dupsort`,
//! `mdb_set_relfunc`, `mdb_set_relctx`, `mdb_cmp`, `mdb_dcmp`.
//!
//! C's `TXN_DBI_EXIST` check fails for a reset read transaction, because C
//! sets its `mt_numdbs` to 0. So these functions return `EINVAL` there.
//! The exception is `mdb_dbi_open`, which checks `MDB_TXN_BLOCKED` and
//! returns `MDB_BAD_TXN`.
//!
//! A write transaction can create a database with `MDB_CREATE`. The
//! handle is usable in that transaction at once. Other transactions can
//! use it after the transaction commits. If the transaction aborts, the
//! handle is closed, as C's `mdb_dbis_update` does.

use std::cmp::Ordering;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_uint, c_void};

use rlmdb::consts::{FREE_DBI, MDB_CREATE, MDB_DUPSORT, MDB_INTEGERKEY, VALID_FLAGS};
use rlmdb::{Comparator, DatabaseFlags, Dbi, Transaction};

use crate::cmp::{c_function_of, trampoline_for};
use crate::handles::{bad_txn, prepared_dbi_check, MDB_env, MDB_txn};
use crate::types::*;
use crate::write::KeyCopy;
use crate::SUCCESS;

const EINVAL: c_int = libc::EINVAL;

/// Turns `Result<(), code>` into a return code.
fn code(r: Result<(), c_int>) -> c_int {
    r.err().unwrap_or(SUCCESS)
}

/// The transaction behind `txn`, or `EINVAL` for NULL.
///
/// # Safety
///
/// `txn` is NULL or a live handle.
unsafe fn txn_ref<'a>(txn: *mut MDB_txn) -> Result<&'a MDB_txn, c_int> {
    // SAFETY: per this function's contract.
    unsafe { MDB_txn::from_ptr(txn) }.ok_or(EINVAL)
}

/// `mdb_dbi_open`: open a database in the environment.
///
/// Without `MDB_CREATE` this opens an existing database, and returns
/// `MDB_NOTFOUND` if there is none. With `MDB_CREATE` a write transaction
/// creates a missing database. A read-only transaction returns `EACCES`
/// for it, as in C.
///
/// The flags of an existing database are taken from the file. Other flags
/// in `flags` are ignored, as in C.
///
/// The main DB (`name == NULL`) is a special case. A write transaction
/// adds the persistent flags to the record of the main DB, as in C. A
/// read-only transaction ignores them. C would OR them into the
/// transaction's in-memory copy of the main DB record.
#[no_mangle]
pub unsafe extern "C" fn mdb_dbi_open(
    txn: *mut MDB_txn,
    name: *const c_char,
    flags: c_uint,
    dbi: *mut MDB_dbi,
) -> c_int {
    if flags & !VALID_FLAGS != 0 {
        return EINVAL;
    }
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { txn_ref(txn) } {
        Ok(t) if !dbi.is_null() => t,
        _ => return EINVAL,
    };
    let name = if name.is_null() {
        None
    } else {
        // SAFETY: name is a NUL-terminated string (lmdb.h).
        Some(unsafe { CStr::from_ptr(name) }.to_bytes())
    };
    let opened = if t.is_read_only() {
        t.with_read(bad_txn(), |rt| open_in_read_txn(rt.txn(), name, flags))
    } else {
        // Copy the name before the database is created, as the puts of
        // `write.rs` copy their keys. The name may point into a page of
        // this transaction, and creating the database changes that page.
        // This happens with LMDB 1.0: a key in the main DB ends with the
        // NUL of the name, so the address of the key is a valid name.
        let max_key = t.env().open_env().map_or(0, |e| e.max_key_size());
        let copy = name.map(|n| KeyCopy::new(n, max_key));
        let name = name.zip(copy.as_ref()).map(|(n, c)| c.get(n));
        t.with_write(|w| {
            w.create_db_bytes(name, DatabaseFlags::from_bits_retain(flags))
                .map_err(|e| e.to_err_code())
        })
    };
    match opened {
        Ok(db) => {
            // SAFETY: dbi is non-NULL and writable (lmdb.h).
            unsafe { *dbi = db.to_raw() };
            SUCCESS
        }
        Err(code) => code,
    }
}

/// `mdb_dbi_open` in a read-only transaction: existing databases only.
fn open_in_read_txn(
    txn: &dyn Transaction,
    name: Option<&[u8]>,
    flags: c_uint,
) -> Result<Dbi, c_int> {
    let Some(name) = name else {
        return Ok(Dbi::MAIN);
    };
    match txn.open_db_bytes(Some(name)) {
        Ok(db) => Ok(db),
        Err(e) if e.not_found() && flags & MDB_CREATE != 0 => {
            // C: a main DB with these flags cannot hold named DBs.
            let main = txn.db_flags(Dbi::MAIN).map_err(|e| e.to_err_code())?;
            if main.bits() & (MDB_DUPSORT | MDB_INTEGERKEY) != 0 {
                Err(rlmdb::MdbError::Incompatible.to_err_code())
            } else {
                // Creating a database needs a write transaction.
                Err(libc::EACCES)
            }
        }
        Err(e) => Err(e.to_err_code()),
    }
}

/// `mdb_dbi_flags` in a write transaction that `mdb_txn_prepare` is done
/// with. `p` is the prepared transaction. It is `None` if the prepare
/// ended the transaction. C's handle check fails then.
fn prepared_db_flags(
    p: Option<&rlmdb::PreparedTxn<'static>>,
    dbi: MDB_dbi,
) -> Result<DatabaseFlags, c_int> {
    p.ok_or(EINVAL)?
        .db_flags(Dbi::from_raw(dbi))
        .map_err(|e| e.to_err_code())
}

/// `mdb_stat`: retrieve statistics for a database.
#[no_mangle]
pub unsafe extern "C" fn mdb_stat(txn: *mut MDB_txn, dbi: MDB_dbi, stat: *mut MDB_stat) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { txn_ref(txn) } {
        Ok(t) if !stat.is_null() => t,
        _ => return EINVAL,
    };
    let result = t.with_txn(
        EINVAL,
        |rt| rt.stat(Dbi::from_raw(dbi)).map_err(|e| e.to_err_code()),
        |p| prepared_dbi_check(p, dbi, false).and(Err(bad_txn())),
    );
    match result {
        Ok(s) => {
            // SAFETY: stat is non-NULL and writable (lmdb.h).
            unsafe { *stat = s.into() };
            SUCCESS
        }
        Err(code) => code,
    }
}

/// `mdb_dbi_flags`: retrieve the persistent flags of a database. As in C,
/// this does not work for the free-page DB.
#[no_mangle]
pub unsafe extern "C" fn mdb_dbi_flags(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    flags: *mut c_uint,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    let t = match unsafe { txn_ref(txn) } {
        Ok(t) if !flags.is_null() => t,
        _ => return EINVAL,
    };
    let result = t.with_txn(
        EINVAL,
        |rt| rt.db_flags(Dbi::from_raw(dbi)).map_err(|e| e.to_err_code()),
        |p| prepared_db_flags(p, dbi),
    );
    match result {
        Ok(f) => {
            // SAFETY: flags is non-NULL and writable (lmdb.h).
            unsafe { *flags = f.bits() };
            SUCCESS
        }
        Err(code) => code,
    }
}

/// `mdb_dbi_close`: close a database handle. Later use of the handle in
/// any transaction fails with `MDB_BAD_DBI`. Core handles and unknown
/// handles are ignored, as in C.
#[no_mangle]
pub unsafe extern "C" fn mdb_dbi_close(env: *mut MDB_env, dbi: MDB_dbi) {
    // SAFETY: env is NULL or a live handle (lmdb.h).
    let Some(e) = (unsafe { MDB_env::from_ptr(env) }) else {
        return;
    };
    if let Some(open) = e.open_env() {
        // The core also forgets the comparators installed on the handle.
        open.close_db(Dbi::from_raw(dbi));
    }
}

/// Installs a C comparator on `dbi`. This is the shared code of
/// `mdb_set_compare` and `mdb_set_dupsort`.
///
/// A NULL `cmp` restores the default order. C would store NULL and crash
/// on the next comparison.
///
/// # Safety
///
/// `txn` is NULL or a live handle.
unsafe fn set_comparator(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    cmp: Option<MDB_cmp_func>,
    dup: bool,
) -> c_int {
    // SAFETY: per this function's contract.
    let t = match unsafe { txn_ref(txn) } {
        Ok(t) => t,
        Err(code) => return code,
    };
    let rust_cmp = || match cmp {
        Some(f) => trampoline_for(f).map(Some).ok_or(libc::ENOMEM),
        None => Ok(None),
    };
    let db = Dbi::from_raw(dbi);
    code(t.with_txn(
        EINVAL,
        |rt| {
            let rust_cmp = rust_cmp()?;
            let set = if dup {
                rt.set_dupsort(db, rust_cmp)
            } else {
                rt.set_compare(db, rust_cmp)
            };
            set.map_err(|e| e.to_err_code())
        },
        // As in C, a prepared transaction still sets the handle's function.
        |p| {
            let p = p.ok_or(EINVAL)?;
            p.set_comparator(db, rust_cmp()?, dup)
                .map_err(|e| e.to_err_code())
        },
    ))
}

/// `mdb_set_compare`: set a custom key comparison function for a database.
///
/// As in C, the function belongs to the environment's handle. It takes
/// effect at once in `txn`, also for cursors of `txn` that were opened
/// before. It also applies to every transaction that uses the handle
/// later.
///
/// `lmdb.h` asks to call it before anything is read or written with the
/// handle, in every process that uses the database.
///
/// A NULL function restores the default order. C would crash on the next
/// comparison.
#[no_mangle]
pub unsafe extern "C" fn mdb_set_compare(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    cmp: Option<MDB_cmp_func>,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    unsafe { set_comparator(txn, dbi, cmp, false) }
}

/// `mdb_set_dupsort`: set a custom data comparison function for an
/// `MDB_DUPSORT` database.
///
/// The rules are those of [`mdb_set_compare`], with one exception. A
/// cursor opened before the call keeps the order it started with for the
/// duplicates of a key. That is as in C, where `mdb_xcursor_init0` copies
/// the function into the cursor.
#[no_mangle]
pub unsafe extern "C" fn mdb_set_dupsort(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    cmp: Option<MDB_cmp_func>,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    unsafe { set_comparator(txn, dbi, cmp, true) }
}

/// Checks `dbi` like C's `TXN_DBI_EXIST(txn, dbi, DB_USRVALID)`.
///
/// # Safety
///
/// `txn` is NULL or a live handle.
unsafe fn check_user_dbi(txn: *mut MDB_txn, dbi: MDB_dbi) -> c_int {
    // SAFETY: per this function's contract.
    let t = match unsafe { txn_ref(txn) } {
        Ok(t) => t,
        Err(code) => return code,
    };
    // C does not check for closed/reused handles here.
    let user_dbi = |flags: rlmdb::Result<DatabaseFlags>| match flags {
        Ok(_) | Err(rlmdb::Error::Mdb(rlmdb::MdbError::BadDbi)) => Ok(()),
        Err(_) => Err(EINVAL),
    };
    code(t.with_txn(
        EINVAL,
        |rt| user_dbi(rt.db_flags(Dbi::from_raw(dbi))),
        |p| user_dbi(p.ok_or(EINVAL)?.db_flags(Dbi::from_raw(dbi))),
    ))
}

/// `mdb_set_relfunc`: set a relocation function for a `MDB_FIXEDMAP`
/// database. The function is accepted and ignored. LMDB 0.9 never calls
/// it either.
#[no_mangle]
pub unsafe extern "C" fn mdb_set_relfunc(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    _rel: Option<MDB_rel_func>,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    unsafe { check_user_dbi(txn, dbi) }
}

/// `mdb_set_relctx`: set a context pointer for the relocation function.
/// Accepted and ignored, as [`mdb_set_relfunc`].
#[no_mangle]
pub unsafe extern "C" fn mdb_set_relctx(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    _ctx: *mut c_void,
) -> c_int {
    // SAFETY: txn is NULL or a live handle (lmdb.h).
    unsafe { check_user_dbi(txn, dbi) }
}

/// The C sign convention for an ordering.
fn sign(o: Ordering) -> c_int {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// The built-in comparator of `dbi` in `t`, as `mdb_default_cmp` chooses it
/// from the flags of the database. `a_len` is the size of the first
/// operand.
///
/// `None` in two cases:
///
/// * There is no built-in comparator. That is `mdb_dcmp` on a database
///   without `MDB_DUPSORT`, where C would call a NULL function.
/// * The transaction is not active.
fn default_comparator(t: &MDB_txn, dbi: MDB_dbi, dup: bool, a_len: usize) -> Option<Comparator> {
    if dbi == FREE_DBI {
        // C sets `me_dbxs[FREE_DBI].md_cmp = mdb_cmp_long`. The free-page
        // DB has no duplicates.
        return (!dup).then_some(Comparator::Long);
    }
    let flags = t
        .with_txn(
            EINVAL,
            |rt| rt.db_flags(Dbi::from_raw(dbi)).map_err(|e| e.to_err_code()),
            |p| prepared_db_flags(p, dbi),
        )
        .ok()?
        .bits();
    if !dup {
        return Some(Comparator::default_key(flags));
    }
    // As in `mdb_dcmp`: `mdb_cmp_int` becomes `mdb_cmp_clong` for items
    // of the size of `size_t`.
    Comparator::default_dup(flags).map(|c| {
        if c.is_int() && a_len == std::mem::size_of::<usize>() {
            Comparator::Clong
        } else {
            c
        }
    })
}

/// Compares `a` and `b` with the comparator of `dbi`. This is the shared
/// code of `mdb_cmp` and `mdb_dcmp`.
///
/// The comparator is the C function installed for the database. If there
/// is none, it is the built-in one.
///
/// The installed functions are read from the core (C's `me_dbxs`), which
/// keeps them with the handle. They go when the handle is closed. They
/// come back when the abort of a nested transaction that dropped the
/// database reopens the handle.
///
/// # Safety
///
/// `txn` is NULL or a live handle. `a` and `b` are NULL or valid values.
unsafe fn compare(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    a: *const MDB_val,
    b: *const MDB_val,
    dup: bool,
) -> c_int {
    // SAFETY: per this function's contract.
    let Ok(t) = (unsafe { txn_ref(txn) }) else {
        return 0;
    };
    // SAFETY: per this function's contract.
    let (Ok(Some(sa)), Ok(Some(sb))) = (unsafe { input(a) }, unsafe { input(b) }) else {
        return 0;
    };
    let (key, dcmp) = t.env().open_env().map_or((None, None), |e| {
        e.installed_comparators(Dbi::from_raw(dbi))
    });
    if let Some(cmp) = if dup { dcmp } else { key } {
        return match c_function_of(cmp) {
            // SAFETY: `f` is the comparator that the program installed.
            // `a` and `b` are valid values, which `input` checked above.
            Some(f) => crate::callback::call("a comparison function", || unsafe { f(a, b) }),
            // Not a trampoline: it was installed through the Rust API.
            None => sign(cmp(sa, sb)),
        };
    }
    default_comparator(t, dbi, dup, sa.len()).map_or(0, |c| sign(c.compare(sa, sb)))
}

/// `mdb_cmp`: compare two keys according to a particular database.
///
/// Returns a value below 0, 0, or a value above 0, like C. The built-in
/// orders return exactly -1, 0 or 1, where C's may return other negative
/// or positive values. Invalid arguments give 0, where C would crash.
#[no_mangle]
pub unsafe extern "C" fn mdb_cmp(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    a: *const MDB_val,
    b: *const MDB_val,
) -> c_int {
    // SAFETY: arguments as documented in lmdb.h.
    unsafe { compare(txn, dbi, a, b, false) }
}

/// `mdb_dcmp`: compare two data items according to a particular database
/// (`MDB_DUPSORT` only). Same conventions as [`mdb_cmp`].
#[no_mangle]
pub unsafe extern "C" fn mdb_dcmp(
    txn: *mut MDB_txn,
    dbi: MDB_dbi,
    a: *const MDB_val,
    b: *const MDB_val,
) -> c_int {
    // SAFETY: arguments as documented in lmdb.h.
    unsafe { compare(txn, dbi, a, b, true) }
}
