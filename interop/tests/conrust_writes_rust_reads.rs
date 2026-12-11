//! Every interop scenario with the C peer linked against the Rust
//! `librlmdb.a` (`rlmdb-capi`) writing and the Rust peer (`rpeer` on
//! `rlmdb`) reading. In the bidirectional scenarios the reader writes too.
//!
//! See `src/scenarios` for the scenarios and README.md for the matrix.
//! Steps that a peer cannot do yet print `[interop] SKIPPED` lines.

interop::scenario_tests!(interop::Peer::COnRust, interop::Peer::Rust);
