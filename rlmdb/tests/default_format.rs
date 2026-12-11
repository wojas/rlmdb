//! The format of new environments that do not ask for one
//! (`DUAL_FORMAT.md` §4.2). It is the first of these that is set:
//!
//! 1. The process default of `rlmdb::set_default_format`.
//! 2. The experimental `RLMDB_DEFAULT_FORMAT` variable. Only builders that
//!    read the environment read it, and not with `RLMDB_IGNORE_ENV`.
//! 3. The fallback of the builder (`fallback_format`), which is LMDB 0.9
//!    unless set.
//!
//! The tests also check that none of them changes what an existing file is
//! opened as.
//!
//! The process default and the variables are process-wide. So every test
//! of this file holds [`SERIAL`] and resets them before it returns. The
//! tests are in a test binary of their own: no other test opens an
//! environment while one of them has a variable set.

mod common;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rlmdb::{
    process_default_format, set_default_format, Environment, EnvironmentBuilder, EnvironmentFlags,
    Error, Format, MdbError, DEFAULT_FORMAT_ENV, IGNORE_ENV,
};

/// Serialises the tests of this file, see the module documentation.
static SERIAL: Mutex<()> = Mutex::new(());

/// Holds [`SERIAL`] and clears the process default and the variable, also
/// when the test fails.
struct Defaults(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Defaults {
    fn take() -> Defaults {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        set_default_format(None);
        clear_vars();
        Defaults(guard)
    }

    fn set_var(&self, value: &str) {
        std::env::set_var(DEFAULT_FORMAT_ENV, value);
    }
}

impl Drop for Defaults {
    fn drop(&mut self) {
        set_default_format(None);
        clear_vars();
    }
}

/// Removes the variables the tests set.
fn clear_vars() {
    std::env::remove_var(DEFAULT_FORMAT_ENV);
    std::env::remove_var(IGNORE_ENV);
}

/// A builder that reads the environment variables.
fn builder() -> EnvironmentBuilder {
    let mut b = Environment::builder();
    b.read_environment(true);
    b
}

/// The format a new environment opened by [`builder`] would get.
fn default_format() -> Format {
    builder().new_env_format()
}

/// [`default_format`] with the fallback `fallback`.
fn default_format_or(fallback: Format) -> Format {
    builder().fallback_format(fallback).new_env_format()
}

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("rlmdb-defmt-")
        .tempdir_in(common::scratch_root())
        .unwrap()
}

/// Creates an environment at `dir` without a format request, reading the
/// variables, and returns its format.
fn create(dir: &Path) -> Format {
    builder().open(dir).unwrap().format()
}

#[test]
fn without_defaults_new_environments_are_0_9() {
    let _d = Defaults::take();
    assert_eq!(process_default_format(), None);
    assert_eq!(default_format(), Format::V09);
    assert_eq!(create(tmp().path()), Format::V09);
}

#[test]
fn process_default() {
    let _d = Defaults::take();
    set_default_format(Some(Format::V10));
    assert_eq!(process_default_format(), Some(Format::V10));
    assert_eq!(default_format(), Format::V10);
    assert_eq!(create(tmp().path()), Format::V10);
    // A request of the builder wins.
    let dir = tmp();
    let env = builder().format(Format::V09).open(dir.path()).unwrap();
    assert_eq!(env.format(), Format::V09);
    drop(env);
    set_default_format(Some(Format::V09));
    assert_eq!(create(tmp().path()), Format::V09);
    set_default_format(None);
    assert_eq!(process_default_format(), None);
    assert_eq!(default_format(), Format::V09);
}

#[test]
fn environment_variable() {
    let d = Defaults::take();
    d.set_var("1.0");
    assert_eq!(default_format(), Format::V10);
    assert_eq!(create(tmp().path()), Format::V10);
    d.set_var("0.9");
    assert_eq!(create(tmp().path()), Format::V09);
    // Read at every open: unset again, the next one is 0.9.
    d.set_var("1.0");
    assert_eq!(create(tmp().path()), Format::V10);
    std::env::remove_var(DEFAULT_FORMAT_ENV);
    assert_eq!(create(tmp().path()), Format::V09);
}

#[test]
fn the_rust_api_reads_the_variable_only_on_request() {
    let d = Defaults::take();
    d.set_var("1.0");
    let dir = tmp();
    let env = Environment::builder().open(dir.path()).unwrap();
    assert_eq!(env.format(), Format::V09);
    assert_eq!(Environment::builder().new_env_format(), Format::V09);
    let mut off = builder();
    off.read_environment(false);
    assert_eq!(off.new_env_format(), Format::V09);
    assert_eq!(off.open(tmp().path()).unwrap().format(), Format::V09);
    // The process default does not depend on it.
    set_default_format(Some(Format::V10));
    assert_eq!(Environment::builder().new_env_format(), Format::V10);
}

#[test]
fn rlmdb_ignore_env_blocks_the_variable() {
    let d = Defaults::take();
    d.set_var("1.0");
    for value in ["1", "0", "no", " "] {
        std::env::set_var(IGNORE_ENV, value);
        assert_eq!(default_format(), Format::V09, "{value:?}");
        assert_eq!(create(tmp().path()), Format::V09, "{value:?}");
    }
    // Empty means unset.
    std::env::set_var(IGNORE_ENV, "");
    assert_eq!(default_format(), Format::V10);
    assert_eq!(create(tmp().path()), Format::V10);
    std::env::remove_var(IGNORE_ENV);
    assert_eq!(create(tmp().path()), Format::V10);
}

#[test]
fn unparseable_values_are_ignored() {
    let d = Defaults::take();
    for value in [
        "", "1", "10", "1.0 ", " 1.0", "v1.0", "1.0.2", "0.9.36", "LMDB 1.0",
    ] {
        d.set_var(value);
        assert_eq!(default_format(), Format::V09, "{value:?}");
        assert_eq!(create(tmp().path()), Format::V09, "{value:?}");
    }
    // Not UTF-8. On Windows it is not UTF-16 either, but an unpaired
    // surrogate.
    #[cfg(unix)]
    std::env::set_var(
        DEFAULT_FORMAT_ENV,
        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"1.0\xff"),
    );
    #[cfg(windows)]
    std::env::set_var(
        DEFAULT_FORMAT_ENV,
        <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[
            u16::from(b'1'),
            u16::from(b'.'),
            u16::from(b'0'),
            0xd800,
        ]),
    );
    assert_eq!(default_format(), Format::V09);
}

#[test]
fn order_builder_then_process_default_then_variable() {
    let d = Defaults::take();
    d.set_var("1.0");
    set_default_format(Some(Format::V09));
    assert_eq!(default_format(), Format::V09);
    assert_eq!(create(tmp().path()), Format::V09);
    let dir = tmp();
    let env = builder().format(Format::V10).open(dir.path()).unwrap();
    assert_eq!(env.format(), Format::V10);
    drop(env);
    set_default_format(None);
    assert_eq!(create(tmp().path()), Format::V10);
}

#[test]
fn defaults_never_apply_to_existing_files() {
    let d = Defaults::take();
    let (old09, old10) = (tmp(), tmp());
    assert_eq!(create(old09.path()), Format::V09);
    d.set_var("1.0");
    assert_eq!(create(old10.path()), Format::V10);
    // With either default, both files open in their own format, read-only
    // too. There is no MDB_VERSION_MISMATCH.
    for (default, var) in [(None, "1.0"), (None, "0.9"), (Some(Format::V10), "0.9")] {
        set_default_format(default);
        d.set_var(var);
        for (dir, format) in [(&old09, Format::V09), (&old10, Format::V10)] {
            assert_eq!(create(dir.path()), format);
            let env = builder()
                .flags(EnvironmentFlags::READ_ONLY)
                .open(dir.path())
                .unwrap();
            assert_eq!(env.format(), format);
        }
    }
    // An explicit request for the other format is still refused.
    set_default_format(Some(Format::V10));
    let err = builder()
        .format(Format::V10)
        .open(old09.path())
        .unwrap_err();
    assert!(
        matches!(err, Error::Mdb(MdbError::VersionMismatch)),
        "{err:?}"
    );
}

/// Creates an environment at `dir` without a format request, with
/// fallback `fallback`, and returns its format.
fn create_with_fallback(dir: &Path, fallback: Format) -> Format {
    builder()
        .fallback_format(fallback)
        .open(dir)
        .unwrap()
        .format()
}

#[test]
fn fallback_format_comes_last() {
    let d = Defaults::take();
    assert_eq!(default_format_or(Format::V10), Format::V10);
    assert_eq!(default_format_or(Format::V09), Format::V09);
    assert_eq!(create_with_fallback(tmp().path(), Format::V10), Format::V10);
    assert_eq!(create_with_fallback(tmp().path(), Format::V09), Format::V09);
    // The variable and the process default come first.
    d.set_var("0.9");
    assert_eq!(default_format_or(Format::V10), Format::V09);
    assert_eq!(create_with_fallback(tmp().path(), Format::V10), Format::V09);
    set_default_format(Some(Format::V10));
    assert_eq!(default_format_or(Format::V09), Format::V10);
    assert_eq!(create_with_fallback(tmp().path(), Format::V09), Format::V10);
    set_default_format(None);
    std::env::remove_var(DEFAULT_FORMAT_ENV);
    // A request of the builder wins.
    let dir = tmp();
    let env = builder()
        .fallback_format(Format::V10)
        .format(Format::V09)
        .open(dir.path())
        .unwrap();
    assert_eq!(env.format(), Format::V09);
    drop(env);
    // An existing file keeps its format: no MDB_VERSION_MISMATCH.
    assert_eq!(create_with_fallback(dir.path(), Format::V10), Format::V09);
    let old10 = tmp();
    assert_eq!(create_with_fallback(old10.path(), Format::V10), Format::V10);
    assert_eq!(create_with_fallback(old10.path(), Format::V09), Format::V10);
}

#[test]
fn page_size_with_a_default_of_1_0() {
    let _d = Defaults::take();
    // EnvironmentBuilder::page_size is for 1.0 environments. The default
    // format decides whether a new environment is one.
    set_default_format(Some(Format::V10));
    let dir = tmp();
    let env = builder().page_size(1024).open(dir.path()).unwrap();
    assert_eq!((env.format(), env.page_size()), (Format::V10, 1024));
    drop(env);
    set_default_format(None);
    let err = builder().page_size(1024).open(tmp().path()).unwrap_err();
    assert_eq!(err.to_err_code(), libc::EINVAL, "{err:?}");
}
