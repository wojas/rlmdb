//! The C API of LMDB (`lmdb.h`), implemented over the Rust [`rlmdb`]
//! crate.
//!
//! This crate is the implementation. Three small packages next to it
//! (`artifacts/`) link it into the libraries that C programs use. See
//! [`profile`].
//!
//! * `librlmdb` is the library of rlmdb's own name. Its files are
//!   `librlmdb.a`, `librlmdb.so` and `librlmdb.dylib`, and programs link
//!   it with `-lrlmdb`.
//! * Two stubs named `liblmdb` stand in for one C release each. They are
//!   for programs built against C LMDB, which find them through
//!   `LD_PRELOAD` or `LD_LIBRARY_PATH`. The 0.9 stub has the SONAME
//!   `liblmdb.so.0`. The 1.0 stub has the SONAME `liblmdb.so`, and its
//!   new environments are LMDB 1.0.
//!
//! # Exported functions and headers
//!
//! All three libraries export the same functions:
//!
//! * those of LMDB 0.9.37's `lmdb.h`;
//! * those that LMDB 1.0's `lmdb.h` adds ([`v10`]), which are implemented
//!   where rlmdb can and return `ENOTSUP` otherwise;
//! * rlmdb's own `rlmdb_*` functions.
//!
//! The headers are in `include`:
//!
//! * `lmdb.h` is the header of LMDB 1.0.3, unmodified. It is the API of
//!   all three libraries: a superset of 0.9's with the same ABI.
//! * `rlmdb.h` declares rlmdb's functions. It also works after LMDB 0.9's
//!   `lmdb.h`.
//!
//! # Data-file formats
//!
//! The core handles two data-file formats, LMDB 0.9 and LMDB 1.0.
//! Environments of both are opened through the same `mdb_*` functions. An
//! existing file is opened in its own format. A new file gets the format
//! that `rlmdb_env_set_format` asks for, or a default (see
//! [`env::mdb_env_open`]).
//!
//! # A thin layer
//!
//! This layer is deliberately thin. It does three things:
//!
//! * It validates arguments, with the same checks, in the same order and
//!   with the same return codes as `mdb.c`.
//! * It translates between C and Rust types.
//! * It owns the handles.
//!
//! All database logic lives in [`rlmdb::core`].
//!
//! # Modules
//!
//! The modules are grouped like the sections of `lmdb.h`.
//!
//! * [`version`] has `mdb_version`, `mdb_strerror`, and `rlmdb_version`
//!   and `rlmdb_version_string` of `rlmdb.h`. All but `mdb_strerror` are
//!   exported by the artifacts, see [`profile`].
//! * [`profile`] has the library profiles and [`artifact_symbols!`].
//! * [`format`](mod@format) has the data-file format functions of
//!   `rlmdb.h`. They are `rlmdb_env_set_format`, `rlmdb_env_get_format`,
//!   `rlmdb_sniff_format`, `rlmdb_set_default_format` and
//!   `rlmdb_env_set_pagesize`.
//! * [`feature`] has the feature functions of `rlmdb.h`, and
//!   `rlmdb_env_read_environment`. The feature functions are
//!   `rlmdb_features`, `rlmdb_feature_default`,
//!   `rlmdb_env_enable_feature`, `rlmdb_env_disable_feature` and
//!   `rlmdb_env_feature_enabled`.
//! * [`env`](mod@env) has `mdb_env_*`, `mdb_reader_list` and
//!   `mdb_reader_check`. `mdb_env_create` goes through
//!   [`env::env_create`].
//! * [`v10`] has the functions of LMDB 1.0's `lmdb.h` that 0.9's lacks.
//!   They are `mdb_env_set_pagesize`, `mdb_txn_flags`, `mdb_cursor_is_db`
//!   and the unimplemented ones.
//! * [`txn`] has `mdb_txn_*`.
//! * [`dbi`] has `mdb_dbi_*`, `mdb_stat`, `mdb_set_compare` & co.,
//!   `mdb_cmp` and `mdb_dcmp`.
//! * [`cursor`] has `mdb_get` and `mdb_cursor_open`, `close`, `renew`,
//!   `get`, `count` & co., for read-only and write transactions.
//! * [`write`](mod@write) has `mdb_put`, `mdb_del`, `mdb_cursor_put`,
//!   `mdb_cursor_del`, `mdb_drop` and `mdb_env_copy*`.
//! * [`types`] has the `#[repr(C)]` structs and callback types of the
//!   header.
//! * [`handles`] has the opaque handles `MDB_env`, `MDB_txn` and
//!   `MDB_cursor`.
//!
//! Three modules are private:
//!
//! * `erased` is the one place where Rust lifetimes are erased, so that
//!   transactions and cursors can live in heap handles owned by C.
//! * `cmp` adapts C comparison functions to Rust comparators.
//! * `callback` is where every call of a callback of the program goes
//!   through. A callback that unwinds aborts the process there.
//!
//! # Safety contract
//!
//! Every exported function is an `unsafe extern "C" fn` with the contract of
//! `lmdb.h`:
//!
//! * Handle arguments are NULL or live handles returned by this library.
//! * `MDB_val` pointers are NULL or point to valid values whose `mv_data`
//!   covers `mv_size` bytes.
//! * Output pointers are NULL or writable.
//!
//! Using a handle after it was freed is undefined behaviour, as in C. An
//! example is closing an environment while transactions are alive.
//!
//! Where C would dereference a NULL handle, this implementation returns
//! `EINVAL` instead.
//!
//! A panic inside an exported function aborts the process. The Rust core
//! does not panic on corrupt data, so a panic would be a bug.

#![deny(unsafe_op_in_unsafe_fn, missing_docs)]
#![warn(clippy::all)]
// The C names of the header are kept on purpose (`MDB_env`, `MDB_val`, …).
#![allow(non_camel_case_types)]
// The safety contract of every exported function is the one documented in
// lmdb.h. It is stated once in the crate documentation above.
#![allow(clippy::missing_safety_doc)]

mod callback;
mod cmp;
pub mod cursor;
pub mod dbi;
pub mod env;
mod erased;
pub mod feature;
pub mod format;
pub mod handles;
mod platform;
pub mod profile;
pub mod txn;
pub mod types;
pub mod v10;
pub mod version;
pub mod write;

pub use handles::{MDB_cursor, MDB_env, MDB_txn};
pub use profile::Profile;
pub use types::*;

use std::os::raw::c_int;

/// `MDB_SUCCESS`.
pub(crate) const SUCCESS: c_int = 0;

/// The C return code for a Rust result.
pub(crate) fn rc(result: rlmdb::Result<()>) -> c_int {
    match result {
        Ok(()) => SUCCESS,
        Err(e) => e.to_err_code(),
    }
}
