//! The stub that stands in for C LMDB 1.0, for programs built against C
//! LMDB 1.0.
//!
//! The library is built as `liblmdb10.*`. Its SONAME is `liblmdb.so`,
//! unless `RLMDB_LMDB10_SONAME` sets another one at build time.
//! `scripts/install-libs.sh` installs it under its SONAME in a directory
//! of its own.
//!
//! It exports what `librlmdb` exports. `mdb_version` reports 1.0.85. New
//! environments are LMDB 1.0 unless the program or `RLMDB_DEFAULT_FORMAT`
//! asks for 0.9. See `rlmdb_capi::Profile::Lmdb10`.

#![deny(missing_docs)]

rlmdb_capi::artifact_symbols!(rlmdb_capi::Profile::Lmdb10);
