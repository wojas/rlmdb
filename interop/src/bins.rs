//! Paths of the C programs that `build.rs` compiles into `$OUT_DIR/bin`.
//!
//! They are plain C executables linked against `liblmdb` built from
//! `../tests/lmdb-c/0.9` with the upstream Makefile's flags, and are run as
//! subprocesses.
//!
//! The second oracle, LMDB 1.0, is built the same way from the vendored 1.0
//! sources in `../tests/lmdb-c/1.0`. That is the pinned `mdb.RE/1.0`
//! commit, see `README.md`. The functions ending in `10` return its
//! programs ([`mdb_stat10`], [`mtest10`], [`cpeer10`] …). Its executables
//! are named after the 0.9 ones with `10` appended, after an underscore
//! when the name ends in a digit (`mdb_stat10`, `mtest10`, `mtest2_10`).
//!
//! One more C program is linked at test time: [`cpeer_capi`], the C peer
//! linked against the *Rust* `librlmdb.a` of `rlmdb-capi`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::{Error, Result};

/// The C peer (`c/cpeer*.c`), implementing the command protocol of `README.md`.
pub fn cpeer() -> &'static Path {
    Path::new(env!("INTEROP_CPEER"))
}

/// `c/layout_dump.c`: prints sizes and offsets of LMDB's internal structs.
pub fn layout_dump() -> &'static Path {
    Path::new(env!("INTEROP_LAYOUT_DUMP"))
}

/// The upstream `mdb_stat` tool.
pub fn mdb_stat() -> &'static Path {
    Path::new(env!("INTEROP_MDB_STAT"))
}

/// The upstream `mdb_dump` tool.
pub fn mdb_dump() -> &'static Path {
    Path::new(env!("INTEROP_MDB_DUMP"))
}

/// The upstream `mdb_load` tool.
pub fn mdb_load() -> &'static Path {
    Path::new(env!("INTEROP_MDB_LOAD"))
}

/// The upstream `mdb_copy` tool.
pub fn mdb_copy() -> &'static Path {
    Path::new(env!("INTEROP_MDB_COPY"))
}

/// The upstream test programs `mtest`, `mtest2` … `mtest5`, by name.
///
/// `mtest6` needs an `MDB_DEBUG` build and is not built, as upstream.
pub fn mtest(name: &str) -> Option<&'static Path> {
    let p = match name {
        "mtest" => env!("INTEROP_MTEST"),
        "mtest2" => env!("INTEROP_MTEST2"),
        "mtest3" => env!("INTEROP_MTEST3"),
        "mtest4" => env!("INTEROP_MTEST4"),
        "mtest5" => env!("INTEROP_MTEST5"),
        _ => return None,
    };
    Some(Path::new(p))
}

/// Names of the upstream test programs that [`mtest`] knows.
pub const MTESTS: &[&str] = &["mtest", "mtest2", "mtest3", "mtest4", "mtest5"];

/// `rlmdb/tests/c/writeops.c` built against LMDB 0.9: the C side of the
/// write-path differential harness (`rlmdb/tests/common/differential.rs`).
pub fn writeops() -> &'static Path {
    Path::new(env!("INTEROP_WRITEOPS"))
}

/// [`writeops`] built against LMDB 1.0. Its optional sixth argument sets
/// the page size of a new environment (`mdb_env_set_pagesize`).
pub fn writeops10() -> &'static Path {
    Path::new(env!("INTEROP_WRITEOPS10"))
}

/// [`writeops10`] against a 1.0 library built with `-DNDEBUG`, as C
/// release builds are. It has no `mdb_assert`s.
///
/// It is for scripts that trip an assertion on a state that C's
/// arithmetic handles, see `interop/build.rs`. Every other test takes the
/// upstream flags of [`writeops10`].
pub fn writeops10_ndebug() -> &'static Path {
    Path::new(env!("INTEROP_WRITEOPS10_NDEBUG"))
}

/// The C peer built against the LMDB 1.0 header and library. Its
/// `check-freelist` decodes the 1.0 layout (`c/cpeer_pagewalk.c` picks the
/// layout from `MDB_VERSION_MAJOR`).
pub fn cpeer10() -> &'static Path {
    Path::new(env!("INTEROP_CPEER10"))
}

/// [`cpeer10`] built against a 1.0 library with `-DNDEBUG`.
///
/// It runs the C 1.0 peer's commands that write with `MDB_WRITEMAP`
/// ([`crate::PeerCmd`]). At their commits, the upstream build fails an
/// assertion once a transaction has loose pages before any page came from
/// the free DB. Release builds go on, correctly. See `KNOWN_C_BUGS.md`
/// row 83.
pub fn cpeer10_ndebug() -> &'static Path {
    Path::new(env!("INTEROP_CPEER10_NDEBUG"))
}

/// `c/layout_dump.c` built against the LMDB 1.0 `mdb.c`.
///
/// It prints the same lines as [`layout_dump`] where the structures agree,
/// plus the values that only 1.0 has: `mp_txnid`, `MDB_ovpage`, the parts
/// of `MDB_LOCK_FORMAT`, and the maximum key size per page size. It
/// creates and removes small environments in a fresh directory under
/// `$TMPDIR`.
pub fn layout_dump10() -> &'static Path {
    Path::new(env!("INTEROP_LAYOUT_DUMP10"))
}

/// The upstream LMDB 1.0 `mdb_stat` tool.
pub fn mdb_stat10() -> &'static Path {
    Path::new(env!("INTEROP_MDB_STAT10"))
}

/// The upstream LMDB 1.0 `mdb_dump` tool.
pub fn mdb_dump10() -> &'static Path {
    Path::new(env!("INTEROP_MDB_DUMP10"))
}

/// The upstream LMDB 1.0 `mdb_load` tool.
pub fn mdb_load10() -> &'static Path {
    Path::new(env!("INTEROP_MDB_LOAD10"))
}

/// The upstream LMDB 1.0 `mdb_copy` tool.
pub fn mdb_copy10() -> &'static Path {
    Path::new(env!("INTEROP_MDB_COPY10"))
}

/// The upstream LMDB 1.0 `mdb_drop` tool. 0.9 has no `mdb_drop`.
pub fn mdb_drop10() -> &'static Path {
    Path::new(env!("INTEROP_MDB_DROP10"))
}

/// The upstream LMDB 1.0 test programs, by their upstream name: `mtest`,
/// `mtest2` … `mtest5`, `mtest_remap`, `mtest_enc`, `mtest_enc3`. See
/// [`MTESTS10`].
///
/// Not built: `mtest6`, which needs `MDB_DEBUG`, and `mtest_enc2` and
/// `mtest_enc4`, which load the libsodium crypto module.
pub fn mtest10(name: &str) -> Option<&'static Path> {
    let p = match name {
        "mtest" => env!("INTEROP_MTEST10"),
        "mtest2" => env!("INTEROP_MTEST2_10"),
        "mtest3" => env!("INTEROP_MTEST3_10"),
        "mtest4" => env!("INTEROP_MTEST4_10"),
        "mtest5" => env!("INTEROP_MTEST5_10"),
        "mtest_remap" => env!("INTEROP_MTEST_REMAP10"),
        "mtest_enc" => env!("INTEROP_MTEST_ENC10"),
        "mtest_enc3" => env!("INTEROP_MTEST_ENC3_10"),
        _ => return None,
    };
    Some(Path::new(p))
}

/// Upstream names of the LMDB 1.0 test programs that [`mtest10`] knows.
pub const MTESTS10: &[&str] = &[
    "mtest",
    "mtest2",
    "mtest3",
    "mtest4",
    "mtest5",
    "mtest_remap",
    "mtest_enc",
    "mtest_enc3",
];

/// The directory holding all of the above.
pub fn bin_dir() -> &'static Path {
    Path::new(env!("INTEROP_BIN_DIR"))
}

/// The C library sources (`tests/lmdb-c/0.9`).
pub fn lmdb_src() -> &'static Path {
    Path::new(env!("INTEROP_LMDB_SRC"))
}

/// The LMDB 1.0 sources the 1.0 programs were built from
/// (`tests/lmdb-c/1.0`, or `$LMDB10_DIR` at build time).
pub fn lmdb10_src() -> &'static Path {
    Path::new(env!("INTEROP_LMDB10_SRC"))
}

/// The system libraries that a C program needs next to the Rust
/// `librlmdb.a`, as `rlmdb-capi/DETAILS.md` lists them. On macOS the
/// compiler driver adds them.
fn rust_native_libs() -> &'static [&'static str] {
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
            "-lpthread",
            "-lc++abi",
            "-lc",
            "-lm",
            "-lutil",
            "-lexecinfo",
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
        &[]
    }
}

/// The file name of `librlmdb`'s static library: `rlmdb.lib` with MSVC,
/// `librlmdb.a` everywhere else (MinGW included).
const STATICLIB: &str = if cfg!(target_env = "msvc") {
    "rlmdb.lib"
} else {
    "librlmdb.a"
};

/// The Rust `librlmdb.a` that cargo built for the `librlmdb` package of
/// `rlmdb-capi`.
///
/// That package is a dev-dependency of this crate, so it is built before
/// the tests. The file is looked for among the outputs of cargo for the
/// running test executable ([`built_file`]).
pub fn rust_staticlib() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    built_file(STATICLIB).ok_or_else(|| {
        Error::new(format!(
            "the Rust librlmdb.a (rlmdb-capi) is not among cargo's outputs for {}: build it \
             with `cargo test -p rlmdb-interop` (librlmdb is a dev-dependency)",
            exe.display()
        ))
    })
}

/// The file `name` that cargo built for the profile of the running test
/// executable. It is looked for in:
///
/// * `target/<profile>`, where cargo copies the outputs of the packages it
///   was asked to build,
/// * `deps` (cargo before 1.100),
/// * `build/<package>/<hash>/out` (cargo 1.100, also for dependencies).
///
/// If there are several, the newest is returned. A target directory may
/// hold the outputs of older builds.
pub fn built_file(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    find_built_file(&exe, name)
}

/// The directory of the outputs of cargo for this build profile
/// (`target/<profile>`), found from the path of the running test
/// executable.
///
/// Cargo before 1.100 puts that executable in `target/<profile>/deps`.
/// The build directory of cargo 1.100 keeps it in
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

/// [`built_file`] for the test executable `exe`.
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

/// Links `cpeer_capi` from the recipe that `build.rs` wrote and the Rust
/// `librlmdb.a`. Returns its path.
///
/// It is written under a temporary name and renamed, so concurrent test
/// processes never run a half-written file.
fn link_cpeer_capi() -> Result<PathBuf> {
    let recipe_path = env!("INTEROP_CPEER_CAPI_LINK");
    let recipe = std::fs::read_to_string(recipe_path)?;
    let (mut out, mut cc, mut args, mut objs) = (None, None, Vec::new(), Vec::new());
    let mut envs = Vec::new();
    for line in recipe.lines() {
        match line.split_once(' ') {
            Some(("out", v)) => out = Some(PathBuf::from(v)),
            Some(("cc", v)) => cc = Some(v.to_owned()),
            Some(("arg", v)) => args.push(v.to_owned()),
            Some(("env", v)) if v.contains('=') => envs.push(v.split_once('=').unwrap_or_default()),
            Some(("obj", v)) => objs.push(v.to_owned()),
            _ => return Err(Error::new(format!("{recipe_path}: bad line {line:?}"))),
        }
    }
    let (Some(out), Some(cc)) = (out, cc) else {
        return Err(Error::new(format!("{recipe_path}: incomplete recipe")));
    };
    let lib = rust_staticlib()?;
    let tmp = out.with_extension(format!("tmp{}", std::process::id()));
    let mut cmd = Command::new(&cc);
    cmd.envs(envs).args(&args).args(&objs).arg(&lib);
    if cfg!(target_env = "msvc") {
        cmd.arg("-nologo")
            .args(rust_native_libs())
            .arg(format!("-Fe{}", tmp.display()));
    } else if cfg!(windows) {
        cmd.args(rust_native_libs()).arg("-o").arg(&tmp);
    } else {
        cmd.arg("-pthread")
            .args(rust_native_libs())
            .arg("-o")
            .arg(&tmp);
    }
    let res = cmd
        .output()
        .map_err(|e| Error::new(format!("running {cc}: {e}")))?;
    if !res.status.success() {
        return Err(Error::new(format!(
            "linking cpeer_capi failed: {cmd:?}\n{}{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        )));
    }
    std::fs::rename(&tmp, &out)?;
    Ok(out)
}

/// The C peer linked against the Rust `librlmdb.a` of `rlmdb-capi`
/// ([`crate::Peer::COnRust`]).
///
/// It is the same C program as [`cpeer`], compiled against the same
/// LMDB 0.9 `lmdb.h` and rlmdb's `rlmdb.h`, with the library swapped.
///
/// It is linked once per test process, at the first call, so it always
/// uses the `librlmdb.a` that the tests were built with.
pub fn cpeer_capi() -> Result<&'static Path> {
    static PATH: OnceLock<std::result::Result<PathBuf, String>> = OnceLock::new();
    match PATH.get_or_init(|| link_cpeer_capi().map_err(|e| e.message().to_owned())) {
        Ok(p) => Ok(p),
        Err(e) => Err(Error::new(e.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::find_built_file;
    use std::path::Path;

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    /// Both layouts of the outputs of cargo: `deps` (before 1.100) and
    /// `build/<package>/<hash>/out` (1.100). The test has a file of a
    /// dependency that only the second layout keeps in the directory of
    /// its unit.
    #[test]
    fn built_files_in_both_layouts() {
        let scratch = crate::testenv::temp_root().unwrap();
        let root = scratch.path();
        let profile = root.join("debug");

        let old_exe = profile.join("deps/layout-0123");
        touch(&old_exe);
        touch(&profile.join("deps/librlmdb.a"));
        touch(&profile.join("rpeer"));
        assert_eq!(
            find_built_file(&old_exe, "librlmdb.a"),
            Some(profile.join("deps/librlmdb.a"))
        );
        assert_eq!(
            find_built_file(&old_exe, "rpeer"),
            Some(profile.join("rpeer"))
        );
        assert_eq!(find_built_file(&old_exe, "missing"), None);

        let new_exe = profile.join("build/rlmdb-interop/0123/out/layout-0123");
        touch(&new_exe);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let lib = profile.join("build/librlmdb/4567/out/librlmdb.a");
        touch(&lib);
        // The newest of the two copies.
        assert_eq!(find_built_file(&new_exe, "librlmdb.a"), Some(lib));
        assert_eq!(
            find_built_file(&new_exe, "rpeer"),
            Some(profile.join("rpeer"))
        );
        // Not under a profile directory of either layout.
        assert_eq!(find_built_file(&root.join("x/y"), "rpeer"), None);
    }
}
