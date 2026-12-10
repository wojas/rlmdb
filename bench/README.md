# rlmdb-bench

Benchmarks of the Rust rewrite (`rlmdb`) against the C library
(`../tests/lmdb-c/0.9`, 0.9.37), with identical workloads and data on both
sides. Results and analysis: [`RESULTS.md`](RESULTS.md).

* **C side**: `c/cbench.c`, linked with `mdb.c`/`midl.c` compiled by
  `build.rs` with the interop test bed's flags (the upstream Makefile's:
  `-O2 -g -pthread -W -Wall -Wno-unused-parameter`).
* **Rust side**: `src/workloads.rs` on `rlmdb`'s byte-level API, built
  with the workspace's release profile (`lto = "thin"`,
  `codegen-units = 1`).
* **Data**: `src/data.rs` and the top of `cbench.c` implement the same
  generator (`splitmix64` with fixed seeds): 16-byte keys, 100-byte values
  (zero-copy slices of a fixed random pool), the same random index streams
  and permutations, so both sides store the same data in the same
  order. The `ls` group has a data set of its own (below), generated
  record by record from the record number, so neither side keeps a copy
  of it in memory. `rlmdb-bench --check-data` verifies that: both sides
  hash everything the generator produces and the driver compares the
  hashes.
* **Timing**: hand-rolled. Every workload runs one warm-up iteration and
  `--reps` timed ones (`CLOCK_MONOTONIC` / `Instant`); the table shows the
  median and the minimum time per operation, operations per second (from
  the median) and the ratio of the medians (Rust / C; above 1 means Rust
  is slower). Each workload group runs in a fresh process per side; the
  side that goes first alternates between groups.

## Running

```sh
cargo run --release -p rlmdb-bench               # everything, both sides (about 10 min on an M1 Pro)
cargo run --release -p rlmdb-bench -- --check-data   # C and Rust generate the same data?
cargo run --release -p rlmdb-bench -- --only read,dupsort --reps 9
cargo run --release -p rlmdb-bench -- --impl rust --only rand_put --raw
cargo run --release -p rlmdb-bench -- --help
# Linux (4 KiB pages), in the Docker container of scripts/linux-test.sh;
# environments go to the container's /tmp (a tmpfs in the VM's memory, see
# scripts/linux-test.sh), not the bind-mounted workspace. The container is
# limited to 2 GiB, the 1.5 GiB tmpfs included, which the default run fits:
scripts/linux-test.sh run --release -p rlmdb-bench -- --dir /tmp/lmdb-bench
```

Options: `--n N` (keys, default 1 000 000; every other size scales with
it), `--reps R` (default 5), `--sync-commits K` (commits of `txn_sync`,
default 1000), `--dir D` (where the environments are created, default the
temp directory; everything is deleted afterwards), `--only G1,G2`,
`--impl both|c|rust`, `--raw` (also print every sample), `--rounds K`
(run every group K times per side, alternating which side goes first;
the samples are pooled), `--writemap` (open every environment with
`MDB_WRITEMAP`, on both sides; `MDB_NOSYNC` stays where the workloads
use it).

### A/B of two versions of `rlmdb`

`--baseline EXE` replaces the C side with the Rust side of another build
of `lmdb-bench`, for measuring a change to the library: build the bench
at the old version, keep the binary, build the new version and compare,
interleaved:

```sh
cargo build --release -p rlmdb-bench && cp target/release/rlmdb-bench /tmp/rlmdb-bench-old
# ... change rlmdb ...
cargo run --release -p rlmdb-bench -- --baseline /tmp/rlmdb-bench-old --rounds 3 --reps 3
```

To compare `rlmdb` with and without `MDB_WRITEMAP`, make the baseline a
wrapper script that runs the same binary with the flag. The workers take
the flag from the environment variable `LMDB_BENCH_WRITEMAP=1`, which
`--writemap` sets for both sides; the script sets it for its side only:

```sh
cargo build --release -p rlmdb-bench
printf '#!/bin/sh\nLMDB_BENCH_WRITEMAP=1 exec %s "$@"\n' \
    "$PWD/target/release/rlmdb-bench" > /tmp/rlmdb-bench-writemap
chmod +x /tmp/rlmdb-bench-writemap
target/release/rlmdb-bench --baseline /tmp/rlmdb-bench-writemap --rounds 3 --reps 3
```

Here "base" is `rlmdb` with `MDB_WRITEMAP` and "new" is `rlmdb` without it.

The machine this was developed on was shared with other heavy jobs, so
interleaved rounds were much more repeatable than two separate runs;
the per-change numbers in `RESULTS.md` and `results/` are all
interleaved A/B runs.

The largest data set is the `ls` group's, about 1.3 GB with 16 KiB
pages and 1.15 GB with 4 KiB pages at the default `--n`; the others are
at most about 0.35 GB (`put_64k`) and 0.2 GB (the 1M-key databases).
Only one exists at a time.

## Workloads

All environments use `MDB_NOSYNC` except `txn_sync`, so the numbers
measure the libraries, not the disk; transactions are committed every
10 000 operations unless stated otherwise. `n` is `--n`.

| group | workload | what is timed |
|---|---|---|
| `seq_put` | `seq_put_append` | `n` puts of ascending keys with `MDB_APPEND` into a new DB |
| `rand_put` | `rand_put` | `n` puts of random keys into a new DB |
| `read` | `rand_get` | `n` `mdb_get` of random existing keys, one read txn |
| | `scan_fwd`, `scan_bwd` | a full `MDB_NEXT` / `MDB_PREV` cursor scan |
| | `readers8_get` | 8 threads, each its own read txn and `n` random gets (wall time, all gets) |
| `overwrite` | `rand_overwrite` | `n` puts overwriting every key once, random order |
| `dupsort` | `dup_put` | `n/10` keys x 10 duplicates (100 bytes) into a new `MDB_DUPSORT` DB |
| | `dup_get_both` | `n` `MDB_GET_BOTH` lookups of random pairs |
| | `dup_next_dup` | for every key in random order: `MDB_SET`, then `MDB_NEXT_DUP` to the end |
| `overflow` | `put_4k`, `put_64k` | `n/20` puts of 4 KiB values, `n/200` puts of 64 KiB values (txn per 1000) |
| | `get_4k`, `get_64k` | `n` random gets, touching the first and last byte |
| `delete` | `del_rand` | delete all `n` keys in random order (the DB is rebuilt untimed per rep) |
| `small_txn` | `txn_nosync` | `n/20` transactions of one put each, `MDB_NOSYNC` |
| | `txn_sync` | `--sync-commits` such transactions with the default (synchronous) commit |
| `mixed` | `mixed_writer` | `n/2000` commits of 100 random overwrites each, while 4 threads scan |
| | `mixed_readers` | entries those 4 scanners read during the writer's run (ns per entry over the writer's wall time) |
| `ls` | `ls_scan` | a Lightning Stream sync scan of the `ls` data set (`5n` records): one read txn, a full `MDB_NEXT` cursor scan reading every value's header txnid and counting those above the last sync (none are); ns per record |
| | `ls_update` | `5n/100` puts of a new value (fresh header, same-size payload) for random existing `ls` keys (duplicates possible), committed every 10 000 puts; ns per put |

The `ls` group loosely simulates [Lightning Stream](https://github.com/PowerDNS/lightningstream)
syncing a PowerDNS Authoritative database (synthetic: no Lightning Stream
code is involved). Its data set has `5n` records (5 million at the
default `--n`): DNS-name-like keys of 20-40 bytes (`<host>.<zone>.<tld>`,
random letters plus the record number in base 36, so they are unique and
in random order) and values of a 24-byte Lightning Stream header
(timestamp, transaction id, version, extra blocks, flags, padding;
big-endian) and a 40-100 byte payload. Every header's transaction id is
at or below the last sync's, so `ls_scan` finds nothing to sync. The
database is built once per group (untimed; random key order, a commit
per 10 000 puts); `ls_scan` runs first, then `ls_update`, which like
`rand_overwrite` writes the same keys in every repetition, each time
with new values (transaction id of the last sync + 1 + repetition), and
does not rebuild the database in between. Afterwards an untimed scan
checks that exactly the updated records are above the last sync.

On macOS (16 KiB pages) 4 KiB values fit in a leaf page; on Linux (4 KiB
pages) they go to overflow pages. 64 KiB values are overflow pages
everywhere.

The C program runs read transactions in the default (TLS) mode; Rust read
transactions always behave like `MDB_NOTLS`. Both open the environment
with a 4 GiB map, 4 DBs, 126 readers.
