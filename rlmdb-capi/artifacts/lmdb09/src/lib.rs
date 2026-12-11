//! The stub that stands in for C LMDB 0.9, for programs built against C
//! LMDB 0.9. Such programs find it through `LD_PRELOAD` or
//! `LD_LIBRARY_PATH`.
//!
//! The library is built as `liblmdb09.*`, because cargo cannot name two
//! libraries of one workspace `liblmdb`. Its SONAME is `liblmdb.so.0`.
//! `scripts/install-libs.sh` installs it as `liblmdb.so.0` in a directory
//! of its own.
//!
//! It exports what `librlmdb` exports. `mdb_version` reports 0.9.85. New
//! environments are LMDB 0.9 unless the program asks for 1.0. See
//! `rlmdb_capi::Profile::Lmdb09`.

#![deny(missing_docs)]

rlmdb_capi::artifact_symbols!(rlmdb_capi::Profile::Lmdb09);
