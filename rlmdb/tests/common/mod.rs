//! Shared helpers for the integration tests: building the C LMDB library and
//! tools, generating databases with them, parsing their output, and checking
//! a Rust view of a database against an expected list of pairs.
//!
//! # How the C library is built
//!
//! The C sources are copied from `tests/lmdb-c/0.9` into a private build
//! directory under `CARGO_TARGET_TMPDIR`, so the source tree stays clean.
//! They are built there once for all test binaries. The build runs under a
//! file lock, and an atomic rename publishes the result.
//!
//! They are built as the upstream `Makefile` builds them, which is not
//! vendored: with its `CFLAGS` (`C_FLAGS`), `liblmdb.a` from `mdb.o` and
//! `midl.o`, and one executable per program linked against it.
//!
//! On Windows the same happens with MinGW's `gcc` and `ar`. For the MSVC
//! toolchain it happens with MSVC's `cl` and `lib`, which the `cc` crate
//! finds. See [`toolchain`].
//!
//! If the build fails, C-dependent tests print a message and return early.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::OnceLock;

use rlmdb::{Dbi, Environment, RoTxn, Transaction};

pub mod dataset;

/// A key/data pair as owned bytes.
pub type Pair = (Vec<u8>, Vec<u8>);

// ---------------------------------------------------------------------------
// Scratch directories
// ---------------------------------------------------------------------------

/// The variable that names a directory for the environments of the tests
/// where no disk is needed.
///
/// CI points it at a file system in memory (tmpfs, a RAM disk). There the
/// synced commits of the tests and of C do not wait for a disk. Unset, the
/// environments go to the temporary directory of the system.
pub const SCRATCH_VAR: &str = "RLMDB_TEST_SCRATCH";

/// Where [`tempdir`] makes directories: `$RLMDB_TEST_SCRATCH`, which is
/// created if missing, else the temporary directory of the system.
pub fn scratch_root() -> PathBuf {
    match std::env::var_os(SCRATCH_VAR) {
        Some(dir) if !dir.is_empty() => {
            let dir = PathBuf::from(dir);
            fs::create_dir_all(&dir)
                .unwrap_or_else(|e| panic!("${SCRATCH_VAR} {}: {e}", dir.display()));
            dir
        }
        _ => std::env::temp_dir(),
    }
}

/// A new directory for the environments of a test, in [`scratch_root`]. It
/// is removed when dropped.
///
/// It is for everything that does not need a disk, which is everything but
/// the targets of copies ([`disk_tempdir`]).
///
/// What the tests check is the same on a file system in memory: file
/// contents, sizes, sparse files, locks, `mmap`, errors injected into
/// writes and syncs, killed processes. A disk would differ in durability
/// across a power loss, which no test can see.
pub fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(scratch_root()).expect("scratch directory")
}

/// For a test of the full scope only. This is `interop::scope`, which this
/// crate cannot use.
///
/// Returns `true` when `$RLMDB_TEST_SCOPE` is `platform`, after a SKIPPED
/// note naming `what` on the real stderr. The test then returns. That is
/// the platform suite of the CI of macOS, Windows and Linux arm64. Returns
/// `false` otherwise.
pub fn full_scope_only(what: &str) -> bool {
    if std::env::var_os("RLMDB_TEST_SCOPE").is_some_and(|v| v == "platform") {
        let _ = writeln!(
            std::io::stderr().lock(),
            "SKIPPED {what}: full scope only ($RLMDB_TEST_SCOPE=platform)"
        );
        return true;
    }
    false
}

/// A new directory under `target/tmp` (`CARGO_TARGET_TMPDIR`, on the disk
/// of the build), whatever `$RLMDB_TEST_SCRATCH` says. It is for the
/// target of a copy (`copy_to_path`, `mdb_copy`).
///
/// rlmdb and C open the target with `O_DIRECT` on Linux
/// (`os::set_nocache`, `MDB_O_COPY`).
///
/// * A disk file system honours it: writes must be aligned to its logical
///   block size. C 1.0 misses that below 4 KiB pages (`KNOWN_C_BUGS.md`
///   row 34).
/// * tmpfs ignores it and takes any write, aligned or not.
///
/// Only the target goes there. The source is read through the map.
pub fn disk_tempdir() -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&base).expect("CARGO_TARGET_TMPDIR");
    tempfile::tempdir_in(base).expect("disk scratch directory")
}

/// The built C library and programs.
pub struct CTools {
    pub dir: PathBuf,
}

/// Returns the C tools, building them on first use. Returns `None`, after
/// printing why, if they cannot be built.
pub fn c_tools() -> Option<&'static CTools> {
    static TOOLS: OnceLock<Option<CTools>> = OnceLock::new();
    TOOLS
        .get_or_init(|| match build_c_tools() {
            Ok(dir) => {
                eprintln!(
                    "C LMDB tools in {} (OS page size {})",
                    dir.display(),
                    os_page_size()
                );
                Some(CTools { dir })
            }
            Err(e) => {
                eprintln!("NOTE: skipping C compatibility checks: cannot build C LMDB: {e}");
                None
            }
        })
        .as_ref()
}

/// `let c = require_c!();` returns from the test if the C tools are missing.
#[macro_export]
macro_rules! require_c {
    () => {
        match common::c_tools() {
            Some(t) => t,
            None => {
                eprintln!("skipped: C LMDB tools unavailable");
                return;
            }
        }
    };
}

pub fn os_page_size() -> usize {
    if cfg!(windows) {
        // GetSystemInfo's dwPageSize on x86-64 Windows.
        return 4096;
    }
    let out = Command::new("getconf").arg("PAGESIZE").output();
    out.ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(4096)
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x100_0000_01b3);
    }
}

fn run_ok(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{cmd:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// The upstream `Makefile`'s `CFLAGS`, `$(THREADS) $(OPT) $(W)`, used for
/// every C file built here.
const C_FLAGS: &[&str] = &[
    // mdb.c uses no pthreads on Windows. And MinGW would then need its
    // libwinpthread DLL at run time.
    #[cfg(not(windows))]
    "-pthread",
    "-O2",
    "-g",
    "-W",
    "-Wall",
    "-Wno-unused-parameter",
    "-Wbad-function-cast",
    "-Wuninitialized",
    // Android: `ANDROID`, as the build systems of Android define it. C 0.9
    // tests it to build without robust mutexes, which bionic does not have
    // (mdb.c line 297).
    #[cfg(target_os = "android")]
    "-DANDROID",
];

/// The upstream programs built against `liblmdb.a`: the `PROGS` of the
/// `Makefile`. `mtest6` needs a shim and is built separately.
const C_PROGRAMS: &[&str] = &[
    "mdb_stat", "mdb_dump", "mdb_load", "mdb_copy", "mtest", "mtest2", "mtest3", "mtest4", "mtest5",
];

fn build_c_tools() -> Result<PathBuf, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("../tests/lmdb-c/0.9");
    let helpers = manifest.join("tests/c");
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in [&src, &helpers] {
        for e in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let p = e.map_err(|e| e.to_string())?.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.ends_with(".c") || name.ends_with(".h") {
                files.push(p);
            }
        }
    }
    files.sort();
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for t in C_FLAGS.iter().chain(C_PROGRAMS) {
        fnv(&mut h, t.as_bytes());
    }
    // The toolchain too. The MSVC and MinGW builds of one Windows checkout
    // share `CARGO_TARGET_TMPDIR`, and their C runtimes differ.
    fnv(&mut h, std::env::consts::ARCH.as_bytes());
    fnv(&mut h, std::env::consts::OS.as_bytes());
    fnv(
        &mut h,
        if cfg!(target_env = "msvc") {
            b"msvc"
        } else {
            b""
        },
    );
    for f in &files {
        fnv(&mut h, f.file_name().unwrap().to_string_lossy().as_bytes());
        fnv(&mut h, &fs::read(f).map_err(|e| e.to_string())?);
    }
    // The Windows shims are used from their directory, not copied. A
    // `unistd.h` next to the sources would hide that of the system.
    if cfg!(windows) {
        for f in ["posix_compat.h", "msvc/unistd.h"] {
            fnv(
                &mut h,
                &fs::read(compat_dir().join(f)).map_err(|e| format!("{f}: {e}"))?,
            );
        }
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    build_shared(&base, &format!("clmdb-{h:016x}"), |tmp| {
        compile_c_tools(tmp, &files)
    })
}

/// Builds the C library and programs from `files` (copied first) in `tmp`.
fn compile_c_tools(tmp: &Path, files: &[PathBuf]) -> Result<(), String> {
    for f in files {
        fs::copy(f, tmp.join(f.file_name().unwrap())).map_err(|e| e.to_string())?;
    }
    // mtest6 calls mdb_dkey(), which liblmdb only defines with MDB_DEBUG.
    fs::write(
        tmp.join("dkey_shim.h"),
        "#include \"lmdb.h\"\nchar *mdb_dkey(MDB_val *key, char *buf);\n",
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        tmp.join("dkey_shim.c"),
        "#include <stdio.h>\n#include \"lmdb.h\"\n\
         char *mdb_dkey(MDB_val *key, char *buf) {\n\
           char *p = buf; unsigned char *c = key->mv_data; size_t i;\n\
           buf[0] = 0; for (i = 0; i < key->mv_size && i < 511; i++) p += sprintf(p, \"%02x\", c[i]);\n\
           return buf; }\n",
    )
    .map_err(|e| e.to_string())?;
    let t = toolchain::Toolchain::new(tmp)?;
    for obj in ["mdb", "midl"] {
        run_ok(&mut t.compile(&format!("{obj}.c")))?;
    }
    run_ok(&mut t.archive(&["mdb", "midl"]))?;
    for prog in C_PROGRAMS {
        run_ok(&mut t.program(prog, &[&format!("{prog}.c")], &[]))?;
    }
    run_ok(&mut t.program(
        "mtest6",
        &["mtest6.c", "dkey_shim.c"],
        &[toolchain::Opt::ForceInclude("dkey_shim.h")],
    ))?;
    for helper in ["holder", "cursorops", "writeops"] {
        run_ok(&mut t.program(
            helper,
            &[&format!("{helper}.c")],
            &[toolchain::Opt::Include("."), toolchain::Opt::TestProgram],
        ))?;
    }
    Ok(())
}

/// Returns `<base>/<name>`, filled by `build` once for all test processes.
///
/// A directory with `.ok` is complete and reused as is.
///
/// Otherwise the build runs under an advisory lock on
/// `<base>/<name>.lock`. Other processes wait for it and then reuse its
/// result. The build runs in `<name>.tmp<pid>`, gets its `.ok` and is
/// renamed into place.
///
/// A directory without `.ok` is what a killed build or a partially
/// restored CI cache left behind. It is removed first, because `rename`
/// cannot replace a non-empty directory.
fn build_shared(
    base: &Path,
    name: &str,
    build: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let dir = base.join(name);
    if dir.join(".ok").exists() {
        return Ok(dir);
    }
    fs::create_dir_all(base).map_err(|e| format!("{}: {e}", base.display()))?;
    let lock_path = base.join(format!("{name}.lock"));
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    lock_exclusive(&lock).map_err(|e| format!("locking {}: {e}", lock_path.display()))?;
    if dir.join(".ok").exists() {
        // Another process built it while we waited.
        return Ok(dir);
    }
    if dir.symlink_metadata().is_ok() {
        fs::remove_dir_all(&dir)
            .or_else(|_| fs::remove_file(&dir))
            .map_err(|e| format!("removing stale {}: {e}", dir.display()))?;
    }
    let tmp = base.join(format!("{name}.tmp{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    build(&tmp)?;
    fs::write(tmp.join(".ok"), b"ok").map_err(|e| e.to_string())?;
    if let Err(e) = fs::rename(&tmp, &dir) {
        let _ = fs::remove_dir_all(&tmp);
        // Only possible where `lock_exclusive` does not lock. A concurrent
        // build may have won.
        if !dir.join(".ok").exists() {
            return Err(format!(
                "renaming {} to {}: {e}",
                tmp.display(),
                dir.display()
            ));
        }
    }
    // Returning drops `lock`, which closes the file and releases the lock.
    Ok(dir)
}

/// Takes an exclusive advisory lock on `file`, waiting for other holders.
/// It is released when the file is closed.
#[cfg(all(unix, not(target_os = "solaris")))]
fn lock_exclusive(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    loop {
        // SAFETY: `flock` takes a descriptor, which `file` keeps open for
        // the duration of the call. It accesses no memory of ours.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Elsewhere the build is not locked, and concurrent builds race for the
/// rename. That is Windows, and Solaris, which has no `flock`.
/// `File::lock` (Rust 1.89) replaces this once the MSRV allows.
#[cfg(not(all(unix, not(target_os = "solaris"))))]
fn lock_exclusive(_file: &fs::File) -> std::io::Result<()> {
    Ok(())
}

/// How the C sources are compiled. Every command runs in the build
/// directory.
///
/// * With a GCC-style driver and `ar`. The driver is `$CC`, else `cc`, and
///   MinGW's `gcc` on Windows.
/// * With MSVC's `cl` and `lib` for the MSVC toolchain.
pub mod toolchain {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// An extra option of one program.
    pub enum Opt<'a> {
        /// An include directory (`-I`).
        Include(&'a str),
        /// A header included before the source (`-include`, `/FI`).
        ForceInclude(&'a str),
        /// One of our test programs, not an upstream one. On Windows it
        /// gets `tests/compat` on its include path and, with MinGW, C99
        /// `printf` (`%zu`). Upstream programs keep the `printf` of the C
        /// runtime, as on any Windows system.
        TestProgram,
    }

    /// The static C library's file name.
    pub const LIB_FILE: &str = if cfg!(target_env = "msvc") {
        "lmdb.lib"
    } else {
        "liblmdb.a"
    };

    /// The compilers of this build.
    pub struct Toolchain {
        dir: PathBuf,
        #[cfg(target_env = "msvc")]
        cl: cc::Tool,
        #[cfg(target_env = "msvc")]
        lib: cc::Tool,
    }

    #[cfg(not(target_env = "msvc"))]
    impl Toolchain {
        /// The tools for building in `dir`.
        pub fn new(dir: &Path) -> Result<Toolchain, String> {
            Ok(Toolchain {
                dir: dir.to_path_buf(),
            })
        }

        fn cc(&self) -> Command {
            let default = if cfg!(windows) { "gcc" } else { "cc" };
            let mut cmd = Command::new(std::env::var("CC").unwrap_or_else(|_| default.to_owned()));
            cmd.current_dir(&self.dir).args(super::C_FLAGS);
            cmd
        }

        /// `cc -c <src>`.
        pub fn compile(&self, src: &str) -> Command {
            let mut cmd = self.cc();
            cmd.args(["-c", src]);
            cmd
        }

        /// `$AR rs liblmdb.a <objs>.o` (`ar` without `$AR`).
        pub fn archive(&self, objs: &[&str]) -> Command {
            let ar = std::env::var("AR").unwrap_or_else(|_| "ar".to_owned());
            let mut cmd = Command::new(ar);
            cmd.current_dir(&self.dir).args(["rs", LIB_FILE]);
            cmd.args(objs.iter().map(|o| format!("{o}.o")));
            cmd
        }

        /// Program `name` from `sources`, linked against this build's
        /// library.
        pub fn program(&self, name: &str, sources: &[&str], opts: &[Opt<'_>]) -> Command {
            self.program_with_lib(name, sources, opts, LIB_FILE)
        }

        /// Program `name` from `sources`, linked against `lib`.
        pub fn program_with_lib(
            &self,
            name: &str,
            sources: &[&str],
            opts: &[Opt<'_>],
            lib: &str,
        ) -> Command {
            let mut cmd = self.cc();
            for o in opts {
                match o {
                    Opt::Include(d) => cmd.arg(format!("-I{d}")),
                    Opt::ForceInclude(h) => cmd.args(["-include", h]),
                    // MinGW's printf is msvcrt's unless this asks for the
                    // C99 one.
                    Opt::TestProgram if cfg!(windows) => cmd
                        .arg(format!("-I{}", super::compat_dir().display()))
                        .arg("-D__USE_MINGW_ANSI_STDIO=1"),
                    Opt::TestProgram => &mut cmd,
                };
            }
            cmd.arg("-o").arg(name).args(sources).arg(lib);
            cmd
        }
    }

    #[cfg(target_env = "msvc")]
    impl Toolchain {
        /// The tools for building in `dir`: `cl.exe` and `lib.exe` of the
        /// installed Visual Studio, as the `cc` crate finds them.
        pub fn new(dir: &Path) -> Result<Toolchain, String> {
            let target = "x86_64-pc-windows-msvc";
            let find = |tool: &str| {
                cc::windows_registry::find_tool(target, tool)
                    .ok_or_else(|| format!("{tool} not found (Visual Studio C++ tools)"))
            };
            Ok(Toolchain {
                dir: dir.to_path_buf(),
                cl: find("cl.exe")?,
                lib: find("lib.exe")?,
            })
        }

        fn cl(&self) -> Command {
            let mut cmd = self.cl.to_command();
            cmd.current_dir(&self.dir)
                .args(["-nologo", "-O2", "-Z7", "-W3"])
                // The upstream tools include <unistd.h> for getopt.
                .arg(format!("-I{}", super::compat_dir().join("msvc").display()));
            cmd
        }

        /// `cl -c <src>`.
        pub fn compile(&self, src: &str) -> Command {
            let mut cmd = self.cl();
            cmd.args(["-c", src]);
            cmd
        }

        /// `lib -out:lmdb.lib <objs>.obj`.
        pub fn archive(&self, objs: &[&str]) -> Command {
            let mut cmd = self.lib.to_command();
            cmd.current_dir(&self.dir)
                .args(["-nologo", &format!("-out:{LIB_FILE}")]);
            cmd.args(objs.iter().map(|o| format!("{o}.obj")));
            cmd
        }

        /// Program `name` from `sources`, linked against this build's
        /// library.
        pub fn program(&self, name: &str, sources: &[&str], opts: &[Opt<'_>]) -> Command {
            self.program_with_lib(name, sources, opts, LIB_FILE)
        }

        /// Program `name` from `sources`, linked against `lib` and
        /// `advapi32.lib`. C LMDB uses the latter for the security
        /// descriptor of the mutexes.
        pub fn program_with_lib(
            &self,
            name: &str,
            sources: &[&str],
            opts: &[Opt<'_>],
            lib: &str,
        ) -> Command {
            let mut cmd = self.cl();
            for o in opts {
                match o {
                    Opt::Include(d) => cmd.arg(format!("-I{d}")),
                    Opt::ForceInclude(h) => cmd.arg(format!("-FI{h}")),
                    Opt::TestProgram => cmd.arg(format!("-I{}", super::compat_dir().display())),
                };
            }
            // The objects go to the build directory under the names of the
            // sources, which differ.
            cmd.arg(format!("-Fe{name}.exe"))
                .args(sources)
                .arg(lib)
                .arg("advapi32.lib");
            cmd
        }
    }
}

/// `tests/compat`: the shims that let the C test programs build on Windows
/// (`posix_compat.h`; `msvc/unistd.h` for MSVC).
pub fn compat_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/compat")
}

/// Builds the interop C peer (`interop/c/cpeer*.c`, see
/// `interop/README.md`) against the C library of `tools`, once per version
/// of its sources. It is built here rather than through the `interop`
/// crate, so that these tests do not depend on that crate building.
fn build_cpeer(tools: &CTools) -> Result<PathBuf, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("../interop/c");
    let names = [
        "cpeer.h",
        "cpeer.c",
        "cpeer_data.c",
        "cpeer_loops.c",
        "cpeer_misc.c",
        "cpeer_pagewalk.c",
        "dataset.c",
    ];
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    fnv(&mut h, tools.dir.to_string_lossy().as_bytes());
    for n in names {
        fnv(&mut h, n.as_bytes());
        fnv(
            &mut h,
            &fs::read(src.join(n)).map_err(|e| format!("{n}: {e}"))?,
        );
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let sources: Vec<String> = names
        .iter()
        .filter(|n| n.ends_with(".c"))
        .map(|n| src.join(n).to_string_lossy().into_owned())
        .collect();
    let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
    let include = tools.dir.to_string_lossy().into_owned();
    let lib = tools
        .dir
        .join(toolchain::LIB_FILE)
        .to_string_lossy()
        .into_owned();
    let dir = build_shared(&base, &format!("cpeer-{h:016x}"), |tmp| {
        let t = toolchain::Toolchain::new(tmp)?;
        run_ok(&mut t.program_with_lib(
            "cpeer",
            &sources,
            &[
                toolchain::Opt::Include(&include),
                toolchain::Opt::TestProgram,
            ],
            &lib,
        ))
    })?;
    Ok(dir.join("cpeer"))
}

/// `pwrite` of all of `buf` at `offset` of `file`, as another process
/// writing the file would. `file` must be open for reading too.
///
/// * On Unix this is `FileExt::write_all_at`.
/// * On Windows it is `seek_write` until done.
/// * On OpenBSD maps and files go out of step. So the dirty pages of the
///   maps are written out first and the written range is invalidated
///   after, as an LMDB process does after its writes. Without that a map
///   of the file keeps its stale copy, or writes it back over the write.
pub fn write_all_at(file: &fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    rlmdb::flush_file_maps(file)?;
    write_all_at_raw(file, buf, offset)?;
    rlmdb::invalidate_file(file, offset, buf.len())
}

fn write_all_at_raw(file: &fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            match std::os::windows::fs::FileExt::seek_write(
                file,
                &buf[done..],
                offset + done as u64,
            )? {
                0 => return Err(std::io::ErrorKind::WriteZero.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

/// Output of a `cpeer` command: exit code, stdout, stderr.
#[derive(Debug)]
pub struct PeerOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl PeerOutput {
    /// The value of `key=` on the first line that has it.
    pub fn field(&self, key: &str) -> Option<String> {
        let prefix = format!("{key}=");
        self.stdout
            .split_whitespace()
            .find_map(|t| t.strip_prefix(&prefix).map(str::to_owned))
    }
}

impl CTools {
    pub fn bin(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// The interop C peer, built on first use.
    pub fn cpeer(&self) -> PathBuf {
        static CPEER: OnceLock<Result<PathBuf, String>> = OnceLock::new();
        match CPEER.get_or_init(|| build_cpeer(self)) {
            Ok(p) => p.clone(),
            Err(e) => panic!("cannot build cpeer: {e}"),
        }
    }

    /// Runs `cpeer <args>` and returns its output whatever the exit code.
    pub fn peer(&self, args: &[&str]) -> PeerOutput {
        let out = Command::new(self.cpeer())
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("cpeer: {e}"));
        PeerOutput {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Runs `cpeer <args>` and panics unless it exits 0.
    pub fn peer_ok(&self, args: &[&str]) -> PeerOutput {
        let out = self.peer(args);
        assert_eq!(
            out.code, 0,
            "cpeer {args:?} failed:\n{}\n{}",
            out.stdout, out.stderr
        );
        out
    }

    /// Runs a C program and returns its output, panicking on failure.
    pub fn run(&self, prog: &str, args: &[&str], cwd: Option<&Path>) -> Output {
        let mut cmd = Command::new(self.bin(prog));
        cmd.args(args);
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        let out = cmd.output().unwrap_or_else(|e| panic!("{prog}: {e}"));
        assert!(
            out.status.success(),
            "{prog} {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// Runs `mtestN` in `dir` and returns the environment path. It always
    /// uses `./testdb`.
    pub fn mtest(&self, prog: &str, dir: &Path) -> PathBuf {
        let env = dir.join("testdb");
        fs::create_dir_all(&env).unwrap();
        self.run(prog, &[], Some(dir));
        env
    }

    /// `mdb_dump [-s name] path`, parsed into its key/data pairs.
    pub fn dump(&self, env: &Path, sub: Option<&str>) -> Vec<Pair> {
        let path = env.to_str().unwrap();
        let out = match sub {
            Some(s) => self.run("mdb_dump", &["-s", s, path], None),
            None => self.run("mdb_dump", &[path], None),
        };
        parse_dump(&String::from_utf8(out.stdout).unwrap())
    }

    /// `mdb_stat <args> path` as text.
    ///
    /// With `-r`, `mdb_stat` exits with status 1 whenever it printed a
    /// reader, because it returns the positive result of `fputs` as its
    /// error code. So the exit status is only checked without `-r`.
    pub fn stat_text(&self, env: &Path, args: &[&str]) -> String {
        let mut a: Vec<&str> = args.to_vec();
        a.push(env.to_str().unwrap());
        if !args.iter().any(|x| x.starts_with("-r")) {
            return String::from_utf8(self.run("mdb_stat", &a, None).stdout).unwrap();
        }
        let out = Command::new(self.bin("mdb_stat"))
            .args(&a)
            .output()
            .unwrap();
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Loads `pairs` into database `name` of the environment at `env` with
    /// `mdb_load`. `None` is the main DB. `flags` are header keywords such
    /// as `"dupsort"`, `"integerkey"`.
    pub fn load(&self, env: &Path, name: Option<&str>, flags: &[&str], pairs: &[Pair]) {
        fs::create_dir_all(env).unwrap();
        // mdb_load (mdb_load.c line 402) resets `flags` before using the
        // first section's header, so a first section's dupsort/integerkey/…
        // would be lost. Lead with an empty section for the main DB.
        let mut input = String::new();
        if !flags.is_empty() {
            assert!(name.is_some(), "flags need a named DB (mdb_load quirk)");
            input.push_str("VERSION=3\nformat=bytevalue\ntype=btree\nmapsize=268435456\n");
            input.push_str("maxreaders=126\nHEADER=END\nDATA=END\n");
        }
        input.push_str("VERSION=3\nformat=bytevalue\n");
        if let Some(n) = name {
            input.push_str(&format!("database={n}\n"));
        }
        input.push_str("type=btree\nmapsize=268435456\nmaxreaders=126\n");
        for f in flags {
            input.push_str(&format!("{f}=1\n"));
        }
        input.push_str("HEADER=END\n");
        for (k, v) in pairs {
            input.push(' ');
            input.push_str(&hex(k));
            input.push_str("\n ");
            input.push_str(&hex(v));
            input.push('\n');
        }
        input.push_str("DATA=END\n");
        let file = env.with_extension(format!("load{}", rand_suffix()));
        fs::write(&file, input).unwrap();
        self.run(
            "mdb_load",
            &["-f", file.to_str().unwrap(), env.to_str().unwrap()],
            None,
        );
        let _ = fs::remove_file(file);
    }

    /// Starts the `holder` helper on `env`; see `tests/c/holder.c`.
    pub fn holder(&self, env: &Path, args: &[&str]) -> Holder {
        let mut cmd = Command::new(self.bin("holder"));
        cmd.args(args).arg(env);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn holder");
        let stdin = child.stdin.take();
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
        assert!(line.starts_with("READY"), "holder said {line:?}");
        let mut pid = 0;
        let mut txnid = None;
        for part in line.split_whitespace() {
            if let Some(p) = part.strip_prefix("pid=") {
                pid = p.parse().unwrap();
            }
            if let Some(t) = part.strip_prefix("txnid=") {
                txnid = t.parse().ok();
            }
        }
        Holder {
            child,
            stdin,
            stdout,
            pid,
            txnid,
        }
    }
}

/// A running `holder` process.
pub struct Holder {
    pub child: Child,
    stdin: Option<ChildStdin>,
    stdout: std::io::BufReader<ChildStdout>,
    pub pid: i32,
    pub txnid: Option<u64>,
}

impl Holder {
    /// Asks the holder to reset and renew its read txn. Returns the new
    /// id.
    pub fn renew(&mut self) -> u64 {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(b"renew\n").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut self.stdout, &mut line).unwrap();
        line.trim().strip_prefix("TXN ").unwrap().parse().unwrap()
    }

    /// Lets the holder close its environment cleanly and waits for it.
    pub fn quit(mut self) {
        if let Some(mut s) = self.stdin.take() {
            let _ = s.write_all(b"quit\n");
        }
        let status = self.child.wait().unwrap();
        assert!(status.success());
    }

    /// Kills the holder without letting it clean up (SIGKILL).
    pub fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{}-{n}", std::process::id())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// Parses `mdb_dump` bytevalue output (one database).
pub fn parse_dump(text: &str) -> Vec<Pair> {
    let mut lines = text.lines().skip_while(|l| *l != "HEADER=END").skip(1);
    let mut pairs = Vec::new();
    while let Some(k) = lines.next() {
        if k == "DATA=END" {
            break;
        }
        let v = lines.next().expect("data line");
        pairs.push((unhex(k.trim_start()), unhex(v.trim_start())));
    }
    pairs
}

/// The statistics `mdb_stat -e -a` prints.
#[derive(Debug, Default)]
pub struct StatOutput {
    /// "Environment Info" lines, by label.
    pub env: BTreeMap<String, String>,
    /// Per database ("Main DB" or the name): label -> number.
    pub dbs: BTreeMap<String, BTreeMap<String, u64>>,
    /// "Free pages" with `-f`.
    pub free_pages: Option<u64>,
}

pub fn parse_stat(text: &str) -> StatOutput {
    let mut out = StatOutput::default();
    let mut section = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("Status of ") {
            section = name.to_owned();
            out.dbs.entry(section.clone()).or_default();
            continue;
        }
        if line == "Environment Info" || line == "Freelist Status" {
            section = line.to_owned();
            continue;
        }
        let Some((label, value)) = line.trim().split_once(": ") else {
            continue;
        };
        match section.as_str() {
            "Environment Info" => {
                out.env.insert(label.to_owned(), value.to_owned());
            }
            "Freelist Status" => {
                if label == "Free pages" {
                    out.free_pages = value.parse().ok();
                } else if let Ok(v) = value.parse() {
                    out.dbs
                        .entry("(free)".to_owned())
                        .or_default()
                        .insert(label.to_owned(), v);
                }
            }
            "" => {}
            db => {
                if let Ok(v) = value.parse() {
                    out.dbs.get_mut(db).unwrap().insert(label.to_owned(), v);
                }
            }
        }
    }
    out
}

/// Compares a Rust `Stat` with one block of `mdb_stat` output.
pub fn assert_stat_matches(name: &str, rust: &rlmdb::Stat, c: &BTreeMap<String, u64>) {
    assert_eq!(u64::from(rust.depth), c["Tree depth"], "{name}: depth");
    assert_eq!(
        rust.branch_pages as u64, c["Branch pages"],
        "{name}: branch pages"
    );
    assert_eq!(
        rust.leaf_pages as u64, c["Leaf pages"],
        "{name}: leaf pages"
    );
    assert_eq!(
        rust.overflow_pages as u64, c["Overflow pages"],
        "{name}: overflow pages"
    );
    assert_eq!(rust.entries as u64, c["Entries"], "{name}: entries");
}

// ---------------------------------------------------------------------------
// Rust-side walkers and checks
// ---------------------------------------------------------------------------

pub fn walk_forward(txn: &RoTxn<'_>, db: Dbi) -> Vec<Pair> {
    let mut c = txn.cursor(db).unwrap();
    let mut out = Vec::new();
    while let Some((k, v)) = c.next().unwrap() {
        out.push((k.to_vec(), v.to_vec()));
    }
    // Further NEXT stays at the end.
    assert!(c.next().unwrap().is_none());
    out
}

pub fn walk_backward(txn: &RoTxn<'_>, db: Dbi) -> Vec<Pair> {
    let mut c = txn.cursor(db).unwrap();
    let mut out = Vec::new();
    while let Some((k, v)) = c.prev().unwrap() {
        out.push((k.to_vec(), v.to_vec()));
    }
    out.reverse();
    out
}

/// Groups sorted pairs by key: key -> its data items in order.
pub fn group(pairs: &[Pair]) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut out: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    for (k, v) in pairs {
        match out.last_mut() {
            Some((lk, vs)) if lk == k => vs.push(v.clone()),
            _ => out.push((k.clone(), vec![v.clone()])),
        }
    }
    out
}

/// Checks every read path of `db` against `expected` (all pairs in database
/// order): forward and backward walks, `get` of every key, `SET`,
/// `SET_KEY`, `SET_RANGE`, `NEXT_NODUP`/`PREV_NODUP`, and for `DUP_SORT`
/// databases the dup walks, `count`, `GET_BOTH`, `GET_BOTH_RANGE`,
/// `FIRST_DUP`/`LAST_DUP`.
pub fn verify_db(env: &Environment, db: Dbi, expected: &[Pair]) {
    let txn = env.begin_ro_txn().unwrap();
    let dupsort = txn
        .db_flags(db)
        .unwrap()
        .contains(rlmdb::DatabaseFlags::DUP_SORT);
    assert_eq!(walk_forward(&txn, db), expected, "forward walk");
    assert_eq!(walk_backward(&txn, db), expected, "backward walk");
    let stat = txn.stat(db).unwrap();
    assert_eq!(stat.entries, expected.len(), "entries");

    let groups = group(expected);
    let mut c = txn.cursor(db).unwrap();
    for (i, (k, vs)) in groups.iter().enumerate() {
        assert_eq!(txn.get(db, k).unwrap(), Some(&vs[0][..]), "get {}", hex(k));
        let (sk, sv) = c.set(k).unwrap().expect("set");
        assert_eq!((sk, sv), (&k[..], &vs[0][..]));
        let (sk, _) = c.set_key(k).unwrap().expect("set_key");
        assert_eq!(sk, &k[..]);
        let (rk, _) = c.set_range(k).unwrap().expect("set_range exact");
        assert_eq!(rk, &k[..]);
        if dupsort {
            assert_eq!(c.count().unwrap(), vs.len() as u64, "count {}", hex(k));
            // Walk the duplicates both ways.
            let first = c.first_dup().unwrap().unwrap();
            assert_eq!(first.1, &vs[0][..]);
            let mut seen = vec![first.1.to_vec()];
            while let Some((dk, dv)) = c.next_dup().unwrap() {
                assert_eq!(dk, &k[..]);
                seen.push(dv.to_vec());
            }
            assert_eq!(&seen, vs, "next_dup walk of {}", hex(k));
            let last = c.last_dup().unwrap().unwrap();
            assert_eq!(last.1, &vs[vs.len() - 1][..]);
            let mut seen = vec![last.1.to_vec()];
            while let Some((_, dv)) = c.prev_dup().unwrap() {
                seen.push(dv.to_vec());
            }
            seen.reverse();
            assert_eq!(&seen, vs, "prev_dup walk of {}", hex(k));
            for v in vs {
                let (bk, bv) = c.get_both(k, v).unwrap().expect("get_both");
                assert_eq!((bk, bv), (&k[..], &v[..]));
                let (_, rv) = c.get_both_range(k, v).unwrap().expect("get_both_range");
                assert_eq!(rv, &v[..]);
            }
        }
        // NEXT_NODUP from this key lands on the next key.
        c.set(k).unwrap().unwrap();
        let next = c.next_nodup().unwrap();
        match groups.get(i + 1) {
            Some((nk, nvs)) => assert_eq!(next, Some((&nk[..], &nvs[0][..]))),
            None => assert_eq!(next, None),
        }
        // PREV_NODUP from this key lands on the last item of the previous key.
        c.set(k).unwrap().unwrap();
        let prev = c.prev_nodup().unwrap();
        match i.checked_sub(1).map(|j| &groups[j]) {
            Some((pk, pvs)) => assert_eq!(prev, Some((&pk[..], &pvs[pvs.len() - 1][..]))),
            None => assert_eq!(prev, None),
        }
    }
    // Absent keys: get misses, SET misses, SET_RANGE finds the successor.
    // Not for INTEGER_KEY: a longer probe is not a valid integer key, and
    // C compares only the first bytes of the probe.
    if txn
        .db_flags(db)
        .unwrap()
        .contains(rlmdb::DatabaseFlags::INTEGER_KEY)
    {
        return;
    }
    let mut c = txn.cursor(db).unwrap();
    for (i, (k, _)) in groups.iter().enumerate() {
        let mut probe = k.clone();
        probe.push(0);
        if groups.iter().any(|(g, _)| *g == probe) {
            continue;
        }
        assert_eq!(txn.get(db, &probe).unwrap(), None);
        assert_eq!(c.set(&probe).unwrap(), None);
        let succ = c.set_range(&probe).unwrap().map(|(k, _)| k.to_vec());
        // With the default byte order the successor of k+"\0" is the next key.
        if !txn
            .db_flags(db)
            .unwrap()
            .contains(rlmdb::DatabaseFlags::REVERSE_KEY)
        {
            assert_eq!(
                succ,
                groups.get(i + 1).map(|g| g.0.clone()),
                "set_range {}",
                hex(&probe)
            );
        }
    }
}

/// Opens `path` (an environment directory) read-only from Rust.
pub fn open_ro(path: &Path, max_dbs: u32) -> Environment {
    Environment::builder()
        .max_dbs(max_dbs)
        .flags(rlmdb::EnvironmentFlags::READ_ONLY)
        .open(path)
        .unwrap()
}

/// Opens `path` read-write (with a lock file) from Rust.
pub fn open_rw(path: &Path, max_dbs: u32) -> Environment {
    Environment::builder().max_dbs(max_dbs).open(path).unwrap()
}

// ---------------------------------------------------------------------------
// Differential cursor testing against C's mdb_cursor_get
// ---------------------------------------------------------------------------

/// A small deterministic PRNG (xorshift64*).
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A probe close to `k`. With `integer` set, only probes for which C's
/// integer comparators are deterministic: same length, or (`grow`) two
/// bytes longer. Shorter or odd-length probes make C read bytes before or
/// after the caller's buffer.
fn probe_near(rng: &mut Rng, k: &[u8]) -> Vec<u8> {
    probe(rng, k, None)
}

fn probe(rng: &mut Rng, k: &[u8], integer: Option<bool>) -> Vec<u8> {
    let mut p = k.to_vec();
    if let Some(grow) = integer {
        if grow && rng.below(3) == 0 {
            p.extend_from_slice(&[0, 0]);
        } else if let Some(last) = p.last_mut() {
            *last = last.wrapping_add(if rng.below(2) == 0 { 1 } else { 255 });
        }
        return p;
    }
    match rng.below(4) {
        0 => p.push(0),
        1 if !p.is_empty() => {
            let i = p.len() - 1;
            p[i] = p[i].wrapping_add(1);
        }
        2 if !p.is_empty() => {
            let i = p.len() - 1;
            p[i] = p[i].wrapping_sub(1);
        }
        _ => {
            p.truncate(p.len().saturating_sub(1).max(1));
        }
    }
    p
}

/// Random cursor operations over the keys and data of `pairs`, in the
/// `cursorops` syntax.
pub fn gen_ops(
    rng: &mut Rng,
    pairs: &[Pair],
    n: usize,
    flags: rlmdb::DatabaseFlags,
) -> Vec<String> {
    use rlmdb::DatabaseFlags as F;
    let dupfixed = flags.contains(F::DUP_FIXED);
    let ikey = flags.contains(F::INTEGER_KEY).then_some(true);
    let idup = flags.contains(F::INTEGER_DUP).then_some(false);
    const MOVES: &[&str] = &[
        "first",
        "last",
        "next",
        "next",
        "next",
        "prev",
        "prev",
        "next_dup",
        "prev_dup",
        "next_nodup",
        "prev_nodup",
        "first_dup",
        "last_dup",
        "get_current",
        "count",
    ];
    const MULTI: &[&str] = &["get_multiple", "next_multiple", "prev_multiple"];
    let mut ops = Vec::with_capacity(n);
    for _ in 0..n {
        let pick = rng.below(20);
        let op = if pairs.is_empty() || pick < 9 {
            if dupfixed && rng.below(3) == 0 {
                MULTI[rng.below(MULTI.len())].to_owned()
            } else {
                MOVES[rng.below(MOVES.len())].to_owned()
            }
        } else {
            let (k, v) = &pairs[rng.below(pairs.len())];
            // Keep command lines short: huge values are not useful probes.
            let v = &v[..v.len().min(64)];
            let key = if rng.below(4) == 0 {
                probe(rng, k, ikey)
            } else {
                k.clone()
            };
            match rng.below(5) {
                0 => format!("set:{}", hex(&key)),
                1 => format!("set_key:{}", hex(&key)),
                2 => format!("set_range:{}", hex(&key)),
                3 => {
                    let d = if rng.below(3) == 0 {
                        probe(rng, v, idup)
                    } else {
                        v.to_vec()
                    };
                    format!("get_both:{}:{}", hex(&key), hex(&d))
                }
                _ => {
                    let d = if rng.below(2) == 0 {
                        probe(rng, v, idup)
                    } else {
                        v.to_vec()
                    };
                    format!("get_both_range:{}:{}", hex(&key), hex(&d))
                }
            }
        };
        ops.push(op);
    }
    ops
}

fn rc_of<T>(r: &rlmdb::Result<Option<T>>) -> i32 {
    match r {
        Ok(Some(_)) => 0,
        Ok(None) => rlmdb::consts::MDB_NOTFOUND,
        Err(e) => e.to_err_code(),
    }
}

/// Runs C's `cursorops` on database `name` of the environment at
/// `env_path`, with `ops` on its standard input. `None` is the main DB.
///
/// A script on the command line can exceed its limit: `ARG_MAX`, which is
/// 256 KiB on FreeBSD, or 32767 characters on Windows.
///
/// A thread writes the script while the output is read, so neither pipe
/// fills up. A C process that dies early only cuts the script short.
pub fn c_cursorops(c: &CTools, env_path: &Path, name: Option<&str>, ops: &[String]) -> Output {
    let mut child = Command::new(c.bin("cursorops"))
        .arg(env_path)
        .arg(name.unwrap_or("-"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let script: String = ops.iter().map(|op| format!("{op}\n")).collect();
    let writer = std::thread::spawn(move || {
        // An error is a C process that exited (a broken pipe): its output
        // says how far it got.
        let _ = stdin.write_all(script.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    out
}

/// Runs `ops` on a fresh Rust cursor, printing the same lines as
/// `cursorops`.
pub fn rust_cursorops(txn: &RoTxn<'_>, db: Dbi, ops: &[String]) -> Vec<String> {
    let mut c = txn.cursor(db).unwrap();
    let mut out = Vec::new();
    for spec in ops {
        let mut parts = spec.split(':');
        let name = parts.next().unwrap();
        let key = parts.next().map(unhex);
        let data = parts.next().map(unhex);
        let first = if name == "count" {
            let r = c.count();
            match r {
                Ok(n) => format!("count rc=0 n={n}"),
                Err(e) => format!("count rc={} n=0", e.to_err_code()),
            }
        } else {
            let op = match name {
                "first" => rlmdb::CursorOp::First,
                "first_dup" => rlmdb::CursorOp::FirstDup,
                "get_both" => rlmdb::CursorOp::GetBoth,
                "get_both_range" => rlmdb::CursorOp::GetBothRange,
                "get_current" => rlmdb::CursorOp::GetCurrent,
                "get_multiple" => rlmdb::CursorOp::GetMultiple,
                "last" => rlmdb::CursorOp::Last,
                "last_dup" => rlmdb::CursorOp::LastDup,
                "next" => rlmdb::CursorOp::Next,
                "next_dup" => rlmdb::CursorOp::NextDup,
                "next_multiple" => rlmdb::CursorOp::NextMultiple,
                "next_nodup" => rlmdb::CursorOp::NextNoDup,
                "prev" => rlmdb::CursorOp::Prev,
                "prev_dup" => rlmdb::CursorOp::PrevDup,
                "prev_nodup" => rlmdb::CursorOp::PrevNoDup,
                "set" => rlmdb::CursorOp::Set,
                "set_key" => rlmdb::CursorOp::SetKey,
                "set_range" => rlmdb::CursorOp::SetRange,
                "prev_multiple" => rlmdb::CursorOp::PrevMultiple,
                other => panic!("bad op {other}"),
            };
            // C passes an empty (not NULL) key for ops without a key input.
            let key = key.or(Some(Vec::new()));
            let r = c.get(key.as_deref(), data.as_deref(), op);
            match &r {
                Ok(Some((_, d))) => format!("{name} rc=0 d={}", hex(d)),
                _ => format!("{name} rc={} d=-", rc_of(&r)),
            }
        };
        let cur = c.get_current();
        let second = match &cur {
            Ok(Some((k, d))) => format!("cur rc=0 k={} d={}", hex(k), hex(d)),
            _ => format!("cur rc={} k=- d=-", rc_of(&cur)),
        };
        out.push(format!("{first} | {second}"));
    }
    out
}

/// Whether this is `KNOWN_C_BUGS.md` row 28 in a read transaction. `ops`
/// ends with a forward move where one of these happened:
///
/// * C reported `MDB_NOTFOUND` without moving while Rust found an item.
/// * C left the key after a recent `prev_multiple` while Rust stayed on
///   it.
///
/// `c` and `r` are the lines of C and Rust for the previous op and for
/// this one.
fn stale_sub_eof(ops: &[String], c: (&str, &str), r: (&str, &str)) -> bool {
    let name = ops.last().map_or("", |o| o.split(':').next().unwrap_or(""));
    if !matches!(name, "next" | "next_dup" | "next_multiple") {
        return false;
    }
    let recent = ops.iter().rev().skip(1).take(8);
    let had_prev_multiple = recent
        .take_while(|o| !o.contains(':') && *o != "first_dup" && *o != "first")
        .any(|o| o == "prev_multiple");
    let key = |l: &str| {
        l.split("| cur rc=0 k=")
            .nth(1)
            .and_then(|k| k.split(' ').next())
            .map(str::to_owned)
    };
    let cur = |l: &str| l.split_once(" | ").map(|x| x.1.to_owned());
    let c_stopped = c.1.starts_with(&format!("{name} rc=-30798 ")) && cur(c.0) == cur(c.1);
    let r_found = r.1.starts_with(&format!("{name} rc=0 "));
    (c_stopped && r_found) || (had_prev_multiple && key(r.0).is_some() && key(r.0) == key(r.1))
}

/// Whether this is `KNOWN_C_BUGS.md` row 59: `op` moves into the
/// duplicates of a node whose sub-cursor a failed exact search reset.
///
/// * `prev`, the line of the op before, has the `EINVAL` of
///   `MDB_GET_CURRENT` for its position.
/// * C starts from the record that its sub-cursor last had. That is the
///   record of another key, or garbage.
/// * The line `rl` of Rust is on the first duplicate of that key itself
///   for `next` and `next_dup`, on a run of them from the first for
///   `next_multiple`, and on its last for `prev` and `prev_dup`.
///
/// `pairs` are the items of the database in order.
pub fn stale_dup_record(op: &str, prev: &str, rl: &str, pairs: &[Pair]) -> bool {
    if !prev.ends_with("| cur rc=22 k=- d=-") {
        return false;
    }
    let Some((r_op, r_cur)) = rl.split_once(" | ") else {
        return false;
    };
    let Some(key) = r_cur
        .strip_prefix("cur rc=0 k=")
        .and_then(|k| k.split(' ').next())
    else {
        return false;
    };
    let dups: Vec<String> = pairs
        .iter()
        .filter(|(k, _)| hex(k) == key)
        .map(|(_, d)| hex(d))
        .collect();
    let (Some(first), Some(last)) = (dups.first(), dups.last()) else {
        return false;
    };
    match op {
        "next" | "next_dup" => r_op == format!("{op} rc=0 d={first}"),
        "prev" | "prev_dup" => r_op == format!("{op} rc=0 d={last}"),
        "next_multiple" => r_op
            .strip_prefix("next_multiple rc=0 d=")
            .is_some_and(|d| d.starts_with(first.as_str()) && dups.concat().starts_with(d)),
        _ => false,
    }
}

/// The key (hex) of the position a cursor-op line reports, if it is on an
/// item.
fn cur_key(line: &str) -> Option<&str> {
    line.split("| cur rc=0 k=")
        .nth(1)
        .and_then(|k| k.split(' ').next())
}

/// Runs the same random cursor operations through C and Rust and asserts
/// identical results and positions.
pub fn differential(
    c: &CTools,
    env_path: &Path,
    env: &Environment,
    name: Option<&str>,
    pairs: &[Pair],
    seed: u64,
    rounds: usize,
) {
    let txn = env.begin_ro_txn().unwrap();
    let db = txn.open_db(name).unwrap();
    let flags = txn.db_flags(db).unwrap();
    let mut rng = Rng(seed | 1);
    let mut compared = 0;
    let mut c_crashes = 0;
    let mut c_bugs = 0;
    for _ in 0..rounds {
        let ops = gen_ops(&mut rng, pairs, 60, flags);
        let out = c_cursorops(c, env_path, name, &ops);
        let c_lines: Vec<String> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        let r_lines = rust_cursorops(&txn, db, &ops);
        if !out.status.success() {
            // C asserted (or crashed) on some op. Compare what it printed.
            // This is seen now and then, because the data of mtest3 is
            // seeded from the clock: `Assertion 'root > 1' failed in
            // mdb_page_search()`. It is the uninitialised sub-cursor of C
            // (KNOWN_C_BUGS.md row 6) after a failed MDB_SET followed by a
            // duplicate move.
            let i = c_lines.len();
            eprintln!(
                "NOTE: C cursorops died at op {i} {:?}: {}",
                ops.get(i),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            c_crashes += 1;
        } else {
            assert_eq!(c_lines.len(), r_lines.len());
        }
        // KNOWN_C_BUGS.md row 59: the key whose duplicates C may be
        // walking with the record of another key. It is set by a move into
        // them after a failed exact search that gave the same item in C
        // and Rust, because both records end, or start, with the same
        // value. It is cleared once both cursors agree on another
        // position.
        let mut stale_key: Option<&str> = None;
        for (i, (cl, rl)) in c_lines.iter().zip(&r_lines).enumerate() {
            if cl == rl {
                if i > 0
                    && c_lines[i - 1] == r_lines[i - 1]
                    && stale_dup_record(&ops[i], &r_lines[i - 1], rl, pairs)
                {
                    stale_key = cur_key(rl);
                } else if stale_key.is_some() && cur_key(rl) != stale_key {
                    stale_key = None;
                }
            } else if stale_key.is_some() && (cur_key(cl) == stale_key || cur_key(rl) == stale_key)
            {
                eprintln!(
                    "NOTE: known C bug, row 59 (stale duplicates record, a later op) at op {i}: C {cl}, Rust {rl}"
                );
                c_bugs += 1;
                break;
            }
            // KNOWN_C_BUGS.md: past the end of a page, after a failed SET,
            // C's mdb_cursor_next reads NODEPTR(mp, ki) unchecked. A stale
            // pointer slot can make it "succeed" with garbage while it
            // stays past the end. That shows as a successful move followed
            // by a failing GET_CURRENT. Rust moves to the next item
            // instead, so the cursors diverge from here on. Stop comparing
            // this round.
            if cl != rl
                && cl.starts_with("next")
                && cl.contains(" rc=0 d=")
                && cl.contains("| cur rc=-30798")
            {
                eprintln!(
                    "NOTE: known C bug (unchecked NODEPTR in mdb_cursor_next) at op {i}: {cl}"
                );
                c_bugs += 1;
                break;
            }
            // KNOWN_C_BUGS.md row 6: the uninitialised sub-cursor of a
            // malloc'ed C cursor. The cursor of a read transaction cannot
            // fail with MDB_BAD_DBI. C does when it steps a sub-cursor
            // that it never set up and finds garbage in its database
            // fields. This was seen on Windows, whose heap hands out used
            // memory where that of Unix gives zeros. Stop comparing.
            if cl != rl && cl.contains(" rc=-30780 ") {
                eprintln!("NOTE: known C bug, row 6 (uninitialised sub-cursor) at op {i}: {cl}");
                c_bugs += 1;
                break;
            }
            // KNOWN_C_BUGS.md row 28. A C_EOF makes the next forward move
            // of C skip the other duplicates of the key. Rust moves to the
            // next one. The C_EOF was left by MDB_LAST & co., on a
            // sub-cursor that MDB_PREV_MULTIPLE then moved back a page, or
            // by a failed MDB_NEXT_NODUP, on a key with more duplicates.
            // Stop comparing.
            if cl != rl
                && i > 0
                && stale_sub_eof(&ops[..=i], (&c_lines[i - 1], cl), (&r_lines[i - 1], rl))
            {
                eprintln!("NOTE: known C bug, row 28 (stale C_EOF) at op {i}: C {cl}, Rust {rl}");
                c_bugs += 1;
                break;
            }
            // KNOWN_C_BUGS.md row 59: a move into the duplicates of the
            // node that a failed exact search left the cursor on. C walks
            // the record that its sub-cursor last had, Rust that of the
            // key itself. Stop comparing.
            if cl != rl
                && i > 0
                && c_lines[i - 1] == r_lines[i - 1]
                && stale_dup_record(&ops[i], &r_lines[i - 1], rl, pairs)
            {
                eprintln!("NOTE: known C bug, row 59 (stale duplicates record) at op {i}: C {cl}, Rust {rl}");
                c_bugs += 1;
                break;
            }
            if cl != rl {
                // KNOWN_C_BUGS.md row 27: on a key with a single item that the
                // cursor reached from a key with duplicates, C's
                // MDB_GET_MULTIPLE returns the other key's duplicates.
                let (c_op, c_cur) = cl.split_once(" | ").unwrap();
                let (r_op, r_cur) = rl.split_once(" | ").unwrap();
                if c_op.starts_with("get_multiple rc=0 d=")
                    && r_op == "get_multiple rc=0 d="
                    && c_cur == r_cur
                {
                    eprintln!("NOTE: known C bug, row 27 (stale GET_MULTIPLE) at op {i}");
                    compared += 1;
                    continue;
                }
            }
            if cl != rl {
                // C leaves `data` untouched in a few successful cases
                // (MDB_GET_MULTIPLE on a single item). Only rc and the
                // position must agree then.
                let (c_op, c_cur) = cl.split_once(" | ").unwrap();
                let (r_op, r_cur) = rl.split_once(" | ").unwrap();
                let untouched =
                    c_op.ends_with("rc=0 d=-") && r_op.starts_with(c_op.trim_end_matches('-'));
                // KNOWN_C_BUGS.md row 5. C's mdb_cursor_count reads an
                // unchecked node when the cursor is past the end. That is
                // a cursor with no current item, after a failed
                // MDB_SET/MDB_GET_BOTH. It usually reports 1, but with the
                // uninitialised sub-cursor of row 6 it can also say
                // EINVAL. Any C result is undefined there, so only Rust's
                // MDB_NOTFOUND and the positions are checked.
                let count_past_end = c_op.starts_with("count rc=")
                    && r_op == "count rc=-30798 n=0"
                    && c_cur.starts_with("cur rc=-30798");
                assert!(
                    (untouched || count_past_end) && c_cur == r_cur,
                    "op {i} {:?} differs\n  C:    {cl}\n  Rust: {rl}\n  ops so far: {:?}",
                    ops[i],
                    &ops[..=i]
                );
            }
            compared += 1;
        }
    }
    eprintln!(
        "differential: {compared} cursor ops identical to C \
         ({c_crashes} C aborts, {c_bugs} rounds cut short by known C bugs)"
    );
}
