//! Every interop scenario on LMDB 1.0 environments with the Rust peer
//! (`rpeer` on `rlmdb`) writing and the C peer linked against the Rust
//! `librlmdb.a` (`rlmdb-capi`) reading. In the bidirectional scenarios the
//! reader writes too.
//!
//! C 1.0 (`cpeer10`) verifies and audits as the reference, as C does in the
//! 0.9 matrix.
//!
//! See `src/scenarios` for the scenarios and README.md for the matrix.
//! Steps that a peer cannot do yet print `[interop] SKIPPED` lines.

interop::scenario_tests!(
    interop::Peer::Rust,
    interop::Peer::COnRust,
    interop::Format::V10
);
