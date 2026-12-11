//! I/O errors during commit, spill and copy leave the environment as C
//! leaves it.
//!
//! # What is checked
//!
//! * A failed data page write (`mdb_page_flush`) or sync fails the commit.
//!   The transaction is aborted, no meta page is written, `mti_txnid` is
//!   unchanged and the environment stays usable. C does not set
//!   `MDB_FATAL_ERROR` there.
//! * A failed meta page write (`mdb_env_write_meta`) sets
//!   `MDB_FATAL_ERROR`. Every later transaction fails with `MDB_PANIC`.
//!   After a re-open the environment shows the last good snapshot.
//! * A sync that fails after the meta page reached the file does the same.
//!   On macOS that is the `F_FULLFSYNC` after the write. C returns the
//!   error and keeps the page (`KNOWN_C_BUGS.md` row 41). Here the old
//!   txnid is written back over the page. So a plain copy that another
//!   handle or process takes before the re-open shows the last good
//!   snapshot too.
//! * A read-only handle of another process reads the published snapshot,
//!   txnid 0, when it begins a read transaction in one of these states:
//!
//!   * The first commit of an environment is in flight. Its meta page is
//!     in the file and `mti_txnid` is still 0.
//!   * That commit failed and left its meta page.
//!
//!   C's read-only handles take the newest meta page while `mti_txnid` is
//!   0, which is the page of that commit (`KNOWN_C_BUGS.md` row 45).
//! * A failed spill write fails the operation. The transaction can only be
//!   aborted (`MDB_BAD_TXN`).
//! * `copy_to_fd` into a broken pipe, or into `/dev/full` on Linux,
//!   reports the error and changes nothing.
//!
//! # How the errors are made
//!
//! The write errors are made by replacing the descriptors of the
//! environment with read-only ones (`dup2`). That makes `pwrite` fail with
//! `EBADF`. The originals are put back afterwards.
//!
//! A failed sync after a meta page write that worked is injected with
//! `Environment::fail_next_meta_sync`. On macOS it is also made real: a
//! write-only `/dev/null` takes the write and refuses the `F_FULLFSYNC`.
//! `Environment::after_next_meta_write` stops a commit at that point.
//!
//! # Unix only
//!
//! Windows has no `dup2` over a handle that another part of the process
//! holds. So the writes of the environment cannot be made to fail from
//! outside. The test of the injected failed sync checks that the commit
//! grew the data file, and the file of a 0.9 environment there is
//! preallocated to its map size. `not_on_windows` says so in the test
//! output there.

/// Prints why this file has no tests on Windows. It writes to stderr
/// directly, which libtest does not capture.
#[cfg(windows)]
#[test]
fn not_on_windows() {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "NOTE: robust_io_errors skipped on Windows: the write errors are made with dup2() on \
         the environment's POSIX descriptors"
    );
}

#[cfg(unix)]
mod common;

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

#[cfg(unix)]
use rlmdb::{Dbi, Environment, EnvironmentFlags, Format, MdbError, Transaction, WriteFlags};

/// Every test runs on an LMDB 0.9 environment and on an LMDB 1.0 one with
/// 1 KiB pages.
#[cfg(unix)]
const FORMATS: [Format; 2] = [Format::V09, Format::V10];

#[cfg(unix)]
fn open(path: &Path, flags: EnvironmentFlags, format: Format) -> Environment {
    let mut b = Environment::builder();
    b.map_size(64 << 20).flags(flags).format(format);
    if format == Format::V10 && !path.join("data.mdb").exists() {
        b.page_size(1024);
    }
    b.open(path).unwrap()
}

#[cfg(unix)]
fn fill(env: &Environment, from: u32, n: u32) {
    let mut txn = env.begin_rw_txn().unwrap();
    for i in from..from + n {
        txn.put(
            Dbi::MAIN,
            format!("key{i:06}").as_bytes(),
            &[i as u8; 300],
            WriteFlags::empty(),
        )
        .unwrap();
    }
    txn.commit().unwrap();
}

#[cfg(unix)]
fn count(env: &Environment) -> usize {
    let txn = env.begin_ro_txn().unwrap();
    let mut c = txn.cursor(Dbi::MAIN).unwrap();
    let mut n = 0;
    while c.next().unwrap().is_some() {
        n += 1;
    }
    n
}

#[cfg(unix)]
fn mdb(e: rlmdb::Error) -> Option<MdbError> {
    match e {
        rlmdb::Error::Mdb(m) => Some(m),
        _ => None,
    }
}

/// Replaces descriptor `fd` until dropped, then puts the original back.
/// The replacement is a read-only descriptor of `/dev/null`, or another
/// file.
#[cfg(unix)]
struct BrokenFd {
    fd: i32,
    saved: i32,
}

#[cfg(unix)]
impl BrokenFd {
    fn new(fd: i32) -> BrokenFd {
        BrokenFd::with(fd, &File::open("/dev/null").unwrap())
    }

    /// Replaces `fd` with a duplicate of `file`.
    fn with(fd: i32, file: &File) -> BrokenFd {
        // SAFETY: These are plain descriptor calls. The descriptors are
        // ours or the environment's. `fd` stays open throughout, because
        // dup2 replaces it atomically. So the `File` of the environment
        // stays valid.
        unsafe {
            let saved = libc::dup(fd);
            assert!(saved >= 0);
            assert_eq!(libc::dup2(file.as_raw_fd(), fd), fd);
            BrokenFd { fd, saved }
        }
    }
}

#[cfg(unix)]
impl Drop for BrokenFd {
    fn drop(&mut self) {
        // SAFETY: These are plain descriptor calls, as in `with`. `fd` is
        // still open, and `saved` is ours and is closed exactly once.
        unsafe {
            assert_eq!(libc::dup2(self.saved, self.fd), self.fd);
            libc::close(self.saved);
        }
    }
}

/// The descriptor that the environment writes meta pages through
/// (`me_mfd`). It is the one descriptor of this process that is open
/// write-only on the data file.
#[cfg(unix)]
fn meta_fd(data: &Path) -> i32 {
    let md = std::fs::metadata(data).unwrap();
    let mut found = Vec::new();
    for fd in 0..4096 {
        // SAFETY: fstat and fcntl are harmless on any number. A failure
        // means that the number is not an open descriptor.
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &mut st) != 0 {
                continue;
            }
            if st.st_dev as u64 != md.dev() || st.st_ino as u64 != md.ino() {
                continue;
            }
            let fl = libc::fcntl(fd, libc::F_GETFL);
            if fl >= 0 && fl & libc::O_ACCMODE == libc::O_WRONLY {
                found.push(fd);
            }
        }
    }
    assert_eq!(
        found.len(),
        1,
        "write-only descriptors of {data:?}: {found:?}"
    );
    found[0]
}

#[cfg(unix)]
fn meta_bytes(dir: &Path, ps: usize) -> Vec<u8> {
    std::fs::read(dir.join("data.mdb")).unwrap()[..2 * ps].to_vec()
}

/// `mm_txnid` of meta pages 0 and 1 in the data file. These are the values
/// that the file holds, not those that the map of this process shows.
#[cfg(unix)]
fn file_txnids(dir: &Path, format: Format, ps: usize) -> [u64; 2] {
    let metas = meta_bytes(dir, ps);
    [0, 1].map(|i| {
        rlmdb::format::Meta::read_page_with_layout(&metas[i * ps..(i + 1) * ps], format.layout())
            .unwrap()
            .txnid
    })
}

/// Checks that the newest snapshot holds the keys `keys` (numbers, in
/// order) of [`fill`], with their values, and no others.
#[cfg(unix)]
fn assert_keys(env: &Environment, keys: impl IntoIterator<Item = u32>) {
    let txn = env.begin_ro_txn().unwrap();
    let mut c = txn.cursor(Dbi::MAIN).unwrap();
    for i in keys {
        let (k, v) = c.next().unwrap().expect("a key is missing");
        assert_eq!(k, format!("key{i:06}").as_bytes());
        assert_eq!(v, &[i as u8; 300][..]);
    }
    assert!(c.next().unwrap().is_none(), "unexpected keys");
}

/// The C page audit. It runs only for 0.9 environments here. The audit of
/// 1.0 ones is `cpeer10` in `interop`.
#[cfg(unix)]
fn audit(dir: &Path, format: Format) {
    if format != Format::V09 {
        return;
    }
    if let Some(c) = common::c_tools() {
        let out = c.peer(&["check-freelist", dir.to_str().unwrap()]);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    }
}

#[cfg(unix)]
#[test]
fn robust_failed_page_flush_aborts_the_commit() {
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), EnvironmentFlags::empty(), format);
        fill(&env, 0, 500);
        let before = meta_bytes(dir.path(), env.page_size());
        let txnid = env.info().unwrap().last_txnid;

        let mut txn = env.begin_rw_txn().unwrap();
        for i in 500..1500u32 {
            txn.put(
                Dbi::MAIN,
                format!("key{i:06}").as_bytes(),
                b"new",
                WriteFlags::empty(),
            )
            .unwrap();
        }
        {
            let _broken = BrokenFd::new(env.data_file().as_raw_fd());
            let err = txn.commit().unwrap_err();
            assert!(matches!(err, rlmdb::Error::Io(_)), "{err:?}");
        }
        // Nothing visible changed, and the environment is not hosed.
        assert_eq!(meta_bytes(dir.path(), env.page_size()), before);
        assert_eq!(env.info().unwrap().last_txnid, txnid);
        assert_eq!(count(&env), 500);
        fill(&env, 500, 100);
        assert_eq!(count(&env), 600);
        drop(env);
        audit(dir.path(), format);
        assert_eq!(
            count(&open(dir.path(), EnvironmentFlags::empty(), format)),
            600
        );
    }
}

#[cfg(unix)]
#[test]
fn robust_failed_meta_write_is_fatal() {
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), EnvironmentFlags::empty(), format);
        fill(&env, 0, 300);
        let txnid = env.info().unwrap().last_txnid;
        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(Dbi::MAIN, b"lost", b"value", WriteFlags::empty())
            .unwrap();
        {
            let _broken = BrokenFd::new(meta_fd(&dir.path().join("data.mdb")));
            assert!(txn.commit().is_err());
        }
        // MDB_FATAL_ERROR: every transaction fails with MDB_PANIC from now on.
        assert_eq!(mdb(env.begin_ro_txn().unwrap_err()), Some(MdbError::Panic));
        assert_eq!(mdb(env.begin_rw_txn().unwrap_err()), Some(MdbError::Panic));
        // The writer lock was released. Another environment handle can
        // write, after this one is closed.
        drop(env);
        audit(dir.path(), format);
        let env = open(dir.path(), EnvironmentFlags::empty(), format);
        assert_eq!(env.info().unwrap().last_txnid, txnid);
        assert_eq!(count(&env), 300);
        assert!(env
            .begin_ro_txn()
            .unwrap()
            .get(Dbi::MAIN, b"lost")
            .unwrap()
            .is_none());
        fill(&env, 300, 10);
        assert_eq!(count(&env), 310);
    }
}

/// How a helper process is told the format of the environment.
#[cfg(unix)]
fn format_tag(format: Format) -> &'static str {
    if format == Format::V10 {
        "1.0"
    } else {
        "0.9"
    }
}

/// The format [`format_tag`] gave `tag`.
#[cfg(unix)]
fn tag_format(tag: &str) -> Format {
    if tag == "1.0" {
        Format::V10
    } else {
        Format::V09
    }
}

/// The environment variables that give [`copy_process`] its job: the
/// environment, its format and the directory to copy it to.
#[cfg(unix)]
const COPY_SRC: &str = "RLMDB_TEST_COPY_SRC";
#[cfg(unix)]
const COPY_FORMAT: &str = "RLMDB_TEST_COPY_FORMAT";
#[cfg(unix)]
const COPY_DST: &str = "RLMDB_TEST_COPY_DST";

/// Run by [`copy_in_another_process`] as a second process. It makes a
/// plain copy of an environment that the test keeps open. With a lock
/// file, a process may open an environment only once.
#[cfg(unix)]
#[test]
#[ignore = "helper process of the other tests in this file"]
fn copy_process() {
    let Ok(src) = std::env::var(COPY_SRC) else {
        return;
    };
    let format = tag_format(&std::env::var(COPY_FORMAT).unwrap());
    let dst = PathBuf::from(std::env::var(COPY_DST).unwrap());
    let env = open(Path::new(&src), EnvironmentFlags::empty(), format);
    env.copy_to_path(dst, false).unwrap();
}

#[cfg(unix)]
fn copy_in_another_process(src: &Path, format: Format, dst: &Path) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "copy_process",
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(COPY_SRC, src)
        .env(COPY_FORMAT, format_tag(format))
        .env(COPY_DST, dst)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "copy process failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A sync that fails after the meta page reached the file is a failed meta
/// page write. On macOS that sync is the `F_FULLFSYNC` after the write.
/// Here the failure is injected after the write, on every platform.
///
/// The result is `MDB_FATAL_ERROR`, and the old txnid goes back into the
/// page. So the file holds no commit newer than the published one.
///
/// rlmdb once kept the page. A plain copy by another process then went
/// wrong. It pinned the published snapshot, cut the data at the last page
/// of that snapshot and kept the newer meta page, which named pages that
/// the copy lacked.
///
/// Without a lock file, the txnid that the handles of the file share stays
/// where it was. Another handle goes on reading, copying and writing.
#[cfg(unix)]
#[test]
fn robust_failed_meta_sync_is_fatal() {
    for format in FORMATS {
        for flags in [EnvironmentFlags::empty(), EnvironmentFlags::NO_LOCK] {
            failed_meta_sync(format, flags);
        }
    }
}

#[cfg(unix)]
fn failed_meta_sync(format: Format, flags: EnvironmentFlags) {
    let what = format!("{format:?} {flags:?}");
    let dir = common::tempdir();
    let env = open(dir.path(), flags, format);
    let ps = env.page_size();
    fill(&env, 0, 300);
    let txnid = env.info().unwrap().last_txnid as u64;
    let end = std::fs::metadata(dir.path().join("data.mdb"))
        .unwrap()
        .len();
    // The page the commit writes, and the old txnid it holds.
    let slot = ((txnid + 1) & 1) as usize;
    let old = file_txnids(dir.path(), format, ps)[slot];
    assert!(old < txnid, "{what}");
    let other = flags
        .contains(EnvironmentFlags::NO_LOCK)
        .then(|| open(dir.path(), flags, format));

    // A commit whose pages go past the snapshot's last page.
    let mut txn = env.begin_rw_txn().unwrap();
    for i in 300..2300u32 {
        txn.put(
            Dbi::MAIN,
            format!("key{i:06}").as_bytes(),
            &[i as u8; 300],
            WriteFlags::empty(),
        )
        .unwrap();
    }
    env.fail_next_meta_sync(libc::EIO);
    match txn.commit().unwrap_err() {
        rlmdb::Error::Io(e) => assert_eq!(e.raw_os_error(), Some(libc::EIO), "{what}"),
        e => panic!("{what}: {e:?}"),
    }
    assert!(
        std::fs::metadata(dir.path().join("data.mdb"))
            .unwrap()
            .len()
            > end,
        "{what}: the commit wrote no new pages"
    );
    // MDB_FATAL_ERROR: every transaction fails with MDB_PANIC from now on.
    assert_eq!(mdb(env.begin_ro_txn().unwrap_err()), Some(MdbError::Panic));
    assert_eq!(mdb(env.begin_rw_txn().unwrap_err()), Some(MdbError::Panic));
    // The page that was written has the old txnid again.
    let mut ids = file_txnids(dir.path(), format, ps);
    assert_eq!(ids[slot], old, "{what}");
    assert_eq!(ids[slot ^ 1], txnid, "{what}");

    // A plain copy taken now, by another handle (without a lock file) or
    // another process. Its newest meta page is the published snapshot,
    // whose pages it holds. The copy target is on the disk because of
    // `O_DIRECT`, see `common::disk_tempdir`.
    let copy = common::disk_tempdir();
    match &other {
        Some(other) => {
            assert_eq!(other.begin_ro_txn().unwrap().id(), txnid, "{what}");
            other.copy_to_path(copy.path(), false).unwrap();
        }
        None => copy_in_another_process(dir.path(), format, copy.path()),
    }
    {
        let copied = open(copy.path(), EnvironmentFlags::empty(), format);
        assert_eq!(copied.info().unwrap().last_txnid as u64, txnid, "{what}");
        assert_keys(&copied, 0..300);
    }
    // So is C's, byte for byte. That is C 0.9's. The C 1.0 tools are in
    // `interop`.
    //
    // Not on OpenBSD. The failed write and the write that put the old
    // data back were not invalidated there, and C does not do that
    // either. So what a map shows of that meta page there is stale. The
    // copy of C is taken from its map, and differs from ours in that page.
    if format == Format::V09 && flags.is_empty() && !cfg!(target_os = "openbsd") {
        if let Some(c) = common::c_tools() {
            let src = dir.path().to_str().unwrap();
            let theirs = c.run("mdb_copy", &[src], None).stdout;
            let ours = std::fs::read(copy.path().join("data.mdb")).unwrap();
            fn page(f: &[u8], at: usize, ps: usize) -> Option<&[u8]> {
                f.get(at..(at + ps).min(f.len()))
            }
            let differ: Vec<usize> = (0..theirs.len().max(ours.len()))
                .step_by(ps)
                .filter(|&at| page(&theirs, at, ps) != page(&ours, at, ps))
                .map(|at| at / ps)
                .collect();
            assert!(
                differ.is_empty(),
                "{what}: pages {differ:?} differ from C's copy ({} vs {} bytes)",
                theirs.len(),
                ours.len()
            );
        }
    }

    // The other handle writes on, from the published snapshot.
    let mut keys: Vec<u32> = (0..300).collect();
    if let Some(other) = &other {
        fill(other, 5000, 10);
        keys.extend(5000..5010);
        assert_keys(other, keys.iter().copied());
        ids = file_txnids(dir.path(), format, ps);
        assert_eq!(ids[slot], txnid + 1, "{what}");
    }
    let last = ids[0].max(ids[1]);
    drop(other);
    drop(env);
    audit(dir.path(), format);
    let env = open(dir.path(), flags, format);
    assert_eq!(env.info().unwrap().last_txnid as u64, last, "{what}");
    assert_keys(&env, keys.iter().copied());
    fill(&env, 6000, 10);
    keys.extend(6000..6010);
    assert_keys(&env, keys);
}

/// The environment variables that give [`read_process`] its job: the
/// environment and its format.
#[cfg(unix)]
const READ_SRC: &str = "RLMDB_TEST_READ_SRC";
#[cfg(unix)]
const READ_FORMAT: &str = "RLMDB_TEST_READ_FORMAT";

/// Run by [`read_in_another_process`] as a second process. It begins a
/// read transaction of a read-only handle, and prints its txnid and the
/// value of `key`.
#[cfg(unix)]
#[test]
#[ignore = "helper process of the other tests in this file"]
fn read_process() {
    let Ok(src) = std::env::var(READ_SRC) else {
        return;
    };
    let format = tag_format(&std::env::var(READ_FORMAT).unwrap());
    let env = open(Path::new(&src), EnvironmentFlags::READ_ONLY, format);
    let txn = env.begin_ro_txn().unwrap();
    let value = txn.get(Dbi::MAIN, b"key").unwrap().map(<[u8]>::to_vec);
    println!("read_process: txnid={} value={value:?}", txn.id());
}

/// What a read transaction of a read-only handle in another process sees
/// in `src`, as [`read_process`] prints it.
#[cfg(unix)]
fn read_in_another_process(src: &Path, format: Format) -> String {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "read_process",
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(READ_SRC, src)
        .env(READ_FORMAT, format_tag(format))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "read process failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
        .lines()
        .find_map(|l| l.split_once("read_process: ").map(|(_, r)| r.to_owned()))
        .unwrap_or_else(|| panic!("no result from the read process:\n{stdout}"))
}

/// Whether `mdb_dump` of C 0.9 shows `value` in `src`. `mdb_dump` makes a
/// read transaction of a read-only handle.
#[cfg(unix)]
fn c_dump_shows(c: &common::CTools, src: &Path, value: &[u8]) -> bool {
    let out = c.run("mdb_dump", &[src.to_str().unwrap()], None);
    let hex: String = value.iter().map(|b| format!("{b:02x}")).collect();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim() == hex)
}

/// The first commit of an environment, stopped after its meta page reached
/// the file. `mti_txnid` is still 0.
///
/// A read-only handle of another process reads the published snapshot,
/// which has txnid 0 and no data. It does not read the newest meta page,
/// which is that of the commit in flight. C 0.9 reads that one
/// (`KNOWN_C_BUGS.md` row 45).
///
/// The commit then fails at its sync, and the old txnid goes back into the
/// page.
///
/// Then the meta page of the commit is put back, as C leaves it after a
/// failed `F_FULLFSYNC` (row 41). The writer lock is free, and still no
/// reader of ours takes the page.
#[cfg(unix)]
#[test]
fn robust_read_only_reader_skips_unpublished_first_commit() {
    for format in FORMATS {
        let what = format!("{format:?}");
        let dir = common::tempdir();
        let src = dir.path().to_path_buf();
        let env = open(&src, EnvironmentFlags::empty(), format);
        let ps = env.page_size();
        assert_eq!(env.info().unwrap().last_txnid, 0, "{what}");
        let c = if format == Format::V09 {
            common::c_tools()
        } else {
            None
        };
        let published = "txnid=0 value=None";

        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(Dbi::MAIN, b"key", b"uncommitted", WriteFlags::empty())
            .unwrap();
        let (sent, seen) = std::sync::mpsc::channel();
        let path = src.clone();
        env.after_next_meta_write(move || {
            let page = meta_bytes(&path, ps)[ps..].to_vec();
            let rust = read_in_another_process(&path, format);
            let c = c.map(|c| c_dump_shows(c, &path, b"uncommitted"));
            sent.send((page, rust, c)).unwrap();
        });
        env.fail_next_meta_sync(libc::EIO);
        assert!(txn.commit().is_err(), "{what}");
        let (in_flight, rust, c_saw_it) = seen.recv().unwrap();
        let layout = format.layout();
        let in_flight_meta = rlmdb::format::Meta::read_page_with_layout(&in_flight, layout);
        assert_eq!(in_flight_meta.unwrap().txnid, 1, "{what}: not in flight");
        assert_eq!(rust, published, "{what}: commit in flight");
        // Not on OpenBSD. There the map of C still holds the meta page as
        // it was before the write. The writer invalidates it only after
        // the sync (`MDB_Invalidate`). So the fallback of C reads the
        // published snapshot too.
        if let Some(c_saw_it) = c_saw_it {
            if !cfg!(target_os = "openbsd") {
                assert!(c_saw_it, "C's read-only fallback no longer reads it");
            }
        }
        assert_eq!(file_txnids(&src, format, ps), [0, 0], "{what}");

        // C's leftover of such a failure: the commit's meta page.
        let data = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(src.join("data.mdb"))
            .unwrap();
        common::write_all_at(&data, &in_flight, ps as u64).unwrap();
        drop(data);
        assert_eq!(file_txnids(&src, format, ps), [0, 1], "{what}");
        assert_eq!(read_in_another_process(&src, format), published, "{what}");
        if let Some(c) = c {
            assert!(c_dump_shows(c, &src, b"uncommitted"));
        }
    }
}

/// The real `F_FULLFSYNC` after the meta page write fails. The meta
/// descriptor is replaced by a write-only `/dev/null`, which takes the
/// write and refuses the sync (`ENODEV`).
///
/// So the new page goes nowhere, and the file holds the old txnid either
/// way. The injected failure above covers that state.
#[cfg(unix)]
#[cfg(target_vendor = "apple")]
#[test]
fn robust_failed_full_fsync_is_fatal() {
    let null = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/null")
        .unwrap();
    if null.sync_data().is_ok() {
        // `sync_data` is F_FULLFSYNC on Apple systems.
        eprintln!("skipped: F_FULLFSYNC works on /dev/null here");
        return;
    }
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), EnvironmentFlags::empty(), format);
        fill(&env, 0, 300);
        let txnid = env.info().unwrap().last_txnid;
        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(Dbi::MAIN, b"lost", b"value", WriteFlags::empty())
            .unwrap();
        {
            let _broken = BrokenFd::with(meta_fd(&dir.path().join("data.mdb")), &null);
            let err = txn.commit().unwrap_err();
            assert!(matches!(err, rlmdb::Error::Io(_)), "{err:?}");
        }
        assert_eq!(mdb(env.begin_ro_txn().unwrap_err()), Some(MdbError::Panic));
        assert_eq!(mdb(env.begin_rw_txn().unwrap_err()), Some(MdbError::Panic));
        drop(env);
        audit(dir.path(), format);
        let env = open(dir.path(), EnvironmentFlags::empty(), format);
        assert_eq!(env.info().unwrap().last_txnid, txnid);
        assert_keys(&env, 0..300);
        fill(&env, 300, 10);
        assert_keys(&env, 0..310);
    }
}

#[cfg(unix)]
#[test]
fn robust_failed_spill_fails_the_transaction() {
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), EnvironmentFlags::NO_SYNC, format);
        fill(&env, 0, 200);
        env.set_dirty_limit(16);
        let mut txn = env.begin_rw_txn().unwrap();
        let failed = {
            let _broken = BrokenFd::new(env.data_file().as_raw_fd());
            (1000..20_000u32).find_map(|i| {
                txn.put(
                    Dbi::MAIN,
                    format!("key{i:06}").as_bytes(),
                    &[1; 500],
                    WriteFlags::empty(),
                )
                .err()
            })
        };
        let err = failed.expect("a spill must have failed");
        assert!(matches!(err, rlmdb::Error::Io(_)), "{err:?}");
        // The transaction is unusable now (C: MDB_TXN_ERROR).
        assert_eq!(
            mdb(txn
                .put(Dbi::MAIN, b"x", b"y", WriteFlags::empty())
                .unwrap_err()),
            Some(MdbError::BadTxn)
        );
        assert_eq!(mdb(txn.commit().unwrap_err()), Some(MdbError::BadTxn));
        assert_eq!(count(&env), 200);
        fill(&env, 200, 50);
        assert_eq!(count(&env), 250);
        drop(env);
        audit(dir.path(), format);
    }
}

#[cfg(unix)]
#[test]
fn robust_failed_copy_changes_nothing() {
    for format in FORMATS {
        let dir = common::tempdir();
        let env = open(dir.path(), EnvironmentFlags::NO_SYNC, format);
        fill(&env, 0, 400);
        for compact in [false, true] {
            // A pipe whose reader is gone: EPIPE. SIGPIPE is ignored in
            // Rust programs.
            let mut fds = [0; 2];
            // SAFETY: pipe() fills two descriptors that we then own.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            // SAFETY: both descriptors are ours and owned once.
            let (r, w) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
            drop(r);
            let err = env
                .copy_to_fd(std::os::fd::AsFd::as_fd(&w), compact)
                .unwrap_err();
            assert!(matches!(err, rlmdb::Error::Io(_)), "{err:?}");
            #[cfg(target_os = "linux")]
            {
                let full = std::fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/full")
                    .unwrap();
                let err = env
                    .copy_to_fd(std::os::fd::AsFd::as_fd(&full), compact)
                    .unwrap_err();
                match err {
                    rlmdb::Error::Io(e) => assert_eq!(e.raw_os_error(), Some(libc::ENOSPC)),
                    e => panic!("{e:?}"),
                }
            }
            // A read-only descriptor: EBADF.
            let ro = File::open(dir.path().join("data.mdb")).unwrap();
            assert!(env
                .copy_to_fd(std::os::fd::AsFd::as_fd(&ro), compact)
                .is_err());
        }
        // The environment is untouched: no reader slot is left behind, and
        // writes work.
        assert!(env.reader_list().unwrap().iter().all(|r| r.txnid.is_none()));
        fill(&env, 400, 10);
        assert_eq!(count(&env), 410);
        // A copy target: on the disk (`O_DIRECT`, see `common::disk_tempdir`).
        let target = common::disk_tempdir();
        env.copy_to_path(target.path(), true).unwrap();
        assert_eq!(
            count(&open(target.path(), EnvironmentFlags::NO_SYNC, format)),
            410
        );
    }
}
