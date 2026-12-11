//! `EnvironmentFlags::WRITE_MAP` (`MDB_WRITEMAP`) through the Rust API.
//!
//! The dirty pages of a write transaction are pages of a writable map.
//! The data file is extended to the map size and never shortened.
//!
//! What the flag changes through the API is as in C (`mdb.c`
//! `mdb_txn_begin`, `mdb_env_open`, `mdb_env_set_flags`):
//!
//! * Nested transactions are refused with `MDB_BAD_TXN`, the code of C
//!   0.9.
//! * The flag cannot be changed on an open environment.
//! * A read-only open drops it.
//!
//! The pages themselves are checked against C elsewhere:
//!
//! * In lock step with C 0.9 and C 1.0 writing with the flag:
//!   `diff_write_map` in `write_differential.rs` and `diff10_write_map` in
//!   `interop/tests/write_differential10.rs`.
//! * With C and Rust processes that write one environment through their
//!   maps: the interop scenario `write_map_writers`.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rlmdb::{
    DatabaseFlags, Dbi, Environment, EnvironmentFlags, Error, Format, MdbError, Transaction,
    WriteFlags,
};

fn try_open(
    path: &Path,
    format: Format,
    page_size: Option<usize>,
    map_size: usize,
    flags: EnvironmentFlags,
) -> rlmdb::Result<Environment> {
    let mut b = Environment::builder();
    b.map_size(map_size).max_dbs(4).format(format).flags(flags);
    if let Some(ps) = page_size {
        b.page_size(ps);
    }
    b.open(path)
}

fn open(
    path: &Path,
    format: Format,
    page_size: Option<usize>,
    flags: EnvironmentFlags,
) -> Environment {
    try_open(path, format, page_size, 16 << 20, flags).unwrap()
}

fn is_bad_txn(e: &Error) -> bool {
    matches!(e, Error::Mdb(MdbError::BadTxn))
}

fn value(i: usize, len: usize) -> Vec<u8> {
    let mut v = format!("v{i:05}-").into_bytes();
    v.resize(len, b'a' + (i % 26) as u8);
    v
}

fn file_len(dir: &Path) -> u64 {
    std::fs::metadata(dir.join("data.mdb")).unwrap().len()
}

/// Whether opening with `WRITE_MAP` sets the data file to the map size,
/// as C does.
///
/// It does on Unix, with `ftruncate`. It also does for 0.9 files on
/// Windows. C 0.9 sets those to the map size with `SetEndOfFile`, also
/// without the flag. A 1.0 file on Windows grows with the pages written,
/// as with the reserved section of C 1.0.
fn extended_to_map(format: Format) -> bool {
    !cfg!(windows) || format == Format::V09
}

/// Whether opening without `WRITE_MAP` leaves the data file shorter than
/// the map. That is so everywhere except for 0.9 files on Windows.
fn plain_shorter_than_map(format: Format) -> bool {
    !cfg!(windows) || format == Format::V10
}

/// The same work for both environments:
///
/// * puts, with overflow values and an `MDB_RESERVE` put among them,
/// * deletes,
/// * a dropped database,
/// * a map resize,
/// * a transaction that spills because of a low dirty limit. With the
///   flag only 0.9 spills. It takes the pages that became dirty last, as
///   C 0.9 does.
/// * an aborted transaction.
///
/// With `write_map`, every write transaction also tries a nested one,
/// which must be refused without changing anything.
fn workload(env: &Environment, write_map: bool) {
    let try_child = |txn: &mut rlmdb::RwTxn<'_>| {
        if write_map {
            let e = txn.begin_nested_txn().map(|_| ()).unwrap_err();
            assert!(is_bad_txn(&e), "begin_nested_txn: {e:?}");
        }
    };

    let mut txn = env.begin_rw_txn().unwrap();
    try_child(&mut txn);
    let plain = txn.create_db(Some("plain"), DatabaseFlags::CREATE).unwrap();
    let dups = txn
        .create_db(
            Some("dups"),
            DatabaseFlags::CREATE | DatabaseFlags::DUP_SORT,
        )
        .unwrap();
    for i in 0..1500 {
        let len = if i % 40 == 0 { 3000 + i } else { 20 + i % 90 };
        txn.put(
            plain,
            format!("k{i:05}").as_bytes(),
            &value(i, len),
            WriteFlags::empty(),
        )
        .unwrap();
    }
    txn.reserve(plain, b"reserved", 5000, WriteFlags::empty())
        .unwrap()
        .copy_from_slice(&value(7, 5000));
    try_child(&mut txn);
    for k in 0..20 {
        for d in 0..30 {
            txn.put(
                dups,
                format!("d{k:02}").as_bytes(),
                format!("x{d:03}").as_bytes(),
                WriteFlags::empty(),
            )
            .unwrap();
        }
    }
    txn.commit().unwrap();

    let mut txn = env.begin_rw_txn().unwrap();
    for i in (0..1500).step_by(3) {
        assert!(txn.del(plain, format!("k{i:05}").as_bytes(), None).unwrap());
    }
    try_child(&mut txn);
    for i in (1..1500).step_by(40) {
        txn.put(
            plain,
            format!("k{i:05}").as_bytes(),
            &value(i, 5000),
            WriteFlags::empty(),
        )
        .unwrap();
    }
    txn.commit().unwrap();

    env.set_map_size(32 << 20).unwrap();

    // Deep trees of small pages need more room per operation.
    env.set_dirty_limit(if env.page_size() < 4096 { 256 } else { 16 });
    let mut txn = env.begin_rw_txn().unwrap();
    for i in 1500..4000 {
        txn.put(
            plain,
            format!("k{i:05}").as_bytes(),
            &value(i, 30 + i % 200),
            WriteFlags::empty(),
        )
        .unwrap();
    }
    for i in (1600..3900).step_by(7) {
        assert!(txn.del(plain, format!("k{i:05}").as_bytes(), None).unwrap());
    }
    try_child(&mut txn);
    txn.drop_db(dups).unwrap();
    txn.commit().unwrap();

    let mut txn = env.begin_rw_txn().unwrap();
    txn.put(plain, b"aborted", b"x", WriteFlags::empty())
        .unwrap();
    try_child(&mut txn);
    txn.abort();
}

/// Runs [`workload`] with and without `WRITE_MAP` and returns the
/// directories of the two environments. `extra` flags are set on both.
///
/// It checks these:
///
/// * Both hold the same data.
/// * The data file with the flag is as long as its map, 32 MiB after the
///   resize. This holds where C sets it to the map size, see
///   [`extended_to_map`].
/// * A later open of it without the flag reads the same.
fn both(
    format: Format,
    page_size: Option<usize>,
    extra: EnvironmentFlags,
) -> (tempfile::TempDir, tempfile::TempDir) {
    let (wm, plain) = (common::tempdir(), common::tempdir());
    let contents = |env: &Environment| {
        let txn = env.begin_ro_txn().unwrap();
        let db = txn.open_db(Some("plain")).unwrap();
        assert!(txn.open_db(Some("dups")).is_err(), "dups was dropped");
        common::walk_forward(&txn, db)
    };
    let with = {
        let env = open(
            wm.path(),
            format,
            page_size,
            EnvironmentFlags::WRITE_MAP | extra,
        );
        assert!(env.flags().contains(EnvironmentFlags::WRITE_MAP));
        workload(&env, true);
        contents(&env)
    };
    let without = {
        let env = open(plain.path(), format, page_size, extra);
        workload(&env, false);
        contents(&env)
    };
    assert_eq!(with.len(), without.len(), "{format:?}");
    assert!(with == without, "{format:?}: the contents differ");
    if extended_to_map(format) {
        assert_eq!(
            file_len(wm.path()),
            32 << 20,
            "{format:?}: data file length"
        );
    }
    let env = open(wm.path(), format, None, EnvironmentFlags::READ_ONLY);
    assert_eq!(contents(&env), without);
    (wm, plain)
}

#[test]
fn write_map_v09() {
    let (wm, _plain) = both(Format::V09, None, EnvironmentFlags::NO_SYNC);
    let c = require_c!();
    let p = wm.path().to_str().unwrap();
    c.peer_ok(&["check-freelist", p]);
    let env = open(wm.path(), Format::V09, None, EnvironmentFlags::READ_ONLY);
    let txn = env.begin_ro_txn().unwrap();
    let db = txn.open_db(Some("plain")).unwrap();
    assert_eq!(
        c.dump(wm.path(), Some("plain")),
        common::walk_forward(&txn, db)
    );
}

/// LMDB 1.0, also with pages smaller than the OS's and every commit
/// synced.
///
/// The `msync` of the meta page then starts on an OS page. C 1.0 fails
/// there, see `KNOWN_C_BUGS.md` row 85.
#[test]
fn write_map_v10() {
    both(Format::V10, None, EnvironmentFlags::NO_SYNC);
    both(Format::V10, Some(1024), EnvironmentFlags::empty());
    both(Format::V10, Some(256), EnvironmentFlags::MAP_ASYNC);
}

/// With the flag the data file is extended to the map size, and never
/// shortened.
///
/// It is extended when the environment is opened and when the map grows.
/// C's `ftruncate` would shorten it, see `KNOWN_C_BUGS.md` row 57. Without
/// the flag the file keeps its length.
///
/// A 1.0 file on Windows grows with the pages written instead, see
/// [`extended_to_map`]. It is never shortened either.
#[test]
fn file_is_extended_never_shortened() {
    for format in [Format::V09, Format::V10] {
        let dir = common::tempdir();
        let fill = |env: &Environment, from: usize| {
            let mut txn = env.begin_rw_txn().unwrap();
            let db = txn.open_db(None).unwrap();
            for i in from..from + 200 {
                txn.put(
                    db,
                    format!("k{i:05}").as_bytes(),
                    &value(i, 100),
                    WriteFlags::empty(),
                )
                .unwrap();
            }
            txn.commit().unwrap();
        };
        let env = open(dir.path(), format, None, EnvironmentFlags::NO_SYNC);
        fill(&env, 0);
        drop(env);
        let short = file_len(dir.path());
        if plain_shorter_than_map(format) {
            assert!(short < 16 << 20, "{format:?}: {short}");
        } else {
            assert_eq!(short, 16 << 20, "{format:?}");
        }
        // The file is as long as the map where C extends it, and it never
        // gets shorter.
        let mut last = short;
        let mut check = |map: u64| {
            let len = file_len(dir.path());
            if extended_to_map(format) {
                assert_eq!(len, map.max(last), "{format:?}");
            } else {
                assert!(len >= last, "{format:?}: {len} < {last}");
            }
            last = len;
        };

        let env = open(dir.path(), format, None, EnvironmentFlags::WRITE_MAP);
        check(16 << 20);
        env.set_map_size(24 << 20).unwrap();
        check(24 << 20);
        fill(&env, 200);
        check(24 << 20);
        // A smaller map: the file keeps its length.
        env.set_map_size(20 << 20).unwrap();
        check(20 << 20);
        fill(&env, 400);
        drop(env);
        let env = try_open(
            dir.path(),
            format,
            None,
            8 << 20,
            EnvironmentFlags::WRITE_MAP,
        )
        .unwrap();
        assert_eq!(env.map_size(), 8 << 20);
        check(8 << 20);
        fill(&env, 600);
        drop(env);

        let env = open(dir.path(), format, None, EnvironmentFlags::READ_ONLY);
        let txn = env.begin_ro_txn().unwrap();
        let db = txn.open_db(None).unwrap();
        assert_eq!(txn.stat(db).unwrap().entries, 800, "{format:?}");
    }
}

/// Read transactions of other threads keep their snapshots while a write
/// transaction writes through the map.
///
/// The write transaction commits, aborts and spills. Every read
/// transaction sees the values of one generation only. One held from the
/// start sees the first generation to the end.
#[test]
fn readers_keep_their_snapshots() {
    const KEYS: usize = 400;
    let key = |i: usize| format!("key{i:04}").into_bytes();
    let gen_value = |g: usize, i: usize| {
        let len = if i % 50 == 0 { 3000 } else { 60 };
        let mut v = format!("g{g:04}-").into_bytes();
        v.resize(len, b'a' + (i % 26) as u8);
        v
    };
    let gen_of = |v: &[u8]| -> usize { std::str::from_utf8(&v[1..5]).unwrap().parse().unwrap() };
    for format in [Format::V09, Format::V10] {
        let dir = common::tempdir();
        let env = Arc::new(open(
            dir.path(),
            format,
            None,
            EnvironmentFlags::WRITE_MAP | EnvironmentFlags::NO_SYNC,
        ));
        env.set_dirty_limit(32);
        let db: Dbi = {
            let mut txn = env.begin_rw_txn().unwrap();
            let db = txn.open_db(None).unwrap();
            for i in 0..KEYS {
                txn.put(db, &key(i), &gen_value(0, i), WriteFlags::empty())
                    .unwrap();
            }
            txn.commit().unwrap();
            db
        };
        let held = env.begin_ro_txn().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let (env, stop) = (Arc::clone(&env), Arc::clone(&stop));
                std::thread::spawn(move || {
                    let mut seen = 0;
                    while !stop.load(Ordering::Relaxed) {
                        let txn = env.begin_ro_txn().unwrap();
                        let pairs = common::walk_forward(&txn, db);
                        assert_eq!(pairs.len(), KEYS);
                        let g = gen_of(&pairs[0].1);
                        for (i, (k, v)) in pairs.iter().enumerate() {
                            assert_eq!(k, &key(i));
                            assert_eq!(v, &gen_value(g, i), "{format:?}");
                        }
                        seen += 1;
                    }
                    seen
                })
            })
            .collect();
        for g in 1..60 {
            let mut txn = env.begin_rw_txn().unwrap();
            for i in 0..KEYS {
                txn.put(db, &key(i), &gen_value(g, i), WriteFlags::empty())
                    .unwrap();
            }
            if g % 5 == 0 {
                // Written through the map, then given up.
                for i in 0..KEYS {
                    txn.put(db, &key(i), &gen_value(9999, i), WriteFlags::empty())
                        .unwrap();
                }
                txn.abort();
            } else {
                txn.commit().unwrap();
            }
        }
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            assert!(r.join().unwrap() > 0);
        }
        for (i, (k, v)) in common::walk_forward(&held, db).iter().enumerate() {
            assert_eq!((k, v), (&key(i), &gen_value(0, i)), "{format:?}");
        }
        drop(held);
        let txn = env.begin_ro_txn().unwrap();
        assert_eq!(gen_of(txn.get(db, &key(0)).unwrap().unwrap()), 59);
    }
}

/// A failed sync of the meta page that was written through the map.
///
/// These things must happen:
///
/// * The commit fails.
/// * The environment is unusable in this process (`MDB_PANIC`).
/// * The page in the map is put back. So the next open finds the commit
///   before it, as without the flag. See `KNOWN_C_BUGS.md` row 41.
#[test]
fn failed_meta_sync_is_fatal() {
    for format in [Format::V09, Format::V10] {
        let dir = common::tempdir();
        let env = open(dir.path(), format, None, EnvironmentFlags::WRITE_MAP);
        let db = env.create_db(None, DatabaseFlags::empty()).unwrap();
        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(db, b"a", b"1", WriteFlags::empty()).unwrap();
        txn.commit().unwrap();
        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(db, b"b", b"2", WriteFlags::empty()).unwrap();
        env.fail_next_meta_sync(libc::EIO);
        let e = txn.commit().unwrap_err();
        assert_eq!(e.to_err_code(), libc::EIO, "{format:?}: {e:?}");
        assert!(matches!(
            env.begin_rw_txn(),
            Err(Error::Mdb(MdbError::Panic))
        ));
        drop(env);
        let env = open(dir.path(), format, None, EnvironmentFlags::WRITE_MAP);
        let txn = env.begin_ro_txn().unwrap();
        assert_eq!(txn.get(db, b"a").unwrap(), Some(&b"1"[..]));
        assert_eq!(txn.get(db, b"b").unwrap(), None, "{format:?}");
    }
}

#[test]
fn nested_transactions_are_refused_with_write_map() {
    let dir = common::tempdir();
    for format in [Format::V09, Format::V10] {
        let path = dir.path().join(format!("{format:?}"));
        std::fs::create_dir(&path).unwrap();
        let env = open(&path, format, None, EnvironmentFlags::WRITE_MAP);
        let mut txn = env.begin_rw_txn().unwrap();
        let db = txn.open_db(None).unwrap();
        txn.put(db, b"a", b"1", WriteFlags::empty()).unwrap();
        let e = txn.begin_nested_txn().map(|_| ()).unwrap_err();
        assert!(is_bad_txn(&e), "{format:?}: {e:?}");
        // The parent is untouched and commits.
        txn.put(db, b"b", b"2", WriteFlags::empty()).unwrap();
        txn.commit().unwrap();
        let txn = env.begin_ro_txn().unwrap();
        assert_eq!(txn.get(db, b"a").unwrap(), Some(&b"1"[..]));
        assert_eq!(txn.get(db, b"b").unwrap(), Some(&b"2"[..]));
        drop(txn);

        // Without the flag, the same environment allows them.
        drop(env);
        let env = open(&path, format, None, EnvironmentFlags::empty());
        let mut txn = env.begin_rw_txn().unwrap();
        let mut child = txn.begin_nested_txn().unwrap();
        child.put(db, b"c", b"3", WriteFlags::empty()).unwrap();
        child.commit().unwrap();
        txn.commit().unwrap();
    }
}

#[test]
fn write_map_flag_as_c_reports_it() {
    let dir = common::tempdir();
    let env = open(dir.path(), Format::V09, None, EnvironmentFlags::WRITE_MAP);
    let flags = env.flags();
    assert!(flags.contains(EnvironmentFlags::WRITE_MAP), "{flags:?}");
    // mdb_env_set_flags: MDB_WRITEMAP is not one of the changeable flags.
    for on in [false, true] {
        let e = env.set_flags(EnvironmentFlags::WRITE_MAP, on).unwrap_err();
        assert_eq!(e.to_err_code(), libc::EINVAL, "{e:?}");
    }
    assert_eq!(env.flags(), flags);
    // MAP_ASYNC can be changed. Commits then flush the map
    // asynchronously. mdb_env_sync works with it either way.
    env.set_flags(EnvironmentFlags::MAP_ASYNC, true).unwrap();
    assert!(env.flags().contains(EnvironmentFlags::MAP_ASYNC));
    env.sync(false).unwrap();
    env.sync(true).unwrap();
    env.create_db(None, DatabaseFlags::empty()).unwrap();
    drop(env);

    // A read-only open silently drops it, as C does.
    let env = open(
        dir.path(),
        Format::V09,
        None,
        EnvironmentFlags::WRITE_MAP | EnvironmentFlags::READ_ONLY,
    );
    let flags = env.flags();
    assert!(!flags.contains(EnvironmentFlags::WRITE_MAP), "{flags:?}");
    assert!(flags.contains(EnvironmentFlags::READ_ONLY), "{flags:?}");
    env.begin_ro_txn().unwrap();
}
