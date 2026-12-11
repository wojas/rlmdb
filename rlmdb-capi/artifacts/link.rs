// Link options of the three shared libraries. The build script of each
// artifact package includes this file with `include!("../link.rs")`.
//
// # The library's name for the dynamic linker
//
// * On ELF systems the name is the SONAME, set with `-Wl,-soname`.
// * On macOS it is the install name, `@rpath/<file>`.
//   `scripts/install-libs.sh` replaces it with the installed path.
// * Windows needs none, because a DLL is found by its file name.
//
// Without these options a cdylib records its build path on macOS, and no
// name at all on ELF systems.
//
// # `dlclose` must not unload the library
//
// The library keeps process-wide state:
//
// * the registry of open environments;
// * the strings that `mdb_strerror` and `rlmdb_version` return, which are
//   built on first use and promised to be static.
//
// Also, a program may close one copy of a binding while another copy
// still uses LMDB.
//
// What keeps the library loaded depends on the system:
//
// * Linux: the library is linked with `-z nodelete`. That sets
//   `DF_1_NODELETE`, as if the library were loaded with `RTLD_NODELETE`.
//   `dlclose` keeps the library, and a later `dlopen` gets the same copy,
//   already initialised.
// * Android, the BSDs, illumos and Solaris: they are ELF systems too and
//   get the same flag. The linkers of Android and illumos honour it. On
//   the BSDs and Solaris this is untested.
// * macOS: no flag is needed. dyld never unloads an image with
//   thread-local variables, and Rust's standard library has them.
//
// `rlmdb-capi/tests/capi_dlopen.rs` checks this on Linux and on macOS.
//
// Windows is different and needs no flag. `FreeLibrary` unloads the DLL
// with its last reference, as it does a C `lmdb.dll`. A later
// `LoadLibrary` initialises a fresh copy.

/// Prints the link options of the shared library whose ELF SONAME is
/// `soname` and whose file on macOS is `dylib`.
fn link_options(soname: &str, dylib: &str) {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    match os.as_str() {
        "linux" | "android" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,{soname}");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
        }
        // The Apple systems with dynamic libraries (watchOS has none).
        "macos" | "ios" | "tvos" | "visionos" => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/{dylib}");
            // Leave room in the Mach-O header for the installed path.
            // `install_name_tool -id` writes that path over the short
            // `@rpath` one. Without the room, a long prefix fails with
            // "larger updated load commands do not fit".
            println!("cargo:rustc-cdylib-link-arg=-Wl,-headerpad_max_install_names");
        }
        // The illumos and Solaris link editor takes the SONAME with -h.
        "illumos" | "solaris" => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-h,{soname}");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
        }
        _ => {}
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../link.rs");
}

/// Whether `name` can be a library file name in a linker argument. It
/// must not be empty, must not contain a path separator, and must not
/// contain anything that a shell or `-Wl,` would split on.
#[allow(dead_code)]
fn valid_soname(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}
