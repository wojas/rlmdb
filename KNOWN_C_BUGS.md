# Known bugs and quirks in C LMDB, and what rlmdb does

This file lists the bugs and quirks of C LMDB 0.9.37 that rlmdb knows of.
For each one it says what rlmdb does instead. The last section,
[LMDB 1.0](#lmdb-10), lists what differs in LMDB 1.0.3.

The policy is in `DESIGN.md`. Plain bugs are not reimplemented. But every
deviation must keep C and Rust processes interoperable on the same
environment. Each entry therefore says whether it touches state on disk
or in the lock file.

## How to read this file

* The [overview](#overview) is a table with one short line for each
  entry. The number of an entry links to its details.
* The [details](#details) have one section for each entry. Every section
  has the same four parts: where the behaviour is in C, what C does, what
  rlmdb does, and the impact on interoperability.
* An entry is called a row. Cite one as `KNOWN_C_BUGS.md row 12`, and
  link to it as `KNOWN_C_BUGS.md#row-12`.
* **Ported** marks behaviour of C that rlmdb copies on purpose.
* The entries describe upstream C. Where the tests need a working C side,
  the vendored C sources carry a patch (`tests/lmdb-c/patches/`), and the
  entry names it.

A new entry gets the next number, a line in the overview and a section
in the details. Keep the line in the overview to 150 characters, and
leave the rest to the section.

## Overview

| # | Where in C | What C does | What rlmdb does | Interop impact |
|---|---|---|---|---|
| [1](#row-1) | `mdb_load` | Drops the flags of the first database in a dump header. | Keeps them. | None |
| [2](#row-2) | `mdb_stat -r` | Exits with 1 on success with glibc and on macOS. | Exits with 0. | None |
| [3](#row-3) | Callers of `mdb.c` | Read keys, which are not NUL-terminated, past the end of the map. | Slices with checked bounds. | None |
| [4](#row-4) | `mdb_cursor_next` | `MDB_NEXT` after a failed `MDB_SET` can return a garbage item. | Moves to the next item. | None |
| [5](#row-5) | `mdb_cursor_count` | The count is undefined when the cursor is not on an item. | `MDB_NOTFOUND`. | None |
| [6](#row-6) | `mdb_cursor_open` | A move can search an uninitialised sub-cursor. | The sub-cursor starts empty. | None |
| [7](#row-7) | Integer comparators | Read outside keys of the wrong size. | **Ported** where C is deterministic. | Sort order is shared state |
| [8](#row-8) | `MDB_GET_MULTIPLE` | Returns success and leaves `data` untouched when the key has one item. | Success with empty data. | None |
| [9](#row-9) | `mtest` with `MDB_FIXEDMAP` | Cannot reopen when the recorded address is taken. | Records address 0. | None |
| [10](#row-10) | `mtest6.c` | Calls `mdb_dkey()`, which only debug builds define. | The tests build it with a shim. | None |
| [11](#row-11) | `mdb_freelist_save`, `mdb_txn_commit` | After a new root, a split can insert into the wrong page. | Tracks these cursors. | None |
| [12](#row-12) | `mdb_node_add` on `MDB_DUPFIXED` | Stores a duplicate of another size with the wrong size. | `MDB_BAD_VALSIZE`. | None |
| [13](#row-13) | `MDB_CURRENT` put | Off an item, asserts, returns garbage or overwrites memory. | `MDB_NOTFOUND`. | None |
| [14](#row-14) | Sub-cursor record `mx_db` | A stale record can corrupt counts and lose data. | Re-reads the record. | Other cursors' counts differ |
| [15](#row-15) | `MDB_CURRENT` put in a sub-page | A longer item in a full sub-page is lost. | Deletes, then inserts. | None |
| [16](#row-16) | `MDB_RESERVE` on `MDB_DUPSORT` | Sorts the reserved, uninitialised space as a duplicate. | `EINVAL`. | None |
| [17](#row-17) | `MDB_DUPFIXED` without `MDB_DUPSORT` | A put writes past the end of the page. | Puts fail with `MDB_INCOMPATIBLE`. | None |
| [18](#row-18) | Sub-cursor after a delete | Can keep the old key's duplicate position. | Is on the first duplicate. | None |
| [19](#row-19) | `mdb_dbi_open`, aborts | Stale handles after an abort, lost changes after a reopen. | Avoids both. | This process only |
| [20](#row-20) | `mdb_drop` in a nested transaction | The handle stays closed after the child aborts. | Reopens it for the parent. | None |
| [21](#row-21) | `mdb_drop` on the main DB | Leaks the pages of the named databases. | **Ported** for 0.9 files. | Free list is shared state |
| [22](#row-22) | `mdb_page_spill`, nested | A child of a parent with a full dirty list can fail. | **Ported**. | Keeps C's free list |
| [23](#row-23) | `mdb_load` | `format=print` stays in effect for all later databases. | Applies it only to its own database. | None |
| [24](#row-24) | `mdb_load` | A malformed header line can give a warning instead of an error. | Parses only the line. | None |
| [25](#row-25) | `mdb_load` line reading | Mangles lines with NUL bytes and header lines over 4 KiB. | Reads each line whole. | None |
| [26](#row-26) | `mdb_load -a` | Loads a later named database with the wrong order. | Restores the default comparator per database. | None |
| [27](#row-27) | `MDB_GET_MULTIPLE` | Can return the previous key's duplicates. | Fetches only for a node with duplicates. | None |
| [28](#row-28) | `C_EOF` | A cursor at the end stays there after items are added after it. | `C_EOF` is only a hint. | None |
| [29](#row-29) | `mdb_cursor_del0` | After a delete, `MDB_NEXT` can repeat the current item. | Marks only the cursors that moved. | None |
| [30](#row-30) | `MDB_MULTIPLE` | Stops a batch, reporting success, at an item equal to the stored one. | Counts it as written and goes on. | None |
| [31](#row-31) | `mdb_txn_renew0` | A delayed reader can see newer data under an older ID. | Re-checks `mti_txnid`. | None on the files |
| [32](#row-32) | 1.0 `MDB_APPENDDUP` | Can read out of bounds when an item opens a sub-DB. | Appends at index 0. | None when C succeeds |
| [33](#row-33) | `mdb_page_search` | In 1.0, a cursor emptied by a delete can search a stale buffer. | Searches from the root. | None |
| [34](#row-34) | 1.0 `mdb_env_set_pagesize` | Copies of pages below the disk's block size can fail. | Copies any page size. | None on the files |
| [35](#row-35) | `MDB_NOLOCK` | Reuses pages that a reader in the same process still reads. | Tracks the readers in memory. | None on the lock file |
| [36](#row-36) | `mdb_page_split` on the root | In a tree of 32 levels, writes past the cursor stack. | `MDB_CURSOR_FULL`. | None |
| [37](#row-37) | 1.0 `mdb_node_add` | Asserts on a 64 KiB page of 1-byte items. | Does what the `-DNDEBUG` build does. | None |
| [38](#row-38) | `MDB_CURRENT` on a single duplicate | Can corrupt an item too big for a node. | Never writes that state. | rlmdb repairs the file |
| [39](#row-39) | `MDB_Invalidate` on OpenBSD | Can leave stale pages in the map with small pages. | Widens to whole OS pages. | None on the files |
| [40](#row-40) | `mdb_mutex_failed` | The repair trusts a damaged meta page. | `MDB_CORRUPTED`. | Later writes fail on a damaged file |
| [41](#row-41) | `mdb_env_write_meta` on macOS | A failed sync leaves the meta page of that commit. | Restores the old txnid. | None on sound files |
| [42](#row-42) | `mdb_reader_pid` on Windows | Can keep the slot of a dead reader. | An exited process is dead at once. | None on the files |
| [43](#row-43) | `mdb_env_setup_locks` on Windows | Truncates lock-file sizes of 2 GiB or more. | Uses 64 bits. | None on usable environments |
| [44](#row-44) | `mdb_env_cwalk` | Copying a damaged tree can write pages exponentially often. | `MDB_CORRUPTED`. | None |
| [45](#row-45) | `mdb_txn_renew0`, read-only | Can read a commit that was never published. | Reads the published snapshot. | None on the files |
| [46](#row-46) | 1.0 SysV semaphores | Can take over another program's semaphore set. | `EEXIST`. | Some opens fail |
| [47](#row-47) | `mdb_env_setup_locks` | An open can fail while the last user closes. | Retries. | None on the files |
| [48](#row-48) | `mdb_env_open2` | Opens 0.9 files with pages too small for the largest key. | Refuses them. | Only files no 0.9 writer creates |
| [49](#row-49) | `mdb_txn_renew0` | A bad last page number lets a writer overwrite a meta page. | `MDB_CORRUPTED`. | None on sound files |
| [50](#row-50) | Tree walks, `mdb_drop` | Shared children are walked exponentially often and freed twice. | `MDB_CORRUPTED`. | None on sound files |
| [51](#row-51) | 1.0 with `MDB_REMAP_CHUNKS` | Some write sequences fail assertions and abort. | Has no chunked map. | None for rlmdb |
| [52](#row-52) | `mdb_env_write_meta` on OpenBSD | After a failed write, maps and `pread` differ. | The same as C. | None |
| [53](#row-53) | `mdb_load` header values | Accepts signs and junk. | Takes only plain decimals that fit. | None |
| [54](#row-54) | `mdb_env_set_maxdbs` | Takes any count, so huge counts overflow the heap. | `EINVAL` above `MAX_DBS_LIMIT`. | None |
| [55](#row-55) | `mdb_load` header flags | `dupsort=0` and any other value turn the flag on. | `rlmdb_load` takes only `1`. | None |
| [56](#row-56) | `MDB_CURRENT` on a duplicate | Can put the new item where searches do not look. | Deletes and puts. | C peers handle the file |
| [57](#row-57) | `mdb_env_map` | Can shorten the file and cut off committed pages. | Only extends the file. | None on the format |
| [58](#row-58) | `MDB_CURRENT` with another key | Can store the caller's key out of order. | Always puts the cursor's key. | None on the format |
| [59](#row-59) | Sub-cursor after a failed search | A move uses a stale record. | Sets the sub-cursor up first. | None |
| [60](#row-60) | `mdb_env_set_maxreaders` | Takes any count, so the lock file can grow to 256 GiB. | `EINVAL` above 1,048,576 readers. | None |
| [61](#row-61) | 1.0 `mdb_txn_prepare` | Ending an empty or failed prepare frees memory still in use. | Keeps the handle allocated. | None |
| [62](#row-62) | 1.0 `mdb_env_rollback` | A second rollback can destroy both snapshots. | `MDB_CANT_ROLLBACK`. | None |
| [63](#row-63) | 1.0 `mdb_env_rollback` | Rolls back under a live reader. | `MDB_CANT_ROLLBACK`. | None |
| [64](#row-64) | 1.0 `mdb_env_rollback` | Publishes a wrong txnid. A failed write empties the trees. | Avoids both. | None |
| [65](#row-65) | 1.0 incremental load | Writes the meta pages first, without a sync or a lock. | Writes them last, locked and synced. | None |
| [66](#row-66) | 1.0 incremental load | A broken stream can succeed, loop or write anywhere. | Returns errors. | None |
| [67](#row-67) | Commit with `MDB_PREVSNAPSHOT` | The first commit can be lost. | Keeps its txnid published. | C peers build on the commit |
| [68](#row-68) | Read-only `MDB_PREVSNAPSHOT` | The open can lose another process's commit. | Leaves the lock file alone. | None on the files |
| [69](#row-69) | Copy with `MDB_PREVSNAPSHOT` | Has the older pages but the newer meta page. | Copies the previous snapshot. | None |
| [70](#row-70) | Close with `MDB_PREVSNAPSHOT` | A waiting opener can lose a commit. | Publishes the newest txnid. | Waiting peers see the latest |
| [71](#row-71) | Rollback with `MDB_PREVSNAPSHOT` | The handle then reports an empty snapshot. | Ends the flag. | None on the files |
| [72](#row-72) | `mdb_env_incr_dumpfd` | Reads stale free pages as headers. Restores can be corrupt. | Checks the headers. | Same dumps otherwise |
| [73](#row-73) | `mdb_env_incr_dumpfd`, meta pages | Takes a short write of a meta page for a whole one. | Writes meta pages whole. | None |
| [74](#row-74) | `mdb_env_incr_dump` | Sets `MDB_NOSUBDIR` in the environment's flags for good. | Leaves the flags alone. | None |
| [75](#row-75) | `mdb_strerror` on Windows | Returns a stack buffer, or `NULL` with MinGW-w64. | Returns text that stays valid. | Messages only |
| [76](#row-76) | `mdb_dump -i` (1.0) | An invalid txnid is reported with a stale `errno`. | Reports the `errno` of its own parse. | Messages only |
| [77](#row-77) | `mdb_dump` signals | On illumos and Solaris a second `SIGPIPE` kills the tool. | Exits with 1. | None |
| [78](#row-78) | `mdb_ovpage_free`, `mdb_drop0` | A damaged page count can free other trees' pages. | `MDB_CORRUPTED`. | None for valid files |
| [79](#row-79) | `mdb_page_get`, `mdb_page_touch` | Uses a page whose header names another page. | Writers refuse it. | None for valid files |
| [80](#row-80) | `mdb_env_setup_locks` | Overwrites any file at the lock-file path. | `MDB_INVALID` if it is no lock file. | None for environments |
| [81](#row-81) | Lock-file mutexes on FreeBSD | An opener can attach to destroyed mutexes. | **Ported**. | Transactions fail until a reopen |
| [82](#row-82) | `LOCK_MUTEX0` on FreeBSD | Can use a stale mutex at a reused address. | **Ported**. | Two writers can damage the file |
| [83](#row-83) | Compacting copy on Windows | `mdb_copy -c` can hang because a wakeup gets lost. | No writer thread, so no hang. | None |
| [84](#row-84) | 1.0 `mdb_freelist_save` | With `MDB_WRITEMAP`, loose pages can abort the process. | Frees them as usual. | None on the files |
| [85](#row-85) | 1.0 `mdb_env_write_meta` | With `MDB_WRITEMAP`, commits of small pages fail. | Aligns `msync` to the OS page. | None on the files |
| [86](#row-86) | 0.9 `MDB_WRITEMAP` on Windows | A synced commit may not be durable yet. | Flushes the file. | None |

## Details

<a id="row-1"></a>
### Row 1: `mdb_load` drops the flags of the first database

**Where in C.** `mdb_load.c`, the line `flags = 0;` that was added for
ITS#8662.

**What C does.** The dump header of the first database can name flags,
for example `dupsort=1`. `mdb_load` drops them.

**What rlmdb does.** `rlmdb_load` keeps the flags of the header.

**Interop impact.** None. This is a bug of the tool. The file that
`rlmdb_load` produces is simply what the user asked for.

<a id="row-2"></a>
### Row 2: `mdb_stat -r` exits with 1 on success

**Where in C.** `mdb_stat.c`, in 0.9 and in 1.0.

**What C does.** `mdb_stat -r` without `-a`, `-s` or `-f` takes its exit
code from the last result of `fputs` in `mdb_reader_list`. That result
depends on the C library:

* glibc and macOS return a positive number, so the tool exits with 1 on
  success.
* The Windows C runtime, OpenBSD's libc and Android's bionic return 0, so
  the tool exits with 0 there.

**What rlmdb does.** `rlmdb_stat` exits with 0.

**Interop impact.** None.

<a id="row-3"></a>
### Row 3: Callers read keys past the end of the map

**Where in C.** `mdb.c`, key parsing in its callers: `mtest` and the
tools.

**What C does.** Keys in the map are not NUL-terminated. A caller that
reads past the last mapped page faults with `SIGBUS`.

**What rlmdb does.** The library never reads past a slice. Callers get
slices whose bounds are checked.

**Interop impact.** None.

<a id="row-4"></a>
### Row 4: `MDB_NEXT` after a failed `MDB_SET` returns a garbage item

**Where in C.** `mdb.c`, `mdb_cursor_next`, the `MDB_DUPSORT` branch.
Line 6027 is `leaf = NODEPTR(mp, mc->mc_ki[mc->mc_top])`.

**What C does.** The branch does not check `ki < NUMKEYS`.

After a failed `MDB_SET` or `MDB_SET_KEY` that searched the tree, the
cursor sits at `ki == NUMKEYS`. `MDB_NEXT` then reads pointer slot
`NUMKEYS`, which lies in the free space of the page. Earlier changes to
the page can have left a stale slot there: deletions, splits and nodes
that grew do that. A stale slot can point at an old `F_DUPDATA` node.

C then "succeeds". It returns a garbage key and a duplicate from the
stale sub-cursor. `MDB_NEXT_MULTIPLE` returns a page of duplicates. The
cursor stays past the end all the while, so `MDB_GET_CURRENT` then says
`MDB_NOTFOUND`.

**What rlmdb does.** `rlmdb::core` treats a position past the end as an
item without duplicates and moves to the next item.

**Interop impact.** None. Only the result of a read-only API call
differs.

<a id="row-5"></a>
### Row 5: `mdb_cursor_count` on a cursor that is not on an item

**Where in C.** `mdb.c`, `mdb_cursor_count` (line 7914).

**What C does.** The function checks `ki < NUMKEYS` only when `C_EOF` is
set. Then it reads `NODEPTR(mp, ki)` without a check, so the result is
undefined. After a failed `MDB_SET` it usually reports a count of 1. With
the uninitialised sub-cursor of [row 6](#row-6) it sometimes returns
`EINVAL`.

**What rlmdb does.** It returns `MDB_NOTFOUND` when the cursor is not on
an item.

**Interop impact.** None. Only the result of a read-only API call
differs.

<a id="row-6"></a>
### Row 6: The sub-cursor of a new cursor is never initialised

**Where in C.** `mdb.c`, `mdb_cursor_open` with `mdb_xcursor_init0`.

**What C does.** The cursor is allocated with `malloc`, and the `mx_db`
of its sub-cursor is never initialised.

The main cursor can be left on an `F_DUPDATA` node without
`mdb_xcursor_init1` having run. One way is a failed `MDB_SET` followed by
`MDB_NEXT` or `MDB_PREV_DUP`. C then searches a garbage root. A debug
build stops with `Assertion 'root > 1' failed in mdb_page_search()`. Any
other build has undefined behaviour.

**What rlmdb does.** The sub-cursor starts as an empty tree. A move that
enters it first sets it up from the node ([row 59](#row-59)).

* `MDB_NEXT` and `MDB_NEXT_DUP` land on the first duplicate of the key.
* `MDB_PREV` and `MDB_PREV_DUP` land on its last duplicate.

C's moves do the same once its sub-cursor has the record of the key.

**Interop impact.** None. Rust does not crash, and the operations only
read.

<a id="row-7"></a>
### Row 7: Integer comparators read outside keys of the wrong size

**Where in C.** `mdb.c`, the comparators when the sizes of the keys do
not match:

* `mdb_cmp_cint` reads `a->mv_size` bytes of *both* keys.
* `mdb_cmp_int` and `mdb_cmp_long` read 4 and 8 bytes.
* On branch pages `mdb_node_search` swaps `mdb_cmp_cint` for
  `mdb_cmp_long` or `mdb_cmp_int`. It chooses by the size of the second
  key of the page (line 5446).

**What C does.** `lmdb.h` requires that the integer keys of a database
all have the same size, so a key of another size is misuse. The result
of the comparison still decides where a key would be inserted.

* A search key that is longer than the stored integer keys makes C read
  the bytes that follow the stored key in the page. Normally those are
  the data of the node.
* A search key that is shorter, or that has an odd length, makes C read
  before or after the buffer of the caller.

**What rlmdb does.** **Ported** where C is deterministic. rlmdb
reproduces the switch of comparators on branch pages. Its integer
comparisons read the bytes in the page that follow a stored key
(`Comparator::compare_in_page`). Bytes that C would read outside any
buffer are taken as zero.

**Interop impact.** Ported because sort order is shared state. A Rust
writer must place a misused key where a C reader will look for it.

<a id="row-8"></a>
### Row 8: `MDB_GET_MULTIPLE` succeeds without returning data

**Where in C.** `mdb.c`, `mdb_cursor_get` with `MDB_GET_MULTIPLE` (line
6521).

**What C does.** The sub-cursor can be uninitialised or at its end, for
example when the key has a single item. C then returns `MDB_SUCCESS` and
leaves `data` untouched.

**What rlmdb does.** It returns success with an empty data slice. The C
API can map that back to "untouched".

**Interop impact.** None.

<a id="row-9"></a>
### Row 9: `mtest` cannot reopen its `MDB_FIXEDMAP` environment

**Where in C.** `mtest*.c` with `MDB_FIXEDMAP`.

**What C does.** An environment that C creates with `MDB_FIXEDMAP`
records its map address in `mm_address`. A later C open with
`MDB_FIXEDMAP` maps at that address. It fails with `EBUSY` when ASLR has
placed something else there. This was seen on macOS, where `mtest` cannot
reopen its own `testdb`.

**What rlmdb does.** Rust ignores `MDB_FIXEDMAP`. It writes
`mm_address = 0` in a new environment, where C would write the address.

**Interop impact.** None. Address 0 means "anywhere" to C. C peers open
files that Rust created, with or without `MDB_FIXEDMAP`.

<a id="row-10"></a>
### Row 10: `mtest6.c` builds only with `MDB_DEBUG`

**Where in C.** `mtest6.c`.

**What C does.** The program calls `mdb_dkey()`. `liblmdb` defines that
function only with `MDB_DEBUG`, so the program does not build otherwise.

**What rlmdb does.** `rlmdb/tests` builds the program against a small
shim that defines `mdb_dkey`.

**Interop impact.** None.

<a id="row-11"></a>
### Row 11: The commit's untracked cursor misses a new root

**Where in C.** `mdb.c`:

* `mdb_freelist_save` and `mdb_txn_commit` set up their cursor with
  `mdb_cursor_init` and do not track it.
* `mdb_page_split` (line 9038: `if (mc->mc_snum > snum) ptop++`).

**What C does.** The puts of the free list and of the DB records use a
cursor that is not linked into `mt_cursors`.

A split of the cursor's leaf can split the parent recursively, and that can
grow a new root. Only tracked cursors then get the new root pushed under
them. The untracked cursor keeps a stack that is one level short.

A later split through the same cursor in the same loop then inserts the
separator into the wrong page. One example is a put that writes the grown
free-list record again.

**What rlmdb does.** Rust tracks these cursors. All fixup loops skip the
operating cursor itself. Tracking therefore only adds the adjustments that
nested splits and rebalances make. C needs those adjustments to keep the
cursor valid.

**Interop impact.** None. Rust leaves the same pages in the same places
whenever C's result is consistent. In the rare case of a nested root
split, it avoids a corrupt tree.

<a id="row-12"></a>
### Row 12: A `MDB_DUPFIXED` duplicate of another size is stored wrongly

**Where in C.** `mdb.c`, `mdb_node_add` (the `IS_LEAF2` branch, line
7496), reached through `mdb_cursor_put` on a `MDB_DUPFIXED` database.

**What C does.** A duplicate can have another size than the other
duplicates of its key. C still copies `md_pad` bytes of it:

* A shorter item is read past its end.
* A longer item is truncated.
* When a single item is converted to a sub-page, the item size of the
  sub-page is taken from the *new* item.

**What rlmdb does.** It returns `MDB_BAD_VALSIZE` before anything is
changed. This also holds for `MDB_MULTIPLE`.

**Interop impact.** None. Rust refuses what C would store corrupted.

<a id="row-13"></a>
### Row 13: `MDB_CURRENT` on a cursor that is not on an item

**Where in C.** `mdb.c`, `_mdb_cursor_put` with `MDB_CURRENT` (line 6756,
`goto current` and `more:`).

**What C does.** C checks only `C_INITIALIZED`. The cursor can be
initialised but not on an item. For example, a failed `MDB_SET` leaves it
past the end. C then reads `NODEPTR(mp, NUMKEYS)` from the free space of
the page.

* A debug build stops on an assertion in `mdb_node_del` (`indx <
  numkeys`).
* A release build returns garbage results, such as `MDB_INCOMPATIBLE`, or
  overwrites page memory.

**What rlmdb does.** It returns `MDB_NOTFOUND` and changes nothing.

**Interop impact.** None.

<a id="row-14"></a>
### Row 14: The cached duplicate record of a cursor goes stale

**Where in C.** `mdb.c`, the record `mx_db` of the sub-cursor:

* `_mdb_cursor_put` calls `mdb_xcursor_init2` (line 7786) *before* it
  stores the new duplicate (line 7192).
* `mdb_cursor_set` clears only the flags.
* `_mdb_cursor_del` (line 7289) uses `mx_db` as it is cached.

**What C does.** Each cursor caches the record of the duplicates of its
key. The cache goes stale in these cases:

* Another cursor adds or deletes duplicates of the same key.
* A `MDB_SET` or `MDB_GET_BOTH` fails. The record then still describes
  the previous key.

C then does the following:

* For deletes with `MDB_NODUPDATA` it subtracts a wrong count, so
  `md_entries` is off. It may also `mdb_drop0` the sub-DB of *another*
  key.
* It deletes the whole key when the stale count reaches 0, although
  duplicates remain. That is data loss.
* It writes the stale record into the node.
* It returns the duplicates of another key when it moves.
* It reports stale results of `mdb_cursor_count`.

**What rlmdb does.** The record is read again from the node before a
delete in the sub-cursor and before `MDB_NODUPDATA`. After a change, the
record is copied to every other cursor on the same key.

A sub-cursor on a sub-page finds the sub-page through the current node of
its main cursor. So it never reads the sub-page of another key through a
stale pointer.

A failed `MDB_SET` resets the sub-cursor. A move that enters such a
sub-cursor first sets it up from the node ([row 59](#row-59)).

**Interop impact.** Rust writes correct counts and data where C would
corrupt them. The files stay readable by C.

`mdb_cursor_count` of the other cursors is correct in Rust and stale in
C. This only affects the API. After a put through another cursor, C's
count is the count from before that put.

Before the fix of [row 59](#row-59), this did not hold for a cursor that a
failed `MDB_SET` had left on the key. Its count after the next move was
the stale one in Rust too.

**Tests.**

* `rlmdb-capi/tests/c/capi_write.c`, `test_count_after_other_put`, runs
  the cases against C.
* `rlmdb/tests/write_api.rs`, `count_after_another_cursors_put`, runs them
  in both formats.

<a id="row-15"></a>
### Row 15: `MDB_CURRENT` with a longer item in a full sub-page loses it

**Where in C.** `mdb.c`, `_mdb_cursor_put` with `MDB_CURRENT` on a
duplicate in a sub-page (line 6960, `case MDB_CURRENT: ... goto
put_sub`).

**What C does.** There is no check for room. The new item can be longer
while the sub-page is full. The put of the sub-cursor then calls
`mdb_page_split` on the sub-page as if it were a page. That allocates a
branch page and a leaf page that nothing references, and the item is
lost.

**What rlmdb does.** It does what `lmdb.h` describes for `MDB_CURRENT`
with another size. It deletes the current item and then inserts the new
one.

**Interop impact.** None. Rust leaves a valid tree where C leaks pages.

<a id="row-16"></a>
### Row 16: `MDB_RESERVE` on a `MDB_DUPSORT` database is not refused

**Where in C.** `mdb.c`, `_mdb_cursor_put` with `MDB_RESERVE` on
`MDB_DUPSORT`.

**What C does.** `lmdb.h` forbids this, but C does not check it. The
reserved space becomes a duplicate. C compares and sorts it while it is
still uninitialised.

**What rlmdb does.** It returns `EINVAL`.

**Interop impact.** None. Only the API is affected.

<a id="row-17"></a>
### Row 17: `MDB_DUPFIXED` without `MDB_DUPSORT` writes past the page

**Where in C.** `mdb.c`, `_mdb_cursor_put` (line 6821). The line picks
`P_LEAF2` for `(md_flags & (DUPSORT|DUPFIXED)) == DUPFIXED`. The problem
occurs on a database opened with `MDB_DUPFIXED` but without
`MDB_DUPSORT`.

**What C does.** The test is meant for DUPFIXED sub-DBs. It also hits
user databases with this flag combination, which is documented as
invalid. Their pages become `P_LEAF2` with a key size of `md_pad == 0`.
`mdb_node_add` then moves `mp_upper` past the end of the page.

**What rlmdb does.** `mdb_put` and `mdb_cursor_put` on such a database
fail with `MDB_INCOMPATIBLE`. As in C, the database can be created and
read.

**Interop impact.** None. Rust refuses what C would corrupt.

<a id="row-18"></a>
### Row 18: A cursor moved by a delete keeps a stale duplicate position

**Where in C.** `mdb.c`, two places:

* `mdb_cursor_next` and `mdb_cursor_prev`. A move onto a node without
  `F_DUPDATA` leaves the `C_INITIALIZED`, the index and the `C_EOF` of
  the sub-cursor as they were.
* The fixup loop of `mdb_cursor_del0` (line 8705). A sub-cursor that is
  "initialised" there only gets `mc_pg[0] = NODEDATA(node)`.

**What C does.** A cursor moves from a key with duplicates onto a key
without. A delete then moves it onto a key with duplicates. The cursor
keeps the sub-cursor position of the old key. `MDB_GET_CURRENT` then
reports `MDB_NOTFOUND`, or a duplicate other than the first.

**What rlmdb does.** The cursor is on the first duplicate of the key it
was moved to.

**Interop impact.** None. Only cursor state differs, through the API.
The differential test re-positions such a C cursor
(`tests/write_differential.rs`, `stale_subcursors`).

<a id="row-19"></a>
### Row 19: Database handles after an abort and on a reopen

**Where in C.** `mdb.c`, two functions:

* `mdb_dbis_update` closes only the `DB_NEW` handles on an abort.
* `mdb_dbi_open` looks up a name that is not open in the main DB.

**What C does.** There are two problems.

(a) A handle can outlive an abort. Take a database whose first handle
was closed, with `mdb_drop` or `mdb_dbi_close`. A write transaction, or
a committed child of it, then creates the database. The database now
exists only because of that transaction. A handle that the transaction
opened for it stays open after an abort. It names a database that does
not exist. `mdb_dbi_open` keeps returning it, even with `MDB_CREATE`,
and using it fails.

(b) A reopen can lose changes. A write transaction modifies a database
after its handle was closed. It then reopens the name of that database.
C reads the DB record from the main DB, but the record is only written
back there at commit. The changes of the transaction to that database
are lost, and its new pages leak.

**What rlmdb does.** (a) An abort closes the handles that name a
database which does not exist in the state that the abort reverts to.
Such a database is either one that the transaction created after the
first handle was closed, or one that another process deleted. To find
them, the abort looks up every handle that the transaction looked at in
the main DB of that state.

The abort of a nested transaction skips the handles of the databases of
which its parent has a live view. A live view means three things:

* the registration is the same,
* the parent has read or written the record, and
* the record is not `DB_STALE`.

These handles belong to the parent and stay open, as in C.

This matters in a 0.9 file whose main DB the parent emptied
([row 21](#row-21)). There the skip keeps the handles whose records the
commit of the parent writes back. The lookup once closed them, and the
commit failed with `MDB_BAD_DBI`.

The main DB can be out of order. Causes are a comparator that changed
between opens, a damaged file, or the leaf that a C writer leaves with
[row 58](#row-58). The lookup can then miss a database that the parent
changed. Closing its handle once made the commit of the parent fail with
`MDB_BAD_DBI`. Once a new database had taken the slot, it instead lost
the parent's changes and leaked their pages. The fuzzer of the Go port
found this.

Only in such a main DB does a difference remain. The lookup can miss the
handle of a database whose record the parent has not read in the
transaction, or a handle of a top-level transaction. Rust then closes the
handle. C keeps it open and looks it up with the same search when it is
next used. Nothing is lost, because the transaction that aborts discards
its changes, and the parent made none.

Looking up only the handles registered in the child would close that
gap. But then the handle of a database that another process deleted
would stay open after the abort of the child. `create_db` would return
that handle instead of creating the database again.

(b) A name is reopened in the slot of the transaction's live view of it,
and the view is kept.

**Interop impact.** None for other processes, because handles are per
process. Rust writes the actual state of the transaction where C would
lose data and leak pages.

In a main DB out of order, the abort of a nested transaction and the
commit after it leave the file that C leaves.

**Tests.**

* `rlmdb-capi/tests/capi_unsorted_main.rs` runs against C 0.9 and 1.0
  and compares the files byte for byte.
* `rlmdb/tests/nested_txn.rs`,
  `child_abort_keeps_parent_handles_in_unsorted_main`, in both formats.
* `rlmdb/tests/nested_txn.rs`, `child_abort_closes_*`, for what the abort
  still closes, in both formats.
* `rlmdb/tests/nested_txn.rs`,
  `child_abort_keeps_handles_after_the_parent_emptied_the_main_db`.

<a id="row-20"></a>
### Row 20: `mdb_drop` in a nested transaction closes the handle for good

**Where in C.** `mdb.c`, `mdb_drop` with `del = 1` in a nested
transaction. It calls `mdb_dbi_close` at once.

**What C does.** The handle is closed for good, even if the child then
aborts. The parent's view of the database is then "changed"
(`TXN_DBI_CHANGED`). If the parent had modified the database, its commit
fails with `MDB_BAD_DBI`.

**What rlmdb does.** An aborting child reopens for the parent the handles
that it closed with `drop_db`. They get the same slot and the same
comparators. After the abort of a top-level transaction, the handle stays
closed, as in C.

**Interop impact.** None. Handles are per process.

<a id="row-21"></a>
### Row 21: Emptying the main DB leaks the pages of named databases

**Where in C.** `mdb.c`, `mdb_drop` on the main DB. It calls
`mdb_drop0(mc, md_flags & MDB_DUPSORT)`, so `subs == 0`.

**What C does.** An environment can have named databases. Emptying its
main DB removes their records but frees none of their pages. The pages
leak. `check-freelist` reports them, and a compacting copy fails with
`MDB_INCOMPATIBLE`.

**What rlmdb does.** **Ported** for LMDB 0.9 files. LMDB 1.0 fixed it.
See [dropping the main DB](#v10-drop-main-db) in the section "LMDB 1.0".
In 1.0 files rlmdb does what 1.0 does.

**Interop impact.** Ported because the free list is shared state. Rust
leaves the file that C would leave.

<a id="row-22"></a>
### Row 22: A nested transaction cannot spill its parent's pages

**Where in C.** `mdb.c`:

* `mdb_page_spill` (line 2052). See case 2 of its own comment, and "can't
  spill twice".
* `mdb_txn_begin`, which copies `mt_dirty_room` to a child.

**What C does.** A nested transaction starts with the remaining dirty
room of its parent. It cannot spill pages that an ancestor spilled. It
unspills them when it writes them. A child of a parent that has filled
its dirty list may therefore fail with `MDB_TXN_FULL`.

**What rlmdb does.** **Ported**. This is a limitation rather than a bug.
C's comment suggests a preemptive spill at `mdb_txn_begin`. That would
change which pages get spilled, and so the free list.

**Interop impact.** Ported to keep the same spill decisions as C, and
hence the same free list.

<a id="row-23"></a>
### Row 23: `mdb_load` keeps `format=print` for later databases

**Where in C.** `mdb_load.c`, header parsing.

**What C does.** Once `format=print` has been seen, it stays in effect
for every later database in the same input.

**What rlmdb does.** `rlmdb_load` applies it only to the database whose
header set it.

**Interop impact.** None. Only the tool is affected.

<a id="row-24"></a>
### Row 24: `mdb_load` searches the whole line buffer for `=`

**Where in C.** `mdb_load.c`, header parsing.

**What C does.** It searches the whole line buffer of 4 KiB for `=`. A
malformed header line can therefore become a warning instead of the
"unexpected format" error.

**What rlmdb does.** The Rust tool parses only the line.

**Interop impact.** None. Only the tool is affected.

<a id="row-25"></a>
### Row 25: `mdb_load` mangles lines with NUL bytes and long header lines

**Where in C.** `mdb_load.c`, the code that reads the input lines.

**What C does.** Lines that contain NUL bytes are mangled. Header lines
of more than 4 KiB are mangled too.

**What rlmdb does.** `rlmdb_load` reads each line whole.

**Interop impact.** None. This is a bug of the tool only.

<a id="row-26"></a>
### Row 26: `mdb_load -a` keeps its comparator for later databases

**Where in C.** `mdb_load.c`, the option `-a`.

**What C does.** With `-a`, `mdb_load` installs a comparator that says
"always greater" on the main database. The comparator stays installed. A
named database that comes later in the same input is therefore loaded
with the wrong order. C was seen to crash.

**What rlmdb does.** `rlmdb_load` restores the default comparator for
each database.

**Interop impact.** None. This is a bug of the tool only. The file that
`rlmdb_load` produces is what the user asked for.

<a id="row-27"></a>
### Row 27: `MDB_GET_MULTIPLE` returns the duplicates of the previous key

**Where in C.** `mdb.c`, two places:

* `mdb_cursor_next` and `mdb_cursor_prev`. A move onto a node without
  `F_DUPDATA` leaves the sub-cursor `C_INITIALIZED`, as in
  [row 18](#row-18).
* `mdb_cursor_get` with `MDB_GET_MULTIPLE` and `MDB_PREV_MULTIPLE`. For
  `MDB_GET_MULTIPLE`, line 6532 tests only the flags of the sub-cursor.

**What C does.** A `MDB_DUPFIXED` cursor can move from a key with
duplicates onto a key with a single item. Moves that do this are
`MDB_NEXT`, `MDB_NEXT_NODUP`, `MDB_PREV` and others. After such a move:

* `MDB_GET_MULTIPLE` returns success with a page of duplicates of the
  *previous key*.
* `MDB_PREV_MULTIPLE` moves in the sub-DB of the previous key.

**What rlmdb does.** It fetches duplicates only for a node that has
duplicates. Otherwise `MDB_GET_MULTIPLE` returns success with empty data,
as in [row 8](#row-8), and `MDB_PREV_MULTIPLE` returns `MDB_NOTFOUND`.

The Rust port once failed here with `MDB_CORRUPTED`.

**Interop impact.** None. Only the result of a read-only API call
differs. The cursor differential test accepts the difference.

<a id="row-28"></a>
### Row 28: A cursor marked as at the end stays there after new items

**Where in C.** `mdb.c`, the cursor flag `C_EOF`. It marks a cursor that
is at the end.

These set it:

* `mdb_cursor_last` (line 6432). On a sub-cursor, `MDB_LAST_DUP` sets it
  too, and so do `MDB_PREV` and `MDB_PREV_NODUP` when they move onto a
  key.
* A failed `mdb_cursor_next`.

These do not clear it:

* the shortcuts of `mdb_cursor_set` (lines 6263 and 6269),
* puts,
* changes made through other cursors.

These trust it:

* `mdb_cursor_next` (line 6020). With the flag set, `ki >= NUMKEYS-1`
  gives `MDB_NOTFOUND`.
* `MDB_GET_MULTIPLE` (line 6532).
* `mdb_cursor_del0` (line 8703).

**What C does.** In a write transaction, a cursor that was at the end
stays "at the end" after items are added after it. This has several
effects:

* `MDB_NEXT` returns `MDB_NOTFOUND`, although an item follows. The item
  can be a new duplicate of the cursor's key. It can also be a key that
  `MDB_APPEND` put alone on a new page.
* `MDB_GET_MULTIPLE` after `MDB_LAST` fetches nothing.
* Such a cursor can delete its item and move onto a key with duplicates.
  One example is a cursor that wrote a new first key after it hit the
  end. Its sub-cursor is then not set up. `MDB_GET_CURRENT` fails with
  `EINVAL`, or it reports a duplicate of another key.

Read transactions are affected too. `MDB_PREV_MULTIPLE` moves a
sub-cursor that has the mark back by a page, and the mark stays. The next
`MDB_NEXT` then skips the rest of the duplicates of the key.

**What rlmdb does.** `C_EOF` is only a hint:

* `MDB_NEXT` looks for a next item, unless the cursor is past the end of
  its page.
* `MDB_GET_MULTIPLE` fetches if the sub-cursor is on an item. It also
  fetches when the sub-cursor is past the end of its page, but only
  without `C_EOF`, as C does. For example, after a failed `MDB_GET_BOTH`
  whose datum sorts after all the duplicates, C returns the last page.
* The fixup in `mdb_cursor_del0` sets up every cursor that it leaves on a
  node with duplicates.

**Interop impact.** None. This is cursor state, and only the API sees
it.

**Tests.** The differential tests handle such a C cursor in two ways:

* `stale_eof` in `tests/write_differential.rs` repositions it.
* `stale_sub_eof` in `tests/common` stops comparing.

<a id="row-29"></a>
### Row 29: `MDB_NEXT` returns the current item again after a delete

**Where in C.** `mdb.c`, two places:

* `mdb_cursor_del0` (line 8722) runs `mx_cursor.mc_flags |= C_DEL` for
  every cursor at or after the deleted node.
* `mdb_xcursor_init2` (line 7793) only adds `C_INITIALIZED`. It keeps a
  `C_DEL` from before.

**What C does.** The mark `C_DEL` is meant for the cursors that the
delete moved. C sets it on more cursors than those, and it can outlive
its purpose. Then `MDB_NEXT` or `MDB_NEXT_DUP` returns the current item
of the cursor again. Two cases are known:

* A cursor is on a key with duplicates. A delete happens earlier in the
  same leaf page, through another cursor or through `mdb_del`.
* A delete moves a cursor onto a key with a single item. Then another
  cursor gives that key a second item.

An `MDB_GET_CURRENT` in between clears the mark.

**What rlmdb does.** Only the cursors that the delete moved onto a node
get the mark. `xcursor_init2` sets the flags of the sub-cursor anew. It
sets `C_DEL` only if the main cursor itself sits before the item after a
delete. A move that enters a sub-cursor that a failed search reset also
sets the flags anew ([row 59](#row-59)).

**Interop impact.** None. This is cursor state, and only the API sees
it.

<a id="row-30"></a>
### Row 30: `MDB_MULTIPLE` stops at an item equal to the stored one

**Where in C.** `mdb.c`, `_mdb_cursor_put` with `MDB_MULTIPLE`:

* Line 6901 does `goto current` for an item that is equal to the single
  item of the key.
* Line 7108 then does `return MDB_SUCCESS` from the overwrite of an item
  of the same size.

**What C does.** A key can have a single item that is stored without a
sub-page. When an item of the batch equals that item, C returns success
at once. The later items are not written. `data[1].mv_size` counts only
the items before the equal one.

A caller that retries the unwritten rest never gets further. Its retry
starts with that item again.

**What rlmdb does.** The equal item counts as written, and the batch goes
on.

**Interop impact.** None. The file holds what the caller asked for. Only
the result of the API call differs.

<a id="row-31"></a>
### Row 31: A reader can copy the meta page of a newer commit

**Where in C.** `mdb.c`, the read-only branch of `mdb_txn_renew0`, and
`mdb_env_write_meta`.

`mdb_txn_renew0` pins the snapshot with `r->mr_txnid = ti->mti_txnid`
(line 2823). The ITS#7970 loop (lines 2822 to 2824) only guards against
a torn read of `mti_txnid`. Then the function takes
`meta = env->me_metas[r->mr_txnid & 1]` (line 2829). It copies
`meta->mm_dbs` (line 2865) and `mm_last_pg` (line 2868). It does not
check that the page still holds `mm_txnid == mr_txnid`.

`mdb_env_write_meta` rewrites meta page `txnid & 1` (lines 3951 and
3957). The `pwrite` is on line 4024. `O_DSYNC` syncs it on Linux, and an
`fdatasync` on macOS (line 4052). Only after that does the function
publish `mti_txnid` (line 4068).

**What C does.** A reader pins the transaction ID `N`. It can be delayed
between the pin and the copy while two commits happen. It then copies the
roots of `N + 2` while its slot pins `N`. The roots can also be those of
a later commit of the same parity. If the copy overlaps the `pwrite`, the
reader gets a mix of the records of two commits.

Reader slots do not cover meta pages, so the writer may rewrite the page.
This is no memory-safety issue. The pages of the newer commit are only
freed by later commits, and a reader that pins `N` keeps them from being
reused.

But visibility is not monotonic. The writer may still be syncing its meta
page when the next snapshot of the reader begins. That snapshot then
gets `N + 1`, which is older than the data the reader just saw.

This was seen in the interop reader loop on loaded machines, also with C
on both sides. A snapshot pinned at txnid 28 showed the `#commits` of
txnid 30, which was 17. The next snapshot was txnid 29, with 16.

**What rlmdb does.** `RoTxn::take_snapshot` (`core/txn.rs`) re-reads
`mti_txnid` after it copied the meta page. If the value moved, it retries
with the new txnid. This works because the meta page of `N` cannot be
rewritten before `N + 1` is published. The successive snapshots of a
process therefore never go back.

The feature `split-freelist` makes a commit split the pages it freed.
Such a commit rewrites the meta page that it published a moment before,
within the same commit. A C reader therefore needs far less delay to hit
this race there (`docs/split-freelist-details.md` section 5.1).

**Interop impact.** None on the files or the lock file. Reader slots and
`mti_txnid` are used as in C.

C readers keep the race next to Rust writers, as they have it next to C
writers. Readers on `rlmdb`, also through `rlmdb-capi`, never have it.

The `reader-loop` of the interop C peer tolerates a step back of
`#commits` only when it has the signature of this race
(`interop/README.md`).

<a id="row-32"></a>
### Row 32: `MDB_APPENDDUP` reads out of bounds when it starts a sub-DB

**Where in C.** `mdb.c` of 1.0, two places:

* `_mdb_cursor_put` with `MDB_APPENDDUP`, for a new key whose first item
  does not fit a node. The test is `LEAFSIZE > me_nodemax`, which leads to
  `goto prep_subDB` (mdb.c 1.0 line 8723).
* `mdb_cursor_last`, which sets `mc_ki = NUMKEYS - 1`.

**What C does.** The item goes to a new, empty sub-DB. The append check
calls `mdb_cursor_last` on the empty root leaf of that sub-DB. This sets
`mc_ki` to 0xffff. C then compares the item with a node that it reads out
of bounds.

Whether the put succeeds or fails depends on that memory. When it
succeeds, the item lands at index 0, because `mc_ki++` wraps. Later
operations can go wrong too. One was seen to return `MDB_PAGE_NOTFOUND`
hundreds of steps later.

0.9 cannot reach this. Keys and `MDB_DUPSORT` items are at most 511
bytes there, and `me_nodemax` is at least 2038 with 4 KiB pages. The
small pages of LMDB 1.0 reach it. With 1 KiB pages, `me_nodemax` is 498.

**What rlmdb does.** `rlmdb::core` treats the empty sub-DB as empty and
appends at index 0. That is where C puts the item when it does not fail.

**Interop impact.** None when C succeeds, because the file is the same.

**Tests.** The differential tests keep `MDB_APPENDDUP` away from such
items (`Profile::appenddup_nodemax` in
`rlmdb/tests/common/differential.rs`).

<a id="row-33"></a>
### Row 33: A cursor emptied by a delete searches from a stale page

**Where in C.** `mdb.c`, `mdb_page_search` on a cursor that is not
initialised. The test is
`if (!mc->mc_pg[0] || mc->mc_pg[0]->mp_pgno != root)`, at 0.9 line 5797
and at 1.0 line 7634.

**What C does.** A delete that empties the tree leaves the cursors
uninitialised. They keep their old `mc_pg[0]`. `MDB_FIRST`, `MDB_LAST`,
`MDB_PREV` and `MDB_NEXT` on such a cursor search from that buffer if
its page number is that of the root.

* LMDB 1.0 hands the emptied root to `mdb_page_loose`. See
  [the rebalanced root](#v10-rebalanced-root-loose) in the section
  "LMDB 1.0". The next root
  therefore gets the same page number. After a nested transaction
  commits, the buffer is the freed copy of the parent. C then reads stale
  or reused memory. One case seen was `MDB_PREV` landing on a key that no
  longer exists.
* In 0.9 the new root has another page number. The check therefore fails,
  and C fetches the right page.

**What rlmdb does.** It searches from the root.

**Interop impact.** None. This is cursor state, and only the API sees
it.

**Tests.** The differential tests clear such a cursor with
`MDB_SET_RANGE` before they use it. `MDB_SET_RANGE` drops `mc_pg[0]`
first.

<a id="row-34"></a>
### Row 34: C 1.0's copy fails for page sizes below the disk's block size

**Where in C.** `mdb.c` of 1.0, two places:

* `mdb_env_set_pagesize` (line 12213) runs `env->me_os_psize = size`.
* `mdb_fopen` with `MDB_O_COPY` uses `O_DIRECT` when
  `me_psize >= me_os_psize`. On macOS it uses `F_NOCACHE` instead.

**What C does.** The setter stores the page size in the field that holds
the OS page size. After a call to it, every copy of the environment
opens its destination unbuffered and writes multiples of the page size.

Some Linux file systems honour `O_DIRECT`. On those, a page size below
the logical block size of the device makes `mdb_env_copy2` fail with
`EINVAL`. This holds for the plain and for the compacting copy. It was
seen with 256-byte pages on ext4. tmpfs and macOS are unaffected.
Programs that do not call the setter, such as `mdb_copy`, copy such
files.

On Windows, `MDB_O_COPY` is always `FILE_FLAG_NO_BUFFERING` (mdb.c 1.0
line 5425, and 0.9 too), whether the setter was called or not. A copy of
pages that are smaller than the sectors of the disk fails with
`ERROR_INVALID_PARAMETER` (87). This includes the copy of `mdb_copy`. It
was seen with 256-byte pages.

**What rlmdb does.** The copy of rlmdb does not use `O_DIRECT`. It copies
environments of any page size. On Windows it bypasses the cache only for
pages of at least the OS page size.

**Interop impact.** None on the files.

**Tests.** The 1.0 copy scenarios at page sizes below 4 KiB skip the
copy of the C 1.0 peer with a note (`interop::scenarios::copy_or_skip`).
On Windows they also skip the copy of C 1.0's `mdb_copy`
(`tool_copy_or_skip`).

<a id="row-35"></a>
### Row 35: Without a lock file C reuses pages that a reader still reads

**Where in C.** `mdb.c`, the handling of `MDB_NOLOCK`:

* `mdb_find_oldest` (line 2183) scans the readers only
  `if (txn->mt_env->me_txns)`.
* `mdb_txn_renew0` (line 2768): without `me_txns`, a read transaction
  takes `mdb_env_pick_meta` and no slot.

**What C does.** Without a lock file C tracks no readers. A write
transaction takes its txnid minus one as the oldest snapshot. It reuses
pages that earlier commits freed, even while a read transaction of the
same process still reads them. Values that the read transaction returned
then change under it.

`lmdb.h` makes that the caller's problem. The caller "must ensure that no
readers are using old transactions while a writer is active".

**What rlmdb does.** `NO_LOCK` drops only the locking between processes:

* There is no lock file.
* There are no shared mutexes or semaphores.
* There are no `fcntl` locks.

Inside the process, the in-process writer lock still serialises the write
transactions, nested ones included. The read transactions register in an
in-memory reader table of the `Environment` (`core::reader::LocalReaders`).
`find_oldest` consults this table as it consults the one of the lock
file. The table is updated on begin, reset, renew, abort and drop, on any
thread.

A read transaction begins as it does with a lock file. In place of
`mti_txnid` it uses an in-process stand-in. The writers of the process set
the stand-in where they set `mti_txnid`. Before they rewrite a meta page,
they move the stand-in off that page. A read transaction publishes the
value of the stand-in, copies the meta page of that value and checks the
stand-in again. It retries
if the stand-in moved (`RoTxn::take_snapshot`). Checking the txnid of the
meta page itself instead would not do. It would accept the old roots of a
page that was rewritten during the copy.

Other processes can commit too. The meta pages show such a commit, but no
writer of the process published it. These commits are adopted while no
writer of the process is active. An open handle therefore sees them as
C's does.

C allows any number of `NO_LOCK` handles of one data file in a process.
For example, several embedded interpreters may each open one. In rlmdb all
these handles share three things (`core::registry`, keyed by the device
and inode of the data file):

* the reader table,
* the committed txnid,
* the writer lock.

A writer of any handle therefore keeps the pages of the readers of every
handle. A handle with a lock file and a `NO_LOCK` handle of one file
refuse each other with `EBUSY`, as two handles with a lock file always do.
Other processes stay the caller's job, as in C. So do other copies of the
library that are linked into the same process.

The C API reports what C reports without a lock table:

* `mdb_env_info` gives 0 in `me_numreaders`.
* `mdb_reader_list` prints `(no reader locks)`.
* `mdb_reader_check` gives 0.

Rust callers get the count of the in-memory table from
`Environment::in_memory_readers`. The same table serves a read-only
environment on a read-only file system, which has no writer.

LMDB 1.0's `MDB_PREVSNAPSHOT` needs one more rule. A `NO_LOCK` handle
opened with it reads and writes on top of a snapshot that the other
handles do not know. So it has the data file to itself in the process
until its first commit, as a handle with a lock file does. A read-only
handle has it to itself until it is closed. Its open fails with `EBUSY`
while the process has the file open. Other opens of the file fail with
`EBUSY` too in the meantime (`Registration::share` in `core::registry`).
C opens either.

**Interop impact.** None on the lock file, as there is none. The file
differs from C's only where C rewrites pages under a live reader of the
same process. The writer allocates pages as it would with a lock file.
The tests `no_lock_reader_pins_its_pages*` in `core::reader` check that
the page numbers and the free list are those of the run with a lock file.
The result is a valid file for every peer.

<a id="row-36"></a>
### Row 36: A root split in a tree of 32 levels overflows the cursor stack

**Where in C.** `mdb.c`, `mdb_page_split` on the root:

* The stack shift and `mc_snum++` (0.9 lines 8852–8872, 1.0 lines
  10752–10772).
* The `m3->mc_snum++` of the fixup loop (0.9 line 9198, 1.0 line 11098).

This pushes the new root with none of the `CURSOR_STACK` check of
`mdb_cursor_push`.

**What C does.** Take a tree of `CURSOR_STACK` (32) levels. A split that
goes up to the root pushes a 33rd level under the cursors on the old root.
The cursor of the put is among them. C writes past the end of their
`mc_pg` and `mc_ki`.

In practice only a damaged file gets there, because a real tree that deep
has more than 2^31 pages. `rlmdb/tests/handbuilt.rs` builds one.

**What rlmdb does.** The split first checks every cursor that it would
push the root under. It fails with `MDB_CURSOR_FULL` before it changes
anything. The write transaction fails with it, as after any failed split.

The Rust port once panicked here with an index out of bounds.

**Interop impact.** None. Nothing is written.

<a id="row-37"></a>
### Row 37: C 1.0 asserts on a 64 KiB page of 1-byte `MDB_DUPFIXED` items

**Where in C.** `mdb.c` 1.0, `mdb_node_add` on a 64 KiB `P_LEAF2` page of
1-byte `MDB_DUPFIXED` items. Line 9367 is
`mdb_cassert(mc, MP_UPPER(mp) >= MP_LOWER(mp))`, before the `IS_LEAF2`
branch.

**What C does.** Such a page counts its items in `mp_lower` and
`mp_upper`. On an empty page the stored `mp_upper` is 65,512, and it grows
by one with each item. It wraps past 2^16 at the 24th item. `SIZELEFT`,
which is 16-bit, still gives the exact free space.

A build with assertions, the upstream default, aborts at the next insert
into the page. A `-DNDEBUG` build goes on.

0.9 cannot get there, because its pages are at most 32 KiB.

**What rlmdb does.** It does what the `-DNDEBUG` build does. The free
space of a `P_LEAF2` page is the 16-bit difference
(`PageRef::size_left`, `page_ops::size_left`).

The Rust port once saturated the free space to 0 and split the page at
every later insert.

**Interop impact.** None. The file is the one that C's release build
writes.

C 1.0 with assertions aborts when it adds an item to such a page. That
includes a page that it wrote itself. `interop/tests/write_differential10.rs`
therefore compares with a `-DNDEBUG` build there.

<a id="row-38"></a>
### Row 38: `MDB_CURRENT` can leave a single duplicate on overflow pages

**Where in C.** `mdb.c`, `_mdb_cursor_put`, in three places:

* `MDB_CURRENT` on the only item of a `MDB_DUPSORT` key jumps to
  `current:` (0.9 line 6900, 1.0 line 8788:
  `if (flags == MDB_CURRENT) goto current;`).
* `current:` (0.9 line 7023, 1.0 line 8909) calls `mdb_node_del` and
  `mdb_node_add`. `mdb_node_add` puts data that is too big for a node on
  overflow pages (0.9 line 7520, 1.0 line 9399).
* The next duplicate put converts the single item (0.9 lines 6882 and
  6917, 1.0 lines 8769 and 8803). There `olddata` is `NODEDATA(leaf)`,
  `NODEDSZ(leaf)` bytes. It is copied as the first duplicate without an
  `F_BIGDATA` check.

**What C does.** A new item that does not fit a node with the key goes to
overflow pages. The result is an `F_BIGDATA` node in a `MDB_DUPSORT`
database. No other put makes one. A new key's first item of that size
goes to a sub-DB.

C reads the node correctly (`mdb_node_read`). But the next duplicate put
of the key converts it with the inline bytes of the node as the first
duplicate. These bytes are the overflow reference and whatever follows it
in the page, or beyond the end of the page. The overflow reference is the
page number in 0.9 and the `MDB_ovpage` in 1.0. The overflow pages leak,
while `md_overflow_pages` still counts them. C's page audit reports both.

Where it can happen:

* In 1.0 at every page size. With 4 KiB pages it takes an item of 1978
  bytes, the maximum, under a 103-byte key. The fuzzer of the Go port
  found this.
* In 0.9 only with pages of 2 KiB or less. Items are at most 511 bytes,
  and `me_nodemax` is 2038 with 4 KiB pages. C 0.9 opens files with such
  pages but does not create them.

A duplicate comparator that calls items of different sizes equal gets
there too, through "does data match?" (`goto current`).

**What rlmdb does.** The writer never makes this state.

`MDB_CURRENT` on the only item of a key, with a new item that does not fit
a node, deletes the item and inserts the new one before anything else.
This is what `mdb_cursor_del` + `mdb_cursor_put` would do, and what
`lmdb.h` says for `MDB_CURRENT` with another size. So:

* The item goes to a sub-DB, as the item of a new key does.
* The cursor is on the new item.
* Other cursors on the old item end where the delete leaves them.
* An item over the maximum key size fails with `MDB_BAD_VALSIZE` before
  anything changes, as in C.

An equal item that does not fit is replaced the same way. This also holds
in an `MDB_MULTIPLE` batch (`RwTxn::replace_current`).

The converter handles the state. It reads a single item on overflow pages
through those pages and frees them, so `md_overflow_pages` drops. The next
duplicate put therefore repairs a file that C left this way. `MDB_CURRENT`,
deletes, `mdb_drop` and the compacting copy read or free the pages of such
a node, as C's do.

**Interop impact.** rlmdb never writes the state. Where it deletes and
inserts, its file is the one that C's `mdb_cursor_del` + `mdb_cursor_put`
leave, page for page. With 0.9 the exception is the bytes that C 0.9 leaves
uninitialised.

rlmdb repairs the state where C left it. A C peer that converts such a
node, in a file that C made, still corrupts it. That is C's bug.

**Tests.**

* `interop/tests/write_differential10.rs`, `diff10_current_single_item`.
* `rlmdb/tests/write_differential.rs` for 0.9 with 2 KiB pages.
* `single_item_on_overflow_pages` in `rlmdb/tests/common/differential.rs`.
  C 0.9 and C 1.0 make the state, rlmdb changes it, and C audits and reads
  the result.

<a id="row-39"></a>
### Row 39: On OpenBSD C's map can keep stale pages after a write

**Where in C.** `mdb.c`, `MDB_Invalidate` on OpenBSD:

* 0.9 lines 86-93, called at lines 3486, 3491, 3520 and 4057.
* 1.0 lines 123-130, 4261-4296 and 5005.

It calls `msync(me_map + pos, len, MS_INVALIDATE)` with the written range
as it is, and ignores the return value.

**What C does.** OpenBSD has no unified buffer cache. So C drops the copy
in the map of what it wrote with `pwrite`.

`msync` requires an address on an OS page boundary. A page, or the second
meta page, may not start on one. That happens when the page size of the
environment is smaller than the OS page:

* LMDB 1.0 pages of 256 B to 2 KiB.
* A 0.9 environment made on a system with smaller pages.

The `msync` then fails with `EINVAL`, nobody notices, and the map keeps
the stale copy.

This was found by reading the code. It has not been reproduced.

**What rlmdb does.** `DataMap::invalidate` widens the range to whole OS
pages before `msync`, so it always takes effect. On other systems it is
not called.

**Interop impact.** None on the files. Only what the map of this process
shows is affected. On OpenBSD the stale map can make a C process read an
old meta page or old page contents.

<a id="row-40"></a>
### Row 40: The repair after a dead writer trusts a damaged meta page

**Where in C.** `mdb.c`, `mdb_mutex_failed` for the writer mutex (0.9
lines 10476–10477, 1.0 lines 12873–12874):

```c
meta = mdb_env_pick_meta(env);
env->me_txns->mti_txnid = meta->mm_txnid;
```

`mdb_env_pick_meta` (0.9 line 4078, 1.0 line 5026) compares the raw
`mm_txnid` of the two meta pages in the map.

**What C does.** The previous owner of the writer mutex can die while it
holds the mutex. The next locker learns this through `EOWNERDEAD`. This
happens with:

* the robust mutexes of Linux and FreeBSD,
* the SysV semaphores of 1.0 lock files on OpenBSD, NetBSD and DragonFly.

The next locker then publishes the larger raw txnid of the two meta pages
as `mti_txnid`, without validating either page. It clears dead readers and
marks the mutex consistent.

A damaged meta page does not stop it. Such a page has a bad magic or
version, which the open checks and no commit rewrites. The writer goes on
from the snapshot that `mti_txnid` now names. If the larger txnid is the
one of the damaged page, it goes on with that page's roots.

**What rlmdb does.** The repair finds the newest meta page as every such
lookup does, with `Environment::pick_meta`, which validates magic and
version. On a damaged page it therefore fails with `MDB_CORRUPTED`
(`LockRegion::lock_writer`). It then does what C does after any failed
repair (0.9 line 10492, 1.0 line 12889):

* It unlocks the mutex without marking it consistent.
* It leaves `mti_txnid` as it was.

A robust mutex that is unlocked this way cannot be recovered. Every later
lock of it, in any process, fails with `ENOTRECOVERABLE` until an
exclusive opener sets the lock file up again. This was checked with glibc.

A SysV semaphore is released normally. So the next locker is not told
about the dead owner and does not repair either.

Read transactions are not affected. Plain copies are, because they take
the writer mutex too.

This is not changed. The alternative is to operate on a damaged file.

**Interop impact.** None on the files, as the failed repair writes
nothing. With robust mutexes, the write transactions of every process, C
or Rust, then fail. C's repair would let them go on with the damaged file. Neither
opens that file again once it is closed, because `mdb_env_read_header`
validates both meta pages too.

This holds only when rlmdb is the first to lock the mutex after the death.
A C process that is first repairs it as C does.

<a id="row-41"></a>
### Row 41: On macOS a failed meta page sync leaves a commit half done

**Where in C.** `mdb.c`, `mdb_env_write_meta` on macOS (0.9 lines
4051–4056, 1.0 lines 4999–5004):

```c
if (mfd == env->me_mfd && MDB_FDATASYNC(env->me_mfd)) { rc = ErrCode(); return rc; }
```

This is the `F_FULLFSYNC` after the `O_DSYNC` `pwrite` of the meta page.

**What C does.** A failed sync returns the error. It does not set
`MDB_FATAL_ERROR`, and it does not write the old txnid back. C does both
after a failed `pwrite` (0.9 lines 4026–4049, 1.0 lines 4974–4997). A
failed `msync` with `MDB_WRITEMAP` is fatal too (0.9 lines 3983–3992).

The commit fails and `mti_txnid` stays at N. But the file keeps the
complete meta page of N + 1 until the next commit overwrites it. Meanwhile:

* A plain copy (`mdb_env_copyfd0`) pins N, stops at the last page of N and
  copies that meta page. The newest meta page of the copy then names pages
  that the copy lacks (`MDB_PAGE_NOTFOUND`).
* An `MDB_NOLOCK` handle takes N + 1, a commit that was reported failed.
  So does every handle once all processes have closed the environment.

This was found in review. The rlmdb port of the path once did the same. A
plain copy by another process failed with `MDB_PAGE_NOTFOUND` in both
formats.

**What rlmdb does.** A failed sync is a failed meta page write:

* The old `mm_last_pg` and `mm_txnid` are written back, as a best effort.
  This goes through the descriptor without `O_DSYNC`. With `MDB_WRITEMAP`
  it goes through the map. C leaves the new page there after a failed
  `msync`.
* The environment is fatal, so later transactions fail with `MDB_PANIC`.
* The commit returns the error of the sync.

There is one exception, the feature `split-freelist`. A commit that split
the pages it freed has a second meta page. If the sync of that page fails,
nothing is written back and the commit stands
(`docs/split-freelist-details.md` section 5.4).

Independently, a plain copy never writes a meta page newer than its
snapshot (`core::copy`, `COMPATIBILITY.md`). So copies of a file that a C
process left this way are readable.

**Interop impact.** None on sound files. After the failure the file holds
the old txnid, where C leaves N + 1. Processes still attached, C or Rust,
see N either way through `mti_txnid`.

A plain copy of a file that holds such a page differs from the copy of
`mdb_copy` in the commit part of that page, from `mm_mapsize` on.

**Tests.** `rlmdb/tests/robust_io_errors.rs`, `env_copy.rs`.

<a id="row-42"></a>
### Row 42: Windows readers stay alive while a handle to them is open

**Where in C.** `mdb.c`, `mdb_reader_pid` on Windows. Line 2724 calls
`OpenProcess(env->me_pidquery, ...)` with
`PROCESS_QUERY_LIMITED_INFORMATION`, then `WaitForSingleObject(h, 0)`.

**What C does.** The handle lacks the `SYNCHRONIZE` right. The wait
therefore always fails, and a failed wait counts as "alive".

A reader slot of a process that exited is only found stale once every
handle to that process is closed. `OpenProcess` then fails with
`ERROR_INVALID_PARAMETER`. A parent can keep the handle of a child it
started, as `std::process::Child` does until it is dropped. The dead
slots of the child then stay alive for C's `mdb_reader_check`.

**What rlmdb does.** `os::windows::pid_alive` also asks for
`SYNCHRONIZE`, so an exited process is dead at once. Where that right is
refused, as for another account's process, the process counts as alive,
as in C.

**Interop impact.** None on the files. rlmdb's `mdb_reader_check` clears
the slots of dead processes sooner than C's would. C peers keep C's
behaviour.

The interop stale-reader scenarios check both on Windows:

* While the harness holds a handle to the dead reader, C's check keeps
  its slot. That holds for the C peers and for `mdb_stat -rr`. rlmdb's
  check clears the slot.
* Once the handle is closed, C's check clears the slot too.

<a id="row-43"></a>
### Row 43: Windows truncates the size of a large lock file to 32 bits

**Where in C.** `mdb.c`, `mdb_env_setup_locks` on Windows:

* line 4890: `off_t size, rsize`
* line 4927: `rsize = (env->me_maxreaders-1) * sizeof(MDB_reader) + sizeof(MDB_txninfo)`
* line 4930: `SetFilePointer(env->me_lfd, rsize, NULL, FILE_BEGIN) != (DWORD)rsize`

**What C does.** The lock file for more than about 33 million readers is
2 GiB or more. C passes its size through 32 bits in several places:

* `SetFilePointer` takes a `LONG`.
* The check compares only the low 32 bits.
* With cl, `off_t` itself is the 32-bit `long` of the C runtime.

MinGW-w64 gcc predefines `__WIN64__`. For it, line 38 sets
`_FILE_OFFSET_BITS` to 64, so there `off_t` has 64 bits. cl predefines
only `_WIN64`.

For `mdb_load`'s `maxreaders=-1` the size is 256 GiB and 64 bytes. It
wraps to 64 bytes, and the lock file gets that size. What follows
depends on the toolchain:

* MinGW-w64 build: the view of the full size (line 4947) fails with
  `ERROR_ACCESS_DENIED`, error 5. `mdb_strerror` prints it with the text
  of `EIO`. The open fails.
* cl build: `rsize` is 64 too, so the view succeeds and so does the
  open. The writer mutex name and the reader table then lie past the end
  of the file. They are in the rest of the mapped page, which the system
  fills with zeros and never writes to the file.

**What rlmdb does.** The size is computed in 64 bits. The system refuses
a lock file that large. `ERROR_DISK_FULL` has been seen.

**Interop impact.** None on usable environments. No environment needs
such a lock file. The one of the cl build lacks the mutex name and the
reader slots that a peer would read.

**Tests.** `rlmdb-tools/tests/load.rs` checks rlmdb's error and the C
outcome of each toolchain.

<a id="row-44"></a>
### Row 44: The compacting copy writes shared pages once per path

**Where in C.** `mdb.c`, `mdb_env_cwalk` (0.9 line 9387, 1.0 line 11347).
This is the compacting copy. It is a depth-first walk that writes every
page it reaches. It does not check for pages it has reached before.

**What C does.** A damaged tree can have branch pages that share a
child. Two branches, or two slots of one branch, then name one page. A
branch can also point back up the tree.

The copy writes the shared pages once per path to them. With sharing at
every level that is exponentially many times. It goes on until the
cursor stack is full or the disk is. A full cursor stack, which a page
pointing back up causes, gives `MDB_CURSOR_FULL`.

This was seen in `rlmdb/tests/robust_mutation.rs`. A branch child
pointed to its own page. The copy of a 5 MB file then wrote 50 MB first.
That took minutes on a slow disk with the written-through copy target of
Windows.

**What rlmdb does.** The copy stops with `MDB_CORRUPTED` as soon as it
would hold more pages than the source snapshot (`mt_next_pgno`). A copy
that writes each reachable page once never does that
(`CopyWriter::limit` in `core/copy.rs`).

**Interop impact.** None. Only damaged files are affected, and the copy
fails either way. A copy of a sound environment is unchanged.

**Tests.** `rlmdb/tests/handbuilt.rs`.

<a id="row-45"></a>
### Row 45: Read-only handles can read an unpublished commit

**Where in C.** `mdb.c`:

* `mdb_txn_renew0`, the read-only branch (0.9 lines 2825–2827, 1.0
  lines 3365–3367):
  `if (!r->mr_txnid && (env->me_flags & MDB_RDONLY)) { meta = mdb_env_pick_meta(env); r->mr_txnid = meta->mm_txnid; }`.
* `mdb_env_pick_meta` (0.9 line 4078, 1.0 line 5026). It picks the meta
  page with the larger raw `mm_txnid` of the two.
* `mdb_env_write_meta` writes the meta page (0.9 line 4024, 1.0 line
  4972) before it publishes `mti_txnid` (0.9 line 4068, 1.0 line 5016).

**What C does.** While `mti_txnid` is 0, a read transaction of a
read-only handle pins and reads the newest meta page. It does not check
that anyone published that meta page.

An opener that sets up the lock file publishes the txnid of the newest
meta page (`mdb_env_share_locks`, 0.9 line 4703, 1.0 line 5781). So
`mti_txnid` is 0 until the first commit of a new environment is
published. The newest meta page is then that commit's in three cases:

* The commit is in flight. Its meta page is written but not yet
  published. The writer holds the writer mutex, and the reader takes
  none.
* The commit failed and left its meta page in the file
  ([row 41](#row-41)).
* Its writer died before publishing it, where the writer lock is not
  robust, as on macOS.

Writers begin from `mti_txnid`, as readers of writable handles do. Two
things follow:

* The reader returns data of a transaction that never committed, or that
  was reported as failed.
* The next writer is txnid 1 again. It allocates pages from the end of
  snapshot 0 and rewrites pages that the reader still reads.

This was found in review. A debugger stopped a Rust writer before the
sync of its meta page, and a read-only process read the value being
committed. C 0.9's `mdb_dump` reads it too. C 1.0's code is the same.

**What rlmdb does.** A read transaction pins and reads the snapshot that
`mti_txnid` names. In read-only handles it does that also while
`mti_txnid` is 0 (`RoTxn::take_snapshot` in `core/txn.rs`).

Taking the writer mutex around C's lookup was not done instead:

* It would make readers wait for writers.
* With a try-lock it would need this rule anyway while a writer is
  active.
* With the mutex free, the newest meta page can still be that of a
  failed commit or of an unrepaired dead writer. Writers do not build on
  those.

`mti_txnid` can be 0 although the data file holds commits. This happens
when an exclusive opener reset the lock file and failed before
publishing, and an opener waiting for its shared lock then attaches to
that lock file. Read-only handles then read the snapshot of meta page 0,
as writers and writable handles do there. C's read-only handles read the
newest meta page.

**Interop impact.** None on the files or the lock file. The reader
publishes `mti_txnid` in its slot, as every reader of a writable handle
does. So it pins no newer snapshot than C's would.

C peers keep C's behaviour, next to Rust writers as next to C ones. This
matters only in the window of the commit. A Rust writer whose sync fails
writes the old txnid back ([row 41](#row-41)).

**Tests.** `rlmdb/tests/robust_io_errors.rs` stops a commit after its
meta page write with `Environment::after_next_meta_write`.

<a id="row-46"></a>
### Row 46: The exclusive opener resets another program's SysV semaphores

**Where in C.** `mdb.c` 1.0, `mdb_env_setup_locks` with
`MDB_USE_SYSV_SEM`. That is used on OpenBSD, NetBSD and DragonFly. Lines
6098-6106 call `semget(ftok(fname, 'M'), 2, (mode & 0777) | IPC_CREAT)`,
then `semctl(semid, 0, SETALL, semu)` with `unsigned short vals[2]`.

**What C does.** `semget` returns an existing set of the key if that set
has at least two semaphores. `ftok` keeps only 8 bits of the device and
16 bits of the inode. So another program's set can have the key of the
lock file.

The exclusive opener resets whatever set it gets. `SETALL` reads one
value per semaphore of the set from the array of two elements. In a
larger set the first two semaphores become 1. The others get whatever
follows `vals` on the stack. The environment then locks the semaphores
of the other program.

This was found in review. rlmdb's port of the path did the same. A set
of three at the key, of the same user, went from `[11, 12, 13]` to
`[1, 1, <stack bytes>]`.

**What rlmdb does.** Before `SETALL` the exclusive opener checks the set
(`os::shared_lock`, `check_reusable`). The set must pass two checks:

* It must have exactly two semaphores. The check is that semaphore 2
  does not exist.
* It must be this environment's set. Either of these shows that:
  * The lock file that the opener is about to reset names it. The lock
    file must be a version 2 table of this platform, with `mti_magic`
    and `mti_format` checked, and its `mtb_semid` must be the id of the
    set. A process that died with the environment open leaves this
    behind, whoever it ran as.
  * The set is ours. It passes the check that C makes of every other
    opener: `IPC_STAT`, then `IPC_SET`. Only the owner, the creator and
    root pass `IPC_SET`.

Otherwise the open fails with `EEXIST`, and the set is left as it is. A
new lock file names no set. Another account's set that the lock file
does not name cannot be told apart from another program's set whose key
collides.

A set of two that we own is taken over whether it is named or not, as in
C. Nothing tells it apart from a set of another of our own programs.

**Interop impact.** None on the files or the lock file. An open fails
where C would overwrite another program's semaphores. That is the case
for:

* a larger set. C 1.0 does overwrite it, the third semaphore with a
  stack value. This was seen on OpenBSD.
* another account's set of two that the lock file does not name. The
  open fails until the owner removes the set (`ipcrm`) or opens the
  environment.

A process of another account can leave a set behind with the environment
open. rlmdb takes that set over, as C does, while the lock file names
it. It refuses the set like a colliding one once the lock file has been
deleted or reset by an opener of LMDB 0.9. After a deletion, OpenBSD
gave the new file the freed inode, so the key stayed the same.

A set that a C 1.0 exclusive opener has taken over is named in the lock
file afterwards, and rlmdb then takes it too. So the refusal protects
another program's set only while no C 1.0 process opens the environment
first.

**Tests.** The unit tests of `os::shared_lock` run this on the SysV
semaphores of macOS. A stand-in plays the `IPC_SET` refusal that another
account gets. It was checked by hand on OpenBSD with two accounts.

<a id="row-47"></a>
### Row 47: An opener fails when the last user closes meanwhile

**Where in C.** `mdb.c`, three functions:

* `mdb_env_setup_locks` (0.9 lines 4919 and 5075-5078, 1.0 lines 5998,
  6161-6164 and 6167-6173).
* `mdb_env_excl_lock` (0.9 line 4741, 1.0 line 5819).
* `mdb_env_close0` (0.9 lines 5268-5279, 1.0 lines 6552-6574), where the
  last user removes the semaphores.

The semaphores are of two kinds:

* POSIX named semaphores, on macOS, and on OpenBSD, NetBSD and DragonFly
  with 0.9 lock files.
* SysV sets, on those three systems with 1.0 lock files.

On Windows `mdb_env_close0` closes the handles of the named mutexes (0.9
lines 5260-5261, 1.0 lines 6544-6545) before it releases the lock file
(0.9 line 5290, 1.0 line 6584). An opener opens them with `OpenMutexA`
(0.9 lines 5070-5072, 1.0 lines 6155-6157).

**What C does.** The last user takes byte 0 of the lock file
exclusively. It then calls `sem_unlink` on the names, or `IPC_RMID` on
the set, before it closes the file.

An opener can fail at its exclusive probe while that process still has
the environment open. The opener then waits for a shared lock and gets
it once the closer has gone. It opens the names, or the set id, that the
lock file still holds. `sem_open` fails with `ENOENT`, or `IPC_STAT`
fails with `EINVAL`. The open of a sound environment fails with it.

On Windows nothing is removed. But the kernel destroys a named mutex
with its last handle. When the closer held the last handles, the
opener's `OpenMutexA` fails with `ERROR_FILE_NOT_FOUND`.

This was found in review. rlmdb's port did the same. Four processes
opened and closed one environment, in both formats:

* On macOS an open failed within a few dozen opens.
* On Windows three of the four failed within their first few opens.

**What rlmdb does.** `LockRegion::open` (`core/reader.rs`) handles the
case where `os::shared_lock`'s `attach` reports the semaphores gone, or
on Windows the mutexes. It closes the lock file, which releases its
shared lock. Then it starts again with the exclusive probe:

* If that probe succeeds, the opener creates new semaphores.
* If it fails, the opener waits until the process that creates them has
  finished its open.

Semaphores are still created only under the exclusive lock, so all
processes use the same ones.

The opener tries 100 times, with pauses of up to 2 ms. Then it fails
with `ENOENT`. At that point the lock file names semaphores or mutexes
that do not exist while other processes hold it, which is damage.

A handle opened with `MDB_PREVSNAPSHOT` keeps the exclusive lock until
its first commit. A read-only one keeps it until it is closed
([row 70](#row-70)). An opener that waits for such a handle meets the
same failure when that handle is the last user. On Windows this holds
alike for a C 1.0 holder and a C 1.0 waiter. The interop scenario
`prev_snapshot` lets an rlmdb peer wait there.

**Interop impact.** None on the files or the lock file. The retry is the
protocol of a new opener. C openers keep the race, next to rlmdb
processes as next to C ones.

**Tests.** `rlmdb/tests/lockfile_open_race.rs`.

<a id="row-48"></a>
### Row 48: C 0.9 opens files whose pages are too small for its keys

**Where in C.** `mdb.c`, `mdb_env_open2`. Line 4550 sets
`env->me_psize = meta.mm_psize` without a check. Also involved are the
constant `MDB_MAXKEYSIZE` (511, `mdb_env_get_maxkeysize`) and
`me_nodemax` (line 4595).

**What C does.** C 0.9 creates environments only with the page size of
the OS. That is 4 KiB or more on the systems it supports. But it opens a
data file of any page size.

Below 2 KiB its largest key does not fit:

* `me_nodemax` is smaller than a node with a 511-byte key and an
  overflow reference, which takes 527 bytes. `me_nodemax` is 502 at
  1 KiB and 246 at 512 B.
* A `P_LEAF2` page cannot hold two 511-byte `MDB_DUPFIXED` items.

A put of such items makes `mdb_page_split` copy one past the end of a
page (lines 8919, 8926). That is a heap overflow. At 512-byte pages it
happens with the first item. At 1 KiB it happens with the second item,
when that sorts first.

This was found in review.

**What rlmdb does.** A 0.9 file whose pages are below 2 KiB is refused
at open with `MDB_INVALID`, read-write and read-only. 2 KiB is the
smallest power of two that holds both (`Layout::min_pagesize`). rlmdb
once opened such files and panicked in the same split.

1.0 files keep the range of 1.0, from 256 B. Their largest key scales
with the page.

**Interop impact.** Only files that no 0.9 writer creates. A C 0.9
process opens a 0.9 file of pages from 256 B to 1 KiB, and rlmdb refuses
it. Files of 2 KiB pages open as before. C 0.9 opens those, and the
differential tests write them. Files of the OS page size open as before
too.

**Tests.** `rlmdb/tests/handbuilt.rs`.

<a id="row-49"></a>
### Row 49: A bad last page lets a writer overwrite a meta page

**Where in C.** `mdb.c`:

* `mdb_txn_renew0` (0.9 line 2868, 1.0 line 3419):
  `txn->mt_next_pgno = meta->mm_last_pg+1`.
* `mdb_page_alloc` (0.9 line 2389, 1.0 line 2907). It takes new pages
  from `mt_next_pgno` and checks them only against the end of the map.
* `mdb_env_open2` (0.9 line 4561, 1.0 line 5612):
  `minsize = (meta.mm_last_pg + 1) * meta.mm_psize`, which wraps.

**What C does.** Nothing checks that the `mm_last_pg` of a meta page
covers the meta pages.

* With 0, the first new page of a writer is page 1, a meta page. The
  first put of a transaction builds its root leaf there. The commit
  writes the leaf over meta page 1. After that the environment no longer
  opens (`MDB_INVALID`).
* With `(pgno_t)-1`, the first new page is page 0, the other meta page.

This was found in review.

**What rlmdb does.** A snapshot can record a last page below
`NUM_METAS - 1`, or `u64::MAX`. A transaction on such a snapshot fails to
begin with `MDB_CORRUPTED`, read or write (`TxnCore::set_snapshot`).
This holds also when another process wrote that meta page after the
open.

The open refuses `u64::MAX` in the meta page it reads (its
`checked_add`). It opens a file with 0, and the transactions of that
file then fail.

**Interop impact.** None on sound files. Every snapshot records at least
page 1, the last meta page. On such a damaged file a C process still
begins transactions, and a C writer overwrites the meta page as before.

**Tests.** `rlmdb/tests/handbuilt.rs`.

<a id="row-50"></a>
### Row 50: A damaged tree with shared pages is walked for hours

**Where in C.** `mdb.c`, the walks of a tree that follow its branch
pages. None of them checks a page against the pages it reached before.

* `mdb_cursor_next` and `mdb_cursor_prev` through `mdb_cursor_sibling`
  (0.9 lines 6006, 6091 and 5956, 1.0 lines 7884, 7972 and 7826).
* The record loop of `mdb_page_alloc` (0.9 line 2231, 1.0 line 2704).
* The users of these walks. They are the count of free pages in the
  compacting copy (`mdb_env_copyfd1`, 0.9 line 9622), `mdb_dump`
  (`mdb_dump.c` line 138) and `mdb_stat -f` (`mdb_stat.c` line 174).
* `mdb_drop0` (0.9 line 10126, 1.0 line 12462) with `mdb_freelist_save`
  (0.9 line 3281, 1.0 line 3983). `mdb_freelist_save` sorts the list
  with `mdb_midl_sort(free_pgs)` and writes it as it is.

**What C does.** In a damaged tree, branch pages can share a child. That
is, two branches, or two slots of one branch, name one page. C then walks
each page once per path to it. With sharing at several levels, that is
exponentially often. A 24-page file of 20 branch levels with a fan-out of
4 takes 4^20 leaf visits.

* A cursor walk and `mdb_dump` return the same records for hours.
* `mdb_stat -f` and the count of the copy read the free DB that long.
  For the copy, this holds before the limit of [row 44](#row-44)
  applies.
* `mdb_page_alloc` does the same inside a `put`. It holds the writer
  mutex, so every writer of the environment waits.

Emptying or dropping such a tree (`mdb_drop`) puts each page on the free
list once per path to it. The commit of a 7-page file of 3 levels with a
fan-out of 3 stores a record of 41 page numbers. `mdb_stat -ff` reports
it as "bad sequence". After that, writers hand pages out twice. C either
trips `mdb_tassert` in `mdb_page_dirty`, or it reuses a live page when
two transactions take one copy each. With 20 levels of 4, the list
outgrows memory.

This was found in review.

**What rlmdb does.** The keys of the free DB are unique transaction ids.
So the walks of the free DB fail with `MDB_CORRUPTED` at a key that is
not larger than the one before (`core::freelist::next_txnid_key`). These
walks are page allocation, the count of the copy and
`Environment::freelist`.

Every cursor counts the leaves that `cursor_next`, `cursor_prev` and
`MDB_PREV_MULTIPLE` step onto in one direction since the cursor was last
positioned from the root. The cursor fails with `MDB_CORRUPTED` when the
count goes beyond the pages of the snapshot plus the pages that its write
transaction allocated (`Walk` in `core/cursor.rs`, `TxnCore::walk_limit`).
A walk over a sound tree never gets there. This also holds while the
transaction changes the tree under the walk, since only an allocation
can put a leaf ahead of the cursor again. The limit bounds `mdb_dump`,
`mdb_stat` and every walk of a program.

`drop_db` and `clear_db` fail with `MDB_CORRUPTED`, and the transaction
fails with them, in two cases:

* their walk has visited more pages than the snapshot has, or
* the free list would hold more pages than that.

A commit whose free list names a page twice fails with `MDB_CORRUPTED`
instead of storing that list (`RwTxn::freelist_save`). The list must be
strictly descending.

**Interop impact.** None on sound files. No result changes.

A walk over such a damaged tree ends with `MDB_CORRUPTED`, where the walk
of C goes on for hours.

* `mdb_dump` exits with 1 after what it printed.
* `mdb_stat -f` ends its walk at the error, as C does, and reports what
  it read.

A drop of such a tree fails in rlmdb. In C it commits a free list that
C and Rust writers then trip over.

**Tests.** `rlmdb/tests/handbuilt.rs`, `rlmdb-tools/tests/dump.rs`.

<a id="row-51"></a>
### Row 51: The 1.0 chunked map fails assertions in the write path

**Where in C.** `mdb.c` 1.0 with `MDB_REMAP_CHUNKS`, the chunked map.
`mdb_env_set_encrypt` turns it on too (line 12167). Two assertions fail:

* `mdb_page_dirty` (line 2682) has `mdb_tassert(txn, rc == 0)` after
  `mdb_mid2l_insert`. It fails when a page id is already in the dirty
  list.
* `mdb_page_touch` (line 3048) has `mdb_cassert(mc, mp->mp_pgno !=
  pgno)`. It fails when a touched page is given its own number.

**What C does.** For some sequences of operations, the write path fails
these assertions and aborts the process.

This was seen with the upstream programs `mtest_remap` and `mtest_enc`
on OpenBSD 7.9 arm64, with base clang and 4 KiB pages. There `rand()` is
random unless it is seeded with `srand_deterministic`.

* About half the runs of `mtest_remap` abort.
* About one in five runs of `mtest_enc` abort.
* The fixed sequences that the programs get on Linux and macOS never
  abort.

The cause has not been narrowed down further.

**What rlmdb does.** rlmdb has no chunked map. `MDB_VL32` and
`MDB_REMAP_CHUNKS` are not implemented (`AGENTS.md` §9), so there is
nothing to port. The two programs are left out of the 1.0 oracle tests
on OpenBSD (`interop/tests/oracle10.rs`, `audit10.rs`).

**Interop impact.** None for rlmdb. The C process aborts in its own write
transaction, before anything reaches the file. The kernel releases its
SysV writer semaphore (`SEM_UNDO`), and the next writer recovers. A C 1.0
peer in that mode can disappear in the middle of a test.

<a id="row-52"></a>
### Row 52: A failed meta write on OpenBSD leaves the maps stale

**Where in C.** `mdb.c`, `mdb_env_write_meta` on OpenBSD (0.9 lines
4034–4049, 1.0 lines 4982–4997).

A `pwrite` or a sync of the meta page can fail. C then writes the old
`mm_last_pg` and `mm_txnid` back with a plain `pwrite`. Then it does
`goto fail`, which sets `MDB_FATAL_ERROR`. The `MDB_Invalidate` of the
page (0.9 line 4057, 1.0 line 5005) is only reached on success.

**What C does.** OpenBSD keeps the mapped pages of a file apart from the
file. Neither the failed write nor the write-back is invalidated.

So every map of the data file still shows the page as it was before the
commit. That holds for the map of the writer and for the maps of other
processes. `pread`, in contrast, shows the page that was written back.
That page has the old transaction id and last page, and the database
roots of the commit.

The environment is unusable after `MDB_FATAL_ERROR` anyway. A new opener
reads both meta pages with `pread` and picks the other, newer one either
way. Only a plain copy taken from a map (`mdb_env_copyfd0`) differs in
that meta page from a copy taken through `pread`.

**What rlmdb does.** The same. `write_meta` in `core/commit.rs` mirrors
the C sequence, invalidation included.

On OpenBSD, `robust_failed_meta_sync_is_fatal` in
`rlmdb/tests/robust_io_errors.rs` does not compare its copy with the copy
of C byte for byte.

**Interop impact.** None. Both implementations leave the same file and
the same stale map.

<a id="row-53"></a>
### Row 53: `mdb_load` reads header values with `sscanf`

**Where in C.** `mdb_load.c` (0.9 lines 113–132, 1.0 lines 118–149)
reads `mapsize=`, `maxreaders=` and, in 1.0, `db_pagesize=` with
`sscanf("%zu"` or `"%u")`. `mdb_env_set_maxreaders` (0.9 line 4245) takes
any count above zero.

**What C does.** `sscanf` accepts a sign, leading blanks and trailing
junk.

* `maxreaders=-1`, or `-1x`, means four billion readers. The lock file
  of the loaded environment is then 256 GiB. It is a sparse file where
  the file system has sparse files. Where it has not, as with exFAT, the
  file is written out in full. Windows backs it in full when it is
  mapped.
* `mapsize=-1` is recorded in the meta page of the new file as a map size
  of 2^64-1. No later open can map that size unless it calls
  `mdb_env_set_mapsize` itself. `mdb_stat`, `mdb_dump` and `mdb_load` all
  fail.

`mdb_dump` only ever writes plain decimals of the values of the
environment. In both tools, 0 means the default.

**What rlmdb does.** `rlmdb_load` takes only a plain decimal that fits
the field. For `maxreaders=` and `db_pagesize=` that is 32 bits. It
refuses anything else as "invalid <keyword>". That is the message of C
for a value that `sscanf` cannot read.

A plain `maxreaders=` above `MAX_READERS_LIMIT` is "invalid maxreaders"
too, since the library refuses such counts ([row 60](#row-60)).

**Interop impact.** None. No environment is created for input that C
would have accepted.

<a id="row-54"></a>
### Row 54: `mdb_env_set_maxdbs` takes any count

**Where in C.** `mdb.c`, `mdb_env_set_maxdbs` (0.9 line 4237, 1.0 line
5231). In 0.9 it sets `me_maxdbs = dbs + CORE_DBS` without a check.

Transactions allocate `me_maxdbs` slots. In 0.9 lines 5174–5175 the size
of that allocation is an `int`. `mdb_txn_begin` allocates the slots for
each transaction.

**What C does.** Any count is taken.

* `UINT_MAX` wraps the table to one slot, and the entry of the main DB
  overflows the heap.
* Above about 35 million, the size of the preallocated write transaction
  overflows `int`. That gives `ENOMEM`, then an undersized allocation and
  heap corruption.
* Every transaction allocates about 61 bytes per slot. With counts in the
  millions, each `mdb_txn_begin` costs that much.

`mdb_env_set_maxdbs(env, -1)` is a plausible way to say "unlimited".

**What rlmdb does.** A `max_dbs` beyond `MAX_DBS_LIMIT` (`rlmdb::consts`,
1,048,576) is `EINVAL`. `mdb_env_set_maxdbs` returns it, and so does
`EnvironmentBuilder::open`.

Within the limit, rlmdb does as C does. It allocates a slot table at the
open and one for each transaction.

**Interop impact.** None. A count that C works with, below its own break,
is accepted alike. No file is involved.

<a id="row-55"></a>
### Row 55: `mdb_load` turns a flag on for any value in the header

**Where in C.** `mdb_load.c` (0.9 lines 133–141, the same in 1.0). A
header line `<flag>=<anything>` sets the flag with `flags |= bit`. Only
the `=` after the name is checked.

**What C does.** `dupsort=0`, `dupsort=` and `integerkey=no` turn the
flag on, silently. The flag is stored in the database for good. The
result is duplicates instead of overwrites, with `MDB_BAD_VALSIZE` for
values over 511 bytes, or another sort order.

`mdb_dump` writes `<flag>=1` for a flag that is set and nothing for a
flag that is clear.

**What rlmdb does.** `rlmdb_load` takes `1`. It refuses any other value
as "invalid <flag> <value>".

**Interop impact.** None. No database is created for input that C would
have accepted.

<a id="row-56"></a>
### Row 56: `MDB_CURRENT` on a duplicate can misplace the new item

**Where in C.** `mdb.c`, `_mdb_cursor_put` with `MDB_CURRENT` on a
duplicate in a sub-DB tree. The put goes through the sub-cursor (0.9 line
7162, 1.0 line 9041) with `xflags = MDB_CURRENT|MDB_NOSPILL`. That put
reaches `current:` (0.9 line 7023, 1.0 line 8909).

* An item of the same size is copied over the old key. Then C does `goto
  fix_parent` (0.9 lines 7105–7106, 1.0 lines 8985–8986). With
  `MDB_DUPFIXED` this is the `P_LEAF2` path (0.9 line 6850, 1.0 line
  8737).
* An item of another size takes `goto new_ksize` (line 7104). This is 0.9
  only, from ITS#8447. C does `mdb_node_del` and `mdb_node_add` at the
  same index (lines 7111 and 7127). It skips the `fix_parent` (0.9 line
  6857, 1.0 line 8744).

**What C does.** C keeps the new item in the leaf of the old one, at the
index of the old one. It never compares the new item with the branch keys
around the leaf. Those keys need not be items of the leaf: deleting the
first item of a leaf leaves its key in the branch above.

So an item can sort where the old one is, as `lmdb.h` requires, and
still end up where searches do not look. This happens in two cases:

* (a) The first item of a leaf other than the leftmost is replaced by one
  of another size that sorts before the branch key above the leaf. This
  is C 0.9. An item of the same size is right, because `fix_parent` makes
  it that key.
* (b) The last item of a leaf other than the rightmost is replaced by one
  of any size that sorts at or after the branch key of the next leaf.
  This is C 0.9 and 1.0, `MDB_DUPFIXED` too.

`MDB_GET_BOTH` then returns `MDB_NOTFOUND` for the new item. A later put
of an item between the new item and that key lands in the other leaf.
`mdb_dump` then lists the committed duplicates out of order. That is a
corrupt file from a correct program.

In case (a), C 1.0 stores a wrong item instead, because it lacks
ITS#8447. See
[replacing a duplicate](#v10-its8447-replace-dup) in the section
"LMDB 1.0".

Sub-pages hold one leaf and are not affected.

This was found by the fuzzer of the Go port.

**What rlmdb does.** In exactly these two cases, `MDB_CURRENT` deletes
the item and puts the new one. It does so before the spill check and the
page touch. This is what `mdb_cursor_del` followed by `mdb_cursor_put`
would do. It is also what `lmdb.h` describes for `MDB_CURRENT` with
another size. Rows [15](#row-15) and [38](#row-38) are handled the same
way. The code is `RwTxn::current_dup_outside_leaf`, then
`RwTxn::replace_current`.

* Searches find the item.
* The cursor is on it.
* Other cursors on the old item end where the delete leaves them.

The keys are compared with the comparator of the sub-DB, as searches
compare them. That is `MDB_REVERSEDUP`, `MDB_INTEGERDUP` or a custom
one.

Every other replacement is done in place as in C, in both formats.

**Interop impact.** C peers read and change the file correctly.

Its pages differ from those of an in-place C replacement only in these
two cases, which C gets wrong. There they are the pages that C's
`mdb_cursor_del` and `mdb_cursor_put` leave, page for page.

A C writer that replaces an item in this way still corrupts the file.
That is C's bug.

**Tests.**

* `rlmdb/tests/write_differential.rs` `diff_current_dup_outside_leaf`
  checks 0.9 at the page size of the OS. It compares all bytes except the
  ones that C 0.9 leaves uninitialised.
* `interop/tests/write_differential10.rs`
  `diff10_current_dup_outside_leaf` checks 1.0 at 256 B to 64 KiB pages.
* Both also check that the other replacements stay in place.

<a id="row-57"></a>
### Row 57: `mdb_env_map` can cut off committed pages

**Where in C.** `mdb.c`, `mdb_env_map`, on two kinds of systems:

* On Windows without `MDB_WRITEMAP` (line 4136), with
  `SetFilePointer(env->me_fd, sizelo, &sizehi, 0)` and
  `SetEndOfFile(env->me_fd)`. It is called by `mdb_env_open2` (line 4581)
  and `mdb_env_set_mapsize` (line 4223). This is 0.9 only. 1.0 maps a
  reserved section and never sets the length.
* On Unix with `MDB_WRITEMAP`, in both releases (0.9 line 4162, 1.0 line
  5150), with `ftruncate(env->me_fd, env->me_mapsize)`.

**What C does.** In these two cases a writable environment sets the data
file to its map size outright, also when the file is longer. C decides that
size from a meta page that it read before, without the writer mutex.

* While another process maps more of the file, `SetEndOfFile` fails with
  `ERROR_USER_MAPPED_FILE` (1224). The open fails with it.
* Otherwise a longer file is cut to the map size.

Cutting is harmless for the pages C knew of. But another process may have
done three things after C read its meta page:

* grown the file, with a larger map,
* committed pages past the size of C, and
* closed its view.

Those pages are then cut off.

This was reproduced with that window held open. A script took the two
steps of the opener with a pause between them. Meanwhile a C 0.9 writer
with a 64 MiB map committed 20 MB. The cut file failed `verify`.

**What rlmdb does.** rlmdb only extends the file (`os::extend_file`). It
never shortens it, also not with `MDB_WRITEMAP`.

With a lock file that it does not hold exclusively, rlmdb reads the size
again. It extends the file while it holds the writer mutex
(`extend_for_map` in `core/env.rs`). Every commit is made under that
mutex. So no page can be committed past the size that rlmdb read before
it extends.

rlmdb opens next to a process with a larger map.

Without a lock file, other processes are the job of the caller, as in C.

**Interop impact.** None on the format. A data file that is longer than
its map is valid for every reader.

C 0.9 openers keep the behaviour of C. They can still cut a commit as
above.

An rlmdb opener whose file is shorter than its map waits for a running
write transaction before it extends the file. C does not wait.

**Tests.** `interop/tests/file_length.rs` checks both on Windows. The
ordering is tested in `core/env.rs`. `rlmdb/tests/write_map.rs` checks
that the file is not shortened with `MDB_WRITEMAP`.

<a id="row-58"></a>
### Row 58: `MDB_CURRENT` with another key can store it out of order

**Where in C.** `mdb.c`, `_mdb_cursor_put` with `MDB_CURRENT` through a
main cursor and a key other than the cursor's key. C checks only
`C_INITIALIZED`, never the key (0.9 line 6756, 1.0 line 8643).

At `current:` (0.9 line 7023, 1.0 line 8909) C handles the data in three
ways:

* Data of the same size is copied over the old data (0.9 line 7101, 1.0
  line 8983).
* So is data that fits the overflow pages it replaces, where those pages
  are the transaction's own (0.9 line 7083, 1.0 line 8966).
* Other data goes through `new_ksize`. C does `mdb_node_del` (0.9 lines
  7110–7111, 1.0 line 8990). Then it does `mdb_page_split` or
  `mdb_node_add` with the caller's key at the index of the cursor
  (0.9 lines 7124 and 7127, 1.0 lines 9003 and 9006).

C rebuilds an `MDB_DUPSORT` node for flags other than `MDB_CURRENT`
alone, when the put converts a single item or grows a sub-page. It does
`mdb_node_del` (0.9 line 7020, 1.0 line 8906), then `goto new_sub`. The
rebuilt node gets the caller's key in the same way.

**What C does.** `lmdb.h` requires the caller's key to match the cursor's
key. With another key, the result depends on the data:

* Data of the same size, or data that fits the overflow pages in place,
  is stored under the old key. The caller's key is silently
  ignored.
* Data of another size, data that goes to or from overflow pages, and
  data that needs more of them is stored under the caller's key, at
  the position of the cursor. The leaf is then out of order. Searches for
  the new key and for keys around it can miss. A split can make the wrong
  key a branch key.

Later puts and deletes on the leaf go where its order sends them. That
differs between implementations. rlmdb once wrote the caller's key,
as C does. On one of the scripts of the Go port's fuzzer, rlmdb then
leaked a page where C did not. Both files were out of order. The leak was
rlmdb's. The abort of a nested transaction closed the handle of a
database whose record a search of the leaf missed ([row 19](#row-19)).

This was found by the fuzzer of the Go port.

**What rlmdb does.** `MDB_CURRENT` through a main cursor puts the cursor's
key, whatever key the caller passed (`RwTxn::current_key_if_other`). This
holds for data of every size, on overflow pages and in `MDB_DUPSORT` nodes.
It includes the delete and insert of rows [15](#row-15), [38](#row-38) and
[56](#row-56). `MDB_CURRENT` never stores another key.

A key that the comparator of the database calls equal to the cursor's key
counts as that key. It is written where C writes it. Only a custom
comparator, or integer keys of the wrong size ([row 7](#row-7)), make such a
key with other bytes.

The caller's key still decides `MDB_BAD_VALSIZE` and the spill
estimate, as in C.

**Interop impact.** None on the format. C peers read and change the file
correctly.

* For a caller that passes the cursor's key, the file is C's, page for page.
* For another key, it is the file that C writes for the cursor's key. Where
  C keeps the old key, that is also the file C writes for the other key.

A program that passes a wrong key gets the cursor's key kept, as C
does for data of the same size. A C writer that is passed a wrong key
still leaves the leaf out of order. That is C's bug.
[Row 19](#row-19) says what the abort of a nested transaction does in
such a main DB.

**Tests.**

* `rlmdb/tests/write_differential.rs` `diff_current_other_key`.
* `interop/tests/write_differential10.rs` `diff10_current_other_key`, 1.0
  at 256 B to 64 KiB pages.
* Both use the `cw` op of `writeops`, which gives C the cursor's key. The
  generated scripts of both use it too.
* `rlmdb/tests/write_api.rs` `current_with_another_key`.

<a id="row-59"></a>
### Row 59: Moves after a failed exact search use a stale sub-cursor record

**Where in C.** `mdb.c`, the record `mx_db` of the sub-cursor after a
failed exact search. The steps involved:

* `mdb_cursor_set` clears the `C_INITIALIZED` flag of the sub-cursor
  (0.9 line 6185, 1.0 line 8070). It fails before `mdb_xcursor_init1`, so
  `mx_db` and `mc_pg[0]` keep what they held.
* The fixup loop of a put (0.9 line 7192, 1.0 line 9071) calls
  `mdb_xcursor_init2`. That function skips a sub-cursor that is not
  initialised (0.9 line 7799, 1.0 line 9679).
* `mdb_cursor_next` and `mdb_cursor_prev` enter the sub-cursor (0.9
  lines 6030 and 6111, 1.0 lines 7908 and 7992). Its `mdb_cursor_first`
  and `mdb_cursor_last` (0.9 lines 6016 and 6098, 1.0 lines 7894 and
  7979) search from the held `md_root` (`mdb_page_search`, 0.9 line 5797,
  1.0 line 7634). For a sub-page, the held page number is that of the
  main leaf (0.9 lines 6894 and 7754, 1.0 lines 8781 and 9636).
* `mdb_cursor_count` returns the held `md_entries` (0.9 line 7921, 1.0
  line 9802).
* A `C_DEL` mark that `mdb_cursor_del0` set on the sub-cursor (0.9 line
  8722, 1.0 line 10622) stays.

**What C does.** A failed `MDB_SET`, `MDB_SET_KEY` or `MDB_GET_BOTH` of a
missing key leaves the cursor on the node of the next key. The sub-cursor
is reset. If that key has duplicates, the next move enters them with the
record that the sub-cursor last held. The moves are `MDB_NEXT`,
`MDB_PREV`, `MDB_NEXT_DUP`, `MDB_PREV_DUP` and `MDB_NEXT_MULTIPLE`.

What follows depends on whose record the sub-cursor held.

* (a) The record of the key itself, from before other cursors added
  duplicates.
  * The count after the move is the old one. For example it is 1,200 for
    1,201 duplicates. It is also 3 for 4 on a `MDB_DUPFIXED` sub-page
    that had room for the item.
  * After a root split of the sub-DB, the walk sees only the old root
    and goes on to the next key. It saw 455 of 1,200 duplicates, 454 with
    C 1.0, and 1,023 of 2,200 with `MDB_DUPFIXED`.
  * The put can have moved the sub-page of the node. A `MDB_DUPSORT`
    sub-page given one item does that, and so does a `MDB_DUPFIXED` one
    given two with `MDB_MULTIPLE`. C then searches the main leaf as the
    sub-tree. `MDB_PREV` returns the next key as a duplicate. `MDB_NEXT`,
    or the next move, calls `mdb_xcursor_init1` on the sub-cursor, whose
    `mc_xcursor` is NULL, and crashes (0.9 lines 6401 and 7747, 1.0 lines
    8287 and 9621). Segmentation faults were seen with both.
  * A sub-page that became a sub-DB gives garbage. In one case C 0.9
    returned an item of 25,344 bytes and walked out of order. C 1.0
    counted too few.
* (b) The record of the key the cursor was on before the search. C walks
  the duplicates of that key under the found key and counts them. It does
  so in read transactions too.
* (c) No record, for a cursor that was never on duplicates. That is
  [row 6](#row-6), where C asserts.

A delete can also leave a `C_DEL` mark on the sub-cursor. That happens
with `mdb_del` of the key under the cursor ([row 29](#row-29)). The mark
makes `MDB_NEXT` and `MDB_NEXT_DUP` return the first duplicate twice.
This also happens with a right record. An `MDB_GET_CURRENT` in between
clears the mark.

The bug was found by the fuzzer of the Go port.

**What rlmdb does.** A move can enter a sub-cursor that is not
initialised. It then first sets the sub-cursor up from the node, as
`mdb_xcursor_init1` does, but does not position it (`reenter_dups` in
`core/cursor.rs`). Then it takes C's steps: `mdb_cursor_first` or
`mdb_cursor_last` from the root of the key's own duplicates. The walk
sees each duplicate once and in order. The count after the move is that
of the key, and the mark is gone.

Only a failed exact search leaves a main cursor on such a node.

These are kept as in C:

* the position that the search leaves,
* `mdb_cursor_count`, `MDB_GET_CURRENT`, `MDB_FIRST_DUP` and
  `MDB_LAST_DUP` right after the search (`EINVAL`),
* `MDB_PREV_MULTIPLE` (`MDB_NOTFOUND`),
* moves from past the end of a leaf (rows [4](#row-4) to [6](#row-6) and
  [8](#row-8)).

Where C's record is the key's own and has no mark, the results are C's.

**Interop impact.** None on the files. This is a read path. Puts and
deletes write what they wrote before (`rlmdb/tests/write_differential.rs`).
Only the API differs: the results of these moves and the counts after
them. C peers are unaffected.

**Tests.**

* `rlmdb/tests/write_api.rs` `moves_after_a_failed_search` covers both
  formats, 1.0 also at 256 B and 1 KiB pages. It covers `MDB_DUPSORT`
  and `MDB_DUPFIXED`, in write and in read transactions.
* `rlmdb-capi/tests/c/capi_write.c` `test_moves_after_failed_search`
  checks C's results where C survives.
* `rlmdb/tests/model.rs` moves cursors after failed searches, with puts
  of other cursors in between.
* The cursor differentials against C (`rlmdb/tests/c_databases.rs`,
  `handbuilt.rs`, `write_review.rs`) accept C's result for such a move
  when Rust's result is on the key's own duplicates (`stale_dup_record`
  in `rlmdb/tests/common/mod.rs`). They stop comparing the round there.
* A move can give the same item in both, when C's record and the key's
  own end, or start, with the same value. The random differential then
  accepts the first later difference while either cursor is still on
  that key, and stops there.

<a id="row-60"></a>
### Row 60: `mdb_env_set_maxreaders` accepts counts that need a huge lock file

**Where in C.** `mdb.c`, `mdb_env_set_maxreaders` (0.9 line 4245, 1.0
line 5241). `readers < 1` is its only check on the count. The lock-file
size comes from `mdb_env_setup_locks` (0.9 line 4927, 1.0 line 6006):
`(me_maxreaders-1) * sizeof(MDB_reader) + sizeof(MDB_txninfo)`.

**What C does.** Any count above zero is taken. The first opener sets
the lock file to 64 bytes per slot plus the header. At four billion
slots that is 256 GiB. `mdb_env_set_maxreaders(env, -1)` asks for that,
and so does `maxreaders=-1` in the input of `mdb_load` ([row 53](#row-53)).

* Where the file system has sparse files, the lock file is a sparse
  file.
* Where it has not, as with exFAT, the file is written out in full.
* Windows backs the file in full when it is mapped.

No count near that is of use. Each reader slot is a thread or process
with a read transaction open.

**What rlmdb does.** A `max_readers` beyond `MAX_READERS_LIMIT`
(`rlmdb::consts`) is `EINVAL`. The limit is 1,048,576, which makes a
lock file of 64 MiB. The error comes:

* from `mdb_env_set_maxreaders`, which also keeps C's `EINVAL` for 0 and
  for an open environment,
* at `EnvironmentBuilder::open`, before any file is created,
* as "invalid maxreaders" in `mdb_load`.

An existing lock file can have a larger table. rlmdb attaches to it with
the count that its size gives, as C does (`LockLayout::readers_in_file`,
`LockRegion::open`, tested by `rlmdb/tests/rust_env.rs`
`lock_file_beyond_the_reader_limit_is_attached_to`).

**Interop impact.** None. A count that C works with is accepted alike,
and the format of the lock file is unchanged. A Rust process opens an
environment whose lock file a C process made larger.

<a id="row-61"></a>
### Row 61: Commit or abort after an empty or failed prepare frees `me_txn0`

**Where in C.** `mdb.c` 1.0, `mdb_txn_prepare` (line 4659) through
`_mdb_txn_commit`, and then `mdb_txn_end`.

**What C does.** A program can prepare a transaction that has no change,
or whose prepare fails, and then commit or abort it, as two-phase commit
does. That frees memory that LMDB owns. The next `mdb_txn_begin` writes
to the freed transaction. AddressSanitizer reports a heap-use-after-free
in `mdb_txn_renew0`. `mdb_env_close` then frees the transaction a second
time. After an empty prepare the commit also returns `MDB_BAD_TXN`,
although nothing was to be written.

This is how it happens. `mdb_txn_prepare` ends the transaction where a
commit would end it, in two cases:

* A transaction with nothing to write takes `goto done` at line 4574.
  That is an empty commit, and `mdb_txn_end` runs at line 4642.
* A transaction that fails goes to `fail:`, and `_mdb_txn_abort` runs at
  line 4647.

`mdb_txn_end` then marks `me_txn0` finished and unlocks the writer mutex.
`me_txn0` is the write transaction that the environment preallocates.
`mdb_txn_end` does not free it (line 3767).

After a prepare, `lmdb.h` allows only `mdb_txn_commit` or
`mdb_txn_abort`. Either call ends the transaction again:

* `_mdb_txn_commit` sees `MDB_TXN_FINISHED` (line 4424) and aborts.
* `mdb_txn_end` of a finished write transaction keeps `MDB_END_FREE`
  (line 3817) and frees `me_txn0` (line 3820).

A second `mdb_txn_prepare` of such a transaction does the same as the
commit.

**What rlmdb does.** The prepare ends the transaction as C's does.
Nothing is written and the writer lock is released. `PreparedTxn::commit`
and `abort` have nothing left to do.

Through the C API the handle stays allocated:

* `mdb_txn_commit` returns 0 after an empty prepare and `MDB_BAD_TXN`
  after a failed one.
* `mdb_txn_abort` frees the handle.
* A second prepare returns `MDB_BAD_TXN`.

**Interop impact.** None. No state of the file or the lock file is
involved. The return code of `mdb_txn_commit` after an empty prepare
differs: 0 where C returns `MDB_BAD_TXN`.

<a id="row-62"></a>
### Row 62: A second rollback after an odd txnid destroys both snapshots

**Where in C.** `mdb.c` 1.0, `mdb_env_rollback` (line 4668). The check
that a previous snapshot exists is `!metas[previous]->mm_txnid` (line
4677). The meta page that a rollback writes gets `mm_txnid = txnid & 1`
(line 4684). That value selects the page in `mdb_env_write_meta`, and it
is 1 for an odd txnid.

**What C does.** Take the rollback of an odd txnid `N`. Afterwards the
meta page of `N` holds no snapshot: it has zero DB records and an
`mm_last_pg` of 2^64-1. But it has txnid 1. So a second rollback, of
`N - 1`, passes the check and overwrites the other meta page as well.
Both meta pages then hold no snapshot. In one case `mdb_env_info`
reported last txnid 1 and last page 2^64-1, and readers read root page
0.

`lmdb.h` says that the call may not be made twice in a row. It documents
`MDB_CANT_ROLLBACK` for "a rollback has already been done". C returns
that only after an even txnid.

**What rlmdb does.** It returns `MDB_CANT_ROLLBACK` and writes nothing
in two cases:

* The previous meta page does not hold a snapshot that a commit wrote.
  That is so when its last page is below the meta pages or is 2^64-1
  ([row 49](#row-49)).
* The newest meta page is not on the page that its txnid selects. Only a
  damaged file has equal txnids on both meta pages.

**Interop impact.** None. rlmdb refuses where C destroys the
environment. Files that a C process rolled back once are read as C reads
them.

<a id="row-63"></a>
### Row 63: `mdb_env_rollback` ignores the readers of the snapshot

**Where in C.** `mdb.c` 1.0, `mdb_env_rollback` (line 4668). It does not
look at the reader table.

**What C does.** A read transaction can use the snapshot that is being
rolled back. It keeps reading its pages, and the rollback makes those
pages free. Either the free list of the previous snapshot names them, or
they lie past its last page. So the next writer overwrites them under
the reader, and MVCC is broken.

`lmdb.h` forbids "other operations, by any processes, between the
preceding `mdb_txn_commit` and this call". A reader that began meanwhile
breaks that rule, but nothing checks it.

**What rlmdb does.** It returns `MDB_CANT_ROLLBACK` and writes nothing
while a reader slot pins the txnid. With a lock file, the slots of other
processes count too. Without one, the slots of this process count.

The check is free of races. The steps are:

1. The previous snapshot is published in `mti_txnid`.
2. The reader table is checked.
3. The meta page is written.

A reader re-checks `mti_txnid` after it has stored its txnid
(ITS#7970).

The slot of a dead reader counts until `mdb_reader_check` clears it.

**Interop impact.** None on the files. A C 1.0 process still rolls back
under a reader, also under a Rust reader.

<a id="row-64"></a>
### Row 64: A rollback publishes a wrong txnid and can lose the trees

**Where in C.** `mdb.c` 1.0, `mdb_env_rollback` with
`mdb_env_write_meta`.

* `mdb_env_write_meta` publishes the txnid of its transaction in
  `mti_txnid` (line 5016). That happens before `mdb_env_rollback` sets
  the txnid of the previous snapshot (line 4691).
* After a failed write, `mdb_env_write_meta` writes back only the old
  `mm_last_pg` and `mm_txnid` (lines 4985-4992), over the zeroed DB
  records.

**What C does.** There are two problems.

* (a) For a moment `mti_txnid` is `txnid & 1`, that is 0 or 1. A reader
  that begins then pins that snapshot. It reads the meta page that
  `txnid & 1` selects (lines 3363, 3381), which is the one just zeroed.
* (b) The write of the meta page can fail during a rollback, for example
  with `ENOSPC`, `EIO` or a failed sync. If the write-back succeeds, the
  meta page of the current snapshot then keeps its txnid and last page
  but has empty trees. The process then gets `MDB_PANIC`.

**What rlmdb does.**

* (a) `mti_txnid` changes once, to the previous snapshot, before the
  page is written (see [row 63](#row-63)).
* (b) The old meta page is written back whole. So the current snapshot
  is intact if the write-back succeeds. The process gets `MDB_PANIC` as
  in C.

**Interop impact.** None. The files and the lock file end as C leaves
them after a successful rollback.

<a id="row-65"></a>
### Row 65: An incremental load writes the meta pages first, without a sync

**Where in C.** `mdb.c` 1.0, the incremental backups.

* `mdb_env_incr_dumpfd` writes the newer meta pages first (lines 11880
  and 11889). Then it writes the newer pages from page 2 up (line
  11904).
* `mdb_env_incr_loadfd` (line 11978) is what `mdb_load -i` uses. It
  writes the stream in its order, each page at its `mp_pgno`, through
  `me_fd`. It does not sync, and it takes no lock.

**What C does.** The meta pages of the base copy are overwritten before
the pages they point to.

* After two or more commits since the base, both meta pages are in the
  stream, so both are replaced.
* After one commit, the tree of the other meta page may already be
  overwritten by pages that the stream reuses.

A load can stop early: by a crash, a full disk or a truncated stream
([row 66](#row-66)). It then leaves meta pages that point at pages that
were never written. Without a sync, even a finished load may reach the
disk in another order.

Nothing keeps other processes out. `lmdb.h` only forbids them.

`lmdb.h` also requires that the environment is opened with
`MDB_WRITEMAP`. Neither the load nor `mdb_load -i` needs that or does
it:

* The load writes with `write`, not through the map.
* `mdb_load -i` opens the environment with the flags of the command line
  (line 424 of `mdb_load.c`).

After the load, C leaves the old `mti_txnid`. The next transaction that
the loading handle begins takes it, with whichever loaded meta page has
its parity. A commit then may be dropped at the next open.

**What rlmdb does.** A stream can hold several dumps. A meta page that
follows data pages begins the next dump. For each dump, rlmdb:

1. holds the meta pages of the dump back,
2. writes its data pages,
3. syncs the data file,
4. writes the held meta pages,
5. syncs again.

It syncs whatever `MDB_NOSYNC` says.

An interrupted load thus leaves the meta pages of the base copy intact.
It leaves the base tree intact only while the dump spans at most two
commits after the base. A third commit may reuse pages that the base
tree still names, and the dump holds their new bytes.

C's format has no count and no checksum. So a stream cut at a record
boundary cannot be told from a whole one, and it loads as such.

Loading the same dump again completes an interrupted load, because each
record is written at its own position. The documented rule for users is
to load onto a copy that can be thrown away, or to keep the base until
the load has succeeded.

The load holds the writer lock. It waits for a write transaction of
another process to end. It fails with `EBUSY` in these cases:

* This process has a transaction of the environment. That is a write
  transaction or a read transaction that pins a snapshot. Without a lock
  file, a reset read transaction counts too, and so do the transactions
  of any handle of the file.
* A reader of another live process pins a snapshot.

Transactions of this process that begin meanwhile wait.

Afterwards rlmdb publishes the txnid of the newest meta page in
`mti_txnid`. Without a lock file, it publishes it to the other handles
of the file in this process.

The Rust API (`Environment::incr_load`) takes `&mut Environment`.

A load that writes meta pages ends `MDB_PREVSNAPSHOT` as a commit does
([row 67](#row-67)). The lock file is shared again, and the loaded
snapshot is published. A load that writes no meta pages leaves
`MDB_PREVSNAPSHOT` as it is.

**Interop impact.** None for the finished file. It has the same bytes.
Only the order of the writes and the state after an interrupted load
differ.

The lock file says what the meta pages say, as after a commit. So
processes that use the environment afterwards see the loaded snapshot.

A correct program has the environment to itself, as `lmdb.h` demands.
It sees no difference.

<a id="row-66"></a>
### Row 66: An incremental load does not check the stream it reads

**Where in C.** `mdb.c` 1.0, `mdb_env_incr_loadfd`.

* A short read of a page header ends the load (line 12012:
  `if (rlen != sizeof(buf)) break;`). The load returns the code of the
  last write.
* The read of the rest of a page (lines 12051-12063) does not stop at
  the end of the file.
* `mp_pgno` and `mp_pages` from the stream are used without a check.
  Line 12070 calls `lseek` by `(pg-prevpg-numprev) * me_psize`.

**What C does.** A cut, broken or crafted stream has these results:

* A stream cut inside a header ends the load "successfully". So does a
  read error there. `mdb_load -i` exits with 0, and the pages written so
  far are in the base, its meta pages first ([row 65](#row-65)).
* An empty stream is a successful load of nothing.
* A stream cut inside a page loops for ever, by the code. `read` returns
  0, and `rsize` never shrinks.
* A read error inside a page returns without freeing the page buffer
  (line 12060).
* A crafted stream writes pages anywhere in the file. Pages out of order
  make the offset wrap. An overflow header with `mp_pages` 0 makes
  `rsize` wrap, so `read` writes past the page buffer.

On Windows the read of a header differs. It is
`rc = ReadFile(...) ? (int)rlen : -1` (lines 12006–12007).

* Only `ERROR_HANDLE_EOF` counts as the end of the stream.
* Any other failure ends the load with `-1`, not with its error code.
  The end of a pipe (`ERROR_BROKEN_PIPE`) is such a failure too. So
  `mdb_load -i` from a pipe loads the whole dump and then fails with
  "error -1" and exit code 1. The MinGW-w64 build says
  "error -1 (null)" ([row 75](#row-75)).
* An unusable handle returns -1, where Unix returns 0.
* A successful read sets `rc` to the byte count. So a stream cut inside
  a header returns that count as an error code.

From a file the load works. That is with standard input redirected, or
with `-f`.

**What rlmdb does.** It reads to the end of the input.

* An end at a record boundary ends the load.
* An end inside a record is `EIO`. In Rust it is
  `io::ErrorKind::UnexpectedEof`.
* Read errors are returned. An unusable descriptor gives `EBADF`.

In each case the error comes before the meta pages that were held back
([row 65](#row-65)) are written.

A record gets `MDB_CORRUPTED`, before its data is read, in these cases:

* It has `mp_pages` 0.
* It is a run that starts at a meta page.
* It would end past the largest of the map size, the size of the file
  and the map size of the meta pages read so far. The meta pages come
  first in a dump, so the dump of an environment whose map grew loads.

Page numbers out of order need no refusal. Each page is written with
`pwrite` at its own `mp_pgno` times the page size. It is not written by
seeking from the previous record.

A run is written in pieces of 1 MiB as it is read. So a bad stream is
found when it is read, after the data pages before it. Finding it before
anything is written would take spooling the stream.

The same holds on Windows. There the end of a pipe is the end of the
stream, and an unusable handle is `ERROR_INVALID_HANDLE`, which is the
platform's `EBADF`.

**Interop impact.** None. This is a tool and an API that work on a
stream, not on shared files.

**Patch.** The C 1.0 oracle carries
`tests/lmdb-c/patches/1.0/0003-incr-load-windows-end-of-pipe.patch` for
the Windows read of a header:

* The end of a pipe ends the input, as `ERROR_HANDLE_EOF` does.
* Another failure returns its error code.
* A short header ends the load, as on Unix.

**Tests.** The interop tests feed C 1.0's `mdb_load -i` through a pipe
on Windows too. `rlmdb-capi/tests/c/capi_v10.c` expects the
`ERROR_INVALID_HANDLE` of the patched C for an unusable handle there. On
Unix, where C is not patched, it expects 0.

<a id="row-67"></a>
### Row 67: The first commit after `MDB_PREVSNAPSHOT` can be lost

**Where in C.** `mdb.c` 1.0. Three functions work together:

* `_mdb_txn_commit` (lines 4632–4640: `if (env->me_flags & MDB_PREVSNAPSHOT) { ... rc = mdb_env_share_locks(env, &excl); ... env->me_flags ^= MDB_PREVSNAPSHOT; }`).
  This runs after `mdb_env_write_meta` has set `mti_txnid` to the txnid
  of the commit (line 5016).
* `mdb_env_share_locks` (lines 5779–5781: `meta = mdb_env_pick_meta(env); env->me_txns->mti_txnid = meta->mm_txnid;`).
* `mdb_env_pick_meta` (line 5026). It picks the older meta page while the
  flag is set.

0.9 has no `MDB_PREVSNAPSHOT`.

**What C does.** An environment is opened with `MDB_PREVSNAPSHOT`. Its
first write transaction commits with txnid N, on top of the previous
snapshot N − 1. The commit shares the exclusive lock. But it sets
`mti_txnid` back to N − 1, because that is the txnid of the older meta
page while the flag is still set.

What follows:

* Read transactions of every process then read snapshot N − 1, without
  the commit.
* The next write transaction begins from N − 1 and takes txnid N again.
  This holds for the same handle and for a process that attached once
  the lock was shared. That transaction overwrites the meta page of the
  commit.

So a commit that was reported successful is lost. The same happens to the
first commit of a new environment.

This was found while writing the tests.
`rlmdb-capi/tests/c/capi_prevsnapshot.c` checks it in its C 1.0 build.

**What rlmdb does.** The txnid of the commit stays published, as after
every other commit (`Environment::end_prev_snapshot` in `core/env.rs`).
Then the lock is shared and the flag is cleared. An empty commit, an
abort or a failed commit keep both the exclusive lock and the flag, as in
C (`rlmdb/tests/prev_snapshot.rs`, `capi_prevsnapshot.c`).

**Interop impact.** The lock file then holds what it holds after any
commit: `mti_txnid` is the txnid of the newest meta page. C peers that
attach after the first commit therefore see it and build on it. With C
1.0's value they read the snapshot before it and overwrite it.

The data file after the first commit is byte for byte C 1.0's
(`rlmdb-capi/tests/capi_prevsnapshot.rs`). A second commit of the same
handle goes on top of the first. In C 1.0 it replaces the first.

<a id="row-68"></a>
### Row 68: A read-only `MDB_PREVSNAPSHOT` handle sets back other processes

**Where in C.** `mdb.c` 1.0:

* `mdb_env_open2` (lines 5677–5678: `if (prev && env->me_txns) env->me_txns->mti_txnid = meta.mm_txnid;`).
* `mdb_env_open` with `MDB_PREVSNAPSHOT | MDB_RDONLY` (lines 6364–6371).
  Only a writer gets `MDB_ENV_BUSY` when it is not alone. A read-only
  handle maps the lock file writable, as every reader does.

**What C does.** A read-only handle opened with the flag publishes the
txnid of the older meta page in `mti_txnid`. It does so also when other
processes have the environment open, in which case it got a shared lock.

What follows for the other processes:

* Their read transactions go back a snapshot.
* Their next write transaction begins from that snapshot. It overwrites
  the newest commit, which is lost.

1.0's `mdb_stat -v`, `mdb_dump -v` and `mdb_copy -v` do this to a live
environment. This was reproduced with a writer whose commit was lost
after such an open by another process.
`rlmdb-capi/tests/capi_prevsnapshot.rs` checks it with C 1.0's library.

**What rlmdb does.** Such a handle leaves the lock file alone.

* Each of its read transactions copies the older meta page while it holds
  the writer mutex for a moment. The mutex is needed because the next
  commit rewrites that page, and no reader slot protects it.
* The read transaction then pins the txnid of that snapshot in its slot
  (`RoTxn::take_previous` in `core/txn.rs`).
* When the owner of the writer mutex died, the repair of the mutex
  publishes the txnid of the newest meta page in `mti_txnid`.

A read-only handle that is alone does what C does. It publishes the older
txnid and keeps the exclusive lock until it is closed.

`mdb_env_info` and `mdb_env_stat` report the older meta page, as in C.

**Interop impact.** None on the files. The lock file keeps the
`mti_txnid` of the other processes. C 1.0 sets it back.

The slot pins the txnid of the previous snapshot, as C's slot does. C's
slot takes it from the value that C published. Writers therefore keep the
pages of that snapshot. Each such page is either in the newer snapshot or
on the free list under the txnid of the newer commit, and that txnid is
not older than the slot's.

The read transactions of the handle differ from C's in two ways:

* They wait for the end of an active write transaction. C's read the
  published value.
* Each reads the previous snapshot of its moment. C's read, after other
  processes commit, what those processes published.

<a id="row-69"></a>
### Row 69: `mdb_copy -v` writes a meta page newer than its snapshot

**Where in C.** `mdb.c` 1.0, `mdb_env_copyfd0` (lines 11696–11721) with
`MDB_PREVSNAPSHOT`, that is 1.0's `mdb_copy -v` without `-c`. The
function writes both meta pages from the map as they are. Then it writes
`w3 = txn->mt_next_pgno * env->me_psize` bytes of pages.

**What C does.** The read transaction reads the previous snapshot. So the
copy holds the data file up to the last page of that snapshot. But it
holds the newer meta page as it is. The latest snapshot of the copy is
therefore the latest commit of the source, not the previous one.

Where that commit grew the file, the pages it names are missing. The copy
then cannot be opened (`MDB_PAGE_NOTFOUND`). This was reproduced with
1.0's `mdb_copy -v` and `mdb_stat`.

**What rlmdb does.** A plain copy never writes a meta page newer than its
snapshot ([row 41](#row-41), `hide_newer_meta` in `core/copy.rs`). It is
a copy of the previous snapshot, as a compacting copy is in both C 1.0
and rlmdb.

**Interop impact.** None, because the copy is a new file. It differs from
C 1.0's copy in the newer meta page, from `mm_mapsize` on.

**Tests.** `rlmdb/tests/prev_snapshot.rs`, `capi_prevsnapshot.c` and
`interop/tests/tools10.rs`.

<a id="row-70"></a>
### Row 70: Closing an `MDB_PREVSNAPSHOT` handle leaves the old txnid

**Where in C.** `mdb.c` 1.0:

* `mdb_env_open2` (lines 5677–5678). With `MDB_PREVSNAPSHOT` it puts the
  txnid of the older meta page in `mti_txnid`.
* `mdb_env_open` (line 6406). With the flag the exclusive lock is not
  shared.
* `mdb_env_close_active` (line 6456). It closes the lock file as it is.
* `mdb_env_excl_lock` (lines 5819–5856). An opener that does not get the
  exclusive lock waits for a shared one. It then attaches to the table
  without setting it up.

**What C does.** A handle opened with the flag can hold the exclusive
lock. It does when it is read-only and alone, or when it is a writer
that never commits. Such a handle closes with the txnid of the older meta
page still in `mti_txnid`.

A process that waited for the lock to open the environment attaches to
the table as it is. It reads the previous snapshot. Its next commit
begins from that snapshot and overwrites the latest commit, which is
lost.

What happens depends on the platform:

* Where the last user removes the shared locks, the waiting C process
  fails its open instead ([row 47](#row-47)). These are the platforms
  with semaphores: macOS, OpenBSD, NetBSD and DragonFly.
* Where the mutexes are in the lock file, the commit is lost. These are
  Linux and FreeBSD.

This was reproduced with C 1.0 on Linux, for a read-only handle and for a
writer that closed without a commit. It was found by
`rlmdb/tests/prev_snapshot.rs` on Linux, where rlmdb had done the same.

**What rlmdb does.** Such a handle publishes the txnid of the newest meta
page in `mti_txnid` when it is closed, before it releases the lock
(`Drop for Environment` in `core/env.rs`). An exclusive opener does the
same at its open.

**Interop impact.** The lock file is left as an opener that set it up
leaves it. So a peer that waited, C or Rust, reads and builds on the
latest snapshot. C 1.0 leaves the txnid of the previous snapshot.

**Tests.** `rlmdb/tests/prev_snapshot.rs` `others_wait_for_the_first_commit`,
and the interop scenario `prev_snapshot`. Without the fix, the waiting C
peer of that scenario fails on Linux.

<a id="row-71"></a>
### Row 71: `mdb_env_rollback` keeps the `MDB_PREVSNAPSHOT` flag

**Where in C.** `mdb.c` 1.0:

* `mdb_env_rollback` (lines 4668–4695). It neither looks at nor clears
  `MDB_PREVSNAPSHOT`.
* `mdb_env_pick_meta` (line 5026). It picks the older meta page while the
  flag is set.

**What C does.** Before its first commit, an environment opened with the
flag reads the previous snapshot N − 1 and reports its txnid.
`mdb_env_rollback(env, N)` passes the reported txnid plus one. It rolls
the newest commit back as without the flag, but it keeps the flag. The
rule of the flag then picks the page that the rollback wrote, and that
page holds no snapshot.

What follows until the next commit:

* `mdb_env_info` reports txnid 0 and last page 2^64 − 1.
* `mdb_env_stat` reports an empty main DB.
* With a lock file, the read and write transactions of the handle still
  take N − 1 from `mti_txnid`.
* Without a lock file (`MDB_NOLOCK`), they take that page too. The next
  read transaction aborts on an assertion (`root > 1` in
  `mdb_page_search`).

The next commit then ends the flag and publishes the older txnid
([row 67](#row-67)).

This was reproduced with C 1.0, with and without a lock file.

**What rlmdb does.** The rollback is the one without the flag:

* It makes the same checks and returns the same errors.
  `MDB_CANT_ROLLBACK` is returned for N − 1 and for a second rollback.
* It writes the same page.
* It publishes N − 1 in `mti_txnid`.

Then the flag ends as after the first commit
(`Environment::end_prev_snapshot`, called from `Environment::rollback`).
The exclusive lock on the lock file is shared. The handle reports and
reads N − 1, and N is gone.

A read-only handle cannot roll back. It gets `EACCES` and keeps the flag.
C returns `EBADF` and leaves the environment unusable.

**Interop impact.** None on the files. The data file is C's after the same
rollback, byte for byte (`capi_prevsnapshot.rs`). The `mti_txnid` of the
lock file is C's, N − 1.

The lock is shared at the rollback. C keeps it exclusive until its next
commit. So processes that wait to open get in sooner.

Only what the rolling-back handle itself reports and reads differs. A C
handle reports txnid 0 and an empty database until its next commit, and
without a lock file it also reads them. rlmdb's handle reports and reads
N − 1.

**Tests.** `rlmdb/tests/prev_snapshot.rs` `rollback_with_the_flag_ends_it`,
and `rlmdb-capi/tests/c/capi_prevsnapshot.c`, which checks the state of
C in its C 1.0 build.

<a id="row-72"></a>
### Row 72: The incremental dump reads stale pages as page headers

**Where in C.** `mdb.c` 1.0, `mdb_env_incr_dumpfd` (line 11825). The loop
is `while (pg < txn->mt_next_pgno)` with `MDB_PAGE_GET(&mc, pg, 1, &mp)`.
It sets `npgs = mp->mp_pages` if `IS_OVERFLOW(mp)`, then `pg += npgs`.

**What C does.** The walk goes from page header to page header over every
page below the end of the snapshot. Free pages are included, and their
headers are whatever was last written there.

An overflow run can be freed and its first page reused. The other pages
of the run still hold the bytes of the old value, or the page numbers of
a large free-list record. The walk reads them as headers. This has
several effects:

* Such a page is dumped when the bytes at `mp_txnid` are above the txnid.
  The bytes at `mp_pgno` serve as its page number. `mdb_load -i` then
  writes it past the end of the file or over a page of the restored file.
  Past the end it fails with `EFBIG`, or makes a sparse file of exabytes
  where the file system allows that. Over a page it makes a corrupt
  restore that loads without an error.
* With `P_OVERFLOW` in the bytes at `mp_flags`, the walk steps by the
  bytes at `mp_pages`, over live pages. If it dumps such a "run", its
  `write` from the map fails with `EFAULT`. On Windows `WriteFile` fails
  with `ERROR_NOACCESS` (998). This happens from any txnid, because the
  bytes at `mp_txnid` are large.
* `mp_pages` 0 makes the walk loop for ever. So does `mp_pages` above
  `INT_MAX` when it does not wrap past the end.
* A page past the end of the file is read through the map and causes
  `SIGBUS`. Such a page was allocated by a commit but never written.
* A stale overflow header whose run was partly reused makes the walk skip
  live pages.

This was seen with C 1.0's `mdb_dump -i` after `mdb_drop -d` of a
database that held a 25-page value, followed by four small commits
(`interop/tests/incr10.rs`).

**What rlmdb does.** Not ported. The dump looks at every page position
`pg` up to the end of the snapshot and the end of the file. It takes the
page there for a record only under these conditions:

* The header names the position (`mp_pgno == pg`).
* Its `mp_txnid` lies between the given txnid and the txnid of the
  snapshot. A larger one is a free page that a writer rewrote, or a page
  of an aborted transaction.
* An overflow header is taken only with a run of at least one page. The
  run must end by the end of the snapshot and the end of the file.

A record is written when it reaches past the records before it. It is
written whole, and overlaps the record before where it begins inside
one. The meta pages follow the same bound.

So every record holds the bytes of the file at their own position. Every
page of the snapshot written since the txnid is in the dump, because C
1.0 and rlmdb stamp every page they write with the txnid of the writing
transaction. Other records only add bytes of pages that the snapshot does
not use. The walk returns no error (`core::incr`).

The load of rlmdb refuses C's stale records where their page number is
impossible ([row 66](#row-66)). It cannot tell the other stale records
from real ones.

With `MDB_PREVSNAPSHOT` the snapshot is the previous one. The dump is
then one of the previous snapshot, without the meta page and the pages of
the latest commit, as a plain copy is ([row 69](#row-69)). C's dump holds
them, cut off at the end of the previous snapshot.

**Interop impact.** The dumps are identical to C's where none of these is
involved:

* a stale page,
* a page of a later transaction,
* a meta page newer than the snapshot.

`interop/tests/incr10.rs` compares them. C 1.0's `mdb_load -i` restores
the source from rlmdb's dumps. It does so also where C's own dump fails,
steps over a live run or holds stale records.

<a id="row-73"></a>
### Row 73: The incremental dump ignores a short write of a meta page

**Where in C.** `mdb.c` 1.0, `mdb_env_incr_dumpfd`, the meta pages. The
call `DO_WRITE(rc, fd, mp, env->me_psize, len)` does not look at `len`.

**What C does.** A short `write` of a meta page is taken for a whole
one. A signal or a full disk can cause such a write. The dump then lacks
the rest of the page, and every record after it is out of step.

The writes of the data pages loop on short writes, as those of
`mdb_env_copyfd0` do.

**What rlmdb does.** The meta pages are written whole, as the other pages
are. A write that takes nothing is `MDB_SHORT_WRITE`, which is C 1.0's
code for it.

**Interop impact.** None. The bytes are the same whenever C's writes are
whole.

<a id="row-74"></a>
### Row 74: `mdb_env_incr_dump` sets `MDB_NOSUBDIR` for good

**Where in C.** `mdb.c` 1.0, `mdb_env_incr_dump` (line 11958:
`env->me_flags |= MDB_NOSUBDIR`).

**What C does.** The function sets `MDB_NOSUBDIR` in the flags of the
environment to name the dump file, and the flag stays. What follows:

* `mdb_env_get_flags` reports the flag afterwards.
* A later `mdb_env_copy` or `mdb_env_copy2` of the handle takes its path
  for the file. It fails with `EEXIST` on the directory that a program
  passes.

**What rlmdb does.** The path names the dump file. The flags stay as they
were.

**Interop impact.** None. The flags are per handle.

<a id="row-75"></a>
### Row 75: `mdb_strerror` returns a stack buffer on Windows

**Where in C.** `mdb.c`, `mdb_strerror` on Windows. In 1.0 these are
lines 1951 and 1979, in 0.9 lines 1552 and 1585:
`char buf[MSGSIZE+PADSIZE], *ptr = buf;` … `return ptr;`.

**What C does.** This concerns the text of a system error. That is every
code except 0, LMDB's own codes, `ENOMEM` and `EINVAL`. The text comes
from `FormatMessageA`. It is written to a buffer on the stack of
`mdb_strerror` itself, and the function returns the address of that
buffer. The "HACK" comment counts on the caller reading it before
anything overwrites it.

The result depends on the toolchain:

* MinGW-w64's gcc, with the `-O2` of the upstream Makefile, warns
  (`-Wreturn-local-addr`). This was seen with gcc 16. It compiles the
  return to a null pointer. The MinGW-w64 build therefore returns `NULL`
  for every such code. Its tools print "(null)" for the message. An
  example is C 1.0's `mdb_load -i` at the end of a pipe
  ([row 66](#row-66)), which prints "error -1 (null)". A caller that
  reads the text crashes.
* The MSVC build returns the stack buffer. For a code that the system has
  no text for (-1), the buffer holds an empty string.

**What rlmdb does.** It returns the text of the system with either
toolchain. The text is kept for the life of the process
(`rlmdb-capi/DETAILS.md`).

**Interop impact.** Messages only.

**Patch.** The C 1.0 oracle carries
`tests/lmdb-c/patches/1.0/0002-mdb_strerror-windows-buffer.patch`. The
patch uses a thread-local buffer of the same size. With it,
`interop/tests/tools10.rs` compares C 1.0's tool messages for system
errors with rlmdb's on both toolchains. The 0.9 oracle is not patched,
because no test compares the text of a system error from it on Windows.

<a id="row-76"></a>
### Row 76: `mdb_dump -i` reports a stale `errno` for an invalid txnid

**Where in C.** `mdb_dump.c` of 1.0, `main`, option `-i` (lines
215–217). The code is
`if (sscanf(optarg, "%" Yu "i", &txnid) != 1 || !txnid)` …
`strerror(errno)`.

**What C does.** A txnid that is 0 or not a number is reported as
"invalid txnid" with `strerror(errno)`. Neither case sets `errno`, and
nothing clears it before the `sscanf`. The text therefore describes
whatever an earlier call left there.

An earlier `-i` can have a number that overflowed. C takes it as
`SIZE_MAX`. Some C libraries leave `ERANGE` in `errno` after that:

* The `sscanf` of the BSD C library (measured on macOS).
* The C runtimes of both Windows toolchains, MSVC's and MinGW-w64's
  (measured).

So `mdb_dump -i 99999999999999999999 -i 0` says "invalid txnid: Result
too large". The `sscanf` of glibc does not set it, so there the message
ends in "Success".

**What rlmdb does.** It reports the `errno` of the parse of the rejected
txnid itself, which sets none. The message therefore holds the C
library's `strerror(0)` on every platform: "Success", "Undefined error:
0" or "No error" (`rlmdb-tools/src/dump.rs`).

**Interop impact.** Messages only.

**Patch.** The C 1.0 oracle carries
`tests/lmdb-c/patches/1.0/0001-mdb_dump-i-stale-errno.patch`. It clears
`errno` before the `sscanf` of each `-i`. `interop/tests/tools10.rs`
therefore compares the messages directly.

<a id="row-77"></a>
### Row 77: `mdb_dump` is killed by `SIGPIPE` on illumos and Solaris

**Where in C.** `mdb_dump.c` of 0.9 and 1.0, `main`:
`signal(SIGPIPE, dumpsig)` and the other handlers.

**What C does.** On illumos and Solaris, `signal` installs a handler for
one signal only. These are System V semantics.

A closed pipe stops the dump with "Interrupted system call", as on other
systems. But the handler is gone by then. A later write to the pipe
raises `SIGPIPE` again and kills `mdb_dump`. The tool therefore ends by
that signal instead of exiting with 1. This was seen on OmniOS.

**What rlmdb does.** `rlmdb_dump` prints the same output and message and
exits with 1, as on the other systems.

**Interop impact.** None. Only the exit status of a tool differs.

<a id="row-78"></a>
### Row 78: A damaged overflow page count frees pages that are not the run's

**Where in C.** `mdb.c`:

* `mdb_ovpage_free` (0.9 line 5823, 1.0 line 7673:
  `ovpages = mp->mp_pages`).
* `mdb_drop0` (0.9 lines 10161–10162: `omp->mp_pages`). In 1.0 (lines
  12498–12499) the count is the reference's `ovp.op_pages`, and the page
  is not read.

These functions pass the count to `mdb_midl_append_range` (`midl.c` line
185), or they put the run back on `me_pghead` without a check.

**What C does.** C takes the length of an overflow run from the file as
it is. A damaged count makes the free list grow by that many entries:

* A count of four billion fails with `ENOMEM`.
* A count of a few million takes that many times 8 bytes of memory. C
  then frees pages that are not the run's. They can be pages of other
  trees or pages that the file does not have.

A damaged meta page can claim more pages than the file has
(`mm_last_pg`). Such a count can then reach past the end of the file.

**What rlmdb does.** A run must satisfy three conditions:

* It must not be empty.
* It must end within the snapshot (`mm_last_pg`).
* It must end within the data file, unless this transaction or an
  ancestor wrote it.

Otherwise the delete, overwrite or drop fails with `MDB_CORRUPTED`
(`RwTxn::overflow_run_pages`, `RwTxn::dropped_run_pages`).

The check of the end of the file costs a compare with the size last seen
(`DataMap::within_file`). On Windows this last check adds nothing. A 0.9
file there is as long as its map. A 1.0 file there grows when a write
transaction takes a page from the end of the map.

**Interop impact.** None for valid files. A run read from the map was
written before its snapshot was published.

<a id="row-79"></a>
### Row 79: A page whose header names another page number is used as it is

**Where in C.** `mdb.c`:

* `mdb_page_get` (0.9 line 5612, 1.0 line 7455:
  `p = (MDB_page *)(env->me_map + env->me_psize * pgno)`). It takes the
  page at the position and does not compare the `mp_pgno` of its header.
* `mdb_page_touch` (0.9 line 2518, 1.0 line 3049:
  `mdb_midl_xappend(txn->mt_free_pgs, mp->mp_pgno)`).

**What C does.** C uses a page whose header names another page number as
it is. A write that touches the page frees the page that its header
names, not the one that the tree references. The cursors take the
number of the header as the number of the page.

An example was measured with rlmdb before this check, which follows C
there. In a valid environment of 1000 keys, one leaf was given the
number of its sibling. Then every key was updated:

* 210 updates committed without an error.
* Then an update failed with `MDB_CURSOR_FULL`.
* 70 keys were left unreadable and one was missing.
* The entry count was 1139.

**What rlmdb does.** A write transaction refuses a page from the map
whose header names another number. It fails with `MDB_CORRUPTED`
(`TxnCore::mapped_page_to_write`). This costs one comparison for each
clean page that it fetches. Read transactions do not use the number in
the header and are not checked.

**Interop impact.** None for valid files. Every writer, C's and
rlmdb's, gives each page that it writes its own number. This holds for:

* tree pages,
* the first page of an overflow run,
* the pages of the free DB,
* spilled pages,
* the compacting copy,
* the incremental load.

<a id="row-80"></a>
### Row 80: The first opener overwrites any file at the lock-file path

**Where in C.** `mdb.c`, `mdb_env_setup_locks`:

* 0.9 line 4892, 1.0 line 5971:
  `mdb_fopen(env, fname, MDB_O_LOCKS, ...)`. This follows symlinks and
  creates the file.
* For the exclusive opener, 0.9 line 4934, 1.0 line 6013:
  `ftruncate(env->me_lfd, rsize)` if the file is shorter than the table.
* 0.9 lines 5048-5051, 1.0 lines 6133-6136: `mti_magic`, `mti_format`,
  `mti_txnid` and `mti_numreaders` are written into the map.

**What C does.** The first opener of an environment initialises whatever
file the lock-file path names. A read-only opener does so too. It
extends the file to the size of the reader table. It writes the lock
header over the start of the file, with the mutexes or semaphore names.
A `lock.mdb` that is another file, or a symlink to one, loses its first
bytes.

**What rlmdb does.** The exclusive opener first reads the start of the
file (`LockRegion::may_initialise`). It goes on as C in three cases:

* The file is empty.
* The file starts with `MDB_MAGIC`. This is a lock file of either
  format, and the opener re-initialises it as before.
* The part of the header that the file has is all zeros. A crash before
  the magic was written leaves that.

Otherwise the open fails with `MDB_INVALID`, and the file is left as it
is. A symlink to a lock file works as before.

**Interop impact.** None for environments. Every lock file that C or
rlmdb leaves starts with the magic, or is empty, or is zeros. A C opener
still initialises such a file.

<a id="row-81"></a>
### Row 81: FreeBSD can destroy the lock-file mutexes under a new opener

**Where in C.** `mdb.c`, on FreeBSD:

* `mdb_env_setup_locks` (0.9 lines 5041-5042, 1.0 lines 6126-6127). These
  lines set up the two mutexes in the lock file.
* `mdb_env_close0` (0.9 lines 5282 and 5293), in 1.0
  `mdb_env_close_active` (lines 6576 and 6587). Here the lock file is
  unmapped before it is closed.

**What C does.** On FreeBSD, the 8 bytes of a process-shared mutex in
the lock file are only a marker for libthr. The lock itself is a kernel
object. The kernel finds it by the VM object of the lock file and the
offset of the mutex.

The sysctl `kern.ipc.umtx_vnode_persistent` is 0 by default. With that
value, the kernel destroys these objects when the last mapping of the
lock file goes (`vm_object_deallocate_vnode`, sys/vm/vm_object.c).

An open takes these steps:

1. Open the lock file.
2. Try for the exclusive file lock.
3. Take a shared one.
4. Map the file.
5. Use the mutexes.

Say process B fails to take the exclusive lock because process A, the
only user, still holds the file. If A unmaps the file before B maps it,
B attaches to dead mutexes. Every lock in B then fails with `EINVAL`
until B reopens the environment. No data is damaged.

The window is a few system calls wide. It only exists when no other
process keeps the environment open. `MDB_PREVSNAPSHOT` widens it,
because a holder with that flag keeps the exclusive lock until it closes
([row 70](#row-70)). C 0.9 and 1.0 behave the same. Setting the sysctl
to 1 avoids it.

**What rlmdb does.** **Ported**: rlmdb does the same and does not work
around it.

On FreeBSD, two tests skip the steps in which a process waits to open
while a holder with `MDB_PREVSNAPSHOT` closes:

* step 5 of the interop scenario `prev_snapshot`,
* the later parts of `others_wait_for_the_first_commit` in
  `rlmdb/tests/prev_snapshot.rs`.

**Interop impact.** None on the files or the lock file. The process that
attached fails its transactions until it reopens the environment. This
holds for a C process as for an rlmdb one.

<a id="row-82"></a>
### Row 82: FreeBSD's libthr can use a stale mutex after a remap

**Where in C.** `mdb.c`, `LOCK_MUTEX0` (0.9 line 394, 1.0 line 499:
`pthread_mutex_lock` on the mutex in the lock file), on FreeBSD. There
libthr finds the kernel object of a process-shared mutex through
`__thr_pshared_offpage` (lib/libthr/thread/thr_pshared.c).

**What C does.** libthr caches the kernel object for each virtual
address of a process-shared mutex. [Row 81](#row-81) explains these
objects. libthr never checks the cache again.

Say a process closes an environment and later gets a lock file mapped
at the same address. It can be a lock file of the same environment or of
another one. The process then uses the old object, which is not the
mutex of the new file. Its write transactions are therefore not
excluded from those of the other processes.

This needs the exact old address, which the address randomisation of
FreeBSD makes unlikely. It also needs writers that run at the same time.
C 0.9 and 1.0 behave the same.

**What rlmdb does.** **Ported**: rlmdb does the same.

**Interop impact.** None on the lock file. Two writers that run at the
same time can damage the data file. This holds for C processes as for
rlmdb ones.

<a id="row-83"></a>
### Row 83: C's compacting copy can hang on Windows

**Where in C.** `mdb.c` on Windows: the compacting copy hands buffers
over between `mdb_env_copyfd1` and its writer thread `mdb_env_copythr`
(0.9 lines 9286 and 9366, 1.0 lines 11192 and 11326:
`mdb_env_cthr_toggle`).

* The condition variable `mc_cond` is one auto-reset event (0.9 line
  9555, 1.0 line 11549: `CreateEvent(NULL, FALSE, FALSE, NULL)`).
* `pthread_cond_wait` is `SignalObjectAndWait` on the mutex and that
  event (0.9 line 337, 1.0 line 407).

**What C does.** Both threads signal the one event, and both wait on it.
An auto-reset event wakes one waiter. With no waiter, it stays set until
the next wait, and that can be the wait of the signalling thread itself.

`SignalObjectAndWait` releases the mutex before it waits. Microsoft
documents that the two steps are not atomic. So the following can
happen:

1. The writer releases the mutex with no buffer to write.
2. Before the writer waits, the main thread hands over two buffers and
   waits for one to come back.
3. The main thread takes its own signal.
4. The writer waits on an event that is no longer set.

Both threads then wait for ever. `mdb_copy -c`, and `mdb_env_copy2`
with `MDB_CP_COMPACT`, hang with no output.

The Windows CI hit it with C 1.0 at 1 KiB pages. There a value of
several overflow pages hands over a buffer at once. A stand-alone copy of
C's hand-over code hangs within seconds on a Windows machine. Other
platforms use a real condition variable and are not affected.

**What rlmdb does.** The compacting copy of rlmdb has no writer thread
(`rlmdb/src/core/copy.rs`, also behind `mdb_env_copy2` in `rlmdb-capi`).
It writes each buffer at the point where C hands it over. So it has
nothing to hang on.

**Interop impact.** None. No file or lock-file state is involved.

**Patch.** Both C oracles carry a patch on Windows, so that the copies in
the interop tests finish:

* `tests/lmdb-c/patches/0.9/0001-compacting-copy-windows-lost-wakeup.patch`
* `tests/lmdb-c/patches/1.0/0004-compacting-copy-windows-lost-wakeup.patch`

With them, the main thread waits on an event of its own. The bytes that
a copy writes are the same.

<a id="row-84"></a>
### Row 84: C 1.0 with `MDB_WRITEMAP` can abort on loose pages

**Where in C.** `mdb.c` 1.0, `mdb_freelist_save` with `MDB_WRITEMAP`
(lines 3897–3916). This code moves loose pages to `mt_free_pgs` while
`me_pghead` is NULL. Its comment says "must also remove from dirty list":

```c
for (x=1; x<=dl[0].mid; x++)
...
mdb_tassert(txn, x <= dl[0].mid)
```

**What C does.** With the flag, C 1.0 keeps no dirty list. It has a dummy
of one element, and `dl[0].mid` is 0. But the loop still looks up each
loose page in that list.

This goes wrong at the first commit of a transaction for which both of
these hold:

* It has loose pages.
* It has not read the free DB yet, so there is no `me_pghead`. It took no
  page from the free list. An example is a database that is emptied in a
  fresh environment.

What happens then depends on the build:

* Without `NDEBUG`, the assertion fails and the process aborts. The
  `Makefile` of upstream does not define `NDEBUG`.
* Release builds go on. `x` is 1, so the pointer of the dummy element is
  cleared. Nothing else changes, and the commit is correct.

**What rlmdb does.** There is nothing to port. rlmdb moves the loose pages
to the free list of the transaction and drops them from its own dirty
list. Release builds of C end up doing the same.

**Interop impact.** None on the files.

**Tests.** The 1.0 oracles that write with the flag in the tests are built
with `NDEBUG`. They are `writeops10_ndebug` and `cpeer10_ndebug`. The
tests that use them are `diff10_write_map` in
`interop/tests/write_differential10.rs` and the scenario
`write_map_writers`.

<a id="row-85"></a>
### Row 85: C 1.0 with `MDB_WRITEMAP` cannot commit small pages

**Where in C.** `mdb.c` 1.0, in two places:

* `mdb_env_set_pagesize` (line 12213): `env->me_os_psize = size`.
* `mdb_env_write_meta` with `MDB_WRITEMAP` (lines 4925–4931):

```c
r2 = (ptr - env->me_map) & (env->me_os_psize - 1);
ptr -= r2;
...
MDB_MSYNC(ptr, meta_size, rc)
```

**What C does.** The page size asked for is stored as the page size of the
OS. The `msync` of the meta page then aligns its start to that size.

With a page size below that of the OS, meta page 1 does not start on an OS
page. `msync` fails with `EINVAL`. The commit fails with it and makes the
environment unusable (`MDB_FATAL_ERROR`).

The first commit writes meta page 1. So such an environment cannot be
written with the flag at all, unless `MDB_NOSYNC` or `MDB_NOMETASYNC`
skips the `msync`.

This happens only where the page size was set in this process. An
environment of small pages that is opened without `mdb_env_set_pagesize`
keeps the real page size of the OS.

`me_os_psize` also decides the `O_DIRECT` of `mdb_env_copy` and its buffer
alignment, see [row 34](#row-34).

**What rlmdb does.** rlmdb aligns `msync` to the page of the OS
(`os::DataMap::sync`), whatever the page size of the environment is.

**Interop impact.** None on the files.

**Tests.** The interop scenario `write_map_writers` is skipped for the C
1.0 peer at pages smaller than those of the OS. `rlmdb/tests/write_map.rs`
makes synced commits with the flag at 256 B and 1 KiB pages.

<a id="row-86"></a>
### Row 86: On Windows a synced `MDB_WRITEMAP` commit may not be durable

**Where in C.** `mdb.c` 0.9, `mdb_env_write_meta` with `MDB_WRITEMAP` on
Windows (lines 3974–3992). It calls `MDB_MSYNC(ptr, meta_size, rc)`, which
is `FlushViewOfFile`. `MDB_FDATASYNC` follows only under
`#if defined(__APPLE__)`.

**What C does.** A synchronous commit writes the meta page in the map. It
starts the write of that page with `FlushViewOfFile`, which returns once
the page is in the cache of the file system. Nothing flushes the file with
`FlushFileBuffers` after that. `mdb_env_sync` does so after its own
`FlushViewOfFile` (line 2603).

The commit therefore returns before its meta page is durable. After a
power loss the environment may be back at the previous commit, although
the commit was reported synced.

The default Windows build of C 1.0 does not take this path. It writes the
meta page through the write-through handle (lines 4909–4910 and 4962–4967,
`MDB_USE_WRITE_THROUGH`).

**What rlmdb does.** A synchronous commit flushes the file with
`FlushFileBuffers` after the `FlushViewOfFile` of the meta page. It does so
in both formats (`write_meta_mapped` in `core/commit.rs`). With
`MDB_MAPASYNC`, `MDB_NOMETASYNC` or `MDB_NOSYNC` it does not, as in C.

**Interop impact.** None. The same bytes reach the file. Only the moment
when they are durable differs.

## LMDB 1.0

rlmdb writes the LMDB 1.0 format (`MDB_DATA_VERSION 3`) the way C 1.0
does. C 1.0 here is upstream `mdb.RE/1.0` at d4dc8e2, vendored in
`tests/lmdb-c/1.0`. That commit is the LMDB 1.0.3 release, which is 1.0.2
plus ITS#10642 and ITS#10643.

Two sets of tests check this:

* The differential tests compare the files page by page
  (`interop/tests/write_differential10.rs`, `format10.rs`).
* The interop matrix of 1.0 runs every cross-process scenario with C
  1.0, Rust and C-on-Rust peers (`interop/README.md`). It found no
  difference beyond the ones listed here.

The numbered rows above apply to 1.0 as well, unless they say otherwise.
This section lists what differs in 1.0 and what rlmdb does about it. Its
entries have no numbers. Cite one as `KNOWN_C_BUGS.md`, section
"LMDB 1.0".

| What | What C 1.0 does | What rlmdb does (1.0 format) |
|---|---|---|
| [ITS#8447](#v10-its8447-replace-dup) | Replacing a duplicate by one of another size corrupts the node. | Deletes and re-inserts. |
| [Rebalanced root](#v10-rebalanced-root-loose) | An emptied or collapsed root is reused at once as a loose page. | **Ported**. |
| [Named database keys](#v10-named-db-keys) | Stores the name of a named database with the terminating NUL. | **Ported**. |
| [Scratch page `mp_pad`](#v10-pbuf-pad) | A sub-page inherits the `mp_pad` of the scratch page. | **Ported** in both formats. |
| [Sub-pages in the compacting copy](#v10-copy-subpage-txnid) | Sub-pages keep their `mp_txnid`, which can exceed the copy's snapshot. | The same. |
| [Checksums and encryption](#v10-checksums-encryption) | Supported. | Not implemented. Opening such an environment fails. |
| [Writes in read-only transactions](#v10-readonly-write-error) | `MDB_IS_READONLY`, where 0.9 has `EACCES`. | `EACCES` in both formats. |
| [Dropping the main DB](#v10-drop-main-db) | Deletes the named databases first, fixing 0.9's leak. | **Ported** for 1.0 files. |
| [Map address in `mdb_env_info`](#v10-env-info-mapaddr) | Reports the process's own address if the file has none. | Reports what the file records. |
| [ITS#10551, ITS#10642, ITS#10643](#v10-its-split-fixes) | The fixes are in the pinned commit. | The same numbers. |
| [Read-only handles on Windows](#v10-windows-readonly-view) | Reading pages that a writer added later faults. | Maps the file again. |

<a id="v10-its8447-replace-dup"></a>
### Replacing a duplicate by one of another size (ITS#8447)

**Where in C.** `mdb_cursor_put` with `MDB_CURRENT`, on a duplicate that
is replaced by one of another size. 0.9 has the fix of ITS#8447 there:
`goto new_ksize`.

**What C 1.0 does.** The fix is not in 1.0. For a sub-cursor, the
same-size branch copies `key->mv_size` bytes over the old key and keeps
the old `mn_ksize`. This corrupts the node when the sizes differ.

No unusual comparator is needed for that. `lmdb.h` requires that the new
item sorts where the old one is. Any item of another size that does so
gets there. For example, with the default comparator, `cccc` replaced by
`cb` is stored as `cbcc` on a sub-page.

**What rlmdb does.** It deletes and re-inserts the node, as 0.9 does.
Where 0.9's way leaves the item in the wrong leaf of a sub-DB, it deletes
and puts the item ([row 56](#row-56)).

This is not ported, because the file that C 1.0 writes there is broken.

<a id="v10-rebalanced-root-loose"></a>
### An emptied or collapsed root becomes a loose page

**Where in C.** `mdb_rebalance` (lines 10385 and 10413). An emptied or
collapsed root goes to `mdb_page_loose`. In 0.9 it goes to
`mt_free_pgs`.

**What C 1.0 does.** The transaction reuses the page at once.

**What rlmdb does.** **Ported** (`Layout::loosens_rebalanced_root`), because
it decides which pages later allocations get. It makes
[row 33](#row-33) reachable in C.

<a id="v10-named-db-keys"></a>
### Keys of named databases end with NUL

**Where in C.** `mdb_dbi_open`, which uses `strlen(name) + 1` (upstream
e4cf950).

**What C 1.0 does.** It stores the key of a named database with the
terminating NUL.

**What rlmdb does.** **Ported**. The key of a named database in a 1.0
environment ends with NUL.

A 0.9 reader of a 1.0 file would not find the names. The `mdb_dump -a`
of 0.9 skips keys with a NUL.

<a id="v10-pbuf-pad"></a>
### A sub-page inherits the `mp_pad` of the scratch page

**Where in C.** `me_pbuf->mp_pad`. `me_pbuf` is the scratch page of
`MDB_DUPSORT` puts, and it is kept across transactions.

**What C 1.0 does.** A sub-page can be made from a single item of a
database without `MDB_DUPFIXED`. It inherits the `mp_pad` of the scratch
page. A new key whose item went straight to a sub-DB set that field to
the size of that item.

0.9 does this too, but there that path is unreachable
([row 32](#row-32)).

**What rlmdb does.** **Ported** (`WriterState::pbuf_pad`) in both formats.
The bytes are meaningless, but they are compared.

<a id="v10-copy-subpage-txnid"></a>
### The compacting copy keeps the `mp_txnid` of sub-pages

**Where in C.** The sub-pages that `mdb_env_copyfd1` copies
(`mdb_copy -c`).

**What C 1.0 does.** Overflow references and pages are written as
transaction 1 (`op_txnid`, `mp_txnid`). Sub-pages keep their
`mp_txnid`, which can be larger than the only snapshot of the copy.

**What rlmdb does.** The same. Nothing reads the `mp_txnid` of a
sub-page. For this reason, the page audit does not check the `mp_txnid`
of sub-pages.

<a id="v10-checksums-encryption"></a>
### Page checksums and encryption

**Where in C.** Page checksums and encryption. They are marked by
`MDB_ENCRYPT` in `mm_flags` and by a checksum size in the last two bytes
of page 0.

**What C 1.0 does.** It supports them.

**What rlmdb does.** Not implemented. Opening such an environment fails
with 1.0's `MDB_ENV_ENCRYPTION` or `MDB_BAD_CHECKSUM` instead of reading
garbage.

<a id="v10-readonly-write-error"></a>
### Writes in a read-only transaction

**Where in C.** `mdb_cursor_put`, `mdb_cursor_del` and `mdb_drop` on a
read-only transaction.

**What C 1.0 does.** They return `MDB_IS_READONLY`. 0.9 returns
`EACCES`.

**What rlmdb does.** Not applicable to the Rust API, which has no writes
on read transactions. The C API (`rlmdb-capi`) implements 0.9's `lmdb.h`
and returns 0.9's `EACCES` in environments of both formats.

<a id="v10-drop-main-db"></a>
### Dropping the main DB deletes the named databases

**Where in C.** `mdb_drop` of the main DB (mdb.c 1.0 line 12558,
`mdb_drop`, the `dbi == MAIN_DBI` branch).

**What C 1.0 does.** It fixes the leak of 0.9 ([row 21](#row-21)).

* If the first record of the main DB is a named database's, C 1.0 first
  deletes every named database (`mdb_drop(txn, i, 1)`). This frees their
  pages. It then empties the main DB.
* It refuses with `MDB_DBIS_BUSY` while any handle of a named database
  is open.
* It leaves a main DB that is already empty alone, so no commit is
  needed.

It looks at the first record only. It assumes that a main DB with named
databases holds nothing else.

**What rlmdb does.** **Ported** for 1.0 files
(`Layout::drops_named_dbs_with_main`, `RwTxn::clear_db`). 0.9 files keep
the behaviour of 0.9 ([row 21](#row-21)).

It is ported because the free list is shared state. It is checked page
for page against `mdb_drop10` (`interop/tests/tools10.rs`).

<a id="v10-env-info-mapaddr"></a>
### `mdb_env_info` reports the process's own map address

**Where in C.** `mdb_env_info` (mdb.c 1.0 line 12258:
`me_mapaddr = mm_address ? mm_address : env->me_map`).

**What C 1.0 does.** When the file records no map address, it reports
the map address of the process itself. 0.9 reports `mm_address`, which
is 0 unless `MDB_FIXEDMAP` created the file. This has two effects:

* `mdb_stat -e` prints an address that differs from run to run.
* `mdb_dump` writes the address as `mapaddr=` into every dump.
  `mdb_load` of that dump then opens the new environment with
  `MDB_FIXEDMAP`, and so records its own map address in the file.

**What rlmdb does.** Not ported. rlmdb reports what the file records, as
0.9 does. This holds for `mdb_env_info`, `Environment::info` and the
tools. They print `Map address: 0x0` and no `mapaddr=`.

This changes nothing on the files. Dumps from rlmdb's tools have no
`mapaddr=` line where C 1.0's have one. `interop/tests/tools10.rs`
compares the output of C 1.0 with that line normalised.

<a id="v10-its-split-fixes"></a>
### Fixes ITS#10551, ITS#10642 and ITS#10643

**Where in C.** Three fixes:

* ITS#10551: split size accounting with even-padded nodes.
* ITS#10642: alignment in `mdb_subdb_adjust`.
* ITS#10643: page counts of DUPSORT deletes.

**What C 1.0 does.** The fixes are in the pinned commit.

**What rlmdb does.** It computes the same numbers:

* It uses the node sizes of 1.0's `mdb_leaf_size` and `mdb_branch_size`,
  and 1.0's split scan (`Layout::leaf_size`, `cursor_put::branch_size`).
* ITS#10642 changes no bytes, because rlmdb reads records with
  `from_ne_bytes`.
* ITS#10643 is handled as for 0.9.

<a id="v10-windows-readonly-view"></a>
### Read-only handles on Windows fault on pages added later

**Where in C.** On Windows:

* `mdb_env_map` with `MDB_RDONLY` (mdb.c 1.0 line 5092). It maps a
  section of the file as it is, with view size 0.
* `mdb_txn_renew0` (line 3440: `me_maxpg < mt_next_pgno`). `me_maxpg`
  comes from the map size.

**What C 1.0 does.** The view of a read-only handle covers the data file
as it was when it was mapped. Yet a read transaction may begin on any
later snapshot within the map size. A 1.0 file grows with the writes on
Windows. So once a writer has added pages, reading them faults with an
access violation. This was seen in the interop reader loops, next to C
1.0 writers as next to Rust ones.

C's remedy is `mdb_env_set_mapsize(env, 0)` while no transaction is
active. This maps the file again.

Writable handles reserve the map size. They see every page that a writer
commits in their view (`mdb_page_alloc` line 2876).

**What rlmdb does.** A read-only handle maps the file as it is, too. It
maps it again when a snapshot needs more
(`Environment::renew_short_map`). A page past the map is an error, never
a fault.

Writers commit the pages that they take from the end of the map in
their view, as C 1.0 does (`os::windows`). So C 1.0 processes see them.

The interop C 1.0 peer maps the file again before it reads a snapshot
of a file that has grown past its view (`fit_view` in
`interop/c/cpeer_loops.c`).
