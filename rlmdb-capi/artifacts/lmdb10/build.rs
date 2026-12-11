//! Link options of the LMDB 1.0 stub, which is built as `liblmdb10.so` and
//! installed under its SONAME. See `../link.rs`.
//!
//! * SONAME: `liblmdb.so`, or the value of `RLMDB_LMDB10_SONAME` at build
//!   time. Upstream's Makefile sets no SONAME, and at the time of writing
//!   no distribution ships C LMDB 1.0. The variable is for a system whose
//!   C LMDB 1.0 has another SONAME, for example `liblmdb.so.1`.
//! * Install name: `@rpath/liblmdb.dylib`. The variable is for ELF
//!   systems only.
//! * `-z nodelete`.

include!("../link.rs");

/// The variable that overrides the SONAME.
const SONAME_VAR: &str = "RLMDB_LMDB10_SONAME";

fn main() {
    println!("cargo:rerun-if-env-changed={SONAME_VAR}");
    let soname = std::env::var(SONAME_VAR).unwrap_or_else(|_| "liblmdb.so".to_owned());
    assert!(
        valid_soname(&soname),
        "{SONAME_VAR}={soname:?} is not a library file name \
         (letters, digits and . _ + - only)"
    );
    link_options(&soname, "liblmdb.dylib");
}
