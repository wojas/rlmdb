//! Link options of `librlmdb.so` and `librlmdb.dylib`. See `../link.rs`.
//!
//! * SONAME: `librlmdb.so`.
//! * Install name: `@rpath/librlmdb.dylib`.
//! * `-z nodelete`.

include!("../link.rs");

fn main() {
    link_options("librlmdb.so", "librlmdb.dylib");
}
