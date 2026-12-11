//! `librlmdb`: the C library of rlmdb, which programs link with `-lrlmdb`.
//!
//! Its files are `librlmdb.a`, `librlmdb.so` and `librlmdb.dylib`, and
//! `rlmdb.dll` on Windows.
//!
//! It exports every function of LMDB 0.9.37's `lmdb.h`, of LMDB 1.0.3's
//! `lmdb.h` and of `rlmdb.h`. The functions come from `rlmdb-capi`.
//!
//! `mdb_version` reports rlmdb's own version. New environments are LMDB
//! 0.9 unless the program asks for 1.0. See `rlmdb_capi::Profile::Rlmdb`.

#![deny(missing_docs)]

rlmdb_capi::artifact_symbols!(rlmdb_capi::Profile::Rlmdb);
