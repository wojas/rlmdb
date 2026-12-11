//! `mdb_copy`: copy an environment, optionally compacting it
//! (`tests/lmdb-c/0.9/mdb_copy.c`).
//!
//! ```text
//! mdb_copy [-V] [-c] [-n] [-v] srcpath [dstpath]
//! ```
//!
//! Without `dstpath` the copy, which is the data file only, is written to
//! standard output. Options are parsed by hand, as in C. Only leading
//! arguments that are exactly `-V`, `-c`, `-n` or `-v` are options. Any
//! other argument that starts with `-` makes the command line invalid.
//!
//! `-v`, an option of C 1.0 that works here for both formats, copies the
//! previous snapshot (`MDB_PREVSNAPSHOT`). Without `-c` the copy of C 1.0
//! keeps the meta page of the latest commit and lacks its pages
//! (`KNOWN_C_BUGS.md` row 69). The copy of this tool is a copy of the
//! previous snapshot, as with `-c`.
//!
//! C installs no-op handlers for `SIGPIPE`, `SIGHUP`, `SIGINT` and
//! `SIGTERM`, so those signals do not interrupt it. A closed pipe is a
//! write error. The Rust tool ignores `SIGPIPE` too, because the Rust
//! runtime does. The other signals terminate it, because installing
//! handlers would need `unsafe`.

use std::path::Path;

use rlmdb::{Environment, EnvironmentFlags, Error};

use crate::cfmt::{err_code, strerror};
use crate::common::{path_of, Tool, EXIT_FAILURE};
use crate::output::eprint_bytes;

/// The `main` of `mdb_copy`; returns the exit code.
pub fn run(tool: &mut Tool, args: &[Vec<u8>]) -> i32 {
    let mut flags = EnvironmentFlags::READ_ONLY;
    let mut compact = false;
    // C: for (; argc > 1 && argv[1][0] == '-'; argc--, argv++)
    let mut first = 1;
    let mut valid = true;
    while args.len() - first > 0 && args[first].first() == Some(&b'-') {
        match args[first].as_slice() {
            b"-n" => flags |= EnvironmentFlags::NO_SUB_DIR,
            b"-c" => compact = true,
            b"-v" => flags |= EnvironmentFlags::PREV_SNAPSHOT,
            b"-V" => return tool.version(),
            _ => {
                valid = false;
                break;
            }
        }
        first += 1;
    }
    let rest = &args[first.min(args.len())..];
    if !valid || rest.is_empty() || rest.len() > 2 {
        return tool.usage("[-V] [-c] [-n] [-v] srcpath [dstpath]");
    }

    let mut act = "opening environment";
    let mut builder = crate::common::env_builder();
    builder.flags(flags);
    let result = builder
        .open_with_permissions(path_of(&rest[0]), 0o600)
        .and_then(|env| {
            act = "copying";
            match rest.get(1) {
                Some(dst) => copy_to_path(&env, path_of(dst), compact),
                None => copy_to_stdout(&env, compact),
            }
        });
    if let Err(e) = result {
        let rc = err_code(&e);
        eprint_bytes(&[
            &tool.prog,
            format!(": {act} failed, error {rc} ({})\n", strerror(rc)).as_bytes(),
        ]);
        return EXIT_FAILURE;
    }
    0
}

/// `mdb_env_copy2(env, path, flags)`: `path` is the directory for the
/// `data.mdb` of the copy, or with `-n` the file itself. It must not exist
/// yet.
fn copy_to_path(env: &Environment, path: &Path, compact: bool) -> Result<(), Error> {
    env.copy_to_path(path, compact)
}

/// `mdb_env_copyfd2(env, 1, flags)`: the copy goes to standard output.
#[cfg(unix)]
fn copy_to_stdout(env: &Environment, compact: bool) -> Result<(), Error> {
    use std::os::fd::AsFd;
    env.copy_to_fd(std::io::stdout().as_fd(), compact)
}

/// `mdb_env_copyfd2(env, GetStdHandle(STD_OUTPUT_HANDLE), flags)`: the
/// copy goes to standard output (C's `mdb_copy` on Windows).
#[cfg(windows)]
fn copy_to_stdout(env: &Environment, compact: bool) -> Result<(), Error> {
    use std::os::windows::io::AsHandle;
    env.copy_to_fd(std::io::stdout().as_handle(), compact)
}
