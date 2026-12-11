//! The write path of the LMDB 1.0 format against C LMDB 1.0.
//!
//! This is the lock-step differential harness of
//! `rlmdb/tests/common/differential.rs`. The C side is `writeops10`, which
//! is `rlmdb/tests/c/writeops.c` built against the 1.0 library (see
//! `build.rs`). The other side is `rlmdb` with `Format::V10`. The tests
//! run at the page sizes that 1.0 can use: 1 KiB, as 1.0's own `mtest`
//! does, and 4, 16 and 64 KiB.
//!
//! Every step must agree: the return codes and the position of every
//! cursor. The committed environments must:
//!
//! * have the same contents (`mdb_dump10`),
//! * pass the C 1.0 page audit (`cpeer10 check-freelist`),
//! * hold the same pages in the same places with the same bytes where they
//!   matter, `mp_txnid` and the `MDB_ovpage` of overflow nodes included
//!   (`interop::pagecmp`).
//!
//! The two sides run as separate processes on separate environments.
//! (comment review: this went on to say that the lock file, "still
//! version 1 in rlmdb", does not meet a C 1.0 peer here. rlmdb writes
//! version 2 for 1.0 environments now. Say what the separation is for.)

#[path = "../../rlmdb/tests/common/differential.rs"]
mod differential;

use std::path::Path;
use std::process::Command;

use differential::{hex, splitmix64, Ops, Oracle, Profile, Round};
use interop::bins;
use rlmdb::consts::*;
use rlmdb::Format;

/// C LMDB 1.0 with environments of `page_size` bytes per page.
struct C10 {
    page_size: usize,
    /// Rust side's dirty-page limit ([`Oracle::dirty_limit`]).
    dirty_limit: Option<usize>,
    /// The C side: [`bins::writeops10`], or [`bins::writeops10_ndebug`].
    writeops: &'static Path,
    /// Environment flags of both sides ([`Oracle::env_flags`]).
    env_flags: u32,
}

impl C10 {
    fn new(page_size: usize) -> C10 {
        C10 {
            page_size,
            dirty_limit: None,
            writeops: bins::writeops10(),
            env_flags: 0,
        }
    }

    /// The same with C 1.0 built with `-DNDEBUG`. It is for a script on
    /// which the upstream build asserts although C's arithmetic is right,
    /// see `diff10_dupfixed_1byte_upper_wraps`.
    fn ndebug(self) -> C10 {
        C10 {
            writeops: bins::writeops10_ndebug(),
            ..self
        }
    }
}

/// Runs a C 1.0 program and returns stdout. Panics on failure.
fn run(prog: &Path, args: &[&str]) -> String {
    let out = Command::new(prog).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{} {args:?}: {}",
        prog.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // On Windows the C tools end lines with "\r\n", because of the text
    // mode of the C runtime.
    if cfg!(windows) {
        text.replace("\r\n", "\n")
    } else {
        text
    }
}

impl Oracle for C10 {
    fn writeops(&self) -> &Path {
        self.writeops
    }

    fn format(&self) -> Format {
        Format::V10
    }

    fn page_size(&self) -> Option<usize> {
        Some(self.page_size)
    }

    fn dirty_limit(&self) -> Option<usize> {
        self.dirty_limit
    }

    fn env_flags(&self) -> u32 {
        self.env_flags
    }

    // The Rust side closes its environment before the C 1.0 tools open
    // it. (comment review: the reason given here was that C 1.0 refuses
    // the version 1 lock file of rlmdb. rlmdb writes version 2 for 1.0
    // environments now. With `true` the tests of this file pass on macOS.
    // Check Linux, then return `true` or remove the setting.)
    fn shares_open_environments(&self) -> bool {
        false
    }

    fn dump(&self, env: &Path, db: &str) -> String {
        // The data lines only: the header holds the map address.
        let text = run(bins::mdb_dump10(), &["-s", db, env.to_str().unwrap()]);
        text.split_once("HEADER=END\n")
            .map_or(text.clone(), |(_, data)| data.to_owned())
    }

    fn check_freelist(&self, env: &Path) -> (i32, String, String) {
        let out = Command::new(bins::cpeer10())
            .args(["check-freelist", env.to_str().unwrap()])
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn page_usage(&self, env: &Path) -> String {
        run(bins::mdb_stat10(), &["-a", "-f", env.to_str().unwrap()])
    }

    fn after_round(&self, c_env: &Path, rust_env: &Path, tag: &str) {
        if self.env_flags & MDB_WRITEMAP != 0 {
            // Both data files have the same length. On Unix both sides
            // extended it to the map size. On Windows a 1.0 file grows with
            // the pages written instead.
            let len = |env: &Path| std::fs::metadata(env.join("data.mdb")).unwrap().len();
            assert_eq!(len(c_env), len(rust_env), "{tag}: data file lengths");
            assert!(
                cfg!(windows) || len(c_env) >= 64 << 20,
                "{tag}: data file shorter than the map"
            );
        }
        if let Err(e) = interop::pagecmp::compare_data_files(
            &c_env.join("data.mdb"),
            &rust_env.join("data.mdb"),
        ) {
            panic!("{tag}: page size {}: files differ: {e}", self.page_size);
        }
    }
}

/// The page sizes of the profile tests.
const PAGE_SIZES: [usize; 4] = [1024, 4096, 16384, 65536];

/// 1.0's `me_nodemax` for pages of `ps` bytes.
fn nodemax(ps: usize) -> usize {
    (((ps - 24) / 2) & !1) - 2
}

/// `p` with the generator kept out of `KNOWN_C_BUGS.md` row 32 for pages
/// of `ps` bytes, see `Profile::appenddup_nodemax`.
fn for_page_size(mut p: Profile, ps: usize) -> Profile {
    p.appenddup_nodemax = Some(nodemax(ps));
    p
}

/// Runs `p` at every page size. `p()` rebuilds it for each page size.
fn run_profiles(p: impl Fn() -> Profile, seed: u64, rounds: usize, n: usize) {
    let test = std::thread::current()
        .name()
        .unwrap_or("run_profiles")
        .to_owned();
    for ps in interop::scope::page_sizes(&test, PAGE_SIZES) {
        eprintln!("page size {ps}");
        let p = for_page_size(p(), ps);
        differential::run_profile(&C10::new(ps), p, seed + ps as u64, rounds, n);
    }
}

#[test]
fn diff10_plain() {
    run_profiles(
        || Profile {
            big: true,
            ..Profile::new(0, 300)
        },
        0x1d1,
        6,
        600,
    );
}

#[test]
fn diff10_plain_small_keyspace() {
    run_profiles(
        || Profile {
            big: true,
            ..Profile::new(0, 40)
        },
        0x1d2,
        6,
        400,
    );
}

#[test]
fn diff10_intkey() {
    run_profiles(|| Profile::new(MDB_INTEGERKEY, 500), 0x1d3, 4, 600);
}

#[test]
fn diff10_revkey() {
    run_profiles(
        || Profile {
            big: true,
            ..Profile::new(MDB_REVERSEKEY, 200)
        },
        0x1d8,
        3,
        600,
    );
}

#[test]
fn diff10_dupsort() {
    run_profiles(|| Profile::new(MDB_DUPSORT, 30), 0x1d4, 6, 800);
}

#[test]
fn diff10_dupsort_wide() {
    run_profiles(|| Profile::new(MDB_DUPSORT, 200), 0x1d5, 4, 800);
}

#[test]
fn diff10_dupfixed() {
    run_profiles(
        || Profile {
            dupfixed_size: Some(16),
            ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 20)
        },
        0x1d6,
        6,
        800,
    );
}

/// `MDB_DUPFIXED` items over a quarter page, which only 1.0 allows. In 0.9
/// items are at most 511 bytes and pages at least 4 KiB.
///
/// The second item of a key turns its single item into a sub-DB at once,
/// because the fake sub-page, with two items and room for two more, is
/// larger than a page. C's unsigned offset arithmetic wraps there and
/// still gives the root its `mp_upper`. rlmdb must write the same page.
/// It once panicked on the subtraction.
///
/// With 64 KiB pages and items over 16 KiB the fake sub-page is larger
/// than 64 KiB. Its 16-bit `mp_upper` wraps too, and C's sum wraps back.
/// A debug build of rlmdb once panicked there.
#[test]
fn diff10_dupfixed_items_over_a_quarter_page() {
    for (ps, size) in [
        (512, 150),
        (512, 186),
        (1024, 300),
        (1024, 442),
        (65536, 20000),
        (65536, 32698),
    ] {
        if !interop::scope::at_page_size("diff10_dupfixed_items_over_a_quarter_page", ps) {
            continue;
        }
        eprintln!("page size {ps}, items of {size} bytes");
        let p = for_page_size(
            Profile {
                dupfixed_size: Some(size),
                ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 20)
            },
            ps,
        );
        // Items of 20 and 32 KiB: fewer and shorter rounds.
        let (rounds, n) = if ps == 65536 { (2, 60) } else { (4, 300) };
        differential::run_profile(&C10::new(ps), p, 0x1da + size as u64, rounds, n);
    }
}

/// `MDB_DUPFIXED` items of 1 byte, and of 2 and 3 bytes as neighbours
/// (`rlmdb/tests/write_differential.rs`, `diff_dupfixed_small_items`).
///
/// With 1-byte items `mp_upper` of a `P_LEAF2` page grows past its end. At
/// 256 and 512 bytes per page the 256 possible 1-byte values also go to
/// sub-DBs, whose `P_LEAF2` pages split and merge when one key has most
/// of them. The larger pages keep them on sub-pages.
#[test]
fn diff10_dupfixed_small_items() {
    for ps in interop::scope::page_sizes(
        "diff10_dupfixed_small_items",
        [256, 512].into_iter().chain(PAGE_SIZES),
    ) {
        for size in [1, 2, 3] {
            eprintln!("page size {ps}, items of {size} bytes");
            let p = for_page_size(
                Profile {
                    dupfixed_size: Some(size),
                    ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 4)
                },
                ps,
            );
            differential::run_profile(&C10::new(ps), p, 0x1f0 + size as u64 + ps as u64, 4, 1200);
        }
    }
    // One key at 256-byte pages. Its 1-byte items fill the 232 slots of a
    // `P_LEAF2` page of its sub-DB, which splits and merges again.
    if !interop::scope::at_page_size("diff10_dupfixed_small_items, one key", 256) {
        return;
    }
    eprintln!("page size 256, items of 1 byte, one key");
    let p = for_page_size(
        Profile {
            dupfixed_size: Some(1),
            ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 1)
        },
        256,
    );
    differential::run_profile(&C10::new(256), p, 0x1fe, 4, 3000);
}

/// [`differential::dupfixed_1byte_script`] at every page size. At 256
/// bytes per page the sub-DB of the key splits its `P_LEAF2` page of
/// 1-byte items, then merges and rebalances them as they are deleted.
#[test]
fn diff10_dupfixed_1byte_script() {
    let p = Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 0);
    for ps in interop::scope::page_sizes(
        "diff10_dupfixed_1byte_script",
        [256, 512].into_iter().chain(PAGE_SIZES),
    ) {
        let ops = differential::dupfixed_1byte_script();
        assert_eq!(
            differential::run_round(&C10::new(ps), &p, 2, Ops::List(ops), "1byte"),
            Round::Same,
            "page size {ps}"
        );
    }
}

/// A `P_LEAF2` page whose stored `mp_upper` wraps.
///
/// With 64 KiB pages a key of 1.0's largest size (32,698 bytes) leaves
/// almost no room for a sub-page. So its 1-byte items soon go to a sub-DB,
/// all of them on its leaf. The leaf starts with `mp_upper` 65,512. Each
/// item raises it by one (see `diff10_dupfixed_small_items`), and the 24th
/// wraps it to 0, while `mp_lower` is 48.
///
/// C's `SIZELEFT` is 16-bit, so its free space stays exact (65,488 bytes).
/// C keeps the 100 items of this script, the 1-byte values 0..99 in order,
/// on that one page. rlmdb must do the same. It once took the free space
/// for 0 when `mp_upper` was below `mp_lower`. It then split on every
/// later put and ran out of the 8-page map, with `MDB_MAP_FULL` at the
/// 37th put. With more room it wrote other pages than C.
///
/// The longer [`differential::dupfixed_1byte_script_for`] with the same
/// key then takes the page to all 256 values and deletes them again. That
/// covers merges and the `PAGEFILL` of the wrapped page.
///
/// C with its default (upstream) flags asserts
/// `MP_UPPER(mp) >= MP_LOWER(mp)` at the top of `mdb_node_add` once
/// `mp_upper` wrapped. So the C side here is `writeops10_ndebug`: C 1.0
/// built with `-DNDEBUG`, as release builds are (`interop/build.rs`). No
/// 0.9 page wraps (`rlmdb/tests/write_differential.rs`,
/// `diff_dupfixed_1byte_max_key`).
#[test]
fn diff10_dupfixed_1byte_upper_wraps() {
    const PS: usize = 65536;
    if !interop::scope::at_page_size("diff10_dupfixed_1byte_upper_wraps", PS) {
        return;
    }
    let key = vec![b'K'; nodemax(PS) - 8 - 48];
    assert_eq!(key.len(), 32698, "mdb_env_get_maxkeysize");
    let p = Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 0);
    let c = C10::new(PS).ndebug();
    for pages in [8, 1024] {
        let ops = differential::dupfixed_1byte_puts(&key, 100);
        let r = differential::run_round_sized(&c, &p, 2, Ops::List(ops), "wrap", pages * PS);
        assert_eq!(r, Round::Same, "map of {pages} pages");
    }
    let ops = differential::dupfixed_1byte_script_for(&key);
    let r = differential::run_round(&c, &p, 2, Ops::List(ops), "wrap-script");
    assert_eq!(r, Round::Same);
}

/// `MDB_CURRENT` replacing the only item of a key in an `MDB_DUPSORT` DB
/// ([`differential::current_single_item_script`]), at every page size that
/// 1.0 allows. The keys have 103 bytes, or fewer where keys are limited to
/// less.
///
/// Items that do not fit a node with the key are deleted and inserted, as
/// C's `mdb_cursor_del` + `mdb_cursor_put` do. C's `MDB_CURRENT` would put
/// them on overflow pages (`KNOWN_C_BUGS.md` row 38). With 4 KiB pages
/// that includes the reproducer of the Go port: an item of 1978 bytes, the
/// maximum, replacing one under a 103-byte key, then a second duplicate.
/// The files must agree page for page.
#[test]
fn diff10_current_single_item() {
    let p = Profile::new(MDB_DUPSORT, 0);
    for ps in interop::scope::page_sizes(
        "diff10_current_single_item",
        [256, 512].into_iter().chain(PAGE_SIZES),
    ) {
        let maxkey = nodemax(ps) - 56;
        let ops =
            differential::current_single_item_script(nodemax(ps), maxkey, true, maxkey.min(103));
        assert!(ops.iter().any(|op| op.starts_with("cr:")), "page size {ps}");
        assert_eq!(
            differential::run_round(&C10::new(ps), &p, 2, Ops::List(ops), "current"),
            Round::Same,
            "page size {ps}"
        );
    }
}

/// `KNOWN_C_BUGS.md` row 38 ([`differential::single_item_on_overflow_pages`]):
/// C 1.0's `MDB_CURRENT` leaves the only item of a key on overflow pages.
///
/// The items have the maximum key size, and the keys 103 bytes or the
/// maximum. With 4 KiB pages that is the shape of the Go port. The next
/// duplicate put of rlmdb reads the item through its overflow pages and
/// frees them. Its other changes of the item are right too, in a
/// `MDB_DUPSORT` and a `MDB_DUPFIXED` DB. C 1.0 audits and reads every
/// result.
#[test]
fn c10_single_item_on_overflow_pages() {
    for ps in interop::scope::page_sizes(
        "c10_single_item_on_overflow_pages",
        [256, 1024, 4096, 65536],
    ) {
        let maxkey = nodemax(ps) - 56;
        for flags in [MDB_DUPSORT, MDB_DUPSORT | MDB_DUPFIXED] {
            eprintln!("page size {ps}, flags {flags:#x}");
            differential::single_item_on_overflow_pages(
                &C10::new(ps),
                flags,
                maxkey.min(103),
                maxkey,
            );
        }
    }
}

/// `KNOWN_C_BUGS.md` row 56: `MDB_CURRENT` replacing a duplicate in a sub-DB
/// tree where C's in-place replacement leaves the new item in a leaf that
/// searches do not look in.
///
/// The script is [`differential::current_dup_outside_leaf_script`], with
/// 320 items of a 24th of the page, at least 8 bytes. rlmdb deletes and
/// inserts there. It must leave the file that C 1.0's `mdb_cursor_del` +
/// `mdb_cursor_put` leave, page for page. The other replacements are C's
/// `MDB_CURRENT` in place, only with items of the same size. C 1.0 writes
/// others over the old key (ITS#8447 in the 1.0 section of
/// `KNOWN_C_BUGS.md`).
///
/// The test runs at 256 B, 1 KiB, 4 KiB and 64 KiB pages, in an
/// `MDB_DUPSORT` and an `MDB_DUPFIXED` DB, also with a dirty limit of 16
/// pages on the Rust side.
#[test]
fn diff10_current_dup_outside_leaf() {
    for ps in
        interop::scope::page_sizes("diff10_current_dup_outside_leaf", [256, 1024, 4096, 65536])
    {
        let maxkey = nodemax(ps) - 56;
        let item_len = (ps / 24).min(maxkey - 1).max(8);
        for dbflags in [MDB_DUPSORT, MDB_DUPSORT | MDB_DUPFIXED] {
            let p = Profile::new(dbflags, 0);
            for dirty_limit in [None, Some(16)] {
                let o = C10 {
                    dirty_limit,
                    ..C10::new(ps)
                };
                let ops = differential::current_dup_outside_leaf_script(
                    &o, dbflags, item_len, 320, false,
                );
                assert!(
                    ops.iter().filter(|op| op.starts_with("cr:")).count() >= 3,
                    "page size {ps}, flags {dbflags:#x}"
                );
                let tag = format!("current-outside-{ps}-{dbflags:#x}-dirty{dirty_limit:?}");
                assert_eq!(
                    differential::run_round(&o, &p, 2, Ops::List(ops), &tag),
                    Round::Same,
                    "{tag}"
                );
            }
        }
    }
}

/// `KNOWN_C_BUGS.md` row 58: `MDB_CURRENT` with a key that is not the
/// cursor's ([`differential::current_other_key_script`]).
///
/// * Where C 1.0 keeps the old key, both sides put with the other key.
///   That is the case for data of the same size, overflow pages
///   overwritten in place, and duplicates of the same size.
/// * Where C 1.0 would write the other key over the node, C puts with the
///   key of the cursor and Rust with the other one. rlmdb keeps the key of
///   the cursor, and must leave the file that C 1.0 leaves for the right
///   key, page for page.
///
/// The test runs at 256 B, 1 KiB, 4 KiB and 64 KiB pages, in a plain, an
/// `MDB_DUPSORT` and an `MDB_DUPFIXED` DB, also with a dirty limit of 16
/// pages on the Rust side.
#[test]
fn diff10_current_other_key() {
    for ps in interop::scope::page_sizes("diff10_current_other_key", [256, 1024, 4096, 65536]) {
        let maxkey = nodemax(ps) - 56;
        for dbflags in [0, MDB_DUPSORT, MDB_DUPSORT | MDB_DUPFIXED] {
            let p = Profile::new(dbflags, 0);
            let ops =
                differential::current_other_key_script(dbflags, ps, nodemax(ps), maxkey, true);
            let current = format!(":{MDB_CURRENT}");
            assert!(
                ops.iter()
                    .filter(|op| op.starts_with("cp:") && op.ends_with(&current))
                    .count()
                    >= 10,
                "page size {ps}, flags {dbflags:#x}"
            );
            for dirty_limit in [None, Some(16)] {
                let o = C10 {
                    dirty_limit,
                    ..C10::new(ps)
                };
                let tag = format!("current-other-key-{ps}-{dbflags:#x}-dirty{dirty_limit:?}");
                assert_eq!(
                    differential::run_round(&o, &p, 2, Ops::List(ops.clone()), &tag),
                    Round::Same,
                    "{tag}"
                );
            }
        }
    }
}

#[test]
fn diff10_intdup() {
    run_profiles(
        || Profile {
            dupfixed_size: Some(8),
            ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED | MDB_INTEGERDUP, 20)
        },
        0x1d7,
        5,
        800,
    );
}

#[test]
fn diff10_deep_plain() {
    run_profiles(
        || Profile {
            big: true,
            long_keys: true,
            ..Profile::new(0, 3000)
        },
        0x1da,
        2,
        3000,
    );
}

#[test]
fn diff10_deep_dupsort() {
    run_profiles(
        || Profile {
            long_keys: true,
            ..Profile::new(MDB_DUPSORT, 600)
        },
        0x1db,
        2,
        3000,
    );
}

#[test]
fn diff10_nested_plain() {
    run_profiles(
        || Profile {
            big: true,
            nested: true,
            drops: true,
            ..Profile::new(0, 300)
        },
        0x1e1,
        5,
        800,
    );
}

#[test]
fn diff10_nested_dupsort() {
    run_profiles(
        || Profile {
            nested: true,
            drops: true,
            ..Profile::new(MDB_DUPSORT, 40)
        },
        0x1e2,
        5,
        800,
    );
}

#[test]
fn diff10_nested_dupfixed() {
    run_profiles(
        || Profile {
            nested: true,
            drops: true,
            dupfixed_size: Some(16),
            ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 20)
        },
        0x1e3,
        4,
        800,
    );
}

/// Rust spills, with a dirty limit of 256 pages, where C does not. Every
/// step and the files must still agree.
#[test]
fn diff10_spilling_rust_side() {
    for ps in interop::scope::page_sizes("diff10_spilling_rust_side", PAGE_SIZES) {
        for (p, seed) in [
            (
                Profile {
                    big: true,
                    nested: true,
                    ..Profile::new(0, 300)
                },
                0x1f1,
            ),
            (
                Profile {
                    nested: true,
                    ..Profile::new(MDB_DUPSORT, 40)
                },
                0x1f2,
            ),
        ] {
            let o = C10 {
                dirty_limit: Some(256),
                ..C10::new(ps)
            };
            differential::run_profile(&o, for_page_size(p, ps), seed + ps as u64, 3, 1200);
        }
    }
}

/// A scripted round: nested transactions around bulk loads, drops and
/// clears in children, and cursor moves in between, as in the 0.9 tests.
#[test]
fn diff10_nested_script() {
    let ops: Vec<String> = [
        "b:300:1:40",
        "g:0:0",
        "g:1:6",
        "nb",
        "b:500:2:100",
        "g:0:0",
        "nb",
        "b:200:3:3000",
        "g:1:6",
        "dr:0",
        "g:0:0",
        "na",
        "b:100:4:9000",
        "nc",
        "g:0:8",
        "g:1:8",
        "nb",
        "dr:0",
        "na",
        "g:0:8",
        "nb",
        "dr:0",
        "b:50:5:20",
        "nc",
        "g:0:0",
        "dr:1",
        "b:400:6:500",
        "nb",
        "nb",
        "b:400:7:5000",
        "nc",
        "g:0:6",
        "nc",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for ps in interop::scope::page_sizes("diff10_nested_script", PAGE_SIZES) {
        let p = Profile::new(0, 0);
        assert_eq!(
            differential::run_round(&C10::new(ps), &p, 2, Ops::List(ops.clone()), "script"),
            Round::Same
        );
    }
}

/// In-place overwrites of overflow values and of sub-page duplicates, with
/// odd key and data sizes.
///
/// The overflow values get the same size, a smaller one and a larger one,
/// also in a nested transaction. 1.0 pads keys and data to even lengths.
#[test]
fn diff10_overwrites() {
    let k = |i: u32| hex(format!("key{i:03}{}", "z".repeat(i as usize % 3)).as_bytes());
    let v = |n: usize, b: u8| hex(&vec![b; n]);
    for ps in interop::scope::page_sizes("diff10_overwrites", PAGE_SIZES) {
        let big = 3 * ps + 7;
        let mut ops: Vec<String> = Vec::new();
        for i in 0..60u32 {
            ops.push(format!("p:{}:{}:0", k(i), v(big + i as usize, b'a')));
        }
        for i in 0..60u32 {
            let len = match i % 4 {
                0 => big + i as usize,   // same size
                1 => big - ps,           // fewer pages
                2 => big + 2 * ps,       // more pages
                _ => 5 + i as usize % 3, // inline again
            };
            ops.push(format!("p:{}:{}:0", k(i), v(len, b'b')));
        }
        ops.push("nb".into());
        for i in (0..60u32).step_by(3) {
            ops.push(format!("p:{}:{}:0", k(i), v(big, b'c')));
        }
        ops.push("nc".into());
        ops.push("nb".into());
        for i in (1..60u32).step_by(5) {
            ops.push(format!("d:{}", k(i)));
        }
        ops.push("na".into());
        let p = Profile::new(0, 0);
        assert_eq!(
            differential::run_round(&C10::new(ps), &p, 1, Ops::List(ops), "overwrite"),
            Round::Same,
            "page size {ps}"
        );
    }
}

/// Transactions that dirty more pages than a dirty list holds
/// (`MDB_IDL_UM_MAX`), in lock step with C 1.0, so that both spill. With
/// 1 KiB pages that is about 150 MiB per side.
///
/// Afterwards `mdb_stat10 -a -f` and the files agree page for page. That
/// requires that the same pages were spilled and that every spilled page
/// carries C's `mp_txnid`.
#[test]
#[ignore]
fn diff10_spill_full_size() {
    let ps: usize = 1024;
    let len = ps - 100; // one overflow page per value
    let n = MDB_IDL_UM_MAX + 20_000;
    let key = |seed: u64, i: usize| {
        let mut st = seed;
        let words_per_item = 1 + len.div_ceil(8);
        for _ in 0..i * words_per_item {
            splitmix64(&mut st);
        }
        hex(&splitmix64(&mut st).to_le_bytes())
    };
    let mut ops: Vec<String> = vec![format!("b:{n}:1:{len}"), "g:0:0".into(), "g:1:6".into()];
    ops.push("nb".into());
    ops.push(format!("b:300:2:{len}"));
    for i in [3usize, 77, 1000, 50_000] {
        ops.push(format!("p:{}:{}:0", key(1, i), hex(b"small")));
    }
    ops.push(format!("g:2:{MDB_SET}:{}", key(1, 1000)));
    ops.push("nc".into());
    for i in [5usize, 6, 9000, 120_000] {
        ops.push(format!("d:{}", key(1, i)));
    }
    ops.push(format!("b:20000:3:{len}"));
    ops.push("g:0:8".into());
    let p = Profile::new(0, 0);
    let map = (n + 30_000) * ps * 3 / 2;
    assert_eq!(
        differential::run_round_sized(&C10::new(ps), &p, 2, Ops::List(ops), "spill", map),
        Round::Same
    );
}

/// The two-phase commit of LMDB 1.0 against C 1.0, at 256 B to 64 KiB
/// pages.
///
/// The scripts end transactions in these ways:
///
/// * `tp`: `mdb_txn_prepare` and then `mdb_txn_commit`,
/// * `ta`: `mdb_txn_prepare` and then `mdb_txn_abort`,
/// * `rb:0`: a commit that `mdb_env_rollback` takes back,
/// * `rb:1`: a rollback that is refused.
///
/// Every step agrees. At every `tp` the file of each side between the
/// phases is its committed file with the meta pages from before
/// (`differential::check_between`). The committed files are the same page
/// by page (`pagecmp`), as they are at the end. This also holds when the
/// Rust side spills.
#[test]
fn diff10_two_phase_commit() {
    for ps in interop::scope::page_sizes("diff10_two_phase_commit", [256, 1024, 4096, 65536]) {
        for (dbflags, dirty_limit) in [(0, None), (MDB_DUPSORT, None), (0, Some(64))] {
            let o = C10 {
                dirty_limit,
                ..C10::new(ps)
            };
            let p = for_page_size(Profile::new(dbflags, 300), ps);
            let tag = format!("2pc-{ps}-{dbflags}-{dirty_limit:?}");
            let ops = differential::two_phase_script(true);
            assert_eq!(
                differential::run_round(&o, &p, 2, Ops::List(ops), &tag),
                Round::Same
            );
        }
    }
}

/// `MDB_WRITEMAP` on both sides, in lock step with C 1.0.
///
/// C 1.0 writes through its map. It keeps no dirty list and does not
/// spill. rlmdb writes through its own map. The test runs at every page
/// size, over plain, duplicate and drop-heavy profiles. It leaves out
/// nested transactions, because both sides refuse them.
///
/// After every round the files agree page for page (`pagecmp`). Both are
/// as long as the map.
///
/// One profile also sets a dirty limit on the Rust side. The limit does
/// not apply with the flag, because C 1.0 never spills then.
///
/// C 1.0 is the `-DNDEBUG` build. The upstream build fails an assertion
/// at the first commit with loose pages before any page came from the
/// free DB. See `KNOWN_C_BUGS.md` row 84.
#[test]
fn diff10_write_map() {
    for ps in interop::scope::page_sizes("diff10_write_map", PAGE_SIZES) {
        for (p, seed, dirty_limit) in [
            (
                Profile {
                    big: true,
                    drops: true,
                    ..Profile::new(0, 300)
                },
                0x2a1,
                None,
            ),
            (
                Profile {
                    drops: true,
                    ..Profile::new(MDB_DUPSORT, 40)
                },
                0x2a2,
                Some(16),
            ),
            (
                Profile {
                    dupfixed_size: Some(16),
                    ..Profile::new(MDB_DUPSORT | MDB_DUPFIXED, 60)
                },
                0x2a3,
                None,
            ),
        ] {
            // The asserting build of C 1.0 stops at a commit with loose
            // pages and no pages read from the free DB. See
            // KNOWN_C_BUGS.md row 84.
            let o = C10 {
                env_flags: MDB_WRITEMAP,
                dirty_limit,
                ..C10::new(ps).ndebug()
            };
            differential::run_profile(&o, for_page_size(p, ps), seed + ps as u64, 3, 800);
        }
    }
}

/// A transaction with `MDB_WRITEMAP` that dirties more pages than a dirty
/// list holds, in lock step with C 1.0.
///
/// A dirty list holds `MDB_IDL_UM_MAX` pages. With the flag, C 1.0 keeps
/// no dirty list. Neither side spills or runs out of room, and the files
/// agree page for page.
#[test]
#[ignore]
fn diff10_write_map_full_size() {
    let ps: usize = 1024;
    let len = ps - 100; // one overflow page per value
    let n = MDB_IDL_UM_MAX + 20_000;
    let ops: Vec<String> = vec![
        format!("b:{n}:1:{len}"),
        "g:0:0".into(),
        "g:1:6".into(),
        format!("b:20000:3:{len}"),
        "g:0:8".into(),
    ];
    let p = Profile::new(0, 0);
    let map = (n + 30_000) * ps * 3 / 2;
    let o = C10 {
        env_flags: MDB_WRITEMAP,
        ..C10::new(ps).ndebug()
    };
    assert_eq!(
        differential::run_round_sized(&o, &p, 2, Ops::List(ops), "write-map-full", map),
        Round::Same
    );
}
