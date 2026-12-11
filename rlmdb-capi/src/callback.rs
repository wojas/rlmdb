//! Calls of the program's callbacks. Every such call goes through
//! [`call`].
//!
//! The callbacks are:
//!
//! * comparison functions, called through the trampolines of `cmp` and
//!   directly in `mdb_cmp` and `mdb_dcmp`;
//! * the message function of `mdb_reader_list`.
//!
//! # A callback that unwinds
//!
//! The callback types are `extern "C-unwind"` (see [`crate::types`]), so a
//! callback may unwind. Examples are a C++ comparison function that throws
//! and a Rust one that panics. C LMDB lets that unwind through its own
//! frames, with locks held and state half-changed.
//!
//! Here the unwind stops where the library called the callback, and the
//! process aborts there ([`call`]). No frame of the library or of the
//! program is unwound before that.
//!
//! # Why the guard of the exported functions is not enough
//!
//! The `extern "C"` functions that the program called would abort on an
//! unwind too. But they would not always abort at that place, and not
//! always in the same way.
//!
//! Their guard against unwinding is a cleanup. The unwinder runs cleanups
//! only in its second phase. The second phase starts only after the first
//! one, the search phase, has found a handler further up the stack.
//!
//! The search can fail. The frames of a caller may say that the call
//! cannot unwind. That is so for a Rust caller built with optimisations,
//! because calls of `extern "C"` functions are `nounwind`. The search
//! ends at such a frame, and the process dies in whatever way the
//! unwinder of the platform ends a failed search:
//!
//! * On Unix, with the standard library's "failed to initiate panic".
//! * With MinGW-w64, with the C runtime's `abort()` (exit code 3) inside
//!   the SEH handler of libgcc.

use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Calls `f`, which calls one of the program's callbacks. `what` names
/// the callback in the message below.
///
/// If the callback unwinds, the process aborts here. How it aborts
/// depends on what unwound:
///
/// * **A Rust panic.** The panic prints its own message first. Then this
///   function prints `rlmdb: <what> unwound into the library; aborting`
///   on stderr and calls `std::process::abort`. On Unix the process dies
///   with `SIGABRT`. On Windows it ends with
///   `STATUS_STACK_BUFFER_OVERRUN` (`0xC0000409`), with the MSVC and the
///   MinGW-w64 toolchain alike.
/// * **A foreign exception**, such as a C++ exception. The Rust standard
///   library aborts the process itself, with the message `Rust cannot
///   catch foreign exceptions`.
pub(crate) fn call<R>(what: &str, f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => unwound(what),
    }
}

/// Aborts the process for [`call`].
#[cold]
fn unwound(what: &str) -> ! {
    let _ = writeln!(
        std::io::stderr().lock(),
        "rlmdb: {what} unwound into the library; aborting"
    );
    std::process::abort()
}
