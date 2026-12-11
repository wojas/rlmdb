# Map size and file growth

Every environment has a *map size*: the largest size its data file may
reach. The default is 1 MiB, which is far too small for most programs.
So the first error many people meet is this one:

```text
MDB_MAP_FULL: Environment mapsize limit reached
```

This page explains how to choose the map size, how to change it later,
and why a data file grows.

## What the map size is

LMDB reads its data through a memory map of the data file. The map size
is how much address space that map takes. The file itself only grows as
data is written:

```text
|<-------------------------- map size --------------------------->|
+---------------------------+ - - - - - - - - - - - - - - - - - - +
|          data.mdb         |             not used yet            |
|          on disk          |   the file can grow up to the end   |
+---------------------------+ - - - - - - - - - - - - - - - - - - +
```

The part that is not used yet takes no disk space and no memory. A
program that opened an environment with a map size of 1 GiB and stored
5,000 records of 1 KB each had a data file of 5.5 MB.

!!! warning "Windows and format 0.9"

    On Windows, an environment in format 0.9 is different: its data file
    is as long as the map, as with C LMDB. Choose the map size there
    with the disk in mind. Environments in format 1.0 grow with their
    data on Windows too.

With [`MDB_WRITEMAP`](../write-map.md), the data file is as long as the
map on Linux, BSD and macOS too. On most file systems the unused part
still takes no disk space.

## Choose a size

The map size is a hard limit. A write that would make the file larger
fails with `MDB_MAP_FULL`. There are two ways to choose it:

- **Without a limit on storage.** Pick the largest size the environment
  should ever reach, and then add generously. A map of 100 GiB for a
  database of 1 GiB is fine on a 64-bit system.
- **With a hard limit.** An environment on a tmpfs lives in memory. A
  disk may be small, or have a quota. Set the map size to what the
  environment may take there. Your program then gets `MDB_MAP_FULL`,
  which it can handle, before the memory or the disk runs out. Leave
  room above the size of your data: a file can be larger than the data
  in it. See [Why a data file grows](#why-a-data-file-grows).

Set it before you open the environment:

=== "C"

    ```c
    mdb_env_create(&env);
    mdb_env_set_mapsize(env, (size_t)1 << 30);      /* 1 GiB */
    mdb_env_open(env, "./data", 0, 0644);
    ```

=== "Rust"

    ```rust
    let env = Environment::builder()
        .map_size(1 << 30) // 1 GiB
        .open("data")?;
    ```

The size is stored in the data file with the next commit. A program that
opens the environment later without naming a size gets the stored one.
The `rlmdb_*` tools do that.

## See how full it is

`rlmdb_stat -ef` shows the map size, the pages in use, and the free pages
among them:

```console
$ rlmdb_stat -ef data
Environment Info
  Map address: 0x0
  Map size: 1073741824
  Page size: 16384
  Max pages: 65536
  Number of pages used: 1350
  Last transaction ID: 3
  Max readers: 126
  Number of readers used: 0
Freelist Status
  Tree depth: 1
  Branch pages: 0
  Leaf pages: 1
  Overflow pages: 1
  Entries: 2
  Free pages: 1207
```

- **Max pages** is the map size in pages.
- **Number of pages used** is the size of the data file in pages. When
  it reaches *Max pages*, writes fail with `MDB_MAP_FULL`.
- **Free pages** are pages inside the file that hold nothing any more.
  New writes use them before the file grows, where they can. See
  [Free pages that a write cannot use](#free-pages-that-a-write-cannot-use).

Here the file has 1,350 pages, and 1,207 of them are free: most of the
data was deleted.

## Grow the map later

When a write fails with `MDB_MAP_FULL`, abort the transaction, set a
larger size, and run the transaction again. The environment can stay
open:

=== "C"

    ```c
    mdb_txn_abort(txn);
    mdb_env_set_mapsize(env, (size_t)4 << 30);      /* 4 GiB */
    /* begin the transaction again */
    ```

=== "Rust"

    ```rust
    drop(txn); // aborts it
    env.set_map_size(4 << 30)?; // 4 GiB
    // begin the transaction again
    ```

No write transaction may be open in the process when you change the
size. Read transactions may be: they keep the map they began with.

## When another process grows the map

Each process has its own map. When one process grows its map and writes
past the size that another process still has, that process cannot see
the new data. Its next transaction fails:

```text
MDB_MAP_RESIZED: Database contents grew beyond environment mapsize
```

```mermaid
sequenceDiagram
    participant A as Process A
    participant F as data.mdb
    participant B as Process B
    A->>F: grows its map and writes past the old size
    B->>F: begins a transaction
    F-->>B: MDB_MAP_RESIZED
    Note over B: sets its map size to 0
    B->>F: begins a transaction, which works
```

Setting the map size to 0 means "use the size in the file". Then begin
the transaction again:

=== "C"

    ```c
    rc = mdb_txn_begin(env, NULL, MDB_RDONLY, &txn);
    if (rc == MDB_MAP_RESIZED) {
        mdb_env_set_mapsize(env, 0);
        rc = mdb_txn_begin(env, NULL, MDB_RDONLY, &txn);
    }
    ```

=== "Rust"

    ```rust
    let txn = match env.begin_ro_txn() {
        Err(Error::Mdb(MdbError::MapResized)) => {
            env.set_map_size(0)?;
            env.begin_ro_txn()?
        }
        other => other?,
    };
    ```

A program that shares an environment with others should handle this
error wherever it begins a transaction. You avoid it altogether when
every program opens the environment with the same generous map size.

## Why a data file grows

A data file grows when a write needs pages and the free pages in the
file cannot be used for it. It never shrinks by itself. Four things make
it grow:

- **More data.** The obvious one.
- **A read transaction that stays open.** Pages freed after it began
  cannot be used again until it ends. See
  [Read transactions](../locking/index.md#read-transactions).
- **Readers that a crashed process left behind.** They hold pages in the
  same way, until they are cleared. See
  [A crashed process left readers behind](../locking/index.md#a-crashed-process-left-readers-behind).
- **A write that needs pages in a row.** A large value and a large
  transaction need free pages that lie next to each other. The next
  section explains this.

When a file keeps growing while the data does not, look at the readers
first:

```sh
rlmdb_stat -r data
```

### Free pages that a write cannot use

Most writes need one page at a time, and any free page will do. Two
kinds of write need several pages in a row:

- **A value that is larger than a page.** It is stored in consecutive
  pages. A value of 1 MB takes about 250 pages in a row, with 4 KiB
  pages.
- **The freelist record of a large transaction.** A transaction records
  every page it stops using, with 8 bytes for each. When it changes or
  deletes more than about 2 MB of data, that record no longer fits in
  one page. A delete of 4 GB makes a record of about 2,000 pages. These
  numbers are for 4 KiB pages. With 16 KiB pages the record outgrows
  one page at about 32 MB.

The free pages of a file that has been in use for a while lie scattered.
LMDB looks for a row that is long enough, and the search is limited: it
goes through a number of freelist records and then stops. When it has
found no row, it adds the pages to the end of the file:

```text
Free pages (.) lie scattered between used ones (#):

  ##.#..##.#.###..#.##.#

A value of four pages (V) does not fit into the gaps, so the file grows:

  ##.#..##.#.###..#.##.#VVVV
```

So a file can grow while `rlmdb_stat` reports plenty of free pages, and a
write can fail with `MDB_MAP_FULL` in a file that is mostly free. In a
test, a file had 1,090 free pages, about 18 MB. Storing one value of
128 KB made it 8 pages longer.

The [`split-freelist`](../features/split-freelist.md) feature takes away
the second case: it stores the freelist record in single pages. A large
value always needs its pages in a row.

## Make a file smaller

Deleting data frees pages inside the file. It does not make the file
shorter. To get a smaller file, replace it with a compacting copy.

!!! danger "Before you replace a data file"

    - **No program may have the environment open**, from the start of
      the copy until the new file is in place. A commit that is made
      after the copy began is not in the copy. A program that has the
      environment open during the swap does not notice it: its later
      commits can be lost, or they can damage the new file.
    - **A compacting copy starts again at transaction ID 1.** Do not do
      this where transaction IDs are used for backups, replication or
      versions, as with values that have
      [Lightning Stream](https://doc.powerdns.com/lightningstream/)
      headers. See
      [Make a compacting copy](backups.md#make-a-compacting-copy).

1. Stop every program that has the environment open.
2. Make the copy:

    ```sh
    mkdir compact
    rlmdb_copy -c data compact
    ```

3. Replace `data/data.mdb` with `compact/data.mdb`.
4. Start the programs again.

The file of the `rlmdb_stat` example above went from 22.1 MB to 2.3 MB.
[Backups](backups.md) describes copies, and how to put one in place.
