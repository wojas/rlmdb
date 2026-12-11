//! A data file assembled byte by byte with the `rlmdb::format` writers, read
//! by both C (`mdb_dump`, `mdb_stat`, `mdb_cursor_get`) and Rust.
//!
//! This pins down the layout knowledge independently of any C-written
//! file: meta pages, page headers, node headers, overflow runs,
//! `F_SUBDATA` records, `P_SUBP` sub-pages and sub-DBs. It was written
//! ahead of the Rust write path.

mod common;

use common::*;
use rlmdb::consts::{MDB_DUPSORT, P_INVALID};
use rlmdb::format::layout::{V09, V10};
use rlmdb::format::node::{F_DUPDATA, F_SUBDATA};
use rlmdb::format::page::{NodeData, P_BRANCH, P_DIRTY, P_LEAF, P_SUBP};
use rlmdb::format::{overflow_pages_for, Db, Layout, Meta, PageMut};
use rlmdb::{Dbi, Error, MdbError, Transaction, WriteFlags};

const PS: usize = 4096;

fn kv(k: &str, v: &[u8]) -> Pair {
    (k.as_bytes().to_vec(), v.to_vec())
}

/// A sub-page holding `dups` (already sorted) as keys without data.
fn subpage(parent: u64, dups: &[&[u8]]) -> Vec<u8> {
    let size = 16
        + dups
            .iter()
            .map(|d| 2 + ((8 + d.len() + 1) & !1))
            .sum::<usize>();
    let mut buf = vec![0u8; size];
    let mut p = PageMut::new(&mut buf);
    p.init(parent, P_LEAF | P_SUBP | P_DIRTY);
    for (i, d) in dups.iter().enumerate() {
        p.add_node(i, d, NodeData::Inline(b""), 0).unwrap();
    }
    buf
}

/// Builds the file and returns it with the expected contents of the main DB
/// and of the named DB "dups".
fn build() -> (Vec<u8>, Vec<Pair>, Vec<Pair>) {
    let big: Vec<u8> = (0..5000u32).map(|i| (i * 31 % 251) as u8).collect();
    let big_pages = overflow_pages_for(big.len(), PS); // 2
    let page = |n: usize| n * PS..(n + 1) * PS;
    let last_pgno = 4 + big_pages; // pages 0..=6
    let mut file = vec![0u8; (last_pgno + 1) * PS];

    // Page 3..: the overflow run for "big".
    {
        let mut o = PageMut::new(&mut file[3 * PS..(3 + big_pages) * PS]);
        o.init_overflow(3, big_pages as u32);
        o.body_mut()[..big.len()].copy_from_slice(&big);
    }
    // Page 6: the sub-DB of key "k3" (keys = duplicate items, empty data).
    {
        let mut p = PageMut::new(&mut file[page(6)]);
        p.init(6, P_LEAF);
        p.add_node(0, b"x1", NodeData::Inline(b""), 0).unwrap();
        p.add_node(1, b"x2", NodeData::Inline(b""), 0).unwrap();
    }
    // Page 5: root leaf of the DUPSORT DB "dups".
    let k3_db = Db {
        depth: 1,
        leaf_pages: 1,
        entries: 2,
        root: 6,
        ..Db::default()
    };
    {
        let sub = subpage(5, &[b"a", b"bb", b"c"]);
        let mut p = PageMut::new(&mut file[page(5)]);
        p.init(5, P_LEAF);
        p.add_node(0, b"k1", NodeData::Inline(b"only"), 0).unwrap();
        p.add_node(1, b"k2", NodeData::Inline(&sub), F_DUPDATA)
            .unwrap();
        p.add_node(
            2,
            b"k3",
            NodeData::Inline(&k3_db.to_bytes()),
            F_DUPDATA | F_SUBDATA,
        )
        .unwrap();
    }
    // Page 2: root leaf of the main DB.
    let dups_db = Db {
        flags: MDB_DUPSORT as u16,
        depth: 1,
        leaf_pages: 2, // C counts sub-DB pages too
        entries: 6,
        root: 5,
        ..Db::default()
    };
    {
        let mut p = PageMut::new(&mut file[page(2)]);
        p.init(2, P_LEAF);
        p.add_node(0, b"alpha", NodeData::Inline(b"first value"), 0)
            .unwrap();
        p.add_node(
            1,
            b"big",
            NodeData::Overflow {
                pgno: 3,
                data_len: big.len(),
            },
            0,
        )
        .unwrap();
        p.add_node(2, b"dups", NodeData::Inline(&dups_db.to_bytes()), F_SUBDATA)
            .unwrap();
        p.add_node(3, b"zeta", NodeData::Inline(b""), 0).unwrap();
    }
    // Meta pages: page 1 holds txn 1, page 0 the empty txn 0.
    let mut m0 = Meta::new_env(PS as u32, 1 << 20, 0);
    m0.dbs[0].root = P_INVALID;
    let mut m1 = m0;
    m1.txnid = 1;
    m1.last_pgno = last_pgno as u64;
    m1.dbs[1] = Db {
        depth: 1,
        leaf_pages: 1,
        overflow_pages: big_pages as u64,
        entries: 4,
        root: 2,
        ..Db::default()
    };
    let mut metas = vec![0u8; 2 * PS];
    m0.write_initial_pages(&mut metas, PS);
    m1.write(&mut metas[PS + 16..]);
    file[..2 * PS].copy_from_slice(&metas);

    let dups_expected = [
        kv("k1", b"only"),
        kv("k2", b"a"),
        kv("k2", b"bb"),
        kv("k2", b"c"),
        kv("k3", b"x1"),
        kv("k3", b"x2"),
    ]
    .to_vec();
    let main_expected = vec![
        kv("alpha", b"first value"),
        kv("big", &big),
        kv("dups", &dups_db.to_bytes()),
        kv("zeta", b""),
    ];
    (file, main_expected, dups_expected)
}

#[test]
fn handbuilt_file_reads_identically_in_c_and_rust() {
    let dir = common::tempdir();
    let path = dir.path().join("env");
    std::fs::create_dir(&path).unwrap();
    let (file, main_expected, dups_expected) = build();
    std::fs::write(path.join("data.mdb"), &file).unwrap();

    // Rust.
    let env = open_ro(&path, 2);
    assert_eq!(
        env.page_size(),
        PS,
        "page size comes from the meta, not the OS"
    );
    let info = env.info().unwrap();
    assert_eq!((info.last_txnid, info.last_pgno), (1, 6));
    verify_db(&env, Dbi::MAIN, &main_expected);
    let dups = env.open_db(Some("dups")).unwrap();
    verify_db(&env, dups, &dups_expected);
    {
        let txn = env.begin_ro_txn().unwrap();
        let mut c = txn.cursor(dups).unwrap();
        c.set(b"k2").unwrap().unwrap();
        assert_eq!(c.count().unwrap(), 3);
        c.set(b"k3").unwrap().unwrap();
        assert_eq!(c.count().unwrap(), 2);
        c.set(b"k1").unwrap().unwrap();
        assert_eq!(c.count().unwrap(), 1);
    }

    // C.
    let Some(c) = common::c_tools() else {
        eprintln!("skipped C half: C LMDB tools unavailable");
        return;
    };
    assert_eq!(c.dump(&path, None), main_expected);
    assert_eq!(c.dump(&path, Some("dups")), dups_expected);
    let stat = parse_stat(&c.stat_text(&path, &["-e", "-a"]));
    assert_eq!(stat.env["Page size"], PS.to_string());
    assert_eq!(stat.env["Number of pages used"], "7");
    let txn = env.begin_ro_txn().unwrap();
    assert_stat_matches(
        "Main DB",
        &txn.stat(Dbi::MAIN).unwrap(),
        &stat.dbs["Main DB"],
    );
    assert_stat_matches("dups", &txn.stat(dups).unwrap(), &stat.dbs["dups"]);
    differential(c, &path, &env, None, &main_expected, 41, 4);
    differential(c, &path, &env, Some("dups"), &dups_expected, 42, 6);
}

#[test]
fn corrupt_pages_give_errors_not_panics() {
    let dir = common::tempdir();
    let path = dir.path().join("env");
    std::fs::create_dir(&path).unwrap();
    let (good, _, _) = build();
    // Damage one structure at a time and make sure every read path
    // returns (possibly an error) without panicking.
    type Damage = Box<dyn Fn(&mut Vec<u8>)>;
    let damages: Vec<(&str, Damage)> = vec![
        (
            "root points past the end",
            Box::new(|f| f[PS + 16 + 24 + 48 + 40..][..8].copy_from_slice(&99u64.to_ne_bytes())),
        ),
        (
            "root points at a meta page",
            Box::new(|f| f[PS + 16 + 24 + 48 + 40..][..8].copy_from_slice(&1u64.to_ne_bytes())),
        ),
        (
            "node pointer out of page",
            Box::new(|f| f[2 * PS + 16..][..2].copy_from_slice(&0xfff0u16.to_ne_bytes())),
        ),
        (
            "huge mp_lower",
            Box::new(|f| f[2 * PS + 12..][..2].copy_from_slice(&0xfff0u16.to_ne_bytes())),
        ),
        (
            "overflow pgno past the end",
            Box::new(|f| {
                // "big" is node 1 on page 2; its data is the overflow pgno.
                let off = u16::from_ne_bytes([f[2 * PS + 18], f[2 * PS + 19]]) as usize;
                f[2 * PS + off + 8 + 3..][..8].copy_from_slice(&1000u64.to_ne_bytes());
            }),
        ),
        (
            "overflow page has wrong type",
            Box::new(|f| f[3 * PS + 10..][..2].copy_from_slice(&2u16.to_ne_bytes())),
        ),
        (
            "huge data size",
            Box::new(|f| {
                let off = u16::from_ne_bytes([f[2 * PS + 16], f[2 * PS + 17]]) as usize;
                f[2 * PS + off..][..4].copy_from_slice(&0xffff_fff0u32.to_ne_bytes());
            }),
        ),
        (
            "sub-DB record truncated",
            Box::new(|f| {
                let off = u16::from_ne_bytes([f[5 * PS + 20], f[5 * PS + 21]]) as usize;
                f[5 * PS + off..][..2].copy_from_slice(&3u16.to_ne_bytes());
            }),
        ),
        (
            "branch flag on a leaf",
            Box::new(|f| f[2 * PS + 10..][..2].copy_from_slice(&1u16.to_ne_bytes())),
        ),
    ];
    for (what, damage) in damages {
        let mut file = good.clone();
        damage(&mut file);
        std::fs::write(path.join("data.mdb"), &file).unwrap();
        let env = open_ro(&path, 2);
        let txn = env.begin_ro_txn().unwrap();
        let mut outcomes = Vec::new();
        for key in [&b"alpha"[..], b"big", b"dups", b"zeta", b"nope"] {
            outcomes.push(format!(
                "{:?}",
                txn.get(Dbi::MAIN, key).map(|v| v.map(<[u8]>::len))
            ));
        }
        if let Ok(mut c) = txn.cursor(Dbi::MAIN) {
            for _ in 0..10 {
                outcomes.push(format!("{:?}", c.next().map(|e| e.map(|(k, _)| k.len()))));
            }
            for _ in 0..10 {
                outcomes.push(format!("{:?}", c.prev().map(|e| e.map(|(k, _)| k.len()))));
            }
        }
        let _ = txn.open_db(Some("dups")).and_then(|db| {
            let mut c = txn.cursor(db)?;
            while c.next()?.is_some() {}
            Ok(())
        });
        eprintln!("{what}: {}", outcomes[..5].join(" "));
        drop(txn);
        drop(env);
    }
}

/// A file of `PS`-byte pages: the meta pages, then `pages` (page 2 on),
/// with the main DB record `main`.
fn file_of(pages: &[Vec<u8>], main: Db) -> Vec<u8> {
    file_with(&V09, PS, pages, main)
}

/// [`file_of`] in the format of `layout`, with pages of `ps` bytes.
fn file_with(layout: &Layout, ps: usize, pages: &[Vec<u8>], main: Db) -> Vec<u8> {
    let free = Db {
        root: P_INVALID,
        ..Db::default()
    };
    file_with_dbs(layout, ps, pages, free, main, 1)
}

/// [`file_with`] with the free DB record `free` too, and with meta page 1
/// holding snapshot `txnid`.
///
/// The flags of `free` and its `md_pad`, which holds the page size, are
/// those of a new environment. `txnid` is odd, because the meta page of a
/// snapshot is `txnid & 1`.
fn file_with_dbs(
    layout: &Layout,
    ps: usize,
    pages: &[Vec<u8>],
    free: Db,
    main: Db,
    txnid: u64,
) -> Vec<u8> {
    let mut m0 = Meta::new_env_with_layout(layout, ps as u32, 1 << 20, 0);
    m0.dbs[0].root = P_INVALID;
    let mut m1 = m0;
    m1.txnid = txnid;
    m1.last_pgno = 1 + pages.len() as u64;
    m1.dbs[0] = Db {
        flags: m0.dbs[0].flags,
        pad: m0.dbs[0].pad,
        ..free
    };
    m1.dbs[1] = main;
    let mut file = vec![0u8; 2 * ps];
    m0.write_initial_pages_with_layout(&mut file, ps, layout);
    m1.write(&mut file[ps + layout.meta_offset()..]);
    for page in pages {
        file.extend_from_slice(page);
    }
    file
}

/// Pages `first..` of a chain: `depth - 1` branch pages with a single
/// child each, then a leaf holding `leaf` (keys with their data).
fn chain(first: u64, depth: usize, leaf: &[(&[u8], &[u8])]) -> Vec<Vec<u8>> {
    let mut pages = Vec::new();
    for level in 0..depth as u64 - 1 {
        let mut buf = vec![0u8; PS];
        let mut p = PageMut::new(&mut buf);
        p.init(first + level, P_BRANCH);
        p.add_node(0, b"", NodeData::Child(first + level + 1), 0)
            .unwrap();
        pages.push(buf);
    }
    let mut buf = vec![0u8; PS];
    let mut p = PageMut::new(&mut buf);
    p.init(first + depth as u64 - 1, P_LEAF);
    for (i, (k, v)) in leaf.iter().enumerate() {
        p.add_node(i, k, NodeData::Inline(v), 0).unwrap();
    }
    pages.push(buf);
    pages
}

/// `get` uses short cursor stacks for shallow trees and falls back to the
/// 32 levels of C.
///
/// It must find what a cursor finds:
///
/// * on trees deeper than the short stack, with a truthful `md_depth`,
/// * on such trees with a lying `md_depth`,
/// * on a sub-DB of duplicates deeper than the short stack.
///
/// Beyond 32 levels it must fail with `MDB_CURSOR_FULL`, as C does.
#[test]
fn deep_trees_and_short_get_stacks() {
    let dir = common::tempdir();
    let path = dir.path().join("env");
    std::fs::create_dir(&path).unwrap();
    let full = |r: rlmdb::Result<Option<&[u8]>>| match r {
        Err(Error::Mdb(MdbError::CursorFull)) => true,
        r => panic!("expected MDB_CURSOR_FULL, got {r:?}"),
    };

    let leaf: &[(&[u8], &[u8])] = &[(b"a", b"1"), (b"key", b"value"), (b"z", b"26")];
    for (depth, recorded) in [
        (1, 1),
        (8, 8),
        (9, 9),
        (12, 12),
        (12, 2),
        (32, 32),
        (32, 1),
        (33, 33),
        (33, 3),
    ] {
        let main = Db {
            depth: recorded,
            entries: leaf.len() as u64,
            root: 2,
            ..Db::default()
        };
        std::fs::write(path.join("data.mdb"), file_of(&chain(2, depth, leaf), main)).unwrap();
        let env = open_ro(&path, 2);
        let txn = env.begin_ro_txn().unwrap();
        let mut c = txn.cursor(Dbi::MAIN).unwrap();
        if depth <= 32 {
            for (k, v) in leaf {
                assert_eq!(
                    txn.get(Dbi::MAIN, k).unwrap(),
                    Some(*v),
                    "depth {depth}/{recorded}"
                );
                assert_eq!(c.set(k).unwrap(), Some((*k, *v)));
            }
            assert_eq!(txn.get(Dbi::MAIN, b"nope").unwrap(), None);
        } else {
            assert!(full(txn.get(Dbi::MAIN, b"key")), "depth {depth}/{recorded}");
            assert!(matches!(
                c.set(b"key"),
                Err(Error::Mdb(MdbError::CursorFull))
            ));
        }
    }

    // A DUPSORT database "dups" whose key "k" has its duplicates in a
    // sub-DB of `depth` levels (pages 4..).
    for depth in [9, 32, 33] {
        let sub = Db {
            depth: depth as u16,
            entries: 2,
            root: 4,
            ..Db::default()
        };
        let dups = Db {
            flags: MDB_DUPSORT as u16,
            depth: 1,
            entries: 2,
            root: 3,
            ..Db::default()
        };
        let mut pages = vec![vec![0u8; PS], vec![0u8; PS]];
        let mut p = PageMut::new(&mut pages[0]);
        p.init(2, P_LEAF);
        p.add_node(0, b"dups", NodeData::Inline(&dups.to_bytes()), F_SUBDATA)
            .unwrap();
        let mut p = PageMut::new(&mut pages[1]);
        p.init(3, P_LEAF);
        p.add_node(
            0,
            b"k",
            NodeData::Inline(&sub.to_bytes()),
            F_DUPDATA | F_SUBDATA,
        )
        .unwrap();
        pages.extend(chain(4, depth, &[(b"d1", b""), (b"d2", b"")]));
        let main = Db {
            depth: 1,
            entries: 1,
            root: 2,
            ..Db::default()
        };
        std::fs::write(path.join("data.mdb"), file_of(&pages, main)).unwrap();
        let env = open_ro(&path, 2);
        let db = env.open_db(Some("dups")).unwrap();
        let txn = env.begin_ro_txn().unwrap();
        let mut c = txn.cursor(db).unwrap();
        if depth <= 32 {
            assert_eq!(
                txn.get(db, b"k").unwrap(),
                Some(&b"d1"[..]),
                "sub-DB depth {depth}"
            );
            assert_eq!(c.set(b"k").unwrap(), Some((&b"k"[..], &b"d1"[..])));
            assert_eq!(c.next_dup().unwrap(), Some((&b"k"[..], &b"d2"[..])));
        } else {
            assert!(full(txn.get(db, b"k")), "sub-DB depth {depth}");
            assert!(matches!(c.set(b"k"), Err(Error::Mdb(MdbError::CursorFull))));
        }
    }
}

/// A put that would give a tree a 33rd level fails with
/// `MDB_CURSOR_FULL`.
///
/// The tree is as deep as a cursor stack (`CURSOR_STACK`, 32 levels). A
/// real one would have more than 2^31 pages, so this file is damaged:
/// every branch page names one child several times. The pages along the
/// path to its last key are all full. So a put after that key splits every
/// level, up to the root, and the new root would be a 33rd level under the
/// cursors on the old one.
///
/// C writes past the end of its cursor stacks. rlmdb once panicked there
/// with an index out of bounds in `mdb_page_split`, which aborts a C
/// caller. The put must fail with `MDB_CURSOR_FULL`, which fails the
/// transaction, and leave the file as it was.
///
/// The test uses the smallest pages of each format with keys that fill
/// them: 256 bytes and 58-byte keys in 1.0, 2 KiB and 500-byte keys in 0.9
/// (`Layout::min_pagesize`).
///
/// * Pages 2..=32 are branch pages of the implicit first child and three
///   separators. Every child is the next page.
/// * Page 33 is a leaf of three keys with 1-byte values.
///
/// The put goes through `mdb_put` and through a cursor handle, which is
/// `mdb_cursor_put` of the C API, with another cursor on the leaf.
#[test]
fn root_split_beyond_the_cursor_stack_fails_the_txn() {
    for (layout, ps, klen) in [(&V09, 2048, 500), (&V10, 256, 58)] {
        let key = |c: u8| vec![c; klen];
        let mut pages = Vec::new();
        for pgno in 2..=32 {
            let mut buf = vec![0u8; ps];
            let mut p = PageMut::with_layout(&mut buf, layout);
            p.init(pgno, P_BRANCH);
            p.add_node(0, b"", NodeData::Child(pgno + 1), 0).unwrap();
            for (i, c) in (b'b'..=b'd').enumerate() {
                p.add_node(i + 1, &key(c), NodeData::Child(pgno + 1), 0)
                    .unwrap();
            }
            assert!(p.add_node(4, &key(b'e'), NodeData::Child(2), 0).is_err());
            pages.push(buf);
        }
        let mut buf = vec![0u8; ps];
        let mut p = PageMut::with_layout(&mut buf, layout);
        p.init(33, P_LEAF);
        for (i, c) in (b'd'..=b'f').enumerate() {
            p.add_node(i, &key(c), NodeData::Inline(&[c]), 0).unwrap();
        }
        assert!(p
            .add_node(3, &key(b'g'), NodeData::Inline(b"g"), 0)
            .is_err());
        pages.push(buf);
        let main = Db {
            depth: 32,
            branch_pages: 31,
            leaf_pages: 1,
            entries: 3,
            root: 2,
            ..Db::default()
        };
        let file = file_with(layout, ps, &pages, main);
        let dir = common::tempdir();
        let data = dir.path().join("data.mdb");
        std::fs::write(&data, &file).unwrap();
        let env = open_rw(dir.path(), 2);
        let what = format!("{:?}", env.format());
        assert_eq!((env.format(), env.page_size()), (layout.format, ps));
        {
            let txn = env.begin_ro_txn().unwrap();
            assert_eq!(txn.get(Dbi::MAIN, &key(b'e')).unwrap(), Some(&b"e"[..]));
        }
        let cursor_full = |r: rlmdb::Result<()>, how: &str| match r {
            Err(Error::Mdb(MdbError::CursorFull)) => {}
            r => panic!("{what}: {how}: expected MDB_CURSOR_FULL, got {r:?}"),
        };
        let bad_txn = |r: rlmdb::Result<()>, how: &str| match r {
            Err(Error::Mdb(MdbError::BadTxn)) => {}
            r => panic!("{what}: commit after {how}: expected MDB_BAD_TXN, got {r:?}"),
        };

        let mut txn = env.begin_rw_txn().unwrap();
        let r = txn.put(Dbi::MAIN, &key(b'g'), b"g", WriteFlags::empty());
        cursor_full(r, "put");
        bad_txn(txn.commit(), "put");

        let mut txn = env.begin_rw_txn().unwrap();
        let (c0, c1) = (
            txn.open_cursor(Dbi::MAIN).unwrap(),
            txn.open_cursor(Dbi::MAIN).unwrap(),
        );
        let on_leaf = txn.cursor_get(c1, Some(&key(b'f')), None, rlmdb::CursorOp::Set);
        assert!(matches!(on_leaf, Ok(Some(_))), "{what}");
        let r = txn.cursor_put(c0, &key(b'g'), b"g", WriteFlags::empty());
        cursor_full(r, "cursor put");
        bad_txn(txn.commit(), "cursor put");

        drop(env);
        let mut after = std::fs::read(&data).unwrap();
        if cfg!(windows) && after.len() > file.len() {
            // Opened for writing, a 0.9 file is extended to the map size
            // on Windows, as C 0.9 does there. A 1.0 file is extended by
            // the pages that a transaction took from the end of the map,
            // even one that failed. Those are committed in the view, as
            // C 1.0 does. In both cases only zeros were added.
            assert!(after[file.len()..].iter().all(|&b| b == 0), "{what}");
            after.truncate(file.len());
        }
        assert!(after == file, "{what}: file changed");
    }
}

/// Trees whose branch pages share their children or point back up.
///
/// A compacting copy writes a page once per path to it. C's
/// `mdb_env_cwalk` does that without bound: 4^12 pages for a file of 15
/// here. The copy stops with `MDB_CORRUPTED` as soon as it would hold more
/// pages than the file (`KNOWN_C_BUGS.md` row 44). A plain copy is
/// unaffected.
#[test]
fn compacting_copy_of_shared_pages_stops_at_the_source_size() {
    const LEVELS: u64 = 12;
    let leaf: &[(&[u8], &[u8])] = &[(b"a", b"1"), (b"m", b"2"), (b"z", b"3")];
    // Branch `pgno` with four children, all `child`. With `back` the last
    // one is the branch itself.
    let branch = |pgno: u64, child: u64, back: bool| {
        let mut buf = vec![0u8; PS];
        let mut p = PageMut::new(&mut buf);
        p.init(pgno, P_BRANCH);
        for (i, k) in [&b""[..], b"g", b"n", b"t"].into_iter().enumerate() {
            let to = if back && i == 3 { pgno } else { child };
            p.add_node(i, k, NodeData::Child(to), 0).unwrap();
        }
        buf
    };
    let leaf_page = |pgno: u64| {
        let mut buf = vec![0u8; PS];
        let mut p = PageMut::new(&mut buf);
        p.init(pgno, P_LEAF);
        for (i, (k, v)) in leaf.iter().enumerate() {
            p.add_node(i, k, NodeData::Inline(v), 0).unwrap();
        }
        buf
    };
    let shared: Vec<Vec<u8>> = (0..LEVELS)
        .map(|l| branch(2 + l, 3 + l, false))
        .chain([leaf_page(2 + LEVELS)])
        .collect();
    let cycle = vec![branch(2, 3, true), leaf_page(3)];
    for (what, pages) in [("shared", shared), ("cycle", cycle)] {
        // Holds copy targets: on the disk (`O_DIRECT`, see
        // `common::disk_tempdir`).
        let dir = common::disk_tempdir();
        let path = dir.path().join("env");
        std::fs::create_dir(&path).unwrap();
        let main = Db {
            depth: pages.len() as u16,
            branch_pages: pages.len() as u64 - 1,
            leaf_pages: 1,
            entries: leaf.len() as u64,
            root: 2,
            ..Db::default()
        };
        let file = file_of(&pages, main);
        std::fs::write(path.join("data.mdb"), &file).unwrap();
        let env = open_ro(&path, 2);
        let compact = dir.path().join("compact");
        std::fs::create_dir(&compact).unwrap();
        match env.copy_to_path(&compact, true) {
            Err(Error::Mdb(MdbError::Corrupted)) => {}
            r => panic!("{what}: expected MDB_CORRUPTED, got {r:?}"),
        }
        let written = std::fs::metadata(compact.join("data.mdb")).unwrap().len();
        assert!(written <= file.len() as u64, "{what}: {written} bytes");
        let plain = dir.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        env.copy_to_path(&plain, false).unwrap();
        assert_eq!(
            std::fs::read(plain.join("data.mdb")).unwrap(),
            file,
            "{what}"
        );
    }
}

/// A 0.9 data file of `ps`-byte pages holding only its meta pages.
fn empty_file(layout: &Layout, ps: usize) -> Vec<u8> {
    let main = Db {
        root: P_INVALID,
        ..Db::default()
    };
    file_with(layout, ps, &[], main)
}

/// 0.9 files of pages below 2 KiB (`Layout::min_pagesize`) are refused
/// with `MDB_INVALID`, read-write and read-only.
///
/// C 0.9 creates none, because it uses the OS page size, but opens them.
/// Its largest key and `MDB_DUPSORT` item (511 bytes) no longer fit their
/// nodes, and a `P_LEAF2` page cannot hold two such items. C writes past
/// its pages (`KNOWN_C_BUGS.md` row 48). rlmdb once opened such files, and
/// panicked when it split a `MDB_DUPFIXED` page of 512 bytes, at the first
/// put of a 511-byte item.
///
/// At 2 KiB, pages of items of the largest size split as at any other
/// size.
#[test]
fn small_09_pages_are_refused() {
    use rlmdb::{DatabaseFlags, Environment, EnvironmentFlags};
    for ps in [256, 512, 1024, 2048] {
        let dir = common::tempdir();
        std::fs::write(dir.path().join("data.mdb"), empty_file(&V09, ps)).unwrap();
        let open = |flags| {
            Environment::builder()
                .max_dbs(2)
                .flags(flags)
                .open(dir.path())
        };
        if ps < V09.min_pagesize {
            for flags in [EnvironmentFlags::empty(), EnvironmentFlags::READ_ONLY] {
                match open(flags) {
                    Err(Error::Mdb(MdbError::Invalid)) => {}
                    r => panic!("{ps}: {flags:?}: expected MDB_INVALID, got {:?}", r.err()),
                }
            }
            continue;
        }
        let env = open(EnvironmentFlags::empty()).unwrap();
        assert_eq!((env.page_size(), env.max_key_size()), (ps, 511));
        let flags = DatabaseFlags::DUP_SORT | DatabaseFlags::DUP_FIXED | DatabaseFlags::CREATE;
        // Three to a page: the sub-DB of "k" splits three times.
        let items: Vec<Vec<u8>> = (0..12usize)
            .map(|i| vec![(i * 5 % 12) as u8; 511])
            .collect();
        let mut txn = env.begin_rw_txn().unwrap();
        let db = txn.create_db(Some("d"), flags).unwrap();
        for item in &items {
            txn.put(db, b"k", item, WriteFlags::empty()).unwrap();
        }
        txn.commit().unwrap();
        let txn = env.begin_ro_txn().unwrap();
        let db = txn.open_db(Some("d")).unwrap();
        let mut sorted = items.clone();
        sorted.sort();
        let got: Vec<Vec<u8>> = walk_forward(&txn, db).into_iter().map(|(_, v)| v).collect();
        assert_eq!(got, sorted, "{ps}");
    }
}

/// A leaf of `layout` holding `keys`, each with the value `v`.
fn leaf_of(layout: &'static Layout, ps: usize, pgno: u64, keys: &[&[u8]]) -> Vec<u8> {
    let mut buf = vec![0u8; ps];
    let mut p = PageMut::with_layout(&mut buf, layout);
    p.init(pgno, P_LEAF);
    for (i, k) in keys.iter().enumerate() {
        p.add_node(i, k, NodeData::Inline(b"v"), 0).unwrap();
    }
    buf
}

/// A branch page of `layout` with the given (separator, child) nodes, the
/// first separator being the implicit empty key.
fn branch_of(layout: &'static Layout, ps: usize, pgno: u64, nodes: &[(&[u8], u64)]) -> Vec<u8> {
    let mut buf = vec![0u8; ps];
    let mut p = PageMut::with_layout(&mut buf, layout);
    p.init(pgno, P_BRANCH);
    for (i, (k, child)) in nodes.iter().enumerate() {
        p.add_node(i, k, NodeData::Child(*child), 0).unwrap();
    }
    buf
}

/// A main DB record whose `md_depth` lies: 0x8000 over a sound tree of a
/// branch root and two leaves. The delete must commit and leave the depth
/// that C leaves.
///
/// Nothing checks `md_depth`, and C does not either. A delete that merges
/// the leaves collapses the root and makes the depth 0x7fff.
/// `mdb_page_merge` then adds the change to the height of the cursor in 16
/// bits. rlmdb once computed it as `0x7fff_i16 - 0x8000 as i16`, which
/// overflowed. That is a panic in debug builds.
#[test]
fn merge_with_a_lying_depth_commits() {
    for layout in [&V09, &V10] {
        let (a, b): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (0..5)
            .map(|i| (format!("a{i}").into_bytes(), format!("b{i}").into_bytes()))
            .unzip();
        let a_keys: Vec<&[u8]> = a.iter().map(|k| &k[..]).collect();
        let b_keys: Vec<&[u8]> = b.iter().map(|k| &k[..]).collect();
        let pages = vec![
            branch_of(layout, PS, 2, &[(b"", 3), (b"b0", 4)]),
            leaf_of(layout, PS, 3, &a_keys),
            leaf_of(layout, PS, 4, &b_keys),
        ];
        let main = Db {
            depth: 0x8000,
            branch_pages: 1,
            leaf_pages: 2,
            entries: 10,
            root: 2,
            ..Db::default()
        };
        let dir = common::tempdir();
        std::fs::write(
            dir.path().join("data.mdb"),
            file_with(layout, PS, &pages, main),
        )
        .unwrap();
        let env = open_rw(dir.path(), 2);
        let what = format!("{:?}", env.format());
        let mut txn = env.begin_rw_txn().unwrap();
        txn.del(Dbi::MAIN, b"b0", None).unwrap();
        txn.commit().unwrap();
        let txn = env.begin_ro_txn().unwrap();
        let st = txn.stat(Dbi::MAIN).unwrap();
        assert_eq!(
            (st.depth, st.branch_pages, st.leaf_pages),
            (0x7fff, 0, 1),
            "{what}"
        );
        let keys: Vec<Vec<u8>> = walk_forward(&txn, Dbi::MAIN)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys, [&a[..], &b[1..]].concat(), "{what}");
    }
}

/// Meta pages whose last page is below the meta pages, or `u64::MAX`.
///
/// A writer takes `mm_last_pg + 1` as its next new page. With 0, the
/// first put of a transaction once built its root leaf on page 1 in
/// rlmdb, and the commit wrote it over meta page 1. After that the
/// environment no longer opened. C does the same (`KNOWN_C_BUGS.md`
/// row 49).
///
/// Every transaction on such a snapshot fails to begin with
/// `MDB_CORRUPTED`, and the file stays as it was. The test covers two
/// cases:
///
/// * 0, recorded when the environment is opened,
/// * `u64::MAX`, which the open refuses. It is written into the newest
///   meta page after the open, as another process could.
#[test]
fn snapshots_without_their_meta_pages_are_refused() {
    use rlmdb::format::layout::META_LAST_PGNO;
    for layout in [&V09, &V10] {
        let what = format!("{:?}", layout.format);
        let set_last = |f: &mut [u8], meta: usize, last: u64| {
            let at = meta * PS + layout.meta_offset() + META_LAST_PGNO;
            f[at..at + 8].copy_from_slice(&last.to_ne_bytes());
        };
        let refused = |env: &rlmdb::Environment, how: &str| {
            for (kind, r) in [
                ("read", env.begin_ro_txn().map(drop)),
                ("write", env.begin_rw_txn().map(drop)),
            ] {
                match r {
                    Err(Error::Mdb(MdbError::Corrupted)) => {}
                    r => panic!("{what}: {how}: {kind}: expected MDB_CORRUPTED, got {r:?}"),
                }
            }
        };
        let unchanged = |data: &std::path::Path, file: &[u8]| {
            let after = std::fs::read(data).unwrap();
            // Windows extends a 0.9 file opened for writing to the map size.
            assert!(after[..file.len()] == *file, "{what}: file changed");
            assert!(after[file.len()..].iter().all(|&b| b == 0), "{what}");
        };

        let dir = common::tempdir();
        let data = dir.path().join("data.mdb");
        let mut file = empty_file(layout, PS);
        set_last(&mut file, 0, 0);
        set_last(&mut file, 1, 0);
        std::fs::write(&data, &file).unwrap();
        let env = open_rw(dir.path(), 2);
        refused(&env, "last page 0");
        drop(env);
        unchanged(&data, &file);

        let dir = common::tempdir();
        let data = dir.path().join("data.mdb");
        let mut file = empty_file(layout, PS);
        std::fs::write(&data, &file).unwrap();
        let env = open_rw(dir.path(), 2);
        env.begin_rw_txn().unwrap().abort();
        // Meta page 1 holds the newest snapshot (txnid 1).
        set_last(&mut file, 1, u64::MAX);
        let out = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&data)
            .unwrap();
        write_all_at(&out, &file[PS..2 * PS], PS as u64).unwrap();
        refused(&env, "last page u64::MAX");
        drop(env);
        unchanged(&data, &file);
    }
}

/// A damaged tree whose branch pages share their children. Returns the
/// pages, in page number order.
///
/// Page `first` is a leaf holding `leaf`. Each of the `levels` branch
/// pages above it names the page below `fanout` times, under the
/// separators `sep(1)`, `sep(2)`, … The last branch page is the root. A
/// walk reaches the leaf `fanout^levels` times.
fn shared_tree(
    layout: &'static Layout,
    first: u64,
    levels: u64,
    fanout: usize,
    leaf: &[(&[u8], &[u8])],
    sep: impl Fn(usize) -> Vec<u8>,
) -> Vec<Vec<u8>> {
    let mut buf = vec![0u8; PS];
    let mut p = PageMut::with_layout(&mut buf, layout);
    p.init(first, P_LEAF);
    for (i, (k, v)) in leaf.iter().enumerate() {
        p.add_node(i, k, NodeData::Inline(v), 0).unwrap();
    }
    let mut pages = vec![buf];
    for pgno in first + 1..=first + levels {
        let seps: Vec<Vec<u8>> = (0..fanout)
            .map(|i| if i == 0 { vec![] } else { sep(i) })
            .collect();
        let nodes: Vec<(&[u8], u64)> = seps.iter().map(|k| (&k[..], pgno - 1)).collect();
        pages.push(branch_of(layout, PS, pgno, &nodes));
    }
    pages
}

/// The record of a [`shared_tree`].
fn shared_db(first: u64, levels: u64, entries: u64) -> Db {
    Db {
        depth: levels as u16 + 1,
        branch_pages: levels,
        leaf_pages: 1,
        entries,
        root: first + levels,
        ..Db::default()
    }
}

/// Runs `f` on a thread of its own and fails if it has not finished within
/// a minute. The walks below take hours where they are not bounded. The
/// thread is then left running until the test process ends.
fn bounded<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(v) => v,
        Err(RecvTimeoutError::Timeout) => panic!("{what}: still running after a minute"),
        Err(RecvTimeoutError::Disconnected) => panic!("{what}: panicked"),
    }
}

/// `MDB_CORRUPTED`, or a panic naming `what` and what came instead.
fn expect_corrupted<T: std::fmt::Debug>(what: &str, r: rlmdb::Result<T>) {
    match r {
        Err(Error::Mdb(MdbError::Corrupted)) => {}
        r => panic!("{what}: expected MDB_CORRUPTED, got {r:?}"),
    }
}

/// 20 levels of 4: a 24-page file whose free DB a walk crosses 4^20 times.
const SHARED_LEVELS: u64 = 20;

/// A free DB whose branch pages share their children, under a main DB of
/// one key. It has 20 levels of fan-out 4 over one record: txnid 1, no
/// pages.
///
/// Walking it reads the record 4^20 times. C does that, without end in
/// practice:
///
/// * in `mdb_page_alloc`, holding the writer lock. Every writer of the
///   environment then waits.
/// * in the count of free pages of the compacting copy,
/// * in `mdb_stat -f`.
///
/// Free DB keys are unique and ascend. So each of these fails with
/// `MDB_CORRUPTED` at the second sight of the record
/// (`KNOWN_C_BUGS.md` row 50):
///
/// * a put, which fails the transaction with it,
/// * `Environment::freelist`,
/// * the compacting copy.
///
/// A plain cursor walk is stopped by its step limit ([`Walk`](rlmdb)).
/// The file is unchanged.
#[test]
fn walks_of_a_free_db_with_shared_children_stop() {
    for layout in [&V09, &V10] {
        let what = format!("{:?}", layout.format);
        let record: (&[u8], &[u8]) = (&1u64.to_ne_bytes(), &0u64.to_ne_bytes());
        let main_pgno = 3 + SHARED_LEVELS;
        let mut pages = shared_tree(layout, 2, SHARED_LEVELS, 4, &[record], |i| {
            (i as u64).to_ne_bytes().to_vec()
        });
        pages.push(leaf_of(layout, PS, main_pgno, &[b"a"]));
        let main = Db {
            depth: 1,
            leaf_pages: 1,
            entries: 1,
            root: main_pgno,
            ..Db::default()
        };
        // Snapshot 9: the record is old enough to be reused.
        let free = shared_db(2, SHARED_LEVELS, 1);
        let file = file_with_dbs(layout, PS, &pages, free, main, 9);
        assert_eq!(file.len(), (SHARED_LEVELS as usize + 4) * PS);
        // Holds a copy target: on the disk (`O_DIRECT`, see
        // `common::disk_tempdir`).
        let dir = common::disk_tempdir();
        let data = dir.path().join("data.mdb");
        std::fs::write(&data, &file).unwrap();
        let path = dir.path().to_path_buf();
        let w = what.clone();
        bounded(&what, move || {
            let env = open_rw(&path, 2);
            let mut txn = env.begin_rw_txn().unwrap();
            let r = txn.put(Dbi::MAIN, b"b", b"v", WriteFlags::empty());
            expect_corrupted(&format!("{w}: put"), r);
            match txn.commit() {
                Err(Error::Mdb(MdbError::BadTxn)) => {}
                r => panic!("{w}: commit after the put: expected MDB_BAD_TXN, got {r:?}"),
            }
            expect_corrupted(&format!("{w}: freelist"), env.freelist());
            let compact = path.join("compact");
            std::fs::create_dir(&compact).unwrap();
            expect_corrupted(
                &format!("{w}: compacting copy"),
                env.copy_to_path(&compact, true),
            );
            let txn = env.begin_ro_txn().unwrap();
            let mut c = txn.cursor(Dbi::FREE).unwrap();
            let walk = std::iter::from_fn(|| c.next().transpose()).find_map(Result::err);
            expect_corrupted(&format!("{w}: cursor walk"), walk.map_or(Ok(()), Err));
        });
        let after = std::fs::read(&data).unwrap();
        assert!(after[..file.len()] == file[..], "{what}: file changed");
    }
}

/// A main DB whose branch pages share their children: 20 levels of fan-out
/// 4 over a leaf of three keys.
///
/// A cursor walk returns the three keys over and over, 4^20 times in C.
/// So do `mdb_dump` and every other walk of the tree.
///
/// Here a walk stops with `MDB_CORRUPTED` once it has stepped onto more
/// leaves than the snapshot has pages (`Walk`, `KNOWN_C_BUGS.md` row 50).
/// It has then returned each key at most that many times. This holds
/// forward and backward, in read and in write transactions.
#[test]
fn cursor_walks_over_shared_children_stop() {
    use rlmdb::CursorOp;
    for layout in [&V09, &V10] {
        let what = format!("{:?}", layout.format);
        let leaf: &[(&[u8], &[u8])] = &[(b"a", b"1"), (b"m", b"2"), (b"z", b"3")];
        let pages = shared_tree(layout, 2, SHARED_LEVELS, 4, leaf, |i| vec![b'a' + i as u8]);
        let file = file_with(layout, PS, &pages, shared_db(2, SHARED_LEVELS, 3));
        let dir = common::tempdir();
        std::fs::write(dir.path().join("data.mdb"), &file).unwrap();
        let path = dir.path().to_path_buf();
        let w = what.clone();
        let pages_in_file = (file.len() / PS) as u64;
        bounded(&what, move || {
            let env = open_rw(&path, 2);
            // The walk stops at the page count of the snapshot
            // (`TxnCore::walk_limit`). That is at most one leaf per step,
            // with three items on each.
            let most = 3 * (pages_in_file + 1);
            for op in [CursorOp::Next, CursorOp::Prev] {
                let txn = env.begin_ro_txn().unwrap();
                let mut c = txn.cursor(Dbi::MAIN).unwrap();
                let mut items = 0u64;
                let r = loop {
                    match c.get(None, None, op) {
                        Ok(Some(_)) => items += 1,
                        r => break r,
                    }
                };
                expect_corrupted(&format!("{w}: {op:?}"), r);
                assert!(items > 3 && items <= most, "{w}: {op:?}: {items} items");

                let mut txn = env.begin_rw_txn().unwrap();
                let c = txn.open_cursor(Dbi::MAIN).unwrap();
                let r = loop {
                    match txn.cursor_get(c, None, None, op) {
                        Ok(Some(_)) => {}
                        r => break r.map(|_| ()),
                    }
                };
                expect_corrupted(&format!("{w}: {op:?} in a write transaction"), r);
            }
        });
    }
}

/// A sound tree that a write transaction keeps changing under a walking
/// cursor, as a queue. At each step the cursor moves to the next item, one
/// item is appended at the end and the one 1000 items behind the cursor is
/// deleted.
///
/// Pages emptied behind the cursor are reused for the new leaves ahead of
/// it. So the cursor steps onto many more leaves than the file has pages.
/// Each of those leaves was allocated in the transaction, which
/// `TxnCore::walk_limit` counts. So the walk is not taken for one over
/// shared children.
#[test]
fn queue_walks_in_a_write_txn_are_not_bounded_by_the_file() {
    use rlmdb::CursorOp;
    const ITEMS: usize = 2000;
    const LAG: usize = 1000;
    const STEPS: usize = 40_000;
    let dir = common::tempdir();
    let env = rlmdb::Environment::builder()
        .map_size(64 << 20)
        .open(dir.path())
        .unwrap();
    let key = |i: usize| format!("q{i:07}").into_bytes();
    let value = [b'v'; 100];
    let mut txn = env.begin_rw_txn().unwrap();
    for i in 0..ITEMS {
        txn.put(Dbi::MAIN, &key(i), &value, WriteFlags::empty())
            .unwrap();
    }
    txn.commit().unwrap();

    let mut txn = env.begin_rw_txn().unwrap();
    let c = txn.open_cursor(Dbi::MAIN).unwrap();
    let mut r = txn.cursor_get(c, None, None, CursorOp::First);
    for i in 0..STEPS {
        let (k, _) = r.unwrap().expect("an item under the cursor");
        assert_eq!(k, key(i));
        txn.put(Dbi::MAIN, &key(ITEMS + i), &value, WriteFlags::empty())
            .unwrap();
        if i >= LAG {
            txn.del(Dbi::MAIN, &key(i - LAG), None).unwrap();
        }
        r = txn.cursor_get(c, None, None, CursorOp::Next);
    }
    drop(r);
    txn.commit().unwrap();
    // An item takes more than 110 bytes of a page. So the walk stepped
    // onto at least this many leaves.
    let leaves = STEPS / (env.page_size() / 110) - 1;
    let pages = env.info().unwrap().last_pgno + 1;
    assert!(leaves > 2 * pages, "{leaves} leaves, {pages} pages");
}

/// Emptying a main DB whose branch pages share their children.
///
/// C's `mdb_drop0` puts every page on the free list once per path to it.
/// So the commit stores a free list that names pages twice. For a 7-page
/// file of 3 levels of fan-out 3 that is 41 entries, and "bad sequence" in
/// `mdb_stat -ff`. Every later write transaction then hands a page out
/// twice. Those of rlmdb failed with `MDB_CORRUPTED`. With 20 levels of 4
/// the list outgrows memory first.
///
/// `clear_db` fails with `MDB_CORRUPTED` once the walk has visited more
/// pages than the file has, or listed more (`KNOWN_C_BUGS.md` row 50). It
/// does so also where it scans the leaves, which it does here because
/// `md_overflow_pages` says that there are overflow pages. The file stays
/// as it was.
///
/// A root that names one leaf twice gets past that check: three entries in
/// a file of four pages. Its commit fails, because the free list is not
/// strictly descending.
#[test]
fn drops_of_shared_children_stop() {
    for layout in [&V09, &V10] {
        let leaf: &[(&[u8], &[u8])] = &[(b"a", b"1"), (b"m", b"2"), (b"z", b"3")];
        let sep = |i: usize| vec![b'a' + i as u8];
        let shapes = [
            (3, 3, 0, "3 levels of 3"),
            (SHARED_LEVELS, 4, 0, "20 levels of 4"),
            (SHARED_LEVELS, 4, 1, "20 levels of 4, leaves scanned"),
        ];
        for (levels, fanout, overflow_pages, shape) in shapes {
            let what = format!("{:?}: {shape}", layout.format);
            let pages = shared_tree(layout, 2, levels, fanout, leaf, sep);
            let main = Db {
                overflow_pages,
                ..shared_db(2, levels, 3)
            };
            let file = file_with(layout, PS, &pages, main);
            let dir = common::tempdir();
            let data = dir.path().join("data.mdb");
            std::fs::write(&data, &file).unwrap();
            let path = dir.path().to_path_buf();
            let w = what.clone();
            bounded(&what, move || {
                let env = open_rw(&path, 2);
                let mut txn = env.begin_rw_txn().unwrap();
                expect_corrupted(&format!("{w}: clear_db"), txn.clear_db(Dbi::MAIN));
                match txn.commit() {
                    Err(Error::Mdb(MdbError::BadTxn)) => {}
                    r => panic!("{w}: commit: expected MDB_BAD_TXN, got {r:?}"),
                }
            });
            let after = std::fs::read(&data).unwrap();
            assert!(after[..file.len()] == file[..], "{what}: file changed");
        }

        let what = format!("{:?}: one leaf twice", layout.format);
        let pages = vec![
            leaf_of(layout, PS, 2, &[b"a", b"m"]),
            branch_of(layout, PS, 3, &[(b"", 2), (b"m", 2)]),
        ];
        let main = Db {
            depth: 2,
            branch_pages: 1,
            leaf_pages: 1,
            entries: 2,
            root: 3,
            ..Db::default()
        };
        let file = file_with(layout, PS, &pages, main);
        let dir = common::tempdir();
        let data = dir.path().join("data.mdb");
        std::fs::write(&data, &file).unwrap();
        let env = open_rw(dir.path(), 2);
        let mut txn = env.begin_rw_txn().unwrap();
        txn.clear_db(Dbi::MAIN).unwrap();
        expect_corrupted(&format!("{what}: commit"), txn.commit());
        let mut txn = env.begin_rw_txn().unwrap();
        txn.put(Dbi::MAIN, b"b", b"2", WriteFlags::empty()).unwrap();
        txn.commit().unwrap();
        drop(env);
        let after = std::fs::read(&data).unwrap();
        assert!(
            after[2 * PS..file.len()] == file[2 * PS..],
            "{what}: pages changed"
        );
    }
}
