//! Running peers: one-shot commands ([`PeerCmd`]) and long-running processes
//! ([`PeerProcess`]).

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{bins, Error, Format, Result, TestEnv};

/// One implementation of the peer command protocol (see `README.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Peer {
    /// `cpeer`: C, linked against `liblmdb` built from `tests/lmdb-c/0.9`.
    /// That is LMDB 0.9, and it opens 0.9 environments only.
    C,
    /// `rpeer`: Rust, built on the `rlmdb` crate (`src/bin/rpeer`). It
    /// opens both formats.
    Rust,
    /// `cpeer_capi`: the same C program as [`Peer::C`], linked against the
    /// Rust `librlmdb.a` of `rlmdb-capi` instead of the C library (see
    /// [`bins::cpeer_capi`]). It opens both formats, with
    /// `rlmdb_env_set_format`.
    COnRust,
    /// `cpeer10`: the same C program as [`Peer::C`], linked against the C
    /// library of LMDB 1.0 ([`bins::cpeer10`]). It is the reference for
    /// 1.0 environments, which are the only ones it opens.
    C10,
    /// A peer built outside this crate: any program that speaks the peer
    /// protocol (`README.md`, "External peers").
    ///
    /// * `$INTEROP_PEER` is its path.
    /// * `$INTEROP_PEER_ARGS` holds extra arguments of every command,
    ///   split at whitespace.
    /// * `$INTEROP_PEER_NAME` is its name in messages, `External` by
    ///   default.
    ///
    /// Tests with it are skipped while `$INTEROP_PEER` is not set, or for
    /// a format that it does not open ([`Peer::unavailable`]).
    External,
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Peer::C => "C",
            Peer::Rust => "Rust",
            Peer::COnRust => "COnRust",
            Peer::C10 => "C10",
            Peer::External => external_name(),
        })
    }
}

/// The output of a program with `\n` line ends.
///
/// On Windows the C tools write through the text mode of the C runtime,
/// which ends lines with `\r\n`. The Rust tools do as the C tools do. The
/// tests of `rlmdb-tools` itself compare the bytes.
fn text_lines(s: String) -> String {
    if cfg!(windows) && s.contains("\r\n") {
        s.replace("\r\n", "\n")
    } else {
        s
    }
}

/// Reports something that a test did not do, or only partly did, as
/// `[interop] SKIPPED ...`.
///
/// The line goes to the real stderr of the test, so that it shows up in a
/// normal `cargo test` run. libtest captures `print!` and `eprint!`, but
/// not direct writes.
pub fn skipped(msg: impl fmt::Display) {
    let _ = writeln!(std::io::stderr().lock(), "[interop] SKIPPED {msg}");
}

/// Passes the `NOT-IMPLEMENTED` lines of a peer on as SKIPPED notes.
///
/// A peer that completes a command with parts left out says so on stderr
/// with such a line. For example `nested-test` of rpeer did while `rlmdb`
/// had no `mdb_drop`. A command that fails as not implemented is reported
/// where it fails.
fn report_partial(out: &Output) {
    if !out.success() {
        return;
    }
    for line in out.stderr.lines().filter(|l| l.contains("NOT-IMPLEMENTED")) {
        skipped(format_args!("partly: `{}`: {line}", out.label));
    }
}

static RPEER: OnceLock<PathBuf> = OnceLock::new();

/// Tells the harness where the `rpeer` executable is.
///
/// Cargo sets `CARGO_BIN_EXE_rpeer` when compiling the integration tests of
/// a package that has a `[[bin]] rpeer`.
/// [`scenario_tests!`](crate::scenario_tests) passes
/// `option_env!("CARGO_BIN_EXE_rpeer")` here. `None` is ignored, and so is
/// every call after the first.
pub fn register_rpeer(path: Option<&str>) {
    if let Some(p) = path {
        let _ = RPEER.set(PathBuf::from(p));
    }
}

/// Where `rpeer` is. It is looked for in this order:
///
/// 1. `$INTEROP_RPEER` at run time,
/// 2. the path given to [`register_rpeer`],
/// 3. `$INTEROP_RPEER` at build time,
/// 4. next to the running test executable (`target/<profile>/rpeer`).
fn rpeer_path() -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("INTEROP_RPEER") {
        candidates.push(p.into());
    }
    if let Some(p) = RPEER.get() {
        candidates.push(p.clone());
    }
    if let Some(p) = option_env!("INTEROP_RPEER") {
        candidates.push(p.into());
    }
    // Among cargo's outputs: target/<profile>/rpeer, where cargo copies it.
    if let Some(p) = bins::built_file(&format!("rpeer{}", std::env::consts::EXE_SUFFIX)) {
        candidates.push(p);
    }
    candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        Error::new(
            "the Rust peer `rpeer` is not built: run `cargo build -p rlmdb-interop --bin rpeer` \
             or set INTEROP_RPEER to its path",
        )
    })
}

/// Where the external peer is: `$INTEROP_PEER`, or `None`.
fn external_path() -> Option<PathBuf> {
    std::env::var_os("INTEROP_PEER")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// The arguments that every command of [`Peer::External`] gets after its
/// own.
///
/// They are `$INTEROP_PEER_ARGS` split at whitespace, for example
/// `--impl port`. There is no quoting, so an argument cannot contain a
/// space.
fn external_args() -> &'static [String] {
    static ARGS: OnceLock<Vec<String>> = OnceLock::new();
    ARGS.get_or_init(|| {
        std::env::var("INTEROP_PEER_ARGS")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    })
}

/// The name of [`Peer::External`] in messages and in the names of
/// derived environments. It is `$INTEROP_PEER_NAME`, or `External`.
///
/// # Panics
///
/// If the name is not ASCII letters, digits, `-` and `_`.
fn external_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let name = std::env::var("INTEROP_PEER_NAME")
            .ok()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "External".into());
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "INTEROP_PEER_NAME={name:?}: use ASCII letters, digits, - and _"
        );
        name
    })
}

/// The exit status of a peer that does not implement a command. `rpeer`
/// exits with it for a command that needs a part of `rlmdb` that does not
/// exist yet.
pub const EXIT_NOT_IMPLEMENTED: i32 = 4;

/// `strerror(ENOSYS)` on macOS and glibc. `cpeer` prints it when a call
/// into a part of the Rust C API (`rlmdb-capi`) that is not implemented
/// yet fails.
const ENOSYS_TEXT: &str = "Function not implemented";

/// The answer of `<peer> commands`: `(command, implemented)` pairs.
type CommandTable = Option<Vec<(String, bool)>>;

/// Asks `peer` which commands it implements. `<peer> commands` prints
/// `command=<name> implemented=<0|1>` lines. Returns `None` if the peer
/// cannot be asked.
fn query_commands(peer: Peer) -> CommandTable {
    let out = peer.cmd("commands").run().ok()?;
    let table = out
        .lines()
        .filter_map(|line| {
            let kv = crate::report::Kv::from_lines([line]);
            Some((kv.get("command")?.to_owned(), kv.get("implemented")? == "1"))
        })
        .collect();
    Some(table)
}

/// The seconds that a peer command may run before it is killed. This is
/// `$INTEROP_TIMEOUT_SECS`, or 120.
pub(crate) fn default_timeout() -> Duration {
    let secs = std::env::var("INTEROP_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(120.0);
    Duration::from_secs_f64(secs)
}

impl Peer {
    /// The three peers of LMDB 0.9 environments ([`Peer::all`] of 0.9).
    pub const ALL: [Peer; 3] = [Peer::C, Peer::Rust, Peer::COnRust];

    /// The three peers that open environments of `format`: the C peer of
    /// that release ([`Peer::reference`]), Rust and COnRust.
    pub fn all(format: Format) -> [Peer; 3] {
        [Peer::reference(format), Peer::Rust, Peer::COnRust]
    }

    /// The C peer of the release of `format`, which is the oracle of
    /// scenarios on such environments. It is [`Peer::C`] for 0.9 and
    /// [`Peer::C10`] for 1.0.
    pub fn reference(format: Format) -> Peer {
        match format {
            Format::V09 => Peer::C,
            Format::V10 => Peer::C10,
        }
    }

    /// Can this peer open environments of `format`?
    ///
    /// The C peers only open those of their own release. The peers on
    /// rlmdb open both. `External` may open both too. Which ones it does
    /// is only known at run time, see [`Peer::unavailable`].
    pub fn handles(&self, format: Format) -> bool {
        match self {
            Peer::C => format == Format::V09,
            Peer::C10 => format == Format::V10,
            Peer::Rust | Peer::COnRust | Peer::External => true,
        }
    }

    /// Does this peer take `--prevsnapshot`? That is `MDB_PREVSNAPSHOT`,
    /// an open flag of LMDB 1.0.
    ///
    /// [`Peer::C`], which is LMDB 0.9, does not. The peers on rlmdb take
    /// it for both formats. [`Peer::External`] is not asked, so the answer
    /// for it is no.
    pub fn opens_prev_snapshot(&self) -> bool {
        matches!(self, Peer::C10 | Peer::Rust | Peer::COnRust)
    }

    /// Why this peer cannot run on environments of `format` here, or
    /// `None` if it can.
    ///
    /// Only [`Peer::External`] can be unavailable: `$INTEROP_PEER` is not
    /// set, or the peer refuses `--format`. It refuses when its
    /// `commands --format <f>` fails, for example with a usage error as
    /// `cpeer` gives for 1.0. The test is then skipped. The answer is
    /// `None` for every other peer.
    pub fn unavailable(&self, format: Format) -> Option<String> {
        if *self != Peer::External {
            return None;
        }
        let Some(path) = external_path() else {
            return Some("the external peer: INTEROP_PEER is not set".into());
        };
        static V09: OnceLock<bool> = OnceLock::new();
        static V10: OnceLock<bool> = OnceLock::new();
        let cell = match format {
            Format::V09 => &V09,
            Format::V10 => &V10,
        };
        let opens = *cell.get_or_init(|| {
            Command::new(&path)
                .args(["commands", "--format", format.name()])
                .args(external_args())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        (!opens).then(|| {
            format!(
                "the external peer {} ({} {}) does not open LMDB {} environments",
                external_name(),
                path.display(),
                external_args().join(" "),
                format.name()
            )
        })
    }

    /// Does this peer implement `command`? The peer is asked once per
    /// process (`<peer> commands`), and the answer is cached.
    ///
    /// If the peer cannot be asked, because it is not built or crashed,
    /// the answer is `true`. The real command then runs and reports the
    /// real problem, instead of a scenario silently skipping work.
    pub fn supports(&self, command: &str) -> bool {
        static C: OnceLock<CommandTable> = OnceLock::new();
        static RUST: OnceLock<CommandTable> = OnceLock::new();
        static CONRUST: OnceLock<CommandTable> = OnceLock::new();
        static C10: OnceLock<CommandTable> = OnceLock::new();
        static EXTERNAL: OnceLock<CommandTable> = OnceLock::new();
        let cell = match self {
            Peer::C => &C,
            Peer::Rust => &RUST,
            Peer::COnRust => &CONRUST,
            Peer::C10 => &C10,
            Peer::External => &EXTERNAL,
        };
        match cell.get_or_init(|| query_commands(*self)) {
            None => true,
            Some(table) => table.iter().any(|(name, yes)| name == command && *yes),
        }
    }

    /// The peer executable.
    pub fn bin(&self) -> Result<PathBuf> {
        match self {
            Peer::C => Ok(bins::cpeer().to_path_buf()),
            Peer::Rust => rpeer_path(),
            Peer::COnRust => Ok(bins::cpeer_capi()?.to_path_buf()),
            Peer::C10 => Ok(bins::cpeer10().to_path_buf()),
            Peer::External => external_path()
                .ok_or_else(|| Error::new("the external peer: set INTEROP_PEER to its executable")),
        }
    }

    /// Is this peer built on the Rust library (`rpeer`, or `cpeer` on
    /// `rlmdb-capi`)?
    pub fn is_rust(&self) -> bool {
        matches!(self, Peer::Rust | Peer::COnRust)
    }

    /// A command without an environment argument (e.g. `gen`).
    pub fn cmd(self, command: &str) -> PeerCmd {
        PeerCmd {
            peer: self,
            args: vec![command.into()],
            env_args: Vec::new(),
            timeout: default_timeout(),
        }
    }

    /// `<command> <env path> ... <env options>`: a command on `env`.
    ///
    /// The options of the environment, such as `--nosubdir` or
    /// `--format 1.0`, are appended last. [`Peer::C10`] on a 0.9
    /// environment gets `--format 0.9`. It refuses that with a usage error
    /// (exit 2), instead of re-initialising the lock file of the
    /// environment for 1.0.
    pub fn on(self, command: &str, env: &TestEnv) -> PeerCmd {
        let mut cmd = self.cmd(command);
        cmd.args.push(env.path().into());
        cmd.env_args = env.peer_options();
        if self == Peer::C10 && env.format() == Format::V09 {
            cmd.env_args.extend(["--format".into(), "0.9".into()]);
        }
        cmd
    }
}

/// A peer command line being built. Run it with [`run`](Self::run),
/// [`output`](Self::output) or [`spawn`](Self::spawn).
#[derive(Clone, Debug)]
pub struct PeerCmd {
    peer: Peer,
    args: Vec<OsString>,
    env_args: Vec<OsString>,
    timeout: Duration,
}

impl PeerCmd {
    /// Append an argument.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    /// Append arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Kills the peer if it runs longer than this. For the default see
    /// `INTEROP_TIMEOUT_SECS` in `README.md`.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The peer this command runs on.
    pub fn peer(&self) -> Peer {
        self.peer
    }

    /// `"<peer> <args...>"`, for messages.
    pub fn label(&self) -> String {
        let mut s = self.peer.to_string();
        for a in self.args.iter().chain(&self.env_args) {
            s.push(' ');
            s.push_str(&a.to_string_lossy());
        }
        s
    }

    fn command(&self) -> Result<Command> {
        // When C 1.0 writes with MDB_WRITEMAP, the peer is its NDEBUG
        // build. See `bins::cpeer10_ndebug` for why.
        let writemap = self.args.iter().any(|a| a == "--writemap");
        let bin = match self.peer {
            Peer::C10 if writemap => bins::cpeer10_ndebug().to_path_buf(),
            peer => peer.bin()?,
        };
        let mut cmd = Command::new(bin);
        cmd.args(&self.args).args(&self.env_args);
        if self.peer == Peer::External {
            cmd.args(external_args());
        }
        Ok(cmd)
    }

    /// Run to completion and require exit status 0.
    pub fn run(self) -> Result<Output> {
        self.output()?.ok()
    }

    /// Run to completion, whatever the exit status.
    pub fn output(self) -> Result<Output> {
        let label = self.label();
        let out = run_command(self.command()?, label, None, self.timeout)?;
        report_partial(&out);
        Ok(out)
    }

    /// Starts the peer in the background, for `hold-reader`, `writer-loop`
    /// and `reader-loop`. Its stdin is a pipe. [`PeerProcess::release`]
    /// writes a line to it.
    pub fn spawn(self) -> Result<PeerProcess> {
        PeerProcess::spawn(self.command()?, self.label(), self.timeout)
    }
}

/// The result of a finished process.
#[derive(Debug)]
pub struct Output {
    /// The command line, for messages.
    pub label: String,
    /// Exit status.
    pub status: ExitStatus,
    /// Everything written to stdout.
    pub stdout: String,
    /// Everything written to stderr.
    pub stderr: String,
    /// Wall-clock run time.
    pub elapsed: Duration,
}

impl Output {
    /// Did the process exit with status 0?
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// The exit code (`None` if killed by a signal).
    pub fn code(&self) -> Option<i32> {
        self.status.code()
    }

    /// Returns `Ok(self)` if the process succeeded, else an error that
    /// describes it.
    ///
    /// The error [`is_not_implemented`](Error::is_not_implemented) in two
    /// cases: exit status 4 ([`EXIT_NOT_IMPLEMENTED`]), and an LMDB call
    /// that failed with `ENOSYS`. The second is a part of the Rust C API
    /// that is not implemented yet, seen through [`Peer::COnRust`].
    pub fn ok(self) -> Result<Self> {
        if self.success() {
            Ok(self)
        } else if self.code() == Some(EXIT_NOT_IMPLEMENTED) {
            Err(Error::not_implemented(format!(
                "NOT-IMPLEMENTED command not implemented by the peer: {self}"
            )))
        } else if self.code() == Some(3) && self.stderr.contains(ENOSYS_TEXT) {
            Err(Error::not_implemented(format!(
                "NOT-IMPLEMENTED an LMDB call returned ENOSYS (not implemented in rlmdb-capi \
                 yet): {self}"
            )))
        } else {
            Err(Error::new(format!("command failed: {self}")))
        }
    }

    /// The stdout lines.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.stdout.lines()
    }
}

impl fmt::Display for Output {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` exited with {} after {:.2?}",
            self.label, self.status, self.elapsed
        )?;
        write!(f, "\n--- stdout ---\n{}", tail(&self.stdout, 60))?;
        write!(f, "--- stderr ---\n{}", tail(&self.stderr, 60))
    }
}

/// The last `n` lines of `s`.
fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let skip = lines.len().saturating_sub(n);
    let mut out = String::new();
    if skip > 0 {
        out.push_str(&format!("[... {skip} lines ...]\n"));
    }
    for l in &lines[skip..] {
        out.push_str(l);
        out.push('\n');
    }
    out
}

fn reader_thread<R: Read + Send + 'static>(mut r: R) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Wait for `child` to exit, killing it after `timeout`.
fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// [`Child::wait_with_output`] with the time limit of the peers
/// (`INTEROP_TIMEOUT_SECS` in `README.md`), for tests that run a tool
/// themselves.
///
/// A child that is still running at the limit is killed. The error names
/// it (`label`), says what the system reports about the process and shows
/// the end of what it wrote. Without a limit a tool that hangs blocks its
/// test, and the test run, until something outside stops them, and nothing
/// says which command it was.
///
/// As with [`Child::wait_with_output`], stdout and stderr are collected if
/// they are pipes, and stdin is the caller's business. The time limit
/// also covers the pipes. They may stay open after the child has exited,
/// when a process that it started holds them. That is an error too.
pub fn wait_with_output(child: Child, label: &str) -> Result<std::process::Output> {
    wait_with_output_for(child, label, default_timeout())
}

/// [`Command::output`] with the time limit of the peers.
///
/// `cmd` runs with stdin closed and its output collected, and is killed
/// if it runs too long ([`wait_with_output`]). The error names it by its
/// `Debug` form.
pub fn command_output(mut cmd: Command) -> Result<std::process::Output> {
    let label = format!("{cmd:?}");
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::new(format!("cannot start `{label}`: {e}")))?;
    wait_with_output(child, &label)
}

/// [`wait_with_output`] with the time limit `timeout`.
fn wait_with_output_for(
    mut child: Child,
    label: &str,
    timeout: Duration,
) -> Result<std::process::Output> {
    fn bytes<R: Read + Send + 'static>(r: Option<R>) -> JoinHandle<Vec<u8>> {
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    }
    let out = bytes(child.stdout.take());
    let err = bytes(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Ok(status);
        }
        if Instant::now() >= deadline {
            // What the process is doing, before it is gone.
            let mut report = crate::os::process_report(child.id());
            if !crate::os::kill_within(&mut child, Duration::from_secs(10)) {
                report.push_str("\n(still there 10 s after it was killed)");
            }
            break Err(report);
        }
        thread::sleep(Duration::from_millis(5));
    };
    // The pipes close when the child is gone, unless a process that it
    // started has them too. A killed child gets a few seconds for that.
    let pipe_deadline = deadline.max(Instant::now() + Duration::from_secs(5));
    while !(out.is_finished() && err.is_finished()) && Instant::now() < pipe_deadline {
        thread::sleep(Duration::from_millis(5));
    }
    // What it wrote, if the pipes have closed.
    let text = |h: JoinHandle<Vec<u8>>| {
        if h.is_finished() {
            String::from_utf8_lossy(&h.join().unwrap_or_default()).into_owned()
        } else {
            "[the pipe is still open]\n".to_owned()
        }
    };
    match status {
        Ok(status) if out.is_finished() && err.is_finished() => Ok(std::process::Output {
            status,
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        }),
        Ok(status) => Err(Error::new(format!(
            "`{label}` exited ({status}), but its output pipes stayed open: a process \
             it started still holds them\n--- processes ---\n{}",
            crate::os::process_report(child.id())
        ))),
        Err(report) => Err(Error::new(format!(
            "`{label}` timed out after {timeout:?} and was killed\n--- process ---\n{report}\n--- stdout ---\n{}--- stderr ---\n{}",
            tail(&text(out), 40),
            tail(&text(err), 40)
        ))),
    }
}

/// Run `cmd` to completion with optional stdin data and a timeout.
pub(crate) fn run_command(
    mut cmd: Command,
    label: String,
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output> {
    let start = Instant::now();
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::new(format!("cannot start `{label}`: {e}")))?;
    let out = reader_thread(child.stdout.take().expect("piped stdout"));
    let err = reader_thread(child.stderr.take().expect("piped stderr"));
    if let Some(data) = stdin {
        let mut pipe = child.stdin.take().expect("piped stdin");
        let data = data.to_vec();
        // A writer thread, so a child that does not read cannot block us.
        thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    let status = wait_with_timeout(&mut child, timeout)?;
    let stdout = text_lines(out.join().unwrap_or_default());
    let stderr = text_lines(err.join().unwrap_or_default());
    match status {
        Some(status) => Ok(Output {
            label,
            status,
            stdout,
            stderr,
            elapsed: start.elapsed(),
        }),
        None => Err(Error::new(format!(
            "`{label}` timed out after {timeout:?} and was killed\n--- stdout ---\n{}--- stderr ---\n{}",
            tail(&stdout, 40),
            tail(&stderr, 40)
        ))),
    }
}

/// A peer running in the background. Dropping it kills the process.
pub struct PeerProcess {
    label: String,
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    seen: Vec<String>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<String>>,
    timeout: Duration,
    started: Instant,
    finished: bool,
}

impl PeerProcess {
    /// Start `bin args...` in the background like [`PeerCmd::spawn`], for
    /// a program that speaks the peer protocol but is not one of the
    /// [`Peer`]s, such as the LMDB 1.0 C peer [`bins::cpeer10`].
    pub fn spawn_program<S: AsRef<OsStr>>(bin: &Path, args: &[S]) -> Result<Self> {
        let mut cmd = Command::new(bin);
        cmd.args(args);
        let name = bin.file_name().unwrap_or_default().to_string_lossy();
        let label = std::iter::once(name.into_owned())
            .chain(
                args.iter()
                    .map(|a| a.as_ref().to_string_lossy().into_owned()),
            )
            .collect::<Vec<_>>()
            .join(" ");
        Self::spawn(cmd, label, default_timeout())
    }

    fn spawn(mut cmd: Command, label: String, timeout: Duration) -> Result<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::new(format!("cannot start `{label}`: {e}")))?;
        let (tx, rx) = mpsc::channel();
        let stdout = child.stdout.take().expect("piped stdout");
        let stdout_thread = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr_thread = reader_thread(child.stderr.take().expect("piped stderr"));
        Ok(PeerProcess {
            label,
            stdin: child.stdin.take(),
            child,
            lines: rx,
            seen: Vec::new(),
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            timeout,
            started: Instant::now(),
            finished: false,
        })
    }

    /// The process id (as recorded in the reader table).
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The command line.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Waits until the peer prints a line starting with `prefix`. Returns
    /// that line.
    pub fn wait_for_line(&mut self, prefix: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.starts_with(prefix) {
                        return Ok(line);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Error::new(format!(
                        "`{}` did not print {prefix:?} within {timeout:?}; stdout so far:\n{}",
                        self.label,
                        self.seen.join("\n")
                    )))
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // stdout closed: the process ended. Report how.
                    let label = self.label.clone();
                    let out = self.finish_inner(Duration::from_secs(10))?;
                    return Err(Error::new(format!(
                        "`{label}` ended before printing {prefix:?}: {out}"
                    )));
                }
            }
        }
    }

    /// Waits for the `READY` line, with a default timeout of 60 s. Returns
    /// it.
    pub fn wait_ready(&mut self) -> Result<String> {
        self.wait_for_line("READY", Duration::from_secs(60))
    }

    /// Writes a newline to the stdin of the peer and closes it. That ends
    /// the wait of `hold-reader --until-stdin`.
    pub fn release(&mut self) -> Result<()> {
        if let Some(mut stdin) = self.stdin.take() {
            // The peer may already have exited. That is not our concern
            // here.
            let _ = stdin.write_all(b"\n");
        }
        Ok(())
    }

    /// Kills the process with `SIGKILL` and waits until it is gone. The
    /// process has no chance to clean up, so its reader slot stays in the
    /// lock file.
    pub fn kill(mut self) -> Result<()> {
        self.child.kill()?;
        self.child.wait()?;
        self.finished = true;
        Ok(())
    }

    /// [`kill`](Self::kill), but on Windows keep a handle to the dead
    /// process until the returned value is dropped (see [`DeadProcess`]).
    pub fn kill_keeping_pid(self) -> Result<DeadProcess> {
        #[cfg(windows)]
        let handle = {
            use std::os::windows::io::AsHandle;
            self.child.as_handle().try_clone_to_owned()?
        };
        let pid = self.pid();
        self.kill()?;
        Ok(DeadProcess {
            pid,
            #[cfg(windows)]
            _handle: handle,
        })
    }

    /// Whether the process is still running.
    pub fn running(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_none())
    }

    /// Closes stdin, waits for the process to exit and returns its output,
    /// whatever the exit status. The process is killed after the timeout
    /// of the command.
    pub fn finish(mut self) -> Result<Output> {
        let timeout = self.timeout;
        let out = self.finish_inner(timeout)?;
        report_partial(&out);
        Ok(out)
    }

    fn finish_inner(&mut self, timeout: Duration) -> Result<Output> {
        self.stdin = None;
        let status = wait_with_timeout(&mut self.child, timeout)?;
        self.finished = true;
        if let Some(t) = self.stdout_thread.take() {
            let _ = t.join();
        }
        self.seen.extend(self.lines.try_iter());
        let mut stdout = self.seen.join("\n");
        if !stdout.is_empty() {
            stdout.push('\n');
        }
        let stderr = self
            .stderr_thread
            .take()
            .map(|t| t.join().unwrap_or_default())
            .unwrap_or_default();
        let stderr = text_lines(stderr);
        match status {
            Some(status) => Ok(Output {
                label: self.label.clone(),
                status,
                stdout,
                stderr,
                elapsed: self.started.elapsed(),
            }),
            None => Err(Error::new(format!(
                "`{}` timed out after {timeout:?} and was killed\n--- stdout ---\n{}--- stderr ---\n{}",
                self.label,
                tail(&stdout, 40),
                tail(&stderr, 40)
            ))),
        }
    }
}

impl Drop for PeerProcess {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// A peer killed by [`PeerProcess::kill_keeping_pid`].
///
/// On Windows it holds a handle to the dead process. The process id stays
/// taken until the handle is closed. Windows gives ids to new processes
/// soon after that. C's reader check counts the process as alive
/// meanwhile (`KNOWN_C_BUGS.md` row 42). Elsewhere the process is reaped
/// and only its id is kept.
pub struct DeadProcess {
    pid: u32,
    #[cfg(windows)]
    _handle: std::os::windows::io::OwnedHandle,
}

impl DeadProcess {
    /// The process id the dead process had.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Closes the handle, as dropping the value does. The process id is
    /// then free for new processes, and C's reader check sees the process
    /// gone.
    pub fn close(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set for the children of the tests below: `hang` or `orphan`.
    const HANG_VAR: &str = "INTEROP_TEST_HANG";
    /// Where the `orphan` child writes the process id of the process it
    /// leaves behind.
    const ORPHAN_VAR: &str = "INTEROP_TEST_ORPHAN_FILE";

    /// This test binary running [`hung_child`] alone, with its output in
    /// pipes. `mode` goes into [`HANG_VAR`], unless it is empty.
    fn spawn_child(mode: &str, orphan_file: Option<&Path>) -> Child {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "peer::tests::hung_child", "--nocapture"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match mode {
            "" => cmd.env_remove(HANG_VAR),
            mode => cmd.env(HANG_VAR, mode),
        };
        if let Some(f) = orphan_file {
            cmd.env(ORPHAN_VAR, f);
        }
        cmd.spawn().unwrap()
    }

    /// The child of the tests below.
    ///
    /// * With `hang` it writes a line and waits, far longer than the limit
    ///   of the parent.
    /// * With `orphan` it starts a `hang` child that inherits its stdout
    ///   and stderr, writes the process id of that child to the file named
    ///   in [`ORPHAN_VAR`], and exits.
    ///
    /// On its own, in a normal test run, it does nothing.
    #[test]
    fn hung_child() {
        match std::env::var(HANG_VAR).as_deref() {
            Ok("hang") => {
                eprintln!("waiting");
                thread::sleep(Duration::from_secs(600));
            }
            Ok("orphan") => {
                // Left running on purpose: the test stops it.
                #[allow(clippy::zombie_processes)]
                let child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "peer::tests::hung_child", "--nocapture"])
                    .env(HANG_VAR, "hang")
                    .stdin(Stdio::null())
                    .spawn()
                    .unwrap();
                let file = std::env::var_os(ORPHAN_VAR).unwrap();
                std::fs::write(file, child.id().to_string()).unwrap();
            }
            _ => {}
        }
    }

    #[test]
    fn wait_with_output_kills_a_hung_child() {
        // A child that exits: its status and output, as from
        // `Child::wait_with_output`.
        let out =
            wait_with_output_for(spawn_child("", None), "child", Duration::from_secs(60)).unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
        // A child that hangs is killed at the limit. The error names the
        // command and shows what the child wrote.
        let start = Instant::now();
        let hung = spawn_child("hang", None);
        let err = wait_with_output_for(hung, "the hung child", Duration::from_secs(2))
            .expect_err("the child hangs")
            .to_string();
        assert!(start.elapsed() < Duration::from_secs(60), "{err}");
        assert!(err.contains("`the hung child` timed out"), "{err}");
        assert!(err.contains("waiting"), "{err}");
        // The report of the process names the test it ran.
        assert!(err.contains("hung_child"), "{err}");
    }

    /// A child exits while a process that it started keeps its output
    /// pipes open. That is an error after the limit, not a wait for the
    /// pipes.
    #[test]
    fn wait_with_output_does_not_wait_for_inherited_pipes() {
        let dir = crate::testenv::temp_root().unwrap();
        let file = dir.path().join("orphan");
        let start = Instant::now();
        let child = spawn_child("orphan", Some(&file));
        let res = wait_with_output_for(child, "the parent", Duration::from_secs(2));
        let elapsed = start.elapsed();
        // The process left behind, which the child started.
        let orphan = std::fs::read_to_string(&file).unwrap();
        #[cfg(windows)]
        let kill = Command::new("taskkill")
            .args(["/F", "/PID", &orphan])
            .output();
        #[cfg(not(windows))]
        let kill = Command::new("kill").args(["-9", &orphan]).output();
        assert!(
            kill.unwrap().status.success(),
            "cannot stop process {orphan}"
        );
        let err = res.expect_err("the pipes stay open").to_string();
        assert!(elapsed < Duration::from_secs(60), "{err}");
        assert!(err.contains("`the parent` exited"), "{err}");
        assert!(err.contains("output pipes stayed open"), "{err}");
    }
}
