//! `scripts/install-libs.sh` and the ways in which DETAILS.md says to use
//! what it installs. Unix only: the script runs under MSYS2 on Windows,
//! which is untested here.
//!
//! The script installs the libraries that cargo built for the tests into a
//! `DESTDIR`. Then:
//!
//! * The layout is the documented one, and `rlmdb.pc` says
//!   `-I${includedir}/rlmdb` and `-lrlmdb`. On macOS the install name of
//!   each library is its installed path.
//! * `tests/c/capi_whoami.c` is compiled with the installed headers, whose
//!   `lmdb.h` is that of LMDB 1.0, and once with the `lmdb.h` of LMDB 0.9
//!   in front of them. Linked with `-lrlmdb`, it runs on the installed
//!   `librlmdb`: the version is that of rlmdb, and new environments are
//!   0.9.
//! * The same program linked against a shared C LMDB 0.9 runs on C. Its
//!   SONAME is `liblmdb.so.0`, as distributions ship it. It runs on the
//!   0.9 stub of rlmdb when `LD_LIBRARY_PATH` (macOS: `DYLD_LIBRARY_PATH`)
//!   names the directory of the stub, or when `LD_PRELOAD` names the stub.
//! * Linked against a shared C LMDB 1.0 (SONAME `liblmdb.so`), it runs on
//!   the 1.0 stub, which creates LMDB 1.0 environments.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use common::*;

/// The prefix the libraries are installed under (inside the `DESTDIR`).
const PREFIX: &str = "/opt/rlmdb-test";

/// The variable of the dynamic linker's search path.
fn library_path_var() -> &'static str {
    if cfg!(target_os = "macos") {
        "DYLD_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    }
}

/// The file name of a shared library `lib<name>` here.
fn dylib(name: &str) -> String {
    shared_lib_name(name)
}

/// The install script, run with `DESTDIR` `stage` and `PREFIX` `prefix`
/// on the libraries in `from`.
fn install_command(stage: &Path, from: &Path, prefix: &str) -> Command {
    let script = crate_dir().join("../scripts/install-libs.sh");
    let mut cmd = Command::new("sh");
    cmd.arg(script)
        .arg("--from")
        .arg(from)
        .arg("--target")
        .arg(target_triple())
        .env("DESTDIR", stage)
        .env("PREFIX", prefix)
        .env_remove("LIBDIR")
        .env_remove("INCLUDEDIR")
        .env_remove("RLMDB_LMDB10_SONAME");
    cmd
}

/// Runs the install script with `DESTDIR` `stage` on the libraries in
/// `from` and returns `stage` + `prefix`.
fn install_under(stage: &Path, from: &Path, prefix: &str) -> PathBuf {
    let out = run_ok(&mut install_command(stage, from, prefix));
    eprintln!("{}", String::from_utf8_lossy(&out.stdout));
    stage.join(prefix.trim_start_matches('/'))
}

/// [`install_under`] with [`PREFIX`].
fn install(stage: &Path, from: &Path) -> PathBuf {
    install_under(stage, from, PREFIX)
}

/// A directory with the three libraries that cargo built.
///
/// It is the directory that cargo built them in, if that is one directory
/// (before cargo 1.100, `target/<profile>/deps`). Otherwise cargo kept the
/// outputs of each package apart (`build/<package>/<hash>/out` of cargo
/// 1.100), and it is a scratch directory with copies of them.
fn built_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let artifacts = [Artifact::Rlmdb, Artifact::Lmdb09, Artifact::Lmdb10];
        let dirs: Vec<PathBuf> = artifacts
            .iter()
            .map(|&a| artifact_cdylib(a).parent().unwrap().to_path_buf())
            .collect();
        if dirs.iter().all(|d| *d == dirs[0]) {
            return dirs[0].clone();
        }
        let gathered = builder().scratch("built-libraries");
        for (artifact, dir) in artifacts.iter().zip(&dirs) {
            // "librlmdb.a", "librlmdb.so", "rlmdb.dll", "rlmdb.dll.lib", ...
            let name = artifact.lib_name();
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let file = entry.file_name().to_string_lossy().into_owned();
                let base = file.strip_prefix("lib").unwrap_or(&file);
                if base.split('.').next() == Some(name) && entry.path().is_file() {
                    fs::copy(entry.path(), gathered.join(&file)).unwrap();
                }
            }
        }
        gathered
    })
    .clone()
}

/// Compiles `capi_whoami.c` into `exe`, with the `lmdb.h` of the first of
/// `includes` that has one. It is linked with `-L lib_dir -l<lib>`. That
/// is a shared library without an rpath: the tests say where it is at run
/// time.
fn whoami(exe: &Path, includes: &[&Path], lib_dir: &Path, lib: &str) {
    let dir = exe.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let mut c = Compiler::new(dir, false).unwrap();
    for include in includes {
        c.include(include);
    }
    c.output(exe)
        .args([test_c_dir().join("capi_whoami.c")])
        .args([
            OsArg::from("-L"),
            OsArg::from(lib_dir),
            OsArg::from(format!("-l{lib}")),
        ])
        .args(sanitizer_link_args());
    run_ok(c.command());
}

type OsArg = std::ffi::OsString;

/// A shared build of the C library `lib` (`Lib::C` or `Lib::C10`), named
/// as a system would install it, in a directory of its own. Returns that
/// directory.
///
/// * On ELF systems it is `liblmdb.so.0` (0.9) or `liblmdb.so` (1.0) with
///   that SONAME, and a `liblmdb.so` link for the linker.
/// * On macOS it is `liblmdb.dylib` with its path as the install name.
fn c_shared(lib: Lib) -> PathBuf {
    let dir = builder().dir.join(format!("{}-shared-named", lib.name()));
    fs::create_dir_all(&dir).unwrap();
    let src = lib.src();
    let mut sources = vec![src.join("mdb.c"), src.join("midl.c")];
    if lib.is_v10() {
        sources.push(src.join("module.c"));
    }
    let mut c = Compiler::new(&dir, false).unwrap();
    c.include(&src).args(&sources).pthread();
    if cfg!(target_os = "macos") {
        let file = dir.join("liblmdb.dylib");
        c.args(["-dynamiclib"])
            .args([format!("-Wl,-install_name,{}", file.display())])
            .output(&file);
    } else {
        let soname = if lib.is_v10() {
            "liblmdb.so"
        } else {
            "liblmdb.so.0"
        };
        c.args(["-shared", "-fPIC"])
            .args([format!("-Wl,-soname,{soname}")])
            .output(&dir.join(soname));
        if lib.is_v10() {
            c.args(dl_libs());
        } else {
            let link = dir.join("liblmdb.so");
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink(soname, &link).unwrap();
        }
    }
    run_ok(c.command());
    dir
}

/// Runs `exe` in a fresh environment directory with the variables `envs`
/// and returns its first line and the format of the environment it made.
fn run(exe: &Path, name: &str, envs: &[(&str, &Path)]) -> (String, Option<rlmdb::Format>) {
    let env_dir = builder().scratch(name).join("env");
    let mut cmd = Command::new(exe);
    cmd.arg(&env_dir)
        .env_remove(rlmdb::DEFAULT_FORMAT_ENV)
        .env_remove("LD_PRELOAD")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = run_ok(&mut cmd);
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    let format = rlmdb::sniff_format(&env_dir, rlmdb::EnvironmentFlags::empty()).unwrap();
    eprintln!("{name}: {line} ({format:?})");
    (line, format)
}

#[test]
fn installed_libraries_and_the_stubs_standing_in_for_c() {
    let b = builder();
    let base = b.scratch("install");
    let from = built_dir();
    let root = install(&base.join("stage"), &from);
    let (lib, inc) = (root.join("lib"), root.join("include/rlmdb"));
    let (v09, v10) = (lib.join("rlmdb/lmdb-0.9"), lib.join("rlmdb/lmdb-1.0"));

    // The layout.
    let mut expected = vec![
        lib.join("librlmdb.a"),
        lib.join(dylib("rlmdb")),
        lib.join("pkgconfig/rlmdb.pc"),
        inc.join("lmdb.h"),
        inc.join("rlmdb.h"),
        v09.join("liblmdb.a"),
        v09.join(dylib("lmdb")),
        v10.join("liblmdb.a"),
        v10.join(dylib("lmdb")),
    ];
    if !cfg!(target_os = "macos") {
        expected.push(v09.join("liblmdb.so.0"));
        assert_eq!(
            fs::read_link(v09.join("liblmdb.so")).unwrap(),
            Path::new("liblmdb.so.0")
        );
    }
    for f in &expected {
        assert!(f.is_file(), "{} not installed", f.display());
    }
    for h in ["lmdb.h", "rlmdb.h"] {
        assert_eq!(
            fs::read(inc.join(h)).unwrap(),
            fs::read(crate_dir().join("include").join(h)).unwrap(),
            "{h}"
        );
    }
    let pc = fs::read_to_string(lib.join("pkgconfig/rlmdb.pc")).unwrap();
    for line in [
        &format!("prefix={PREFIX}"),
        "libdir=${prefix}/lib",
        "includedir=${prefix}/include",
        "Cflags: -I${includedir}/rlmdb",
        "Libs: -L${libdir} -lrlmdb",
    ] {
        assert!(
            pc.lines().any(|l| l == line),
            "{line:?} not in rlmdb.pc:\n{pc}"
        );
    }
    if cfg!(target_os = "macos") {
        for (file, id) in [
            (
                lib.join("librlmdb.dylib"),
                format!("{PREFIX}/lib/librlmdb.dylib"),
            ),
            (
                v09.join("liblmdb.dylib"),
                format!("{PREFIX}/lib/rlmdb/lmdb-0.9/liblmdb.dylib"),
            ),
            (
                v10.join("liblmdb.dylib"),
                format!("{PREFIX}/lib/rlmdb/lmdb-1.0/liblmdb.dylib"),
            ),
        ] {
            let out = run_ok(Command::new("otool").arg("-D").arg(&file));
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(text.lines().nth(1), Some(id.as_str()), "{text}");
        }
    }

    // A program built with the installed headers and -lrlmdb, and one
    // written for LMDB 0.9 (its lmdb.h first). librlmdb reports the
    // version of rlmdb and its line, and makes LMDB 0.9 environments.
    let path = library_path_var();
    let exe_dir = b.dir.join("install-programs");
    let rlmdb_line = format!(
        "{} {}",
        env!("CARGO_PKG_VERSION"),
        rlmdb_capi::version::mdb_version_string(rlmdb_capi::Profile::Rlmdb)
    );
    let lmdb09_h = c_src();
    for (name, includes) in [
        ("rlmdb", vec![inc.as_path()]),
        ("rlmdb-09", vec![lmdb09_h.as_path(), inc.as_path()]),
    ] {
        let exe = exe_dir.join(format!("whoami-{name}"));
        whoami(&exe, &includes, &lib, "rlmdb");
        let (line, format) = run(&exe, &format!("install-{name}"), &[(path, &lib)]);
        assert_eq!(line, rlmdb_line);
        assert_eq!(format, Some(rlmdb::Format::V09));
    }

    // A program built against C LMDB 0.9, on C and on the 0.9 stub.
    let c09 = c_shared(Lib::C);
    let exe09 = exe_dir.join("whoami-c09");
    whoami(&exe09, &[&c_src()], &c09, "lmdb");
    let (line, format) = run(&exe09, "install-c09", &[(path, &c09)]);
    assert!(line.starts_with("0.9.37 LMDB 0.9.37"), "{line}");
    assert_eq!(format, Some(rlmdb::Format::V09));
    let (line, format) = run(&exe09, "install-c09-on-stub", &[(path, &v09)]);
    assert!(line.starts_with("0.9.85 LMDB 0.9.85: (rlmdb "), "{line}");
    assert_eq!(format, Some(rlmdb::Format::V09));
    if !cfg!(target_os = "macos") {
        let stub = v09.join("liblmdb.so.0");
        let (line, _) = run(
            &exe09,
            "install-c09-preload",
            &[(path, &c09), ("LD_PRELOAD", &stub)],
        );
        assert!(line.starts_with("0.9.85 LMDB 0.9.85: (rlmdb "), "{line}");
    }

    // A program built against C LMDB 1.0, on C and on the 1.0 stub.
    let c10 = c_shared(Lib::C10);
    let exe10 = exe_dir.join("whoami-c10");
    whoami(&exe10, &[&c10_src()], &c10, "lmdb");
    let (line, format) = run(&exe10, "install-c10", &[(path, &c10)]);
    assert!(line.starts_with("1.0.3 LMDB 1.0.3"), "{line}");
    assert_eq!(format, Some(rlmdb::Format::V10));
    let (line, format) = run(&exe10, "install-c10-on-stub", &[(path, &v10)]);
    assert!(line.starts_with("1.0.85 LMDB 1.0.85: (rlmdb "), "{line}");
    assert_eq!(format, Some(rlmdb::Format::V10));
}

/// A long prefix. The installed path must fit where the linker left the
/// `@rpath` install name. macOS links with `-headerpad_max_install_names`.
/// Without it `install_name_tool` fails with "larger updated load commands
/// do not fit". Elsewhere the prefix is just a long path.
#[test]
fn a_long_prefix_fits_the_install_name() {
    let b = builder();
    let base = b.scratch("install-long");
    let prefix = format!(
        "/opt/{}/rlmdb-test",
        (0..12)
            .map(|i| format!("a-directory-name-of-some-length-{i:02}"))
            .collect::<Vec<_>>()
            .join("/")
    );
    assert!(prefix.len() > 400, "{}", prefix.len());
    let root = install_under(&base.join("stage"), &built_dir(), &prefix);
    let lib = root.join("lib");
    for f in [
        lib.join(dylib("rlmdb")),
        lib.join("rlmdb/lmdb-0.9").join(dylib("lmdb")),
        lib.join("rlmdb/lmdb-1.0").join(dylib("lmdb")),
        lib.join("pkgconfig/rlmdb.pc"),
    ] {
        assert!(f.is_file(), "{} not installed", f.display());
    }
    if cfg!(target_os = "macos") {
        let out = run_ok(
            Command::new("otool")
                .arg("-D")
                .arg(lib.join("librlmdb.dylib")),
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            text.lines().nth(1),
            Some(format!("{prefix}/lib/librlmdb.dylib").as_str()),
            "{text}"
        );
    }
}

/// `--from` a directory where only `librlmdb` was built. The script
/// refuses before it installs anything, and names what is missing.
#[test]
fn an_incomplete_from_directory_installs_nothing() {
    let b = builder();
    let base = b.scratch("install-incomplete");
    let from = base.join("only-rlmdb");
    fs::create_dir_all(&from).unwrap();
    for name in ["librlmdb.a", &dylib("rlmdb")] {
        fs::copy(built_dir().join(name), from.join(name)).unwrap();
    }
    let stage = base.join("stage");
    let out = install_command(&stage, &from, PREFIX).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    let missing = err
        .lines()
        .find(|l| l.contains("not built in"))
        .unwrap_or_else(|| panic!("{err}"));
    let missing = missing.rsplit_once(':').unwrap().1;
    assert!(missing.contains("liblmdb09"), "{err}");
    assert!(missing.contains("liblmdb10"), "{err}");
    assert!(
        !missing.contains("librlmdb"),
        "only the missing ones: {err}"
    );
    assert!(
        !stage.exists(),
        "nothing may be installed: {}",
        stage.display()
    );
}
