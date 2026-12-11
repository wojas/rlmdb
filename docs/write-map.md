# MDB_WRITEMAP

With the `MDB_WRITEMAP` flag, a write transaction changes the pages of
the data file directly in memory, instead of copying them into
buffers and writing them to the file at the commit. This page explains
what that changes, what it costs, and what to watch for on each
platform.

rlmdb handles the flag as C LMDB does. Programs on rlmdb and programs on
C LMDB can write one environment with the flag at the same time.

## What changes

Every process maps the data file into its memory. Without the flag,
that map is read-only:

- A write transaction copies each page it changes into a buffer of its
  own.
- At the commit, rlmdb writes the buffers to the file, then the meta
  page, which makes the new data visible.

With the flag, the map is writable:

- A write transaction changes the pages in the map itself. No copies
  are made.
- At the commit, rlmdb asks the operating system to write the changed
  pages to disk (`msync`), then writes the meta page through the map.

```mermaid
flowchart LR
    subgraph without["Without MDB_WRITEMAP"]
        t1["Write transaction"] --> b["Buffers"] -->|"commit: write"| f1[("data.mdb")]
    end
    subgraph with["With MDB_WRITEMAP"]
        t2["Write transaction"] --> m["Writable map"] -->|"commit: msync"| f2[("data.mdb")]
    end
```

The data in the file is the same either way. Readers in other processes
see a commit at the same moment, and an open read transaction keeps its
snapshot, with or without the flag.

## When to use it

The flag can make writes faster when the whole environment fits in
memory. A transaction that changes many pages saves the copies and the
memory they take.

It has costs:

- **Environments larger than memory get slower.** Writing to a page of
  the map that is not in memory first reads its old content from disk,
  also when the transaction replaces all of it, such as a page reused
  from the freelist. Without the flag, rlmdb writes such a page without
  reading it.
- **The data file grows to the map size.** See
  [The data file and the map size](#the-data-file-and-the-map-size).
- **No nested transactions.** Beginning a transaction inside a write
  transaction fails with `MDB_BAD_TXN`.
- **C programs lose a protection.** A bug that writes through a wild
  pointer can now damage the database, because the map is writable.
  Rust programs that use the safe API cannot make such writes.

If you are not sure, measure your own workload with and without the
flag.

## Turn it on

Set the flag when you open the environment. It cannot be changed later.

=== "C"

    ```c
    mdb_env_set_mapsize(env, 1UL << 30);    /* 1 GiB */
    mdb_env_open(env, "./data", MDB_WRITEMAP, 0644);
    ```

=== "Rust"

    ```rust
    use rlmdb::{Environment, EnvironmentFlags};

    let env = Environment::builder()
        .map_size(1 << 30)                  // 1 GiB
        .flags(EnvironmentFlags::WRITE_MAP)
        .open("data")?;
    ```

A read-only open ignores the flag.

## Choose how commits reach the disk

A commit with the flag is as durable as one without it: when the commit
returns, the data and the meta page are on disk. Two flags trade that
for speed:

| Flag | Effect |
|---|---|
| `MDB_MAPASYNC` | The commit starts the writes but does not wait for them. |
| `MDB_NOSYNC` | The commit leaves the writes to the operating system. |

With either flag, a system crash can lose the last transactions or
damage the database. A crash of your program alone loses nothing,
because the changes are already in the operating system's cache. Call
`mdb_env_sync` (`env.sync(true)` in Rust) to write everything to disk
at a point you choose.

`MDB_MAPASYNC` has an effect only together with `MDB_WRITEMAP`.

## The data file and the map size

With the flag, rlmdb makes the data file as long as the map when it
opens the environment, and again when the map grows. It never makes the
file shorter. (Windows differs a little, see
[Platform differences](#platform-differences).)

On Linux, BSD and macOS, C LMDB with the flag sets the file to its own
map size, which can also make the file shorter. That happens when a C program with the flag
opens an environment with a smaller map than another program uses.
A process that has the file mapped beyond the new end crashes as soon
as it touches a page past it (`SIGBUS` on Unix). This includes rlmdb
processes and C processes with the flag.

!!! danger "Use one map size in every program"

    When programs on C LMDB open the environment with `MDB_WRITEMAP`,
    give every program that opens it the same map size. A C program
    with a smaller map makes the file shorter. If another process
    commits while that C program opens the environment, the C program
    can cut off the commit, and the database is damaged.

## Platform differences

=== "Linux and BSD"

    - The unwritten part of the file takes no disk space on file systems
      with sparse files, which includes the usual ones (ext4, XFS,
      Btrfs, ZFS, UFS). On file systems without them, such as FAT and
      exFAT, the file takes the full map size on disk.
    - **OpenBSD:** do not open one environment with the flag in one
      process and without it in another. OpenBSD keeps the pages of a
      map apart from what file writes change, so the two kinds of
      process do not see each other's writes in time. This is true for
      C LMDB as well. On the other systems, processes with and without
      the flag work together.

=== "macOS"

    - `msync` does not flush the drive's write cache on macOS, so a
      synced commit also asks the drive to flush it (`F_FULLFSYNC`), as
      C LMDB does.
    - APFS stores the unwritten part of the file sparsely, so it takes
      no disk space. HFS+ and exFAT take the full map size.

=== "Windows"

    - **Format 0.9:** the data file is as long as the map with or
      without the flag. C LMDB does the same.
    - **Format 1.0:** the data file grows with the data, with or without
      the flag.
    - A synced commit flushes the map (`FlushViewOfFile`) and then the
      file (`FlushFileBuffers`), so the commit is on disk when it
      returns. C LMDB 0.9 leaves out the second flush for the meta
      page, so its commits with the flag are not durable until the
      next flush.

## With C LMDB

Programs on C LMDB and on rlmdb can share an environment with the flag.
Keep to the rules above: one map size, and on OpenBSD no mixing. C
LMDB's documentation also says not to mix processes with and without the
flag; follow that if your programs may run on C LMDB.

Two problems of C LMDB 1.0 appear only with the flag, at the time of
writing (LMDB 1.0.3):

- With a page size smaller than the operating system's (format 1.0
  allows 256 bytes and up), every synced commit fails with `EINVAL`.
  rlmdb has no such limit.
- A build of C LMDB 1.0 with assertions turned on can stop a commit
  with an assertion failure. Release builds are not affected.

## More details

- [Compatibility reference](https://github.com/wojas/rlmdb/blob/main/COMPATIBILITY.md):
  how rlmdb handles each flag.
- [C LMDB issues](https://github.com/wojas/rlmdb/blob/main/KNOWN_C_BUGS.md):
  rows 57, 83, 84 and 85 describe the C behaviour mentioned on this
  page.
- [`mdb_env_open`](http://www.lmdb.tech/doc/group__mdb.html#ga32a193c6bf4d7d5c5d579e71f22e9340)
  in the LMDB reference.
