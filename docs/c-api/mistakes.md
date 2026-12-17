# What happens when a program misuses the C API

This page is about rlmdb's C API: the functions of `lmdb.h`, as
`librlmdb` and the stubs provide them. It is for programs that call
these functions, directly or through a binding. For each common mistake,
it shows what C LMDB does and what rlmdb's C API does. Use it when a
program behaves differently on rlmdb, or when you look up an error code
or an abort message.

The page does not describe the Rust API. A Rust program that uses the
`rlmdb` crate cannot make most of these mistakes, because the compiler
refuses them. See [Use rlmdb in Rust](../getting-started/rust.md).

## The rule

A program that uses the C API as `lmdb.h` describes behaves the same
with C LMDB and with rlmdb. The rules are in the comments of `lmdb.h`
and in the [LMDB reference](http://www.lmdb.tech/doc/). This page is
about programs that break them.

When a program breaks a rule, one of three things happens:

- **rlmdb's C API returns an error where C LMDB crashes** or reads
  freed memory. Most rows on this page are of this kind.
- **rlmdb's C API returns an error where C LMDB runs the program.**
  Some programs break a rule without noticing, because C LMDB runs them
  anyway. With rlmdb's C API they get an error.
  [The next section](#where-a-program-that-runs-with-c-lmdb-gets-an-error)
  lists these cases.
- **The result is undefined with both libraries.** Undefined means that
  anything can happen: a crash, wrong data, or a call that seems to
  work. rlmdb's C API does not catch every mistake.
  [What stays undefined](#what-stays-undefined) lists the ones it does
  not catch.

The tables have two columns to compare:

- **C LMDB** is what C LMDB does at the time of writing, with LMDB
  0.9.37.
- **rlmdb's C API** is what `librlmdb` and both stubs do.

## Where a program that runs with C LMDB gets an error

These mistakes break a rule of `lmdb.h`, but C LMDB runs the program
anyway. With rlmdb's C API, the program gets an error or stops:

- A read cursor is used after `mdb_txn_reset` and `mdb_txn_renew`,
  without `mdb_cursor_renew`: `EINVAL`. See
  [Transactions and cursors that ended](#transactions-and-cursors-that-ended).
- A database handle is closed while a transaction still uses it:
  `MDB_BAD_DBI` in that transaction. See
  [Database handles](#database-handles).
- The same environment is opened twice in one process: `EBUSY`. See
  [Opening an environment](#opening-an-environment).
- Two threads use one read transaction at the same moment: `EINVAL` from
  some calls, or the process aborts. See
  [Read transactions and threads](#read-transactions-and-threads).
- With `MDB_NOLOCK`, a thread begins a second write transaction while it
  has one open: `EDEADLK`. See
  [Write transactions and threads](#write-transactions-and-threads).
- With `MDB_NOLOCK`, a thread calls `mdb_env_rollback` while it has a
  write transaction open: `EDEADLK`. See
  [Write transactions and threads](#write-transactions-and-threads).
- A value of another size is added to a key of an `MDB_DUPFIXED`
  database: `MDB_BAD_VALSIZE`. See
  [Sizes of keys and values](#sizes-of-keys-and-values).

## NULL arguments

C LMDB checks some arguments and not others. rlmdb's C API checks them
all.

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| A NULL `MDB_env`, `MDB_txn` or `MDB_cursor` | `EINVAL` from some functions, a crash in others | `EINVAL` |
| A NULL result pointer, such as the last argument of `mdb_dbi_open` | `EINVAL` from some functions, a crash in others | `EINVAL` |
| A NULL `MDB_val *` for a key or a value | `EINVAL`; a crash for the value of `mdb_cursor_put` | `EINVAL` |
| An `MDB_val` with `mv_data` NULL and `mv_size` above 0 | Crash | `EINVAL` |
| An environment used before `mdb_env_open`, as in `mdb_env_stat` | Crash | `EINVAL` |

Functions without an error code return 0 or NULL for a NULL handle in
rlmdb's C API, for example `mdb_cursor_dbi` and `mdb_cursor_txn`.
`mdb_txn_abort(NULL)` and `mdb_cursor_close(NULL)` do nothing, with both
libraries.

## Transactions and cursors that ended

A cursor of a read transaction stays allocated when the transaction
ends. `lmdb.h` allows two things with it: `mdb_cursor_renew` and
`mdb_cursor_close`. Anything else is a mistake.

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| A read cursor used after its transaction was committed or aborted | Undefined: reads freed memory | `EINVAL` |
| A read cursor used after `mdb_txn_reset` | `MDB_BAD_TXN` | `EINVAL` |
| The same after `mdb_txn_renew`, without `mdb_cursor_renew` | No error; the cursor may read pages of the old snapshot | `EINVAL` until `mdb_cursor_renew` |
| A cursor of a write transaction used or closed after the transaction ended | Undefined | Undefined |
| A transaction used after `mdb_txn_commit` or `mdb_txn_abort` | Undefined | Undefined |

In the first three rows, `mdb_cursor_txn` returns NULL with rlmdb's C
API. `mdb_cursor_renew` and `mdb_cursor_close` work as `lmdb.h`
describes.

A program that keeps a read transaction and its cursors between uses
renews both:

```c
mdb_txn_reset(txn);
/* ... later ... */
if ((rc = mdb_txn_renew(txn)) ||
    (rc = mdb_cursor_renew(txn, cursor)))   /* before the cursor is used again */
    goto fail;
```

The cursor's database handle must still be open after the reset. With
C LMDB that holds only for a handle opened in a transaction that
committed (see [Database handles](#database-handles)).

A cursor of a write transaction is freed when the transaction ends,
with both libraries. Close it before the transaction ends, or leave it
to the end.

## Read transactions and threads

rlmdb's C API behaves as if `MDB_NOTLS` were always set. A thread can
have several read transactions, and a read transaction can move from
one thread to another.

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| A second read transaction on one thread, without `MDB_NOTLS` | `MDB_BAD_RSLOT` | Works |
| A read transaction handed from thread to thread, one call at a time | Works | Works |
| Two threads in one read transaction at the same moment | Undefined; plain reads happen to work | Undefined: `EINVAL` from some calls, or the process aborts |
| Threads that call `mdb_dbi_open` at the same time, each in its own transaction | Undefined; `lmdb.h` forbids it | Works |

When a thread ends a transaction or closes a cursor while another thread
uses it, rlmdb's C API may abort the process with this message:

```text
lmdb: mdb_txn_abort called on a handle that is in use (by another thread, or by the operation whose callback made this call) or already freed; aborting
```

The function named can also be `mdb_txn_commit` or `mdb_cursor_close`.
Give each thread its own read transaction, or put a lock of your own
around the calls.

## Write transactions and threads

A write transaction must be committed or aborted on the thread that
began it. It holds the writer lock, and on Linux, FreeBSD, illumos and
Windows that lock belongs to the thread that took it. Between begin and end,
other threads may use the transaction one call at a time, with both
libraries.

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| A write transaction committed on another thread | Commits, but the writer lock stays held: the next writer waits forever | `EPERM`; nothing is committed, and the writer lock stays held |
| A write transaction aborted on another thread | Aborts, but the writer lock stays held: the next writer waits forever | The process aborts with a message |
| A second write transaction begun on a thread that has one open | Waits forever | `EDEADLK` |
| The same with `MDB_NOLOCK` | Returns the open transaction again; its changes are lost | `EDEADLK` |
| A rollback, plain copy or incremental dump on a thread that has a write transaction open | Waits forever | `EDEADLK` |
| The same with `MDB_NOLOCK`, or on Windows | The rollback undoes the snapshot the open transaction is built on; copies and dumps work | `EDEADLK`; on Windows with a lock file, copies and dumps work |
| A thread exits with its write transaction still open | On Linux: `MDB_PANIC` for the next writer of the process | Every later writer of the process waits forever |

The first two rows hold on Linux, FreeBSD, illumos and Windows, for
environments with a lock file. On macOS and Apple's other systems, on
Android and the other BSDs, and with `MDB_NOLOCK`, a write transaction can be ended on another thread with both libraries.
`lmdb.h` still forbids it.

A plain copy is one without `MDB_CP_COMPACT`. An incremental dump is
`mdb_env_incr_dump` or `mdb_env_incr_dumpfd`. A compacting copy takes no
lock and works inside a write transaction with both libraries.

`lmdb.h` does not forbid a plain copy or a dump inside a write
transaction. With `MDB_NOLOCK`, C LMDB takes no lock for them and they
work. rlmdb takes a lock of its own process there, and returns `EDEADLK`
too. Use a compacting copy, or copy after the commit.

On Windows, the writer lock of an environment with a lock file is a
mutex that its owner thread can lock again. A plain copy or a dump
inside a write transaction works there with both libraries.

After the commit of the first row, the transaction is gone, as after
every failed commit: its changes are discarded, and the handle and its
cursors are freed. Do not use or abort it again. The writer lock stays
with the thread that began the transaction:

- On that thread, the next write transaction in the same environment
  gets `EDEADLK`.
- Other threads and other processes wait for the lock until that thread
  exits. Then the next writer takes the lock over.

The message of the second row is:

```text
lmdb: mdb_txn_abort called on another thread than the one that began the write transaction (only that thread can release its writer lock); aborting
```

`mdb_strerror` gives "Operation not permitted" for `EPERM` and "Resource
deadlock avoided" for `EDEADLK`, on Windows too.

## fork()

`lmdb.h` says: "Use an MDB_env* in the process which opened it, not
after fork()." This holds for rlmdb's C API too. A child process must
not use the environment, the transactions or the cursors it inherited.
What happens when it does is undefined with both libraries.

One case shows why. A child that ends or resets an inherited read
transaction releases the parent's reader slot. The parent's snapshot is
then no longer protected: a writer can reuse its pages while the parent
reads them.

There is one exception. A child may close the inherited environment
with `mdb_env_close`, with both libraries. That releases the child's
copy and leaves the parent's read transactions alone.

So a child that needs the database closes the inherited environment
and opens it again as its own. It leaves the inherited transactions and
cursors alone:

```c
/* in the child, after fork() */
mdb_env_close(env);                 /* the handle from the parent */
if ((rc = mdb_env_create(&env)) ||
    (rc = mdb_env_open(env, path, 0, 0664)))
    goto fail;
```

With rlmdb's C API, an open without the close returns `EBUSY`, because
the environment is still open in the child.

## Opening an environment

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| The same environment opened twice in one process | Opens it; the two handles break each other's locks | `EBUSY`, also under another path such as a symlink |
| The same with `MDB_NOLOCK` in both handles | Opens it | Opens it; the handles share one reader table and writer lock |
| `mdb_env_open` again after it failed on the same handle | Undefined; `lmdb.h` asks for `mdb_env_close` | Works |
| `mdb_env_set_mapsize` while a read transaction is open | Not checked; `lmdb.h` forbids it | Works; the read transaction keeps the old map |
| `mdb_env_set_mapsize` while a write transaction is open | `EINVAL` | `EINVAL` |

Open an environment once per process and share the handle between
threads.

## Database handles

`mdb_dbi_close` is rarely needed. Open a database once and keep the
handle, as [Use rlmdb in a C program](../getting-started/c-program.md)
shows.

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| A closed handle used in a new transaction | `EINVAL` | `EINVAL` |
| A handle closed while a transaction that uses it is open | The transaction still reads the database | `MDB_BAD_DBI` in that transaction |
| The closed handle's number given to another database by `mdb_dbi_open` | Older transactions read the old database under that number | `MDB_BAD_DBI` in older transactions |
| A handle used after the transaction that first opened it was aborted, or reset with `mdb_txn_reset` | `EINVAL`: the handle was closed | Works |

In the third row, new transactions see the new database under the
number, with both libraries.

The last row is about the first handle of a database. `lmdb.h` says
that this handle is private to its transaction until the transaction
commits, and that an abort closes it. C LMDB applies this to read
transactions too, and closes the handle also at `mdb_txn_reset`. rlmdb
keeps the handle open in all these cases. To work with both libraries,
open the handles in a transaction that you commit. A read transaction
can be committed for this:

```c
if ((rc = mdb_txn_begin(env, NULL, MDB_RDONLY, &txn)) ||
    (rc = mdb_dbi_open(txn, "users", 0, &dbi)) ||
    (rc = mdb_txn_commit(txn)))      /* keeps dbi open, with both libraries */
    goto fail;
```

## Sizes of keys and values

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| An empty key, a key longer than `mdb_env_get_maxkeysize`, a value of 4 GiB or more | `MDB_BAD_VALSIZE` | `MDB_BAD_VALSIZE` |
| An `MDB_INTEGERKEY` key that is not 4 or 8 bytes long | Accepted; may read past the end of the key | Accepted; reads only the key's bytes |
| A value of another size than the other values of its key, in an `MDB_DUPFIXED` database | Stored, copied with the size of the others | `MDB_BAD_VALSIZE` |

A put refuses these sizes without reading the bytes, with both
libraries. An `mv_size` that is larger than its buffer, up to `SIZE_MAX`,
gives the same `MDB_BAD_VALSIZE` with both. Two exceptions:

- In a database with `MDB_DUPSORT`, rlmdb's C API copies a value of up
  to half a page before it refuses it.
- If the put has a second mistake too, such as an invalid database
  handle, the two libraries may report different errors.

## Comparison functions

A comparison function set with `mdb_set_compare` or `mdb_set_dupsort`
must not call the library, and must return normally.

| Mistake | C LMDB | rlmdb's C API |
|---|---|---|
| It reads with the transaction that is being changed, for example with `mdb_get` | Reads inconsistent state | Usually `EINVAL` |
| It ends the transaction or closes the cursor in use | Undefined: uses freed memory | The process aborts with a message |
| It throws a C++ exception, or panics in Rust | Unwinds through the library, with its locks held | The process aborts |

The message of the second row is the one in
[Read transactions and threads](#read-transactions-and-threads), with
`mdb_txn_abort`, `mdb_txn_commit` or `mdb_cursor_close`. After a Rust
panic the message is `rlmdb: a comparison function unwound into the
library; aborting`. After a C++ exception it is `Rust cannot catch
foreign exceptions`.

rlmdb's C API does not catch every call from a comparison function.
For example, `mdb_dbi_open` can wait forever when the comparison
function of the main database calls the library. `mdb_cursor_renew` from a
comparison function aborts the process without the message.

## What stays undefined

rlmdb's C API does not catch these mistakes, and neither does C LMDB.
Avoid them with both libraries:

- A handle used after it ended: a transaction after `mdb_txn_commit` or
  `mdb_txn_abort`, a cursor of a write transaction after its
  transaction ended, a handle closed twice, any call on a closed
  environment. With rlmdb such a call may crash, go unnoticed, or end
  in the message of
  [Read transactions and threads](#read-transactions-and-threads). The
  message then comes from freed memory that looked like a handle in
  use. It is not a reliable check.
- `mdb_env_close` while transactions or cursors of the environment are
  still open.
- Two threads in one transaction or its cursors at the same moment,
  also in a read transaction.
- A handle of one type passed as another, such as an `MDB_txn *` as an
  `MDB_env *`.
- Handles inherited through `fork()`.
- A value read after its transaction ended, or, in a write transaction,
  after the next change.
- A write into the memory of a value that a get returned. The map is
  read-only, so the program crashes with `SIGSEGV` or `SIGBUS`. With
  [`MDB_WRITEMAP`](../write-map.md) the map is writable, so the write
  changes the database instead, as in C LMDB.
- A value larger than 16 KiB, read earlier in the same write
  transaction, passed to `mdb_put` or `mdb_cursor_put`. In a 1.0
  environment with 64 KiB pages, the limit is 32 KiB.
- A comparison function that calls the library, beyond the cases above.
- A callback that leaves the library with `longjmp`.
- A write transaction ended on another thread where both libraries let
  it happen: on Apple's systems, on Android, on the other BSDs and with
  `MDB_NOLOCK`.
- Another program that truncates or rewrites the data file while it is
  open.
- With `MDB_NOLOCK`, another process that writes the environment.

rlmdb's C API frees a transaction's handle as soon as the transaction
ends. C LMDB keeps the memory of a write transaction and uses it for the
next one. So a program that uses a write transaction after
`mdb_txn_commit` can seem to work with C LMDB and crash with rlmdb's C
API.

## The details

The complete list of
[differences from C LMDB](https://github.com/wojas/rlmdb/blob/main/rlmdb-capi/DETAILS.md#differences-from-c-lmdb-0937)
and of the
[undefined behaviour that remains](https://github.com/wojas/rlmdb/blob/main/rlmdb-capi/DETAILS.md#undefined-behaviour-that-remains)
is in the repository.
