# Compatibility contract

This file says what rlmdb promises with respect to C LMDB, on which platforms,
and which tests check each promise. rlmdb here means the Rust library `rlmdb`
and the C API (`rlmdb-capi`) and tools (`rlmdb-tools`) built on it.

The reference is C LMDB 0.9.37, in `tests/lmdb-c/0.9`. rlmdb also reads and
writes the data file of LMDB 1.0, the second format it handles. Its promises
are in [The LMDB 1.0 data file](#the-lmdb-10-data-file).

"C" in this file means the C library built for 64 bits with its platform
defaults. Those are the defaults of the upstream `Makefile`:

* on Linux, `MDB_USE_POSIX_MUTEX` with robust mutexes,
* on macOS, `MDB_USE_POSIX_SEM`,
* on the BSDs, what [The BSDs](#the-bsds) says.

The promises come first. [What verifies it](#what-verifies-it) at the end
names the tests that check them. Bugs of C that rlmdb does not copy are rows
of [`KNOWN_C_BUGS.md`](KNOWN_C_BUGS.md), for example
[row 57](KNOWN_C_BUGS.md#row-57).

## Platforms

| Platform | Lock (C's and rlmdb's) | Status |
|---|---|---|
| macOS (arm64) | POSIX named semaphores | Tested in CI |
| iOS, tvOS, watchOS, visionOS (64-bit) | As macOS | Compiles only |
| Linux, glibc, x86-64 | Robust pthread mutexes | Tested in CI |
| Linux, glibc, aarch64 | Robust pthread mutexes | Tested in CI |
| Linux, glibc, s390x (big-endian) | Robust pthread mutexes | Tested nightly under QEMU |
| Android (bionic, 64-bit) | Pthread mutexes, not robust | Tested nightly in a Termux container |
| FreeBSD 13+ (64-bit) | Robust pthread mutexes | Tested by hand, weekly in a VM |
| OpenBSD (64-bit) | 0.9: POSIX named semaphores. 1.0: SysV semaphores | Tested by hand, weekly in a VM |
| NetBSD (64-bit) | As OpenBSD | Compiles only |
| DragonFly (64-bit) | As OpenBSD | Compiles only, not in CI |
| illumos (64-bit) | Robust pthread mutexes | Tested weekly in a VM |
| Solaris 11.4 (64-bit) | Robust pthread mutexes | Compiles only |
| Windows x86-64, MSVC | Named mutexes | Tested in CI |
| Windows x86-64, MinGW-w64 | Named mutexes | Tested by hand, C API in CI |
| 32-bit targets | | Not supported |

The status means:

* **Tested in CI:** the tests run on every pull request. The CI files are in
  `.github/workflows/`.
* **Tested nightly** or **weekly:** the tests run on that schedule in CI, and
  on demand.
* **Tested by hand:** the whole suite was run on that system by hand.
* **Compiles only:** the workspace compiles and passes the lints. No test has
  run there.
* **Not supported:** 32-bit targets stop the build with `compile_error!`.

The sections below give the details of each platform: the lock and its layout,
what was tested and where, and what is special. The lock-file layouts in full
are in `DESIGN.md`, section "Lock file". How each lock behaves for a user is
in [`docs/locking/`](docs/locking/platforms.md).

### Who can share a lock file

C and Rust processes must share the platform ABI. A lock file only means
something between processes that agree on the lock:

* on Linux, on `pthread_mutex_t`,
* on macOS, on the naming of the semaphores.

On Windows, C and rlmdb built with MSVC or with MinGW all share one layout and
the same mutex names.

C has the same restriction between two C builds. A lock file is not shared:

* between a musl and a glibc build,
* with a C build that has non-default lock options. Examples are
  `MDB_USE_SYSV_SEM` where it is not C 1.0's default, and a Linux build with
  `MDB_USE_POSIX_SEM`.

### Byte order

LMDB files are in the byte order of the host. C never swaps bytes, so a C
build on a big-endian machine writes big-endian data and lock files. Every
process that opens an environment must therefore run on a host of the same
byte order. To move data across, use `mdb_dump` on one host and `mdb_load` on
the other.

rlmdb follows the same rule:

* It reads and writes integers in host order.
* `mn_lo` and `mn_hi` of `MDB_node` swap places, as they do in C.
* The integer comparators (`mdb_cmp_int`, `mdb_cmp_long`, `mdb_cmp_cint`)
  compare as C's do on that host. An `MDB_INTEGERKEY` or `MDB_INTEGERDUP`
  database therefore holds native integers and sorts them by value, on either
  byte order.

A file of the other byte order is refused as C refuses it. Its magic does not
match, and the open returns `MDB_INVALID`.

Big-endian Linux is tested on s390x, see [Linux](#linux-glibc).

### macOS and Apple's other systems

The lock is a pair of POSIX named semaphores, `/MDBr…` and `/MDBw…`.

* **Lock file version 1:** the names are stored in the lock file. The reader
  slots start at offset 128.
* **Lock file version 2:** the file holds a 64-bit hash, `mtb_mutexid`. The
  names are derived from it, as C 1.0 does. There is no cache line for the
  writer lock, so the reader slots start at 64. `mti_format` is `0x28570002`.

Semaphores are not robust. A writer that dies holding the lock leaves it
taken. C has the same limitation.

**Tested:** the CI runs the platform suite on every pull request and the whole
suite nightly.

**iOS, tvOS, watchOS and visionOS** (64-bit) work as macOS does. C builds
every Apple system alike (`__APPLE__`), and so does rlmdb
(`target_vendor = "apple"`). They are untested:

* iOS compiles and passes the lints with stable Rust.
* The others are tier 3 targets. They compile and pass the lints with nightly
  `-Zbuild-std`.
* watchOS has no dynamic libraries, so `rlmdb-capi` builds only `librlmdb.a`
  there.
* 32-bit watchOS (`arm64_32`) is not supported.

### Linux (glibc)

The lock is a process-shared robust `pthread_mutex_t` in the lock file. Its
layout follows `size_of::<pthread_mutex_t>()`.

| | x86-64 | aarch64 | s390x |
|---|---|---|---|
| `pthread_mutex_t` | 40 bytes | 48 bytes | 40 bytes |
| Reader slots, version 1 | 128 | 192 | 128 |
| Mutexes, version 2 | 24 and 64 | 24 and 128 | |
| Reader slots, version 2 | 128 | 192 | |
| `mti_format`, version 2 | `0x2c2f6002` | `0x2cd82002` | |

**Tested:**

* **x86-64:** the CI runs the workspace suite, the interop matrix included, on
  every pull request (`.github/workflows/ci.yml`).
* **aarch64:** the CI runs the platform suite on every pull request and the
  whole suite nightly. `scripts/linux-test.sh` runs the tests in Docker.
* **s390x:** under QEMU user emulation, nightly in CI
  (`LINUX_TEST_TARGET=s390x-unknown-linux-gnu scripts/linux-test.sh`). The
  `rlmdb`, `rlmdb-capi` and `rlmdb-interop` suites run there. The C 0.9 and
  1.0 oracles and peers are built for s390x and run in the same emulated
  container.

One thing cannot be tested under QEMU: user mode has no robust futexes. A
writer mutex whose owner was killed is therefore never marked `EOWNERDEAD`,
for C as for Rust. The interop scenario `killed_writer` then checks what it
checks on macOS (`INTEROP_NO_ROBUST_MUTEX`).

### Android

The lock is a process-shared `pthread_mutex_t` in the lock file, as on Linux.
It is not robust:

* bionic has no robust mutexes.
* C builds without `MDB_USE_ROBUST` there. Line 297 of the 0.9 `mdb.c` tests
  the macro `ANDROID`, which Android's build systems define. 1.0 tests
  `__ANDROID__`.

So a writer that dies holding the mutex leaves it locked, as on macOS.

Other differences:

* `MDB_FDATASYNC` is `fsync`.
* The `getopt` of the tools parses as BSD's does, with GNU's wording
  (`rlmdb-tools/src/getopt.rs`).

**Tested** in a Termux container (`scripts/termux-test.sh`). That is bionic
and Termux's Rust and clang on a Linux kernel, not a device or an emulator.

* The workspace suite passes on arm64. That includes the interop matrix with C
  0.9.37 (built with `-DANDROID`) and 1.0.3, built by Termux's clang.
* The nightly CI runs the whole suite there on x86-64.
* The pull request CI compiles and lints for Android.

### The BSDs

On the BSDs every choice follows the C sources' own selection. That is in
`mdb.c` lines 86-170 of 0.9 and lines 123-240 of 1.0:

* FreeBSD 11+ takes the `MDB_USE_POSIX_MUTEX` + `MDB_USE_ROBUST` branch.
* Every other `BSD` takes `MDB_USE_POSIX_SEM` in 0.9 and `MDB_USE_SYSV_SEM` in
  1.0.
* `MDB_FDATASYNC` is `fsync` there. FreeBSD 11.1+ keeps `fdatasync`.
* OpenBSD alone defines `MDB_Invalidate`.

C uses `MAP_NOSYNC` with `MDB_NOSYNC` where it exists (FreeBSD, DragonFly).
rlmdb does not use it. Without `MDB_WRITEMAP` its map is read-only, so no page
is ever dirtied through it, and the flag would change nothing.

The layouts and `MDB_LOCK_FORMAT` values of the BSDs are computed from the C
declarations. OpenBSD's and FreeBSD's are also measured with `layout_dump`
there. `interop/tests/oracle10.rs` checks the lock mode: `sysv_sem` and
`MDB_LOCK_FORMAT` `0x2889a002` on OpenBSD, `posix_mutex` on FreeBSD. NetBSD's
and DragonFly's are not measured yet.

The CI's compile and lint check is the job "Check BSD, illumos, Solaris and
Android targets" in `ci.yml`. The weekly VMs are in `bsd.yml`.

#### FreeBSD

The lock is a process-shared robust `pthread_mutex_t` in the lock file, as on
Linux.

* The mutex is 8 bytes there. It is a pointer to a kernel object that is keyed
  by its address.
* Two rare races of C's remain, rows [81](KNOWN_C_BUGS.md#row-81) and
  [82](KNOWN_C_BUGS.md#row-82).
* The reader slots start at 128 in both lock-file versions.
* Version 2 has the mutexes at 24 and 64, and `mti_format` `0x2986c002`.
* Syncs use `fdatasync`. The descriptor for the meta page is opened with
  `O_DSYNC`.

**Tested:**

* By hand in a FreeBSD 15.1 arm64 VM, with 2 vCPUs and 2 GB. The workspace
  suite passes (`cargo test --workspace`). That includes the interop matrix
  with C 0.9.37 and 1.0.3, built by the base clang. `layout_dump` there
  confirms the lock-file layouts and `MDB_LOCK_FORMAT`.
* `bsd.yml` runs the workspace suite in a FreeBSD 15.1 x86-64 VM, weekly and
  on demand.
* The CI compiles and lints for FreeBSD.

#### OpenBSD

The lock depends on the lock-file version:

* **Version 1** (LMDB 0.9): POSIX named semaphores, as on macOS. The names are
  in the lock file, and the reader slots start at 128.
* **Version 2** (LMDB 1.0): a SysV semaphore set,
  `semget(ftok(lockfile, 'M'))`. Its id `mtb_semid` is at 20, `mtb_rlocked` at
  24 and `mt2_wlocked` at 64. The reader slots start at 128. `mti_format` is
  `0x2889a002` (`MDB_LOCK_TYPE` 8), on NetBSD and DragonFly too.

Other differences:

* `MDB_FDATASYNC` is `fsync`. The descriptor for the meta page is opened with
  `O_DSYNC`.
* OpenBSD has no unified buffer cache. After every write to the data file,
  rlmdb invalidates the map with `msync(MS_INVALIDATE)`.
* Copies are written without `O_DIRECT`.
* Processes with and without `MDB_WRITEMAP` must not share an environment
  there. See [`MDB_WRITEMAP`](#mdb_writemap).

**Tested:**

* By hand in an OpenBSD 7.9 arm64 VM, with 2 vCPUs and 2 GB. The workspace
  suite passes (`cargo test --workspace`). That includes the interop matrix
  with C 0.9.37 and 1.0, built by the base clang. `layout_dump` there confirms
  the lock-file layouts and `MDB_LOCK_FORMAT`.
* `bsd.yml` runs the workspace suite in an OpenBSD 7.9 x86-64 VM, weekly and
  on demand.
* OpenBSD is not in the CI's compile and lint check. It is a tier 3 target,
  which compiles and lints with nightly `-Zbuild-std`.

What is special in the tests:

* Maps and descriptor I/O go out of step on OpenBSD. Some tests write or read
  an environment's files behind an open environment. They flush and invalidate
  through `rlmdb::flush_file_maps` and `rlmdb::invalidate_file`, which are
  hidden test hooks. One lock-file test cannot:
  `robust_lockfile_header_checked`.
* C 1.0's `mtest_remap` (`MDB_REMAP_CHUNKS`) fails its own assertions there.
  It is left out of the oracle tests.

#### NetBSD and DragonFly

Both work as OpenBSD does, with these differences:

* **NetBSD:** the semaphore names have 14 characters (C's
  `MDB_SHORT_SEMNAMES`). There is no invalidation.
* **DragonFly:** there is no invalidation. The descriptor for the meta page is
  opened with `O_SYNC`, because there is no `O_DSYNC`.

Neither is tested:

* NetBSD compiles and lints in CI.
* DragonFly is a tier 3 target. It compiles and lints with nightly
  `-Zbuild-std`, not in CI.

### illumos and Solaris

illumos covers OmniOS, OpenIndiana and SmartOS. The lock is a process-shared
robust `pthread_mutex_t` in the lock file, as on Linux.

* The mutex is 24 bytes.
* `pthread_t` is an `unsigned int`, so the `mr_tid` of a reader slot is
  4 bytes at offset 12.
* Syncs use `fdatasync`. The descriptor for the meta page is opened with
  `O_DSYNC`.

The tools follow the system's conventions:

* They follow its `getopt`, where `--foo` is one unknown option.
* They follow its `printf`, where `%p` is hex without `0x`.
* `rlmdb_dump` exits with 1 on a closed pipe, where C dies of `SIGPIPE`
  ([row 77](KNOWN_C_BUGS.md#row-77)).

**Tested** in an OmniOS r151060 VM (`bsd.yml`, weekly and on demand):

* The workspace suite passes. That includes the interop matrix with C 0.9.37
  and 1.0.3, built by GCC.
* `layout_dump` there confirms the lock-file layouts and `MDB_LOCK_FORMAT`.
* The CI compiles and lints for illumos.

**Solaris 11.4** works as illumos does. Copies are written without `O_DIRECT`,
as C has none there either. Solaris is untested. It compiles and lints in CI.

### Windows

The locks are two named mutexes, `Global\MDBr…` and `Global\MDBw…`. MSVC and
MinGW-w64 lay C's structures out alike.

* **Lock file version 1:** the names are stored in the lock file. The reader
  slots start at 128. `mti_format` is `0x1`, because `MDB_PIDLOCK` is 0.
* **Lock file version 2:** the file stores the hash of the names. The reader
  slots start at 64. `mti_format` is `0x08138002`.
* Byte 0 of the lock file is locked with `LockFileEx`.
* Readers take no pid locks. `mdb_reader_check` asks whether the process
  exists, as C does there. [Row 42](KNOWN_C_BUGS.md#row-42) has the one
  difference.

The size of the data file follows the C release of the format:

* **A 0.9 file** opened for writing is extended to the map size. C 0.9 maps
  only what the file holds, so it sets the file to the map size first, and so
  does rlmdb.
* **A 1.0 file** grows with the writes. That is C 1.0's reserved section. A
  writer commits the pages it adds in its view, as C 1.0 does. This is what
  makes them visible to the other processes.
* rlmdb never shrinks a 0.9 file when the map size shrinks. C 0.9 tries. It
  fails with `ERROR_USER_MAPPED_FILE` while another process maps more, for C
  and Rust peers alike. Otherwise it cuts the file, also pages that another
  process committed past its size meanwhile. rlmdb reads the size again and
  extends the file while it holds the writer mutex
  ([row 57](KNOWN_C_BUGS.md#row-57)).
* A read-only 1.0 environment maps the file as it is. It maps it again when a
  snapshot needs more. A read-only environment of C 1.0 faults instead
  (`KNOWN_C_BUGS.md`, section [LMDB 1.0](KNOWN_C_BUGS.md#lmdb-10)).

**Tested with MSVC** (`x86_64-pc-windows-msvc`) in CI
(`.github/workflows/windows.yml`, MSVC job). The platform suite runs on every
pull request, the whole suite nightly. That covers:

* the interop matrix with C 0.9.37 and 1.0, built by `cl`,
* the C programs against `rlmdb.dll` and against the C reference DLL. That DLL
  is built through a module-definition file, because `lmdb.h` has no export
  macro.

`rlmdb-tools` follows the `atoi` of this C runtime, which saturates. The suite
has not run on a local MSVC machine yet.

**Tested with MinGW-w64** (`x86_64-pc-windows-gnu`) by hand on Windows 10,
with Rust stable and the MinGW-w64 gcc of MSYS2:

* The workspace suite passes as on macOS (`cargo test --workspace`, through
  `scripts/windows-test.sh`). That includes the interop matrix with C 0.9.37
  and 1.0, built by gcc.
* The upstream `mtest*.c` and tools and the test programs of `rlmdb-capi`
  agree with C. They are linked against `rlmdb.dll` and `librlmdb.a`, and
  against the stubs.

The GNU job of `windows.yml` runs clippy and rustdoc, builds the three C
libraries and runs the tests of `rlmdb-capi`.

## The files

### The data file

rlmdb reads and writes format 1 (`MDB_DATA_VERSION`, `mm_magic 0xBEEFC0DE`):
the 64-bit layout, in host byte order.

* Every structure is read and written with C's exact layout. That covers the
  page header, nodes, `P_LEAF2` and `P_SUBP` pages, overflow runs, `MDB_db`
  and `MDB_meta`.
* Either implementation opens what the other created, and continues writing
  it.

### Page size

The page size is chosen when an environment is created, and recorded in the
file, as in C. It is the OS page size, capped at 32 KiB (`MAX_PAGESIZE`):
4 KiB on Linux and Windows, 16 KiB on Apple Silicon macOS. An existing
environment is always opened with the page size recorded in it.

### Maximum key size

The maximum key size is 511 bytes (`mdb_env_get_maxkeysize`), also for
`MDB_DUPSORT` data items. The item size that moves a value to overflow pages
is computed as C does.

### The lock file, version 1

This is `MDB_LOCK_VERSION` 1, stored as `0x10001` with `MDB_PIDLOCK`. It has
C's layout for the platform: a header with the reader and writer locks, then
reader slots of 64 bytes each.

* A Rust process can be the first opener. It then creates and initialises the
  lock file and the mutexes or semaphores.
* A Rust process can also be a later opener.
* C can be on the other side either way.
* Reader liveness uses the same `fcntl` byte locks at the process id.

The values of each platform are in [Platforms](#platforms). Windows has no pid
locks.

### The lock file, version 2

This is LMDB 1.0's `MDB_LOCK_VERSION 2`, the lock file of LMDB 1.0 data files.
The lock-file version follows the data format.

* The header is `magic, format, txnid, numreaders`, then the reader lock.
* `mti_format` is `2 + (MDB_lock_desc << 12)`. It is a constant per platform,
  computed with C's formula. The values are in [Platforms](#platforms).
* rlmdb creates it and attaches to it as C 1.0 does.

### Lock files of the other version

A lock file of the other version is refused with `MDB_VERSION_MISMATCH` while
another process holds it. An exclusive opener re-initialises it in its own
version. C and Rust do the same.

### What a Rust writer leaves behind

A Rust writer leaves what a C writer would leave for the same operations:

* the same tree shape and page counts. `md_branch_pages` and `md_leaf_pages`
  count sub-DB pages, as in C.
* the same free list, page by page,
* the same spill decisions.

Where C 0.9.37 would leave a corrupt tree or leak pages, Rust writes the
correct result instead. C reads it normally. These are rows
[11](KNOWN_C_BUGS.md#row-11), [14](KNOWN_C_BUGS.md#row-14),
[15](KNOWN_C_BUGS.md#row-15), [19](KNOWN_C_BUGS.md#row-19),
[38](KNOWN_C_BUGS.md#row-38) and [56](KNOWN_C_BUGS.md#row-56).

Where a C bug decides shared state, the bug is ported, so both sides agree:

* the sort order of misused integer keys ([row 7](KNOWN_C_BUGS.md#row-7)),
* the pages leaked by `mdb_drop` on the main DB
  ([row 21](KNOWN_C_BUGS.md#row-21)),
* the dirty room of a child transaction ([row 22](KNOWN_C_BUGS.md#row-22)).

### Copies

Compacting copies are byte-identical to `mdb_copy -c`, and plain copies to
`mdb_copy`, with one exception.

A plain copy never writes a meta page newer than the snapshot it pins. The
source's other meta page may name a newer transaction. The copy then gets the
snapshot's meta there, the part that a commit writes. Both pages describe the
snapshot. `mdb_copy` copies the page as it is, and the newest meta page of its
copy then names pages that the copy lacks.

A sound environment has no such page while the copy holds the writer lock. One
of these must have happened:

* A commit's meta page reached the file while its write or sync failed. C on
  macOS keeps the page after a failed `F_FULLFSYNC`
  ([row 41](KNOWN_C_BUGS.md#row-41)). C and rlmdb keep it when writing the old
  txnid back fails too.
* Without a lock file, a writer of another process raced the copy.

So the bytes differ from `mdb_copy`'s only for files that no C writer leaves
without such a failure, or an unserialised writer, in between.

### The map address

A new Rust environment records map address 0 (`mm_address`), because
`MDB_FIXEDMAP` is ignored. To C, 0 means "map anywhere"
([row 9](KNOWN_C_BUGS.md#row-9)). The `MDB_FIXEDMAP` bit itself is stored in
the meta flags as C stores it.

## Mixed C and Rust processes

### Readers and writers

Any number of C and Rust processes may use one environment at the same time.

* Readers of both see consistent snapshots.
* Writers of both are serialised by the shared writer lock. A write
  transaction of either waits for the other's.
* MVCC holds across the implementations. A snapshot that a reader of either
  pins is never overwritten by a writer of either.

Two bugs of C readers are not ported:

* A C reader that races a commit in `mdb_txn_renew0` can see a snapshot newer
  than the txnid it pins. Its next snapshot is then older
  ([row 31](KNOWN_C_BUGS.md#row-31)). Readers on rlmdb re-check the meta page
  and never go back.
* A read transaction of a C read-only handle can read the first commit of an
  environment while it is in flight, or after it failed
  ([row 45](KNOWN_C_BUGS.md#row-45)). Readers on rlmdb pin the published
  snapshot.

### A writer that dies

What happens when a process dies holding the writer lock depends on the lock:

* **Linux:** the robust mutex lets the next writer, C or Rust, recover, as
  between C processes. FreeBSD recovers like Linux.
* **macOS:** semaphores are not robust. C has the same limitation.
* **OpenBSD, NetBSD and DragonFly, 0.9 lock file:** the named semaphores are
  not robust either. A crashed writer leaves the lock taken until an exclusive
  opener re-creates the semaphores, as in C.
* **OpenBSD, NetBSD and DragonFly, 1.0 lock file:** the SysV semaphores are
  robust. `SEM_UNDO` frees the semaphore. The flag that the dead holder left
  set makes the next holder recover, as in C 1.0's `mdb_sem_wait`. The
  `killed_writer` scenario checks both lock files on OpenBSD.

Android is in [Android](#android). The user's view of each lock is in
[`docs/locking/platforms.md`](docs/locking/platforms.md).

### SysV semaphore sets left behind

This applies to 1.0 environments on OpenBSD, NetBSD and DragonFly.

The exclusive opener looks for a SysV set at the `ftok` key of the lock file.
It finds the set that the last user left behind, if that user died with the
environment open. But it may also find another program's set whose key
collides.

* C 1.0 takes over any set of two or more semaphores that the set's mode lets
  it use ([row 46](KNOWN_C_BUGS.md#row-46)).
* rlmdb takes over a set of two semaphores in two cases. Either the stale lock
  file names it in `mtb_semid`, as the set of a crashed user of any account.
  Or its own account owns the set. As root, it takes over any set of two.
* rlmdb refuses any other set with `EEXIST`.

A set that a C 1.0 exclusive opener has taken over is named in the lock file
afterwards, and rlmdb then takes it too. So the refusal protects another
program's set only until a C process opens the environment first.

Attaching to a set while another process has the environment open makes C's
`IPC_STAT`/`IPC_SET` check, on both sides. Only the set's owner, its creator
and root pass it.

This was checked by hand on OpenBSD with two accounts, with C 1.0 and rlmdb.

### Dead readers

The reader slots of dead processes stay until something clears them, as in C.
That is `mdb_reader_check` of C or Rust, `mdb_stat -rr` of either, or an
exclusive re-open.

### Map growth

A writer of either side may grow the data file beyond another process's map.
That process then gets `MDB_MAP_RESIZED` at its next transaction begin. It
adopts the new size with `mdb_env_set_mapsize(env, 0)`
(`Environment::set_map_size`), as in C.

### Comparators

Custom comparators are callbacks of one process, in both implementations.
Every process must install the same order (`mdb_set_compare`).

### One library per environment in a process

Opening the same environment in one process through both the C library and the
Rust library is not supported. POSIX record locks belong to the process, so
closing either handle would drop the other's locks.

Within the Rust library, a second open of the same environment fails with
`EBUSY`:

* also under another name, such as a symlink, hard links of its files or a
  bind mount,
* before it touches the lock file.

`MDB_NOLOCK` is the exception. There the handles share one reader table and
one writer lock in the process.

### `MDB_NOLOCK`

`MDB_NOLOCK` environments have no lock file and no locking between processes,
in either implementation. Keeping other processes away while one writes is the
application's job, as in C.

Within one process rlmdb does more than C:

* It serialises write transactions with its in-process writer lock.
* It tracks read transactions in an in-memory reader table. A writer never
  reuses a page that a live read transaction of the process reads. C tracks no
  readers then, and does reuse them ([row 35](KNOWN_C_BUGS.md#row-35)).

Any number of `MDB_NOLOCK` handles may open one environment in a process, as
in C. Each `Environment` or `MDB_env` has its own map. They share one reader
table and writer lock per data file, which is identified by device and inode.
So the writers of all of them are serialised and keep the pages of the readers
of all of them. [Several handles and
`dlopen`](rlmdb-capi/DETAILS.md#several-handles-and-dlopen) describes this for
C programs that load the library with `dlopen`.

A handle with a lock file and an `MDB_NOLOCK` handle of one file refuse each
other with `EBUSY`.

Through the C API, `mdb_env_info`, `mdb_reader_list` and `mdb_reader_check`
report what C reports without a lock table: `me_numreaders` 0,
`(no reader locks)`, and nothing cleared. `Environment::in_memory_readers`
gives Rust callers the in-memory count.

The guide for users is [`docs/locking/nolock.md`](docs/locking/nolock.md).

## Flags

### Environment flags

These are the flags of `mdb_env_open` and `EnvironmentFlags`:

* **Honoured, as in C:** `MDB_NOSUBDIR`, `MDB_RDONLY`, `MDB_NOSYNC`,
  `MDB_NOMETASYNC`, `MDB_NORDAHEAD`.
* **`MDB_WRITEMAP`:** honoured, as in C. See [`MDB_WRITEMAP`](#mdb_writemap).
* **`MDB_MAPASYNC`:** honoured, as in C. With `MDB_WRITEMAP`, commits and
  `mdb_env_sync` without `force` flush the map with `MS_ASYNC`. Without
  `MDB_WRITEMAP` it has no effect.
* **`MDB_NOLOCK`:** no lock file and no locking between processes, as in C.
  Read transactions of the process are tracked in memory. See
  [`MDB_NOLOCK`](#mdb_nolock) and [row 35](KNOWN_C_BUGS.md#row-35).
* **`MDB_NOTLS`:** accepted, and always in effect. See [`MDB_NOTLS`: a
  superset](#mdb_notls-a-superset).
* **`MDB_FIXEDMAP`:** accepted and ignored. The bit is recorded in a new file,
  and the address is 0.
* **`MDB_NOMEMINIT`:** accepted and ignored. Buffers are always zeroed.
* **`MDB_PREVSNAPSHOT`** (1.0): honoured as in C 1.0, for environments of both
  formats. See [`MDB_PREVSNAPSHOT`](#mdb_prevsnapshot).
* **`MDB_ENCRYPT`, `MDB_REMAP_CHUNKS`** (1.0): `EINVAL`, as 0.9 returns for
  flags it does not know. This holds for LMDB 1.0 environments too, because
  rlmdb does not implement them. `mdb_env_set_flags` refuses `MDB_ENCRYPT`
  too.

`mdb_env_set_flags` changes the same flags as C: `MDB_NOSYNC`,
`MDB_NOMETASYNC`, `MDB_MAPASYNC` and `MDB_NOMEMINIT`.

The environment flags are choices of one process. The files do not depend on
them, except on `MDB_NOSUBDIR`, which names the files. So a C peer cannot tell
which flags a Rust process uses.

`MDB_PREVSNAPSHOT` is visible in one way. A C peer sees what a C 1.0 process
with the flag does to the lock file and the data file. It waits for the first
commit, which discards the latest one. This holds for 0.9 files too.

### `MDB_WRITEMAP`

The flag is honoured, as in C:

* The data file is mapped for writing.
* The dirty pages of a write transaction are pages of the map.
* The meta page is written through the map.
* Both are synced with `msync`.
* The data file is extended to the map size, as C's `ftruncate` does. It is
  never shortened ([row 57](KNOWN_C_BUGS.md#row-57)). A 1.0 file on Windows
  grows with the writes instead (see [Windows](#windows)).

The pages written are C's with the flag. An LMDB 1.0 environment never spills.
A 0.9 environment spills the pages that became dirty last.

What the flag changes through the API is C's:

* Nested transactions are refused with `MDB_BAD_TXN` (`MdbError::BadTxn`).
  That is C 0.9's code. C 1.0 returns `EINVAL` and allows read-only children,
  which rlmdb does not have.
* `mdb_env_set_flags` cannot change it (`EINVAL`).
* A read-only open drops it silently. `mdb_env_get_flags` does not report it
  then.

`MDB_WRITEMAP` is the one flag that changes how a process writes. `lmdb.h`
says not to mix processes with and without it on one environment. An rlmdb
process with the flag writes through its map, as a C process with it does. One
without it writes with `pwrite`, as C does.

* On Linux, macOS, FreeBSD, NetBSD, DragonFly and Windows, a file's maps and
  its descriptors share one page cache. Every process sees a page as soon as
  another has written it, whichever way. So mixing works there all the same.
* OpenBSD keeps the mapped pages apart from what `pwrite` and `pread` see. C
  invalidates its map after each write (`MDB_Invalidate`).
  [Row 52](KNOWN_C_BUGS.md#row-52) shows the effect on the meta page. There
  the rule of `lmdb.h` holds for rlmdb processes as for C ones.

The guide for users is [`docs/write-map.md`](docs/write-map.md).

### `MDB_PREVSNAPSHOT`

The flag is honoured as in C 1.0, for environments of both formats:

* The handle uses the older meta page until the first commit that writes.
* A writer with the flag must be alone (`MDB_ENV_BUSY`). It keeps the
  exclusive lock on the lock file until that commit.
* A read-only handle that got the exclusive lock keeps it until it is closed.

These behaviours of C 1.0 are not ported:

* Its first commit publishes the older txnid
  ([row 67](KNOWN_C_BUGS.md#row-67)).
* A read-only handle next to other processes publishes it in their lock file
  ([row 68](KNOWN_C_BUGS.md#row-68)).
* A plain copy names the latest commit ([row 69](KNOWN_C_BUGS.md#row-69)).
* A handle that closes holding the exclusive lock leaves the older txnid to
  the processes that waited ([row 70](KNOWN_C_BUGS.md#row-70)).

With two-phase commit:

* The commit of a prepared transaction ends the flag, as a plain commit does.
* `mdb_env_rollback` while the flag lasts is C's. It rolls back the newest
  commit, whose txnid is the reported txnid plus one. It then ends the flag. C
  keeps the flag and reports the page that the rollback wrote
  ([row 71](KNOWN_C_BUGS.md#row-71)).

A `NO_LOCK` handle with the flag has the data file to itself in the process
until its first commit ([row 35](KNOWN_C_BUGS.md#row-35)).

### Database and write flags

The database flags are `MDB_REVERSEKEY`, `MDB_DUPSORT`, `MDB_INTEGERKEY`,
`MDB_DUPFIXED`, `MDB_INTEGERDUP`, `MDB_REVERSEDUP` and `MDB_CREATE`. The write
flags are `MDB_NOOVERWRITE`, `MDB_NODUPDATA`, `MDB_CURRENT`, `MDB_RESERVE`,
`MDB_APPEND`, `MDB_APPENDDUP` and `MDB_MULTIPLE`.

All of them are honoured with C's semantics and stored as C stores them. There
are three refusals, where C would corrupt data:

* `MDB_RESERVE` on `MDB_DUPSORT` is `EINVAL`
  ([row 16](KNOWN_C_BUGS.md#row-16)).
* `MDB_DUPFIXED` items of another size are `MDB_BAD_VALSIZE`
  ([row 12](KNOWN_C_BUGS.md#row-12)).
* Writes to a database with `MDB_DUPFIXED` but not `MDB_DUPSORT` are
  `MDB_INCOMPATIBLE` ([row 17](KNOWN_C_BUGS.md#row-17)).

### `MDB_NOTLS`: a superset

C without `MDB_NOTLS` ties a read transaction to its thread. A thread has one
at a time, and its reader slot is in thread-local storage.

The Rust library always behaves like `MDB_NOTLS`:

* A reader slot belongs to a transaction.
* A thread may hold any number of read transactions.
* A read transaction may move between threads (`RoTxn: Send`).

The lock file does not record the choice, and slots are used the same way. So
C peers in either mode are unaffected.

Every program that is correct against C is correct against the Rust library.
The reverse is not true for programs that rely on this.

## API-level deviations

Everything here is visible only to the program that calls the library. None of
it changes the files, or what another process concludes about them.

**C bugs that are not ported** are in [`KNOWN_C_BUGS.md`](KNOWN_C_BUGS.md).
Those visible through the API:

* Cursor operations on a cursor left past the end of a page return
  `MDB_NOTFOUND` or move sensibly, instead of reading free page space (rows
  [4-6](KNOWN_C_BUGS.md#row-4), [8](KNOWN_C_BUGS.md#row-8),
  [13](KNOWN_C_BUGS.md#row-13) and [18](KNOWN_C_BUGS.md#row-18)).
* Other cursors' duplicate counts are correct
  ([row 14](KNOWN_C_BUGS.md#row-14)).
* Malformed input gives errors, never a crash or a read outside a slice
  ([row 3](KNOWN_C_BUGS.md#row-3)).
* `rlmdb_load` keeps the first database's flags
  ([row 1](KNOWN_C_BUGS.md#row-1)). It handles `-a`, `format=print` and odd
  lines correctly (rows [23-26](KNOWN_C_BUGS.md#row-23)).
* `rlmdb_stat -r` exits with 0 ([row 2](KNOWN_C_BUGS.md#row-2)).

**The C API** differs from C only where that does not change the files. Every
difference is listed in
[`rlmdb-capi/DETAILS.md`](rlmdb-capi/DETAILS.md#differences-from-c-lmdb-0937).
That includes the version that `mdb_version()` reports in each library and the
headers.

**The version** that the tools print for `-V` is the string of the 0.9 stub,
see [`rlmdb-tools/README.md`](rlmdb-tools/README.md).

## The LMDB 1.0 data file

rlmdb also reads and writes the data file of C LMDB 1.0
(`MDB_DATA_VERSION 3`). The reference is upstream `mdb.RE/1.0` at d4dc8e2,
vendored in `tests/lmdb-c/1.0`. That is LMDB 1.0.3: 1.0.2 plus ITS#10642 and
ITS#10643. How the format differs from 0.9 is in `DESIGN.md`, section "The
LMDB 1.0 data file".

### Format selection

An existing data file is opened in its format. The magic and version of the
first meta page decide (`rlmdb::sniff_format`).

* Asking for the other format is `MDB_VERSION_MISMATCH`.
* A version 2 file, from prerelease builds of lmdb-js, is
  `MDB_VERSION_MISMATCH` too.
* A header of neither format is `MDB_INVALID`.

All of this is decided before the lock file is touched.

A new environment is LMDB 0.9 unless 1.0 is requested. The first of these that
is set decides:

1. the request for the environment: `EnvironmentBuilder::format`,
   `rlmdb_env_set_format`, `rlmdb_load -F`,
2. the process default: `rlmdb::set_default_format`,
   `rlmdb_set_default_format`,
3. the environment variable `RLMDB_DEFAULT_FORMAT=1.0`. The C API and the
   tools read it. The Rust API reads it only on request, see [Environment
   variables](#environment-variables).

None of these defaults applies to an existing file.

**The variable is experimental.** It may be removed or restricted in a later
release, because a stray variable silently creates files that C 0.9 cannot
open. A value other than `0.9` or `1.0` is ignored.

### Page sizes

New 1.0 environments have pages of 256 B to 64 KiB
(`EnvironmentBuilder::page_size`, C 1.0's `mdb_env_set_pagesize`). The default
is the OS page size.

The maximum key size and the overflow threshold follow the page size, as in C
1.0. The maximum key size is 442 bytes on 1 KiB pages, 1978 on 4 KiB, 8122 on
16 KiB and 32698 on 64 KiB.

### What a Rust writer leaves behind

In a 1.0 environment a Rust writer leaves what C 1.0 leaves for the same
operations, page by page:

* the tree shape and the split points,
* the free list and the spill decisions,
* sub-pages and `MDB_ovpage` references,
* the `mp_txnid` of every page. That is `mdb_page_flush`'s stamp, which C 1.0
  writers rely on.

Copies are byte-identical to `mdb_copy10` and `mdb_copy10 -c`. The exception
is a meta page newer than the snapshot, as in 0.9 files (see
[Copies](#copies)). A load is page for page `mdb_load10`'s.

### Refused 1.0 features

Encrypted environments (`MDB_ENV_ENCRYPTION`) and page checksums
(`MDB_BAD_CHECKSUM`) are refused, with C 1.0's codes.

### Lock file

A 1.0 environment uses the version 2 lock file, see [The lock file, version
2](#the-lock-file-version-2). So C 1.0 and rlmdb processes share an open
environment:

* Readers pin pages against the other side's writer.
* Both see each other's readers and the writer lock.

### The C API

`rlmdb-capi` opens 1.0 environments through the `mdb_*` functions.

* Its `lmdb.h` is LMDB 1.0's. It declares 1.0's constants and 1.0's functions.
* `rlmdb.h` declares the format functions.
* A program written for 0.9 includes 0.9's `lmdb.h` and `rlmdb.h`. It has all
  functions but the 13 that 1.0 adds.

With 1.0 environments the C API supports:

* keys and `MDB_DUPSORT` items up to the environment's
  `mdb_env_get_maxkeysize`,
* 1.0's page sizes (`mdb_env_set_pagesize`),
* `mdb_txn_flags` and `mdb_cursor_is_db`,
* `mdb_strerror` of 1.0's codes,
* two-phase commit (`mdb_txn_prepare`, `mdb_env_rollback`), in both formats.
  The differences are rows [61](KNOWN_C_BUGS.md#row-61) to
  [64](KNOWN_C_BUGS.md#row-64).
* incremental backups (`mdb_env_incr_dumpfd`, `mdb_env_incr_dump`,
  `mdb_env_incr_loadfd`), in 1.0 environments only. The differences are rows
  [65](KNOWN_C_BUGS.md#row-65), [66](KNOWN_C_BUGS.md#row-66) and
  [72](KNOWN_C_BUGS.md#row-72) to [74](KNOWN_C_BUGS.md#row-74).

C 1.0 and rlmdb load each other's incremental dumps into copies, with the same
result: the source's file. rlmdb's dumps are C 1.0's bytes, except where C's
dump takes stale free pages for pages (`interop/tests/incr10.rs`).

What a program sees of these differences is in `rlmdb-capi/DETAILS.md`,
sections [Two-phase commit and
rollback](rlmdb-capi/DETAILS.md#two-phase-commit-and-rollback) and
[Incremental backups](rlmdb-capi/DETAILS.md#incremental-backups).

Every C library exports all 13 functions that LMDB 1.0's `lmdb.h` adds. That
is `librlmdb` and the two stubs. rlmdb implements no encryption and no
checksums. `mdb_env_set_encrypt` and `mdb_env_set_checksum` make C 1.0's
argument checks and return `ENOTSUP`. Crypto modules are not supported.

The LMDB 1.0 stub creates 1.0 environments unless asked otherwise. So a
program built for C 1.0 gets what C 1.0 would give it.

* What a C program writes through the stub is what C 1.0 writes, and C 1.0
  reads it.
* What C 1.0 writes, the stub reads.

Two behaviours to note:

* Return codes stay 0.9's where 1.0 changed them. An example is `EACCES` for
  writes in a read-only transaction.
* `mdb_drop` of the main DB does what C 1.0's does. It frees the named
  databases, or returns `MDB_DBIS_BUSY` while one of them is open. See
  `KNOWN_C_BUGS.md`, section [LMDB 1.0](KNOWN_C_BUGS.md#lmdb-10).

### The tools

`rlmdb-tools` open existing 1.0 files in their format. They print what C 1.0's
tools print for them:

* `rlmdb_stat` prints the page size of each database.
* `-a` finds the named databases, with the NUL that ends their names.

`rlmdb_load -F 1.0` loads what `mdb_load10` loads, page for page. It honours
`db_pagesize=`.

One thing is not reproduced. C 1.0 reports the process's map address where the
file records none (`mdb_stat -e`, `mapaddr=` in dumps).

## What verifies it

All of these tests run on macOS and, through `scripts/linux-test.sh`, on
Linux. `scripts/check-all.sh` runs both. In each, a C library or tool built at
test time is the oracle: from `tests/lmdb-c/0.9` for LMDB 0.9, from
`tests/lmdb-c/1.0` for LMDB 1.0.

`interop` below is the crate of the interop test bed. Its matrix has three
peers per format: C, Rust, and C on the Rust library. It runs every scenario
for every (writer, reader) pair of a format. `interop/README.md` describes it
and lists its test files.

Each test file and test function says in its documentation comment what it
does. The lists below say what each proves.

### Layouts

* `interop/tests/layout.rs`: every on-disk and lock-file structure is laid out
  as C's `layout_dump` reports it.
* The unit tests in `rlmdb/src/format/`: the Rust constants of the layouts.
* The `rlmdb::format::meta` unit test `sniff`: a file of the other byte order
  is refused with `MDB_INVALID`.

### Reading and writing files

* `rlmdb/tests/c_databases.rs`: Rust reads files that C wrote exactly. Cursor
  walks, `get`, and all `SET*` and duplicate operations agree with `mdb_dump`
  and `mdb_stat`, on the output of `mtest*` and `mdb_load`.
* `rlmdb/tests/handbuilt.rs`: C and Rust read a data file built byte by byte
  alike.
* The interop scenarios where C writes: Rust reads what C writes.
* `rlmdb/tests/rust_writes.rs`, `rlmdb/tests/write_interop.rs` and the interop
  scenarios where Rust writes: C reads what Rust writes.
* The page audit of the C peer (`check-freelist`) after every interop scenario
  and C API test: no page is lost or shared.
* `rlmdb/tests/write_differential.rs`: Rust writes C's trees, cursor positions
  and free list. The same scripts run in C and Rust, and every cursor is
  compared after every step. The full-size spill comparison is ignored by
  default.
* `rlmdb-capi/tests/mtest.rs`: the upstream `mtest*` programs give the same
  `mdb_stat -ff` free list and the same dumps against both libraries.
* `rlmdb/tests/nested_txn.rs`: nested transactions written by one side are
  checked by the other. Also `interop` `nested_txns` and
  `reader_loop_during_nested`, and `rlmdb-capi/tests/c/capi_write.c`.

### Copies

* `rlmdb/tests/env_copy.rs`, `rlmdb-tools/tests/copy_drop.rs` and `interop`
  `copy_dump_equal`: copies are byte-identical to `mdb_copy [-c]`.
* `rlmdb/tests/env_copy.rs`
  `plain_copy_never_emits_a_meta_newer_than_its_snapshot`: a plain copy of a
  file with a meta page newer than its snapshot gets the snapshot's meta
  there. The copy is readable, where `mdb_copy`'s is not.
* `rlmdb/tests/robust_io_errors.rs` `robust_failed_meta_sync_is_fatal`, and on
  macOS `robust_failed_full_fsync_is_fatal`: a failed sync after the meta page
  write is fatal, and writes the old txnid back. A copy taken before the
  re-open, by another process or a `NO_LOCK` handle, shows the last good
  snapshot. This holds in both formats.

The feature `split-freelist` makes one exception. When the sync of the second
meta page of a commit that split the pages it freed fails, the commit stands
(`docs/split-freelist-details.md` section 5.4).

### Processes sharing an environment

* `interop`: C and Rust processes share one environment. All nine (writer,
  reader) pairs of each format run every scenario. Concurrent writer loops of
  both sides run with reader loops of all three peers. `three_peers` runs all
  three at once.
* `rlmdb/tests/c_concurrency.rs`, `rlmdb-capi/tests/concurrency.rs` and
  `rlmdb-capi/tests/cross_process.rs`: concurrent C and Rust processes,
  through the Rust API and through the C API.
* `interop` `mvcc_hold_reader` and `rlmdb-capi/tests/concurrency.rs`: MVCC
  holds across the implementations. Snapshots stay byte-identical while the
  other side commits. Map growth gives `MDB_MAP_RESIZED`.
* `rlmdb/tests/robust_io_errors.rs`
  `robust_read_only_reader_skips_unpublished_first_commit`: a read transaction
  of a read-only handle pins the snapshot that `mti_txnid` names, also while
  it is 0. It never reads the first commit of an environment while that commit
  is in flight or after it failed, where C's read-only handles take the newest
  meta page ([row 45](KNOWN_C_BUGS.md#row-45)). C 0.9's `mdb_dump` is the
  oracle. This holds in both formats.

### The lock file

* `interop` `reader_creates_lock_file` and `rlmdb/tests/c_concurrency.rs`
  (`rust_creates_environment_c_uses_it`,
  `c_creates_environment_rust_attaches`,
  `exclusive_opener_resizes_small_lock_file`): either side creates the lock
  file, and the other uses it.
* `interop` `readers_list`, `stale_reader_cleared_by_reader` and
  `stale_reader_cleared_by_mdb_stat`, and `rlmdb-tools/tests/readers.rs`: the
  reader table, stale readers and `mdb_reader_check`.
* `interop/tests/lockfile10.rs` `lock_file_lines_match_c`: every offset, size
  and `MDB_LOCK_FORMAT` of version 2 equals C 1.0's. It compares `layout_dump`
  and `layout_dump10` with `LOCK_V09` and `LOCK_V10`.
* The unit tests in `rlmdb/src/format/lockfile.rs`: the measured values of
  `mti_format`, and the `MDB_lock_desc` formula for all three platforms.
* The unit tests in `rlmdb/src/os/shared_lock.rs`: the macOS semaphore names
  of version 2 (`mdb_pack85`).
* `interop/tests/lockfile10.rs` `rust_attaches_to_c10_lock_file` and
  `c10_attaches_to_rust_lock_file`: rlmdb and C 1.0 attach to each other's
  version 2 table. The `mtb_mutexid` that rlmdb reads equals C's hash. Readers
  are listed both ways, the writer lock is exclusive both ways, and a killed C
  reader is cleared by `reader_check`.
* `interop/tests/lockfile10.rs` `lock_versions_refuse_each_other` and
  `stale_lock_files_of_the_other_version_are_reinitialised`, and the `rlmdb`
  unit test `core::reader` `exclusive_opener_reinitialises_other_version`:
  lock files of the two versions refuse each other while held, and an
  exclusive opener re-initialises a stale one. rlmdb, C 0.9 and C 1.0 all
  return `MDB_VERSION_MISMATCH`. rlmdb also meets such a table when a data
  file of the other format replaced the one a live process uses, and leaves
  the table alone.

### Locks of the BSDs

* The unit tests `sysv::tests` in `rlmdb/src/os/shared_lock.rs`: the SysV
  semaphore set of 1.0 lock files. They are built on macOS too, which has the
  same SysV interface. They cover:
  * creating the set, attaching through the stored id with
    `IPC_STAT`/`IPC_SET`, taking and releasing it,
  * a holder that dies, reported to the next as `OwnerDied`,
  * removal by the last user,
  * which existing set at the key the exclusive opener takes over: one of two
    semaphores, named by the stale lock file or owned by its account
    ([row 46](KNOWN_C_BUGS.md#row-46)),
  * `ftok`, as libc computes it.
* `imp::tests::v09_name_length` in the same file: NetBSD's short semaphore
  names.
* `lock_format_v2_per_platform` in `rlmdb/src/format/lockfile.rs`: the layouts
  of each BSD. `freebsd_layout` and `bsd_semaphore_layout` run only on those
  systems.

### Opening an environment twice

* The `rlmdb` unit test
  `core::registry::tests::an_environment_under_another_name_is_refused_before_its_lock_file`,
  `rlmdb/tests/rust_env.rs`
  `second_open_under_another_name_leaves_the_first_alone`, and
  `rlmdb-capi/tests/capi_alias.rs`: a second open of an environment the
  process has open is refused with `EBUSY`. This holds under another name,
  before the lock file is set up again or a descriptor of it is closed. The
  open handle keeps its reader slot, `mti_txnid`, its record locks, the value
  its reader holds and the txnid of its next writer.

### Flags

* `interop` `notls_readers` and every scenario, with C peers in TLS mode next
  to Rust readers, and `rlmdb/tests/rust_env.rs`
  `transactions_move_between_threads`: `MDB_NOTLS` is a superset.
* `interop` `nosubdir` and `rlmdb/tests/core_api_c2.rs`: `MDB_NOSUBDIR`,
  read-only environments and `MDB_NOLOCK`.
* `MDB_WRITEMAP`:
  * `rlmdb/tests/write_differential.rs` `diff_write_map` and
    `interop/tests/write_differential10.rs` `diff10_write_map`: the same pages
    as C 0.9 and C 1.0 writing with the flag, in lock step, at every page size
    of 1.0.
  * `rlmdb/tests/write_map.rs`: the data file as long as the map and never
    shortened, snapshots kept while the writer writes through the map in the
    same process, a failed sync of the meta page, and C's limits.
  * `rlmdb-capi/tests/capi_writemap.rs`: the flag through the C API, against C
    0.9, C 1.0 and the three Rust builds.
  * `interop` `write_map_writers`: C and Rust processes write one environment
    with the flag.
* `MDB_NOLOCK` within a process:
  * The `rlmdb` unit tests `core::reader` `no_lock_*`: a long-lived reader
    keeps its pages, also against spilling, nested write transactions and
    readers on other threads. Reset, renew, abort and drop unregister a
    reader. Writers stay serialised.
  * `rlmdb/tests/rust_env.rs` `no_lock_environment`,
    `no_lock_writers_are_serialised` and
    `no_lock_readers_pin_the_snapshot_they_read`: the same through the public
    API. A reader that begins while commits happen pins the snapshot it reads,
    in both formats.
  * `rlmdb/tests/c_concurrency.rs`
    `no_lock_handle_sees_commits_of_another_process`: an open handle sees the
    commits that another process made while it had no transaction.
  * `rlmdb-capi/tests/capi_nolock.rs`: the C API shows C's page reuse with the
    C library and none with the Rust library. Both report the same reader
    information.
* Several `MDB_NOLOCK` handles of one environment in a process:
  * The `rlmdb` unit tests `core::registry::tests`, and `core::reader`
    `no_lock_handles_*` and `no_lock_closing_a_handle_*`: the shared state of
    the handles, from the first open to the last close.
  * `rlmdb/tests/rust_env.rs` `no_lock_handles_may_share_an_environment`,
    `no_lock_read_only_handles_on_threads` and
    `no_lock_handles_serialise_writers_and_keep_readers`: handles share an
    environment, writers of different handles are serialised, and a reader of
    one handle keeps its pages while another commits.
  * `rlmdb-capi/tests/capi_dlopen.rs` and `capi_nolock.rs`: threads that each
    `dlopen` the library and open the environment `MDB_RDONLY | MDB_NOLOCK`,
    against the C and the Rust library, and two read-write handles.

### The C API and the tools

* `rlmdb-capi/tests/c/capi_read.c` and `capi_write.c`: the C API returns C's
  codes and outputs. They run against both libraries, and their traces must be
  identical. `DIFFERS()` and `DEVIATION()` mark the documented deviations.
* `rlmdb-capi/tests/tools.rs`: the upstream `mdb_stat.c` and `mdb_dump.c`,
  linked against both libraries, print the same.
* `rlmdb-tools/tests/*.rs`: the tools behave as C's. Every option on every
  environment gives the same stdout, stderr and exit code, and loaded
  environments are identical as C sees them. For `-V` the tools print rlmdb's
  version line where C prints its own.
* `mdb_version` and the version of each library:
  `rlmdb-capi/tests/c/capi_read.c` (`MDB_VERSION_STRING` and 0.9.37 for C,
  rlmdb's for Rust), `capi_version.c`, `capi_artifacts.rs`, `capi_headers.c`,
  and the unit tests in `rlmdb/src/version.rs`, `rlmdb-capi/src/version.rs`
  and `rlmdb-tools/src/common.rs`. `librlmdb` reports rlmdb's version, the 0.9
  stub 0, 9, 85, the 1.0 stub 1, 0, 85. The major and minor numbers are those
  of the C series.
* `rlmdb-capi/tests/capi_version.rs`: `rlmdb_version()` (struct `size`,
  numbers) and `rlmdb_version_string()`, the `Display` line of
  `rlmdb::VersionInfo`. `tests/c/capi_version.c` is built with either
  `lmdb.h`, as C and as C++, against `librlmdb`.

### Corrupt input

* The `rlmdb` unit test `format::page` `corrupt_pointers_do_not_panic` and
  `rlmdb/tests/handbuilt.rs` `corrupt_pages_give_errors_not_panics`: corrupt
  input never crashes.

### LMDB 1.0 files

* `rlmdb/tests/format_v10.rs`, `rlmdb/tests/rust_env.rs` `data_file_format`
  and the `rlmdb::format::meta` unit test `sniff`: format detection and
  selection, page sizes, the key size limit and the refused features.
* The `rlmdb::format::{layout, page, node, meta}` unit tests, on hand-built
  1.0 pages, and `interop/tests/oracle10.rs` (`layout_dump10`): the 1.0 page,
  node, overflow and meta layout.
* `interop/tests/format10.rs` `rlmdb_reads_c10_files_at_every_page_size` and
  `rlmdb_reads_mtest10_environments`: Rust reads C 1.0's files exactly, at
  512 B to 64 KiB pages and from `mtest*10`.
* `interop/tests/write_differential10.rs`: Rust writes C 1.0's pages, cursor
  positions and free list, at 1, 4, 16 and 64 KiB pages. It runs the lock-step
  harness of `rlmdb/tests/common/differential.rs` against `writeops` built for
  1.0, and compares the files page by page, `mp_txnid` and `MDB_ovpage`
  included.
* `write_differential10.rs` `diff10_spilling_rust_side` and
  `diff10_spill_full_size` (`#[ignore]`d), and `rlmdb/tests/format_v10.rs`
  `spilling_leaves_the_same_file`: spills write what C 1.0 would.
* `interop/tests/format10.rs` `copies_match_mdb_copy10` and
  `rlmdb_loads_what_mdb_load10_loads`: copies are byte-identical to
  `mdb_copy10 [-c]`, and loads to `mdb_load10`.
* `interop/tests/format10.rs` `c10_and_rlmdb_take_turns`: C 1.0 continues
  writing what Rust wrote and the reverse, with the C 1.0 page audit after
  every turn.
* `interop/tests/audit10.rs`: the page audit and the structural comparison
  understand 1.0.
* `rlmdb/tests/robust_mutation.rs` (`*_v10` at 1 and 4 KiB pages, `*_v10_64k`,
  `robust_huge_overflow_refs_v10`), `rlmdb/tests/robust_io_errors.rs` (every
  case in both formats), `rlmdb/tests/format_v10.rs`
  `unknown_headers_are_refused_before_the_lock_file`, and the
  `rlmdb::format::meta` unit test `sniff`: corrupt 1.0 input never crashes.
  `sniff` covers a header of one shape that claims the other version.
* The interop matrix of 1.0: concurrent C 1.0 and Rust processes. Every
  scenario of the 0.9 matrix runs with every (writer, reader) pair of the
  three 1.0 peers: C 1.0 (`cpeer10`), Rust, and C on Rust. C 1.0 verifies and
  audits. The files are `interop/tests/c10_vs_c10.rs`,
  `c10_writes_rust_reads.rs`, `rust_writes_c10_reads.rs`,
  `c10_writes_conrust_reads.rs`, `conrust_writes_c10_reads.rs`,
  `rust_vs_rust10.rs`, `conrust_vs_conrust10.rs`,
  `rust_writes_conrust_reads10.rs` and `conrust_writes_rust_reads10.rs`.
  * `three_peers10.rs` runs writer loops of all three at once.
  * `pagesize10.rs` runs C 1.0 and Rust in both roles at 256 B, 1 KiB, 16 KiB
    and 64 KiB pages.
  * `interop/tests/format10.rs` (`c10_reader_pins_pages_against_rlmdb_writer`,
    `rlmdb_reader_pins_pages_against_c10_writer`,
    `c10_and_rlmdb_share_an_open_environment`) and
    `interop/tests/lockfile10.rs` check the shared lock file.
* `interop/tests/mixed_formats.rs` (`rpeer formats-loop`) and
  `rlmdb/tests/mixed_formats.rs`: an LMDB 0.9 and an LMDB 1.0 environment are
  open in one process at once. Each is still shared with the C peer of its
  release.
* `rlmdb/tests/default_format.rs`, `rlmdb-capi/tests/c/capi_format.c`
  (`test_defaults`), `rlmdb-capi/tests/capi_artifacts.rs`,
  `rlmdb-tools/tests/format.rs` and `interop/tests/capi10.rs`
  (`capi_creates_1_0_with_the_default_format_variable`,
  `capi_creates_0_9_by_default`): the defaults for new environments, in the
  order of [Format selection](#format-selection). Unparseable values of the
  variable are ignored. The last fallback is 0.9, or 1.0 in the C API's 1.0
  stub. No default applies to an existing file.
* `rlmdb-capi/tests/capi_artifacts.rs`: the C libraries (`librlmdb`, the 0.9
  and the 1.0 stub) export every function of LMDB 0.9's and 1.0's `lmdb.h` and
  of `rlmdb.h`, and nothing else. Each reports its version (rlmdb's, 0.9.85,
  1.0.85). It also checks the SONAMEs and install names.
* `rlmdb-capi/src/version.rs`
  `shipped_header_is_the_unmodified_lmdb_1_0_header`,
  `rlmdb-capi/tests/capi_headers.rs`, `capi_artifacts.rs` and
  `scripts/update-c-sources.sh --check`: `include/lmdb.h` is LMDB 1.0.3's
  `lmdb.h` after one comment. `rlmdb.h` declares only `rlmdb_*` functions, and
  compiles alone and after either `lmdb.h`, as C and C++. LMDB 1.0's API is
  there with `include` alone.
* `rlmdb-capi/tests/capi_v10.rs`, which runs `tests/c/capi_v10.c` against C
  1.0, the 1.0 stub and `librlmdb`: LMDB 1.0's `mdb_env_set_pagesize`,
  `mdb_txn_flags` and `mdb_cursor_is_db` behave as C 1.0's. Its encryption
  and checksum setters return `ENOTSUP` after C 1.0's argument checks and
  change nothing.
* `rlmdb/tests/cursor_is_db.rs`: `RoCursor::is_db` and `RwCursor::is_db` say
  what C 1.0's `mdb_cursor_is_db` says, in both formats. The expectations are
  C 1.0's results from `capi_v10`.
* `rlmdb-capi/tests/mtest.rs` (`mtest_1_0` .. `mtest5_1_0`): programs built
  for C LMDB 1.0 run on the 1.0 stub as on C 1.0. 1.0's `mtest*.c` give the
  same output, and the same environments for C 1.0's `mdb_stat` and
  `mdb_dump`.
* `rlmdb-capi/tests/install.rs`: the installed layout. Programs built against
  shared C LMDB 0.9 and 1.0 run on the stubs through `LD_LIBRARY_PATH`,
  `LD_PRELOAD` or `DYLD_LIBRARY_PATH`.
* `rlmdb-capi/tests/capi_format.rs` (`tests/c/capi_format.c`), and the unit
  tests in `rlmdb-capi/src/version.rs` and `src/format.rs`: the format
  functions of `rlmdb.h` and 1.0's constants, `mdb_env_get_maxkeysize` before
  and after the open, `MDB_ENCRYPT` refused, and `mdb_strerror` of 1.0's
  codes.
* `rlmdb-capi/tests/c/capi_format.c` (`test_large_items`): the C API with 1.0
  environments at 1, 4 and 64 KiB pages. It covers keys longer than 511 bytes,
  inline data above 16 KiB, `MDB_RESERVE`, `MDB_MULTIPLE`, `MDB_CURRENT`, and
  inputs that point into dirty pages.
* `interop/tests/capi10.rs`: C 1.0 reads what the C API writes, and the C API
  reads what C 1.0 writes. `cpeer10`, its page audit, `mdb_dump10` and
  `mdb_stat10` check the first. `cpeer_capi verify` checks the second, with
  keys over 511 bytes from `mdb_load10`.
* `interop/tests/tools10.rs`: the tools on 1.0 files print what C 1.0's print,
  and leave the files C 1.0's leave. That covers `rlmdb_load -F 1.0`,
  `rlmdb_stat`, `rlmdb_dump`, `rlmdb_drop` and `rlmdb_copy`, on `mdb_load10`
  and `mtest*10` environments.
* `rlmdb-tools/tests/format.rs`: the tools' `-F` and `RLMDB_DEFAULT_FORMAT`.
  Nothing changes for 0.9 files.
* `rlmdb/tests/format_v10.rs` `emptying_the_main_db_with_named_dbs` and
  `interop/tests/tools10.rs` `mdb_drop_matches_mdb_drop10`: `mdb_drop` of the
  main DB in a 1.0 environment behaves as C 1.0's. It deletes the named
  databases, or returns `MDB_DBIS_BUSY` while one of them is open.
* `interop/tests/write_differential10.rs`
  `diff10_dupfixed_items_over_a_quarter_page`: `MDB_DUPFIXED` items over a
  quarter page, on 1.0's small pages, are written as C 1.0 writes them.

### `MDB_PREVSNAPSHOT`

* `rlmdb/tests/prev_snapshot.rs`, `rlmdb-capi/tests/capi_prevsnapshot.rs` and
  the `interop` scenario `prev_snapshot`: `MDB_PREVSNAPSHOT` behaves as in C
  1.0, in both formats. The files that a commit on the previous snapshot
  leaves, and a compacting copy of a previous snapshot, are byte for byte C
  1.0's. C 0.9 and C 1.0 audit what Rust writers leave. C 1.0's bugs of rows
  [67](KNOWN_C_BUGS.md#row-67) to [69](KNOWN_C_BUGS.md#row-69) are shown in
  its own build. The tests also check that a peer that waited for a handle
  holding the exclusive lock builds on the latest snapshot
  ([row 70](KNOWN_C_BUGS.md#row-70)). They check how the commit of a prepared
  transaction, its rollback and a rollback while the flag lasts end the flag
  ([row 71](KNOWN_C_BUGS.md#row-71)). `capi_prevsnapshot.rs` runs against C
  1.0, the 1.0 stub and `librlmdb` on both formats, two-phase commit included.
  The scenario runs every pair with a peer that has the flag, in 0.9 and 1.0,
  at 256 B to 64 KiB pages.
* `interop/tests/tools10.rs` `dash_v_matches_c10`,
  `rlmdb-tools/tests/prev_snapshot.rs` and `rlmdb-capi/tests/mtest.rs`
  (`mtest*_1_0`): the tools' `-v` behaves as C 1.0's. `rlmdb_stat`,
  `rlmdb_dump` and `rlmdb_copy -c` match byte for byte. `rlmdb_copy -v` is a
  copy of the previous snapshot ([row 69](KNOWN_C_BUGS.md#row-69)). On 0.9
  files the tools say what C 0.9's tools said before the last commit. C 1.0's
  tools run on the 1.0 stub with `-v`.

### Opt-in features

The features are described for users in
[`docs/features/`](docs/features/index.md).

* The unit tests in `rlmdb/src/feature.rs`, `rlmdb/tests/features.rs`,
  `rlmdb-capi/tests/c/capi_features.c` and `rlmdb-tools/tests/format.rs`: the
  opt-in features. They cover the list and the defaults of the build, enabling
  and disabling by name (and in Rust by `Feature`), unknown names
  (`RLMDB_UNKNOWN_FEATURE`), fixed features (`RLMDB_FEATURE_IS_FIXED`), the
  state before and after the open, `RLMDB_FEATURES`, the program winning over
  the variable, and the features in the version string. The unit tests cover
  all three states with a made-up table.
* `rlmdb/tests/split_freelist.rs`, the `rlmdb::core::freelist` unit test
  `split_free_pages_audit` (a page audit) and
  `rlmdb-capi/tests/c/capi_features.c` (`test_split_freelist`): the feature
  `split-freelist` writes what `docs/split-freelist.md` and
  `docs/split-freelist-details.md` describe, uses every page once, and keeps
  the pages of older readers. Without the feature, or where one record
  suffices, there is one record, as in C. No C peer runs over these files.

### Environment variables

* `rlmdb/tests/default_format.rs`, `rlmdb/tests/features.rs`,
  `rlmdb-capi/tests/c/capi_features.c` and `rlmdb-tools/tests/format.rs`: the
  C API and the tools read the variables by default. The Rust API reads them
  only on request (`read_environment`). A handle can turn them off
  (`rlmdb_env_read_environment`). With `RLMDB_IGNORE_ENV` set and not empty,
  none is read. An explicit setting of the program wins.
