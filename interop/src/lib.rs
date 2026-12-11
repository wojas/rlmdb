//! Cross-process compatibility test bed for LMDB.
//!
//! The goal of the Rust rewrite is that a C LMDB process and a Rust LMDB
//! process can open the same environment *at the same time*. They share
//! the lock file, with its reader table and its writer lock, and they read
//! and write the same data file. This crate proves it. It runs *peer
//! programs* as separate processes against one environment and checks what
//! each of them sees.
//!
//! # The parts
//!
//! * A **peer** is a program that speaks the command protocol documented in
//!   `README.md` (`fill`, `verify`, `writer-loop`, `check-freelist`, …).
//!   * [`Peer::C`] is `cpeer`, written in C against `liblmdb`. `build.rs`
//!     builds that library from `../tests/lmdb-c/0.9`.
//!   * [`Peer::Rust`] is `rpeer` (`src/bin/rpeer`), built on the `rlmdb`
//!     crate.
//!   * [`Peer::COnRust`] is the same C program linked against the Rust
//!     `librlmdb.a` of `rlmdb-capi`.
//!   * [`Peer::C10`] is the same C program on LMDB 1.0. It is the
//!     reference for 1.0 environments.
//!
//!   A command that a peer does not implement yet exits with status 4.
//!   [`Peer::supports`] tells which commands a peer has. Scenarios skip
//!   such a command or run it on the C peer instead.
//! * [`TestEnv`] is an environment in a temporary directory. It has a
//!   data-file [`Format`], and for 1.0 a page size, that every peer and
//!   tool on it uses.
//! * [`scenarios`] holds every test scenario. A scenario takes a
//!   [`scenarios::Pair`] of a writer peer, a reader peer and a format.
//!   [`scenario_tests!`] instantiates all of them as `#[test]`s for one
//!   pair:
//!
//!   ```ignore
//!   interop::scenario_tests!(interop::Peer::C, interop::Peer::Rust);
//!   interop::scenario_tests!(interop::Peer::C10, interop::Peer::Rust, interop::Format::V10);
//!   ```
//!
//! * [`tools`] runs the upstream C tools (`mdb_stat`, `mdb_dump`, `mdb_load`,
//!   `mdb_copy`, `mtest*`) and parses their output.
//! * [`report`] parses the output of peer commands.
//! * [`bins`] has the paths of all the C programs built by `build.rs`.
//! * [`pagecmp`] compares two data files structurally. Two files are equal
//!   if they have the same trees on the same pages.
#![warn(missing_docs, clippy::all)]
#![forbid(unsafe_code)]

pub mod bins;
mod error;
pub mod os;
pub mod pagecmp;
mod peer;
pub mod report;
pub mod scenarios;
pub mod scope;
mod testenv;
pub mod tools;

pub use error::{Error, Result};
pub use peer::{
    command_output, register_rpeer, skipped, wait_with_output, DeadProcess, Output, Peer, PeerCmd,
    PeerProcess, EXIT_NOT_IMPLEMENTED,
};
/// The data-file format of an environment (`rlmdb::Format`): LMDB 0.9 or 1.0.
pub use rlmdb::Format;
pub use testenv::{register_target_tmpdir, LargePermit, TestEnv, SCRATCH_VAR};
