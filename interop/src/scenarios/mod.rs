//! The interop test scenarios.
//!
//! # Scenarios and pairs
//!
//! Every scenario is a function `fn(Pair) -> Result<()>`. The
//! [`Pair::writer`] peer creates environments and writes. The
//! [`Pair::reader`] peer reads, checks and audits. So does the C peer,
//! which is the reference.
//!
//! Some scenarios live in modules of their own:
//!
//! * In [`bidir`] the reader writes too.
//! * [`readers`](mod@readers) is about the reader table and the lock file.
//! * [`two_phase`] is about LMDB 1.0's two-phase commit.
//! * The scenarios in [`all_peers`] use all three peers of a format at
//!   once and do not take a pair.
//! * The scenarios in [`mixed`] have environments of both formats open at
//!   once.
//!
//! [`scenario_tests!`](crate::scenario_tests) turns the scenarios that
//! take a pair into `#[test]`s for one pair. `tests/` has one file per
//! ordered pair of the three peers of each format:
//!
//! * `c_vs_c.rs`, `rust_writes_c_reads.rs`, ... for LMDB 0.9,
//! * `c10_vs_c10.rs`, `rust_writes_c10_reads.rs`, `rust_vs_rust10.rs`, ...
//!   for LMDB 1.0.
//!
//! # Formats
//!
//! A pair has a format, [`Pair::format`]. Its environments are created in
//! that format. The C peer of that release is the reference that verifies
//! and audits everything. [`Pair::reference`] returns it: `cpeer` for 0.9
//! and `cpeer10` for 1.0. The C tools of that release check too
//! ([`crate::tools`]).
//!
//! # Adding a scenario
//!
//! Write the function here, in [`bidir`] or in [`readers`](mod@readers).
//! Then add its name to the list in
//! [`__scenario_list!`](crate::__scenario_list).
//!
//! # Durations
//!
//! Loops run for [`loop_secs`]. That is `$INTEROP_LOOP_SECS`, and 1.5 s by
//! default. Every scenario should finish in well under 10 s.
//!
//! # Commands that a peer lacks
//!
//! A peer may not implement a command yet: `rpeer` while `rlmdb` lacks a
//! feature, `COnRust` while `rlmdb-capi` returns `ENOSYS`. A scenario
//! handles that in one of two ways:
//!
//! * A step that some other peer could do just as well runs on the C peer
//!   of the pair instead ([`Pair::capable`]).
//! * Otherwise the scenario stops and the test passes as skipped.
//!
//! Both are reported with a `[interop] SKIPPED` line on the real stderr,
//! which is visible without `--nocapture`.

pub mod all_peers;
pub mod bidir;
pub mod mixed;
pub mod readers;
pub mod two_phase;

pub use bidir::*;
pub use readers::*;
pub use two_phase::*;

use std::fmt;
use std::io::Write;

use crate::report::{
    CreateReport, FreelistReport, HoldReady, ReaderLoopReport, ReadersReport, StatReport,
    VerifyReport, WriteReport, WriterLoopReport,
};
use crate::{
    bail, bins, ensure, tools, Error, Format, LargePermit, Output, Peer, PeerProcess, Result,
    TestEnv,
};

/// The two peers of a scenario, and the format of its environments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    /// Creates environments, writes data, runs writer loops.
    pub writer: Peer,
    /// Reads and verifies, holds readers, runs reader loops.
    pub reader: Peer,
    /// The data-file format of the environments the scenario creates.
    pub format: Format,
    /// The page size of these environments, for LMDB 1.0 only. `None` is
    /// the OS page size.
    pub page_size: Option<u32>,
}

impl fmt::Display for Pair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "writer={} reader={} format={}",
            self.writer,
            self.reader,
            self.format.name()
        )?;
        if let Some(ps) = self.page_size {
            write!(f, " pagesize={ps}")?;
        }
        Ok(())
    }
}

impl Pair {
    /// A (writer, reader) pair on LMDB 0.9 environments.
    pub fn new(writer: Peer, reader: Peer) -> Pair {
        Pair::with_format(writer, reader, Format::V09)
    }

    /// A (writer, reader) pair on environments of `format`.
    ///
    /// # Panics
    ///
    /// If a peer cannot open such environments. [`Peer::handles`] tells:
    /// `C` opens 0.9 only and `C10` 1.0 only.
    pub fn with_format(writer: Peer, reader: Peer, format: Format) -> Pair {
        for peer in [writer, reader] {
            assert!(
                peer.handles(format),
                "peer {peer} cannot open LMDB {} environments",
                format.name()
            );
        }
        Pair {
            writer,
            reader,
            format,
            page_size: None,
        }
    }

    /// The same pair on environments with pages of `page_size` bytes.
    ///
    /// # Panics
    ///
    /// For LMDB 0.9, whose page size is the OS page size.
    pub fn with_page_size(self, page_size: u32) -> Pair {
        assert_eq!(self.format, Format::V10, "only LMDB 1.0 sets the page size");
        Pair {
            page_size: Some(page_size),
            ..self
        }
    }

    /// Why the pair cannot run here, or `None` if it can.
    ///
    /// It cannot if one of its peers is [`Peer::unavailable`] for the
    /// format of the pair. That is the external peer when `$INTEROP_PEER`
    /// is not set, or when it does not open the format.
    /// [`scenario_tests!`](crate::scenario_tests) skips such tests.
    pub fn unavailable(&self) -> Option<String> {
        self.peers()
            .into_iter()
            .find_map(|peer| peer.unavailable(self.format))
    }

    /// The C peer of the pair's format ([`Peer::reference`]).
    ///
    /// It is the reference implementation, which verifies and audits in
    /// every scenario.
    pub fn reference(&self) -> Peer {
        Peer::reference(self.format)
    }

    /// A new, not yet created environment location in the pair's format
    /// and page size.
    pub fn env(&self) -> Result<TestEnv> {
        Ok(self.configure(TestEnv::new()?))
    }

    /// `env` in the pair's format and page size.
    pub fn configure(&self, env: TestEnv) -> TestEnv {
        env.with_format(self.format).with_page_size(self.page_size)
    }

    /// A value size of at least `n` bytes that needs overflow pages.
    ///
    /// At the OS page size `n` itself does. With a larger page size that
    /// the pair asks for, the result is more than half a page. Pages of
    /// 64 KiB hold values of 32 KB inline.
    fn overflowing(&self, n: u32) -> u32 {
        match self.page_size {
            Some(ps) if n <= ps / 2 => ps / 2 + 1,
            _ => n,
        }
    }

    /// Scales `n` to the page size of the pair.
    ///
    /// `n` is a number of keys, of duplicates per key or of items per
    /// transaction, chosen for 4 KiB pages. With the result a scenario
    /// writes about as many pages whatever the page size, not as many
    /// items:
    ///
    /// * At the OS page size the result is `n`. The files are then those
    ///   of the other pairs of the format.
    /// * On larger pages it is `n` too.
    /// * On smaller pages it is `n * page_size / 4096`.
    ///
    /// At 256-byte pages that is a sixteenth. It gives as many leaves as
    /// at 4 KiB. The trees are at least as deep, because branch pages hold
    /// fewer keys too. Sub-DBs have as many pages, and overflow values
    /// take as many overflow pages. Before the scaling, 16 times the
    /// items made 16 times the pages.
    ///
    /// The result is never below `MIN_SCALED`, which is 6, or below `n` if
    /// `n` is smaller. That keeps at least two overflow values in a
    /// `--big` set, where every third item is one, and several items per
    /// transaction.
    ///
    /// # What to scale
    ///
    /// Scale the dimension that makes the pages:
    ///
    /// * The keys of a plain DB.
    /// * The keys of a DUPSORT DB whose keys have a few duplicates each,
    ///   in sub-pages.
    /// * The duplicates per key where each key has a sub-DB. The number of
    ///   keys is then the number of sub-DBs.
    /// * The items per transaction together with the items. That keeps
    ///   about as many transactions.
    pub fn scaled(&self, n: u32) -> u32 {
        match self.page_size {
            Some(ps) if ps < SIZES_PAGE_SIZE => {
                let scaled = u64::from(n) * u64::from(ps) / u64::from(SIZES_PAGE_SIZE);
                // At most `n`, so it fits.
                (scaled as u32).max(n.min(MIN_SCALED))
            }
            _ => n,
        }
    }

    /// At least `n` duplicates of `valsize` bytes per key, enough for keys
    /// with many of them to need a sub-DB.
    ///
    /// `n` is chosen for 4 KiB pages, see [`scaled`](Self::scaled). The
    /// result is:
    ///
    /// * `n` at the OS page size,
    /// * `n` [`scaled`](Self::scaled) on smaller pages,
    /// * but at least a page of them on every page size that the pair asks
    ///   for, because a sub-page grows to half a page. That is more than
    ///   `n` on 64 KiB pages.
    fn subdb_dups(&self, n: u32, valsize: u32) -> u32 {
        match self.page_size {
            Some(ps) => self.scaled(n).max(ps / valsize),
            None => n,
        }
    }

    /// [`scaled`](Self::scaled) as a peer argument.
    fn scaled_arg(&self, n: u32) -> String {
        self.scaled(n).to_string()
    }

    /// Returns `peer` if it implements `command`.
    ///
    /// Otherwise returns the reference C peer, which implements
    /// everything, and prints a SKIPPED note. This is for steps whose
    /// point is not which peer runs them.
    pub fn capable(&self, peer: Peer, command: &str) -> Peer {
        if peer.supports(command) {
            peer
        } else {
            let reference = self.reference();
            skipped(format_args!(
                "{peer} {command}: not implemented by this peer yet, {reference} runs it instead"
            ));
            reference
        }
    }

    /// The distinct peers: writer, then reader if different.
    pub fn peers(&self) -> Vec<Peer> {
        let mut v = vec![self.writer];
        if self.reader != self.writer {
            v.push(self.reader);
        }
        v
    }

    /// The peers that audit page usage: the reader and always the
    /// reference C peer.
    pub fn auditors(&self) -> Vec<Peer> {
        let reference = self.reference();
        let mut v = vec![reference];
        if self.reader != reference {
            v.push(self.reader);
        }
        v
    }

    /// The peers that verify written data: writer, reader and always the
    /// reference C peer.
    pub fn verifiers(&self) -> Vec<Peer> {
        let mut v = self.peers();
        if !v.contains(&self.reference()) {
            v.push(self.reference());
        }
        v
    }

    /// The peers of the format that are not in the pair. They run extra
    /// reader loops.
    pub fn others(&self) -> Vec<Peer> {
        Peer::all(self.format)
            .into_iter()
            .filter(|p| *p != self.writer && *p != self.reader)
            .collect()
    }

    /// The other peer of the pair: the reader for the writer and the other
    /// way round.
    pub fn other(&self, peer: Peer) -> Peer {
        if peer == self.writer {
            self.reader
        } else {
            self.writer
        }
    }
}

/// The seconds that `writer-loop` and `reader-loop` run in the scenarios.
///
/// This is `$INTEROP_LOOP_SECS`, and 1.5 by default.
pub fn loop_secs() -> f64 {
    std::env::var("INTEROP_LOOP_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.5)
}

/// The deadline in seconds of the `hold-*` peers that the scenarios start
/// with `--until-stdin`.
///
/// The scenario releases them. The deadline only ends the hold of a
/// harness that is gone. It must outlast the slowest scenario: C 1.0
/// writing 256-byte pages on a CI runner takes minutes. A `hold-env`
/// keeper that left early would let the next opener reset the reader
/// table.
pub fn hold_secs() -> String {
    (600.0 + loop_secs()).to_string()
}

/// Whether the shared writer mutex recovers from a killed owner.
///
/// It does with:
///
/// * robust process-shared mutexes on Linux, FreeBSD, illumos and Solaris,
///   unless `$INTEROP_NO_ROBUST_MUTEX` is set,
/// * the named mutexes of Windows, which the kernel abandons when their
///   owner dies.
///
/// `scripts/linux-test.sh` sets the variable when it runs under QEMU user
/// emulation, with `LINUX_TEST_TARGET`. QEMU does not pass the robust
/// futex list to the kernel, so a mutex whose owner died is never marked
/// `EOWNERDEAD`. The next locker then waits, as with macOS semaphores.
pub fn robust_mutexes() -> bool {
    (cfg!(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "illumos",
        target_os = "solaris"
    )) && std::env::var_os("INTEROP_NO_ROBUST_MUTEX").is_none())
        || cfg!(windows)
}

/// Whether the writer lock of a `format` environment recovers from a
/// killed owner.
///
/// It does where [`robust_mutexes`] holds. It also does for the System V
/// semaphore set of a 1.0 lock file on OpenBSD, NetBSD and DragonFly.
/// C 1.0 and rlmdb both lock it with `SEM_UNDO`, which the kernel applies
/// when the holder dies. The POSIX semaphores of 0.9 lock files on those
/// systems are the case of macOS.
pub fn writer_lock_recovers(format: Format) -> bool {
    robust_mutexes()
        || (cfg!(any(
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )) && format == Format::V10)
}

const MIB: u64 = 1 << 20;

/// The page size that the item counts of the scenarios are chosen for
/// ([`Pair::scaled`]).
const SIZES_PAGE_SIZE: u32 = 4096;

/// The smallest count [`Pair::scaled`] makes of a larger one.
const MIN_SCALED: u32 = 6;

fn log(msg: impl fmt::Display) {
    println!("[interop] {msg}");
}

/// Prints something worth seeing in a passing run, as `[interop] NOTE ...`.
/// It goes to the real stderr, like [`skipped`].
fn note(msg: impl fmt::Display) {
    let _ = writeln!(std::io::stderr().lock(), "[interop] NOTE {msg}");
}

/// Waits for a `reader-loop` of `peer` that was started in the background,
/// and checks its report.
///
/// The loop must have checked more than one snapshot. Only a reader of
/// C LMDB may have raced.
///
/// A C reader can copy the meta page of a later commit than the txnid it
/// pins. Its next snapshot is then older. This is `KNOWN_C_BUGS.md` row 31,
/// and `mdb_txn_renew0` of C 1.0 does the same. `cpeer` and `cpeer10`
/// tolerate a step back of `#commits` with that signature and count it in
/// `meta_races`. This function prints a note about it.
///
/// `rlmdb` re-checks the meta page. So a race is an error on the peers
/// that run on it, `rpeer` and `cpeer_capi`.
fn finish_reader_loop(peer: Peer, p: PeerProcess) -> Result<ReaderLoopReport> {
    let out = p.finish()?.ok()?;
    let r = ReaderLoopReport::parse(&out.stdout)?;
    ensure!(r.reads > 1, "`{}` checked {} snapshots", out.label, r.reads);
    if r.meta_races > 0 {
        ensure!(
            !peer.is_rust(),
            "`{}` runs on rlmdb, which cannot race, but #commits went back: {r:?}",
            out.label
        );
        let races: Vec<&str> = out
            .stderr
            .lines()
            .filter(|l| l.contains("meta race"))
            .collect();
        note(format_args!(
            "`{}`: #commits went back {} time(s) and came back at once: C's reader meta race \
             (KNOWN_C_BUGS.md row 31): {}",
            out.label,
            r.meta_races,
            races.join("; ")
        ));
    }
    log(format_args!("{}: {r:?}", out.label));
    Ok(r)
}

pub use crate::peer::skipped;

// ---- Data sets ---------------------------------------------------------------

/// A data set of the deterministic generator (README: "Deterministic data
/// set").
///
/// It has a DB name, a number of keys, a seed and data options such as
/// `--dupsort`, `--dups N` and `--big N`. The name `-` is the main DB.
/// Options that only apply to a fill (`--per-txn`, `--append`,
/// `--reserve`) are passed to [`DataSet::fill`].
#[derive(Clone, Debug)]
pub struct DataSet {
    /// DB name, `-` for the main DB.
    pub db: String,
    /// Number of keys.
    pub count: u32,
    /// Seed.
    pub seed: u32,
    /// Data options, as peer arguments.
    pub options: Vec<String>,
}

impl DataSet {
    /// `count` keys with `seed` in DB `db`.
    pub fn new(db: &str, count: u32, seed: u32) -> DataSet {
        DataSet {
            db: db.to_owned(),
            count,
            seed,
            options: Vec::new(),
        }
    }

    /// Add data options, e.g. `.with(&["--dupsort", "--dups", "8"])`.
    pub fn with(mut self, options: &[&str]) -> DataSet {
        self.options.extend(options.iter().map(|s| s.to_string()));
        self
    }

    /// The same data set after `delete --every every`.
    pub fn after_delete(&self, every: u32) -> DataSet {
        self.clone().with(&["--deleted-every", &every.to_string()])
    }

    /// The same DB and options with `count` keys. With `0` that is an
    /// empty DB with the flags of this data set.
    pub fn with_count(&self, count: u32) -> DataSet {
        DataSet {
            count,
            ..self.clone()
        }
    }

    /// `<db> <count> <seed> <options...>`.
    pub fn args(&self) -> Vec<String> {
        let mut v = vec![
            self.db.clone(),
            self.count.to_string(),
            self.seed.to_string(),
        ];
        v.extend(self.options.iter().cloned());
        v
    }

    /// `fill` with `peer`, plus fill-only options.
    pub fn fill(&self, peer: Peer, env: &TestEnv, extra: &[&str]) -> Result<WriteReport> {
        let out = peer.on("fill", env).args(self.args()).args(extra).run()?;
        WriteReport::parse(&out.stdout)
    }

    /// `verify` with `peer`.
    pub fn verify(&self, peer: Peer, env: &TestEnv) -> Result<VerifyReport> {
        let out = peer.on("verify", env).args(self.args()).run()?;
        VerifyReport::parse(&out.stdout)
    }

    /// `delete --every every` with `peer`, plus options.
    pub fn delete(
        &self,
        peer: Peer,
        env: &TestEnv,
        every: u32,
        extra: &[&str],
    ) -> Result<WriteReport> {
        let out = peer
            .on("delete", env)
            .args(self.args())
            .args(["--every", &every.to_string()])
            .args(extra)
            .run()?;
        WriteReport::parse(&out.stdout)
    }
}

// ---- Helpers -------------------------------------------------------------------

/// Runs `create` with `peer` and logs the page size.
pub fn create(peer: Peer, env: &TestEnv, mapsize: u64) -> Result<CreateReport> {
    let out = peer
        .on("create", env)
        .args([mapsize.to_string(), "64".to_owned()])
        .run()?;
    let r = CreateReport::parse(&out.stdout)?;
    log(format_args!(
        "{peer} created {} with page size {} (map size {})",
        env.path().display(),
        r.psize,
        r.mapsize
    ));
    Ok(r)
}

/// The map size from which [`new_env`] makes a large environment.
///
/// A process has one large environment at a time ([`LargePermit`]). The
/// scenarios that hold a snapshot while a writer loop runs have maps of
/// 1 GiB, and their data files grow towards it. They reach 0.9 GiB at
/// 64 KiB pages.
const LARGE_MAP: u64 = 1024 * MIB;

/// A new environment in the pair's format, created by the pair's writer.
///
/// With a map of [`LARGE_MAP`] or more, it is created after the other
/// large environment of the process is gone.
fn new_env(pair: &Pair, mapsize: u64) -> Result<TestEnv> {
    let mut env = pair.env()?;
    if mapsize >= LARGE_MAP {
        env = env.with_permit(LargePermit::acquire());
    }
    create(pair.writer, &env, mapsize)?;
    Ok(env)
}

/// `stat` with `peer`.
pub fn stat(peer: Peer, env: &TestEnv) -> Result<StatReport> {
    StatReport::parse(&peer.on("stat", env).run()?.stdout)
}

/// `readers` with `peer`.
pub fn readers(peer: Peer, env: &TestEnv) -> Result<ReadersReport> {
    ReadersReport::parse(&peer.on("readers", env).run()?.stdout)
}

/// `dump --all` with `peer`.
pub fn dump_all(peer: Peer, env: &TestEnv) -> Result<String> {
    Ok(peer.on("dump", env).arg("--all").run()?.stdout)
}

/// Runs `reader-check` with `peer`. Returns how many stale reader slots it
/// cleared.
pub fn reader_check(peer: Peer, env: &TestEnv) -> Result<u64> {
    let out = peer.on("reader-check", env).run()?;
    crate::report::Kv::parse(&out.stdout).num("cleared")
}

/// `check-freelist` with `peer`.
pub fn check_freelist(peer: Peer, env: &TestEnv) -> Result<FreelistReport> {
    let out = peer.on("check-freelist", env).run()?;
    FreelistReport::parse(&out.stdout).map_err(|e| e.context(format!("`{}`", out.label)))
}

/// Runs `check-freelist` with every auditor of the pair. They must agree.
///
/// Also checks that `stat`, which reports LMDB's own counters, matches
/// the page walk. Returns the C report.
pub fn audit(pair: &Pair, env: &TestEnv) -> Result<FreelistReport> {
    let mut reports = Vec::new();
    for peer in pair.auditors() {
        reports.push((peer, check_freelist(peer, env)?));
    }
    let (_, c) = &reports[0];
    for (peer, r) in &reports[1..] {
        ensure!(
            (
                r.txnid,
                r.last_pgno,
                r.pages_free,
                r.pages_freedb,
                r.pages_tree
            ) == (
                c.txnid,
                c.last_pgno,
                c.pages_free,
                c.pages_freedb,
                c.pages_tree
            ) && r.dbs == c.dbs,
            "check-freelist of {peer} disagrees with C:\n{r:#?}\nC: {c:#?}"
        );
    }
    ensure!(c.pages_leaked == 0, "leaked pages: {c:#?}");
    let st = stat(pair.reader, env)?;
    ensure!(
        st.free_pages == c.pages_free,
        "stat free_pages {} != check-freelist {}",
        st.free_pages,
        c.pages_free
    );
    for walked in c.dbs.iter() {
        let s = st.db(&walked.name)?;
        ensure!(
            (
                s.depth,
                s.branch_pages,
                s.leaf_pages,
                s.overflow_pages,
                s.entries
            ) == (
                walked.depth,
                walked.branch_pages,
                walked.leaf_pages,
                walked.overflow_pages,
                walked.entries
            ),
            "stat of {} {s:?} differs from the page walk {walked:?}",
            walked.name
        );
    }
    log(format_args!(
        "audit {}: txnid {} pages {} = 2 meta + {} free DB + {} free + {} tree",
        env.path().display(),
        c.txnid,
        c.pages_total,
        c.pages_freedb,
        c.pages_free,
        c.pages_tree
    ));
    Ok(reports.swap_remove(0).1)
}

/// Runs `drop <db>` with `peer`, with `--delete` if `delete`. Returns its
/// report: `dropped db=.. delete=.. entries=.. pages=..`.
pub fn drop_db(peer: Peer, env: &TestEnv, db: &str, delete: bool) -> Result<crate::report::Kv> {
    let mut cmd = peer.on("drop", env).arg(db);
    if delete {
        cmd = cmd.arg("--delete");
    }
    Ok(crate::report::Kv::parse(&cmd.run()?.stdout))
}

/// `ds` verifies with every peer of `peers`.
fn verify_by(peers: &[Peer], env: &TestEnv, ds: &DataSet) -> Result<()> {
    for peer in peers {
        ds.verify(*peer, env)?;
    }
    Ok(())
}

/// The writer fills `ds`. The writer, the reader and C verify it.
fn fill_verify(
    pair: &Pair,
    env: &TestEnv,
    ds: &DataSet,
    fill_extra: &[&str],
) -> Result<WriteReport> {
    let filled = ds.fill(pair.writer, env, fill_extra)?;
    for peer in pair.verifiers() {
        let v = ds.verify(peer, env)?;
        ensure!(
            v.entries == filled.entries,
            "{peer} verified {} entries of {}, fill reported {}",
            v.entries,
            ds.db,
            filled.entries
        );
    }
    Ok(filled)
}

/// Checks that both peers print the same `dump --all`. Returns it.
fn same_dump(pair: &Pair, env: &TestEnv) -> Result<String> {
    let w = dump_all(pair.writer, env)?;
    let r = dump_all(pair.reader, env)?;
    ensure!(
        w == r,
        "dump --all differs between {} and {}",
        pair.writer,
        pair.reader
    );
    Ok(w)
}

fn subdbs(report: &FreelistReport, db: &str) -> Result<u64> {
    report
        .db(db)?
        .subdbs
        .ok_or_else(|| Error::new("check-freelist line without subdbs="))
}

// ---- Scenarios ---------------------------------------------------------------------

/// A new environment: page size, meta pages, lock file size, empty stats,
/// as seen by the reader and by `mdb_stat -e`.
pub fn create_stat(pair: Pair) -> Result<()> {
    let env = pair.env()?;
    let c = create(pair.writer, &env, 64 * MIB)?;
    let layout = tools::c_layout_for(pair.format)?;
    ensure!(c.last_txnid == 0, "new env has txnid {}", c.last_txnid);
    if let Some(ps) = pair.page_size {
        ensure!(c.psize == ps, "page size {}, asked for {ps}", c.psize);
    }
    // The limit is 511 in 0.9. In 1.0 it depends on the page size.
    // `layout_dump10` measures it for some page sizes. For the others it
    // is `me_nodemax - 56` (DUAL_FORMAT.md §1).
    let maxkeysize = match (pair.format, pair.page_size) {
        (Format::V09, _) => 511,
        (Format::V10, None) => layout.get("mdb_env_get_maxkeysize(os_page_size)")? as u32,
        (Format::V10, Some(ps)) => layout
            .get(&format!("mdb_env_get_maxkeysize({ps})"))
            .map_or((((ps - 24) / 2) & !1) - 2 - 56, |k| k as u32),
    };
    ensure!(c.maxkeysize == maxkeysize, "maxkeysize {}", c.maxkeysize);
    ensure!(c.mapsize == 64 * MIB, "mapsize {}", c.mapsize);

    // A new data file is exactly the two meta pages. A 0.9 file on Windows
    // is as long as its map, because C 0.9 and rlmdb extend it to the map
    // size there.
    let data_len = std::fs::metadata(env.data_file())?.len();
    let want = if cfg!(windows) && pair.format == Format::V09 {
        64 * MIB
    } else {
        2 * u64::from(c.psize)
    };
    ensure!(
        data_len == want,
        "new data file is {data_len} bytes, psize {}",
        c.psize
    );
    // The lock file is the reader table: header + maxreaders slots.
    let lock_len = std::fs::metadata(env.lock_file())?.len();
    let want = layout.get("offsetof(MDB_txninfo.mti_readers)")?
        + 126 * layout.get("sizeof(MDB_reader)")?;
    ensure!(
        lock_len == want,
        "lock file is {lock_len} bytes, expected {want}"
    );

    for peer in pair.peers() {
        let st = stat(peer, &env)?;
        ensure!(st.psize == c.psize, "{peer}: psize {}", st.psize);
        ensure!(
            (st.last_pgno, st.last_txnid, st.maxreaders, st.free_pages) == (1, 0, 126, 0),
            "{peer}: unexpected stat of an empty env: {st:?}"
        );
        ensure!(
            st.maxkeysize == maxkeysize,
            "{peer}: maxkeysize {}",
            st.maxkeysize
        );
        let main = st.db("-")?;
        ensure!(
            main.entries == 0 && main.depth == 0 && main.flags == Some(0),
            "{peer}: main DB {main:?}"
        );
    }
    let ms = tools::mdb_stat(&env, &["-e"])?;
    let e = ms.env.as_ref().ok_or_else(|| Error::new("no env info"))?;
    ensure!(
        (
            e.page_size,
            e.pages_used,
            e.last_txnid,
            e.map_size,
            e.max_readers
        ) == (c.psize, 2, 0, 64 * MIB, 126),
        "mdb_stat -e: {e:?}"
    );
    ensure!(
        ms.db(None).map(|d| d.entries) == Some(0),
        "mdb_stat main DB: {:?}",
        ms.dbs
    );
    Ok(())
}

/// The main DB, filled in several transactions.
pub fn fill_verify_plain(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    let ds = DataSet::new("-", pair.scaled(3000), 11);
    let per_txn = pair.scaled(700);
    let filled = fill_verify(&pair, &env, &ds, &["--per-txn", &per_txn.to_string()])?;
    // 5 at every page size.
    let txns = ds.count.div_ceil(per_txn);
    ensure!(
        filled.txns == u64::from(txns),
        "fill used {} txns, not {txns}",
        filled.txns
    );
    audit(&pair, &env)?;
    Ok(())
}

/// Several named DBs of different kinds in one environment. Both peers
/// print the same dump and stats.
pub fn fill_verify_named(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    let sets = [
        DataSet::new("plain", pair.scaled(1500), 1),
        DataSet::new("dups", pair.scaled(800), 2).with(&["--dupsort", "--dups", "6"]),
        DataSet::new("big", pair.scaled(60), 3).with(&["--big", "40000"]),
        DataSet::new("ik", pair.scaled(500), 4).with(&["--intkey"]),
    ];
    for ds in &sets {
        fill_verify(&pair, &env, ds, &[])?;
    }
    same_dump(&pair, &env)?;
    let w = stat(pair.writer, &env)?;
    let r = stat(pair.reader, &env)?;
    ensure!(w.dbs == r.dbs, "stat differs:\n{w:#?}\n{r:#?}");
    ensure!(
        r.db("-")?.entries == 4,
        "main DB holds {} records",
        r.db("-")?.entries
    );
    audit(&pair, &env)?;
    Ok(())
}

/// `MDB_INTEGERKEY` (8-byte keys), with and without overflow values.
pub fn fill_verify_intkey(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ik", pair.scaled(4000), 5).with(&["--intkey"]),
        &["--per-txn", &pair.scaled_arg(1000)],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ik_big", pair.scaled(90), 6).with(&["--intkey", "--big", "30000"]),
        &[],
    )?;
    audit(&pair, &env)?;
    Ok(())
}

/// `MDB_REVERSEKEY`, also written with `MDB_RESERVE`.
pub fn fill_verify_revkey(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("rk", pair.scaled(3000), 7).with(&["--revkey"]),
        &[],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("rk_res", pair.scaled(500), 8).with(&["--revkey", "--valsize", "200"]),
        &["--reserve"],
    )?;
    audit(&pair, &env)?;
    Ok(())
}

/// `MDB_DUPSORT`: values in sub-pages, values in sub-DBs, `MDB_REVERSEDUP`.
pub fn fill_verify_dupsort(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ds", pair.scaled(1500), 9).with(&["--dupsort", "--dups", "8"]),
        &["--per-txn", &pair.scaled_arg(400)],
    )?;
    // Each key has up to 1500 values, at 4 KiB pages, of up to 40 bytes.
    // They are stored in sub-DBs.
    let dups = pair.scaled_arg(1500);
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ds_sub", 30, 10).with(&["--dupsort", "--dups", &dups, "--valsize", "40"]),
        &[],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ds_rev", pair.scaled(300), 11).with(&["--revdup", "--dups", "10"]),
        &[],
    )?;
    let a = audit(&pair, &env)?;
    ensure!(subdbs(&a, "ds_sub")? > 0, "ds_sub has no sub-DBs");
    ensure!(a.db("ds")?.subpages.unwrap_or(0) > 0, "ds has no sub-pages");
    Ok(())
}

/// `MDB_DUPFIXED`: `P_LEAF2` sub-pages and sub-DBs, and `MDB_GET_MULTIPLE`.
///
/// The items have 1 to 3 bytes. They are filled and then partly deleted.
/// With 1-byte items, `mp_upper` of a `P_LEAF2` page or sub-page lies past
/// its end. Both page audits must accept that.
pub fn fill_verify_dupfixed(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    let dups = pair.subdb_dups(2000, 16).to_string();
    fill_verify(
        &pair,
        &env,
        &DataSet::new("df", 40, 12).with(&["--dupfixed", "--dups", &dups, "--valsize", "16"]),
        &[],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("df_small", pair.scaled(500), 13).with(&[
            "--dupfixed",
            "--dups",
            "5",
            "--valsize",
            "8",
        ]),
        &[],
    )?;
    for size in [1u32, 2, 3] {
        // A 1-byte item has 256 values. At 256-byte pages they need
        // sub-DBs.
        let dups = if size == 1 {
            256
        } else {
            pair.subdb_dups(1000, size)
        };
        let ds = DataSet::new(&format!("df{size}"), 20, 40 + size).with(&[
            "--dupfixed",
            "--dups",
            &dups.to_string(),
            "--valsize",
            &size.to_string(),
        ]);
        fill_verify(&pair, &env, &ds, &[])?;
        ds.delete(pair.writer, &env, 3, &[])?;
        for peer in pair.verifiers() {
            ds.after_delete(3).verify(peer, &env)?;
        }
    }
    let a = audit(&pair, &env)?;
    ensure!(subdbs(&a, "df")? > 0, "df has no sub-DBs");
    ensure!(
        a.db("df1")?.subpages.unwrap_or(0) + subdbs(&a, "df1")? > 0,
        "df1 has no duplicates"
    );
    Ok(())
}

/// `MDB_INTEGERDUP` with 8-byte and 4-byte values.
pub fn fill_verify_intdup(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("id8", 60, 14).with(&["--intdup", "--dups", &pair.scaled_arg(1500)]),
        &[],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("id4", pair.scaled(300), 15).with(&[
            "--intdup",
            "--valsize",
            "4",
            "--dups",
            "20",
        ]),
        &[],
    )?;
    audit(&pair, &env)?;
    Ok(())
}

/// Values on overflow pages: one-page, many-page, written with `MDB_RESERVE`.
pub fn fill_verify_overflow(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 512 * MIB)?;
    let big = pair.overflowing(20000).to_string();
    let f = fill_verify(
        &pair,
        &env,
        &DataSet::new("ov", pair.scaled(300), 16).with(&["--big", &big]),
        &["--per-txn", &pair.scaled_arg(50)],
    )?;
    ensure!(
        f.kv.num::<u64>("overflow_pages")? > 0,
        "no overflow pages: {:?}",
        f.kv
    );
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ov_huge", pair.scaled(12), 17).with(&["--big", "300000"]),
        &[],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ov_res", pair.scaled(100), 18).with(&["--big", "9000"]),
        &["--reserve"],
    )?;
    audit(&pair, &env)?;
    Ok(())
}

/// Sorted bulk loads with `MDB_APPEND` / `MDB_APPENDDUP`.
pub fn fill_verify_append(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ap", pair.scaled(6000), 19),
        &["--append", "--per-txn", &pair.scaled_arg(2000)],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ap_dups", pair.scaled(400), 20).with(&["--dupsort", "--dups", "20"]),
        &["--append"],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ap_ik", pair.scaled(3000), 21).with(&["--intkey"]),
        &["--append"],
    )?;
    fill_verify(
        &pair,
        &env,
        &DataSet::new("ap_df", 50, 22).with(&["--dupfixed", "--dups", &pair.scaled_arg(800)]),
        &["--append"],
    )?;
    audit(&pair, &env)?;
    Ok(())
}

/// Deleting keys, single duplicates and overflow values, then everything.
pub fn delete_verify(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    let deldf_dups = pair.scaled_arg(1500);
    let sets = [
        (DataSet::new("del", pair.scaled(3000), 23), 3),
        (
            DataSet::new("deld", pair.scaled(600), 24).with(&["--dupsort", "--dups", "30"]),
            4,
        ),
        (
            DataSet::new("delbig", pair.scaled(200), 25).with(&["--big", "20000"]),
            2,
        ),
        (
            DataSet::new("deldf", 40, 26).with(&["--dupfixed", "--dups", &deldf_dups]),
            3,
        ),
    ];
    let per_txn = pair.scaled_arg(100);
    for (ds, every) in &sets {
        ds.fill(pair.writer, &env, &[])?;
        ds.delete(pair.writer, &env, *every, &["--per-txn", &per_txn])?;
        for peer in pair.peers() {
            ds.after_delete(*every).verify(peer, &env)?;
        }
    }
    audit(&pair, &env)?;

    // Delete what is left of "del": an empty but existing DB.
    let (del, every) = &sets[0];
    del.after_delete(*every).delete(pair.writer, &env, 1, &[])?;
    for peer in pair.peers() {
        let v = del.after_delete(1).verify(peer, &env)?;
        ensure!(
            v.entries == 0 && v.absent == u64::from(del.count),
            "{peer}: {v:?}"
        );
    }
    let a = audit(&pair, &env)?;
    ensure!(a.pages_free > 0, "deleting freed no pages");
    Ok(())
}

/// Tells whether a copy failed because of `KNOWN_C_BUGS.md` row 34.
///
/// C 1.0's `mdb_env_set_pagesize` stores the page size in `me_os_psize`.
/// So a copy by a process that called it opens the destination with
/// `O_DIRECT`, on Linux and Android, and writes multiples of the page
/// size. On file systems that honour `O_DIRECT` that fails with `EINVAL`
/// when the page size is below the logical block size of the device.
///
/// On Windows C opens every copy target with `FILE_FLAG_NO_BUFFERING`. A
/// copy of pages below the sector size then fails with
/// `ERROR_INVALID_PARAMETER` (87).
///
/// Returns:
///
/// * `None`, with a SKIPPED note, when `out` is exactly that failure: the
///   C 1.0 peer on Linux, Android or Windows, a page size below 4 KiB, and
///   `mdb_env_copy2` failing with `EINVAL`, or with error 87 on Windows.
/// * `Some(out)` when the copy succeeded.
/// * The error otherwise.
pub fn copy_or_skip(
    copier: Peer,
    pair: &Pair,
    out: Output,
    scenario: &str,
) -> Result<Option<Output>> {
    let small_pages = pair.page_size.is_some_and(|ps| ps < 4096);
    // On Windows C opens every copy target with FILE_FLAG_NO_BUFFERING.
    // Writes of pages below the sector size then fail with
    // ERROR_INVALID_PARAMETER.
    let unbuffered_failure = if cfg!(windows) {
        out.stderr.contains("failed: 87") || out.stderr.contains("parameter is incorrect")
    } else {
        cfg!(any(target_os = "linux", target_os = "android"))
            && (out.stderr.contains("Invalid argument") || out.stderr.contains("failed: 22"))
    };
    if copier == Peer::C10
        && small_pages
        && !out.success()
        && out.stderr.contains("mdb_env_copy2")
        && unbuffered_failure
    {
        let how = if cfg!(windows) {
            "unbuffered"
        } else {
            "with O_DIRECT"
        };
        skipped(format_args!(
            "{scenario}: C 1.0 cannot copy {}-byte pages {how} (KNOWN_C_BUGS.md row 34): {}",
            pair.page_size.unwrap_or(0),
            out.label
        ));
        return Ok(None);
    }
    out.ok().map(Some)
}

/// [`copy_or_skip`] for C's `mdb_copy` tool.
///
/// On Windows C opens every copy target with `FILE_FLAG_NO_BUFFERING`
/// (`MDB_O_COPY`). So copies of 1.0 environments whose pages are smaller
/// than the sectors of the disk fail with `ERROR_INVALID_PARAMETER` (87).
/// Those of the tool fail too (`KNOWN_C_BUGS.md` row 34).
///
/// Returns `None`, with a SKIPPED note, for exactly that failure.
pub fn tool_copy_or_skip(pair: &Pair, out: Output, scenario: &str) -> Result<Option<Output>> {
    if cfg!(windows)
        && pair.format == Format::V10
        && pair.page_size.is_some_and(|ps| ps < 4096)
        && !out.success()
        && out.stderr.contains("copying failed, error 87 ")
    {
        skipped(format_args!(
            "{scenario}: C 1.0's mdb_copy cannot write {}-byte pages unbuffered \
             (KNOWN_C_BUGS.md row 34): {}",
            pair.page_size.unwrap_or(0),
            out.label
        ));
        return Ok(None);
    }
    out.ok().map(Some)
}

/// `copy` and `copy --compact` by the peers and by `mdb_copy [-c]`.
///
/// The copies have the same content and valid page usage. Compacted
/// copies have no free pages.
pub fn copy_dump_equal(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    let sets = [
        DataSet::new("plain", pair.scaled(2000), 27),
        DataSet::new("dups", pair.scaled(300), 28).with(&["--dupsort", "--dups", "40"]),
        DataSet::new("big", pair.scaled(80), 29).with(&["--big", "25000"]),
    ];
    for ds in &sets {
        ds.fill(pair.writer, &env, &[])?;
        ds.delete(pair.writer, &env, 5, &[])?; // leave free pages behind
    }
    let original = dump_all(pair.reader, &env)?;
    let orig_audit = audit(&pair, &env)?;
    let orig_tool_dump = tools::mdb_dump(&env, &["-a"])?;

    // The copies' targets are on the disk (`TestEnv::derived_on_disk`).
    let mut targets: Vec<(&TestEnv, bool)> = Vec::new();
    let copy = env.derived_on_disk("copy")?;
    let out = pair.writer.on("copy", &env).arg(copy.path()).output()?;
    if copy_or_skip(pair.writer, &pair, out, "copy_dump_equal")?.is_some() {
        targets.push((&copy, false));
    }
    let compact = env.derived_on_disk("compact")?;
    let compactor = pair.capable(pair.reader, "copy");
    let out = compactor
        .on("copy", &env)
        .arg(compact.path())
        .arg("--compact")
        .output()?;
    if copy_or_skip(compactor, &pair, out, "copy_dump_equal")?.is_some() {
        targets.push((&compact, true));
    }
    let tcopy = env.derived_on_disk("tcopy")?;
    let out = tools::mdb_copy_any_status(&env, &tcopy, false)?;
    if tool_copy_or_skip(&pair, out, "copy_dump_equal")?.is_some() {
        targets.push((&tcopy, false));
    }
    let tcompact = env.derived_on_disk("tcompact")?;
    let out = tools::mdb_copy_any_status(&env, &tcompact, true)?;
    if tool_copy_or_skip(&pair, out, "copy_dump_equal")?.is_some() {
        targets.push((&tcompact, true));
    }

    for (target, compacted) in targets {
        let what = target.path().display();
        ensure!(
            dump_all(pair.reader, target)? == original,
            "dump of {what} differs"
        );
        let tool_dump = tools::mdb_dump(target, &["-a"])?;
        ensure!(
            tool_dump
                .iter()
                .map(|d| (&d.name, &d.records))
                .eq(orig_tool_dump.iter().map(|d| (&d.name, &d.records))),
            "mdb_dump -a of {what} differs"
        );
        let a = audit(&pair, target)?;
        if compacted {
            ensure!(
                a.pages_free == 0 && a.pages_freedb == 0 && a.txnid == 1,
                "compacted copy {what}: {a:?}"
            );
            ensure!(
                a.last_pgno < orig_audit.last_pgno,
                "compaction did not shrink {what}"
            );
        } else {
            ensure!(
                (a.txnid, a.last_pgno, a.pages_free)
                    == (
                        orig_audit.txnid,
                        orig_audit.last_pgno,
                        orig_audit.pages_free
                    ),
                "plain copy {what}: {a:?}"
            );
        }
        for ds in &sets {
            ds.after_delete(5).verify(pair.reader, target)?;
        }
    }
    Ok(())
}

/// MVCC across processes.
///
/// A reader pins a snapshot. The writer deletes and rewrites the data and
/// commits many transactions. The pinned snapshot still shows the old
/// data, and its pages were not reused.
pub fn mvcc_hold_reader(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 1024 * MIB)?;
    let old = DataSet::new("data", pair.scaled(2000), 1);
    old.fill(pair.writer, &env, &[])?;

    let mut holder = pair
        .reader
        .on("hold-reader", &env)
        .args([hold_secs().as_str(), "--until-stdin"])
        .args(old.args())
        .spawn()?;
    let ready = HoldReady::parse(&holder.wait_ready()?)?;

    old.delete(pair.writer, &env, 1, &[])?;
    let new = DataSet::new("data", pair.scaled(2500), 2);
    new.fill(pair.writer, &env, &["--per-txn", &pair.scaled_arg(500)])?;
    let wl = pair
        .writer
        .on("writer-loop", &env)
        .args([
            "loop",
            &loop_secs().to_string(),
            "3",
            "--nosync",
            "--max-commits",
            "2000",
        ])
        .run()?;
    let wl = WriterLoopReport::parse(&wl.stdout)?;
    log(format_args!(
        "writer committed {} txns past the held snapshot {}",
        wl.commits, ready.txnid
    ));

    let table = readers(pair.writer, &env)?;
    let slots = table.of_pid(holder.pid());
    ensure!(
        slots.iter().any(|s| s.txnid == Some(ready.txnid)),
        "reader table does not show holder pid {} at txnid {}: {table:?}",
        holder.pid(),
        ready.txnid
    );
    new.verify(pair.writer, &env)?;
    // The free list is consistent while the snapshot is pinned, too.
    audit(&pair, &env)?;

    holder.release()?;
    let out = holder.finish()?.ok()?;
    ensure!(
        out.stdout
            .contains(&format!("verified db=data keys={} ", old.count)),
        "held snapshot did not verify the old data:\n{out}"
    );
    new.verify(pair.reader, &env)?;
    audit(&pair, &env)?;
    Ok(())
}

/// Two writer loops and reader loops of all three peers run concurrently
/// on one environment.
///
/// Each peer of the pair runs one writer loop. One is synced and one is
/// `--nosync`. Writers must exclude each other: no update of `#commits`
/// may be lost. Readers must always see consistent snapshots.
pub fn concurrent_writers_readers(pair: Pair) -> Result<()> {
    // The map has 1 GiB, so this is a `LargePermit` environment. On a
    // 2-vCPU machine a reader loop is preempted inside a read transaction
    // for up to half a second. The `--nosync` writer commits some 15 000
    // transactions per second meanwhile. The pages that those snapshots
    // pin filled a 512 MiB map (`MDB_MAP_FULL`) once in a dozen runs.
    let env = new_env(&pair, 1024 * MIB)?;
    let secs = loop_secs();
    pair.writer
        .on("writer-loop", &env)
        .args(["loop", "0", "1"])
        .run()?;

    let reader_secs = (secs + 0.5).to_string();
    let mut rl = Vec::new();
    // Reader loops of all three peers: the two of the pair and the other
    // one.
    let mut loopers = pair.peers();
    loopers.extend(pair.others());
    for peer in loopers {
        let mut p = peer
            .on("reader-loop", &env)
            .args(["loop", reader_secs.as_str()])
            .spawn()?;
        p.wait_ready()?;
        rl.push((peer, p));
    }
    let w1 = pair
        .writer
        .on("writer-loop", &env)
        .args(["loop", &secs.to_string(), "11", "--nosync"])
        .spawn()?;
    let w2 = pair
        .capable(pair.reader, "writer-loop")
        .on("writer-loop", &env)
        .args(["loop", &secs.to_string(), "12"])
        .spawn()?;
    let w1 = WriterLoopReport::parse(&w1.finish()?.ok()?.stdout)?;
    let w2 = WriterLoopReport::parse(&w2.finish()?.ok()?.stdout)?;
    for (peer, p) in rl {
        finish_reader_loop(peer, p)?;
    }
    log(format_args!("writers: {w1:?} {w2:?}"));
    ensure!(w1.commits > 0 && w2.commits > 0, "a writer did not commit");
    // 1 commit by the initial loop, then every commit of both writers.
    let last = w1.last_commit.max(w2.last_commit);
    ensure!(
        last == 1 + w1.commits + w2.commits,
        "#commits is {last}, but the writers committed 1 + {} + {}",
        w1.commits,
        w2.commits
    );
    for peer in pair.peers() {
        peer.on("reader-loop", &env).args(["loop", "0"]).run()?;
    }
    audit(&pair, &env)?;
    Ok(())
}

/// `MDB_WRITEMAP`: both peers write through their maps.
///
/// The scenario runs these steps:
///
/// 1. The writer fills a database with the flag. That extends the data
///    file to the map size, except for 1.0 files on Windows.
/// 2. A reader of the other peer pins that snapshot.
/// 3. Writer loops of both peers run with the flag at the same time, next
///    to reader loops of all three peers.
///
/// Then it checks:
///
/// * The pinned snapshot still holds the old data. No page it reaches was
///   written through either map.
/// * The loops counted every commit.
/// * The free list accounts for every page.
///
/// On OpenBSD, which keeps maps apart from what descriptors write, this
/// only works if every writer writes through its map.
pub fn write_map_writers(pair: Pair) -> Result<()> {
    const MAP: u64 = 1024 * MIB;
    let small = pair
        .page_size
        .is_some_and(|ps| (ps as usize) < crate::scope::os_page_size());
    if small && pair.peers().contains(&Peer::C10) {
        skipped(format_args!(
            "write_map_writers: C 1.0 cannot commit with MDB_WRITEMAP on pages \
             smaller than the OS's that it was asked for (KNOWN_C_BUGS.md row 85)"
        ));
        return Ok(());
    }
    let env = new_env(&pair, MAP)?;
    let wm = ["--writemap"];
    let old = DataSet::new("data", pair.scaled(1500), 5);
    old.fill(pair.writer, &env, &wm)?;
    // The flag sets the data file to the map size on Unix, and for 0.9
    // files on Windows. C 0.9 does that on Windows also without the flag.
    // A 1.0 file on Windows grows with the pages written, as with the
    // reserved section of C 1.0.
    if !cfg!(windows) || pair.format == Format::V09 {
        let len = std::fs::metadata(env.data_file())?.len();
        ensure!(
            len >= MAP,
            "data file is {len} bytes after a write with MDB_WRITEMAP, the map {MAP}"
        );
    }
    let mut holder = pair
        .reader
        .on("hold-reader", &env)
        .args([hold_secs().as_str(), "--until-stdin"])
        .args(old.args())
        .spawn()?;
    holder.wait_ready()?;
    old.delete(pair.writer, &env, 1, &wm)?;

    pair.writer
        .on("writer-loop", &env)
        .args(["loop", "0", "1", "--writemap"])
        .run()?;
    let secs = loop_secs();
    let reader_secs = (secs + 0.5).to_string();
    let mut rl = Vec::new();
    let mut loopers = pair.peers();
    loopers.extend(pair.others());
    for peer in loopers {
        let mut p = peer
            .on("reader-loop", &env)
            .args(["loop", reader_secs.as_str()])
            .spawn()?;
        p.wait_ready()?;
        rl.push((peer, p));
    }
    let w1 = pair
        .writer
        .on("writer-loop", &env)
        .args(["loop", &secs.to_string(), "21", "--nosync", "--writemap"])
        .args(["--max-commits", "1000"])
        .spawn()?;
    let w2 = pair
        .capable(pair.reader, "writer-loop")
        .on("writer-loop", &env)
        .args(["loop", &secs.to_string(), "22", "--writemap"])
        .args(["--max-commits", "1000"])
        .spawn()?;
    let w1 = WriterLoopReport::parse(&w1.finish()?.ok()?.stdout)?;
    let w2 = WriterLoopReport::parse(&w2.finish()?.ok()?.stdout)?;
    for (peer, p) in rl {
        finish_reader_loop(peer, p)?;
    }
    log(format_args!("writers with MDB_WRITEMAP: {w1:?} {w2:?}"));
    ensure!(w1.commits > 0 && w2.commits > 0, "a writer did not commit");
    let last = w1.last_commit.max(w2.last_commit);
    ensure!(
        last == 1 + w1.commits + w2.commits,
        "#commits is {last}, but the writers committed 1 + {} + {}",
        w1.commits,
        w2.commits
    );
    holder.release()?;
    let out = holder.finish()?.ok()?;
    ensure!(
        out.stdout
            .contains(&format!("verified db=data keys={} ", old.count)),
        "held snapshot did not verify the old data:\n{out}"
    );
    for peer in pair.peers() {
        peer.on("reader-loop", &env).args(["loop", "0"]).run()?;
    }
    audit(&pair, &env)?;
    Ok(())
}

/// After many commits, with nested transactions and aborts, the free list
/// accounts for every page, and `mdb_stat -ff` agrees with the walk.
pub fn freelist_after_writer_loop(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 512 * MIB)?;
    let secs = loop_secs().to_string();
    pair.writer
        .on("writer-loop", &env)
        .args(["fl", secs.as_str(), "7", "--nosync", "--keys", "3000"])
        .run()?;
    pair.writer
        .on("writer-loop", &env)
        .args(["fl", "0.3", "8"])
        .run()?;
    let a = audit(&pair, &env)?;
    ensure!(a.pages_free > 0, "no free pages after a writer loop: {a:?}");
    let ms = tools::mdb_stat(&env, &["-ff"])?;
    let fl = ms
        .freelist
        .ok_or_else(|| Error::new("mdb_stat -ff printed no freelist"))?;
    ensure!(
        fl.free_pages == a.pages_free,
        "mdb_stat free pages {} != walk {}",
        fl.free_pages,
        a.pages_free
    );
    ensure!(
        fl.transactions.iter().map(|t| t.1).sum::<u64>() == fl.free_pages,
        "mdb_stat -ff transactions do not add up: {fl:?}"
    );
    ensure!(
        fl.stat.entries == a.db("@free")?.entries,
        "mdb_stat free DB entries {} != walk {}",
        fl.stat.entries,
        a.db("@free")?.entries
    );
    for peer in pair.peers() {
        peer.on("reader-loop", &env).args(["fl", "0"]).run()?;
    }
    Ok(())
}

/// Nested transactions (see `nested-test` in README.md), twice.
pub fn nested_txns(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    for _ in 0..2 {
        pair.writer.on("nested-test", &env).run()?;
        for peer in pair.peers() {
            peer.on("nested-test", &env).arg("--check").run()?;
        }
        audit(&pair, &env)?;
    }
    Ok(())
}

/// `MDB_NOSUBDIR`: the data file and the `-lock` file lie side by side.
/// Copies do too.
pub fn nosubdir(pair: Pair) -> Result<()> {
    let env = pair.configure(TestEnv::new_nosubdir()?);
    create(pair.writer, &env, 64 * MIB)?;
    ensure!(
        env.data_file().is_file(),
        "no data file {}",
        env.data_file().display()
    );
    ensure!(
        env.lock_file().is_file(),
        "no lock file {}",
        env.lock_file().display()
    );
    // `verify -` would count the record of the named DB in the main DB.
    let main = DataSet::new("plain", pair.scaled(1000), 31);
    let named = DataSet::new("named", pair.scaled(200), 32).with(&["--dupsort"]);
    fill_verify(&pair, &env, &main, &[])?;
    fill_verify(&pair, &env, &named, &[])?;
    audit(&pair, &env)?;
    // The target is on the disk, as every copy target
    // (`TestEnv::derived_on_disk`).
    let copy = env.derived_on_disk("copy.mdb")?;
    let out = pair
        .writer
        .on("copy", &env)
        .arg(copy.path())
        .arg("--compact")
        .output()?;
    if copy_or_skip(pair.writer, &pair, out, "nosubdir")?.is_some() {
        ensure!(copy.data_file().is_file(), "copy is not a file");
        main.verify(pair.reader, &copy)?;
        named.verify(pair.reader, &copy)?;
        audit(&pair, &copy)?;
    }
    let ms = tools::mdb_stat(&env, &["-e", "-a"])?;
    ensure!(
        ms.db(Some("named")).map(|d| d.entries)
            == Some(stat(pair.reader, &env)?.db("named")?.entries),
        "mdb_stat -n -a: {:?}",
        ms.dbs
    );
    Ok(())
}

/// `mdb_dump -a` of the writer's data, then `mdb_load` into a new
/// environment. The reader verifies the loaded data and sees the same
/// dump.
///
/// Upstream bug: `mdb_load` loses the flags (`dupsort=1`, …) of the
/// *first* database in its input. `readhdr()` parses them before the load
/// loop, whose first statement is `flags = 0;`. It has done so since
/// ITS#8662 of 2017, and the `mdb_load` of C 1.0 does too
/// (`KNOWN_C_BUGS.md` row 1). So the DB that sorts first here, `a_plain`,
/// has no flags. The tools are those of the pair's release.
pub fn dump_load_roundtrip(pair: Pair) -> Result<()> {
    let env = new_env(&pair, 256 * MIB)?;
    let sets = [
        DataSet::new("a_plain", pair.scaled(400), 33),
        DataSet::new("dups", pair.scaled(150), 34).with(&["--dupsort", "--dups", "7"]),
        DataSet::new("ik", pair.scaled(300), 35).with(&["--intkey"]),
        DataSet::new("fx", 40, 36).with(&[
            "--dupfixed",
            "--dups",
            &pair.scaled_arg(50),
            "--valsize",
            "8",
        ]),
    ];
    for ds in &sets {
        ds.fill(pair.writer, &env, &[])?;
    }
    let text = tools::mdb_dump_text(&env, &["-a"])?;
    let loaded = env.derived("loaded");
    tools::mdb_load(&loaded, &[], &text)?;
    for ds in &sets {
        ds.verify(pair.reader, &loaded)?;
    }
    ensure!(
        dump_all(pair.reader, &loaded)? == dump_all(pair.reader, &env)?,
        "loaded environment dumps differently"
    );
    audit(&pair, &loaded)?;
    Ok(())
}

/// The databases written by the upstream `mtest*` programs are valid for
/// the reader, and it dumps them like C does.
///
/// The programs write random data, use `MDB_FIXEDMAP`, named and DUPSORT
/// DBs, and delete through cursors. For 1.0 these are C 1.0's `mtest` to
/// `mtest5`, at 1 KiB pages. `mtest_enc*`, whose files are encrypted, and
/// `mtest_remap` are not among them.
pub fn mtest_databases(pair: Pair) -> Result<()> {
    for name in bins::MTESTS {
        let env = pair.configure(TestEnv::with_name("testdb")?);
        tools::run_mtest_in(pair.format, name, env.root())?;
        let a = audit(&pair, &env)?;
        ensure!(
            dump_all(pair.reader, &env)? == dump_all(pair.reference(), &env)?,
            "{name}: dump differs between {} and {}",
            pair.reader,
            pair.reference()
        );
        log(format_args!(
            "{name}: {} pages, {} trees",
            a.pages_total,
            a.dbs.len()
        ));
    }
    Ok(())
}

/// The data generator (`gen`) is the same in both peers, and matches the
/// pinned vectors of README.md.
pub fn gen_vectors(pair: Pair) -> Result<()> {
    for (args, pinned) in GEN_VECTORS {
        let pinned = &host_order(args, pinned);
        let mut outs: Vec<Output> = Vec::new();
        for peer in pair.peers() {
            outs.push(peer.cmd("gen").args(args.split_whitespace()).run()?);
        }
        for out in &outs {
            ensure!(
                out.stdout == *pinned,
                "`{}` printed\n{}expected\n{pinned}",
                out.label,
                out.stdout
            );
        }
    }
    for flags in [
        "",
        "--intkey",
        "--revkey --valsize 7",
        "--dupsort --dups 9 --valsize 30",
        "--dupfixed --dups 4",
        "--intdup --dups 6",
        "--intdup --dups 6 --valsize 4",
        "--big 70",
    ] {
        for i in [0u32, 1, 2, 3, 99, 4_000_000_000] {
            let args = format!("123456 {i} {flags}");
            let outs = pair
                .peers()
                .into_iter()
                .map(|p| {
                    p.cmd("gen")
                        .args(args.split_whitespace())
                        .run()
                        .map(|o| o.stdout)
                })
                .collect::<Result<Vec<_>>>()?;
            if outs.iter().any(|o| *o != outs[0]) {
                bail!("gen {args} differs between peers: {outs:?}");
            }
        }
    }
    Ok(())
}

/// A [`GEN_VECTORS`] output as `gen` prints it on this host.
///
/// The vectors are those of a little-endian host. The keys of `--intkey`
/// and the values of `--intdup` are native integers, so on a big-endian
/// host their bytes are reversed.
pub fn host_order(args: &str, pinned: &str) -> String {
    let native = |name: &str| {
        (name == "key" && args.contains("--intkey"))
            || (name.starts_with("value") && args.contains("--intdup"))
    };
    let mut out = String::new();
    for line in pinned.lines() {
        match line.split_once('=') {
            Some((name, hex)) if cfg!(target_endian = "big") && native(name) => {
                let reversed: String = (0..hex.len())
                    .step_by(2)
                    .rev()
                    .map(|i| &hex[i..i + 2])
                    .collect();
                out.push_str(&format!("{name}={reversed}\n"));
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// `gen` arguments and the exact output on a little-endian host. See
/// README.md, "Test vectors", and [`host_order`].
pub const GEN_VECTORS: &[(&str, &str)] = &[
    (
        "1 0",
        "key=39326361326630652e30\nndups=1\nvalue0=514e28b7f465b9a16a9e786e4f450980185dc406ec814c72a8b88bf89b74a851\n",
    ),
    (
        "7 42",
        "key=32316132376264622e3432\nndups=1\nvalue0=d2b5b8bf5eaa37a60e00deee47a807cd8b85a4e27eb43f6365c6214b7b7f5b3c\n",
    ),
    (
        "1 3 --intkey",
        "key=03000000d3de81ed\nndups=1\nvalue0=971e996436a3a7374ab28f4c85fc2539b91560a4940e827d6e0ac4326c88da86\n",
    ),
    (
        "9 7 --dupfixed --dups 3 --valsize 12",
        "key=34633335623464652e37\nndups=3\nvalue0=533a22b44701441bf41bcea5\nvalue1=533a22b5970b438dd36bef5d\nvalue2=533a22b65d1ee65a0c759f65\n",
    ),
    (
        "3 4 --intdup --dups 3",
        "key=31336463313039642e34\nndups=3\nvalue0=000000005e89d359\nvalue1=010000005f89d359\nvalue2=020000005c89d359\n",
    ),
    (
        "2 6 --big 40 --valsize 10",
        "key=66316536393130372e36\nndups=1\nvalue0=b74b1b2a890bc28ddb6257896e9c479884131aa5a2794e188c9ac940122d151471c04c2b03245b8b\n",
    ),
];

// ---- The scenario list -------------------------------------------------------------

/// The scenarios of the platform suite, at the OS page size. The suite is
/// `$RLMDB_TEST_SCOPE=platform`, see [`crate::scope`].
///
/// They are:
///
/// * The scenarios about the reader table, the lock file, the writer lock
///   and concurrency. These depend on the platform.
/// * A smoke set of the generic ones, for the file I/O paths: a fill of
///   several kinds of DBs, deletes, copies by the peers and `mdb_copy`,
///   the dump and load of the C tools, and a full map.
///
/// The others run in the full scope only. That is the Linux x86-64 CI, the
/// nightly runs and `scripts/check-all.sh`.
pub const PLATFORM_SCENARIOS: &[&str] = &[
    // The reader table, the lock file, the writer lock, concurrency.
    "create_stat",
    "readers_list",
    "notls_readers",
    "reader_creates_lock_file",
    "stale_reader_cleared_by_reader",
    "stale_reader_cleared_by_mdb_stat",
    "reader_loop_during_nested",
    "killed_writer",
    "concurrent_writers_readers",
    "write_map_writers",
    "mvcc_hold_reader",
    "two_phase_commit",
    // Smoke set of the generic scenarios.
    "fill_verify_named",
    "delete_verify",
    "copy_dump_equal",
    "dump_load_roundtrip",
    "map_full",
];

/// Why scenario `name` does not run for `pair` in this run, or `None` if
/// it does.
///
/// In the platform suite ([`crate::scope::platform`]) these do not run:
///
/// * every scenario that is not in [`PLATFORM_SCENARIOS`],
/// * every scenario at a page size of its own (`pagesize10.rs`).
pub fn outside_scope(name: &str, pair: &Pair) -> Option<String> {
    if !crate::scope::platform() {
        return None;
    }
    let what = if pair.page_size.is_some() {
        "a page size other than the OS's"
    } else if !PLATFORM_SCENARIOS.contains(&name) {
        "not in the platform suite"
    } else {
        return None;
    };
    Some(format!(
        "{what}: full scope only (${}=platform)",
        crate::scope::SCOPE_VAR
    ))
}

/// Calls `$callback!` with `$args` and the names of all scenarios.
///
/// This is the one list of scenarios. Add new ones here.
#[doc(hidden)]
#[macro_export]
macro_rules! __scenario_list {
    ($callback:ident ! ( $($args:tt)* )) => {
        $crate::$callback! { $($args)*
            create_stat
            fill_verify_plain
            fill_verify_named
            fill_verify_intkey
            fill_verify_revkey
            fill_verify_dupsort
            fill_verify_dupfixed
            fill_verify_intdup
            fill_verify_overflow
            fill_verify_append
            delete_verify
            alternating_writers
            delete_heavy
            drop_clear_dbs
            copy_cross
            map_full
            killed_writer
            same_writes_same_pages
            copy_dump_equal
            mvcc_hold_reader
            concurrent_writers_readers
            write_map_writers
            freelist_after_writer_loop
            readers_list
            nested_txns
            nosubdir
            dump_load_roundtrip
            mtest_databases
            gen_vectors
            stale_reader_cleared_by_reader
            stale_reader_cleared_by_mdb_stat
            reader_creates_lock_file
            reader_loop_during_nested
            notls_readers
            two_phase_commit
            prev_snapshot
        }
    };
}

/// Instantiates every scenario as a `#[test]` for one (writer, reader)
/// pair.
///
/// The environments are LMDB 0.9 ones unless a format is given. For
/// LMDB 1.0 a page size may follow:
///
/// ```ignore
/// interop::scenario_tests!(interop::Peer::C, interop::Peer::Rust);
/// interop::scenario_tests!(interop::Peer::C10, interop::Peer::Rust, interop::Format::V10);
/// interop::scenario_tests!(interop::Peer::C10, interop::Peer::Rust, interop::Format::V10, 1024);
/// ```
#[macro_export]
macro_rules! scenario_tests {
    ($writer:expr, $reader:expr $(,)?) => {
        $crate::__scenario_list!(__scenario_tests_impl!(
            ($crate::scenarios::Pair::new($writer, $reader))
        ));
    };
    ($writer:expr, $reader:expr, $format:expr $(,)?) => {
        $crate::__scenario_list!(__scenario_tests_impl!(
            ($crate::scenarios::Pair::with_format($writer, $reader, $format))
        ));
    };
    ($writer:expr, $reader:expr, $format:expr, $page_size:expr $(,)?) => {
        $crate::__scenario_list!(__scenario_tests_impl!(
            ($crate::scenarios::Pair::with_format($writer, $reader, $format)
                .with_page_size($page_size))
        ));
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __scenario_tests_impl {
    (($pair:expr) $($name:ident)*) => {
        $(
            #[test]
            fn $name() {
                $crate::register_rpeer(option_env!("CARGO_BIN_EXE_rpeer"));
                $crate::register_target_tmpdir(option_env!("CARGO_TARGET_TMPDIR"));
                let pair = $pair;
                if let Some(why) = $crate::scenarios::outside_scope(stringify!($name), &pair) {
                    $crate::scenarios::skipped(format_args!(
                        "scenario {} ({}): {why}",
                        stringify!($name),
                        pair
                    ));
                    return;
                }
                if let Some(why) = pair.unavailable() {
                    $crate::scenarios::skipped(format_args!(
                        "scenario {} ({}): {why}",
                        stringify!($name),
                        pair
                    ));
                    return;
                }
                match $crate::scenarios::$name(pair) {
                    Ok(()) => {}
                    // A peer lacks a command the scenario cannot do without.
                    Err(e) if e.is_not_implemented() => $crate::scenarios::skipped(format_args!(
                        "scenario {} ({}): {}",
                        stringify!($name),
                        pair,
                        e.message().lines().next().unwrap_or_default()
                    )),
                    Err(e) => panic!("scenario {} ({}) failed: {}", stringify!($name), pair, e),
                }
            }
        )*
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __scenario_table {
    (() $($name:ident)*) => {
        /// Every scenario by name, for tools that want to run them by hand.
        pub const ALL: &[(&str, fn(Pair) -> Result<()>)] = &[
            $((stringify!($name), $name as fn(Pair) -> Result<()>)),*
        ];
    };
}

crate::__scenario_list!(__scenario_table!(()));

#[cfg(test)]
mod tests {
    use super::{ALL, PLATFORM_SCENARIOS};

    /// Every scenario of the platform suite exists. A renamed one would
    /// leave the suite without telling.
    #[test]
    fn platform_scenarios_exist() {
        for name in PLATFORM_SCENARIOS {
            assert!(
                ALL.iter().any(|(n, _)| n == name),
                "PLATFORM_SCENARIOS names {name}, which is not a scenario"
            );
        }
    }
}
