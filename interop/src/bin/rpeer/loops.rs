//! Long-running commands for cross-process concurrency tests (the
//! counterpart of `c/cpeer_loops.c`).
//!
//! * `hold-reader` pins a snapshot (a read transaction) for a while: MVCC.
//! * `hold-env` keeps the environment open without a read transaction.
//! * `hold-writer` holds the writer lock: an open write transaction.
//! * `prepare` holds a transaction between the two phases of the two-phase
//!   commit of LMDB 1.0.
//! * `rollback` takes a commit back.
//! * `reader-loop` repeatedly opens read transactions and checks invariants
//!   that every committed state of `writer-loop` satisfies.
//! * `writer-loop` commits many small random write transactions, with
//!   nested transactions and aborts mixed in.
//! * `formats-loop` (rpeer only) runs both loops in one process on an
//!   LMDB 0.9 and an LMDB 1.0 environment at once.
//!
//! writer-loop data (README.md), in DB `<db>` (or the main DB):
//!
//! ```text
//! "w%06u" (r)   -> "r:v:len:" + SplitMix64 filler (seeded r << 32 ^ v), len bytes
//! "#count"      -> decimal number of "w" keys
//! "#dups"       -> decimal number of values in the dups DB
//! "#commits"    -> decimal number of committed loop transactions
//! ```
//!
//! and in the DUPSORT DB `<db>.dups` (`dups` for the main DB):
//! `"d%04u" (r) -> t: u64 LE, fmix32(lo32(t) ^ hi32(t) ^ r): u32 LE`.

use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use rlmdb::{
    CursorOp, DatabaseFlags, Dbi, Environment, Format, MdbError, RoTxn, RwTxn, Transaction,
    WriteFlags,
};

use crate::args::{
    found, now_seconds, parse_seconds, parse_u64, show, sleep_seconds, strtoull10, Check,
    CmdResult, Fail, Opts, EXIT_MISMATCH,
};
use crate::data::{fill_in_txn, verify_in_txn};
use crate::dataset::{fmix32, splitmix64, splitmix_fill};

// ---- hold-reader ---------------------------------------------------------------------

/// `wait_stdin`: waits until `deadline` (in [`now_seconds`] time), or until
/// a line or EOF arrives on stdin.
///
/// The blocking read happens on a helper thread. If the deadline passes
/// first, the thread is simply left behind, because the process exits soon
/// after.
fn wait_stdin(deadline: f64) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        let _ = tx.send(());
    });
    let left = (deadline - now_seconds()).max(0.0);
    let _ = rx.recv_timeout(Duration::from_secs_f64(left));
}

/// `hold-reader <env> <seconds> [--until-stdin] [<db|-> <count> <seed>
/// [data options]]`: holds a read transaction.
///
/// 1. Begins a read txn and prints `READY txnid=.. pid=..`.
/// 2. Waits.
/// 3. Verifies the data set, if one is given, *in the held snapshot*.
/// 4. Prints `released txnid=.. held=..`.
pub fn cmd_hold_reader(o: &mut Opts) -> CmdResult {
    let secs = parse_seconds(o.pos.get(1).map(String::as_str))?;
    if o.pos.len() != 2 && o.pos.len() != 5 {
        return Err(Fail::usage(
            "hold-reader takes <env> <seconds> [<db|-> <count> <seed>]",
        ));
    }
    let ds = if o.pos.len() == 5 {
        Some(o.dataset(2)?)
    } else {
        None
    };
    let env = o.open_env(true)?;
    let txn = env.begin_ro_txn().check("mdb_txn_begin")?;
    let start = now_seconds();
    println!("READY txnid={} pid={}", txn.id(), std::process::id());
    if o.until_stdin {
        wait_stdin(start + secs);
    } else {
        sleep_seconds(secs);
    }
    // The snapshot must still show the data as of READY, no matter what
    // other processes committed meanwhile.
    let verified = match &ds {
        Some(ds) => verify_in_txn(&txn, ds, false).map(|_| ()),
        None => Ok(()),
    };
    println!(
        "released txnid={} held={:.3}",
        txn.id(),
        now_seconds() - start
    );
    verified
}

// ---- hold-env ------------------------------------------------------------------------

/// `hold-env <env> <seconds> [--until-stdin]`: keeps the environment open,
/// read-only, without a read transaction. It prints `READY pid=..` and
/// then `released held=..`.
///
/// While this process holds its shared lock on the lock file, later
/// openers are not exclusive and do not reset the reader table. So the
/// slots of dead processes stay until a reader check clears them.
pub fn cmd_hold_env(o: &mut Opts) -> CmdResult {
    let secs = parse_seconds(o.pos.get(1).map(String::as_str))?;
    let env = o.open_env(true)?;
    let start = now_seconds();
    println!("READY pid={}", std::process::id());
    if o.until_stdin {
        wait_stdin(start + secs);
    } else {
        sleep_seconds(secs);
    }
    println!("released held={:.3}", now_seconds() - start);
    drop(env);
    Ok(())
}

// ---- hold-writer -----------------------------------------------------------------------

/// `hold-writer <env> <seconds> [--until-stdin]`: holds the writer lock.
///
/// 1. Begins a write transaction and puts `#held` = `<pid>` into the main
///    DB. This is not committed.
/// 2. Prints `READY txnid=.. pid=..` and waits.
/// 3. Aborts and prints `released txnid=.. held=..`.
///
/// Tests kill it with SIGKILL while it holds the writer lock.
pub fn cmd_hold_writer(o: &mut Opts) -> CmdResult {
    let secs = parse_seconds(o.pos.get(1).map(String::as_str))?;
    let env = o.open_env(false)?;
    let mut txn = env.begin_rw_txn().check("mdb_txn_begin")?;
    let main = txn
        .create_db(None, DatabaseFlags::empty())
        .check("mdb_dbi_open")?;
    let pid = std::process::id();
    txn.put(
        main,
        b"#held",
        pid.to_string().as_bytes(),
        WriteFlags::empty(),
    )
    .check("mdb_put(#held)")?;
    let start = now_seconds();
    println!("READY txnid={} pid={pid}", txn.id());
    if o.until_stdin {
        wait_stdin(start + secs);
    } else {
        sleep_seconds(secs);
    }
    println!(
        "released txnid={} held={:.3}",
        txn.id(),
        now_seconds() - start
    );
    txn.abort();
    Ok(())
}

// ---- prepare, rollback (two-phase commit) ----------------------------------------------

/// `prepare <env> <seconds> <db|-> <count> <seed> [data options]
/// [--until-stdin] [--abort]`: holds a transaction between the phases of a
/// two-phase commit.
///
/// 1. Puts the data set into `<db>` in one write transaction.
/// 2. Prepares it with [`RwTxn::prepare`]: its pages are written, the meta
///    page is not.
/// 3. Prints `READY txnid=.. pid=..` and waits like `hold-writer`.
/// 4. Commits it and prints `committed txnid=..`. With `--abort` it aborts
///    it and prints `aborted txnid=..`.
///
/// Tests kill it between the phases.
pub fn cmd_prepare(o: &mut Opts) -> CmdResult {
    let secs = parse_seconds(o.pos.get(1).map(String::as_str))?;
    let ds = o.dataset(2)?;
    let env = o.open_env(false)?;
    let mut txn = env.begin_rw_txn().check("mdb_txn_begin")?;
    let flags = DatabaseFlags::from_bits_retain(ds.flags) | DatabaseFlags::CREATE;
    let dbi = txn
        .create_db(ds.db.as_deref(), flags)
        .check("mdb_dbi_open")?;
    fill_in_txn(&mut txn, dbi, o, &ds)?;
    let prepared = txn.prepare().check("mdb_txn_prepare")?;
    let id = prepared.id();
    let start = now_seconds();
    println!("READY txnid={id} pid={}", std::process::id());
    if o.until_stdin {
        wait_stdin(start + secs);
    } else {
        sleep_seconds(secs);
    }
    if o.abort {
        prepared.abort();
        println!("aborted txnid={id}");
    } else {
        prepared.commit().check("mdb_txn_commit")?;
        println!("committed txnid={id}");
    }
    Ok(())
}

/// `rollback <env> <txnid|last>`: [`Environment::rollback`] of `<txnid>`,
/// or of the last committed transaction. Prints `rolled-back txnid=..`.
pub fn cmd_rollback(o: &mut Opts) -> CmdResult {
    let env = o.open_env(false)?;
    let id = match o.pos.get(1).map(String::as_str) {
        Some("last") => env.info().check("mdb_env_info")?.last_txnid as u64,
        other => parse_u64(other.unwrap_or_default(), "txnid")?,
    };
    env.rollback(id).check("mdb_env_rollback")?;
    println!("rolled-back txnid={id}");
    Ok(())
}

// ---- shared writer-loop data -----------------------------------------------------------

/// The size of the occasional value that forces overflow pages. It is the
/// longest value.
const WL_BIG: usize = 20000;

/// `dups_db_name`: the DUPSORT DB that goes with `db`.
fn dups_db_name(db: Option<&str>) -> String {
    match db {
        None => "dups".to_owned(),
        Some(db) => format!("{db}.dups"),
    }
}

/// `wl_value`: `"r:v:len:"` followed by SplitMix64 filler, `len` bytes in
/// total. The filler is seeded with `r << 32 ^ v`. As with C's `snprintf`,
/// a header that does not fit is truncated and NUL-terminated.
fn wl_value(r: u32, v: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    let head = format!("{r}:{v}:{len}:");
    let mut state = (u64::from(r) << 32) ^ v;
    if head.len() < len {
        buf[..head.len()].copy_from_slice(head.as_bytes());
        splitmix_fill(&mut state, &mut buf[head.len()..]);
    } else if len > 0 {
        buf[..len - 1].copy_from_slice(&head.as_bytes()[..len - 1]);
    }
    buf
}

/// `dup_check`: the check word of a dups value.
fn dup_check(t: u64, r: u32) -> u32 {
    fmix32((t as u32) ^ ((t >> 32) as u32) ^ r)
}

/// `get_counter`: a decimal counter from the main DB, 0 if absent.
fn get_counter(txn: &impl Transaction, dbi: Dbi, name: &str) -> CmdResult<u64> {
    match txn.get(dbi, name.as_bytes()).check("mdb_get(counter)")? {
        None => Ok(0),
        Some(data) if data.is_empty() || data.len() >= 32 => Err(Fail::mismatch(format!(
            "counter {name} has size {}",
            data.len()
        ))),
        Some(data) => Ok(strtoull10(data)),
    }
}

/// `dup_value`: a dups value: `t` (u64 LE), then its check word (u32 LE).
fn dup_value(t: u64, r: u32) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[..8].copy_from_slice(&t.to_le_bytes());
    buf[8..].copy_from_slice(&dup_check(t, r).to_le_bytes());
    buf
}

/// `put_counter`: store a decimal counter in the main DB.
fn put_counter(txn: &mut RwTxn<'_>, dbi: Dbi, name: &str, v: u64) -> CmdResult {
    txn.put(
        dbi,
        name.as_bytes(),
        v.to_string().as_bytes(),
        WriteFlags::empty(),
    )
    .check("mdb_put(counter)")
}

// ---- writer-loop -----------------------------------------------------------------------

/// Key space of the dups DB.
const DUP_KEYS: u32 = 64;

/// The state of a writer loop (`struct wloop`).
struct WriterLoop {
    main: Dbi,
    dups: Dbi,
    /// SplitMix64 state. The whole loop is a function of the seed, and of
    /// what other writers committed in between.
    rng: u64,
    keys: u32,
}

impl WriterLoop {
    /// `rnd`: a random number below `n`.
    fn rnd(&mut self, n: u32) -> u32 {
        (splitmix64(&mut self.rng) % u64::from(n)) as u32
    }

    /// `wl_ops`: a random batch of puts and deletes in `txn`, which is
    /// top-level or nested. The counters are updated in the same
    /// transaction, so they stay consistent with the data whether it
    /// commits or aborts.
    fn ops(&mut self, txn: &mut RwTxn<'_>, version: u64) -> CmdResult {
        let mut count = get_counter(txn, self.main, "#count")?;
        let mut ndups = get_counter(txn, self.main, "#dups")?;
        let nops = 1 + self.rnd(8);
        // One cursor on the dups DB for the whole batch, next to the puts
        // and deletes on both DBs, as in C.
        let cur = txn.open_cursor(self.dups).check("mdb_cursor_open")?;
        for _ in 0..nops {
            let mut r = self.rnd(self.keys);
            let sel = self.rnd(10);
            if sel < 5 {
                // insert or overwrite w<r>
                let len = if self.rnd(40) == 0 {
                    WL_BIG
                } else {
                    40 + self.rnd(100) as usize
                };
                let key = format!("w{r:06}");
                let value = wl_value(r, version, len);
                match txn.put(self.main, key.as_bytes(), &value, WriteFlags::NO_OVERWRITE) {
                    Ok(()) => count += 1,
                    Err(rlmdb::Error::Mdb(MdbError::KeyExist)) => txn
                        .put(self.main, key.as_bytes(), &value, WriteFlags::empty())
                        .check("mdb_put(w)")?,
                    Err(e) => return Err(Fail::lmdb("mdb_put(w)", &e)),
                }
            } else if sel < 7 {
                // delete w<r> if present
                let key = format!("w{r:06}");
                if txn
                    .del(self.main, key.as_bytes(), None)
                    .check("mdb_del(w)")?
                {
                    count = count.wrapping_sub(1);
                }
            } else if sel < 9 {
                // add a value to d<r>
                r %= DUP_KEYS;
                let key = format!("d{r:04}");
                let value = dup_value(splitmix64(&mut self.rng), r);
                match txn.put(self.dups, key.as_bytes(), &value, WriteFlags::NO_DUP_DATA) {
                    Ok(()) => ndups += 1,
                    Err(rlmdb::Error::Mdb(MdbError::KeyExist)) => {}
                    Err(e) => return Err(Fail::lmdb("mdb_put(d)", &e)),
                }
            } else {
                // delete one value of d<r>, or all of them
                r %= DUP_KEYS;
                let key = format!("d{r:04}");
                if txn
                    .cursor_get(cur, Some(key.as_bytes()), None, CursorOp::Set)
                    .check("mdb_cursor_get(d)")?
                    .is_none()
                {
                    continue;
                }
                let c = txn.cursor_count(cur).check("mdb_cursor_count")?;
                if self.rnd(4) == 0 {
                    txn.cursor_del(cur, WriteFlags::NO_DUP_DATA)
                        .check("mdb_cursor_del(MDB_NODUPDATA)")?;
                    ndups = ndups.wrapping_sub(c);
                } else {
                    for _ in 0..self.rnd(c as u32) {
                        found(
                            txn.cursor_get(cur, None, None, CursorOp::NextDup),
                            "mdb_cursor_get(MDB_NEXT_DUP)",
                        )?;
                    }
                    txn.cursor_del(cur, WriteFlags::empty())
                        .check("mdb_cursor_del")?;
                    ndups = ndups.wrapping_sub(1);
                }
            }
        }
        txn.close_cursor(cur);
        put_counter(txn, self.main, "#count", count)?;
        put_counter(txn, self.main, "#dups", ndups)
    }
}

/// What a writer loop did: the counts of `writer-loop`'s last line.
#[derive(Debug, Default)]
struct WriterStats {
    commits: u64,
    aborts: u64,
    nested_commits: u64,
    nested_aborts: u64,
    /// The `#commits` value of the last commit.
    last_commit: u64,
}

impl std::fmt::Display for WriterStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "commits={} aborts={} nested_commits={} nested_aborts={} last_commit={}",
            self.commits, self.aborts, self.nested_commits, self.nested_aborts, self.last_commit
        )
    }
}

/// `writer-loop <env> <db|-> <seconds> <seed> [--keys N] [--max-commits N]`:
/// commits small random write transactions until `<seconds>` pass or `N`
/// commits are made. It commits at least one.
///
/// Each transaction reads the counters, does 1-8 random operations and
/// writes the counters. One in 6 adds a nested transaction that does the
/// same, and that is committed or aborted at random. One in 10, after the
/// first commit, aborts.
///
/// Prints `READY` after the first commit, then `commits=.. aborts=..
/// nested_commits=.. nested_aborts=.. last_commit=..`.
pub fn cmd_writer_loop(o: &mut Opts) -> CmdResult {
    let db = Some(o.pos[1].as_str()).filter(|d| *d != "-");
    let deadline = now_seconds() + parse_seconds(o.pos.get(2).map(String::as_str))?;
    let seed = parse_u64(o.pos.get(3).map(String::as_str).unwrap_or_default(), "seed")?;
    let env = o.open_env(false)?;
    let stats = writer_loop(&env, db, deadline, seed, o, || println!("READY"))?;
    println!("{stats}");
    Ok(())
}

/// The loop of `writer-loop` on `env`, until `deadline` or
/// `--max-commits`. It commits at least once. `first_commit` runs after
/// the first commit.
fn writer_loop(
    env: &Environment,
    db: Option<&str>,
    deadline: f64,
    seed: u64,
    o: &Opts,
    mut first_commit: impl FnMut(),
) -> CmdResult<WriterStats> {
    let mut txn = env.begin_rw_txn().check("mdb_txn_begin")?;
    let main = txn
        .create_db(db, DatabaseFlags::CREATE)
        .check("mdb_dbi_open")?;
    let dups = txn
        .create_db(
            Some(&dups_db_name(db)),
            DatabaseFlags::CREATE | DatabaseFlags::DUP_SORT,
        )
        .check("mdb_dbi_open(dups)")?;
    txn.commit().check("mdb_txn_commit")?;

    let mut w = WriterLoop {
        main,
        dups,
        rng: seed,
        keys: o.keys.max(1),
    };
    let mut st = WriterStats::default();
    // Always commit at least once, so "0 seconds" initialises the DBs.
    while st.commits == 0
        || (now_seconds() < deadline && (o.max_commits == 0 || st.commits < o.max_commits))
    {
        let mut txn = env.begin_rw_txn().check("mdb_txn_begin")?;
        let version = get_counter(&txn, w.main, "#commits")? + 1;
        w.ops(&mut txn, version)?;
        // (Not with MDB_WRITEMAP, which refuses nested transactions; the
        // random sequence stays the same.)
        if w.rnd(6) == 0 && !o.writemap {
            // A nested transaction on top, committed or aborted.
            if nested_ops(&mut w, &mut txn, version)? {
                st.nested_commits += 1;
            } else {
                st.nested_aborts += 1;
            }
        }
        if st.commits > 0 && w.rnd(10) == 0 {
            txn.abort();
            st.aborts += 1;
            continue;
        }
        put_counter(&mut txn, w.main, "#commits", version)?;
        txn.commit().check("mdb_txn_commit")?;
        st.last_commit = version;
        if st.commits == 0 {
            first_commit();
        }
        st.commits += 1;
    }
    Ok(st)
}

/// The nested transaction of a writer-loop step: `wl_ops` in a child of
/// `txn`, then committed or aborted at random. Returns whether it
/// committed.
fn nested_ops(w: &mut WriterLoop, txn: &mut RwTxn<'_>, version: u64) -> CmdResult<bool> {
    let mut child = txn.begin_nested_txn().check("mdb_txn_begin(nested)")?;
    w.ops(&mut child, version)?;
    if w.rnd(2) != 0 {
        child.commit().check("mdb_txn_commit(nested)")?;
        Ok(true)
    } else {
        child.abort();
        Ok(false)
    }
}

// ---- reader-loop ---------------------------------------------------------------------

/// `rl_fail`: a failed reader-loop check.
fn rl_fail(msg: impl std::fmt::Display) -> Fail {
    Fail::mismatch(format!("reader-loop: {msg}"))
}

/// `key_number`: the number in a key `<prefix><digits>` of exactly `len`
/// bytes.
///
/// This is stricter than C's `strtoul`, which would also accept a sign or
/// leading blanks. writer-loop never writes those.
fn key_number(key: &[u8], prefix: u8, len: usize) -> Option<u32> {
    if key.len() != len || key.first() != Some(&prefix) {
        return None;
    }
    let digits = &key[1..];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// The `"%u:%llu:%zu:"` header of a `w` value, as `sscanf` reads it. The
/// trailing `:` is not needed for three conversions.
fn parse_wheader(data: &[u8]) -> Option<(u32, u64, usize)> {
    let head = &data[..data.len().min(63)];
    let mut fields = head.splitn(4, |&b| b == b':');
    let mut num = |last: bool| -> Option<u64> {
        let f = fields.next()?;
        // The last field ends at the first non-digit.
        let f = if last {
            let n = f.iter().take_while(|b| b.is_ascii_digit()).count();
            &f[..n]
        } else {
            f
        };
        if f.is_empty() || !f.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(f).ok()?.parse().ok()
    };
    let r = u32::try_from(num(false)?).ok()?;
    let v = num(false)?;
    let len = usize::try_from(num(true)?).ok()?;
    Some((r, v, len))
}

/// `check_wvalue`: one `w` record is well formed for its key.
fn check_wvalue(key: &[u8], data: &[u8]) -> CmdResult {
    let Some((r, v, len)) = parse_wheader(data) else {
        return Err(rl_fail(format!("malformed value for key {}", show(key))));
    };
    if key_number(key, b'w', 7) != Some(r) {
        return Err(rl_fail(format!("value of key {} names r={r}", show(key))));
    }
    if len != data.len() || len > WL_BIG {
        return Err(rl_fail(format!(
            "value of key {} has size {}, header says {len}",
            show(key),
            data.len()
        )));
    }
    if wl_value(r, v, len) != data {
        return Err(rl_fail(format!(
            "value of key {} (v={v}) is corrupt",
            show(key)
        )));
    }
    Ok(())
}

/// `check_snapshot`: checks all invariants in one snapshot. It walks the
/// main DB backwards if `reverse`. Returns the `#commits` of the snapshot.
fn check_snapshot(txn: &RoTxn<'_>, mdbi: Dbi, ddbi: Dbi, reverse: bool) -> CmdResult<u64> {
    let commits = get_counter(txn, mdbi, "#commits")?;
    let count = get_counter(txn, mdbi, "#count")?;
    let ndups = get_counter(txn, mdbi, "#dups")?;

    let mut seen = 0u64;
    let mut cur = txn.cursor(mdbi).check("mdb_cursor_open")?;
    let (mut op, step) = if reverse {
        (CursorOp::Last, CursorOp::Prev)
    } else {
        (CursorOp::First, CursorOp::Next)
    };
    while let Some((key, data)) = cur.get(None, None, op).check("mdb_cursor_get(main)")? {
        op = step;
        if key.len() != 7 || key[0] != b'w' {
            continue; // counters, named-DB records
        }
        check_wvalue(key, data)?;
        seen += 1;
    }
    if seen != count {
        return Err(rl_fail(format!(
            "snapshot #commits={commits}: {seen} w-keys, #count says {count}"
        )));
    }

    // Every value of every dups key, key by key: MDB_NEXT_DUP within a
    // key, MDB_NEXT_NODUP to the next key.
    let mut dseen = 0u64;
    let mut cur = txn.cursor(ddbi).check("mdb_cursor_open")?;
    let mut op = CursorOp::First;
    while let Some((key, first)) = cur.get(None, None, op).check("mdb_cursor_get(dups)")? {
        op = CursorOp::NextNoDup;
        let Some(r) = key_number(key, b'd', 5) else {
            return Err(rl_fail(format!("bad dups key {}", show(key))));
        };
        let c = cur.count().check("mdb_cursor_count")?;
        let mut k = 0u64;
        let mut data = first;
        loop {
            if data.len() != 12 {
                return Err(rl_fail(format!(
                    "dup value of size {} under d{r:04}",
                    data.len()
                )));
            }
            let t = u64::from_le_bytes(data[..8].try_into().expect("8 bytes"));
            let chk = u32::from_le_bytes(data[8..12].try_into().expect("4 bytes"));
            if chk != dup_check(t, r) {
                return Err(rl_fail(format!("corrupt dup value under d{r:04}")));
            }
            k += 1;
            match cur.next_dup().check("mdb_cursor_get(MDB_NEXT_DUP)")? {
                Some((_, next)) => data = next,
                None => break,
            }
        }
        if k != c {
            return Err(rl_fail(format!(
                "d{r:04}: mdb_cursor_count {c}, walked {k}"
            )));
        }
        dseen += k;
    }
    let entries = txn.stat(ddbi).check("mdb_stat")?.entries as u64;
    if dseen != ndups || entries != ndups {
        return Err(rl_fail(format!(
            "snapshot #commits={commits}: {dseen} dup values, mdb_stat {entries}, #dups says {ndups}"
        )));
    }
    Ok(commits)
}

/// Waits for writer-loop to create its DBs. Returns their handles, which
/// stay valid in later transactions.
fn wait_for_dbs(env: &Environment, db: Option<&str>, deadline: f64) -> CmdResult<(Dbi, Dbi)> {
    let dname = dups_db_name(db);
    loop {
        let txn = env.begin_ro_txn().check("mdb_txn_begin")?;
        let rc = txn
            .open_db(db)
            .and_then(|m| txn.open_db(Some(&dname)).map(|d| (m, d)));
        match rc {
            Ok(dbis) => {
                txn.commit().check("mdb_txn_commit")?;
                return Ok(dbis);
            }
            Err(e) if e.not_found() => {}
            Err(e) => return Err(Fail::lmdb("mdb_dbi_open", &e)),
        }
        drop(txn);
        if now_seconds() > deadline {
            return Err(Fail::new(
                EXIT_MISMATCH,
                "reader-loop: writer-loop DBs never appeared",
            ));
        }
        sleep_seconds(0.01);
    }
}

/// `reader-loop <env> <db|-> <seconds>`: checks snapshot after snapshot
/// until `<seconds>` pass. It checks at least one.
///
/// The loop alternates between reset/renew and abort/begin. Every third
/// snapshot walks the main DB backwards. It prints `READY` after the first
/// snapshot, then `reads=.. first_commit=.. last_commit=.. meta_races=0`.
///
/// `cpeer` tolerates the reader meta race of C LMDB (`KNOWN_C_BUGS.md`
/// row 31) and counts it in `meta_races`. This command fails on any step
/// back of `#commits` instead. `rlmdb` re-checks `mti_txnid` after copying
/// the meta page, so its snapshots cannot go back.
pub fn cmd_reader_loop(o: &mut Opts) -> CmdResult {
    let db = Some(o.pos[1].as_str()).filter(|d| *d != "-");
    let deadline = now_seconds() + parse_seconds(o.pos.get(2).map(String::as_str))?;
    let env = o.open_env(true)?;
    let (mdbi, ddbi) = wait_for_dbs(&env, db, deadline)?;

    let mut reads = 0u64;
    let (mut first, mut last) = (0u64, 0u64);
    let mut txn = env.begin_ro_txn().check("mdb_txn_begin")?;
    loop {
        if reads > 0 {
            txn = if reads % 2 == 1 {
                txn.reset().renew().check("mdb_txn_renew")?
            } else {
                txn.abort();
                env.begin_ro_txn().check("mdb_txn_begin")?
            };
        }
        let commits = check_snapshot(&txn, mdbi, ddbi, reads % 3 == 2)?;
        if commits < last {
            return Err(rl_fail(format!(
                "snapshot went back in time: #commits {commits} after {last}"
            )));
        }
        if reads == 0 {
            first = commits;
            println!("READY");
        }
        reads += 1;
        last = commits;
        if now_seconds() >= deadline {
            break;
        }
    }
    drop(txn);
    println!("reads={reads} first_commit={first} last_commit={last} meta_races=0");
    Ok(())
}

// ---- formats-loop ----------------------------------------------------------------------

/// What the snapshot checks of `formats-loop` saw in one environment: the
/// counts of the last line of `reader-loop`.
#[derive(Debug, Default)]
struct ReaderStats {
    reads: u64,
    first_commit: u64,
    last_commit: u64,
}

/// `formats-loop <env 0.9> <env 1.0> <db|-> <seconds> <seed> [--keys N]
/// [--max-commits N]`: both data-file formats in one process. Only rpeer
/// has it.
///
/// 1. Opens the first environment as LMDB 0.9 and the second as LMDB 1.0,
///    and keeps both open. Each must be in that format, or not exist yet.
/// 2. Runs the loop of `writer-loop` on each, in a thread of its own, with
///    the seeds `seed` and `seed + 1`.
/// 3. Meanwhile the main thread checks snapshots of both in turn, as
///    `reader-loop` does, until `<seconds>` pass. It also checks that
///    `#commits` never goes back.
///
/// Prints `READY` once both writers have committed. Then it prints two
/// lines per environment:
///
/// * `writer format=<f> commits=.. aborts=.. nested_commits=..
///   nested_aborts=.. last_commit=..`
/// * `reader format=<f> reads=.. first_commit=.. last_commit=..
///   meta_races=0`
///
/// The C peers cannot do this, because each C library has one format. They
/// list the command as not implemented.
pub fn cmd_formats_loop(o: &mut Opts) -> CmdResult {
    if o.format.is_some() {
        return Err(Fail::usage(
            "formats-loop: --format does not apply, the first environment is 0.9, the second 1.0",
        ));
    }
    let db = Some(o.pos[2].as_str()).filter(|d| *d != "-");
    let deadline = now_seconds() + parse_seconds(o.pos.get(3).map(String::as_str))?;
    let seed = parse_u64(o.pos.get(4).map(String::as_str).unwrap_or_default(), "seed")?;
    let formats = [Format::V09, Format::V10];
    let envs = [
        o.open_env_at(&o.pos[0], Some(Format::V09), false)?,
        o.open_env_at(&o.pos[1], Some(Format::V10), false)?,
    ];
    let committed = [AtomicBool::new(false), AtomicBool::new(false)];
    let opts: &Opts = o;
    let (writers, readers) = std::thread::scope(|s| {
        let handles: Vec<_> = envs
            .iter()
            .zip(&committed)
            .zip(0u64..)
            .map(|((env, committed), k)| {
                s.spawn(move || {
                    writer_loop(env, db, deadline, seed.wrapping_add(k), opts, || {
                        committed.store(true, Ordering::SeqCst);
                    })
                })
            })
            .collect();
        let readers = formats_reader(&envs, db, deadline, &committed, &handles);
        let writers: Vec<CmdResult<WriterStats>> = handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Fail::mismatch("formats-loop: a writer panicked")))
            })
            .collect();
        (writers, readers)
    });
    let mut lines = Vec::new();
    for ((format, w), r) in formats.iter().zip(writers).zip(readers?) {
        let w = w?;
        lines.push(format!("writer format={} {w}", format.name()));
        lines.push(format!(
            "reader format={} reads={} first_commit={} last_commit={} meta_races=0",
            format.name(),
            r.reads,
            r.first_commit,
            r.last_commit
        ));
    }
    for l in lines {
        println!("{l}");
    }
    Ok(())
}

/// The main thread of `formats-loop`. Once both writers have committed
/// (`committed[k]`), it checks snapshots of `envs` in turn until
/// `deadline`, and at least one of each.
fn formats_reader<T>(
    envs: &[Environment; 2],
    db: Option<&str>,
    deadline: f64,
    committed: &[AtomicBool; 2],
    writers: &[std::thread::ScopedJoinHandle<'_, T>],
) -> CmdResult<[ReaderStats; 2]> {
    while !committed.iter().all(|c| c.load(Ordering::SeqCst)) {
        // A writer only stops before its first commit if it failed. Its
        // error is reported when it is joined.
        let failed = committed
            .iter()
            .zip(writers)
            .any(|(c, w)| w.is_finished() && !c.load(Ordering::SeqCst));
        if failed {
            return Ok(Default::default());
        }
        sleep_seconds(0.001);
    }
    println!("READY");
    let dbis = [
        wait_for_dbs(&envs[0], db, deadline)?,
        wait_for_dbs(&envs[1], db, deadline)?,
    ];
    let mut stats: [ReaderStats; 2] = Default::default();
    loop {
        for ((env, (mdbi, ddbi)), st) in envs.iter().zip(dbis).zip(&mut stats) {
            let txn = env.begin_ro_txn().check("mdb_txn_begin")?;
            let commits = check_snapshot(&txn, mdbi, ddbi, st.reads % 3 == 2).map_err(|e| {
                let msg = e.message.unwrap_or_default();
                Fail::mismatch(format!("format {}: {msg}", env.format().name()))
            })?;
            if commits < st.last_commit {
                return Err(rl_fail(format!(
                    "format {}: snapshot went back in time: #commits {commits} after {}",
                    env.format().name(),
                    st.last_commit
                )));
            }
            if st.reads == 0 {
                st.first_commit = commits;
            }
            st.reads += 1;
            st.last_commit = commits;
        }
        if now_seconds() >= deadline {
            return Ok(stats);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wvalue_roundtrip() {
        let v = wl_value(42, 7, 60);
        assert!(v.starts_with(b"42:7:60:"));
        assert_eq!(parse_wheader(&v), Some((42, 7, 60)));
        assert!(check_wvalue(b"w000042", &v).is_ok());
        assert!(check_wvalue(b"w000043", &v).is_err());
        assert_eq!(key_number(b"d0063", b'd', 5), Some(63));
        assert_eq!(key_number(b"d006x", b'd', 5), None);
    }
}
