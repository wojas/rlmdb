# Supporting the LMDB 0.9 and 1.0 formats in one rlmdb

Status: investigation, 2026-10-30; implemented. Stages 1 to 5 of §7 are
done: the `Layout` descriptor (stage 1), the 1.0 data file (stage 2:
`DESIGN.md`, "The LMDB 1.0 data file"; `COMPATIBILITY.md`), the 1.0 lock
file (stage 3), defaults, `rlmdb.h`, the C API and the tools for 1.0
environments (stage 4) and the interop matrix with C 1.0 (stage 5): every
cross-process scenario runs for every pair of the C 1.0, Rust and C-on-Rust
peers on 1.0 environments, also at 256 B, 1 KiB and 64 KiB pages, and one
process has environments of both formats open next to C peers of both
releases. §4.2–§4.5 describe what was built, §7 what each stage needed.
Open: the format-converting copy (§4.3) and the 1.0 features beyond its
data file (stage 7) but two-phase commit, which is done.

Question: can rlmdb read and write both the LMDB 0.9 (`MDB_DATA_VERSION 1`)
and the LMDB 1.0 (`MDB_DATA_VERSION 3`) formats from one code base, picking
the format per environment at run time? Upstream says no for the C library
("Including such support would only bloat the library", `upgrading.doc` on
`mdb.RE/1.0`); lmdb-go v2 (PowerDNS/lmdb-go#42) gets there by linking both C
libraries under renamed symbols. For rlmdb the answer is yes, and it is a
smaller job than it sounds: the two formats share every structure except the
page header, the node data offset, the overflow reference and the lock-file
header. The engine (B-tree, cursors, free list, spill, copy) is the same.

Sources compared: `mdb.c` of upstream `mdb.RE/0.9` at ff3f48f (0.9.37; its `mdb.c` is a69ce88's, 0.9.36 plus
ITS#10615/10642/10643, vendored in `tests/lmdb-c/0.9`; line numbers below
are from that file) and of upstream `mdb.RE/1.0` at d4dc8e2 (1.0.3: 1.0.2 plus the
same ITS#10642/10643 fixes, vendored in `tests/lmdb-c/1.0`; "mdb10.c"
below). Both commits are in the upstream LMDB repository
(`tests/lmdb-c/README.md`).

## 1. What differs on disk

| Item | 0.9 (`MDB_DATA_VERSION 1`) | 1.0 (`MDB_DATA_VERSION 3`) |
|---|---|---|
| Page header `PAGEHDRSZ` | 16: `pgno, pad, flags, lower/upper` | 24: `pgno, txnid, pad, flags, lower/upper` (mdb10.c 1040) |
| `mp_lower`, `mp_upper`, `mp_ptrs[]` | offsets from the page start (`PAGEBASE 0`) | offsets from the end of the header (`PAGEBASE PAGEHDRSZ`, ITS#7713): `NUMKEYS = lower >> 1`, `NODEPTR = p + ptrs[i] + 24`, fresh `upper = psize - 24` (mdb10.c 1134-1137, 9272) |
| `MAX_PAGESIZE` | 32 KiB | 64 KiB; `mdb_env_set_pagesize()` |
| Meta page | `MDB_meta` (136 bytes) at offset 16 | same struct at offset 24 (`MDB_metabuf`, mdb10.c 1406) |
| `MDB_meta.mm_flags` | 0.9 env flags | may carry `MDB_ENCRYPT 0x2000`; checksum size also recorded in the meta page and checked at open (mdb10.c 4858, 5656-5664) |
| `MDB_db` | 48 bytes | identical |
| Node header `MDB_node` | 8 bytes | identical |
| Node data offset `NODEDATA` | `mn_data + ksize` (mdb.c 1007) | `mn_data + EVEN(ksize)` (mdb10.c 1280) |
| `LEAFSIZE` | `8 + ksize + dsize` | `8 + EVEN(ksize) + EVEN(dsize)` (mdb10.c 1271): different split points and page fill |
| `F_BIGDATA` node data | 8-byte `pgno` | 24-byte `MDB_ovpage {pgno, txnid, pages}` (mdb10.c 1169) |
| Overflow run | header on first page | same, plus `mp_txnid`; `OVPAGES` subtracts checksum space |
| Sub-page (`P_SUBP`) flags byte | `P_LEAF\|P_DIRTY\|P_SUBP = 0x52` (mdb.c 6920) | `P_LEAF\|P_SUBP = 0x42` (mdb10.c 8806); `P_DIRTY 0x10` no longer exists |
| Free DB records | key `txnid`, value `MDB_IDL` | identical (mdb10.c 2780-2860, `mdb_freelist_save`) |
| `P_LEAF2` pages | keys from offset 16 | keys from offset 24 (`LEAF2KEY`) |
| Max key size | 511, fixed | `nodemax - 56` where `nodemax = (((psize - 24 - sums) / 2) & -2) - 2` (mdb10.c 5669-5673; measured with `layout_dump10`): 1978 on 4 KiB pages, 8122 on 16 KiB; only known after open |
| Page size range | OS page size, up to 32 KiB | `mdb_env_set_pagesize()`: any power of two from 256 to 65536; 1.0's own `mtest` creates 1 KiB-page environments, so a 1.0 reader must not assume the OS page size |
| Named database keys in the main DB | the name (`strlen(name)` bytes) | the name and its terminating NUL (`strlen(name) + 1`, upstream e4cf950); found while implementing stage 2 |

Lock file (`lock.mdb`), `MDB_LOCK_VERSION` 1 vs 2:

| Item | 0.9 | 1.0 |
|---|---|---|
| `MDB_txbody` | `magic, format, rmutex/rmname, txnid, numreaders` (mdb.c 772) | `magic, format, txnid, numreaders, rmutex/mutexid/semid` (mdb10.c 915) |
| `mti_format` | `1 + (PIDLOCK << 16)` | `2 + MDB_lock_desc << 12`; `lock_desc` encodes cache line, `sizeof(pid_t)`, `sizeof(pthread_t)`, `sizeof(MDB_txbody)`, the lock type and `sizeof(pthread_mutex_t)` (mdb10.c 969-1017), so it is a per-platform constant that must be computed, or read from the `layout_dump` helper |
| macOS semaphores | names stored in the file (`mtb_rmname`, uninitialised padding, see AGENTS.md) | a 64-bit FNV hash `mtb_mutexid`; names derived from it (`mdb_pack85`, mdb10.c 5939) |
| Reader slot `MDB_rxbody` | `txnid, pid, tid` | identical; table offset differs because the header differs |
| Measured (`layout_dump10`, interop README) | | macOS arm64: `MDB_LOCK_FORMAT 0x28570002`, `mtb_mutexid` at 24, `sizeof(MDB_txbody)` 32, no writer-lock cache line, readers at 64. Linux arm64 glibc: `0x2cd82002`, `mtb_rmutex` at 24 (48 bytes), `sizeof(MDB_txbody)` 72, `mt2_wmutex` at 128, readers at 192. Linux x86-64 (40-byte mutex) by the formula: `0x2c2f6002`, not measured yet |

Nothing else in the file format changed: magic, meta semantics (two meta
pages, newer `mm_txnid` wins), `MDB_db`, node header, branch node pgno
packing, dup sub-DBs, `MDB_INTEGERKEY` layouts, free-list records. (Beyond
the layout, what C 1.0 writes also differs in a few decisions: see
`KNOWN_C_BUGS.md`, section "LMDB 1.0".)

## 2. What a 1.0 writer must do beyond the layout

These are invariants C 1.0 peers rely on, so they are not optional:

1. **`mp_txnid` on every clean page equals the txnid that wrote it.**
   `mdb_page_flush` sets it on write (mdb10.c 4198), the compacting copy
   writes 1 (11436-11517). C 1.0 writers decide whether a page is already
   theirs from this field (`IS_WRITABLE`, `IS_MUTABLE`, `IS_DIRTY_NW`, 16
   call sites) instead of from a dirty-list lookup. A too-large value makes a
   later C writer modify a shared page in place. rlmdb keeps its dirty list
   (`core/dirty.rs`) and simply stamps the header when flushing; the in-memory
   `workid` scheme of 1.0 (`mt_workid`, `MDB_PGTXNID_FLAGBITS`) is C's
   bookkeeping and does not reach the file.
2. **`MDB_ovpage.op_txnid`** is the writing txn's id (mdb10.c 9455).
3. **Node sizes round key and data to even lengths**, so splits, "fits on
   page" checks and `MDB_RESERVE` pointers move by up to a byte per item.
   For the "same bytes as C" test oracle this means every size computation
   in `cursor_put.rs` (`leaf_size`, `branch_size`), `split.rs`,
   `page_ops.rs::node_size` and `cursor_del.rs` takes the format into account.
4. **`mp_lower`/`mp_upper`/`mp_ptrs` are header-relative.** Every reader and
   writer of these fields changes meaning, not just size.
5. **Lock file v2** with the platform-exact `mti_format`, header layout and
   reader-table offset, and 1.0's semaphore naming on macOS.
6. **Refuse what we do not implement** with 1.0's codes: `MDB_ENCRYPT` in
   `mm_flags` or a non-zero checksum size in the meta page returns
   `MDB_ENV_ENCRYPTION` / `MDB_BAD_CHECKSUM` territory rather than reading
   garbage. (Encryption and checksums change the usable page space; they can
   be added later behind the same `Format` descriptor.)

Features of 1.0 that are API, not format, and can come later without
touching the layout work: `mdb_txn_prepare` / `mdb_env_rollback` (2PC,
done: stage 7), `MDB_PREVSNAPSHOT` (pick the older meta, mdb10.c 4783),
read-only child transactions of a write transaction, `mdb_env_incr_dump*`
(walks `mp_txnid`; done, §7), `mdb_cursor_is_db`, `mdb_txn_flags`, `MDB_REMAP_CHUNKS`
and the reader page cache (`MDB_RPAGE_CACHE`, in-memory only; the source of
lmdb-go#45).

## 3. How far the 0.9 layout reaches into rlmdb today

`format/mod.rs::layout` holds the offsets as `const`s. Use counts outside
`format/`:

| constant | uses | files |
|---|---|---|
| `PAGE_HDR_SIZE` | 56 | `page.rs`, `split.rs`, `cursor_put.rs`, `page_ops.rs`, `meta.rs`, `lockfile.rs`, `txn_rw.rs`, `reader.rs`, `env.rs`, `cursor_del.rs`, `commit.rs` |
| `NODE_SIZE` | 27 | mostly `cursor_put.rs`, `split.rs`, `page_ops.rs` |
| `NODE_DATA` / `data_offset` | 12 | `node.rs` and the write path |
| `F_BIGDATA` sites | 30 | read and write paths, `copy.rs`, tools |
| `P_DIRTY` sites | 29 | in-memory only; the byte reaches disk only in sub-pages |

`layout::` is imported by 13 files. The `PageRef`/`PageMut`/`NodeRef`
accessors already funnel every header read through a handful of methods
(`num_keys`, `size_left`, `node_ptr`, `leaf2_key`, `data_offset`), which is
where the format has to enter.

## 4. Proposed design

### 4.1 One engine, a `Format` value per environment

Add `rlmdb::Format { V09, V10 }` (names after the C release, as lmdb-go
does) and a small `Layout` descriptor derived from it:

```rust
pub struct Layout {
    pub format: Format,
    pub data_version: u32,      // 1 | 3
    pub page_hdr: usize,        // 16 | 24
    pub ptr_base: usize,        // 0 | 24   (PAGEBASE)
    pub even_nodes: bool,       // NODEDATA / LEAFSIZE rounding
    pub ovpage_size: usize,     // 8 | 24
    pub subpage_flags: u16,     // 0x52 | 0x42
    pub max_pagesize: usize,    // 0x8000 | 0x10000
    pub lock: LockLayout,       // version, format word, header offsets
}
```

`PageRef`/`PageMut`/`NodeRef` carry a `&'static Layout` (two statics, one
per format), obtained from the environment when the page is resolved. The
accessors branch on it; `num_keys` becomes
`(lower - (hdr - ptr_base)) >> 1`, `node_ptr(i)` adds `ptr_base`, and so on.
Everything above `format/` passes the layout along with the page size, which
it already threads through (`Environment.page_size`, `node_max`).

Why a run-time value and not a generic parameter: the branch is on a field
that sits next to the page pointer and is perfectly predicted; making
`format` and `core` generic over a `Layout` trait would touch every struct
and signature in 22 k lines and double the compiled core for the same
result. Measure with `bench` after the change (AGENTS.md §6); if the
descriptor shows up, the generic version is a mechanical follow-up because
every access already goes through the accessors.

Per-environment values that become format-dependent: `node_max`,
`max_key_size` (511 for V09; computed for V10, only after open),
`MAX_PAGESIZE`, the `Meta` offset in the page, `lockfile` offsets and the
`mti_format` word, and `write_initial_pages`.

### 4.2 Detection and selection at open

Order in `Environment::open` (`core/env.rs` 259): registration, lock file,
data file, `read_header`. Insert a sniff of the data file before the lock
file is touched, exactly as lmdb-go's `SniffFormat` does and for the same
reason: C sets up the lock file before reading the header, so a wrong-format
open rewrites or re-initialises `lock.mdb` under a correct peer. The sniff
reads 32 bytes:

* magic `0xBEEFC0DE` at 16 and version at 20: V09 (version must be 1),
* magic at 24 and version at 28: V10 (version must be 3),
* version 2 at either place: written by lmdb-js prerelease builds, refuse
  with `MDB_VERSION_MISMATCH`,
* missing or empty file: new environment, created in the requested format,
* anything else: `MDB_INVALID`.

Then the existing `read_header` validates the chosen format in full (both
metas, page flags, sizes).

What C does without a sniff, measured with both oracles (interop
`oracle10.rs`): on a **closed** environment the wrong-version opener holds
the lock file exclusively, rewrites it in its own format (a 1.0 lock file's
`0x28570002` becomes 0.9's `0x10001`) and then fails with `MDB_INVALID`,
because the meta page sits 8 bytes off and the `P_META`/magic check fails
before the version word is read. Only while the other version holds the
environment open does the lock-file check give `MDB_VERSION_MISMATCH`. The
data file is never touched. rlmdb must therefore decide the format before
it initialises the lock file, and its own error for an unparseable header
stays `MDB_INVALID` as in C. The format of an existing environment always
wins; a format requested explicitly that differs from the file is an error
(lmdb-go's `ErrFormatConflict`; for us `MDB_VERSION_MISMATCH` is the
closest C code, or a new `rlmdb`-specific one). There is no in-place
conversion.

The lock file follows the data format: a 0.9 data file gets a v1 lock file
because C 0.9 peers check `mti_format`. An existing lock file of the other
version is `MDB_VERSION_MISMATCH` unless we are the exclusive opener, which
is what C does when it re-initialises the table.

Default for new environments: V09, so files stay readable by everything
that ships today, and because almost all programs are written for LMDB 0.9
today (owner, 2026-11-03; this may change in the future). Resolution
order, same as lmdb-go: per-environment setter,
then process default setter, then the environment variable
`RLMDB_DEFAULT_FORMAT` (`0.9` | `1.0`), then V09 (the C API's LMDB 1.0
stub, which stands in for C 1.0, ends the chain with V10 instead,
`EnvironmentBuilder::fallback_format`; §4.4). The variable is read where
rlmdb's environment variables are read at all: by default in the C
libraries and the tools, in the Rust API only on request
(`EnvironmentBuilder::read_environment`), nowhere with `RLMDB_IGNORE_ENV`
(issue 3). It is documented as **experimental**: it may be removed or restricted in a later release, so
programs and deployments should prefer the setters. The reason for the
caveat: a stray variable in a service's environment silently creates 1.0
files. An unparseable value is ignored (V09), never an error.

A requested format that differs from the file's is `MDB_VERSION_MISMATCH`,
the code C returns when a file's format is not the one the library
handles; no rlmdb-specific error codes are added. `rlmdb_sniff_format` and
`rlmdb_env_get_format` let a program find out which format the file has.

Implemented as described: `rlmdb::sniff_format`, then `choose_format` in
`core/env.rs`, then the lock file. The defaults are
`EnvironmentBuilder::new_env_format` (`set_default_format`, then
`RLMDB_DEFAULT_FORMAT` if the builder reads the variables, read at every
open of a new environment, then the fallback, 0.9 unless set); they never apply to an existing file, so a
default never causes `MDB_VERSION_MISMATCH`. Tests:
`rlmdb/tests/default_format.rs` (its own test binary, serialised, because
the variable and the process default are process-wide),
`rlmdb-capi/tests/c/capi_format.c`, `rlmdb-tools/tests/format.rs`,
`interop/tests/capi10.rs`.

### 4.3 Rust API

Implemented, except the converting copy:

* `EnvironmentBuilder::format(Format)`, `EnvironmentBuilder::page_size`
  (1.0 only).
* `Environment::format() -> Format`, `Environment::max_key_size()` already
  exists and becomes per-environment.
* `rlmdb::sniff_format(path, flags) -> Result<Option<Format>>`.
* `rlmdb::set_default_format(Option<Format>)`, with
  `process_default_format()`, `default_format()` (the resolution of §4.2)
  and `DEFAULT_FORMAT_ENV`; `Format::name`/`Format::from_name` (`"0.9"`,
  `"1.0"`).
* `RoCursor::is_db`, `RwCursor::is_db` / `RwTxn::cursor_is_db`: 1.0's
  `mdb_cursor_is_db`, which the tools' `-a` needs.
* `rlmdb::version_info() -> &'static VersionInfo` with `rlmdb` (crate
  version), `lmdb` (what `mdb_version` reports where rlmdb stands in for
  C 0.9, 0.9.85; the C API's `librlmdb` puts its own version there),
  `v09` and `v10` (the C releases each format matches, 0.9.37 and 1.0.3
  today); `Display` prints the single-line form of §4.4.
* `Environment::copy_to(.., CopyFormat)`: a compacting copy that re-encodes
  pages in the other format is natural here because rlmdb owns both
  encoders; it walks the tree like `MDB_CP_COMPACT` and rebuilds nodes. This
  is the one thing lmdb-go cannot offer (it needs dump and load). Not in the
  first cut; wanted soon after, where it can replace or reimplement
  `github.com/wojas/lmdbconvert`.

### 4.4 C API: `rlmdb_*` additions, upstream `lmdb.h`

`rlmdb-capi` ships an unmodified upstream `lmdb.h` and the `mdb_*`
symbols: at first 0.9.37's, since the owner's decision of 2026-11-03
(§6) LMDB 1.0.3's, the public API of `librlmdb` (a superset of 0.9's with
the same ABI; programs written for 0.9 compile against 0.9's `lmdb.h` and
link against the same symbols). New entry points go in a second header
`include/rlmdb.h`, which compiles after either `lmdb.h` (implemented as
below; the header's comments document them):

```c
#define RLMDB_FORMAT_UNKNOWN 0
#define RLMDB_FORMAT_09      9
#define RLMDB_FORMAT_10     10

int  rlmdb_env_set_format(MDB_env *env, unsigned format);   /* before mdb_env_open; 0 removes the request */
int  rlmdb_env_get_format(MDB_env *env, unsigned *format);  /* requested, or actual once open */
int  rlmdb_sniff_format(const char *path, unsigned flags, unsigned *format); /* MDB_NOSUBDIR honoured */
int  rlmdb_set_default_format(unsigned format);             /* process-wide, 0 resets */
int  rlmdb_env_set_pagesize(MDB_env *env, unsigned size);   /* 1.0's mdb_env_set_pagesize */
```

The 1.0 constants a program needs with a 1.0 environment
(`MDB_PREVSNAPSHOT`, `MDB_ENCRYPT`, and the 1.0 error codes `MDB_PROBLEM ..
MDB_ADDR_BUSY`, -30779 .. -30769) come from 1.0's `lmdb.h`; `rlmdb.h`
carried copies of them while the shipped `lmdb.h` was 0.9's. `mdb_strerror`
learns those messages, also for programs built with 0.9's header.

No rlmdb-specific error codes: a format conflict is `MDB_VERSION_MISMATCH`,
an unreadable header `MDB_INVALID`, an unsupported 1.0 feature in a file
the 1.0 code for it (`MDB_ENV_ENCRYPTION`, `MDB_BAD_CHECKSUM`).

Version reporting:

* `mdb_version()` of `librlmdb` reports **rlmdb's own version** (owner,
  2026-11-03: programs link against it explicitly) and returns the line of
  `rlmdb_version_string()`. The stubs, which stand in for a C release,
  report **0.9.85** ("LMDB 0.9.85: (rlmdb 0.0.0)") and **1.0.85**, so a
  program can tell rlmdb from any real release while staying in the
  series it is a drop-in for; a run-time patch level above the header's is
  the normal LMDB situation. `rlmdb::consts::MDB_VERSION_PATCH` and
  `lmdb_version()` say 85 (the tools' `-V`, the 0.9 stub). Until
  2026-11-03 `librlmdb` reported 0.9.85 too.
* A new struct answers the real questions:

```c
typedef struct rlmdb_version_info {
	unsigned	size;		/* sizeof(rlmdb_version_info) of the library; fields are only ever appended */
	int		rlmdb_major, rlmdb_minor, rlmdb_patch;	/* the Rust crate version */
	int		lmdb_major, lmdb_minor, lmdb_patch;	/* what mdb_version() reports: librlmdb rlmdb's, the stubs 0, 9, 85 and 1, 0, 85 */
	int		v09_major, v09_minor, v09_patch;	/* C release the 0.9 format and API match: 0, 9, 37 */
	int		v10_major, v10_minor, v10_patch;	/* C release the 1.0 format and API match: 1, 0, 3 */
} rlmdb_version_info;

const rlmdb_version_info *rlmdb_version(void);		/* static, never freed */
const char *rlmdb_version_string(void);			/* static, one line */
```

  The one-line string prints everything a bug report needs:

```
rlmdb 0.0.0 (mdb_version 0.0.0; format 0.9 = LMDB 0.9.37; format 1.0 = LMDB 1.0.3; features: split-freelist)
```

  (from `librlmdb`; the stubs say `mdb_version 0.9.85` and `1.0.85`)

  Programs read the version numbers from the struct instead of parsing
  the string. The opt-in features come last (`a b* c!`: `*` on by
  default, `!` fixed; left out without features); programs list them with
  `rlmdb_features()`. The Rust side is `rlmdb::version_info()` (§4.3); the C
  struct is filled from it once at first call.

Behaviour of existing functions:

* `rlmdb_env_get_format` tells the format of an environment; `mdb_version`
  does not change with it.
* `mdb_env_get_maxkeysize` returns, before open, the value of the format a
  new environment would get through the whole chain (request, process
  default, variable, the library's format): 511 for V09, else the 1.0 value
  for the page size it would get (`rlmdb_env_set_pagesize`, else the OS
  page size); after open the environment's value. (C 1.0 returns 0 before the open: `me_maxkey` is
  only computed in `mdb_env_open2`; 1.0 documents it as only valid after
  open.)
* `mdb_env_open` takes `MDB_PREVSNAPSHOT` for both formats (§7): a
  per-process choice, whose commit leaves what a writer on the previous
  snapshot leaves in either format.
* `mdb_env_set_flags` rejects `MDB_ENCRYPT` until encryption exists.
* The key and data copies of `write.rs` (a caller's pointer may alias the
  page the put changes) are sized per environment: keys up to its maximum
  key size (on the heap above 511 bytes, so 0.9 environments copy to the
  stack as before), data up to half and `MDB_MULTIPLE` items up to a whole
  page of `max(page size, 32 KiB)`, which is 0.9's 16/32 KiB unchanged.

Later (after stage 5), the C API grew from one `liblmdb` into three
libraries built from one implementation (`rlmdb-capi/DETAILS.md`):
`librlmdb` (`-lrlmdb`), the library to build programs with, and two stubs
named like C LMDB that stand in for one C release each in programs built
against it (`liblmdb.so.0`, `mdb_version` 0.9.85, new environments V09;
`liblmdb.so`, `mdb_version` 1.0.85, new environments V10); `librlmdb`'s
new environments are V09 too, as almost all programs are written for 0.9
today (this may change). They differ only in their names, their versions
and the end of the default-format chain, fixed when each is linked (no
setting, no load-time code). All three export the same functions: 0.9's
`lmdb.h`'s, the 13 that LMDB 1.0's `lmdb.h` adds, and `rlmdb.h`'s. (At
first `rlmdb.h` declared the 13 too, for rlmdb's 0.9 `lmdb.h`; with 1.0's
`lmdb.h` shipped instead, it holds only the `rlmdb_*` functions.)
`mdb_env_set_pagesize`, `mdb_txn_flags`, `mdb_cursor_is_db`,
two-phase commit (`mdb_txn_prepare`, `mdb_env_rollback`, stage 7) and the
incremental backups (`mdb_env_incr_dump`, `mdb_env_incr_dumpfd`,
`mdb_env_incr_loadfd`, stage 7, 1.0 environments) are implemented; the
functions of the other features of stage 7 (`mdb_env_set_encrypt`,
`mdb_env_set_checksum`) and the crypto modules (`mdb_modload`,
`mdb_modunload`, `mdb_modsetup`) make C 1.0's argument checks and return
`ENOTSUP` (`mdb_modload` NULL, `mdb_modunload` nothing; after
`mdb_modsetup` asked for encryption or checksums, `mdb_env_open` returns
`ENOTSUP`).
  `mdb_dbi_open` copies the name in write transactions: a 1.0 key of the
  main DB ends with the name's NUL, so passing it back is natural there.
* `mdb_drop` of the main DB, through every API, does what C 1.0 does in a
  1.0 environment (`MDB_DBIS_BUSY`, named databases deleted first;
  `KNOWN_C_BUGS.md`, section "LMDB 1.0").
* Return codes stay 0.9's where 1.0 changed them
  (`EACCES` for writes in a read-only transaction, 1.0:
  `MDB_IS_READONLY`).

Tools (`rlmdb-tools`): only `rlmdb_load` gets `-F 0.9|1.0` (a new file).
`rlmdb_copy` copies pages, so its copy has the source's format; a `-F`
there would be the converting copy (§4.3), not there yet. `rlmdb_stat` and
`rlmdb_dump` do not print a format line (it fits neither tool's upstream
output); instead each tool prints what the C tool of the environment's
format prints: the upstream tools of each release stay the oracle for
their own format (`rlmdb-tools/README.md`, "LMDB 1.0 environments";
`interop/tests/tools10.rs` compares them with `mdb_load10`, `mdb_stat10`,
`mdb_dump10`, `mdb_drop10`, `mdb_copy10`).

### 4.5 Tests and the C oracle

The test strategy (AGENTS.md §8, "C is the oracle") carries over because
`interop` runs the C peers as separate processes. There is no symbol clash,
so no renaming trick is needed: `interop/build.rs` builds a second
`liblmdb` from a 1.0 source tree and a second set of upstream tools and
`mtest*`, and every differential and interop test is parameterised by
format. Needed:

* The 1.0 C sources (`mdb.c`, `midl.c`, `midl.h`, `lmdb.h`, the tools and
  `mtest*`) come from a pinned upstream commit. At first `interop/build.rs`
  extracted them with `git show` from the upstream history this repository
  then contained (overridable with `RLMDB_LMDB10_REF`, which needed the
  common git directory of linked worktrees mounted into the Linux
  container). Since rlmdb has its own repository they are vendored in
  `tests/lmdb-c/1.0`, re-created by `scripts/update-c-sources.sh` from the
  pinned commit, and built where they are; `LMDB10_DIR` points the build
  at another source directory for experiments. Pin at least 4865523 (d4dc8e2, LMDB 1.0.3, is vendored)
  (`mdb.RE/1.0` after ITS#10642/10643): the `LMDB_1.0.2` tag still has the
  DUPSORT page-count bug, which would otherwise be baked into the oracle.
* Container builds: `linux-test.sh` bind-mounts the checkout at `/work`;
  with the sources in the checkout the container needs nothing else.
* `layout_dump` extended to print 1.0's `PAGEHDRSZ`, `sizeof(MDB_ovpage)`,
  `MDB_LOCK_FORMAT`, `offsetof` of the lock-file fields and
  `mdb_env_get_maxkeysize` for the host page sizes; the Rust `LockLayout`
  for V10 is checked against it on both macOS and Linux.
* The write-differential layout checks run per format
  (`interop/tests/write_differential10.rs` runs the harness of
  `rlmdb/tests/common/differential.rs` against `writeops10`), and the page
  audit and the cross-process scenarios in `interop/` run with C 0.9, C 1.0
  and Rust peers in every combination that shares a format, plus a
  scenario that opens one of each format in one process (below).
* `robust_*` and the mutation tests have 1.0 fixtures: `robust_mutation.rs`
  bases written in the 1.0 format at 1 KiB, 4 KiB and 64 KiB pages,
  `robust_io_errors.rs` every case in both formats, and the sniff refuses
  a 0.9-shaped header claiming version 3 and a 1.0-shaped one claiming 1
  (`format::meta` unit test `sniff`).
* `KNOWN_C_BUGS.md` has a section "LMDB 1.0" for what C 1.0 does
  differently from 0.9 and what rlmdb does about it.

The interop matrix of 1.0, as built (`interop/README.md` has the details):

* **Four peers.** `Peer::C` (`cpeer`, C 0.9), `Peer::C10` (`cpeer10`, the
  same C program on C 1.0), `Peer::Rust` (`rpeer`) and `Peer::COnRust`
  (`cpeer_capi`, the C program on rlmdb's `librlmdb.a`). The C peers open
  their own release's format only; `rpeer` and `cpeer_capi` take
  `--format 1.0` (`EnvironmentBuilder::format`, and under `LMDB_RUST`
  `rlmdb_env_set_format`) and `--pagesize N` (`EnvironmentBuilder::page_size`,
  `rlmdb_env_set_pagesize`; `cpeer10` calls `mdb_env_set_pagesize`). A C
  peer asked for the other format exits with a usage error.
* **The format is a property of the environment.** `TestEnv::with_format`
  and `with_page_size` make every peer command on it carry the options, and
  `interop::tools` run the C tools of its release (`mdb_stat10` … for 1.0).
  A `Pair` has a format and an optional page size; its reference peer
  (`Pair::reference`: `cpeer` or `cpeer10`) verifies and audits as C does
  in the 0.9 matrix. `scenario_tests!(writer, reader, Format::V10[, page
  size])` instantiates every scenario.
* **The pairs.** `c10_vs_c10.rs`, `c10_writes_rust_reads.rs`,
  `rust_writes_c10_reads.rs`, `c10_writes_conrust_reads.rs`,
  `conrust_writes_c10_reads.rs`, `rust_vs_rust10.rs`,
  `conrust_vs_conrust10.rs`, `rust_writes_conrust_reads10.rs`,
  `conrust_writes_rust_reads10.rs` (the OS page size), `pagesize10.rs`
  (C 1.0 and Rust in both roles at 256 B, 1 KiB and 64 KiB pages),
  `three_peers10.rs` (writer loops of all three 1.0 peers at once).
* **Both formats in one process.** `rpeer formats-loop` keeps a 0.9 and a
  1.0 environment open and runs a writer loop on each in a thread of its
  own while its main thread checks snapshots of both;
  `interop/tests/mixed_formats.rs` runs it next to C 0.9 and C 1.0 writer
  and reader loops on their environment and audits both.
  `rlmdb/tests/mixed_formats.rs` does the same within one test process
  (threads, a 1 KiB-page 1.0 environment, held snapshots, copies).
* **Page audits** in 1.0 scenarios are `cpeer10 check-freelist`, `rpeer
  check-freelist` and `cpeer_capi check-freelist`, whose page walk takes
  the format from the meta page when built with `LMDB_RUST`; `pagecmp`
  compares 1.0 files including `mp_txnid` and `MDB_ovpage`.
* **The lock file** tests (`lockfile10.rs`) go through `Environment`: the
  stage-3 `LockFile` hook, which attached rlmdb's lock-file code to a lock
  file while `Environment` could not open 1.0 data files, is gone.

What the matrix found: no difference between C 1.0 and rlmdb. Every
scenario passes for every pair, at every page size and in stress runs
(`INTEROP_LOOP_SECS=5`), with the same checks as the 0.9 matrix; where a
scenario failed at a page size other than the OS page size, it failed the
same way with C 1.0 and with rlmdb writing (identical page counts), and
the cause was a size assumption of the scenario (a 4 MiB map that 20 KB
values fill only through page rounding, values of 20 KB that are inline at
64 KiB, a bound of 16 pages for a free list that needs 44 overflow pages at
1 KiB, a main DB that is a two-level tree at 256 B), now expressed per page
size. What the matrix needed was in the peers, C and Rust alike:
named databases' keys end with NUL in 1.0, so `stat` and `dump --all` of
both peer programs now recognise `<name>\0` as a database name in 1.0
environments (they had skipped such keys, all peers in the same way, so
the audit's comparison with `stat` failed). The known C 1.0
differences (`KNOWN_C_BUGS.md`, "LMDB 1.0") stay out of the scenarios' way
or are harmless there: ITS#8447 needs a comparator that calls items of
different sizes equal, the scenarios do not drop the main DB
(`tools10.rs` covers it), and C 1.0's `mdb_dump` writes its map address
into the dump that `dump_load_roundtrip` loads, so `mdb_load10` creates
the copy with `MDB_FIXEDMAP` and records its own map address in it, which
the Rust and C peers open without it.

## 5. Upstream 1.x bugs found by lmdb-go (label `upstream-bug`)

* **PowerDNS/lmdb-go#45, `mdb_cursor_close` use-after-free** when a
  read-only cursor is closed after its transaction ended (1.0.0, 1.0.1,
  still in 1.0.2: `MDB_CURSOR_UNREF` reads `mc_txn->mt_env` before the "do
  not peek" guard). Comes from the reader page cache, not the format. rlmdb
  cannot have it: cursors borrow their transaction. It matters for the
  oracle: the C 1.0 peer and C programs in tests must close cursors before
  aborting, or carry lmdb-go's `cursor-close-after-txn.patch`. The C peer
  closes every cursor before its transaction ends (`c/cpeer*.c`), so
  `cpeer10` does not reach it: the matrix of stage 5 ran without a crash of
  a C 1.0 program, `cpeer_capi` on rlmdb running the same code.
* **PowerDNS/lmdb-go#44, double free of `mt_u.dirty_list`** when a nested
  write transaction fails to begin under memory pressure (0.9.34+, 1.0.x;
  ITS#10342 fallout). Not format related; rlmdb's nested transactions own
  their lists. Only reachable under `malloc` failure, so it does not affect
  the differential tests, nor the matrix: `nested_txns`,
  `reader_loop_during_nested` and the writer loops (a nested transaction in
  one of six transactions) pass with C 1.0 in every pair.
* **PowerDNS/lmdb-go#47, 0.9.36 regressions.** (a) `MDB_USE_PWRITEV` build
  break, Linux only, irrelevant to rlmdb except when building the oracle
  with that option. (b) ITS#9388 page counts for DUPSORT: the vendored
  `tests/lmdb-c/0.9` already carries the follow-up fixes (ITS#10642,
  ITS#10643, same on both release branches), so the oracle is right; the
  open point in PowerDNS/lmdb-go#47 remains: files written by 0.9.35 count
  sub-tree pages differently and nothing marks which convention a file uses,
  so after an upgrade the counters are mixed. rlmdb follows C here (it must
  keep the same `MDB_db` numbers) and should say so in `KNOWN_C_BUGS.md`.
  (c) The intentional change that empty `MDB_DUPSORT` values are now
  `MDB_BAD_VALSIZE` is in both 0.9.36 and 1.0.

## 6. Decisions taken (owner, 2026-10-30)

1. `mdb_version()` reports 0.9.85. A new `rlmdb_version()` returns a struct
   with the rlmdb version and the 0.9 and 1.0 C releases each format
   matches; `rlmdb_version_string()` prints all of it on one line. (§4.4)
2. `RLMDB_DEFAULT_FORMAT` is honoured everywhere, marked experimental so it
   can be removed if it causes trouble. (§4.2) Narrowed later (issue 3,
   2026-11-05): read where rlmdb's variables are read, by default in the C
   API and the tools, in the Rust API on request.
3. No new error codes: a format conflict is `MDB_VERSION_MISMATCH`. (§4.2,
   §4.4)
4. No copy of the 1.0 sources in the tree: the build extracts them from a
   pinned commit of the existing `mdb.RE/1.0` branch with `git show`. (§4.5)
   Superseded when rlmdb moved to a repository of its own, without the
   upstream history: the 0.9 and 1.0 sources are vendored in `tests/lmdb-c`
   from pinned upstream commits.
5. The format-converting copy is out of the first cut, wanted soon after;
   it may replace or reimplement `github.com/wojas/lmdbconvert`. (§4.3)

Later decisions (owner, 2026-11-03), for the three C libraries:

6. The public C API of `librlmdb` is LMDB 1.0's plus rlmdb's own
   functions: `include/lmdb.h` is the pristine 1.0.3 header, `rlmdb.h`
   holds only the `rlmdb_*` functions and compiles after either `lmdb.h`.
   (§4.4)
7. `librlmdb` reports rlmdb's own version from `mdb_version`, as programs
   link against it explicitly; the stubs keep 0.9.85 and 1.0.85. This
   supersedes item 1 for `librlmdb`. (§4.4)
8. New environments stay LMDB 0.9 by default in `librlmdb` and the 0.9
   stub, because almost all programs are written for 0.9 today; this may
   change in the future. Only the 1.0 stub defaults to 1.0. (§4.2)

## 7. Effort, in order

1. `Layout` descriptor and threading it through `format/` and the write
   path; V09 only, zero behaviour change, all tests green, bench A/B. This is
   most of the churn and is safe to do first.
2. V10 data layout: header, `PAGEBASE`, even nodes, `MDB_ovpage`, sub-page
   flags, `mp_txnid` stamping, max key size, 64 KiB pages. Read side first
   (dump/stat of files made by C 1.0), then write with the differential
   tests against C 1.0. Done; besides the items above it needed 1.0's
   NUL-terminated database names, `mdb_rebalance` loosening the root, the
   sub-pages' `mp_txnid`, `op_pages` where 1.0 trusts it (`mdb_drop`, the
   compacting copy), and the `mp_pad` C's scratch page leaves in sub-pages
   (`KNOWN_C_BUGS.md`, section "LMDB 1.0").
3. Lock file v2 on Linux and macOS, including the semaphore naming.
4. Sniffing, selection, defaults (`RLMDB_DEFAULT_FORMAT`, experimental),
   `rlmdb.h`, `rlmdb_version()`, `mdb_version` 0.9.85, tools options. The version
   function can land first, on its own, since it is useful without any
   format work. Done (§4.2–§4.4); besides the items above it needed the
   per-environment key and data copies of the C API, 1.0's tool output
   (per-database page size in `mdb_stat`, `mdb_dbi_open` in messages, `-a`
   by `mdb_cursor_is_db`, `mdb_load`'s `db_pagesize=` and empty keys), two
   core fixes found by the new tests (C 1.0's `mdb_drop` of the main DB,
   which frees the named databases where 0.9 leaks them; and a sub-DB made
   from a single `MDB_DUPFIXED` item larger than a quarter page, only
   possible on 1.0's small pages, where C's unsigned offset wraps and
   rlmdb's subtraction panicked in debug builds), and one C 1.0 behaviour
   not ported (`mdb_env_info`'s process map address; `KNOWN_C_BUGS.md`).
5. Interop matrix with both C versions (1.0 sources via `git show` of the
   pinned commit, container mount for the common git dir; both replaced
   since by the vendored `tests/lmdb-c/1.0`); 1.0 fixtures for
   the robustness tests; docs (`AGENTS.md` §1 and §9, `COMPATIBILITY.md`,
   `DESIGN.md`). Done (§4.5): the fourth peer `cpeer10`, the format and
   page size of test environments, the nine 1.0 pair files, `pagesize10.rs`,
   `three_peers10.rs`, `formats-loop` and the mixed-format tests, the
   lock-file tests on `Environment` (the stage-3 `LockFile` hook removed),
   1.0 mutation bases at 64 KiB pages. It needed the peers to recognise
   1.0's NUL-terminated database names; it found no difference between C
   1.0 and rlmdb.
6. Soon after: the format-converting copy (`convert-copy`), replacing
   `lmdbconvert`.
7. Later: checksums, encryption. Their C functions are exported already
   and return `ENOTSUP` until then (§4.4); so do the crypto modules,
   which are not planned.
   Done: two-phase commit, in both formats: `RwTxn::prepare` and
   `PreparedTxn` (`mdb_txn_prepare`: the commit split before its meta
   page write, which `PreparedTxn::commit` does) and
   `Environment::rollback` (`mdb_env_rollback`: the newest meta page
   overwritten with C 1.0's page without a snapshot). A prepared commit
   writes exactly what a plain commit writes, so 0.9 files are what C 0.9
   writes and 1.0 files what C 1.0 writes (`write_differential.rs`,
   `interop/tests/write_differential10.rs`); the rolled-back page is C
   1.0's byte for byte, which C 0.9 reads as no snapshot. Differences
   from C 1.0, all where C breaks the environment or its own memory:
   `KNOWN_C_BUGS.md` rows 61 to 64 (a reader of the snapshot stops a
   rollback; a rollback leaves no second one; a prepare that ends the
   transaction).
   Done too: `MDB_PREVSNAPSHOT`, for both formats, as C 1.0 has it but for
   four bugs (`KNOWN_C_BUGS.md` rows 67 to 70):
   `EnvironmentFlags::PREV_SNAPSHOT`, `mdb_env_open`, the tools' `-v`, the
   interop scenario `prev_snapshot`. A prepared transaction's commit ends
   the flag as a plain commit does. A rollback while the flag is set is
   C's, of the newest commit (the reported txnid plus one: with the flag
   the environment reports the previous snapshot), and then ends the
   flag, where C keeps it and reports the page the rollback wrote
   (row 71).
   Done: incremental backups of 1.0 environments (they select pages by
   `mp_txnid`, which 0.9 pages lack: `ENOTSUP` there):
   `Environment::incr_dump` and `incr_dump_to_path`
   (`mdb_env_incr_dumpfd`, `mdb_env_incr_dump`, `mdb_dump -i`) scan the
   file as C 1.0 does, `Environment::incr_load` (`mdb_env_incr_loadfd`,
   `mdb_load -i`) applies a dump of either side; a chain restores the
   source byte for byte (`interop/tests/incr10.rs`). C 1.0's dump steps
   from header to header through free pages, and after a freed overflow
   run is partly reused it dumps stale bytes as pages that no load
   restores correctly, steps over live pages or fails (`KNOWN_C_BUGS.md`
   row 72). rlmdb's records are only pages whose header names their own
   position with a txnid between the base and the snapshot, so each is
   the file's own bytes and every page of the snapshot written since is
   among them; where no stale page is involved the dumps are C's bytes. A
   dump of only the pages the trees reach (random access, not a copy of
   the file's blocks) may come later as an optional mode. The load
   checks what C's does not (rows 65 and 66: cut or malformed input, the
   environment's transactions and readers, `mti_txnid` published), writes
   each dump's meta pages after its data pages, synced as a commit's
   (row 65: the base's meta pages survive an interrupted load), and
   needs no `MDB_WRITEMAP`, which `lmdb.h` asks for and C's code does not
   use (with the flag it writes through the descriptor too, after syncing
   the map where the OS keeps the two apart).
