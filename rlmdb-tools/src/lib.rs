//! Rust reimplementations of the LMDB 0.9 command line tools, built on
//! [`rlmdb`].
//!
//! Each tool lives in its own module with a `main(args) -> exit code`
//! function. The binaries in `src/bin/` only forward `std::env::args_os()`
//! to it. The binaries are named `rlmdb_*`, so that they can be installed
//! next to the C tools:
//!
//! * [`stat`]: `rlmdb_stat`, C's `mdb_stat` (`tests/lmdb-c/0.9/mdb_stat.c`),
//! * [`dump`]: `rlmdb_dump`, C's `mdb_dump` (`mdb_dump.c`),
//! * [`load`]: `rlmdb_load`, C's `mdb_load` (`mdb_load.c`),
//! * [`copy`]: `rlmdb_copy`, C's `mdb_copy` (`mdb_copy.c`),
//! * [`drop`](mod@drop): `rlmdb_drop`, C's `mdb_drop`. 0.9.37 does not
//!   have that tool, so it is modelled on LMDB 1.0's `mdb_drop.c`.
//!
//! The tools behave like the C ones byte for byte:
//!
//! * The options are the same. [`getopt`] parses them and reproduces the
//!   `getopt(3)` of the platform, including GNU argument permutation on
//!   Linux.
//! * The output, the messages on standard error and the exit codes are the
//!   same.
//! * Arguments, database names and paths are handled as bytes, as C does.
//! * Messages name the tool by `argv[0]`, as C's do: `rlmdb_stat: …` under
//!   its own name, `mdb_stat: …` under C's.
//!
//! The deliberate differences are C bugs that are not reproduced.
//! `README.md` lists them.
//!
//! Shared helpers:
//!
//! * [`cfmt`] has C formatting and parsing: `%p`, `isprint`, `atoi`,
//!   `sscanf` numbers, `mdb_strerror`.
//! * [`output`] is buffered standard output that remembers write errors.
//! * [`dumpfmt`] has the encodings of the dump format.
//! * [`common`] has the version string, usage and error messages, and
//!   opening databases by byte name.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

pub mod cfmt;
pub mod common;
pub mod copy;
pub mod drop;
pub mod dump;
pub mod dumpfmt;
pub mod getopt;
pub mod load;
pub mod output;
pub mod stat;
