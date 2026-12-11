# Compatibility contract

What the Rust rewrite (`rlmdb`, and `rlmdb-capi`/`rlmdb-tools` built on
it) promises with respect to C LMDB 0.9.37 (`tests/lmdb-c/0.9`), and
which tests check each promise. The last section covers the LMDB 1.0 data
file, the second format `rlmdb` handles. "C" below means the C library built with
its platform defaults (the upstream `Makefile`: `MDB_USE_POSIX_MUTEX` with
robust mutexes on Linux, `MDB_USE_POSIX_SEM` on macOS; the BSDs as in the
table below), 64-bit.

## Platforms

| Platform | Lock primitive (C's and ours) | Status |
|---|---|---|
| macOS (arm64) | POSIX named semaphores `/MDBr…`, `/MDBw…`; reader slots at offset 128 | tested |
| iOS, tvOS, watchOS, visionOS (64-bit) | as macOS: C builds every Apple system alike (`__APPLE__`), and so does rlmdb (`target_vendor = "apple"`) | untested; compiles and lints (iOS with stable Rust, the others with nightly `-Zbuild-std`: tier 3 targets). watchOS has no dynamic libraries, so `rlmdb-capi` builds only `librlmdb.a` there; 32-bit watchOS (`arm64_32`) is not supported |
| Linux, glibc, aarch64 | process-shared robust `pthread_mutex_t` (48 bytes) in the lock file; slots at 192 | tested (Docker, `scripts/linux-test.sh`) |
| Linux, glibc, x86-64 | as above, 40-byte mutex; slots at 128 | tested in CI (`.github/workflows/ci.yml`, Linux x86-64 job: the workspace suite, the interop matrix included); layout follows `size_of::<pthread_mutex_t>()` |
| Linux, glibc, s390x (big-endian) | as above, 40-byte mutex; slots at 128 | tested under QEMU user emulation (`LINUX_TEST_TARGET=s390x-unknown-linux-gnu scripts/linux-test.sh`, nightly CI); see *Byte order* |
| Android (bionic, 64-bit) | process-shared `pthread_mutex_t` in the lock file, as on Linux, but not robust: bionic has none, and C builds without `MDB_USE_ROBUST` there (mdb.c line 297 tests the macro `ANDROID`, which Android's build systems define; 1.0 tests `__ANDROID__`), so a writer that dies holding the mutex leaves it locked, as on macOS. `fsync` for `MDB_FDATASYNC`. `getopt` of the tools: BSD's parsing with GNU's wording (`rlmdb-tools/src/getopt.rs`) | tested in a Termux container (`scripts/termux-test.sh`: bionic and Termux's Rust and clang on a Linux kernel, not a device or an emulator): the workspace suite passes on arm64, the interop matrix with C 0.9.37 (`-DANDROID`) and 1.0.3 built by Termux's clang included; the nightly CI runs the whole suite there on x86-64, and the pull request CI compiles and lints for Android |
| FreeBSD 13+ (64-bit) | as Linux: process-shared robust `pthread_mutex_t` in the lock file, 8 bytes there (a pointer to a kernel object keyed by its address; two rare races of C's remain, `KNOWN_C_BUGS.md` rows 81 and 82); slots at 128 in both lock-file versions; `fdatasync`; meta fd `O_DSYNC` | tested by hand in a FreeBSD 15.1 arm64 VM (2 vCPUs, 2 GB): the workspace suite passes (`cargo test --workspace`), the interop matrix with C 0.9.37 and 1.0.3 built by the base clang included, and `layout_dump` there confirms the lock-file layouts and `MDB_LOCK_FORMAT`; `bsd.yml` runs the workspace suite in a FreeBSD 15.1 x86-64 VM (weekly and on demand); compiles and lints in CI (`Check BSD targets`) |
| OpenBSD (64-bit) | LMDB 0.9 lock file: POSIX named semaphores as on macOS (names in the lock file; slots at 128). LMDB 1.0 lock file: a SysV semaphore set, `semget(ftok(lockfile, 'M'))`, its id `mtb_semid` at 20, `mtb_rlocked` at 24, `mt2_wlocked` at 64, slots at 128. `fsync` for `MDB_FDATASYNC`; meta fd `O_DSYNC`; after every write to the data file `msync(MS_INVALIDATE)` of the map (no unified buffer cache); no `O_DIRECT` for copies | tested by hand in an OpenBSD 7.9 arm64 VM (2 vCPUs, 2 GB): the workspace suite passes (`cargo test --workspace`), the interop matrix with C 0.9.37 and 1.0 built by the base clang included, and `layout_dump` there confirms the lock-file layouts and `MDB_LOCK_FORMAT`; `bsd.yml` runs the workspace suite in an OpenBSD 7.9 x86-64 VM (weekly and on demand). Not in the CI's compile and lint check (tier 3: compiles and lints with nightly `-Zbuild-std`). Maps and descriptor I/O go out of step there, so the tests that write or read an environment's files behind an open environment flush and invalidate through `rlmdb::flush_file_maps` and `rlmdb::invalidate_file` (hidden test hooks); one lock-file test cannot (`robust_lockfile_header_checked`). C 1.0's `mtest_remap` (`MDB_REMAP_CHUNKS`) fails its own assertions there and is left out of the oracle tests. `MDB_WRITEMAP` for an open for writing is refused with `ENOTSUP` (see *Flags*) |
| NetBSD (64-bit) | as OpenBSD, but semaphore names of 14 characters (C's `MDB_SHORT_SEMNAMES`) and no invalidation | untested; compiles and lints in CI (`Check BSD targets`) |
| DragonFly (64-bit) | as OpenBSD, but no invalidation and meta fd `O_SYNC` (there is no `O_DSYNC`) | untested; compiles and lints with nightly `-Zbuild-std` (tier 3), not in CI |
| illumos (64-bit; OmniOS, OpenIndiana, SmartOS) | as Linux: process-shared robust `pthread_mutex_t` in the lock file, 24 bytes there; `pthread_t` is an `unsigned int`, so a reader slot's `mr_tid` is 4 bytes at offset 12; `fdatasync`; meta fd `O_DSYNC`. The tools follow its `getopt` (`--foo` is one unknown option) and `printf` (`%p` is hex without `0x`); `rlmdb_dump` exits with 1 on a closed pipe where C dies of `SIGPIPE` (`KNOWN_C_BUGS.md` row 77) | tested in an OmniOS r151060 VM (`bsd.yml`, weekly and on demand): the workspace suite passes, the interop matrix with C 0.9.37 and 1.0.3 built by GCC included, and `layout_dump` there confirms the lock-file layouts and `MDB_LOCK_FORMAT`; compiles and lints in CI (`Check BSD, illumos and Solaris targets`) |
| Solaris 11.4 (64-bit) | as illumos; no `O_DIRECT` for copies (C has none there either) | untested; compiles and lints in CI |
| Windows x86-64, MinGW-w64 (`x86_64-pc-windows-gnu`) | named mutexes `Global\MDBr…`, `Global\MDBw…` (names in the lock file, version 2: their hash); `LockFileEx` on byte 0; no pid locks; slots at 128 (version 1), 64 (version 2) | tested on Windows 10 with Rust stable and MinGW-w64 gcc (MSYS2): the workspace suite passes as on macOS (`cargo test --workspace`, through `scripts/windows-test.sh`), the interop matrix with C 0.9.37 and 1.0 built by gcc included; the upstream `mtest*.c` and tools and the `rlmdb-capi` test programs linked against `rlmdb.dll` and `librlmdb.a` (and the stubs) agree with C; the GNU job of `.github/workflows/windows.yml` runs the same in CI |
| Windows x86-64, MSVC (`x86_64-pc-windows-msvc`) | as MinGW (both toolchains lay C's structures out alike) | tested in CI (`.github/workflows/windows.yml`, MSVC job): the workspace suite, the interop matrix with C 0.9.37 and 1.0 built by `cl`, and the C programs against `rlmdb.dll` and the C reference DLL (built via a module-definition file, since `lmdb.h` has no export macro); `rlmdb-tools` follows this C runtime's `atoi` (saturating). Not run on a local MSVC machine yet |
| 32-bit targets | | not supported (`compile_error!`) |

C and Rust processes must share the platform ABI: a lock file is only
meaningful between processes that agree on `pthread_mutex_t` (Linux) or
the semaphore naming (macOS); on Windows, C and rlmdb built with MSVC or
with MinGW all share one layout and the same mutex names. This is the same restriction C has between
two C builds; it does not hold across a musl and a glibc build, or a C
build with non-default lock options (`MDB_USE_SYSV_SEM` where it is not
C 1.0's default, a Linux build with `MDB_USE_POSIX_SEM`).

On the BSDs every choice follows the C sources' own selection (mdb.c lines
86-170 of 0.9, lines 123-240 of 1.0): FreeBSD 11+ takes the
`MDB_USE_POSIX_MUTEX` + `MDB_USE_ROBUST` branch, every other `BSD` takes
`MDB_USE_POSIX_SEM` in 0.9 and `MDB_USE_SYSV_SEM` in 1.0, `MDB_FDATASYNC`
is `fsync` there (FreeBSD 11.1+ keeps `fdatasync`), and OpenBSD alone
defines `MDB_Invalidate`. C uses `MAP_NOSYNC` with `MDB_NOSYNC` where it
exists (FreeBSD, DragonFly); rlmdb's map is read-only, so no page is ever
dirtied through it and the flag would change nothing. The layouts and
`MDB_LOCK_FORMAT` values of the BSDs are computed from the C declarations;
OpenBSD's and FreeBSD's are measured with `layout_dump` there
(`interop/tests/oracle10.rs`: OpenBSD lock mode `sysv_sem`,
`MDB_LOCK_FORMAT` `0x2889a002`; FreeBSD `posix_mutex`), NetBSD's and
DragonFly's not yet.

**Byte order.** LMDB files are host-endian: C never byte-swaps, so a C
build on a big-endian machine writes big-endian data and lock files, and
every process that opens an environment must run on a host of the same
byte order (to move data across, `mdb_dump` on one and `mdb_load` on the
other). rlmdb follows the same rule: integers are read and written in host
order, `MDB_node`'s `mn_lo`/`mn_hi` swap places as they do in C, and the
integer comparators (`mdb_cmp_int`, `mdb_cmp_long`, `mdb_cmp_cint`)
compare as C's do on that host, so an `MDB_INTEGERKEY` or `MDB_INTEGERDUP`
database holds native integers and sorts by their value on either byte
order. A file of the other byte order is refused as C refuses it
(`MDB_INVALID`: the magic does not match; `rlmdb::format::meta` unit test
`sniff`). Big-endian Linux is tested on s390x under QEMU user emulation:
the `rlmdb`, `rlmdb-capi` and `rlmdb-interop` suites, with the C 0.9 and
1.0 oracles and peers built for s390x and run in the same emulated
container. One thing cannot be tested there: QEMU user mode has no robust
futexes, so a writer mutex whose owner was killed is never marked
`EOWNERDEAD` (for C as for Rust), and the interop scenario `killed_writer`
checks what it checks on macOS instead (`INTEROP_NO_ROBUST_MUTEX`).

## The files

* **Data file: format 1** (`MDB_DATA_VERSION`, `mm_magic 0xBEEFC0DE`),
  the 64-bit layout, host byte order. Every structure (page header,
  nodes, `P_LEAF2` and `P_SUBP` pages, overflow runs, `MDB_db`, `MDB_meta`)
  is read and written with C's exact layout. Either implementation opens
  what the other created, and continues writing it.
* **Lock file: format 1** (`MDB_LOCK_VERSION`, stored as
  `0x10001` with `MDB_PIDLOCK`), with C's layout for the platform (table
  above): header with reader and writer locks, then 64-byte reader slots.
  A Rust process can be the first opener (it creates and initialises the
  lock file, the mutexes or semaphores) or a later one; C on the other
  side either way. Reader liveness uses the same `fcntl` byte locks at the
  process id. On Windows `mti_format` is `0x1` (`MDB_PIDLOCK` 0): readers
  take no pid locks, and `mdb_reader_check` asks whether the process
  exists, as C does there (`KNOWN_C_BUGS.md` row 42 for the one difference).
* **Lock file: format 2** (LMDB 1.0's `MDB_LOCK_VERSION 2`), the lock file
  of LMDB 1.0 data files: the version follows the data format. Header
  `magic, format, txnid, numreaders`, then the reader lock; `mti_format` is
  `2 + (MDB_lock_desc << 12)`, a per-platform constant computed with C's
  formula: `0x28570002` on macOS, `0x2cd82002` on Linux aarch64 glibc,
  `0x2c2f6002` on Linux x86-64 glibc (measured once with `layout_dump10`
  in an emulated x86-64 container; the test runs do not cover x86-64).
  On macOS the file holds a 64-bit hash (`mtb_mutexid`) and
  the semaphore names are derived from it, as 1.0 does; there is no writer
  lock cache line, so the reader slots start at 64. Windows does the same
  with its mutexes (`Global\MDB` names), `mti_format` `0x08138002`. On Linux the mutexes
  are at 24 and 128 (64 on x86-64), the slots at 192 (128). rlmdb creates
  and attaches to it as C 1.0 does. On the BSDs (OpenBSD and FreeBSD
  measured, the others computed): FreeBSD `0x2986c002`, mutexes at 24 and 64, slots at
  128; OpenBSD, NetBSD and DragonFly `0x2889a002` (`MDB_LOCK_TYPE` 8, SysV
  semaphores), layout in the platform table.
* **Lock files of the other version** are refused with
  `MDB_VERSION_MISMATCH` while another process holds them, and
  re-initialised in the opener's version by an exclusive opener, by C and
  Rust alike.
* **Page size** is chosen when an environment is created and recorded in
  the file, as in C: the OS page size, capped at 32 KiB (`MAX_PAGESIZE`):
  4 KiB on Linux and Windows, 16 KiB on Apple Silicon macOS.
* **Data file size on Windows** follows the C release of the format there:
  a 0.9 file opened for writing is extended to the map size (C 0.9 maps
  only what the file holds, so it sets the file to the map size first, and
  so does rlmdb), a 1.0 file grows with the writes (C 1.0's reserved
  section; a writer commits the pages it adds in its view, as C 1.0 does,
  which is what makes them visible to the other processes). rlmdb never shrinks a 0.9 file when the map size shrinks; C
  0.9 tries, and fails (`ERROR_USER_MAPPED_FILE`) while another process
  maps more, for C and Rust peers alike, and otherwise cuts the file, also
  pages another process committed past its size meanwhile. rlmdb reads the
  size again and extends the file holding the writer mutex
  (`KNOWN_C_BUGS.md` row 57). A read-only 1.0 environment maps
  the file as it is and maps it again when a snapshot needs more (C 1.0's
  faults instead, `KNOWN_C_BUGS.md`, "LMDB 1.0"). An existing environment
  is always opened with the page size recorded in it.
* **Maximum key size** is 511 bytes (`mdb_env_get_maxkeysize`), also for
  `MDB_DUPSORT` data items; the item size that moves a value to overflow
  pages is computed as C does.
* **What a Rust writer leaves behind** is what a C writer would leave for
  the same operations: same tree shape and page counts (including
  `md_branch_pages`/`md_leaf_pages` counting sub-DB pages), same free list
  page by page, same spill decisions. Compacting copies are byte-identical
  to `mdb_copy -c`, plain copies to `mdb_copy`, with one exception: a plain
  copy never writes a meta page newer than the snapshot it pins. When the
  source's other meta page names a newer transaction, the copy gets the
  snapshot's meta there (the part a commit writes), so both pages describe
  the snapshot; `mdb_copy` copies the page as it is, and the newest meta
  page of its copy then names pages the copy lacks. A sound environment
  has no such page while the copy holds the writer lock: it takes a commit
  whose meta page reached the file while its write or sync failed (C on
  macOS keeps the page after a failed `F_FULLFSYNC`, `KNOWN_C_BUGS.md` row 41;
  C and rlmdb keep it when writing the old txnid back fails too) or,
  without a lock file, a writer of another process racing the copy. So the
  bytes differ from `mdb_copy`'s only for files that no C writer leaves
  without such a failure (or an unserialised writer) in between. Where C
  0.9.37 would leave a corrupt tree or leak pages (`KNOWN_C_BUGS.md` rows 11,
  14, 15, 19, 38 and 56), Rust writes the correct result instead, which C
  reads normally. Where a C bug decides shared state (sort order of misused
  integer keys in row 7, pages leaked by `mdb_drop` on the main DB in row 21, a
  child's dirty room in row 22), the bug is ported, so both sides agree.
* A new Rust environment records map address 0 (`mm_address`), because
  `MDB_FIXEDMAP` is ignored; to C, 0 means "map anywhere" (row 9). The
  `MDB_FIXEDMAP` bit itself is stored in the meta flags as C stores it.

## Mixed C and Rust processes

* Any number of C and Rust processes may use one environment at the same
  time: readers of both see consistent snapshots, and writers of both are
  serialised by the shared writer lock (a write transaction of either
  waits for the other's). MVCC holds across implementations: a snapshot a
  reader of either pins is never overwritten by a writer of either. A C
  reader that races a commit in `mdb_txn_renew0` can see a snapshot newer
  than the txnid it pins, and its next snapshot is then older
  (`KNOWN_C_BUGS.md` row 31); readers on `rlmdb` re-check the meta page and
  never go back. A read transaction of a C read-only handle can read the
  first commit of an environment while it is in flight, or after it
  failed (row 45); readers on `rlmdb` pin the published snapshot.
* A process that dies holding the writer lock: on Linux the robust mutex
  lets the next writer (C or Rust) recover, as between C processes. On
  macOS semaphores are not robust; C has the same limitation. FreeBSD
  recovers like Linux. On OpenBSD, NetBSD and DragonFly the named
  semaphores of a 0.9 lock file are not robust either (a crashed writer
  leaves the lock taken until an exclusive opener re-creates the
  semaphores, as in C); the SysV semaphores of a 1.0 lock file are
  (`SEM_UNDO` frees the semaphore, the flag the dead holder left set makes
  the next holder recover, as C 1.0's `mdb_sem_wait`; the `killed_writer`
  scenario checks both on OpenBSD).
* On OpenBSD, NetBSD and DragonFly the exclusive opener of a 1.0
  environment finds the SysV set at the lock file's `ftok` key that the
  last user left behind, if it died with the environment open, but it may
  also find another program's set whose key collides. C 1.0 takes over
  any set of two or more semaphores that the set's mode lets it use
  (`KNOWN_C_BUGS.md` row 46). rlmdb takes over a set of two that the
  stale lock file names in `mtb_semid` (a crashed user's, of any account)
  or that its own account owns (or any, as root), and refuses any other
  with `EEXIST`. A set that a C 1.0 exclusive opener has
  taken over is named in the lock file afterwards, and rlmdb then takes
  it too: the refusal protects another program's set only until a C
  process opens the environment first. Attaching to a set, while another
  process has the environment open, makes C's `IPC_STAT`/`IPC_SET` check
  on both sides, which only the set's owner, its creator and root pass.
  Checked by hand on OpenBSD with two accounts, C 1.0 and rlmdb.
* Reader slots of dead processes stay until `mdb_reader_check` (C or Rust,
  `mdb_stat -rr` of either) or an exclusive re-open clears them, as in C.
* When a writer of either side grows the data file beyond another
  process's map, that process gets `MDB_MAP_RESIZED` at the next
  transaction begin and adopts the new size with `mdb_env_set_mapsize(env,
  0)` (`Environment::set_map_size`), as in C.
* Custom comparators are per-process callbacks in both implementations:
  every process must install the same order (`mdb_set_compare`).
* **Not supported:** opening the same environment in one process through
  both the C library and the Rust library. POSIX record locks belong to the
  process, so closing either handle would drop the other's locks. (Within
  the Rust library, a second open of the same environment fails with
  `EBUSY`, also under another name (a symlink, hard links of its files, a
  bind mount) and before it touches the lock file, except under
  `MDB_NOLOCK`, where handles share one in-process reader table and writer
  lock.)
* `MDB_NOLOCK` environments have no lock file and no cross-process locking
  in either implementation: keeping other processes away while one writes
  is the application's job, as in C. Within one process rlmdb serialises
  write transactions with its in-process writer lock and tracks read
  transactions in an in-memory reader table, so a writer never reuses a
  page that a live read transaction of the process reads; C tracks no
  readers then and does reuse them (`KNOWN_C_BUGS.md` row 35). Any number of
  `MDB_NOLOCK` handles may open one environment in a process, as in C
  (each `Environment` or `MDB_env` with its own map; for example one per
  embedded interpreter, each loading the library with `dlopen`): they
  share one reader table and writer lock per data file (identified by
  device and inode), so writers of all of them are serialised and keep the
  pages of readers of all of them. A handle with a lock file and a
  `MDB_NOLOCK` handle of one file refuse each other with `EBUSY`. Through
  the C API `mdb_env_info`, `mdb_reader_list` and `mdb_reader_check`
  report what C reports without a lock table (`me_numreaders` 0, `(no
  reader locks)`, nothing cleared); `Environment::in_memory_readers` gives
  Rust callers the in-memory count.

## Flags

Environment flags (`mdb_env_open`, `EnvironmentFlags`):

| Flag | Rust |
|---|---|
| `MDB_NOSUBDIR`, `MDB_RDONLY`, `MDB_NOSYNC`, `MDB_NOMETASYNC`, `MDB_NORDAHEAD` | honoured, as in C |
| `MDB_NOLOCK` | no lock file and no cross-process locking, as in C; read transactions of the process are tracked in memory (see above, `KNOWN_C_BUGS.md` row 35) |
| `MDB_NOTLS` | accepted; always in effect (see below) |
| `MDB_WRITEMAP` | the writable map is not used: pages are written with `pwrite`, as without the flag, and the files are byte for byte those written without it. C with the flag extends the data file to the map size (`ftruncate` in `mdb_env_open` and `mdb_env_set_mapsize`); rlmdb does not: the file stays as long as a writer without the flag, C or Rust, leaves it. What the flag changes through the API is C's: nested transactions are refused (`MDB_BAD_TXN`, `MdbError::BadTxn`: C 0.9's code; C 1.0 returns `EINVAL` and allows read-only children, which rlmdb does not have), `mdb_env_set_flags` cannot change it (`EINVAL`), a read-only open drops it silently (`mdb_env_get_flags` does not report it). On OpenBSD an open for writing with it fails with `ENOTSUP` (below) |
| `MDB_MAPASYNC` | accepted and ignored: it only changes how C flushes a writable map; commits and `mdb_env_sync` sync as without it |
| `MDB_FIXEDMAP` | accepted and ignored (the bit is recorded in a new file, the address is 0) |
| `MDB_NOMEMINIT` | accepted and ignored (buffers are always zeroed) |
| `MDB_PREVSNAPSHOT` (1.0) | honoured as in C 1.0, for environments of both formats: the older meta page until the first commit that writes; a writer must be alone (`MDB_ENV_BUSY`) and keeps the exclusive lock on the lock file until that commit, a read-only handle that got it until it is closed. Not ported from C 1.0: its first commit publishing the older txnid (`KNOWN_C_BUGS.md` row 67), a read-only handle next to other processes publishing it in their lock file (row 68), a plain copy naming the latest commit (row 69), a handle that closes holding the exclusive lock leaving it to the processes that waited (row 70). A prepared transaction's commit (two-phase commit) ends the flag as a plain commit does; `mdb_env_rollback` while the flag lasts is C's (the newest commit, the reported txnid plus one) and then ends the flag, where C keeps it and reports the page the rollback wrote (row 71). A `NO_LOCK` handle with it has the data file to itself in the process until its first commit (row 35) |
| `MDB_ENCRYPT`, `MDB_REMAP_CHUNKS` (1.0) | `EINVAL`, as 0.9 does for flags it does not know, also for LMDB 1.0 environments (not implemented); `mdb_env_set_flags` refuses `MDB_ENCRYPT` too |

`mdb_env_set_flags` changes the same flags as C (`MDB_NOSYNC`,
`MDB_NOMETASYNC`, `MDB_MAPASYNC`, `MDB_NOMEMINIT`). All of these are
per-process choices that the files do not depend on (except
`MDB_NOSUBDIR`, which names the files), so a C peer cannot tell which a
Rust process uses; with `MDB_PREVSNAPSHOT` it sees what a C 1.0 process
with the flag does to the lock file and the data file (it waits for the
first commit, which discards the latest one), for 0.9 files too.

`MDB_WRITEMAP` is the one that changes how a process writes, and
`lmdb.h` says not to mix processes with and without it on one
environment. To the other processes an rlmdb process with the flag is
one without it: it writes with `pwrite`. Where a file's maps and its
descriptors share one page cache (Linux, macOS, FreeBSD and the other
BSDs, Windows) every process sees a page as soon as another has written
it, whichever way. OpenBSD keeps the mapped pages apart from what
`pwrite` and `pread` see (C invalidates its map after each write,
`MDB_Invalidate`; `KNOWN_C_BUGS.md` row 52 shows the effect on the meta
page), so there an rlmdb process that accepted the flag would be the
mixing `lmdb.h` forbids, next to C processes that write through their
map. On OpenBSD rlmdb therefore refuses the flag for an open for
writing, with `ENOTSUP` rather than C's `EINVAL` for a bad flag, so that
a program can tell "not supported here" from a wrong flag (as with the
LMDB 1.0 functions rlmdb does not implement), until it implements a
writable map. A read-only open drops the flag first, as in C, and is
not refused (it writes nothing).

Database flags (`MDB_REVERSEKEY`, `MDB_DUPSORT`, `MDB_INTEGERKEY`,
`MDB_DUPFIXED`, `MDB_INTEGERDUP`, `MDB_REVERSEDUP`, `MDB_CREATE`) and write
flags (`MDB_NOOVERWRITE`, `MDB_NODUPDATA`, `MDB_CURRENT`, `MDB_RESERVE`,
`MDB_APPEND`, `MDB_APPENDDUP`, `MDB_MULTIPLE`) are all honoured with C's
semantics and stored as C stores them, with three refusals where C would
corrupt data: `MDB_RESERVE` on `MDB_DUPSORT` is `EINVAL` (row 16),
`MDB_DUPFIXED` items of another size are `MDB_BAD_VALSIZE` (row 12), and
writes to a database with `MDB_DUPFIXED` but not `MDB_DUPSORT` are
`MDB_INCOMPATIBLE` (row 17).

## `MDB_NOTLS`: a superset

C without `MDB_NOTLS` ties a read transaction to its thread (one per
thread, reader slot in thread-local storage). The Rust library always
behaves like `MDB_NOTLS`: a reader slot belongs to a transaction, a
thread may hold any number of read transactions, and a read transaction
may move between threads (`RoTxn: Send`). The lock file does not record
the choice, and slots are used the same way, so C peers in either mode
are unaffected. Every program correct against C is correct against the
Rust library; the reverse is not true for programs that rely on it.

## API-level deviations

Everything below is visible only to the program calling the library; none
of it changes the files or what another process concludes about them.

* Plain C bugs not ported (`KNOWN_C_BUGS.md`): cursor operations on a
  cursor left past the end of a page (rows 4–6, 8, 13 and 18) return
  `MDB_NOTFOUND` or move sensibly instead of reading free page space;
  other cursors' duplicate counts are correct (row 14); malformed input
  gives errors, never a crash or a read outside a slice (row 3). Tool fixes:
  `rlmdb_load` keeps the first database's flags (row 1) and handles `-a`,
  `format=print` and odd lines correctly (rows 23–26), `rlmdb_stat -r`
  exits 0 (row 2).
* Version: `mdb_version()` of `librlmdb` reports rlmdb's own version and
  the line of `rlmdb_version_string()`, as programs link against it
  explicitly. The C API's stubs, which stand in for C, report their series
  with the patch level 85, above every C release, which tells rlmdb
  apart: 0.9.85 and `LMDB 0.9.85: (rlmdb <version>)`, and 1.0.85; the
  tools' `-V` prints the 0.9 string. `rlmdb_version()`
  (`rlmdb-capi/include/rlmdb.h`; `rlmdb::version_info()` in Rust) reports
  the rest: rlmdb's version and the C release each file format matches
  (0.9.37, 1.0.3).
* Headers: the C API's `lmdb.h` is LMDB 1.0.3's, unmodified, and
  `rlmdb.h` declares rlmdb's own functions; programs written for 0.9 may
  compile against 0.9's `lmdb.h` (with `rlmdb.h` after it) and link
  against the same symbols.
* Through the C API (`rlmdb-capi/DETAILS.md`, "Differences from C LMDB
  0.9.37"): opening one environment twice in a process is `EBUSY`
  (except under `MDB_NOLOCK`, where handles share one in-process reader
  table and writer lock); NULL
  handles and use after free return `EINVAL` instead of crashing;
  handles of existing databases opened in a transaction are published at
  once; every function on a parent with an active child returns
  `MDB_BAD_TXN`; `MDB_MULTIPLE` that fails part-way reports 0 items;
  `mdb_cmp`/`mdb_dcmp` with built-in orders return -1/0/1;
  `mdb_set_compare(NULL)` restores the default order; at most 64 distinct
  C comparison functions per process; `mdb_env_set_assert` callbacks are
  never called (the library returns errors instead of asserting);
  `mdb_env_set_mapsize` is allowed while read transactions are active.

## What verifies it

All of these run on macOS and, through `scripts/linux-test.sh`, on Linux;
`scripts/check-all.sh` runs both. In each, a C library or tool built from
`tests/lmdb-c/0.9` at test time is the oracle.

| Promise | Verified by |
|---|---|
| Struct layout of every on-disk and lock-file structure equals C's | `interop/tests/layout.rs` (C `layout_dump` vs the Rust constants), `rlmdb` unit tests in `format/` |
| Rust reads C-written files exactly | `rlmdb/tests/c_databases.rs` (cursor walks, `get`, all `SET*`/dup ops vs `mdb_dump`/`mdb_stat` on `mtest*`/`mdb_load` output), `rlmdb/tests/handbuilt.rs`, `interop` C→Rust scenarios |
| C reads Rust-written files; no page lost or shared | `rlmdb/tests/rust_writes.rs`, `write_interop.rs`, `interop` Rust→C scenarios, the C peer's page audit (`check-freelist`) after every scenario and C API test |
| Rust writes produce C's trees, cursor positions and free list | `rlmdb/tests/write_differential.rs` (same scripts in C and Rust, every cursor compared after every step; full-size spill comparison, ignored by default), `rlmdb-capi/tests/mtest.rs` (upstream `mtest*` against both libraries: same `mdb_stat -ff` free list, same dumps) |
| Concurrent C and Rust processes on one environment | `interop` (three peers per format: C, Rust, C-on-Rust; all nine writer/reader pairs; concurrent writer loops of both with reader loops of all three; `three_peers`; the same for LMDB 1.0 below), `rlmdb/tests/c_concurrency.rs`, `rlmdb-capi/tests/concurrency.rs` and `cross_process.rs` |
| Lock file created by either side | `interop` `reader_creates_lock_file`, `rlmdb/tests/c_concurrency.rs` (`rust_creates_environment_c_uses_it`, `c_creates_environment_rust_attaches`, `exclusive_opener_resizes_small_lock_file`) |
| Lock file format 2 (LMDB 1.0): every offset, size and `MDB_LOCK_FORMAT` equals C 1.0's; `mti_format` per platform; macOS semaphore names | `interop/tests/lockfile10.rs` `lock_file_lines_match_c` (`layout_dump` and `layout_dump10` vs `LOCK_V09`/`LOCK_V10`), `rlmdb` unit tests in `format/lockfile.rs` (the measured values, the `MDB_lock_desc` formula for all three platforms) and `os/shared_lock.rs` (`mdb_pack85` names) |
| BSD lock primitives: the SysV semaphore set of 1.0 lock files (created, attached through the stored id with `IPC_STAT`/`IPC_SET`, taken and released, a holder that dies reported to the next as `OwnerDied`, removed by the last user; which existing set at the key the exclusive opener takes over: two semaphores, and named by the stale lock file or ours, `KNOWN_C_BUGS.md` row 46), `ftok` as libc computes it; NetBSD's short names; the per-BSD layouts | `rlmdb` unit tests in `os/shared_lock.rs` (`sysv::tests`, built on macOS too, which has the same SysV interface; `imp::tests::v09_name_length`) and `format/lockfile.rs` (`lock_format_v2_per_platform`; `freebsd_layout` and `bsd_semaphore_layout` run only on those systems) |
| Lock file format 2 shared with C 1.0 processes: an rlmdb `Environment` attaches to C 1.0's table (header, `mtb_mutexid` equal to C's hash, C's table size, C's reader in `reader_list` as in `mdb_stat10 -r`, writer lock exclusive both ways, a killed C reader cleared by `reader_check`) and C 1.0 attaches to rlmdb's (lists the Rust reader, `mdb_stat10 -e` sees rlmdb's table size, a C commit moves `mti_txnid`) | `interop/tests/lockfile10.rs` `rust_attaches_to_c10_lock_file`, `c10_attaches_to_rust_lock_file` |
| Lock files of the two versions refuse each other while held (`MDB_VERSION_MISMATCH` from rlmdb, C 0.9 and C 1.0; rlmdb meets one when a data file of the other format replaced the one a live process uses, and leaves the table alone), and an exclusive opener of either implementation re-initialises a stale table of the other version | `interop/tests/lockfile10.rs` `lock_versions_refuse_each_other`, `stale_lock_files_of_the_other_version_are_reinitialised` and the two tests above; `rlmdb` `core::reader` unit test `exclusive_opener_reinitialises_other_version` |
| Reader table, stale readers, `mdb_reader_check` | `interop` `readers_list`, `stale_reader_cleared_by_reader`, `stale_reader_cleared_by_mdb_stat`; `rlmdb-tools/tests/readers.rs` |
| MVCC across implementations, map growth | `interop` `mvcc_hold_reader`, `rlmdb-capi/tests/concurrency.rs` (snapshots byte-identical while the other side commits; `MDB_MAP_RESIZED`) |
| A second open of an environment the process has open, under another name (hard links of both files, of the lock file alone): refused with `EBUSY` before the lock file is set up again or a descriptor of it closed, read-write, read-only and `MDB_NOLOCK`, both formats, with and without `MDB_NOSUBDIR`; the open handle keeps its reader slot, `mti_txnid`, its record locks (another process attaches to its table), the value its reader holds and the txnid of its next writer | `rlmdb` unit test `core::registry::tests::an_environment_under_another_name_is_refused_before_its_lock_file`, `rlmdb/tests/rust_env.rs` (`second_open_under_another_name_leaves_the_first_alone`), `rlmdb-capi/tests/capi_alias.rs` |
| `MDB_NOTLS` superset | `interop` `notls_readers` and every scenario (C peers in TLS mode next to Rust readers), `rlmdb/tests/rust_env.rs` (`transactions_move_between_threads`) |
| `MDB_NOSUBDIR`, read-only, `MDB_NOLOCK` | `interop` `nosubdir`, `rlmdb/tests/core_api_c2.rs` |
| `MDB_WRITEMAP`: C's limits (nested transactions refused, the flag not changeable, dropped by a read-only open), the same files as without the flag (both formats, spilling, a map resize, compacting copies), read by C 0.9 and 1.0; refused for writing on OpenBSD (`ENOTSUP`) | `rlmdb/tests/write_map.rs`, `rlmdb-capi/tests/capi_writemap.rs` (against C 0.9, C 1.0 and the three Rust builds; run on OpenBSD by hand) |
| `MDB_NOLOCK` within a process: a long-lived reader keeps its pages (page numbers and free list the same as with a lock file), also against spilling and nested write transactions and against readers on other threads; reset, renew, abort and drop (on another thread) unregister; writers stay serialised; a reader that begins while commits happen pins the snapshot it reads (its value of a key the writer sets to its txnid equals its id, and values it holds do not change across many commits; both formats, in the writer's handle and in another one); an open handle sees commits another process made while it had no transaction (read transactions, a plain copy, its own writer); the C API shows C's page reuse with the C library and none with the Rust library, and both report the same reader information | `rlmdb` `core::reader` unit tests `no_lock_*`, `rlmdb/tests/rust_env.rs` (`no_lock_environment`, `no_lock_writers_are_serialised`, `no_lock_readers_pin_the_snapshot_they_read`), `rlmdb/tests/c_concurrency.rs` (`no_lock_handle_sees_commits_of_another_process`), `rlmdb-capi/tests/capi_nolock.rs` |
| Several `MDB_NOLOCK` handles of one environment in a process: read-only handles opened at once on threads; a reader of one handle keeps its pages while another commits (page numbers and free list the same as one handle with a lock file); writers of different handles serialised; a handle closed on another thread while another's reader is live; the file recognised under other names (symlink, `MDB_NOSUBDIR` path of the data file, hard link); a lock-file handle and a `NO_LOCK` handle refuse each other; the shared state gone with the last handle. Through the C API: threads that each `dlopen` the shared library (`RTLD_LOCAL` and `RTLD_GLOBAL`) and open the environment `MDB_RDONLY \| MDB_NOLOCK`, then `dlclose` and load it again, against the C and the Rust library; two read-write handles | `rlmdb` unit tests `core::registry::tests`, `core::reader` `no_lock_handles_*`, `no_lock_closing_a_handle_*`, `rlmdb/tests/rust_env.rs` (`no_lock_handles_may_share_an_environment`, `no_lock_read_only_handles_on_threads`, `no_lock_handles_serialise_writers_and_keep_readers`), `rlmdb-capi/tests/capi_dlopen.rs`, `capi_nolock.rs` |
| Nested transactions | `rlmdb/tests/nested_txn.rs` (written by one side, checked by the other), `interop` `nested_txns`, `reader_loop_during_nested`, `rlmdb-capi/tests/c/capi_write.c` |
| Copies byte-identical to `mdb_copy [-c]` | `rlmdb/tests/env_copy.rs`, `rlmdb-tools/tests/copy_drop.rs`, `interop` `copy_dump_equal` |
| A plain copy of a file with a meta page newer than the snapshot it pins gets the snapshot's meta there (readable, where `mdb_copy`'s copy is not); a failed sync after the meta page write is fatal and writes the old txnid back (except for the second meta page of a commit that split the pages it freed, feature `split-freelist`, where the commit stands: `docs/split-freelist-details.md` section 5.4), so a copy taken before the re-open, by another process or `NO_LOCK` handle, shows the last good snapshot (both formats) | `rlmdb/tests/env_copy.rs` (`plain_copy_never_emits_a_meta_newer_than_its_snapshot`), `rlmdb/tests/robust_io_errors.rs` (`robust_failed_meta_sync_is_fatal`, and on macOS `robust_failed_full_fsync_is_fatal`) |
| A read transaction of a read-only handle pins the snapshot `mti_txnid` names also while it is 0, so it never reads the first commit of an environment while that commit is in flight or after it failed, where C's read-only handles take the newest meta page (`KNOWN_C_BUGS.md` row 45; both formats; C 0.9's `mdb_dump` as the oracle) | `rlmdb/tests/robust_io_errors.rs` (`robust_read_only_reader_skips_unpublished_first_commit`) |
| The C API behaves as C (return codes, outputs, traces) | `rlmdb-capi/tests/c/capi_read.c`, `capi_write.c` (run against both libraries; traces must be identical; `DIFFERS()`/`DEVIATION()` mark the documented deviations), `rlmdb-capi/tests/tools.rs` (upstream `mdb_stat.c`/`mdb_dump.c` linked against both print the same) |
| The tools behave as C's | `rlmdb-tools/tests/*.rs` (every option on every environment: same stdout, stderr, exit code; loaded environments identical as C sees them; `-V` prints rlmdb's version line where C prints its own) |
| `mdb_version` of `librlmdb` reports rlmdb's version and the line of `rlmdb_version_string()`; the 0.9 stub 0, 9, 85 and `LMDB 0.9.85: (rlmdb <version>)`, the 1.0 stub 1, 0, 85 (major and minor those of the C series); the tools' `-V` the 0.9 string | `rlmdb-capi/tests/c/capi_read.c` (`MDB_VERSION_STRING` and 0.9.37 for C, rlmdb's for Rust), `capi_version.c`, `capi_artifacts.rs`, `capi_headers.c`, unit tests in `rlmdb/src/version.rs`, `rlmdb-capi/src/version.rs`, `rlmdb-tools/src/common.rs` |
| `rlmdb.h`: `rlmdb_version()` (struct `size`, numbers), `rlmdb_version_string()` (the `Display` line of the library's `rlmdb::VersionInfo`); usable from C++ | `rlmdb-capi/tests/capi_version.rs` (`tests/c/capi_version.c` built with either `lmdb.h`, as C and as C++, against `librlmdb`) |
| Corrupt input never crashes | `rlmdb` `format::page` unit tests (`corrupt_pointers_do_not_panic`), `rlmdb/tests/handbuilt.rs` (`corrupt_pages_give_errors_not_panics`) |

## The LMDB 1.0 data file

rlmdb also reads and writes the data file of C LMDB 1.0 (upstream
`mdb.RE/1.0` at d4dc8e2, vendored in `tests/lmdb-c/1.0`: LMDB 1.0.3, 1.0.2 plus
ITS#10642/10643; `MDB_DATA_VERSION 3`), with the
differences of `DESIGN.md` ("The LMDB 1.0 data file"). The promises:

* **Format selection.** An existing data file is opened in its format
  (magic and version of the first meta page, `rlmdb::sniff_format`); asking
  for the other format is `MDB_VERSION_MISMATCH`, as is a version 2 file
  (lmdb-js prerelease builds); a header of neither format is `MDB_INVALID`.
  All of it is decided before the lock file is touched. A new environment is
  LMDB 0.9 unless 1.0 is requested: per environment
  (`EnvironmentBuilder::format`, `rlmdb_env_set_format`, `rlmdb_load -F`),
  else by the process default (`rlmdb::set_default_format`,
  `rlmdb_set_default_format`), else by the environment variable
  `RLMDB_DEFAULT_FORMAT=1.0` (read by the C API and the tools, by the Rust
  API only on request; see "Environment variables"). **The variable is experimental**: it may be
  removed or restricted in a later release, because a stray variable
  silently creates files C 0.9 cannot open. A value other than `0.9` or `1.0` is ignored.
  None of the defaults applies to an existing file.
* **Page sizes** 256 B to 64 KiB for new 1.0 environments
  (`EnvironmentBuilder::page_size`, C 1.0's `mdb_env_set_pagesize`; the OS
  page size by default); the maximum key size and the overflow threshold
  follow the page size as in C 1.0 (442 bytes on 1 KiB pages, 1978 on 4 KiB,
  8122 on 16 KiB, 32698 on 64 KiB).
* **What a Rust writer leaves behind** in a 1.0 environment is what C 1.0
  leaves for the same operations, page by page: tree shape, split points,
  free list, spill decisions, sub-pages, `MDB_ovpage` references, and the
  `mp_txnid` of every page (`mdb_page_flush`'s stamp, which C 1.0 writers
  rely on). Copies are byte-identical to `mdb_copy10` and `mdb_copy10 -c`
  (but for a meta page newer than the snapshot, as in 0.9 files);
  a load is page for page `mdb_load10`'s.
* **Refused 1.0 features:** encrypted environments (`MDB_ENV_ENCRYPTION`)
  and page checksums (`MDB_BAD_CHECKSUM`), with C 1.0's codes.
* **Lock file:** a 1.0 environment uses the version 2 lock file ("Lock
  file: format 2" above), so C 1.0 and rlmdb processes share an open
  environment: readers pin pages against the other side's writer, and
  both see each other's readers and the writer lock.
* **The C API** (`rlmdb-capi`) opens 1.0 environments through the `mdb_*`
  functions, which its `lmdb.h`, LMDB 1.0's, declares with 1.0's
  constants and 1.0's functions, and `rlmdb.h` for the format functions
  (`rlmdb-capi/DETAILS.md`; a program written for 0.9 includes 0.9's
  `lmdb.h` and `rlmdb.h` and has all but 1.0's 13 functions): keys and
  `MDB_DUPSORT` items up to the environment's `mdb_env_get_maxkeysize`,
  1.0's page sizes (`mdb_env_set_pagesize`), `mdb_txn_flags`,
  `mdb_cursor_is_db`, `mdb_strerror` of 1.0's codes, two-phase commit
  (`mdb_txn_prepare`, `mdb_env_rollback`, in both formats; the
  differences, `KNOWN_C_BUGS.md` rows 61 to 64, are in
  `rlmdb-capi/DETAILS.md`), incremental backups (`mdb_env_incr_dumpfd`,
  `mdb_env_incr_dump`, `mdb_env_incr_loadfd`, 1.0 environments only:
  dumps that C 1.0 and rlmdb load into each other's copies with the same
  result, the source's file, and that are C 1.0's bytes but where C's
  dump takes stale free pages for pages, `interop/tests/incr10.rs`; the
  differences, rows 65, 66 and 72 to 74, are in `rlmdb-capi/DETAILS.md`). Every C
  library (`librlmdb` and the two stubs) exports all 13 functions LMDB
  1.0's `lmdb.h` adds; those of 1.0's encryption, checksums and crypto
  modules make C 1.0's argument checks and return `ENOTSUP` (rlmdb
  implements none of them). The LMDB 1.0
  stub creates 1.0 environments unless asked otherwise, so a program
  built for C 1.0 gets what C 1.0 would give it. What a C
  program writes through it is what C 1.0 writes, and C 1.0 reads it; what
  C 1.0 writes, it reads. Return codes stay 0.9's where 1.0 changed them
  (`EACCES` for writes in a read-only transaction). `mdb_drop` of the main
  DB does what C 1.0's does (`MDB_DBIS_BUSY`, named databases freed;
  `KNOWN_C_BUGS.md`, section "LMDB 1.0").
* **The tools** (`rlmdb-tools`) open existing 1.0 files in their format and
  print what C 1.0's tools print for them (the per-database page size of
  `rlmdb_stat`, named databases with their NUL found by `-a`); `rlmdb_load
  -F 1.0` loads what `mdb_load10` loads, page for page, honouring
  `db_pagesize=`. Not reproduced: C 1.0 reports the process's map address
  where the file records none (`mdb_stat -e`, `mapaddr=` in dumps).

| Promise (1.0 format) | Verified by |
|---|---|
| Format detection and selection, page sizes, key size limit, refused features | `rlmdb/tests/format_v10.rs`, `rlmdb/tests/rust_env.rs` (`data_file_format`), `rlmdb::format::meta` unit tests (`sniff`) |
| The 1.0 page, node, overflow and meta layout | `rlmdb::format::{layout, page, node, meta}` unit tests (hand-built 1.0 pages), `interop/tests/oracle10.rs` (`layout_dump10`) |
| Rust reads C 1.0's files exactly (512 B to 64 KiB pages, `mtest*10`) | `interop/tests/format10.rs` (`rlmdb_reads_c10_files_at_every_page_size`, `rlmdb_reads_mtest10_environments`: cursor walks both ways, `get`, statistics vs `mdb_dump10`/`mdb_stat10`) |
| Rust writes C 1.0's pages, cursor positions and free list, at 1, 4, 16 and 64 KiB pages | `interop/tests/write_differential10.rs` (the lock-step harness of `rlmdb/tests/common/differential.rs` with `writeops` built against 1.0: plain, integer, reverse, DUPSORT, DUPFIXED, overflow overwrites, deep trees, nested transactions, drops, spills; every step compared, then `mdb_dump10`, `cpeer10 check-freelist`, and `interop::pagecmp` page by page including `mp_txnid` and `MDB_ovpage`) |
| Spills write what C 1.0 would | `write_differential10.rs` (`diff10_spilling_rust_side`: Rust spills where C does not, same files; `diff10_spill_full_size`, `#[ignore]`d: both spill), `rlmdb/tests/format_v10.rs` (`spilling_leaves_the_same_file`) |
| Copies byte-identical to `mdb_copy10 [-c]`, loads to `mdb_load10` | `interop/tests/format10.rs` (`copies_match_mdb_copy10`, `rlmdb_loads_what_mdb_load10_loads`) |
| C 1.0 continues writing what Rust wrote and the reverse | `interop/tests/format10.rs` (`c10_and_rlmdb_take_turns`, with the C 1.0 page audit after every turn) |
| The page audit and the structural comparison understand 1.0 | `interop/tests/audit10.rs` |
| Corrupt 1.0 input never crashes | `rlmdb/tests/robust_mutation.rs` (`*_v10` at 1 and 4 KiB pages, `*_v10_64k`, `robust_huge_overflow_refs_v10`), `rlmdb/tests/robust_io_errors.rs` (every case in both formats), `rlmdb/tests/format_v10.rs` (`unknown_headers_are_refused_before_the_lock_file`), `rlmdb::format::meta` unit test `sniff` (a header of one shape claiming the other version) |
| Concurrent C 1.0 and Rust processes | The interop matrix of 1.0: every scenario of the 0.9 matrix with every (writer, reader) pair of the three 1.0 peers, C 1.0 (`cpeer10`), Rust and C-on-Rust, C 1.0 verifying and auditing (`interop/tests/c10_vs_c10.rs`, `c10_writes_rust_reads.rs`, `rust_writes_c10_reads.rs`, `c10_writes_conrust_reads.rs`, `conrust_writes_c10_reads.rs`, `rust_vs_rust10.rs`, `conrust_vs_conrust10.rs`, `rust_writes_conrust_reads10.rs`, `conrust_writes_rust_reads10.rs`); writer loops of all three at once (`three_peers10.rs`); C 1.0 and Rust in both roles at 256 B, 1 KiB and 64 KiB pages (`pagesize10.rs`); `interop/tests/format10.rs` (`c10_reader_pins_pages_against_rlmdb_writer`, `rlmdb_reader_pins_pages_against_c10_writer`, `c10_and_rlmdb_share_an_open_environment`), `interop/tests/lockfile10.rs` |
| Both formats in one process: an LMDB 0.9 and an LMDB 1.0 environment open at once, each still shared with the C peer of its release | `interop/tests/mixed_formats.rs` (`rpeer formats-loop`: writer loops on both, one thread each, and snapshot checks of both, next to C 0.9 and C 1.0 writer and reader loops), `rlmdb/tests/mixed_formats.rs` (threads writing and reading a 0.9 and a 1 KiB-page 1.0 environment, held snapshots, copies, lock-file versions, reopening) |
| Defaults for new environments: builder, then `set_default_format`, then `RLMDB_DEFAULT_FORMAT` where the variables are read (unparseable values ignored), then the builder's fallback (0.9; 1.0 in the C API's 1.0 stub); never for existing files | `rlmdb/tests/default_format.rs`, `rlmdb-capi/tests/c/capi_format.c` (`test_defaults`), `rlmdb-capi/tests/capi_artifacts.rs` (each library, with and without the functions and the variable), `rlmdb-tools/tests/format.rs`, `interop/tests/capi10.rs` (`capi_creates_1_0_with_the_default_format_variable`, `capi_creates_0_9_by_default`) |
| The C libraries (`librlmdb`, the 0.9 and the 1.0 stub) export every function of LMDB 0.9's and 1.0's `lmdb.h` and of `rlmdb.h`, and nothing else; each reports its version (rlmdb's, 0.9.85, 1.0.85); SONAMEs and install names | `rlmdb-capi/tests/capi_artifacts.rs` |
| The headers: `include/lmdb.h` is LMDB 1.0.3's `lmdb.h` after one comment; `rlmdb.h` declares only `rlmdb_*` functions and compiles after either `lmdb.h` and alone, as C and C++; LMDB 1.0's API with `include` alone | `rlmdb-capi/src/version.rs` (`shipped_header_is_the_unmodified_lmdb_1_0_header`), `rlmdb-capi/tests/capi_headers.rs`, `capi_artifacts.rs`, `scripts/update-c-sources.sh --check` |
| LMDB 1.0's `mdb_env_set_pagesize`, `mdb_txn_flags`, `mdb_cursor_is_db` as C 1.0's; its unimplemented functions return `ENOTSUP` after C 1.0's argument checks and change nothing | `rlmdb-capi/tests/capi_v10.rs` (`tests/c/capi_v10.c` against C 1.0, the 1.0 stub and `librlmdb`) |
| `RoCursor::is_db` and `RwCursor::is_db` say what C 1.0's `mdb_cursor_is_db` says, in both formats (named databases and plain items of the main DB, a 48-byte plain value, named, empty and `DUPSORT` databases, cursors past either end and after a failed `MDB_SET`) | `rlmdb/tests/cursor_is_db.rs` (C 1.0's results from `capi_v10`) |
| Programs built for C LMDB 1.0 run on the 1.0 stub as on C 1.0 (1.0's `mtest*.c`: same output, same environments for C 1.0's `mdb_stat` and `mdb_dump`) | `rlmdb-capi/tests/mtest.rs` (`mtest_1_0` .. `mtest5_1_0`) |
| The installed layout; programs built against shared C LMDB 0.9 and 1.0 run on the stubs through `LD_LIBRARY_PATH`, `LD_PRELOAD` or `DYLD_LIBRARY_PATH` | `rlmdb-capi/tests/install.rs` |
| `rlmdb.h` format functions and 1.0's constants; `mdb_env_get_maxkeysize` before and after the open; `MDB_ENCRYPT` refused; `mdb_strerror` of 1.0's codes | `rlmdb-capi/tests/capi_format.rs` (`tests/c/capi_format.c`), `rlmdb-capi/src/version.rs` and `src/format.rs` unit tests |
| The C API with 1.0 environments at 1, 4 and 64 KiB pages: keys longer than 511 bytes, inline data above 16 KiB, `MDB_RESERVE`, `MDB_MULTIPLE`, `MDB_CURRENT`, inputs that point into dirty pages | `rlmdb-capi/tests/c/capi_format.c` (`test_large_items`) |
| C 1.0 reads what the C API writes (data sets verified by `cpeer10`, its page audit, `mdb_dump10`, `mdb_stat10`) and the C API reads what C 1.0 writes (`cpeer_capi verify`, keys over 511 bytes from `mdb_load10`) | `interop/tests/capi10.rs` |
| The tools on 1.0 files print what C 1.0's print and leave the files C 1.0's leave (`rlmdb_load -F 1.0`, `rlmdb_stat`, `rlmdb_dump`, `rlmdb_drop`, `rlmdb_copy`, on `mdb_load10` and `mtest*10` environments) | `interop/tests/tools10.rs` |
| `MDB_PREVSNAPSHOT` as in C 1.0, in both formats: the previous snapshot until the first commit, the flag reported until then, `MDB_ENV_BUSY` for a writer next to another process, other processes waiting for the first commit, read-only handles alone and shared, `NO_LOCK`, copies; the file a commit on the previous snapshot leaves and a compacting copy of a previous snapshot byte for byte C 1.0's; C 0.9 and C 1.0 audit what Rust writers leave; C 1.0's bugs (rows 67 to 69) shown in its build; a peer that waited for a handle holding the exclusive lock builds on the latest snapshot (row 70); a prepared transaction's commit ends the flag, its rollback, a rollback while the flag lasts, which ends it (row 71) | `rlmdb/tests/prev_snapshot.rs`, `rlmdb-capi/tests/capi_prevsnapshot.rs` (`tests/c/capi_prevsnapshot.c` against C 1.0, the 1.0 stub and `librlmdb` on both formats, two-phase commit included), `interop` scenario `prev_snapshot` (every pair with a peer that has the flag, 0.9 and 1.0, 256 B to 64 KiB pages) |
| The tools' `-v` as C 1.0's (`rlmdb_stat`, `rlmdb_dump`, `rlmdb_copy -c` byte for byte; `rlmdb_copy -v` a copy of the previous snapshot, row 69); on 0.9 files, what C 0.9's tools said before the last commit; C 1.0's tools on the 1.0 stub with `-v` | `interop/tests/tools10.rs` (`dash_v_matches_c10`), `rlmdb-tools/tests/prev_snapshot.rs`, `rlmdb-capi/tests/mtest.rs` (`mtest*_1_0`) |
| The tools' `-F` and `RLMDB_DEFAULT_FORMAT` handling; nothing changes for 0.9 files | `rlmdb-tools/tests/format.rs` |
| Opt-in features: the list and defaults of the build, enabling and disabling by name (and in Rust by `Feature`), unknown names (`RLMDB_UNKNOWN_FEATURE`), fixed ones (`RLMDB_FEATURE_IS_FIXED`), the state before and after the open, `RLMDB_FEATURES` (separators, `-`, last entry wins, a typo fails the open before any file is touched), the program winning over it, the features in the version string | unit tests in `rlmdb/src/feature.rs` (all three states, with a made-up table), `rlmdb/tests/features.rs`, `rlmdb-capi/tests/c/capi_features.c`, `rlmdb-tools/tests/format.rs` |
| Feature `split-freelist` (`docs/split-freelist.md`, `docs/split-freelist-details.md`): with it, the pages a transaction frees go into records of at most one page under consecutive keys from its txnid, and the commit writes its snapshot into both meta pages under two consecutive txnids; `PreparedTxn::id` and `mdb_txn_id` after `mdb_txn_prepare` report the second; every page used once; readers of older snapshots keep their pages; the previous meta page stays intact when the next writer writes pages and aborts; such a commit cannot be rolled back; a pair a dying process left half written is left as it is; a failed second meta write keeps the commit; `NO_LOCK` with a stale reader; without the feature, or where one record suffices, one record as in C. No C peer runs over these files | `rlmdb/tests/split_freelist.rs`, `rlmdb::core::freelist` unit test `split_free_pages_audit` (page audit), `rlmdb-capi/tests/c/capi_features.c` (`test_split_freelist`) |
| Environment variables: read by default in the C API and the tools, in the Rust API only on request (`read_environment`), turned off per handle (`rlmdb_env_read_environment`), none read with `RLMDB_IGNORE_ENV` set and non-empty; an explicit setting of the program wins | `rlmdb/tests/default_format.rs`, `rlmdb/tests/features.rs`, `rlmdb-capi/tests/c/capi_features.c`, `rlmdb-tools/tests/format.rs` |
| `mdb_drop` of the main DB in a 1.0 environment as C 1.0's (named databases deleted, `MDB_DBIS_BUSY`) | `rlmdb/tests/format_v10.rs` (`emptying_the_main_db_with_named_dbs`), `interop/tests/tools10.rs` (`mdb_drop_matches_mdb_drop10`) |
| `MDB_DUPFIXED` items over a quarter page (1.0's small pages) written as C 1.0 writes them | `interop/tests/write_differential10.rs` (`diff10_dupfixed_items_over_a_quarter_page`) |
