//! Building C programs for the tests, against either library.
//!
//! # The libraries
//!
//! * [`Lib::C`] is the C LMDB 0.9.37 sources in `tests/lmdb-c/0.9`,
//!   compiled here into `liblmdbc.a`. It is the oracle.
//! * [`Lib::Rust`] is `librlmdb.a`, built by cargo from the `librlmdb`
//!   package (`artifacts/rlmdb`). Programs get the vendored `lmdb.h` of
//!   LMDB 0.9 (`tests/lmdb-c/0.9`) and `rlmdb.h`. This is a program
//!   written for LMDB 0.9 on librlmdb, the counterpart of [`Lib::C`].
//! * [`Lib::RustApi`] is `librlmdb.a` with its own headers alone
//!   (`include`: the `lmdb.h` of LMDB 1.0 and `rlmdb.h`). That is how a
//!   program written for the API of librlmdb is built.
//! * [`Lib::C10`] is the C LMDB 1.0 sources in `tests/lmdb-c/1.0`,
//!   compiled into `liblmdbc10.a`, with the `lmdb.h` of 1.0. It is the 1.0
//!   oracle.
//! * [`Lib::Rust10`] is the LMDB 1.0 stub `liblmdb10.a`
//!   (`artifacts/lmdb10`) with `include`, whose `lmdb.h` is that of 1.0.
//!   That is how a program built for C LMDB 1.0 uses it.
//!
//! An upstream program includes the `lmdb.h` next to it, because
//! `#include "..."` looks in the directory of the source first. For the
//! 1.0 builds that header is byte for byte the one in `include`
//! (`src/version.rs` checks it).
//!
//! The libraries of the three artifact packages ([`Artifact`]) are
//! dev-dependencies of this crate, so cargo builds them (static and
//! shared) before the integration tests.
//!
//! Programs that load LMDB with `dlopen` ([`Builder::dl_program`]) use the
//! shared builds instead: [`Builder::c_shared_lib`] and [`rust_cdylib`].
//!
//! # When and where programs are built
//!
//! There is no build step for the tests. The `cc` crate is used at test
//! time, with the target triple derived from the host: the tests always
//! run on the build host. Programs are built once per test process into
//! `CARGO_TARGET_TMPDIR/capi/<test binary>-<pid>-<nanos>/`, so Rust-linked
//! programs always use the current library.
//!
//! The directory is unique per test process, because several test runs may
//! share one target directory at the same time:
//!
//! * two `cargo test` commands in one checkout,
//! * `scripts/linux-test.sh` runs from different worktrees, which all
//!   mount the same Docker volume as `target/`. With PID namespaces, even
//!   the pids of two containers can be equal.
//!
//! With a fixed directory, a starting run once deleted and rewrote the
//! programs and environments that another run was using. That made all of
//! `tests/concurrency.rs` fail now and then on Linux. Directories of runs
//! that ended more than a day ago are removed.
//!
//! # Deterministic `mtest` data
//!
//! The upstream `mtest*.c` programs seed `rand()` with `time(NULL)`. The
//! tests build them with `tests/c/mtest_shim.h`, which makes the seed
//! `$MTEST_SEED` (default 20261030). So their data is deterministic.
//!
//! # Windows
//!
//! * The static libraries are `librlmdb.a` (MinGW) or `rlmdb.lib` (MSVC).
//! * The DLL is `rlmdb.dll`, with its import library `librlmdb.dll.a` or
//!   `rlmdb.dll.lib`.
//! * The stubs are named likewise, `lmdb09` and `lmdb10`.
//! * Programs are built with MinGW's `gcc` or MSVC's `cl` ([`Compiler`]).
//! * The POSIX calls of the test programs come from `tests/compat`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Which LMDB a program is linked against, and with which headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lib {
    /// The C library (oracle).
    C,
    /// The Rust library (`librlmdb.a`), with LMDB 0.9's `lmdb.h` and
    /// `rlmdb.h`.
    Rust,
    /// The Rust library (`librlmdb.a`) with its headers (`include`: LMDB
    /// 1.0's `lmdb.h` and `rlmdb.h`).
    RustApi,
    /// The C library of LMDB 1.0 (the 1.0 oracle), with its `lmdb.h`.
    C10,
    /// The Rust LMDB 1.0 stub (`liblmdb10.a`) with LMDB 1.0's `lmdb.h`
    /// (`include`'s).
    Rust10,
}

impl Lib {
    pub fn name(self) -> &'static str {
        match self {
            Lib::C => "c",
            Lib::Rust => "rust",
            Lib::RustApi => "rust-api",
            Lib::C10 => "c10",
            Lib::Rust10 => "rust10",
        }
    }

    /// One of the Rust libraries (built with `-DLMDB_RUST`)?
    pub fn is_rust(self) -> bool {
        matches!(self, Lib::Rust | Lib::RustApi | Lib::Rust10)
    }

    /// Whether this is `librlmdb`, which is built with `-DLMDB_LIBRLMDB`
    /// too. Its `mdb_version` reports the version of rlmdb, and its new
    /// environments are LMDB 0.9.
    pub fn is_librlmdb(self) -> bool {
        matches!(self, Lib::Rust | Lib::RustApi)
    }

    /// Built with LMDB 1.0's `lmdb.h`?
    pub fn is_v10(self) -> bool {
        matches!(self, Lib::RustApi | Lib::C10 | Lib::Rust10)
    }

    /// The include directories, in this order. They hold the `lmdb.h`, and
    /// for the Rust libraries the `rlmdb.h`, that a program built against
    /// this library sees.
    pub fn includes(self) -> Vec<PathBuf> {
        match self {
            Lib::C => vec![c_src()],
            Lib::Rust => vec![c_src(), crate_dir().join("include")],
            Lib::RustApi | Lib::Rust10 => vec![crate_dir().join("include")],
            Lib::C10 => vec![c10_src()],
        }
    }

    /// The directory of the upstream sources and programs of this
    /// library's release (`tests/lmdb-c/0.9` or `1.0`).
    pub fn src(self) -> PathBuf {
        if self.is_v10() {
            c10_src()
        } else {
            c_src()
        }
    }
}

/// The three libraries built from this crate (see `src/profile.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Artifact {
    /// `librlmdb` (package `librlmdb`).
    Rlmdb,
    /// The LMDB 0.9 stub (package `lmdb09-stub`, built as `liblmdb09`).
    Lmdb09,
    /// The LMDB 1.0 stub (package `lmdb10-stub`, built as `liblmdb10`).
    Lmdb10,
}

impl Artifact {
    pub const ALL: [Artifact; 3] = [Artifact::Rlmdb, Artifact::Lmdb09, Artifact::Lmdb10];

    /// The cargo lib name: the files are `lib<name>.a`, `lib<name>.so`, ...
    pub fn lib_name(self) -> &'static str {
        match self {
            Artifact::Rlmdb => "rlmdb",
            Artifact::Lmdb09 => "lmdb09",
            Artifact::Lmdb10 => "lmdb10",
        }
    }

    /// What `mdb_version` reports. In `librlmdb` it is the version of
    /// rlmdb, which is that of the workspace
    /// (`rlmdb::version_info().rlmdb`). In the stubs it is 0.9.85 and
    /// 1.0.85.
    pub fn lmdb_version(self) -> (i32, i32, i32) {
        match self {
            Artifact::Rlmdb => {
                let (ma, mi, pa) = rlmdb::version_info().rlmdb;
                let int = |n: u32| i32::try_from(n).unwrap();
                (int(ma), int(mi), int(pa))
            }
            Artifact::Lmdb09 => (0, 9, 85),
            Artifact::Lmdb10 => (1, 0, 85),
        }
    }

    /// The format of new environments that ask for none, as the number of
    /// `rlmdb.h`: 9 or 10.
    pub fn default_format(self) -> u32 {
        match self {
            Artifact::Rlmdb | Artifact::Lmdb09 => 9,
            Artifact::Lmdb10 => 10,
        }
    }

    /// The SONAME on ELF systems. That of the 1.0 stub is the default one:
    /// the build takes another from `RLMDB_LMDB10_SONAME`, which the tests
    /// do not set.
    pub fn soname(self) -> &'static str {
        match self {
            Artifact::Rlmdb => "librlmdb.so",
            Artifact::Lmdb09 => "liblmdb.so.0",
            Artifact::Lmdb10 => "liblmdb.so",
        }
    }
}

/// `rlmdb-capi`.
pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `tests/lmdb-c/0.9`: the C sources and tools.
pub fn c_src() -> PathBuf {
    crate_dir().join("../tests/lmdb-c/0.9")
}

/// `tests/lmdb-c/1.0`: the C sources and tools of LMDB 1.0.
pub fn c10_src() -> PathBuf {
    crate_dir().join("../tests/lmdb-c/1.0")
}

/// `tests/c`: our own C test programs.
pub fn test_c_dir() -> PathBuf {
    crate_dir().join("tests/c")
}

/// `interop/c`: the C peer of the interop test bed (`cpeer`), a plain
/// `lmdb.h` client.
pub fn cpeer_dir() -> PathBuf {
    crate_dir().join("../interop/c")
}

/// The file name of static library `name`, as `try_compile(name)` of `cc`
/// and a staticlib of cargo make it: `lib<name>.a`, or `<name>.lib` with
/// MSVC.
pub fn static_lib_name(name: &str) -> String {
    if cfg!(target_env = "msvc") {
        format!("{name}.lib")
    } else {
        format!("lib{name}.a")
    }
}

/// The file `name` that cargo built for a dev-dependency of this crate
/// ([`find_built_file`]).
fn built_file(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    find_built_file(&exe, name).unwrap_or_else(|| {
        panic!(
            "{name} not found among cargo's outputs for {}; build with `cargo test -p rlmdb-capi`",
            exe.display()
        )
    })
}

/// The directory of the outputs of cargo for this build profile
/// (`target/<profile>`), found from the path of the running test
/// executable. Cargo before 1.100 puts the executable in
/// `target/<profile>/deps`. The build directory of cargo 1.100 keeps it in
/// `target/<profile>/build/<package>/<hash>/out`.
fn profile_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if dir.file_name()? == "deps" {
        return dir.parent().map(Path::to_path_buf);
    }
    let build = exe.ancestors().nth(4)?;
    if build.file_name()? == "build" {
        return build.parent().map(Path::to_path_buf);
    }
    None
}

/// The file `name` that cargo built for this profile. It is looked for in
/// three places:
///
/// * `target/<profile>`, where cargo copies the outputs of the packages
///   that it was asked to build,
/// * `deps` (cargo before 1.100),
/// * `build/<package>/<hash>/out` (cargo 1.100, also for dependencies).
///
/// If there are several, the newest is taken: a target directory may hold
/// the outputs of older builds.
fn find_built_file(exe: &Path, name: &str) -> Option<PathBuf> {
    let profile = profile_dir(exe)?;
    let mut candidates = vec![profile.join(name), profile.join("deps").join(name)];
    if let Ok(packages) = std::fs::read_dir(profile.join("build")) {
        for package in packages.flatten() {
            if let Ok(units) = std::fs::read_dir(package.path()) {
                for unit in units.flatten() {
                    candidates.push(unit.path().join("out").join(name));
                }
            }
        }
    }
    candidates
        .into_iter()
        .filter_map(|p| {
            let modified = std::fs::metadata(&p).ok()?.modified().ok()?;
            Some((modified, p))
        })
        .max()
        .map(|(_, p)| p)
}

/// The static library of `artifact` (`librlmdb.a`, `liblmdb09.a`, ...;
/// `rlmdb.lib` & co. with MSVC).
pub fn artifact_staticlib(artifact: Artifact) -> PathBuf {
    built_file(&static_lib_name(artifact.lib_name()))
}

/// The shared library of `artifact` (`librlmdb.so`, `librlmdb.dylib`,
/// `rlmdb.dll`, ...).
pub fn artifact_cdylib(artifact: Artifact) -> PathBuf {
    built_file(&shared_lib_name(artifact.lib_name()))
}

/// The Rust static library programs link: `librlmdb.a`.
pub fn rust_staticlib() -> PathBuf {
    artifact_staticlib(Artifact::Rlmdb)
}

/// The file name of a shared library `lib<name>` on this platform
/// (`<name>.dll` on Windows).
pub fn shared_lib_name(name: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{name}.dylib")
    } else if cfg!(windows) {
        format!("{name}.dll")
    } else {
        format!("lib{name}.so")
    }
}

/// The functions `lmdb.h` declares (`mdb_*`, one declaration per line,
/// starting in the first column).
pub fn lmdb_h_functions() -> Vec<String> {
    let names = header_functions(&c_src().join("lmdb.h"), "mdb_");
    // 0.9.37 declares 56; a change of style would show here.
    assert!(names.len() > 50, "lmdb.h declares only {names:?}");
    names
}

/// The functions whose names start with `prefix` that the C header at
/// `path` declares. Declarations start in the first column, with the name
/// before the first `(` of the line. Examples are `int mdb_env_open(`,
/// `void *mdb_modload(` and
/// `const rlmdb_version_info *rlmdb_version(void);`.
pub fn header_functions(path: &Path, prefix: &str) -> Vec<String> {
    let header = fs::read_to_string(path).unwrap();
    header
        .lines()
        .filter(|l| l.starts_with(|c: char| c.is_ascii_alphabetic()) && !l.starts_with("typedef"))
        .filter_map(|l| {
            let name = &l[..l.find('(')?];
            let start = name.rfind([' ', '*', '\t'])? + 1;
            let name = &name[start..];
            (name.starts_with(prefix)
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            .then(|| name.to_owned())
        })
        .collect()
}

/// A module-definition file (`.def`) for DLL `name` exporting `functions`.
pub fn module_definition(name: &str, functions: &[String]) -> String {
    let mut def = format!("LIBRARY {name}\nEXPORTS\n");
    for f in functions {
        def.push_str(&format!("\t{f}\n"));
    }
    def
}

/// The import library of the Rust DLL (Windows): `librlmdb.dll.a`
/// (MinGW) or `rlmdb.dll.lib` (MSVC), next to `rlmdb.dll`.
pub fn rust_import_lib() -> PathBuf {
    let dll = rust_cdylib();
    let name = if cfg!(target_env = "msvc") {
        "rlmdb.dll.lib"
    } else {
        "librlmdb.dll.a"
    };
    dll.with_file_name(name)
}

/// The Rust shared library (`librlmdb.so` / `librlmdb.dylib`,
/// `rlmdb.dll`).
pub fn rust_cdylib() -> PathBuf {
    artifact_cdylib(Artifact::Rlmdb)
}

/// System libraries a C program needs when linking Rust's `librlmdb.a`
/// (`cargo rustc -p librlmdb --lib --crate-type staticlib -- --print
/// native-static-libs`; see DETAILS.md).
pub fn rust_native_libs() -> &'static [&'static str] {
    if cfg!(all(windows, target_env = "msvc")) {
        &[
            "legacy_stdio_definitions.lib",
            "kernel32.lib",
            "advapi32.lib",
            "ntdll.lib",
            "userenv.lib",
            "ws2_32.lib",
            "dbghelp.lib",
        ]
    } else if cfg!(windows) {
        &[
            "-lkernel32",
            "-lntdll",
            "-luserenv",
            "-lws2_32",
            "-ldbghelp",
        ]
    } else if cfg!(target_os = "linux") {
        &[
            "-lgcc_s",
            "-lutil",
            "-lrt",
            "-lpthread",
            "-lm",
            "-ldl",
            "-lc",
        ]
    } else if cfg!(target_os = "freebsd") {
        &[
            "-lrt",
            "-lutil",
            "-lexecinfo",
            "-lkvm",
            "-lmemstat",
            "-lprocstat",
            "-ldevstat",
            "-lpthread",
            "-lgcc_s",
            "-lc",
            "-lm",
        ]
    } else if cfg!(target_os = "netbsd") {
        &[
            "-lutil",
            "-lrt",
            "-lexecinfo",
            "-lpthread",
            "-lgcc_s",
            "-lc",
            "-lm",
        ]
    } else if cfg!(target_os = "openbsd") {
        &[
            "-lutil",
            "-lexecinfo",
            "-lpthread",
            "-lc++abi",
            "-lc",
            "-lm",
            "-lcompiler_rt",
        ]
    } else if cfg!(target_os = "android") {
        &["-ldl", "-llog", "-lunwind", "-lm", "-lc"]
    } else if cfg!(target_os = "dragonfly") {
        &[
            "-lrt",
            "-lutil",
            "-lexecinfo",
            "-lkvm",
            "-lpthread",
            "-lgcc_pic",
            "-lc",
            "-lm",
        ]
    } else if cfg!(target_os = "illumos") {
        &[
            "-lsendfile",
            "-llgrp",
            "-lsocket",
            "-lposix4",
            "-lpthread",
            "-lresolv",
            "-lnsl",
            "-lumem",
            "-lgcc_s",
            "-lc",
            "-lm",
            "-lrt",
        ]
    } else if cfg!(target_os = "solaris") {
        &[
            "-lsendfile",
            "-llgrp",
            "-lsocket",
            "-lposix4",
            "-lpthread",
            "-lresolv",
            "-lgcc_s",
            "-lc",
            "-lm",
            "-lrt",
        ]
    } else {
        // macOS: -lSystem -lc -lm, all implied by the compiler driver.
        &[]
    }
}

/// The sanitizer that the Rust code of this test run was built with:
/// `address`, `thread`, or `None` in a plain run.
///
/// The value comes from `$RLMDB_TEST_SANITIZER`. `scripts/linux-test.sh`
/// sets it for the runs it builds with `-Zsanitizer`, which
/// `scripts/sanitizer-test.sh` starts. Sanitizer runs exist for Linux and
/// macOS only.
pub fn sanitizer() -> Option<&'static str> {
    static S: OnceLock<Option<&'static str>> = OnceLock::new();
    *S.get_or_init(|| {
        let name = std::env::var("RLMDB_TEST_SANITIZER").ok()?;
        let name = match name.as_str() {
            "" => return None,
            "address" => "address",
            "thread" => "thread",
            other => panic!("RLMDB_TEST_SANITIZER is {other:?}, not address or thread"),
        };
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            panic!("RLMDB_TEST_SANITIZER: sanitizer runs are for Linux and macOS");
        }
        Some(name)
    })
}

/// The linker arguments that add the runtime of [`sanitizer`] to a C
/// program. Empty in a plain run.
///
/// A C test program links a Rust library that was built with a sanitizer.
/// That library calls the sanitizer's runtime. rustc links the runtime
/// only into the Rust executables it builds, so the C programs have to
/// link it themselves.
///
/// **Where the runtime is.** It is `librustc-nightly_rt.<asan|tsan>` in
/// the sysroot of `rustc`. That must be the nightly toolchain the build
/// used; cargo and rustup pass it on in `$RUSTUP_TOOLCHAIN`.
///
/// **On Linux** the runtime is a static library:
///
/// * It is linked whole, so that its versions of `malloc`,
///   `pthread_mutex_lock` and other functions replace the C library's.
/// * `-rdynamic` makes it visible to the shared libraries the program
///   loads. A `librlmdb.so` built with a sanitizer calls it too.
/// * The system libraries the runtime needs follow it.
///
/// **On macOS** the runtime is a shared library, found through an rpath.
///
/// The C code itself is not built with the sanitizer. These runs check
/// the Rust code, above all the unsafe code of `rlmdb-capi`. The runtime
/// still sees every allocation and every lock of the C code.
pub fn sanitizer_link_args() -> &'static [String] {
    static ARGS: OnceLock<Vec<String>> = OnceLock::new();
    ARGS.get_or_init(|| {
        let Some(name) = sanitizer() else {
            return Vec::new();
        };
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
        let out = run_ok(Command::new(&rustc).args(["--print", "sysroot"]));
        let sysroot = String::from_utf8(out.stdout).unwrap();
        let short = if name == "address" { "asan" } else { "tsan" };
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "a"
        };
        let dir = Path::new(sysroot.trim())
            .join("lib/rustlib")
            .join(target_triple())
            .join("lib");
        let runtime = dir.join(format!("librustc-nightly_rt.{short}.{ext}"));
        assert!(
            runtime.is_file(),
            "the {name} sanitizer runtime {} is missing: run with the nightly \
             toolchain the build used ($RUSTUP_TOOLCHAIN)",
            runtime.display()
        );
        let runtime = runtime.display().to_string();
        if cfg!(target_os = "macos") {
            vec![runtime, format!("-Wl,-rpath,{}", dir.display())]
        } else {
            vec![
                "-Wl,--whole-archive".to_owned(),
                runtime,
                "-Wl,--no-whole-archive".to_owned(),
                "-rdynamic".to_owned(),
                "-lpthread".to_owned(),
                "-lm".to_owned(),
                "-ldl".to_owned(),
                "-lrt".to_owned(),
            ]
        }
    })
}

/// The library of `dlopen` that the `module.c` of C LMDB 1.0 needs, where
/// it is a library of its own (`-ldl` on Linux and FreeBSD).
pub fn dl_libs() -> &'static [&'static str] {
    if cfg!(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "dragonfly"
    )) {
        &["-ldl"]
    } else {
        &[]
    }
}

/// The host's target triple, as the `cc` crate expects it.
pub fn target_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        "android" => format!("{arch}-linux-android"),
        "solaris" if arch == "sparc64" => "sparcv9-sun-solaris".to_string(),
        "solaris" => format!("{arch}-pc-solaris"),
        "windows" if cfg!(target_env = "msvc") => format!("{arch}-pc-windows-msvc"),
        "windows" => format!("{arch}-pc-windows-gnu"),
        os => format!("{arch}-unknown-{os}"),
    }
}

fn cc_build(out_dir: &Path) -> cc::Build {
    let target = target_triple();
    let mut b = cc::Build::new();
    b.cargo_metadata(false)
        .target(&target)
        .host(&target)
        .opt_level(1)
        .debug(true)
        .out_dir(out_dir)
        .warnings(false);
    // C LMDB uses no pthreads on Windows.
    if !cfg!(windows) {
        b.flag_if_supported("-pthread");
    }
    // On Android, define `ANDROID`, as the build systems of Android do.
    // C 0.9 tests it to build without robust mutexes, which bionic does
    // not have (mdb.c line 297).
    if cfg!(target_os = "android") {
        b.define("ANDROID", None);
    }
    b
}

/// `tests/compat`: the Windows shims of the C test programs.
pub fn compat_dir() -> PathBuf {
    crate_dir().join("../tests/compat")
}

/// A C compiler command line, in the form the compiler takes it: a GNU
/// driver (`cc`, `gcc`, `clang`; MinGW's on Windows) or MSVC's `cl`.
pub struct Compiler {
    cmd: Command,
    msvc: bool,
}

impl Compiler {
    /// The C compiler of `cc_build(out_dir)`, or the C++ one with `cpp`.
    /// Objects that `cl` writes go to `out_dir`.
    pub fn new(out_dir: &Path, cpp: bool) -> Result<Compiler, cc::Error> {
        let tool = cc_build(out_dir).cpp(cpp).try_get_compiler()?;
        let msvc = tool.is_like_msvc();
        let mut cmd = tool.to_command();
        if msvc {
            cmd.arg("-nologo")
                .arg(format!("-Fo{}\\", out_dir.display()))
                // The upstream tools include <unistd.h> for getopt.
                .arg("-I")
                .arg(compat_dir().join("msvc"));
        }
        Ok(Compiler { cmd, msvc })
    }

    /// `true` for MSVC's `cl`.
    pub fn is_msvc(&self) -> bool {
        self.msvc
    }

    /// An include directory.
    pub fn include(&mut self, dir: &Path) -> &mut Self {
        self.cmd.arg("-I").arg(dir);
        self
    }

    /// A header included before the source (`-include`, `/FI`).
    pub fn force_include(&mut self, header: &Path) -> &mut Self {
        if self.msvc {
            self.cmd.arg(format!("-FI{}", header.display()));
        } else {
            self.cmd.arg("-include").arg(header);
        }
        self
    }

    /// Other arguments, as they are.
    pub fn args<I: IntoIterator<Item = S>, S: AsRef<std::ffi::OsStr>>(
        &mut self,
        args: I,
    ) -> &mut Self {
        self.cmd.args(args);
        self
    }

    /// The executable to write (`-o`, `/Fe`).
    pub fn output(&mut self, exe: &Path) -> &mut Self {
        if self.msvc {
            self.cmd.arg(format!("-Fe{}", exe.display()));
        } else {
            self.cmd.arg("-o").arg(exe);
        }
        self
    }

    /// The thread library that a test program links: `-lpthread`. Nothing
    /// on Windows, where `tests/compat` uses Windows threads.
    pub fn pthread(&mut self) -> &mut Self {
        if !cfg!(windows) {
            self.cmd.arg("-lpthread");
        }
        self
    }

    /// C99 `printf` (`%zu`) for one of our test programs with MinGW, whose
    /// default is that of msvcrt. The upstream programs keep the default,
    /// as on any Windows system.
    pub fn test_program(&mut self) -> &mut Self {
        if cfg!(windows) && !self.msvc {
            self.cmd.arg("-D__USE_MINGW_ANSI_STDIO=1");
        }
        self
    }

    /// Libraries that C LMDB itself needs: `advapi32.lib` with MSVC. The
    /// driver of MinGW links it by default.
    pub fn lmdb_system_libs(&mut self) -> &mut Self {
        if self.msvc {
            self.cmd.arg("advapi32.lib");
        }
        self
    }

    /// The command.
    pub fn command(&mut self) -> &mut Command {
        &mut self.cmd
    }
}

/// A command that runs `exe` with `argv[0] = name`.
///
/// * On Unix it uses `arg0`.
/// * On Windows `argv[0]` is the program as named. So `exe`, whose file
///   name must be `name.exe`, is run by its name, from its directory put
///   first on the `PATH` of the child.
pub fn command_as(exe: &Path, name: &str) -> Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new(exe);
        cmd.arg0(name);
        cmd
    }
    #[cfg(windows)]
    {
        assert_eq!(exe.file_stem().and_then(|s| s.to_str()), Some(name));
        let dir = exe.parent().expect("a directory");
        let mut path = std::ffi::OsString::from(dir);
        if let Some(old) = std::env::var_os("PATH") {
            path.push(";");
            path.push(old);
        }
        let mut cmd = Command::new(name);
        cmd.env("PATH", path);
        cmd
    }
}

/// The build directory and the programs built so far.
pub struct Builder {
    pub dir: PathBuf,
    built: Mutex<HashMap<(String, Lib), PathBuf>>,
    c_lib: OnceLock<PathBuf>,
    c10_lib: OnceLock<PathBuf>,
}

/// The builder for this test process.
pub fn builder() -> &'static Builder {
    static B: OnceLock<Builder> = OnceLock::new();
    B.get_or_init(|| {
        let exe = std::env::current_exe().unwrap();
        // "capi_read-<hash>" -> "capi_read": one directory per test binary
        // and process.
        let stem = exe.file_stem().unwrap().to_string_lossy().into_owned();
        let stem = stem.split('-').next().unwrap_or("tests").to_owned();
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("capi");
        remove_old_runs(&base);
        // The scratch directories of old runs, if they were under
        // `$RLMDB_TEST_SCRATCH` (`Builder::scratch`).
        if let Some(root) = scratch_root() {
            remove_old_runs(&root);
        }
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = base.join(format!("{stem}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Builder {
            dir,
            built: Mutex::new(HashMap::new()),
            c_lib: OnceLock::new(),
            c10_lib: OnceLock::new(),
        }
    })
}

/// Removes run directories in `base` that were not modified for a day.
/// Those are runs that ended long ago. A live run touches its directory
/// when it builds, or when it makes a scratch directory.
fn remove_old_runs(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    let day = Duration::from_secs(24 * 3600);
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if old {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

impl Builder {
    /// `liblmdbc.a` from `tests/lmdb-c/0.9/mdb.c` and `midl.c`.
    fn c_lib(&self) -> &Path {
        self.c_lib.get_or_init(|| {
            let out = self.dir.join("clib");
            fs::create_dir_all(&out).unwrap();
            cc_build(&out)
                .file(c_src().join("mdb.c"))
                .file(c_src().join("midl.c"))
                .include(c_src())
                .try_compile("lmdbc")
                .unwrap_or_else(|e| panic!("building the C library: {e}"));
            out.join(static_lib_name("lmdbc"))
        })
    }

    /// `liblmdbc10.a` from `tests/lmdb-c/1.0/mdb.c`, `midl.c` and
    /// `module.c`. That is the `liblmdb.a` of 1.0. Programs linked with it
    /// need [`dl_libs`] for the `dlopen` of `module.c`.
    fn c10_lib(&self) -> &Path {
        self.c10_lib.get_or_init(|| {
            let out = self.dir.join("clib10");
            fs::create_dir_all(&out).unwrap();
            cc_build(&out)
                .file(c10_src().join("mdb.c"))
                .file(c10_src().join("midl.c"))
                .file(c10_src().join("module.c"))
                .include(c10_src())
                .try_compile("lmdbc10")
                .unwrap_or_else(|e| panic!("building the C 1.0 library: {e}"));
            out.join(static_lib_name("lmdbc10"))
        })
    }

    /// Builds program `name` from `sources` against `lib`, with the
    /// include directories of [`Lib::includes`], and returns its path. It
    /// is built once per test process.
    ///
    /// The Rust-linked builds are compiled with `-DLMDB_RUST` (see `GAP()`
    /// in the test programs). Those against `librlmdb` are also compiled
    /// with `-DLMDB_LIBRLMDB`.
    pub fn program(&self, name: &str, sources: &[PathBuf], lib: Lib) -> PathBuf {
        self.program_with(name, sources, lib, &[])
    }

    /// As [`Builder::program`], with extra compiler arguments.
    pub fn program_with(
        &self,
        name: &str,
        sources: &[PathBuf],
        lib: Lib,
        extra: &[&str],
    ) -> PathBuf {
        let key = (name.to_owned(), lib);
        let mut built = self.built.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = built.get(&key) {
            return p.clone();
        }
        let out_dir = self.dir.join(lib.name());
        fs::create_dir_all(&out_dir).unwrap();
        let exe = out_dir.join(name);
        let archive = match lib {
            Lib::C => self.c_lib().to_path_buf(),
            Lib::Rust | Lib::RustApi => rust_staticlib(),
            Lib::C10 => self.c10_lib().to_path_buf(),
            Lib::Rust10 => artifact_staticlib(Artifact::Lmdb10),
        };
        // Where `cl` puts the objects. There is one directory per program,
        // because programs share source names.
        let obj_dir = out_dir.join(format!("{name}.obj"));
        if cfg!(windows) {
            fs::create_dir_all(&obj_dir).unwrap();
        }
        let mut c = Compiler::new(&obj_dir, false).unwrap();
        for dir in lib.includes() {
            c.include(&dir);
        }
        c.include(&test_c_dir());
        if !sources
            .iter()
            .any(|s| s.starts_with(c_src()) || s.starts_with(c10_src()))
        {
            c.test_program();
        }
        if lib.is_rust() {
            c.args(["-DLMDB_RUST"]);
        }
        if lib.is_librlmdb() {
            c.args(["-DLMDB_LIBRLMDB"]);
        }
        c.args(extra)
            .output(&exe)
            .args(sources)
            .args([&archive])
            .pthread();
        if lib.is_rust() {
            c.args(sanitizer_link_args()).args(rust_native_libs());
        } else {
            c.lmdb_system_libs();
        }
        if lib == Lib::C10 {
            c.args(dl_libs());
        }
        let cmd = c.command();
        let out = cmd
            .output()
            .unwrap_or_else(|e| panic!("running the C compiler: {e}"));
        assert!(
            out.status.success(),
            "building {name} ({lib:?}) failed: {cmd:?}\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        built.insert(key, exe.clone());
        exe
    }

    /// One of the C tools or test programs in `tests/lmdb-c/0.9`
    /// (`mdb_stat`, `mdb_dump`, `mdb_load`, `mtest`, …), or in
    /// `tests/lmdb-c/1.0` for the 1.0 libraries.
    pub fn tool(&self, name: &str, lib: Lib) -> PathBuf {
        self.program(name, &[lib.src().join(format!("{name}.c"))], lib)
    }

    /// One of our programs in `tests/c`.
    pub fn test_program(&self, name: &str, lib: Lib) -> PathBuf {
        self.program(name, &[test_c_dir().join(format!("{name}.c"))], lib)
    }

    /// The C library as a shared library (`liblmdbc.so` / `.dylib`,
    /// `lmdbc.dll`), for programs that load LMDB with `dlopen`.
    pub fn c_shared_lib(&self) -> PathBuf {
        let mut built = self.built.lock().unwrap_or_else(|e| e.into_inner());
        let key = ("liblmdbc-shared".to_owned(), Lib::C);
        if let Some(p) = built.get(&key) {
            return p.clone();
        }
        let out_dir = self.dir.join("clib-shared");
        fs::create_dir_all(&out_dir).unwrap();
        let lib = out_dir.join(shared_lib_name("lmdbc"));
        let mut c = Compiler::new(&out_dir, false).unwrap();
        let sources = [c_src().join("mdb.c"), c_src().join("midl.c")];
        if c.is_msvc() {
            // The linker of MinGW exports every function of a DLL. `cl`
            // exports only what a module-definition file names, because
            // lmdb.h has no __declspec(dllexport). The file names the
            // functions that lmdb.h declares, as rlmdb-capi exports them.
            let def = out_dir.join("lmdbc.def");
            fs::write(&def, module_definition("lmdbc", &lmdb_h_functions())).unwrap();
            let def_arg = format!("-DEF:{}", def.display());
            // The options of the linker come last, after -link.
            c.args(["-LD"])
                .output(&lib)
                .include(&c_src())
                .args(sources)
                .lmdb_system_libs()
                .args(["-link", def_arg.as_str()]);
        } else {
            c.args(["-shared", "-fPIC"])
                .output(&lib)
                .args(sources)
                .include(&c_src())
                .pthread();
        }
        let cmd = c.command();
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "building the shared C library failed: {cmd:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        built.insert(key, lib.clone());
        lib
    }

    /// Program `name` from `tests/c` linked against no LMDB library. It
    /// loads one with `dlopen`, and uses `lmdb.h` only for the types and
    /// constants.
    pub fn dl_program(&self, name: &str) -> PathBuf {
        let mut built = self.built.lock().unwrap_or_else(|e| e.into_inner());
        let key = (format!("{name}-dl"), Lib::C);
        if let Some(p) = built.get(&key) {
            return p.clone();
        }
        let out_dir = self.dir.join("dl");
        fs::create_dir_all(&out_dir).unwrap();
        let exe = out_dir.join(name);
        let mut c = Compiler::new(&out_dir, false).unwrap();
        c.include(&c_src())
            .test_program()
            .output(&exe)
            .args([test_c_dir().join(format!("{name}.c"))])
            .args(sanitizer_link_args())
            .pthread();
        if cfg!(target_os = "linux") {
            c.args(["-ldl"]);
        }
        let cmd = c.command();
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "building {name} failed: {cmd:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        built.insert(key, exe.clone());
        exe
    }

    /// Program `name` from `tests/c/<name>.c` compiled as C++ and linked
    /// against `lib`, a Rust library, as `<name>_cxx`. It is compiled with
    /// the C++ compiler and `-x c++`.
    ///
    /// A C++ program sees the C symbols only if the `extern "C"` guards of
    /// the headers are right. The program must not need the C++ runtime,
    /// because the C compiler driver links it.
    ///
    /// Returns `None`, with a note on stderr, when the C++ compiler cannot
    /// be run. That is `CXX`, else the default of the `cc` crate such as
    /// `c++`. So a machine with only a C compiler skips the test instead
    /// of failing it.
    pub fn cxx_test_program(&self, name: &str, lib: Lib) -> Option<PathBuf> {
        assert!(lib.is_rust(), "{lib:?}");
        let mut includes = lib.includes();
        includes.push(test_c_dir());
        let source = test_c_dir().join(format!("{name}.c"));
        let obj_name = format!("{name}-{}", lib.name());
        let mut defines = vec!["LMDB_RUST"];
        if lib.is_librlmdb() {
            defines.push("LMDB_LIBRLMDB");
        }
        let obj = self.strict_object(&obj_name, &source, &includes, &defines, true)?;
        Some(self.program(&format!("{name}_cxx"), &[obj], lib))
    }

    /// `source` compiled with warnings as errors into an object named
    /// after `name`. The include directories `includes` are given in that
    /// order, and the macros `defines` as `-D<name>`.
    ///
    /// With `cpp` it is compiled as C++, without exceptions and RTTI: the
    /// object must not need the C++ runtime.
    ///
    /// Returns `None`, with a note on stderr, when the C++ compiler cannot
    /// be run (see [`Builder::cxx_test_program`]).
    pub fn strict_object(
        &self,
        name: &str,
        source: &Path,
        includes: &[PathBuf],
        defines: &[&str],
        cpp: bool,
    ) -> Option<PathBuf> {
        let out_dir = self.dir.join(if cpp { "cxx" } else { "strict" });
        fs::create_dir_all(&out_dir).unwrap();
        let obj = out_dir.join(format!("{name}.o"));
        let compiler = match cc_build(&out_dir).cpp(cpp).try_get_compiler() {
            Ok(c) => c,
            Err(e) if cpp => {
                eprintln!("skipped: no C++ compiler ({e})");
                return None;
            }
            Err(e) => panic!("no C compiler: {e}"),
        };
        let probe = if compiler.is_like_msvc() {
            "-?"
        } else {
            "--version"
        };
        if let Err(e) = compiler.to_command().arg(probe).output() {
            assert!(
                cpp,
                "C compiler {} cannot be run: {e}",
                compiler.path().display()
            );
            eprintln!(
                "skipped: C++ compiler {} cannot be run: {e}",
                compiler.path().display()
            );
            return None;
        }
        let mut cmd = compiler.to_command();
        for dir in includes {
            cmd.arg("-I").arg(dir);
        }
        for d in defines {
            cmd.arg(format!("-D{d}"));
        }
        if compiler.is_like_msvc() {
            cmd.args(["-nologo", "-W3", "-WX", "-c"]);
            if cpp {
                cmd.args(["-EHs-c-", "-GR-", "-TP"]);
            }
            cmd.arg(format!("-Fo{}", obj.display()));
        } else {
            cmd.args(["-Wall", "-Werror"]);
            if cpp {
                cmd.args(["-fno-exceptions", "-fno-rtti", "-x", "c++"]);
            }
            cmd.args(["-c", "-o"]).arg(&obj);
        }
        cmd.arg(source);
        run_ok(&mut cmd);
        Some(obj)
    }

    /// One of the upstream `mtest*.c` programs, unmodified, built with
    /// `tests/c/mtest_shim.{h,c}`. The header is included first. The shim
    /// gives a fixed `rand()` seed (`$MTEST_SEED`) and the `mdb_dkey()`
    /// that `mtest6.c` needs.
    pub fn mtest(&self, name: &str, lib: Lib) -> PathBuf {
        let shim_h = test_c_dir().join("mtest_shim.h");
        let include = if Compiler::new(&self.dir, false).is_ok_and(|c| c.is_msvc()) {
            vec![format!("-FI{}", shim_h.display())]
        } else {
            vec!["-include".to_owned(), shim_h.display().to_string()]
        };
        let extra: Vec<&str> = include.iter().map(String::as_str).collect();
        self.program_with(
            name,
            &[
                lib.src().join(format!("{name}.c")),
                test_c_dir().join("mtest_shim.c"),
            ],
            lib,
            &extra,
        )
    }

    /// The interop test bed's C peer (`interop/c`), linked against
    /// `lib`.
    pub fn cpeer(&self, lib: Lib) -> PathBuf {
        let sources: Vec<PathBuf> = [
            "cpeer.c",
            "cpeer_data.c",
            "cpeer_loops.c",
            "cpeer_misc.c",
            "cpeer_pagewalk.c",
            "dataset.c",
        ]
        .iter()
        .map(|f| cpeer_dir().join(f))
        .collect();
        let include = cpeer_dir();
        self.program_with("cpeer", &sources, lib, &["-I", include.to_str().unwrap()])
    }

    /// A fresh scratch directory for the environments of a test. It is
    /// under `$RLMDB_TEST_SCRATCH` if that is set, which CI points at a
    /// file system in memory. Else it is in the directory of this process
    /// under `target/tmp`. It is not for the target of a copy: see
    /// [`disk_scratch`](Self::disk_scratch).
    pub fn scratch(&self, name: &str) -> PathBuf {
        let root = match scratch_root() {
            Some(root) => root.join(self.dir.file_name().unwrap()),
            None => self.dir.join("scratch"),
        };
        fresh_dir(root.join(name))
    }

    /// A fresh directory in the directory of this process under
    /// `target/tmp`, on the disk, whatever `$RLMDB_TEST_SCRATCH` says. It
    /// is for programs that write copies (`mdb_env_copy`, `mdb_copy`) into
    /// the directory that they are given.
    ///
    /// rlmdb and C open the target of a copy with `O_DIRECT` on Linux. A
    /// disk file system honours that: writes must be aligned to its
    /// logical block size (`KNOWN_C_BUGS.md` row 34). tmpfs ignores it.
    pub fn disk_scratch(&self, name: &str) -> PathBuf {
        fresh_dir(self.dir.join("disk").join(name))
    }
}

/// The directory `capi` under `$RLMDB_TEST_SCRATCH`, or `None` if that
/// is not set.
///
/// It holds one directory per test process, as `target/tmp/capi` does.
/// [`builder`] removes those of runs that ended more than a day ago.
fn scratch_root() -> Option<PathBuf> {
    std::env::var_os("RLMDB_TEST_SCRATCH")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join("capi"))
}

/// `dir`, emptied or created.
fn fresh_dir(dir: PathBuf) -> PathBuf {
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `cmd`, panicking (with its output) unless it succeeds.
pub fn run_ok(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    assert!(
        out.status.success(),
        "{cmd:?} failed ({}):\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// The default seed of the `mtest*` programs (see `tests/c/mtest_shim.c`).
pub const MTEST_SEED: u32 = 20261030;

/// Runs `mtest`-style program `prog`, linked against `lib`, in `dir`, with
/// `rand()` seeded with `seed`. The programs use `./testdb`. Returns its
/// output. It must succeed.
pub fn run_mtest_seeded(prog: &str, lib: Lib, dir: &Path, seed: u32) -> Output {
    fs::create_dir_all(dir.join("testdb")).unwrap();
    let exe = builder().mtest(prog, lib);
    run_ok(
        Command::new(exe)
            .current_dir(dir)
            .env("MTEST_SEED", seed.to_string())
            .env("RLMDB_FEATURES", plain_features()),
    )
}

/// The value of `RLMDB_FEATURES` that puts an unmodified C program on the
/// Rust library in plain compatibility mode. It is for the tests that
/// compare byte for byte what the program writes with what C writes.
///
/// The value disables every feature that is on by default
/// (`rlmdb::features`). It is empty while there is none.
pub fn plain_features() -> String {
    let off: Vec<String> = rlmdb::features()
        .iter()
        .filter(|f| f.default == rlmdb::FeatureDefault::On)
        .map(|f| format!("-{}", f.name))
        .collect();
    off.join(",")
}

/// Runs C `mtest`-style program `prog` (C library, default seed) in `dir`
/// and returns the environment path.
pub fn run_mtest(prog: &str, dir: &Path) -> PathBuf {
    run_mtest_seeded(prog, Lib::C, dir, MTEST_SEED);
    dir.join("testdb")
}

/// Writes the fixture environment of `tests/c/fixture.c` into `dir`.
pub fn make_fixture(dir: &Path) {
    make_fixture_with(Lib::C, dir);
}

/// [`make_fixture`] with `fixture.c` linked against `lib`.
pub fn make_fixture_with(lib: Lib, dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let exe = builder().test_program("fixture", lib);
    run_ok(Command::new(exe).arg(dir));
}

/// Copies the environment files of `from` into a new directory `to`.
pub fn copy_env(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    fs::create_dir_all(to).unwrap();
    for name in ["data.mdb", "lock.mdb"] {
        if from.join(name).exists() {
            fs::copy(from.join(name), to.join(name)).unwrap();
        }
    }
}
