//! `mdb_load`: loads databases from the dump format written by `mdb_dump`,
//! or from plain text pairs of lines with `-T`. The C tool is
//! `tests/lmdb-c/0.9/mdb_load.c`, and [`crate::dumpfmt`] describes the
//! format.
//!
//! ```text
//! mdb_load [-V] [-a] [-f input] [-F 0.9|1.0] [-i] [-n] [-s name] [-N] [-T] dbpath
//! ```
//!
//! The input is read exactly as C reads it: same header keywords and
//! messages, same line numbers in messages, records written through one
//! cursor and committed every 100 records, `mdb_env_sync` after each
//! database.
//!
//! # Formats
//!
//! The environment may be an LMDB 0.9 or an LMDB 1.0 one. `-F 0.9|1.0`, an
//! option of rlmdb's own, gives the format of a new environment. An
//! existing one keeps its format, and `-F` naming the other one makes the
//! open fail with `MDB_VERSION_MISMATCH`. Without `-F` a new environment
//! gets the default format (`rlmdb::EnvironmentBuilder::new_env_format`).
//! That is LMDB 0.9 unless the experimental `RLMDB_DEFAULT_FORMAT`
//! variable says `1.0`.
//!
//! The tool then behaves like the C `mdb_load` of that format:
//!
//! * For 1.0, `db_pagesize=` in the header sets the page size of a new
//!   environment (`mdb_env_set_pagesize`). An invalid size is ignored. A
//!   record with an empty key is skipped with a warning.
//! * The tool of 0.9 warns about `db_pagesize=` as an unknown keyword and
//!   fails on an empty key.
//!
//! # Incremental dumps (`-i`)
//!
//! `-i` is an option of LMDB 1.0. The input is an incremental dump
//! (`mdb_dump -i`), which [`rlmdb::Environment::incr_load`] applies to the
//! environment, as `tests/lmdb-c/1.0/mdb_load.c` does. Such input has no
//! header and no text, and `-a`, `-s`, `-N` and `-T` are ignored.
//!
//! The environment is opened, and created if need be, with `MDB_NOSYNC`
//! and the defaults, as in C. The load itself writes the meta pages of
//! each dump after its data pages and syncs before and after them. C
//! writes the meta pages first and does not sync (`KNOWN_C_BUGS.md`
//! row 65).
//!
//! An interrupted load keeps the meta pages of the base. It keeps the base
//! snapshot whole only if the dump spans at most two commits. A dump cut
//! at a record boundary looks whole. So load onto a copy that can be
//! thrown away, or keep the base until the load has succeeded. Loading the
//! same dump again completes an interrupted one.
//!
//! Incremental dumps exist only for LMDB 1.0, so `-i` always means 1.0:
//!
//! * A new environment is a 1.0 one with the default page size, whatever
//!   the experimental `RLMDB_DEFAULT_FORMAT` says. The tool of C 1.0
//!   creates 1.0 files.
//! * `-F 0.9` with `-i` is a usage error, before anything is opened.
//! * An existing environment keeps its format. A 0.9 one fails in the load
//!   with `ENOTSUP`.
//!
//! The messages are "mdb_env_open failed, …" and
//! "mdb_env_incr_load failed, error N …".
//!
//! # Deliberate differences from C 0.9.37
//!
//! * The header flags of the *first* database (`dupsort=1`, …) are used.
//!   C drops them (`KNOWN_C_BUGS.md` row 1).
//! * `format=` applies to the database whose header it is in. C keeps
//!   `print` mode for all later databases once one header selected it.
//! * A header line without `=` is "unexpected format" (fatal). C searches
//!   its whole 4 KiB line buffer, so leftovers of an earlier, longer line
//!   can make it print "unrecognized keyword ignored" instead.
//! * Lines are read whole, whatever their length, and NUL bytes in them
//!   are data. The `fgets`/`strlen` logic of C mangles both cases.
//! * After loading the main DB with `-a`, its default comparator is
//!   restored for the next database. C keeps "always greater", so named
//!   databases after it cannot be found in the main DB.

use std::fs::File;
use std::io::{self, BufRead};

use rlmdb::{
    CursorId, CursorOp, DatabaseFlags, Dbi, Environment, EnvironmentFlags, Format, RwTxn,
    Transaction, WriteFlags,
};

use crate::cfmt::{atoi, crt_errno, cstr, err_code, scan_unsigned, strerror};
use crate::common::{create_db, path_of, report_failed, Tool, EXIT_FAILURE};
use crate::dump::DB_FLAG_NAMES;
use crate::dumpfmt::decode_line_into;
use crate::getopt::{GetOpt, Opt};
use crate::output::eprint_bytes;

const SYNOPSIS: &str = "[-V] [-a] [-f input] [-F 0.9|1.0] [-i] [-n] [-s name] [-N] [-T] dbpath";

/// The page sizes `mdb_env_set_pagesize` (LMDB 1.0) accepts.
const SET_PAGESIZE: std::ops::RangeInclusive<u32> = 256..=65536;

/// Records per write transaction. C commits after every 100 records that
/// it stores. Records that `-N` skips do not count.
const BATCH: usize = 100;

/// What a dump header says (the parts of `mdb_load.c`'s globals that
/// `readhdr` sets).
#[derive(Debug, Default)]
struct Header {
    /// `format=print` (C's `mode & PRINT`).
    print: bool,
    /// `database=`: the database to load into. `-s` gives the default.
    subname: Option<Vec<u8>>,
    /// The flag lines (`dupsort=1`, …).
    flags: DatabaseFlags,
    /// `mapaddr=`. Only whether it is non-zero matters.
    map_address: u64,
    /// `mapsize=`.
    map_size: u64,
    /// `maxreaders=`.
    max_readers: u32,
    /// `db_pagesize=`, the `pagesize` of LMDB 1.0. 0 means not given. Like
    /// the global of C 1.0, it keeps its value across headers.
    page_size: u32,
}

/// The input stream with C's line counter and end-of-input flag.
struct Input {
    reader: Box<dyn BufRead>,
    /// `lineno`: lines read so far.
    lineno: usize,
    /// `Eof`: no more databases follow. That is the end of input or a
    /// fatal format error.
    eof: bool,
    /// `-T`: plain text, no headers and no leading spaces.
    plain: bool,
    /// The format of the environment. Its C `mdb_load` decides how the
    /// input is read, see the module documentation. Before the open, this
    /// is the format that the environment will have.
    format: Format,
    prog: Vec<u8>,
    /// Line buffer, reused.
    line: Vec<u8>,
}

/// Why [`Input::read_line`] returned no value.
#[derive(Debug, PartialEq, Eq)]
enum NoValue {
    /// `DATA=END`, the end of input, or malformed input. For malformed
    /// input `eof` is set and a message was printed.
    End,
}

impl Input {
    /// `fgetc`: one byte, `None` at the end of input. Read errors count as
    /// the end of input, as in C.
    fn getc(&mut self) -> Option<u8> {
        let c = *self.reader.fill_buf().ok()?.first()?;
        self.reader.consume(1);
        Some(c)
    }

    /// `fgets` of a whole line into `line`, with its newline if any.
    /// Returns `false` if nothing could be read.
    fn gets(&mut self, line: &mut Vec<u8>) -> bool {
        line.clear();
        matches!(self.reader.read_until(b'\n', line), Ok(n) if n > 0)
    }

    /// Writes `"<prog>: line <n>: <msg>"` to standard error.
    fn message(&self, msg: &[u8]) {
        eprint_bytes(&[
            &self.prog,
            format!(": line {}: ", self.lineno).as_bytes(),
            msg,
        ]);
    }

    /// `badend()`: malformed or truncated input ends the load.
    fn bad_end(&mut self) -> NoValue {
        self.eof = true;
        self.message(b"unexpected end of input\n");
        NoValue::End
    }

    /// `readhdr()`: reads header lines up to `HEADER=END`, or the end of
    /// input, into `hdr`. Returns `Err(())` after a fatal message.
    fn read_header(&mut self, hdr: &mut Header) -> Result<(), ()> {
        hdr.flags = DatabaseFlags::empty();
        hdr.print = false;
        let mut line = Vec::new();
        while self.gets(&mut line) {
            self.lineno += 1;
            if let Some(rest) = line.strip_prefix(b"VERSION=") {
                let version = atoi(rest);
                if version > 3 {
                    self.message(format!("unsupported VERSION {version}\n").as_bytes());
                    return Err(());
                }
            } else if line.starts_with(b"HEADER=END") {
                break;
            } else if let Some(rest) = line.strip_prefix(b"format=") {
                if rest.starts_with(b"print") {
                    hdr.print = true;
                } else if !rest.starts_with(b"bytevalue") {
                    // C prints the rest of the line including its newline.
                    self.message(&[b"unsupported FORMAT ", cstr(rest), b"\n"].concat());
                    return Err(());
                }
            } else if let Some(rest) = line.strip_prefix(b"database=") {
                hdr.subname = Some(cstr(strip_newline(rest)).to_vec());
            } else if let Some(rest) = line.strip_prefix(b"type=") {
                if !rest.starts_with(b"btree") {
                    self.message(&[b"unsupported type ", cstr(rest), b"\n"].concat());
                    return Err(());
                }
            } else if let Some(rest) = line.strip_prefix(b"mapaddr=") {
                hdr.map_address = self.number(rest, 16, "mapaddr")?;
            } else if let Some(rest) = line.strip_prefix(b"mapsize=") {
                hdr.map_size = self.plain_decimal(rest, "mapsize")?;
            } else if let Some(rest) = line.strip_prefix(b"maxreaders=") {
                hdr.max_readers = self.max_readers(rest)?;
            } else if let Some(rest) = line
                .strip_prefix(b"db_pagesize=")
                .filter(|_| self.format == Format::V10)
            {
                // LMDB 1.0 only; 0.9's mdb_load does not know the keyword.
                hdr.page_size = self
                    .plain_decimal(rest, "pagesize")?
                    .try_into()
                    .map_err(|_| {
                        self.message(
                            &[b"invalid pagesize ", cstr(strip_newline(rest)), b"\n"].concat(),
                        );
                    })?;
            } else if let Some((flag, name)) = DB_FLAG_NAMES.iter().find(|(_, name)| {
                line.starts_with(name.as_bytes()) && line.get(name.len()) == Some(&b'=')
            }) {
                // `<flag>=1`, as mdb_dump writes a set flag. C sets the
                // flag for any value, `dupsort=0` too (KNOWN_C_BUGS.md
                // row 55).
                let value = cstr(strip_newline(&line[name.len() + 1..]));
                if value != b"1" {
                    self.message(&[b"invalid ", name.as_bytes(), b" ", value, b"\n"].concat());
                    return Err(());
                }
                hdr.flags |= *flag;
            } else {
                match line.iter().position(|&b| b == b'=') {
                    None => {
                        self.message(b"unexpected format\n");
                        return Err(());
                    }
                    Some(i) => self.message(
                        &[b"unrecognized keyword ignored: ", cstr(&line[..i]), b"\n"].concat(),
                    ),
                }
            }
        }
        Ok(())
    }

    /// `sscanf(rest, "%zu"/"%p")` of a header value, with C's message for
    /// an invalid one.
    fn number(&self, rest: &[u8], radix: u32, what: &str) -> Result<u64, ()> {
        let text = cstr(strip_newline(rest));
        scan_unsigned(text, radix).ok_or_else(|| {
            self.message(&[format!("invalid {what} ").as_bytes(), text, b"\n"].concat());
        })
    }

    /// A header number as `mdb_dump` writes it, and nothing else.
    /// `mdb_dump` writes a plain decimal (`%u`/`%zu`). 0 leaves the
    /// default, as in C.
    ///
    /// C reads these numbers with `sscanf`, which also takes a sign,
    /// blanks and trailing junk. So `maxreaders=-1` passes as four billion
    /// readers, a 256 GiB lock file, and `mapsize=-1` as a map size that
    /// nothing opens again (`KNOWN_C_BUGS.md` row 53).
    ///
    /// Anything else is "invalid <what>", which is C's message for a value
    /// that `sscanf` cannot read at all.
    fn plain_decimal(&self, rest: &[u8], what: &str) -> Result<u64, ()> {
        let text = cstr(strip_newline(rest));
        let plain = !text.is_empty() && text.iter().all(u8::is_ascii_digit);
        plain
            .then(|| std::str::from_utf8(text).ok()?.parse::<u64>().ok())
            .flatten()
            .ok_or_else(|| {
                self.message(&[format!("invalid {what} ").as_bytes(), text, b"\n"].concat());
            })
    }

    /// `maxreaders=`: [`plain_decimal`](Self::plain_decimal), at most
    /// `MAX_READERS_LIMIT`. The library refuses more. C takes any count
    /// (`KNOWN_C_BUGS.md` row 60). A larger count is "invalid maxreaders"
    /// too, before any environment is created.
    fn max_readers(&self, rest: &[u8]) -> Result<u32, ()> {
        self.plain_decimal(rest, "maxreaders")?
            .try_into()
            .ok()
            .filter(|&n| n <= rlmdb::consts::MAX_READERS_LIMIT)
            .ok_or_else(|| {
                self.message(&[b"invalid maxreaders ", cstr(strip_newline(rest)), b"\n"].concat());
            })
    }

    /// `readline()`: the next key or data item into `value`.
    ///
    /// In dump mode a data line starts with a space, and `DATA=END` ends
    /// the database. Any other line, a line without newline or a malformed
    /// encoding ends the whole load with "unexpected end of input". The
    /// end of input ends it silently.
    fn read_value(&mut self, value: &mut Vec<u8>, print: bool) -> Result<(), NoValue> {
        let mut line = std::mem::take(&mut self.line);
        let rc = self.read_value_with(&mut line, value, print);
        self.line = line;
        rc
    }

    fn read_value_with(
        &mut self,
        line: &mut Vec<u8>,
        value: &mut Vec<u8>,
        print: bool,
    ) -> Result<(), NoValue> {
        if !self.plain {
            let Some(c) = self.getc() else {
                self.eof = true;
                return Err(NoValue::End);
            };
            if c != b' ' {
                self.lineno += 1;
                // The rest of the line. For an empty line that is the next
                // one, since the newline was consumed above, as in C.
                if !self.gets(line) {
                    return Err(self.bad_end());
                }
                if c == b'D' && line.starts_with(b"ATA=END") {
                    return Err(NoValue::End);
                }
                return Err(self.bad_end());
            }
        }
        if !self.gets(line) {
            self.eof = true;
            return Err(NoValue::End);
        }
        self.lineno += 1;
        // C: strlen() == 0, i.e. a NUL right after the leading space.
        if line.first() == Some(&0) {
            return Err(self.bad_end());
        }
        // The last line of the input has no newline.
        if line.pop() != Some(b'\n') {
            return Err(self.bad_end());
        }
        if decode_line_into(line, print, value) {
            Ok(())
        } else {
            Err(self.bad_end())
        }
    }
}

/// The value of a header line without its trailing newline.
fn strip_newline(rest: &[u8]) -> &[u8] {
    rest.strip_suffix(b"\n").unwrap_or(rest)
}

/// The comparator of `-a` (`greater()` in `mdb_load.c`). Every new item
/// sorts after all existing ones, so records are stored in input order.
fn greater(_a: &[u8], _b: &[u8]) -> std::cmp::Ordering {
    std::cmp::Ordering::Greater
}

/// Command line options.
#[derive(Debug, Default)]
struct Options {
    /// `-a`.
    append: bool,
    /// `-f input`.
    input: Option<File>,
    /// `-n`.
    no_sub_dir: bool,
    /// `-s name`.
    subname: Option<Vec<u8>>,
    /// `-N`: `MDB_NOOVERWRITE | MDB_NODUPDATA`, existing records are kept.
    no_overwrite: bool,
    /// `-T`.
    plain: bool,
    /// `-F 0.9|1.0`: the format of a new environment.
    format: Option<Format>,
    /// `-i`: load an incremental dump.
    incr: bool,
}

/// The `main` of `mdb_load`; returns the exit code.
pub fn run(tool: &mut Tool, args: &[Vec<u8>]) -> i32 {
    if args.len() < 2 {
        return tool.usage(SYNOPSIS);
    }
    let mut o = Options::default();
    let mut getopt = GetOpt::new(args, "af:F:ins:NQTV");
    while let Some(opt) = getopt.next() {
        match opt {
            Opt::Flag(b'V') => return tool.version(),
            Opt::Flag(b'a') => o.append = true,
            Opt::Arg(b'f', path) => match File::open(path_of(&path)) {
                // freopen(optarg, "r", stdin)
                Ok(f) => o.input = Some(f),
                Err(e) => {
                    let text = strerror(crt_errno(&e));
                    tool.eprint_prog(&[&path, b": reopen: ", text.as_bytes(), b"\n"]);
                    return EXIT_FAILURE;
                }
            },
            Opt::Arg(b'F', name) => match Format::from_name(&name) {
                Some(f) => o.format = Some(f),
                None => {
                    tool.eprint_prog(&[&name, b": unknown format, use 0.9 or 1.0\n"]);
                    return EXIT_FAILURE;
                }
            },
            Opt::Flag(b'i') => o.incr = true,
            Opt::Flag(b'n') => o.no_sub_dir = true,
            Opt::Arg(b's', name) => o.subname = Some(name),
            Opt::Flag(b'N') => o.no_overwrite = true,
            // -Q: MDB_NOSYNC, which mdb_load always uses anyway.
            Opt::Flag(b'Q') => {}
            Opt::Flag(b'T') => o.plain = true,
            Opt::Invalid(msg) => {
                eprint_bytes(&[&msg]);
                return tool.usage(SYNOPSIS);
            }
            _ => return tool.usage(SYNOPSIS),
        }
    }
    let operands = getopt.operands();
    if operands.len() != 1 {
        return tool.usage(SYNOPSIS);
    }
    let envname = &operands[0];
    if o.incr {
        if o.format == Some(Format::V09) {
            tool.eprint_prog(&[b"-i loads LMDB 1.0 environments only, not with -F 0.9\n"]);
            return tool.usage(SYNOPSIS);
        }
        return load_incremental(o, envname);
    }

    // As C reads it: in text mode on Windows (`output::text_input`).
    let reader: Box<dyn BufRead> = match o.input.take() {
        Some(f) => crate::output::text_input(Box::new(f)),
        None => crate::output::text_input(Box::new(io::stdin())),
    };
    // The format that the environment will have: that of -F, else that of
    // an existing file, else the default. A file that cannot be sniffed
    // fails at the open.
    let format = o.format.unwrap_or_else(|| {
        let flags = if o.no_sub_dir {
            EnvironmentFlags::NO_SUB_DIR
        } else {
            EnvironmentFlags::empty()
        };
        match rlmdb::sniff_format(path_of(envname), flags) {
            Ok(Some(f)) => f,
            _ => crate::common::env_builder().new_env_format(),
        }
    });
    let mut input = Input {
        reader,
        lineno: 0,
        eof: false,
        plain: o.plain,
        format,
        prog: tool.prog.clone(),
        line: Vec::new(),
    };
    let mut hdr = Header {
        subname: o.subname.take(),
        // -T: plain text is in the print encoding.
        print: o.plain,
        ..Header::default()
    };
    if !o.plain && input.read_header(&mut hdr).is_err() {
        return EXIT_FAILURE;
    }

    let mut flags = EnvironmentFlags::NO_SYNC;
    if o.no_sub_dir {
        flags |= EnvironmentFlags::NO_SUB_DIR;
    }
    if hdr.map_address != 0 {
        flags |= EnvironmentFlags::FIXED_MAP;
    }
    let mut builder = crate::common::env_builder();
    builder.max_dbs(2).flags(flags);
    if let Some(f) = o.format {
        builder.format(f);
    }
    if hdr.max_readers != 0 {
        builder.max_readers(hdr.max_readers);
    }
    if hdr.map_size != 0 {
        builder.map_size(usize::try_from(hdr.map_size).unwrap_or(usize::MAX));
    }
    // C 1.0 ignores the result of mdb_env_set_pagesize, so an invalid size
    // is no error. An existing environment keeps its page size.
    if format == Format::V10
        && hdr.page_size.is_power_of_two()
        && SET_PAGESIZE.contains(&hdr.page_size)
    {
        builder.page_size(hdr.page_size as usize);
    }
    let env = match builder.open_with_permissions(path_of(envname), 0o664) {
        Ok(env) => env,
        Err(e) => {
            report_failed("mdb_env_open", &e);
            return EXIT_FAILURE;
        }
    };
    input.format = env.format();

    let mut loader = Loader {
        env: &env,
        input,
        append: o.append,
        put_flags: if o.no_overwrite {
            WriteFlags::NO_OVERWRITE | WriteFlags::NO_DUP_DATA
        } else {
            WriteFlags::empty()
        },
    };
    let mut first = true;
    while !loader.input.eof {
        if first {
            // The first header was read before opening the environment.
            // C resets its flags here (KNOWN_C_BUGS.md row 1). We keep
            // them.
            first = false;
        } else if !o.plain && loader.input.read_header(&mut hdr).is_err() {
            return EXIT_FAILURE;
        }
        if loader.load_db(&hdr).is_err() {
            return EXIT_FAILURE;
        }
    }
    0
}

/// `-i`: opens the environment and applies the incremental dump on the
/// input. The input is the file of `-f`, else standard input, read as
/// bytes.
fn load_incremental(o: Options, envname: &[u8]) -> i32 {
    let mut flags = EnvironmentFlags::NO_SYNC;
    if o.no_sub_dir {
        flags |= EnvironmentFlags::NO_SUB_DIR;
    }
    let mut builder = crate::common::env_builder();
    builder.flags(flags);
    // -F is 1.0 here. Without it a new environment is 1.0 too, whatever
    // the process default or the variable says. An existing one keeps its
    // format. A file that cannot be sniffed fails at the open.
    let new = matches!(rlmdb::sniff_format(path_of(envname), flags), Ok(None));
    if o.format.is_some() || new {
        builder.format(Format::V10);
    }
    let mut env = match builder.open_with_permissions(path_of(envname), 0o664) {
        Ok(env) => env,
        Err(e) => {
            report_failed("mdb_env_open", &e);
            return EXIT_FAILURE;
        }
    };
    let rc = match o.input {
        Some(file) => env.incr_load(file),
        None => stdin_file().and_then(|file| env.incr_load(file)),
    };
    match rc {
        Ok(()) => 0,
        Err(e) => {
            report_failed("mdb_env_incr_load", &e);
            EXIT_FAILURE
        }
    }
}

/// The descriptor of standard input, on Windows its handle, as a file. It
/// is read without the text-mode translation. The `mdb_load -i` of C 1.0
/// reads `MDB_STDIN` with `read`/`ReadFile`.
fn stdin_file() -> Result<File, rlmdb::Error> {
    #[cfg(unix)]
    let fd = std::os::fd::AsFd::as_fd(&io::stdin()).try_clone_to_owned()?;
    #[cfg(windows)]
    let fd = std::os::windows::io::AsHandle::as_handle(&io::stdin()).try_clone_to_owned()?;
    Ok(File::from(fd))
}

/// The state of a load: the environment, the input and the put options.
struct Loader<'env> {
    env: &'env Environment,
    input: Input,
    append: bool,
    put_flags: WriteFlags,
}

/// A transaction and its cursor, renewed every [`BATCH`] records.
struct Batch<'env> {
    txn: RwTxn<'env>,
    cursor: CursorId,
}

impl<'env> Loader<'env> {
    /// One iteration of the main loop of `mdb_load.c`: loads the records
    /// that follow a header into `hdr.subname`. Returns `Err(())` after a
    /// message.
    fn load_db(&mut self, hdr: &Header) -> Result<(), ()> {
        let env = self.env;
        let mut txn = begin(env)?;
        let dbi = match create_db(
            &mut txn,
            hdr.subname.as_deref(),
            hdr.flags | DatabaseFlags::CREATE,
        ) {
            Ok(d) => d,
            Err(e) => {
                report_failed("mdb_dbi_open", &e);
                return Err(());
            }
        };
        let dupsort = hdr.flags.contains(DatabaseFlags::DUP_SORT);
        if self.append {
            // As C: records go in input order, without comparing.
            let _ = txn.set_compare(dbi, Some(greater));
            if dupsort {
                let _ = txn.set_dupsort(dbi, Some(greater));
            }
        }
        let mut batch = open_cursor(txn, dbi)?;

        // The previous key with -a on DUPSORT (C's `prevk`).
        let mut prev_key: Vec<u8> = Vec::new();
        let mut key = Vec::new();
        let mut data = Vec::new();
        let mut count = 0usize;
        loop {
            if self.input.read_value(&mut key, hdr.print).is_err() {
                break;
            }
            if self.input.read_value(&mut data, hdr.print).is_err() {
                self.input.message(b"failed to read key value\n");
                return Err(());
            }
            if key.is_empty() && self.input.format == Format::V10 {
                // C 1.0; 0.9's mdb_cursor_put fails with MDB_BAD_VALSIZE.
                self.input.message(b"zero-length key(ignored)\n");
                continue;
            }
            let mut flags = self.put_flags;
            if self.append {
                if dupsort && prev_key == key {
                    // Another duplicate of the key the cursor is on.
                    flags |= WriteFlags::CURRENT | WriteFlags::APPEND_DUP;
                } else {
                    flags |= WriteFlags::APPEND;
                    if dupsort {
                        prev_key.clone_from(&key);
                    }
                }
            }
            match batch.txn.cursor_put(batch.cursor, &key, &data, flags) {
                Ok(()) => {}
                // As C: a record that -N skips does not count toward the
                // batch. It is skipped because its key, or for DUPSORT the
                // pair, exists.
                Err(rlmdb::Error::Mdb(rlmdb::MdbError::KeyExist)) if !self.put_flags.is_empty() => {
                    continue;
                }
                Err(e) => {
                    let rc = err_code(&e);
                    self.input.message(
                        format!("mdb_cursor_put failed, error {rc} {}\n", strerror(rc)).as_bytes(),
                    );
                    return Err(());
                }
            }
            count += 1;
            if count == BATCH {
                self.commit(batch.txn)?;
                let txn = begin(env)?;
                batch = open_cursor(txn, dbi)?;
                if self.append {
                    if let Ok(Some((k, _))) =
                        batch
                            .txn
                            .cursor_get(batch.cursor, None, None, CursorOp::Last)
                    {
                        prev_key = k.to_vec();
                    }
                }
                count = 0;
            }
        }
        self.commit(batch.txn)?;
        // mdb_load always runs with MDB_NOSYNC and syncs once per database.
        if let Err(e) = env.sync(true) {
            report_failed("mdb_env_sync", &e);
            return Err(());
        }
        if self.append && dbi == Dbi::MAIN {
            let _ = env.set_compare(dbi, None);
            let _ = env.set_dupsort(dbi, None);
        }
        env.close_db(dbi);
        Ok(())
    }

    /// `mdb_txn_commit` with C's message.
    fn commit(&self, txn: RwTxn<'_>) -> Result<(), ()> {
        txn.commit().map_err(|e| {
            let text = strerror(err_code(&e));
            self.input
                .message(format!("txn_commit: {text}\n").as_bytes());
        })
    }
}

/// `mdb_txn_begin` with C's message.
fn begin(env: &Environment) -> Result<RwTxn<'_>, ()> {
    env.begin_rw_txn()
        .map_err(|e| report_failed("mdb_txn_begin", &e))
}

/// `mdb_cursor_open` with C's message.
fn open_cursor(mut txn: RwTxn<'_>, dbi: Dbi) -> Result<Batch<'_>, ()> {
    match txn.open_cursor(dbi) {
        Ok(cursor) => Ok(Batch { txn, cursor }),
        Err(e) => {
            report_failed("mdb_cursor_open", &e);
            Err(())
        }
    }
}
