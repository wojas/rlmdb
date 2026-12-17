# rlmdb-capi in detail

The [README](README.md) shows how to use the C library. This file is the
reference behind it. It says exactly what the libraries do:

* [The three libraries](#the-three-libraries), and how they are
  [built](#building-and-linking) and [installed](#installing).
* [The functions](#functions) and [`rlmdb.h`](#rlmdbh), where their
  behaviour matters.
* [The write side](#write-side), as it compares with C.
* [Every difference from C LMDB](#differences-from-c-lmdb-0937).
* [The undefined behaviour that remains](#undefined-behaviour-that-remains),
  and [several handles of one environment](#several-handles-and-dlopen).

The end of the file is for maintainers. It says how the tests check all
of this against C:
[Acceptance](#acceptance-upstream-programs-against-the-rust-library),
[Tests](#tests) and [Design notes](#design-notes).

The guides on the documentation site show the common steps with
examples: [Use rlmdb in a C
program](../docs/getting-started/c-program.md) and [Replace C LMDB in an
existing program](../docs/getting-started/replace-c-lmdb.md).

## The three libraries

| Library | Package | Built as | SONAME | `mdb_version()` | New environments |
|---|---|---|---|---|---|
| `librlmdb` | `librlmdb` | `librlmdb.*`, `rlmdb.dll` | `librlmdb.so` | rlmdb's version (0.0.0 today) | LMDB 0.9 |
| The 0.9 stub | `lmdb09-stub` | `liblmdb09.*` | `liblmdb.so.0` | 0.9.85 | LMDB 0.9 |
| The 1.0 stub | `lmdb10-stub` | `liblmdb10.*` | `liblmdb.so` | 1.0.85 | LMDB 1.0 |

`librlmdb` is the library to build programs with. It is linked with
`-lrlmdb`. Its files are `librlmdb.a`, `librlmdb.so`, `librlmdb.dylib`
and, on Windows, `rlmdb.dll`.

The two stubs are named like C LMDB. Each stands in for one C release,
for programs that were built against C LMDB 0.9 or 1.0. They are
installed as `liblmdb.so.0` (the 0.9 stub) or `liblmdb.so` (the 1.0
stub), as `liblmdb.dylib` on macOS and as `lmdb.dll` on Windows. A user
or a distribution puts one in front of the C library (see
[Installing](#installing)).

All three export the same functions: every function of both `lmdb.h`
versions and of `rlmdb.h`. They differ only in three things:

* their names,
* the version that `mdb_version()` and `rlmdb_version()` report,
* the format of a new environment that asks for none.

`librlmdb` reports rlmdb's own version, because programs link against
it explicitly. The stubs report their C series with the patch level 85.
That is above every C release, so a program can tell rlmdb from C LMDB.

The libraries open environments of both data-file formats that rlmdb
handles, LMDB 0.9 and LMDB 1.0 (`../DUAL_FORMAT.md`). They do so through
the same `mdb_*` functions:

* An existing file opens in its own format.
* A new one gets the format asked for, by `rlmdb_env_set_format`,
  `rlmdb_set_default_format` or the experimental `RLMDB_DEFAULT_FORMAT`.
* Otherwise a new one gets the library's own format. That is 0.9 in
  `librlmdb` and the 0.9 stub, because almost all programs are written
  for LMDB 0.9 today. This may change in a later release. The 1.0 stub
  creates 1.0 files.

[Data-file formats](#data-file-formats) has the exact rules.

Every function of `lmdb.h` is implemented, read and write side. Of LMDB
1.0's additions, those that rlmdb can implement are implemented (see
[LMDB 1.0's functions](#lmdb-10s-functions)). Unmodified upstream
programs run against the libraries and produce what they produce against
the C library, down to the page numbers on the free list:

* `mtest.c` .. `mtest6.c`, `mdb_load.c`, `mdb_dump.c`, `mdb_copy.c` and
  `mdb_stat.c` of LMDB 0.9,
* LMDB 1.0's `mtest.c` .. `mtest5.c`, on the 1.0 stub, compared with C
  1.0.

[Acceptance](#acceptance-upstream-programs-against-the-rust-library) has
the details. There are no known gaps (see [Known gaps](#known-gaps)).

Load only one of the three into a process. Each is a complete copy of
the library with its own process-wide state, as two different C
libraries would be (see [Several handles and
`dlopen`](#several-handles-and-dlopen)).

## Building and linking

```sh
cargo build --release -p librlmdb -p lmdb09-stub -p lmdb10-stub
# target/release/librlmdb.a, target/release/librlmdb.{so,dylib}
# target/release/liblmdb09.*, target/release/liblmdb10.* (the stubs)
```

`rlmdb-capi` itself is the implementation, a Rust library. The three
packages in `artifacts/` link it into the C libraries.

Cargo cannot name two libraries of one workspace `liblmdb`. So the stubs
get their final names when they are installed, by
`scripts/install-libs.sh` (see [Installing](#installing)). Their SONAMEs
are already the final ones, and so are their macOS install names
(`@rpath/liblmdb.dylib`).

`RLMDB_LMDB10_SONAME` at build time gives the 1.0 stub another SONAME,
such as `liblmdb.so.1`. It is for a system whose C LMDB 1.0 has one.
Upstream's Makefile sets none, and no distribution ships C 1.0 yet.

### Compiling a program

[Compiling a program](README.md#compiling-a-program) in the README shows
the commands. In short, compile with `-I rlmdb-capi/include` and link
with `-lrlmdb`: `-L target/release -lrlmdb`, or `$(pkg-config --cflags
--libs rlmdb)` once installed.

A program written for LMDB 0.9 puts the directory of 0.9's `lmdb.h` in
front, as in `-I tests/lmdb-c/0.9 -I rlmdb-capi/include`, or includes
its own copy. It gets `rlmdb.h` from `rlmdb-capi/include`.

### System libraries of the static library

The shared library needs no extra flags (`-L target/release -lrlmdb`).
The static library needs the system libraries that the Rust standard
library needs. `cargo rustc -p librlmdb --release -- --print
native-static-libs` prints them:

* Linux (glibc): `librlmdb.a -lgcc_s -lutil -lrt -lpthread -lm -ldl -lc`
* Android: `librlmdb.a -ldl -llog -lunwind -lm -lc`
* macOS: `librlmdb.a`. rustc lists `-liconv -lSystem -lc -lm`, and the
  compiler driver adds the last three.
* Windows, MinGW-w64 (`x86_64-pc-windows-gnu`): `librlmdb.a -lkernel32
  -lntdll -luserenv -lws2_32 -ldbghelp`
* Windows, MSVC (`x86_64-pc-windows-msvc`): `rlmdb.lib
  legacy_stdio_definitions.lib kernel32.lib ntdll.lib userenv.lib
  ws2_32.lib dbghelp.lib`. Compile with `cl /MD`, because the library
  uses the dynamic C runtime, `msvcrt`.
* FreeBSD: `-lrt -lutil -lexecinfo -lkvm -lmemstat -lprocstat -ldevstat
  -lpthread -lgcc_s -lc -lm`
* NetBSD: `-lutil -lrt -lexecinfo -lpthread -lgcc_s -lc -lm`
* OpenBSD: `-lpthread -lc++abi -lc -lm -lutil -lexecinfo -lcompiler_rt`
* DragonFly: `-lrt -lutil -lexecinfo -lkvm -lpthread -lgcc_pic -lc -lm`
* illumos: `-lsendfile -llgrp -lsocket -lposix4 -lpthread -lresolv -lnsl
  -lumem -lgcc_s -lc -lm -lrt`
* Solaris: the same as illumos, without `-lnsl -lumem`.

The lines of the BSDs and illumos come from `--print native-static-libs`
of their Rust targets. The interop tests link the C peer this way. That
is tested on OpenBSD and FreeBSD (see
[The BSDs](../COMPATIBILITY.md#the-bsds) in `COMPATIBILITY.md`).

For example, on Linux:

```sh
cc -o mdb_stat tests/lmdb-c/0.9/mdb_stat.c \
   target/release/librlmdb.a -lpthread -lgcc_s -lutil -lrt -lm -ldl
```

`mdb_stat.c` includes the 0.9 `lmdb.h` next to it.

The stubs' static libraries, `liblmdb.a` once installed, need the same
system libraries.

### Windows

On 64-bit Windows, with either Rust toolchain, `cargo build --release -p
librlmdb -p lmdb09-stub -p lmdb10-stub` writes to `target/release/`. For
MinGW, add `--target x86_64-pc-windows-gnu` or use that toolchain.

| | MSVC | MinGW-w64 |
|---|---|---|
| DLL | `rlmdb.dll` | `rlmdb.dll` |
| its import library | `rlmdb.dll.lib` | `librlmdb.dll.a` |
| static library | `rlmdb.lib` | `librlmdb.a` |
| the stubs | `lmdb09.dll`, `lmdb10.dll`, `lmdb09.lib`, `lmdb10.lib` | `lmdb09.dll`, `lmdb10.dll`, `liblmdb09.a`, `liblmdb10.a` |

There are two ways to link a C program:

* Against the DLL, through its import library, which needs nothing else.
  For example `cl /I rlmdb-capi\include prog.c target\release\rlmdb.dll.lib`
  or `gcc -I rlmdb-capi/include prog.c target/release/librlmdb.dll.a`.
  Put `rlmdb.dll` next to the program or on `PATH`.
* Against the static library, with the system libraries listed above.

`lmdb.h` has no `__declspec(dllimport)`. The functions are reached
through the import library's stubs, as with a C `lmdb.dll`.

A program that calls `LoadLibrary` and `FreeLibrary` gets a fresh copy of
the DLL after the last `FreeLibrary`, as with C's DLL. No counterpart of
`-z nodelete` is needed.

A stub stands in for a C `lmdb.dll` when it is copied as `lmdb.dll` next
to the program. Windows finds a DLL by its file name. The stubs' import
libraries name `lmdb09.dll` and `lmdb10.dll`, and are not meant for
linking.

On Windows the types and texts follow C LMDB's `_WIN32` build:

* `mdb_filehandle_t` is a `HANDLE`. `mdb_env_get_fd` gives the data
  file's, and `INVALID_HANDLE_VALUE` before the open. `mdb_env_copyfd`
  takes one.
* `mdb_mode_t` is `int` with MSVC, and MinGW's 16-bit `mode_t`. It is
  ignored, as in C.
* Paths are UTF-8.
* Errors that come from the system are `GetLastError` codes.

The `mdb_strerror` text of such a code is the system's message. The
`errno` values that LMDB uses itself get the C runtime's `strerror` text.
The `errno` values that only rlmdb returns, `ENOTSUP`, `EPERM` and
`EDEADLK`, get the Unix texts (see [Thread rule](#thread-rule)). Each
such text is kept for the life of the process. C returns a buffer on its
stack.

The upstream `mtest*.c` and tools build unchanged with MinGW's `gcc`.
MSVC has no `<unistd.h>`, which they need for `getopt`, and `mdb_stat.c`
for `ssize_t`. So the tests give `cl` the `tests/compat/msvc/unistd.h`
of this repository.

## Installing

`scripts/install-libs.sh` builds the three libraries and installs them
with the headers and a pkg-config file. [Install the C
libraries](../docs/getting-started/index.md#install-the-c-libraries)
shows how to run it. Its exact behaviour:

* `--from <dir>` takes the libraries built before instead of building
  them. It needs all three (`cargo build --release -p librlmdb -p
  lmdb09-stub -p lmdb10-stub`). If one is missing, it installs nothing.
* `PREFIX` (default `/usr/local`), `LIBDIR` (`$PREFIX/lib`),
  `INCLUDEDIR` (`$PREFIX/include`) and `DESTDIR` work as with `make
  install`. `DESTDIR` is a staging directory in front of every path
  written.
* `--target <triple>` installs a cross build.
* Files are replaced by renaming, so running programs keep the library
  they mapped.

The layout:

```
$LIBDIR/librlmdb.a
$LIBDIR/librlmdb.so                      (macOS: librlmdb.dylib)
$LIBDIR/pkgconfig/rlmdb.pc               Cflags: -I${includedir}/rlmdb, Libs: -L${libdir} -lrlmdb
$INCLUDEDIR/rlmdb/lmdb.h                 (the LMDB 1.0.3 header)
$INCLUDEDIR/rlmdb/rlmdb.h
$LIBDIR/rlmdb/lmdb-0.9/liblmdb.so.0      the 0.9 stub (macOS: liblmdb.dylib)
$LIBDIR/rlmdb/lmdb-0.9/liblmdb.so -> liblmdb.so.0
$LIBDIR/rlmdb/lmdb-0.9/liblmdb.a
$LIBDIR/rlmdb/lmdb-1.0/liblmdb.so        the 1.0 stub, under its SONAME (macOS: liblmdb.dylib)
$LIBDIR/rlmdb/lmdb-1.0/liblmdb.a
```

* `rlmdb.pc` also lists the
  [system libraries](#system-libraries-of-the-static-library) as
  `Libs.private`, for `pkg-config --static`.
* On macOS the script sets each library's install name to its installed
  path, without `DESTDIR`, as a `make install` there does. Then it signs
  the library again (ad hoc).
* On Windows, run it from MSYS2 or Git Bash. It installs `rlmdb.dll`,
  its import library and the static library in `$LIBDIR`. It installs
  the stubs as `lmdb.dll`, with `lmdb.lib` or `liblmdb.a`, in the two
  `lmdb-*` directories.

### Running a program on a stub

The two `lmdb-*` directories are deliberately not on the default library
path. The stubs carry C LMDB's names. They must not replace a C
`liblmdb` that the system has, unless a user or a distribution asks for
that. [Replace C LMDB in an existing
program](../docs/getting-started/replace-c-lmdb.md) shows the steps.
These are the ways to do it:

* Linux and the BSDs:
  * `LD_LIBRARY_PATH=$LIBDIR/rlmdb/lmdb-0.9 program` runs a program
    linked against C LMDB 0.9 (`liblmdb.so.0`) on the 0.9 stub.
  * `LD_PRELOAD=$LIBDIR/rlmdb/lmdb-0.9/liblmdb.so.0` does it too, also
    for a program with an rpath to the C library.
  * A program built against C LMDB 1.0 needs the 1.0 stub's directory.
    That stub's SONAME is `liblmdb.so`, or what `RLMDB_LMDB10_SONAME`
    named.
  * A distribution can point a program's rpath, or `RUNPATH`, at one of
    the directories. It can also install a stub in place of its C
    library.
* macOS:
  * `DYLD_LIBRARY_PATH=$LIBDIR/rlmdb/lmdb-0.9 program`. dyld looks there
    first for the leaf name of the program's `liblmdb.dylib`, whatever
    install name the program recorded.
  * `DYLD_INSERT_LIBRARIES` does not do what `LD_PRELOAD` does. It
    replaces functions by name only in a flat namespace
    (`DYLD_FORCE_FLAT_NAMESPACE`), and programs use two-level
    namespaces.
  * System Integrity Protection strips all `DYLD_*` variables for system
    binaries. It also strips them for programs started through them,
    such as `/bin/sh` scripts.
* Windows: copy the stub as `lmdb.dll` next to the program. The
  directory of the executable is searched first.

## Functions

All 56 functions of `lmdb.h` are implemented. The module of `src/` that
holds them is in parentheses:

* Version and errors (`version`): `mdb_version`, `mdb_strerror`.
* Environment (`env`): `mdb_env_create`, `mdb_env_open`,
  `mdb_env_close`, `mdb_env_stat`, `mdb_env_info`, `mdb_env_sync`,
  `mdb_env_set_flags`, `mdb_env_get_flags`, `mdb_env_get_path`,
  `mdb_env_get_fd`, `mdb_env_set_mapsize`, `mdb_env_set_maxreaders`,
  `mdb_env_get_maxreaders`, `mdb_env_set_maxdbs`,
  `mdb_env_get_maxkeysize`, `mdb_env_set_userctx`,
  `mdb_env_get_userctx`, `mdb_env_set_assert`, `mdb_reader_list`,
  `mdb_reader_check`.
* Copies (`write`): `mdb_env_copy`, `mdb_env_copyfd`, `mdb_env_copy2`,
  `mdb_env_copyfd2`, plain and `MDB_CP_COMPACT`.
* Transactions (`txn`): `mdb_txn_begin` (read-only, write and nested),
  `mdb_txn_env`, `mdb_txn_id`, `mdb_txn_commit`, `mdb_txn_abort`,
  `mdb_txn_reset`, `mdb_txn_renew`.
* Databases (`dbi`): `mdb_dbi_open` (with `MDB_CREATE`), `mdb_stat`,
  `mdb_dbi_flags`, `mdb_dbi_close`, `mdb_set_compare`,
  `mdb_set_dupsort`, `mdb_set_relfunc`, `mdb_set_relctx`, `mdb_cmp`,
  `mdb_dcmp`.
* Data (`cursor`, `write`): `mdb_get`, `mdb_put`, `mdb_del`, `mdb_drop`.
* Cursors (`cursor`, `write`): `mdb_cursor_open`, `mdb_cursor_close`,
  `mdb_cursor_renew`, `mdb_cursor_txn`, `mdb_cursor_dbi`,
  `mdb_cursor_get`, `mdb_cursor_put`, `mdb_cursor_del`,
  `mdb_cursor_count`.

`mdb_set_relfunc` and `mdb_set_relctx` are validated and ignored, as
LMDB 0.9 never calls the function. `mdb_env_set_assert` stores the
callback, which is never called. The core reports errors instead of
asserting.

### LMDB 1.0's functions

LMDB 1.0's `lmdb.h` declares 13 functions that 0.9's lacks.
`include/lmdb.h` is a copy of `../tests/lmdb-c/1.0/lmdb.h`, LMDB 1.0.3.
Every library exports these functions (module `v10`). These rules
hold:

* Where C 1.0 checks its arguments, the same checks come first, in C's
  order.
* Where C 1.0 would crash, the result is `EINVAL`. That is a NULL handle
  or an environment that is not open.
* `mdb_env_set_encrypt` and `mdb_env_set_checksum` then return `ENOTSUP`
  and change nothing. rlmdb does not implement encryption and checksums
  (`../DUAL_FORMAT.md` §7).

| Function | Status |
|---|---|
| `mdb_env_set_pagesize` | Implemented, also as `rlmdb_env_set_pagesize` |
| `mdb_txn_flags` | Implemented |
| `mdb_cursor_is_db` | Implemented |
| `mdb_txn_prepare` | Implemented (two-phase commit), both formats |
| `mdb_env_rollback` | Implemented (two-phase commit), both formats |
| `mdb_env_incr_dumpfd`, `mdb_env_incr_dump` | Implemented (incremental backups), LMDB 1.0 environments |
| `mdb_env_incr_loadfd` | Implemented, LMDB 1.0 environments |
| `mdb_env_set_encrypt` | Not implemented |
| `mdb_env_set_checksum` | Not implemented |
| `mdb_modload`, `mdb_modunload`, `mdb_modsetup` | Not supported (crypto modules) |

#### `mdb_env_set_pagesize`

It returns `EINVAL` for NULL, after the open, and for a size outside
256 .. 65536 or not a power of two. These are C 1.0's checks. The size
applies to a new 1.0 environment. An LMDB 0.9 environment cannot take a
page size: `mdb_env_open` then returns `EINVAL`.

#### `mdb_txn_flags`

It puts `MDB_RDONLY` or 0 in `*flags`. It returns `EINVAL` for NULL,
also for a NULL `flags`, where C crashes.

#### `mdb_cursor_is_db`

It returns 1 if the cursor is on the record of a named database
(`F_SUBDATA` without `F_DUPDATA`), else 0. It returns 0 also for NULL
and for a cursor whose transaction cannot be used.

C reads a node that the cursor is still on after `MDB_NOTFOUND`, past
either end or after a failed `MDB_SET`. rlmdb does so too.

#### `mdb_txn_prepare`

The first phase of two-phase commit (`rlmdb::RwTxn::prepare`), in both
formats. As in C 1.0:

* It writes and syncs everything but the meta page, and keeps the
  writer lock.
* The transaction's cursors are closed.
* Afterwards, every call that checks `MDB_TXN_BLOCKED` returns
  `MDB_BAD_TXN` after its handle checks. These are `mdb_get`, `mdb_put`,
  `mdb_del`, `mdb_drop`, `mdb_cursor_open`, `mdb_dbi_open`, `mdb_stat`
  and a child's `mdb_txn_begin`.
* `mdb_dbi_flags`, `mdb_set_compare`, `mdb_set_dupsort`, `mdb_cmp`,
  `mdb_dcmp`, `mdb_txn_id` and `mdb_txn_flags` still work.
* A second prepare returns `MDB_TXN_PENDING`.
* `mdb_txn_commit` writes the meta page and ends the transaction.
  `mdb_txn_abort` ends it too.

Some transactions end at the prepare:

* An active child is committed first.
* A read-only or nested transaction is committed and freed.
* A transaction with nothing to write ends at once, as an empty commit.
  The writer lock is released.

It returns `EINVAL` for NULL, where C crashes. Where the writer lock
belongs to the thread that began the transaction, a prepare on another
thread returns `EPERM`. The transaction then stays open for its own
thread (see [Thread rule](#thread-rule)).

The differences from C 1.0 are in
[Two-phase commit and rollback](#two-phase-commit-and-rollback).

#### `mdb_env_rollback`

Rolls back the newest commit (`rlmdb::Environment::rollback`), in both
formats. As in C 1.0, under the writer lock:

* It returns `MDB_CANT_ROLLBACK` unless `txnid` is the newest snapshot
  and a previous one exists.
* Otherwise it overwrites the newest meta page with C 1.0's bytes. They
  hold no snapshot: zero records except the page size and flags, an
  `mm_last_pg` of 2^64-1 and an `mm_txnid` of `txnid & 1`.
* It syncs the page as `MDB_NOSYNC` and `MDB_NOMETASYNC` say.
* The previous snapshot is then current (`mti_txnid`).

rlmdb also returns `MDB_CANT_ROLLBACK` if the previous meta page is not
a snapshot or a reader uses `txnid`. It returns `EACCES` for a read-only
environment. These are differences, in
[Two-phase commit and rollback](#two-phase-commit-and-rollback). It
returns `EINVAL` for NULL or an environment that is not open, where C
crashes. On a thread that has a write transaction of the handle open it
returns `EDEADLK` (see [Thread rule](#thread-rule)).

With `MDB_PREVSNAPSHOT`, before the first commit, `mdb_env_info` reports
the previous snapshot. The txnid to roll back is that plus one. The
rollback then ends the flag, which C keeps
([row 71](../KNOWN_C_BUGS.md#row-71)).

#### `mdb_env_incr_dumpfd` and `mdb_env_incr_dump`

Incremental backups (`rlmdb::Environment::incr_dump` and
`incr_dump_to_path`), for LMDB 1.0 environments. As in C 1.0, a dump
holds:

* the meta pages,
* then every page from 2 to the snapshot's last whose `mp_txnid` is
  above `txnid`. Overflow runs are dumped whole.

The bytes are C 1.0's, except where C's walk takes stale free pages for
pages ([row 72](../KNOWN_C_BUGS.md#row-72)). In rlmdb a record is only a
page whose header names its own position, with an `mp_txnid` up to the
snapshot's.

* `mdb_env_incr_dumpfd` writes to the descriptor, from its current
  position. With an unusable descriptor it returns the error of the
  first write, as C does.
* `mdb_env_incr_dump` writes into a new file `path`. It returns `EEXIST`
  if the file exists.

Both return `ENOTSUP` for a 0.9 environment, whose pages record no
txnid, before any file is created. They return `EINVAL` for NULL or an
environment that is not open, where C crashes. On a thread that has a
write transaction of the handle open they return `EDEADLK`, also before
any file is created (see [Thread rule](#thread-rule)). The differences from C
1.0 are in [Incremental backups](#incremental-backups).

#### `mdb_env_incr_loadfd`

Loads a dump (`rlmdb::Environment::incr_load`) into an LMDB 1.0
environment. As in C 1.0, it writes every page record of the input, to
its end, at `mp_pgno` times the page size, through the data file.
`MDB_WRITEMAP` is not needed. C's code does not need it either, though
`lmdb.h` asks for it.

Beyond C:

* Each dump's meta pages are written after its data pages. C writes the
  meta pages first.
* Each step is synced. C does not sync.
* It returns `EBUSY` while this process has a transaction of the
  environment, or a reader of another process pins a snapshot.
* It holds the writer lock throughout.
* It publishes the loaded snapshot in `mti_txnid`.
* It reports malformed input.

These differences are in [Incremental backups](#incremental-backups).
The function returns `ENOTSUP` for a 0.9 environment. It returns
`EINVAL` for NULL or an environment that is not open, where C crashes.

#### `mdb_env_set_encrypt` and `mdb_env_set_checksum`

Not implemented.

* `mdb_env_set_encrypt` returns `EINVAL` if `env`, `func` or `key` is
  NULL or the environment is open. These are C 1.0's checks. Otherwise
  it returns `ENOTSUP`, and the environment stays plain.
* `mdb_env_set_checksum` returns `EINVAL` if `env` or `func` is NULL,
  `size` is 0 or the environment is open. These are C 1.0's checks.
  Otherwise it returns `ENOTSUP`.

#### `mdb_modload`, `mdb_modunload` and `mdb_modsetup`

Crypto modules are not supported. Nothing is loaded, and a module's
functions are never called.

* `mdb_modload` returns NULL. If `errmsg` is not NULL, `*errmsg` gets a
  static message, "rlmdb does not support LMDB crypto modules". C
  crashes on a NULL `errmsg`. `*mcf_ptr` is left untouched, as when C's
  `dlopen` fails.
* `mdb_modunload` does nothing, since `mdb_modload` returns no handles.
* `mdb_modsetup` returns `void`, so it cannot report that encryption and
  checksums are not implemented. C would set up either in two cases: a
  checksum function with a non-zero size, or an encryption function and
  a passphrase. In these cases, on an environment that is not open,
  rlmdb marks the handle, and `mdb_env_open` fails with `ENOTSUP`. A
  program that asked for encryption must not get a plain file. In the
  other cases, and for NULL arguments, nothing happens.

#### `ENOTSUP`

`ENOTSUP` is the platform's value: 95 on Linux, 45 on macOS, 129 on
Windows. `mdb_strerror` says "Operation not supported", on Windows too.
There C would give the system's message for 129, which is an unrelated
one. C never returns `ENOTSUP`.

## `rlmdb.h`

`include/rlmdb.h` declares rlmdb's own functions and nothing else. They
are in three groups, with rlmdb's own return codes:

* the version (module `version`),
* the data-file formats (module `format`),
* the opt-in features and environment variables (module `feature`).

C LMDB does not have them, so a program that calls them needs an rlmdb
library. [The rlmdb functions](README.md#the-rlmdb-functions) in the
README lists them. The header's comments are their reference
documentation. This section gives the rules that hold across them.

`rlmdb.h` works after either `lmdb.h`:

* LMDB 1.0's, which is `include/lmdb.h`. This is rlmdb's API, with 1.0's
  types, constants and functions.
* LMDB 0.9's, for a program written for 0.9 that also calls rlmdb's
  functions.

It needs only `MDB_env` and plain C types, which both have. It includes
the `lmdb.h` next to it, 1.0's, only if no `lmdb.h` came before. Both
define `_LMDB_H_`.

With 0.9's `lmdb.h`, LMDB 1.0's error codes are numbers without names.
`mdb_strerror` knows their texts. 1.0's page-size function is there as
`rlmdb_env_set_pagesize`.

### Version

```c
#include "rlmdb.h"

typedef struct rlmdb_version_info {
	unsigned	size;		/* sizeof(rlmdb_version_info) of the library */
	int		rlmdb_major, rlmdb_minor, rlmdb_patch;	/* the rlmdb version */
	int		lmdb_major, lmdb_minor, lmdb_patch;	/* what mdb_version() reports: librlmdb rlmdb's, the stubs 0, 9, 85 and 1, 0, 85 */
	int		v09_major, v09_minor, v09_patch;	/* C release the 0.9 format and API match: 0, 9, 37 */
	int		v10_major, v10_minor, v10_patch;	/* C release the 1.0 format matches: 1, 0, 3 */
} rlmdb_version_info;

const rlmdb_version_info *rlmdb_version(void);	/* static, never freed */
const char *rlmdb_version_string(void);		/* static, one line */
```

* `rlmdb_version()` returns a static structure. Fields are only ever
  appended. `size` tells a program compiled against a newer header which
  fields the library has.
* `rlmdb_version_string()` returns everything in one line, for logs and
  bug reports. In `librlmdb` that is `rlmdb 0.0.0 (mdb_version 0.0.0;
  format 0.9 = LMDB 0.9.37; format 1.0 = LMDB 1.0.3; features:
  split-freelist)`. The stubs say `mdb_version 0.9.85` and `mdb_version
  1.0.85`.
* The opt-in features of the library come last in that line. Each name
  is followed by `*` if it is on by default, and by `!` if it is fixed.
  Without features the part is left out.
* Programs read the version numbers from `rlmdb_version()` and the
  features from `rlmdb_features()`, instead of parsing the line.

The Rust side is `rlmdb::version_info()`. The C structure and strings
are filled from it once, at first use.

**`mdb_version()` of `librlmdb` reports rlmdb's own version.** That is
the workspace version, 0.0.0 today. It returns the line of
`rlmdb_version_string()`. A program links against `librlmdb` explicitly,
so it is told which rlmdb it runs on, not a C release. The shipped
`lmdb.h` still says 1.0.3. `MDB_VERSION_*` describe the API the program
was compiled against, and that is 0.9.37 with 0.9's header.

**The stubs report their C series.**

* The 0.9 stub reports 0.9.85 and the string `LMDB 0.9.85: (rlmdb
  0.0.0)`. The rlmdb version stands where C has its release date.
* The 1.0 stub reports 1.0.85 and `LMDB 1.0.85: (rlmdb 0.0.0)`.
* `rlmdb_version()` and `rlmdb_version_string()` say the same
  (`mdb_version 0.9.85`, `mdb_version 1.0.85`).

A program built for C LMDB may compare the major and minor numbers with
its header's. So they stay those of the series the stub stands in for.
The patch level is above every real release, so a program can tell
rlmdb from C LMDB. A run-time patch level above the header's is the
normal case for LMDB: a program built against an older header runs with
a newer library.

The library is a build-time choice, not a setting. The three differ in
these functions and in the format of new environments only
(`src/profile.rs`).

### Data-file formats

```c
#define RLMDB_FORMAT_UNKNOWN 0
#define RLMDB_FORMAT_09      9
#define RLMDB_FORMAT_10     10

int rlmdb_env_set_format(MDB_env *env, unsigned format);    /* before mdb_env_open; 0 removes the request */
int rlmdb_env_get_format(MDB_env *env, unsigned *format);   /* requested before the open, actual after */
int rlmdb_sniff_format(const char *path, unsigned flags, unsigned *format); /* MDB_NOSUBDIR honoured */
int rlmdb_set_default_format(unsigned format);              /* process-wide; RLMDB_FORMAT_UNKNOWN resets */
int rlmdb_env_set_pagesize(MDB_env *env, unsigned size);    /* LMDB 1.0's mdb_env_set_pagesize */
```

[Data formats](README.md#data-formats) in the README introduces the two
formats and shows how to ask for one.

#### Which format an environment gets

An existing data file is opened in its format, whatever the defaults
say. A request for the other format (`rlmdb_env_set_format`) makes
`mdb_env_open` fail with `MDB_VERSION_MISMATCH`, before the lock file is
touched. A file that is no LMDB data file is `MDB_INVALID`.

A new environment gets the first of these:

1. the requested format (`rlmdb_env_set_format`),
2. the process default (`rlmdb_set_default_format`),
3. the format that the environment variable `RLMDB_DEFAULT_FORMAT`
   names, `0.9` or `1.0`. Other values are ignored.
4. the library's format. That is LMDB 0.9 in `librlmdb` and the 0.9
   stub, because almost all programs are written for LMDB 0.9 today.
   This default may change in a later release. It is LMDB 1.0 in the
   1.0 stub, so that a program built for C 1.0 gets 1.0 files without
   asking.

C LMDB 0.9 and 1.0 each open only their own format.

An explicit choice of the program wins over the variable and the
library. **The variable is experimental.** It may be removed or
restricted in a later release. It is read at every open of a handle that
reads rlmdb's variables. All handles do, unless
`rlmdb_env_read_environment` turned it off or `RLMDB_IGNORE_ENV` is set
(see [Features and environment
variables](#features-and-environment-variables)). Programs should use
the functions.

`rlmdb_env_set_pagesize` and LMDB 1.0's `mdb_env_set_pagesize` take a
power of two from 256 to 65536, as in C 1.0. The size applies to a new
1.0 environment. `mdb_env_open` fails with `EINVAL` if the environment
turns out to be LMDB 0.9, which has no such setting.

LMDB 1.0's `MDB_PREVSNAPSHOT`, `MDB_ENCRYPT` and `MDB_REMAP_CHUNKS`, and
its error codes `MDB_PROBLEM` .. `MDB_ADDR_BUSY` (-30779 .. -30769), come
from its `lmdb.h` (`include/lmdb.h`). `MDB_LAST_ERRCODE` is
`MDB_ADDR_BUSY` there, and 0.9's `MDB_BAD_DBI` in 0.9's header.
`mdb_strerror` returns 1.0's messages for those codes, also to a program
built with 0.9's header.

#### LMDB 1.0 environments

What changes with an LMDB 1.0 environment:

* `mdb_env_get_maxkeysize` returns the environment's limit after the
  open: 1978 on 4 KiB pages, 32698 on 64 KiB. Before the open, it
  returns the limit of a new environment as it would be created now.
  That is 511 for 0.9. If the environment would be 1.0, it is the 1.0
  limit for the page size it would get. The environment would be 1.0
  when it is requested, is the process default, is named by the
  variable, or is the 1.0 stub's. C 1.0 returns 0 before the open.
* Keys and `MDB_DUPSORT` items may be as long as that limit. Inline data
  may be up to half a page, 32 KiB on 64 KiB pages.
* Named databases are stored under their name and its NUL, as C 1.0
  does. `mdb_dbi_open` takes the name as before.
* `mdb_drop` of the main DB follows C 1.0. If it records named
  databases, they are deleted first and their pages are freed. It fails
  with `MDB_DBIS_BUSY` while a handle of a named database is open. 0.9
  leaves their pages behind ([row 21](../KNOWN_C_BUGS.md#row-21)).
* Return codes stay 0.9's. A write in a read-only transaction is
  `EACCES`, where C 1.0 says `MDB_IS_READONLY`. A nested transaction in
  an `MDB_WRITEMAP` environment is `MDB_BAD_TXN`, where C 1.0 says
  `EINVAL`.

Not implemented:

* `MDB_ENCRYPT` and `MDB_REMAP_CHUNKS`. `mdb_env_open` returns `EINVAL`
  for both, and `mdb_env_set_flags` for `MDB_ENCRYPT`.
* Encrypted or checksummed 1.0 files (`MDB_ENV_ENCRYPTION`,
  `MDB_BAD_CHECKSUM`).
* 1.0's encryption, checksums and crypto modules (see
  [LMDB 1.0's functions](#lmdb-10s-functions)).
* 1.0's read-only child transactions of a write transaction.
  `mdb_txn_begin` with a parent and `MDB_RDONLY` returns `MDB_BAD_TXN`,
  as in 0.9.

1.0's two-phase commit is implemented, for 0.9 environments too. Its
incremental backups are implemented for 1.0 environments. 0.9 pages
record no txnid, so a 0.9 environment gets `ENOTSUP`.

#### `MDB_PREVSNAPSHOT`

LMDB 1.0's `MDB_PREVSNAPSHOT` makes `mdb_env_open` use the previous
snapshot, the older meta page, until the first commit that writes. It
works for environments of both formats. It also works through a library
built with 0.9's `lmdb.h`, whose programs pass `0x2000000`.

As in C 1.0:

* A writer must be the only user. It gets `MDB_ENV_BUSY` while another
  process has the environment open.
* A writer keeps the exclusive lock on the lock file until that commit.
  The commit shares the lock and ends the flag. An empty commit, an
  abort or a failed commit keep both.
* A read-only handle may share the environment. If it got the lock
  exclusively, it keeps it until it is closed.
* `mdb_env_get_flags` reports the flag while it lasts.
  `mdb_env_set_flags` refuses it.
* `mdb_env_info` and `mdb_env_stat` report the older meta page. With
  the flag, `mdb_env_info` reports the previous snapshot's txnid. So the
  newest commit, the one `mdb_env_rollback` takes, is that plus one.
* With two-phase commit, `mdb_txn_commit` of a prepared transaction is
  the commit that ends the flag. `mdb_txn_prepare` alone does not.

Where rlmdb differs from C 1.0 is in [`MDB_PREVSNAPSHOT`](#diff-prevsnapshot)
under the differences.

### Features and environment variables

```c
#define RLMDB_UNKNOWN_FEATURE  (-30600)  /* "RLMDB_UNKNOWN_FEATURE: Unknown feature" */
#define RLMDB_FEATURE_IS_FIXED (-30601)  /* "RLMDB_FEATURE_IS_FIXED: Feature cannot be disabled" */

#define RLMDB_FEATURE_OFF    0
#define RLMDB_FEATURE_ON     1
#define RLMDB_FEATURE_FIXED  2

const char *const *rlmdb_features(void);                        /* NULL-terminated, static */
int rlmdb_feature_default(const char *name, int *state);
int rlmdb_env_enable_feature(MDB_env *env, const char *name);   /* before mdb_env_open */
int rlmdb_env_disable_feature(MDB_env *env, const char *name);  /* before mdb_env_open */
int rlmdb_env_feature_enabled(MDB_env *env, const char *name, int *enabled);  /* any time */
int rlmdb_env_read_environment(MDB_env *env, int on);           /* before mdb_env_open */
```

[Opt-in features](README.md#opt-in-features) and
[Environment variables](README.md#environment-variables) in the README
explain what they are for and how to use them. The exact rules:

**Return codes.** rlmdb's own return codes count down from -30600. The
range -30600 .. -30699 is reserved for them, clear of LMDB's
(-30799 .. -30769). `mdb_strerror` knows their texts, in the form of
LMDB's.

**Names.** Features are named by strings that are never renamed or
retired. A feature that graduates to always on stays listed, as
`RLMDB_FEATURE_FIXED`. A name the library does not know is
`RLMDB_UNKNOWN_FEATURE`, never `EINVAL`. That includes a name that is
not UTF-8. The only feature today is `split-freelist`, off by default
(see the README).

**The open.** At `mdb_env_open` the features are set in this order:

1. Each feature starts at its default.
2. `RLMDB_FEATURES` applies, if the handle reads the variables.
3. The program's `rlmdb_env_enable_feature` and
   `rlmdb_env_disable_feature` apply, and they win. For a feature, the
   later of the two calls counts.

This happens before any file is touched. An unknown name in the
variable fails the open with `RLMDB_UNKNOWN_FEATURE`. A `-` on a fixed
feature fails it with `RLMDB_FEATURE_IS_FIXED`. The directory is then
left as it was. Enabling a fixed feature does nothing, and disabling one
is `RLMDB_FEATURE_IS_FIXED`.

**`RLMDB_FEATURES`** holds names separated by commas or whitespace, in
any mix. A leading `-` disables. For a name given more than once, the
last entry wins. An empty value or empty entries are nothing.

**`rlmdb_env_feature_enabled`** after the open reports what the open
resolved. Before the open, it reports the defaults and the program's
requests. `RLMDB_FEATURES` is read at the open.

**Argument checks.** A NULL handle, a NULL name or a NULL output is
`EINVAL`. So are `rlmdb_env_enable_feature`, `rlmdb_env_disable_feature`
and `rlmdb_env_read_environment` after the open. The checks come in
this order:

1. the handle,
2. whether it is open (the setters) or the output pointer
   (`rlmdb_env_feature_enabled`),
3. the name.

**Reading the variables.** A handle reads rlmdb's environment variables
at the open: `RLMDB_FEATURES` and the experimental
`RLMDB_DEFAULT_FORMAT`. It does not read them in these cases:

* `rlmdb_env_read_environment(env, 0)` turned that off.
* `RLMDB_IGNORE_ENV` is set to anything but the empty string. Then none
  is read, whatever the program asked. It is the only variable read
  before that decision.
* The process is setuid or setgid. It reads none of them
  (`secure_getenv` semantics: `AT_SECURE` on Linux, `issetugid` on macOS
  and the BSDs).

`mdb_env_get_maxkeysize` before the open follows the same rules. The
Rust API reads none of the variables unless the program asks for it
(`rlmdb::EnvironmentBuilder::read_environment`). The tools read them as
the C API does.

## Write side

The write side behaves as in C, with the same checks in the same order
and the same return codes.

### Write transactions

* `mdb_txn_begin` without `MDB_RDONLY` waits for the environment's
  writer lock, which C processes share. It returns `EACCES` in a
  read-only environment.
* With a `parent`, it begins a nested transaction. It returns `EINVAL`
  for a read-only parent. It returns `MDB_BAD_TXN` in these cases:
  * with `MDB_RDONLY`,
  * when the parent already has a child,
  * when the parent failed,
  * in an environment opened with `MDB_WRITEMAP`.
* While a child is active, the parent is blocked. Its operations return
  `MDB_BAD_TXN`.
* Committing or aborting a parent ends its child first.
* `mdb_txn_abort(NULL)` is a no-op. `mdb_txn_commit(NULL)` is `EINVAL`.

The parent's cursors, and those of further ancestors, work through the
active child, as in C (`mdb_cursor_shadow`):

* `mdb_cursor_txn` returns the child.
* They see and change the child's data, and its changes move them.
* When the child commits, they keep the position they have then.
* When the child aborts, they are put back where they were when it
  began.
* `mdb_cursor_close` ignores them while the child is active.

### Puts

`mdb_put` and `mdb_cursor_put` take all flags:

* `MDB_RESERVE` returns the reserved space in `data->mv_data`. It is
  valid until the next change in the transaction.
* `MDB_NOOVERWRITE` returns the existing data in `data`, together with
  `MDB_KEYEXIST`. For `MDB_DUPSORT` that is the first duplicate.
* `MDB_MULTIPLE` takes the two-element array and stores
  `data[1].mv_size` items. It returns their number in
  `data[1].mv_size`, and advances `data[0].mv_data` to the last item, as
  C does.
* `MDB_CURRENT` replaces the item under the cursor.
* `MDB_APPEND` and `MDB_APPENDDUP` return `MDB_KEYEXIST` for
  out-of-order input.

`mdb_cursor_put` ignores unknown flag bits, as C does.

Keys may be 1..511 bytes long, and so may `MDB_DUPSORT` data. Other
sizes are `MDB_BAD_VALSIZE`. In an LMDB 1.0 environment the limit is
`mdb_env_get_maxkeysize`.

### Deletes and drops

* `mdb_del` with or without `data`, `mdb_cursor_del` with
  `MDB_NODUPDATA` and `mdb_cursor_count` work as in C.
* Other cursors on the same database are moved as C moves them. A cursor
  on a deleted item goes to the next one.
* `mdb_drop(del = 0)` empties a database.
* `mdb_drop(del = 1)` deletes it and closes its handle at once. The
  handle stays closed also if the transaction aborts later, as in C.
* Cursors on a dropped database become unpositioned.

### Database handles and comparison functions

* `mdb_dbi_open` with `MDB_CREATE` in a write transaction creates the
  database. Its handle is usable in that transaction and its children.
  It becomes visible to other transactions when the transaction commits,
  and is closed if it aborts.
* Names are arbitrary bytes, not necessarily UTF-8.
* `mdb_set_compare` and `mdb_set_dupsort` take effect at once. They do
  so also in the calling transaction, as in C's usual `mdb_dbi_open` ->
  `mdb_set_compare` -> `mdb_put` in one transaction.
* They take effect also for the cursors opened before. Such a cursor
  keeps the order of a key's duplicates it was opened with, as in C.

### Failed operations

An operation that fails half-way leaves the transaction unusable. Such
failures are `MDB_MAP_FULL`, `MDB_TXN_FULL`, `MDB_PAGE_FULL` and I/O
errors.

* Later operations return `MDB_BAD_TXN`.
* `mdb_txn_commit` returns `MDB_BAD_TXN`, aborts the transaction and
  frees it.
* A failed child makes its parent fail.

### Cursors of write transactions

* Cursors of a write transaction are closed and freed when the
  transaction ends, unless `mdb_cursor_close` closed them before. As in
  C, do not use or close them afterwards.
* They cannot be renewed (`EINVAL`). Nor can a read cursor be renewed
  onto a write transaction.
* Cursors opened in a nested transaction are closed when it ends.

### Thread rule

A write transaction must be committed or aborted on the thread that
began it, as in C. It holds the writer lock. On some systems that lock
belongs to the thread that took it:

| Platform | Writer lock | Owned by the locking thread |
|---|---|---|
| Linux, FreeBSD, illumos, Solaris | Process-shared robust pthread mutex | Yes |
| Windows | Named mutex | Yes |
| Apple's systems, the other BSDs | Semaphore | No |
| Android | Plain mutex, which any thread may unlock | No |

Other threads that begin a write transaction wait for it. In between,
other threads may use it one at a time (`mdb_put`, `mdb_get`, cursors),
as in C.

C waits for ever after two mistakes. rlmdb refuses them instead. The
library looks at the thread when a top-level write transaction begins
and when it ends. It also looks in the few calls that take the writer
lock for a moment, listed below.

**A second write transaction on one thread.** `mdb_txn_begin` for
writing, with no parent, returns `EDEADLK` on a thread that has a write
transaction of the same handle open.

* C waits for ever. With `MDB_NOLOCK` it returns the open transaction's
  handle again.
* Read-only and nested transactions begin as before.
* Two `MDB_NOLOCK` handles of one file share the writer lock. A write
  transaction in each, on one thread, still waits for ever.

**Other calls that wait for the writer lock, on the thread that holds
it.** These calls also return `EDEADLK` on a thread that has a write
transaction of the same handle open:

* `mdb_env_rollback`.
* `mdb_env_copy`, `mdb_env_copyfd`, `mdb_env_copy2` and `mdb_env_copyfd2`
  without `MDB_CP_COMPACT`. A plain copy holds the writer lock while it
  reads the meta pages.
* `mdb_env_incr_dump` and `mdb_env_incr_dumpfd` of a 1.0 environment.
  They read the meta pages as a plain copy does.

They change nothing and create no file. A prepared transaction still
holds the lock, so the calls are refused until it is committed or
aborted. Other threads wait for the lock and then go on, as in C.

* With a lock file, C waits for ever, except on Windows.
* With `MDB_NOLOCK`, C takes no lock. It copies and dumps. Its rollback
  undoes the snapshot that the open transaction is built on, and the
  commit of that transaction then lands on top of the rolled-back state.
* On Windows, the writer lock of an environment with a lock file is a
  mutex that its owner thread can lock again. C's calls go on there, as
  with `MDB_NOLOCK`. rlmdb's plain copy and dump work there too, and are
  not refused. Its rollback is refused, because it also waits for an
  in-process lock that the open transaction holds.
* A compacting copy takes no lock, in C and in rlmdb. It works on that
  thread.
* `mdb_env_incr_loadfd` returns `EBUSY` while the handle has a write
  transaction open, on any thread.

**A write transaction ended on another thread.** Where the writer lock
belongs to a thread (Linux, FreeBSD, illumos, Solaris, Windows) and the
environment has a lock file, only the thread that began a top-level
write transaction can release its lock. C ends such a transaction on any
thread, but the lock stays held, and the next writer of any process
waits for ever. On another thread:

* `mdb_txn_commit` returns `EPERM`. It ends the transaction without
  committing it, as every failed commit does. The changes are discarded,
  and the handle and its cursors are freed. `lmdb.h` says: "The
  transaction handle is freed". Programs forget it whatever the commit
  returned.

  The writer lock stays held by the thread that began the transaction,
  as in C. That thread's next write transaction in the same handle gets
  `EDEADLK` (above) instead of waiting for ever. Other threads, other
  handles and other processes wait for the lock, as in C, until that
  thread exits. Then the lock reports its dead owner, and the next
  writer takes it over.
* `mdb_txn_prepare` returns `EPERM` and changes nothing. The transaction
  stays open for its own thread. After a failed prepare, C keeps the
  handle for the `mdb_txn_commit` or `mdb_txn_abort` that follows.
* `mdb_txn_abort` cannot return an error, so the process aborts with
  `lmdb: mdb_txn_abort called on another thread than the one that began
  the write transaction (only that thread can release its writer lock);
  aborting`.

On Apple's systems, Android, the other BSDs and with `MDB_NOLOCK`,
another thread may end the transaction, as in C. Nested transactions
hold no lock of their own and end on any thread.

The two codes are named constants in `src/txn.rs`:
`WRITE_TXN_OPEN_ON_THIS_THREAD` and `WRITE_TXN_OF_OTHER_THREAD`. On
Windows `mdb_strerror` gives them the texts they have on Unix, "Resource
deadlock avoided" and "Operation not permitted". It does so also for the
system's error codes with the same numbers, 36 and 1, whose own messages
it gave before.

Read transactions are not bound to a thread (see
[Read transactions and threads](#diff-read-txn-threads)).

## Differences from C LMDB 0.9.37

Everything not listed here behaves as in C. Values returned in
`MDB_val`s point into the memory map or the transaction's dirty pages,
without a copy.

Where a difference comes from a bug of C, the section says what the
caller sees and links to the bug's row in `../KNOWN_C_BUGS.md`. The row
tells the whole story.

The differences are in these groups:

* [Version, headers and formats](#version-headers-and-formats)
* [Opening an environment](#opening-an-environment)
* [Environment flags](#environment-flags)
* [Transactions and threads](#transactions-and-threads)
* [Database handles and sort order](#database-handles-and-sort-order)
* [Cursors](#cursors)
* [Writing](#writing)
* [Callbacks](#callbacks)
* [Two-phase commit and rollback](#two-phase-commit-and-rollback)
* [Incremental backups](#incremental-backups)
* [Invalid arguments](#invalid-arguments)
* [C bugs not ported](#c-bugs-not-ported)

### Version, headers and formats

<a id="diff-version"></a>
#### `mdb_version()`

C reports its header's version: 0, 9, 37 and `MDB_VERSION_STRING`,
`LMDB 0.9.37: (Oct 21, 2026)`. rlmdb reports a version that tells it
from C:

* `librlmdb` reports rlmdb's version and the line of
  `rlmdb_version_string()` (see [Version](#version)).
* The 0.9 stub reports 0, 9, 85 and `LMDB 0.9.85: (rlmdb <version>)`.
* The 1.0 stub, which stands in for C 1.0, reports 1, 0, 85.

#### Other differences of this group

* <a id="diff-formats"></a>**Data-file formats.** C LMDB 0.9 opens only
  0.9 files, and a 1.0 file is `MDB_INVALID`. rlmdb opens LMDB 0.9 and
  1.0 files (see [Data-file formats](#data-file-formats)). New
  environments are 0.9 by default, and 1.0 in the 1.0 stub.
* <a id="diff-headers"></a>**Headers.** C has 0.9.37's `lmdb.h`. rlmdb
  has LMDB 1.0.3's `lmdb.h` and `rlmdb.h`. Programs written for 0.9 may
  keep 0.9's `lmdb.h`.
* <a id="diff-functions"></a>**Functions.** rlmdb also has LMDB 1.0's 13
  more functions and those of `rlmdb.h` (see
  [LMDB 1.0's functions](#lmdb-10s-functions)).
* <a id="diff-strerror-10"></a>**`mdb_strerror` of LMDB 1.0's codes**
  (-30779 .. -30769). C 0.9 says "Invalid error code". rlmdb gives 1.0's
  messages.

### Opening an environment

<a id="diff-open-twice"></a>
#### Opening one environment twice in a process

`mdb_env_open` of an environment that the process has open already
fails with `EBUSY`. C allows it, but it is unsafe there:

* Setting the lock file up again re-initialises the reader table under
  the first handle's readers.
* Closing one handle drops the other's locks.

rlmdb refuses also under another name: a symlink, hard links of the
environment's files, or a bind mount. It refuses before it touches the
lock file.

The exception is `MDB_NOLOCK`. Its handles share one in-process reader
table and writer lock (see
[Several handles and `dlopen`](#several-handles-and-dlopen)).

<a id="diff-lock-file-not-a-lock-file"></a>
#### A lock file that is not one

`mdb_env_open` returns `MDB_INVALID`, and changes nothing, when the lock
file is not a lock file. The lock file is `lock.mdb`, or the `-lock`
file with `MDB_NOSUBDIR`. An example is a symlink to another file. C's
first opener truncates such a file to the size of the reader table and
writes a lock header over it ([row 80](../KNOWN_C_BUGS.md#row-80)).

An empty file is set up as in C. So is a file that starts with the lock
file's magic, of either format, and a file whose header is all zeros.

<a id="diff-maxdbs"></a>
#### `mdb_env_set_maxdbs` with more than 1,048,576

rlmdb returns `EINVAL`. C takes any count, and the environment breaks
above about 35 million databases ([row 54](../KNOWN_C_BUGS.md#row-54)).
The limit is `MAX_DBS_LIMIT` in `rlmdb::consts`. Every transaction
allocates a slot per database.

<a id="diff-maxreaders"></a>
#### `mdb_env_set_maxreaders` with more than 1,048,576

rlmdb returns `EINVAL`. C takes any count. A new lock file holds 64
bytes per slot, so it would be 256 GiB at `(unsigned)-1`
([row 60](../KNOWN_C_BUGS.md#row-60)).

The limit is `MAX_READERS_LIMIT` in `rlmdb::consts`. It makes 64 MiB of
lock file. rlmdb attaches to an existing lock file with a larger table,
with its size, as C does.

#### Other differences of this group

* <a id="diff-open-after-failed-open"></a>**`mdb_env_open` after a
  failed open on the same handle** is allowed. C allows only
  `mdb_env_close` then.
* <a id="diff-set-mapsize"></a>**`mdb_env_set_mapsize` on an open
  environment** works while read transactions are active. They keep
  their old map. C requires that no transaction is active in the
  process. While a write transaction is active, rlmdb returns `EINVAL`,
  as C does.

### Environment flags

<a id="diff-writemap"></a>
#### `MDB_WRITEMAP`

`MDB_WRITEMAP` works as in C, with two differences. rlmdb never
shortens the data file, and it commits environments of small pages.

As in C, dirty pages are pages of a writable map. The meta page is
written through it. Both are synced with `msync`, and with
`MDB_MAPASYNC` asynchronously. The limits of the flag are C's:

* `mdb_env_get_flags` reports it.
* `mdb_env_set_flags` cannot change it (`EINVAL`).
* `MDB_RDONLY` drops it.
* Nested transactions are refused with `MDB_BAD_TXN`. The 1.0 stub
  returns that too, where C 1.0 returns `EINVAL`.

The differences:

* On Unix, C sets the data file to the map size with `ftruncate`, in
  `mdb_env_open` and `mdb_env_set_mapsize`. rlmdb extends the data file
  to the map size, but never shortens it
  ([row 57](../KNOWN_C_BUGS.md#row-57)).
* rlmdb starts the `msync` of the meta page on an OS page, also with
  pages smaller than the OS's. C 1.0 fails there
  ([row 85](../KNOWN_C_BUGS.md#row-85)).

[`MDB_WRITEMAP`](../docs/write-map.md) on the documentation site
explains when to use the flag.

<a id="diff-nolock-readers"></a>
#### Read transactions with `MDB_NOLOCK`

rlmdb tracks read transactions in memory with `MDB_NOLOCK`. Writers of
the process never reuse pages that its readers read. C tracks none
([row 35](../KNOWN_C_BUGS.md#row-35)):

* A write transaction of the same process reuses pages that a live read
  transaction still reads. `lmdb.h` asks the caller to prevent that.
* Writers of different handles are not serialised.

rlmdb keeps one table for all `MDB_NOLOCK` handles of the environment in
the process. These handles also share a writer lock.

The reader information is what C reports:

* `mdb_env_info` gives 0 in `me_numreaders`.
* `mdb_reader_list` prints `(no reader locks)`.
* `mdb_reader_check` clears none.

Other processes remain the caller's job, as in C.
[Running without locks](../docs/locking/nolock.md) explains what that
means for a program.

<a id="diff-prevsnapshot"></a>
#### `MDB_PREVSNAPSHOT`

LMDB 1.0's `MDB_PREVSNAPSHOT` works for both formats in rlmdb (see
[`MDB_PREVSNAPSHOT`](#mdb_prevsnapshot)). C 0.9 does not know the flag
and returns `EINVAL`. rlmdb does not port C 1.0's bugs with the flag:

* **The first commit.** Its txnid stays published. C 1.0 publishes the
  older meta page's txnid, so the commit is invisible and the next one
  overwrites it ([row 67](../KNOWN_C_BUGS.md#row-67)).
* **A read-only handle next to other processes.** It leaves `mti_txnid`
  alone. C 1.0 publishes the older txnid there, and the others' next
  commit overwrites the latest one ([row 68](../KNOWN_C_BUGS.md#row-68)).
* **A plain copy.** It is a copy of the previous snapshot. C 1.0's copy
  keeps the latest commit's meta page but not its pages
  ([row 69](../KNOWN_C_BUGS.md#row-69)).
* **A handle that closes holding the exclusive lock.** That is a
  read-only handle, or a writer without a commit. rlmdb publishes the
  newest txnid first. C 1.0 leaves the older txnid to the processes that
  waited, and their next commit overwrites the latest one
  ([row 70](../KNOWN_C_BUGS.md#row-70)).
* **`mdb_env_rollback` while the flag lasts.** rlmdb does C's rollback
  and then ends the flag. The data file and `mti_txnid` are C's, and the
  handle reports the snapshot that is now the newest. C 1.0 keeps the
  flag. Its handle then reports txnid 0 and an empty main DB until the
  next commit, and without a lock file its next read aborts
  ([row 71](../KNOWN_C_BUGS.md#row-71)).
* **`MDB_NOLOCK`.** An `MDB_NOLOCK` handle with the flag has the file to
  itself in the process until its first commit. A read-only one has it
  until it is closed. Its open returns `EBUSY` while the process has the
  file open, and so do other opens meanwhile. In C 1.0 two `MDB_NOLOCK`
  handles of one file may use it, uncoordinated.

#### Other differences of this group

* <a id="diff-fixedmap"></a>**`MDB_FIXEDMAP` and `MDB_NOMEMINIT`** are
  accepted and ignored. C honours them. `mdb_env_get_flags` reports
  them. A new environment records map address 0
  ([row 9](../KNOWN_C_BUGS.md#row-9)). `mdb_env_info` reports the
  recorded address of an `MDB_FIXEDMAP` environment that C created.

### Transactions and threads

<a id="diff-read-txn-threads"></a>
#### Read transactions and threads

Read transactions always behave as with `MDB_NOTLS`. A thread may have
any number of them. C without `MDB_NOTLS` allows one read transaction per
thread at a time (`MDB_BAD_RSLOT` otherwise) and ties it to its thread.

A read transaction and its cursors may be used from any thread, one call
at a time. They can be handed from one thread to the next, or used with
the program's own lock around the calls. Calls at the same moment are
not supported (see
[Undefined behaviour that remains](#undefined-behaviour-that-remains)).
`MDB_NOTLS` is accepted. This is a superset of C.

<a id="diff-second-write-txn"></a>
#### A second write transaction on one thread

A second write transaction, with no parent, on a thread that has one of
the handle open returns `EDEADLK`. C waits for ever. With `MDB_NOLOCK`
C starts over in the open transaction's handle and returns it again, so
the first transaction's changes are lost. See [Thread rule](#thread-rule).

<a id="diff-writer-lock-calls"></a>
#### Rollback, plain copy and incremental dump inside a write transaction

On a thread that has a write transaction of the handle open,
`mdb_env_rollback`, the copy functions without `MDB_CP_COMPACT` and
`mdb_env_incr_dump`/`mdb_env_incr_dumpfd` return `EDEADLK`. They change
nothing and create no file.

* With a lock file, C waits for ever for the writer lock.
* With `MDB_NOLOCK`, C copies and dumps. `lmdb.h` allows that. rlmdb
  takes an in-process writer lock there, which the open transaction
  holds. C's rollback undoes the snapshot that the open transaction is
  built on, which `lmdb.h` forbids.
* On Windows, with a lock file, C's writer mutex lets its owner lock it
  again. C behaves as with `MDB_NOLOCK`. rlmdb's plain copy and dump work
  there as in C. Only its rollback returns `EDEADLK`.

See [Thread rule](#thread-rule).

<a id="diff-write-txn-other-thread"></a>
#### A write transaction ended on another thread

rlmdb refuses to end a top-level write transaction on another thread
than the one that began it, where the writer lock belongs to the thread
and there is a lock file. C ends the transaction there, but the writer
lock stays held, and the next writer of any process waits for ever.

| Call on another thread | Linux, FreeBSD, illumos, Solaris, Windows | Elsewhere, and with `MDB_NOLOCK` |
|---|---|---|
| `mdb_txn_commit` | `EPERM`, nothing committed | Commits, as in C |
| `mdb_txn_prepare` | `EPERM`, the transaction stays open | Prepares, as in C |
| `mdb_txn_abort` | The process aborts with a message | Aborts, as in C |

After the refused commit, the transaction is gone. The lock stays held
by its thread, whose next write transaction gets `EDEADLK`. With C on
Apple's systems, Android and the other BSDs, ending the transaction on
another thread works. See [Thread rule](#thread-rule).

<a id="diff-thread-exits"></a>
#### A thread that exits with its write transaction open

This is a bug in the program. With rlmdb, every later writer in the same
process waits for ever, on Linux too. Write transactions of one process
are also serialised by an in-process lock, which the abandoned
transaction still holds. Other processes behave as with C.

With C:

* On Linux the writer mutex reports its dead owner (`EOWNERDEAD`). The
  next `mdb_txn_begin` for writing in the same process returns
  `MDB_PANIC`, and the environment is unusable there. Other processes
  recover and go on.
* On macOS every writer waits for ever, because semaphores are not
  robust.

#### Other differences of this group

* <a id="diff-parent-blocked"></a>**A parent transaction while its
  nested child is active.** Every function on the parent returns
  `MDB_BAD_TXN`. `mdb_txn_id`, `mdb_txn_env` and `mdb_txn_flags`
  work. In C most functions return `MDB_BAD_TXN`, but some check the DBI
  first (`EINVAL` for a bad one), and `mdb_dbi_flags`, `mdb_cmp` and
  `mdb_dcmp` still work.
* <a id="diff-parent-other-env"></a>**`mdb_txn_begin` with a parent of
  another environment** returns `EINVAL`. C begins a child that takes
  its records, pages and writer state from the parent, and its limits
  from the other environment.

### Database handles and sort order

* <a id="diff-dbi-published"></a>**Handles of existing databases opened
  in a transaction** are published at once. They stay open when the
  transaction ends, however it ends. In C the first handle of a database
  is private to the transaction that opened it until that transaction
  commits. C closes the handle when the transaction aborts, and when a
  read transaction is reset with `mdb_txn_reset`. Using the handle then
  returns `EINVAL`, and so does `mdb_cursor_renew` of a cursor on it.
  That holds for read and write transactions.

  A program that is to work with both libraries opens its handles in a
  transaction that it commits. A read transaction may be committed for
  this.

  Handles of databases *created* by a write transaction follow C. They
  are published at commit and closed on abort.
* <a id="diff-dbi-closed"></a>**A handle closed while a transaction uses
  it** gives `MDB_BAD_DBI` in that transaction. It does so also when
  another database has got the number of the handle since. In C the
  transaction still reads the old database.
* <a id="diff-dbi-open-main-flags"></a>**`mdb_dbi_open(txn, NULL,
  flags)` in a read transaction** ignores `flags` and keeps the
  comparator. C ORs `flags` into the transaction's copy of the main DB
  record, and resets a custom comparator of the main DB.
* <a id="diff-set-compare-null"></a>**`mdb_set_compare` and
  `mdb_set_dupsort` with NULL** restore the default order. C stores
  NULL and crashes on the next comparison. A process can have at most 64
  distinct comparison functions. Beyond that the functions return
  `ENOMEM`.
* <a id="diff-cmp"></a>**`mdb_cmp` and `mdb_dcmp`** return exactly -1,
  0 or 1 for the built-in orders. C returns the comparator's raw value.
  C functions installed by the program are called directly. For invalid
  arguments rlmdb returns 0.

### Cursors

* <a id="diff-cursor-reset"></a>**A cursor of a reset read
  transaction** is detached by the reset. `lmdb.h` allows only
  `mdb_cursor_renew` and `mdb_cursor_close` there. Other calls return
  `EINVAL`, also after `mdb_txn_renew`, until `mdb_cursor_renew`.
  `mdb_cursor_txn` returns NULL, and `mdb_cursor_dbi` the database
  handle. In C the calls return `MDB_BAD_TXN`, and `mdb_cursor_put`
  `EACCES`. After `mdb_txn_renew` C gives no error, and the cursor
  searches from a page of the old snapshot, which is undefined. C's
  `mdb_cursor_txn` returns the transaction.

  No state is shared between the cursor and the transaction afterwards.
  So one thread may renew the cursor onto another transaction while
  another thread renews or resets the old one.
* <a id="diff-cursor-ended"></a>**A cursor whose read transaction was
  committed or aborted** returns `EINVAL`, except for
  `mdb_cursor_renew` and `mdb_cursor_close`. `mdb_cursor_txn` returns
  NULL. In C this is a use after free.
* <a id="diff-cursor-prepared"></a>**Cursors of a transaction after
  `mdb_txn_prepare`** return `EINVAL`, `mdb_cursor_renew` too.
  `mdb_cursor_close` frees them, and the transaction's end frees those
  still open. C frees them at the prepare, so using them is a use after
  free.

### Writing

<a id="diff-dirty-inputs"></a>
#### Keys and data that point into the transaction's own dirty pages

rlmdb copies such keys and data before the write, so they are always
read intact. C reads them while the page is being changed. That works in
common cases, and gives garbage or a use after free in others.

What is copied:

* keys, up to the environment's maximum key size,
* data up to 16 KiB,
* `MDB_MULTIPLE` arrays up to 32 KiB, which is what `MDB_GET_MULTIPLE`
  returns,
* names given to `mdb_dbi_open` in a write transaction. A 1.0 key of the
  main DB ends with the name's NUL.

In an LMDB 1.0 environment with 64 KiB pages, the limits for data and
arrays are 32 and 64 KiB: half a page and a page.

Larger data must not point into the transaction's pages (see
[Undefined behaviour that remains](#undefined-behaviour-that-remains)).

#### Other differences of this group

* <a id="diff-multiple-fails"></a>**An `MDB_MULTIPLE` put that fails
  after storing some items** sets `data[1].mv_size` to 0 and leaves
  `data[0].mv_data` unchanged. C sets `data[1].mv_size` to the number of
  items stored and advances `data[0].mv_data` to the failing one.
  Failures there leave the transaction unusable anyway.

### Callbacks

<a id="diff-cmp-calls-library"></a>
#### A comparison function that calls the library

A C comparison function may call back into the library with the
transaction being written. Mostly it then gets `EINVAL`. In C it reads
inconsistent state. This includes the main database's comparison
function, which `mdb_txn_commit` calls for the records of named
databases.

Not every such call is caught. Comparison functions must not call the
library (see
[Undefined behaviour that remains](#undefined-behaviour-that-remains)).

<a id="diff-cmp-frees-handle"></a>
#### A comparison function that frees a handle in use

A C comparison function may free a handle that the running operation
uses. In C that is a use after free. In rlmdb the process aborts with a
message for these calls:

* `mdb_txn_abort` or `mdb_txn_commit` of its transaction or an ancestor,
* `mdb_cursor_close` of the cursor.

The message is `lmdb: <function> called on a handle that is in use (by
another thread, or by the operation whose callback made this call) or
already freed; aborting`.

`mdb_txn_reset` there does nothing, and `mdb_txn_renew` returns
`EINVAL`. This is a safety net, not a promise for every call (see
[Undefined behaviour that remains](#undefined-behaviour-that-remains)).

<a id="diff-callback-unwinds"></a>
#### A callback that throws a C++ exception

The callbacks are the comparison functions and the message function of
`mdb_reader_list`. In C an exception unwinds through the library's C
frames, leaving locks held and state half-changed.

In rlmdb the process aborts where the library called the callback,
before any frame is unwound. The callback types are `extern "C-unwind"`,
and every call of one is wrapped in `catch_unwind` (`src/callback.rs`).
The message is:

* after a Rust panic: `rlmdb: <callback> unwound into the library;
  aborting`,
* for a C++ exception: std's `Rust cannot catch foreign exceptions`.

#### Other differences of this group

* <a id="diff-set-assert"></a>**`mdb_env_set_assert`** stores the
  function, which is never called. The Rust core returns errors instead
  of asserting. C calls the function on internal assertion failures.
* <a id="diff-relfunc"></a>**`mdb_set_relfunc` and `mdb_set_relctx`**
  are validated and ignored. C stores them and never calls them.

### Two-phase commit and rollback

<a id="diff-prepare-ended"></a>
#### Commit or abort after a prepare that ended the transaction

An `mdb_txn_prepare` ends the transaction when it had nothing to write
or when the prepare failed. rlmdb's `mdb_txn_commit` and `mdb_txn_abort`
then free the handle:

* `mdb_txn_commit` returns 0 after an empty prepare, since nothing was
  to be written. It returns `MDB_BAD_TXN` after a failed one, as C does.
* A second `mdb_txn_prepare` returns `MDB_BAD_TXN`, as C's does.

C's commit and abort free the environment's preallocated write
transaction. The next `mdb_txn_begin` uses freed memory, and
`mdb_env_close` frees it twice. C's `mdb_txn_commit` returns
`MDB_BAD_TXN` ([row 61](../KNOWN_C_BUGS.md#row-61)).

#### Rollbacks

* <a id="diff-rollback-reader"></a>**`mdb_env_rollback` while a read
  transaction uses the snapshot rolled back** returns
  `MDB_CANT_ROLLBACK` and writes nothing. The slot of a reader that died
  counts too, until `mdb_reader_check` clears it. C rolls back, and the
  next writer overwrites pages the reader still reads. `lmdb.h` forbids
  the situation ([row 63](../KNOWN_C_BUGS.md#row-63)).
* <a id="diff-rollback-twice"></a>**`mdb_env_rollback` twice in a row
  after rolling back an odd txnid.** rlmdb returns `MDB_CANT_ROLLBACK`
  whenever the previous meta page holds no snapshot, as C does after an
  even txnid. C's second call zeroes the other meta page too, and no
  snapshot is left ([row 62](../KNOWN_C_BUGS.md#row-62)).
* <a id="diff-rollback-read-only"></a>**`mdb_env_rollback` of a
  read-only environment** returns `EACCES`, and nothing changes. C fails
  writing (`EBADF`) and marks the environment unusable: `MDB_PANIC` for
  every later transaction.
* <a id="diff-rollback-write-fails"></a>**A rollback that fails to write
  its meta page** writes the old meta page back whole. C writes back
  only the old `mm_txnid` and `mm_last_pg`, over zeroed records, so the
  current snapshot's meta page loses its trees
  ([row 64](../KNOWN_C_BUGS.md#row-64)). Both return `MDB_PANIC`
  afterwards.

### Incremental backups

<a id="diff-incr-load-busy"></a>
#### A load while the environment is in use

`mdb_env_incr_loadfd` returns `EBUSY` while the environment is in use:

* this process has a write transaction, or a read transaction that pins
  a snapshot,
* without a lock file, a reset read transaction of any handle of the
  file,
* a reader of another live process pins a snapshot.

It waits for a writer of another process. Afterwards it publishes the
loaded snapshot in `mti_txnid`.

C loads under them, without a lock, though `lmdb.h` forbids it. It
leaves `mti_txnid` as it was, so the loading handle's next transaction
mixes the old txnid with the loaded meta pages
([row 65](../KNOWN_C_BUGS.md#row-65)).

<a id="diff-incr-load-interrupted"></a>
#### A load that stops early

When `mdb_env_incr_loadfd` stops early, by an error or a crash, the
base's meta pages stay intact. In C the meta pages come first in a dump
and are written first, unsynced. An interrupted load then leaves meta
pages that name pages never written ([row 65](../KNOWN_C_BUGS.md#row-65)).

rlmdb holds each dump's meta pages back until its data pages are written
and synced. Then it writes and syncs them. The base snapshot stays
intact too if the dump spans at most two commits. A third may reuse
pages that the base tree names.

A stream cut at a record boundary cannot be detected in C's format. So
load onto a copy that can be thrown away, or keep the base. Loading the
same dump again completes an interrupted load.

<a id="diff-incr-load-malformed"></a>
#### A load of a cut or malformed dump

`mdb_env_incr_loadfd` returns an error for a cut or malformed dump:

* `EIO` for an input that ends inside a page,
* the error of a read that fails,
* `MDB_CORRUPTED` for `mp_pages` 0,
* `MDB_CORRUPTED` for a page past the largest of the map size, the
  file's size and the map size of the dump's meta pages.

C reports success at a short header read, at a read error and for an
unusable descriptor. A pipe that delivers a header in two pieces thus
gives half a restore. C loops for ever when the input ends inside a
page, overruns its buffer for `mp_pages` 0, and writes pages wherever
their number says ([row 66](../KNOWN_C_BUGS.md#row-66)).

<a id="diff-incr-dump-stale"></a>
#### A dump after an overflow run was freed and partly reused

`mdb_env_incr_dumpfd` dumps every page of the snapshot written since
`txnid`, and returns no error. C 1.0 loads such a dump to the source.
Elsewhere the dump has C's bytes.

C 1.0 steps from header to header through free pages, and takes stale
bytes there for page headers ([row 72](../KNOWN_C_BUGS.md#row-72)). It
then dumps the old value's bytes as pages, steps over live pages, or
fails. It can fail with `EFAULT`, with `SIGBUS` on a page past the
file's end, or loop for ever.

rlmdb looks at every page position. It takes a page for a record only
if two things hold:

* its header names its own position,
* its `mp_txnid` is above `txnid` and up to the snapshot's, meta pages
  too.

It takes an overflow run only if the run ends by the snapshot's end and
the file's.

A short write of a meta page is retried. C takes it for a whole one
([row 73](../KNOWN_C_BUGS.md#row-73)).

#### Other differences of this group

* <a id="diff-incr-dump-nosubdir"></a>**`mdb_env_incr_dump`** leaves the
  handle's flags as they were. The path names the file. C sets
  `MDB_NOSUBDIR` in the handle's flags for good
  ([row 74](../KNOWN_C_BUGS.md#row-74)).

### Invalid arguments

<a id="diff-val-size"></a>
#### An `MDB_val` whose size is larger than its buffer

A put refuses the same sizes as C, with `MDB_BAD_VALSIZE`, without
reading the bytes. It does so also for a NULL `mv_data`. C refuses these
sizes after its other checks:

* an empty key,
* a key above the maximum key size,
* data above 4 GiB - 1 (`MAXDATASIZE`), or with `MDB_DUPSORT` above the
  maximum key size.

Elsewhere C reads the bytes.

rlmdb makes the checks in C's order, with one exception. It refuses data
above `MAXDATASIZE` with a NULL `mv_data` or a size above `isize::MAX`
before the checks of the database handle, the flags and the
transaction's state. A put that is also wrong in one of these ways then
returns `MDB_BAD_VALSIZE`, where C returns `EINVAL` or `MDB_BAD_TXN`. A
transaction with an active child is still refused first.

Data of an `MDB_DUPSORT` database up to half a page is copied before it
is refused (see [Keys and data that point into the transaction's own
dirty pages](#diff-dirty-inputs)).

No buffer can have a size above `isize::MAX`. Such a size gives
`EINVAL` where nothing refuses it: in `mdb_get`, `mdb_del`,
`mdb_cursor_get`, and `mdb_cursor_put` with an `MDB_MULTIPLE` array of
more than `isize::MAX` bytes. `mdb_cmp` and `mdb_dcmp` return 0.

<a id="diff-null"></a>
#### NULL handles and outputs

Where C would crash on a NULL handle or output, rlmdb returns `EINVAL`.
Functions without an error result return 0 or NULL. Examples are
`mdb_txn_begin(NULL, …)`, `mdb_dbi_open(…, NULL)`,
`mdb_cursor_put(…, NULL data, …)`, `mdb_env_copy2(NULL, …)`,
`mdb_cursor_dbi(NULL)` and `mdb_env_stat` before the open.

### C bugs not ported

`../KNOWN_C_BUGS.md` lists every C bug that rlmdb does not port. These
are visible through the C API:

* [Rows 4–6](../KNOWN_C_BUGS.md#row-4) and [8](../KNOWN_C_BUGS.md#row-8):
  `mdb_cursor_get` and `mdb_cursor_count` on cursors left past the end.
* [Row 12](../KNOWN_C_BUGS.md#row-12): `MDB_DUPFIXED` items of another
  size get `MDB_BAD_VALSIZE`.
* [Row 13](../KNOWN_C_BUGS.md#row-13): `MDB_CURRENT` on a cursor not on
  an item gets `MDB_NOTFOUND`.
* [Row 14](../KNOWN_C_BUGS.md#row-14): stale duplicate counts of other
  cursors.
* [Row 59](../KNOWN_C_BUGS.md#row-59): moves after a failed `MDB_SET`
  into the duplicates of the key the cursor was left on. rlmdb reads
  them from the node, with the key's count.
* [Row 15](../KNOWN_C_BUGS.md#row-15): `MDB_CURRENT` growing a duplicate
  on a full sub-page.
* [Row 38](../KNOWN_C_BUGS.md#row-38): `MDB_CURRENT` with a key's only
  `MDB_DUPSORT` item, too big for a node. The item is deleted and
  inserted, and other cursors on it move on.
* [Row 56](../KNOWN_C_BUGS.md#row-56): `MDB_CURRENT` with a duplicate
  that C would leave in the wrong leaf of a sub-DB. The item is deleted
  and inserted, and other cursors on it move on.
* [Row 58](../KNOWN_C_BUGS.md#row-58): `MDB_CURRENT` with a key other
  than the cursor's. The cursor's key is kept, for data of every size.
* [Row 16](../KNOWN_C_BUGS.md#row-16): `MDB_RESERVE` on `MDB_DUPSORT`
  gets `EINVAL`.
* [Row 17](../KNOWN_C_BUGS.md#row-17): `MDB_DUPFIXED` without
  `MDB_DUPSORT` gets `MDB_INCOMPATIBLE` on writes.
* [Row 48](../KNOWN_C_BUGS.md#row-48): a 0.9 file of pages below 2 KiB
  gets `MDB_INVALID` from `mdb_env_open`.
* [Row 49](../KNOWN_C_BUGS.md#row-49): a snapshot whose last page is
  below the meta pages gets `MDB_CORRUPTED` from `mdb_txn_begin`.
* [Row 50](../KNOWN_C_BUGS.md#row-50): trees whose branch pages share
  children get `MDB_CORRUPTED` from `mdb_cursor_get`, `mdb_put` and
  `mdb_drop`. A free list that names a page twice gets it from
  `mdb_txn_commit`.

## Undefined behaviour that remains

These are the rules of `lmdb.h` whose violation is undefined behaviour
in C. They stay undefined here, because the library cannot detect them
cheaply. The safe Rust core cannot be used to break them.

[What happens when a program misuses the C API](../docs/c-api/mistakes.md)
on the documentation site shows the common mistakes side by side with C.

### Handles

* **Using a handle after it was freed.** That is:
  * `mdb_env_close` while transactions or cursors of the environment are
    alive, or from a callback,
  * any call on a closed environment,
  * closing a handle twice,
  * using or closing a cursor of a write transaction after the
    transaction ended, since it is freed with it,
  * using a transaction after `mdb_txn_commit` or `mdb_txn_abort`.

  Such a call may crash the process or go unnoticed. It may also abort
  the process with the message `lmdb: <function> called on a handle that
  is in use (…) or already freed; aborting`. That message is chance
  here, not a check: the library read freed memory that happened to
  look like a handle in use.
* **Handles inherited through `fork()`.** `lmdb.h` says: "Use an
  MDB_env* in the process which opened it, not after fork()".
  * A child may close an inherited environment with `mdb_env_close`. As
    in C, that clears only its own reader slots, so the parent's read
    transactions keep their snapshots.
  * The child can then open the environment again as its own. Without
    the close, that open returns `EBUSY`. C opens it a second time.
  * Everything else a child does with inherited handles is not
    supported. In particular, a child that ends or resets an inherited
    read transaction releases the parent's reader slot, as in C. The
    parent's snapshot is then no longer protected from writers.

### Threads

* **Using one transaction or its cursors from two threads at the same
  time**, without a lock of the program around the calls. This holds for
  read-only transactions too. C LMDB happens to survive plain reads that
  way. rlmdb returns `EINVAL` from some of the calls, and may abort the
  process.

  Ending a transaction or closing a cursor while another thread uses it
  may abort the process with the message `lmdb: <function> called on a
  handle that is in use (by another thread, …) or already freed;
  aborting`.

  One call at a time, a read transaction may move between threads (see
  [Read transactions and threads](#diff-read-txn-threads)).
* **Ending a write transaction on another thread than the one that began
  it, where the library lets it.** That is Apple's systems, Android, the
  other BSDs and `MDB_NOLOCK` (see [Thread rule](#thread-rule)). It
  works there as in C, but `lmdb.h` forbids it.

### Comparison functions and other callbacks

* **A comparison function that calls the library.** Most such calls
  return `EINVAL` or end in the abort with the "handle in use" message
  (see [Callbacks](#callbacks)). That is not promised for every call:
  * `mdb_dbi_open` can wait for ever when the main database's comparison
    function calls back into the library.
  * `mdb_cursor_renew` from a comparison function ends in a Rust panic
    and an abort.
* **A callback that leaves the library with `longjmp`.** It skips Rust
  frames.

### Values

* **Data larger than 16 KiB that points into the transaction's own dirty
  pages**, passed to `mdb_put` or `mdb_cursor_put`. Such data is a value
  read earlier in the same write transaction. The limit is half of 1.0's
  64 KiB page in such an environment. The put may free those pages while
  it copies the data, as C does.
* **Reading an `MDB_val` after it is no longer valid.** A value returned
  by a write transaction is valid until the next change in it. A value
  returned by a read transaction is valid until the transaction ends.

### The files

* **Another program truncating or rewriting the data file in place**,
  outside the LMDB protocol, while it is mapped. Pages of a live snapshot
  are read without copying. A shrunken file raises `SIGBUS`, as in C.
* **Damage that makes writers reuse pages that a reader still sees.**
  There are three kinds:
  * a free list in the data file that lists a page still in use,
  * a lock file into which another program wrote a too-high `mti_txnid`,
    or in which it cleared the slot of a live reader,
  * a data file in which two trees, or two places of one tree, reference
    the same page.

  The writer, C's or this one, then rewrites such a page. Values that a
  read transaction returned change under it.

  A shared page gets there like this. A writer that changes the page
  through one reference frees it. Later it is reused, while the other
  reference, and a reader using it, still point at it. Finding that
  would take a walk of the whole database before every write. So it is
  not checked, as in C.

  This is the one case where a damaged file reaches the Rust core's
  guarantees too. Every access stays bounds-checked. So the result is
  wrong data or `MDB_CORRUPTED`, never an access outside the map. But
  formally a value that changes under a live Rust reference is undefined
  behaviour (`os::DataMap` in `rlmdb`).

  Free-list records that name meta pages or pages past the end are
  refused. Other lock-file damage only yields errors
  (`rlmdb/tests/robust_lockfile.rs`).
* **With `MDB_WRITEMAP`**, the same damage can make this process's own
  writer take a page that its own read transactions read. It then writes
  the page through the map, as C does. The write transaction itself
  never has two views of one page:
  * The page it copies from is never its copy target.
  * Its dirty list refuses a page or overflow run that overlaps one it
    has (`MDB_CORRUPTED`). C would write both through the same memory.
* **Another process writing an `MDB_NOLOCK` environment while this one
  reads or writes it.** `MDB_NOLOCK` drops every cross-process lock, and
  `lmdb.h` leaves keeping processes apart to the caller. This process's
  read transactions are tracked in memory, so its own writers keep their
  pages. But a writer in another process does not know them and may
  rewrite them, with the consequences of the previous items. The same
  holds for another copy of the library in this process (see
  [Several handles and `dlopen`](#several-handles-and-dlopen)).

## Several handles and `dlopen`

Any number of `MDB_env` handles may have one environment open with
`MDB_NOLOCK`. They may be read-only or read-write, each with its own map
and settings. They may be opened, used and closed from any threads. An
example is a program that runs several embedded interpreters in threads,
each with one handle, and each loading the library through its binding
with `dlopen`.

Within one copy of the library, these handles share one reader table and
one writer lock per data file:

* The data file is identified by device and inode. So symlinks, an
  `MDB_NOSUBDIR` path to the data file and hard links are the same file.
* Writers of all handles are serialised.
* No writer reuses a page that a read transaction of another handle
  still reads.
* The shared state exists while one of the handles is open.

With a lock file, the rule is C's: `EBUSY` (see
[Opening one environment twice](#diff-open-twice)). A handle with a lock
file and an `MDB_NOLOCK` handle of one file refuse each other.
[Running without locks](../docs/locking/nolock.md) explains what
`MDB_NOLOCK` means for a program.

`dlopen` of the library any number of times, with `RTLD_LOCAL` or
`RTLD_GLOBAL`, returns the one loaded copy. So all handles share that
state.

A program can contain separate copies of the library. Examples are the
static `librlmdb.a` linked into several modules, `librlmdb` and a stub
loaded side by side, or `dlmopen` namespaces. It then has one registry
per copy. Each copy coordinates only its own handles, as separate C
libraries coordinate nothing. Read-only handles are unaffected, since
nothing writes. A copy that writes must be the only user of the file, as
with C `MDB_NOLOCK`.

`dlclose` does not unload the Rust library:

* On Linux it is linked with `-z nodelete`.
* On macOS dyld never unloads an image with thread-local variables,
  which Rust's standard library has.

A later `dlopen` returns the loaded copy, with its state: the registry,
and the strings that `mdb_strerror` and `rlmdb_version` return. The C
library is unloaded by its last `dlclose`. `tests/capi_dlopen.rs` checks
both.

## Known gaps

None. `tests/c/capi_write.c` and `tests/c/capi_read.c` keep the `GAP()`
macro for C behaviour that the Rust library does not have yet. The Rust
build prints such a gap, and fails once it behaves like C, so this
section stays accurate.

## Acceptance: upstream programs against the Rust library

`tests/mtest.rs` builds the unmodified upstream programs twice, against
the C library and against the Rust `librlmdb.a`. Its documentation and
`tests/c/mtest_shim.h` say how they are built and seeded.

* **`mtest.c` .. `mtest6.c`.** Each program, against either library,
  exits 0 with nothing on stderr and the **same stdout**, pointer values
  aside. The environments they leave are **identical as far as the C
  tools can tell**. C `mdb_stat -e -f -ff -a` shows depths, page counts,
  entries and the free list page by page. It and C `mdb_dump -a` print
  the same, apart from the recorded `MDB_FIXEDMAP` address: C records
  it, Rust writes 0. The C peer's page audit (`check-freelist`) passes
  on both. The Rust-linked `mdb_stat` and `mdb_dump` read the
  Rust-written files exactly as the C ones do.
* **`mdb_load.c` and `mdb_dump.c`.** A dump with every kind of database
  is loaded by the C and by the Rust-linked `mdb_load`. Both give
  page for page the same environment. The Rust-linked `mdb_dump` of the
  C-loaded one, and the C `mdb_dump` of the Rust-loaded one, equal the C
  reference, also per database and with `-p`. A dump and load round
  trip through the Rust tools reproduces the data.
* **`mdb_copy.c`**, plain and `-c`, linked against Rust, of an `mtest3`
  environment with free pages and of the loaded one. The C tools see the
  same copy as of the C-linked `mdb_copy`, and the source's data.
* **LMDB 1.0's `mtest.c` .. `mtest5.c`** (`../tests/lmdb-c/1.0`). They
  are built with 1.0's `lmdb.h` against C LMDB 1.0 and against the 1.0
  stub `liblmdb10.a`, as a program built for C 1.0 would be. Both exit 0
  with nothing on stderr and the same stdout. The stub creates LMDB 1.0
  files without being asked. C 1.0's `mdb_stat -e -f -ff -a` and
  `mdb_dump` see the same environments, the map address aside. The same
  tools linked against the stub read the stub's file as C 1.0's do. C
  1.0 reports its own map address where the file records none
  (`../KNOWN_C_BUGS.md`, LMDB 1.0 section).

## Tests

```sh
cargo test -p rlmdb-capi                         # macOS / host
scripts/linux-test.sh test -p rlmdb-capi         # Linux in Docker
scripts/sanitizer-test.sh                        # Linux in Docker, under ASan and TSan
WINDOWS_HOST=<ssh host> scripts/windows-test.sh cargo test -p rlmdb-capi
```

The tests compile C programs at test time with the `cc` crate. They
build each program against the C library, built from
`../tests/lmdb-c/0.9` or, for LMDB 1.0's API, from `../tests/lmdb-c/1.0`.
That is the oracle. They build it also against the Rust `librlmdb.a`, or
the 1.0 stub `liblmdb10.a`. The three artifact packages are
dev-dependencies of this crate, so cargo builds them for the tests.
`tests/common/mod.rs` says which headers each build uses (`Lib`), and
where each test process puts its files.

`scripts/sanitizer-test.sh` runs these tests with the Rust code built
with AddressSanitizer, and then with ThreadSanitizer, in the Linux
container, as the nightly CI does. A report from any process fails the
run. The C code is not instrumented. The header of the script, and that
of `scripts/linux-test.sh` (`LINUX_TEST_SANITIZER`), say more.

Each test file has a documentation comment that says what it runs and
how. What each one proves:

### C as the oracle

* `tests/mtest.rs`: the acceptance tests above.
* `tests/tools.rs`: the unchanged `mdb_stat.c` and `mdb_dump.c`, linked
  against either library, print byte for byte the same for every option.
  Stdout, stderr and the exit status are compared.
* `tests/capi_read.rs`: every read-side function behaves as in C 0.9,
  with the same error codes.
* `tests/capi_write.rs`: every write-side function behaves as in C 0.9,
  with the same error codes. The traces of both builds are identical,
  and every environment left behind passes the C peer's page audit.
  `DIFFERS()` checks a difference documented above against both
  libraries. `DEVIATION()` checks, in the Rust build only, a deliberate
  difference where C would corrupt data.
* `tests/capi_valsize.rs`: a put refuses sizes far beyond their buffer,
  up to `SIZE_MAX`, and values without a buffer, as C 0.9 and 1.0 do.
  The transaction stays usable.
* `tests/capi_nolock.rs`: with `MDB_NOLOCK`, the Rust library keeps the
  pages of live read transactions, also across two handles, where C
  reuses them. The reader information is what C reports.
* `tests/capi_writemap.rs`: `MDB_WRITEMAP` behaves as in C 0.9 and 1.0
  through the API. With the flag the data file is as long as C's, and
  the compacting copies equal those written without it.
* `tests/capi_v10.rs`: LMDB 1.0's 13 functions behave as in C 1.0. The
  incremental dumps are C 1.0's bytes, and the encryption and
  checksum setters return `ENOTSUP` after C 1.0's argument checks.
* `tests/capi_2pc.rs`: two-phase commit behaves as in C 1.0, and leaves
  C 1.0's files byte for byte, the files between the phases included.
  rlmdb's own results are checked where C 1.0 crashes or breaks the
  environment.
* `tests/capi_prevsnapshot.rs`: `MDB_PREVSNAPSHOT` behaves as in C 1.0,
  except for the bugs that rlmdb does not port (rows 67 to 71). The
  files of a commit on the previous snapshot are C 1.0's byte for byte.
* `tests/capi_fork.rs`: a forked child that closes the inherited
  environment and opens it again works as with C 0.9 and 1.0. The
  parent's read transaction keeps its snapshot.
* `tests/capi_unsorted_main.rs`: an abort of a nested transaction, and
  the creation of a database, in a main DB out of order leave the data
  files of C byte for byte, but for unused space in one of them.
* `tests/capi_dlopen.rs`: threads that each `dlopen` the library and
  open one environment `MDB_RDONLY | MDB_NOLOCK` trace the same with C
  and Rust. The Rust library stays loaded after `dlclose`.
* `tests/concurrency.rs`: a reader's snapshots stay identical byte for
  byte, at the same addresses, while writers of other processes commit.
  `MDB_MAP_RESIZED` is reported and recovered from as in C. Readers and
  writers are linked against either library, in every combination.
* `tests/cross_process.rs`: C and Rust writer loops share one
  environment without lost updates, next to C and Rust reader loops that
  check every snapshot. A nested-transaction test written through one
  library is checked through the other.

### rlmdb only

These cover what C does not have, or where C's result is undefined.

* `tests/capi_misuse.rs`: each case of misuse gives the result that its
  table pins, on 0.9 and 1.0 environments. Where C 0.9 does not crash,
  its result is checked too. Cases whose result is undefined, or that
  show a known defect, are in the table with the reason but not run.
* `tests/capi_txn_threads.rs`: the [Thread rule](#thread-rule), on 0.9
  and 1.0 environments, with and without `MDB_NOLOCK`. `capi_misuse.rs`
  has `mdb_txn_abort` on the wrong thread.
* `tests/robust_capi.rs`: detached read cursors, a parent of another
  environment, and comparison functions that call the library, free a
  handle in use or unwind.
* `tests/capi_alias.rs`: a second open of an open environment, through
  hard links, fails with `EBUSY`, and the open handle stays as it was.
* `tests/capi_limits.rs`: `mdb_env_set_maxdbs` and
  `mdb_env_set_maxreaders` beyond the limits return `EINVAL`.
* `tests/capi_format.rs`: the format functions of `rlmdb.h`, the 1.0
  constants and 1.0 environments of 1, 4 and 64 KiB pages.
  `../interop/tests/capi10.rs` checks that C 1.0 reads and writes what
  the C API writes.
* `tests/capi_features.rs`: the feature functions of `rlmdb.h` and the
  environment variables.
* `tests/capi_version.rs`: `rlmdb_version`, `rlmdb_version_string` and
  `mdb_version` of `librlmdb`, with either `lmdb.h` and as C++.

### Libraries, headers and installation

* `tests/capi_artifacts.rs`: each of the three shared libraries exports
  exactly the functions of both `lmdb.h` versions and of `rlmdb.h`. Each
  reports its version and creates new environments in its own format.
  The SONAMEs, `DF_1_NODELETE` and the macOS install names are checked.
* `tests/capi_headers.rs`: `rlmdb.h` compiles with warnings as errors,
  as C and as C++, after either `lmdb.h` and alone. `src/version.rs`
  checks that `include/lmdb.h` is `../tests/lmdb-c/1.0/lmdb.h` after its
  comment.
* `tests/install.rs` (Unix): `scripts/install-libs.sh` installs the
  documented layout into a `DESTDIR`. On Linux and macOS, a program built
  with `-lrlmdb` runs on the installed `librlmdb`. Programs linked against
  a shared C LMDB 0.9 and 1.0 run on the stubs, as
  [Running a program on a stub](#running-a-program-on-a-stub) describes.
  The test also installs under a prefix of more than 400 characters,
  which must fit the Mach-O header's padding on macOS. `--from` a
  directory with only `librlmdb` installs nothing.

## Design notes

* `MDB_env`, `MDB_txn` and `MDB_cursor` are Rust structs allocated with
  `Box` and handed to C as pointers (`src/handles.rs`).
* `src/erased.rs` is the one place where lifetimes are erased.
  `RoTxn<'env>`, `RoCursor<'txn>` and `RwTxn<'env>`, also a nested
  `RwTxn<'parent>`, are stored as `'static` in heap handles. That relies
  on the C rules:
  * the environment outlives transactions,
  * cursors are dropped before their read transaction ends,
  * a parent is not used while its child lives.
* C read-only transactions do not own their cursors. Here each
  transaction keeps a list of the cursors bound to it. It detaches them
  before it resets or ends: it drops their Rust state and forgets them.
  The C handles stay valid for `mdb_cursor_renew` and
  `mdb_cursor_close`.
* Cursors of write transactions are the core's tracked cursor handles
  (`CursorId`). Every change in the transaction adjusts them, as C
  adjusts `mt_cursors`. The transaction frees their C handles when it
  ends.
* While a nested transaction is active, its parent's state is lent to
  it: the core's child borrows the parent. The parent's `MDB_txn`
  refuses every access until the child has ended.
* C comparison functions are adapted through a table of 64 trampolines,
  keyed by the C function pointer (`src/cmp.rs`). The core takes plain
  `fn(&[u8], &[u8]) -> Ordering` comparators, which cannot carry a
  pointer.
* `mdb_cmp` and `mdb_dcmp` call the C function behind the trampoline
  that the core keeps for the handle. So they follow the handle as the
  core does. The function is gone when the handle is closed, and back
  when a nested transaction's abort reopens it.
