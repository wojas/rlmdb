//! Link options of the LMDB 0.9 stub, which is built as `liblmdb09.so` and
//! installed as `liblmdb.so.0`. See `../link.rs`.
//!
//! * SONAME: `liblmdb.so.0`. Distributions give C LMDB 0.9 this name, so
//!   a program linked against either library finds the other.
//! * Install name: `@rpath/liblmdb.dylib`.
//! * `-z nodelete`.

include!("../link.rs");

fn main() {
    link_options("liblmdb.so.0", "liblmdb.dylib");
}
