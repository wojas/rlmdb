//! Typed flag sets for environments, databases and writes.
//!
//! The bit values are exactly those of `lmdb.h` (see [`crate::consts`]).
//! So `bits()` can be handed to C, and flags read from disk
//! (`MDB_db.md_flags`) can be converted back with `from_bits_retain`.
//!
//! Flags of C LMDB that this implementation does not act on are still
//! representable. [`EnvironmentFlags`] documents per flag what happens.

use crate::consts::*;

bitflags::bitflags! {
    /// Environment flags (`mdb_env_open`, "mdb_env Environment Flags").
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct EnvironmentFlags: u32 {
        /// `MDB_FIXEDMAP`. Accepted and ignored: we never ask for a fixed
        /// map address. The bit is still recorded in the meta page of a new
        /// environment, as C does.
        const FIXED_MAP = MDB_FIXEDMAP;
        /// `MDB_NOSUBDIR`: `path` is the data file itself and the lock file
        /// is `path` + `"-lock"`.
        const NO_SUB_DIR = MDB_NOSUBDIR;
        /// `MDB_NOSYNC`: do not flush buffers to disk when committing.
        const NO_SYNC = MDB_NOSYNC;
        /// `MDB_RDONLY`: open the environment read-only.
        const READ_ONLY = MDB_RDONLY;
        /// `MDB_NOMETASYNC`: flush data but not the meta page on commit.
        const NO_META_SYNC = MDB_NOMETASYNC;
        /// `MDB_WRITEMAP`: write through a writable map of the data file, as
        /// C does.
        ///
        /// The dirty pages of a write transaction are pages of the map
        /// itself, not buffers that the commit writes to the file. So a
        /// commit writes only the meta page, through the map, and then
        /// syncs with `msync`. The data file is extended to the map size
        /// when the environment is opened and when the map grows.
        ///
        /// The files are what C writes with the flag:
        ///
        /// * The pages a transaction writes reach the file even if it
        ///   aborts. They are free pages, which no snapshot uses.
        /// * In LMDB 1.0 environments a transaction never spills.
        /// * In 0.9 environments it spills the pages that became dirty
        ///   last, as `mdb_page_spill` does. A spilled page only stops
        ///   being dirty.
        ///
        /// What the flag changes through the API is as in C:
        ///
        /// * Nested transactions are refused.
        ///   [`RwTxn::begin_nested_txn`](crate::RwTxn::begin_nested_txn)
        ///   returns `MdbError::BadTxn`, which is C 0.9's code. C 1.0
        ///   returns `EINVAL`.
        /// * [`Environment::set_flags`](crate::Environment::set_flags)
        ///   cannot change the flag and returns `EINVAL`.
        /// * A read-only open drops the flag.
        ///   [`Environment::flags`](crate::Environment::flags) does not
        ///   report it then.
        ///
        /// Unlike C, rlmdb never makes the data file shorter when the map
        /// is smaller than the file (`KNOWN_C_BUGS.md` row 57).
        ///
        /// `lmdb.h` forbids mixing processes with and without the flag on
        /// one environment. On most systems it works all the same, because
        /// a file's maps and its descriptors share one page cache: Linux,
        /// macOS, Windows and the BSDs other than OpenBSD. On OpenBSD it
        /// does not work.
        const WRITE_MAP = MDB_WRITEMAP;
        /// `MDB_MAPASYNC`: with [`WRITE_MAP`](Self::WRITE_MAP), flush the
        /// map asynchronously.
        ///
        /// Commits then call `msync` with `MS_ASYNC`, and so do calls of
        /// [`Environment::sync`](crate::Environment::sync) that do not
        /// force. Without `WRITE_MAP` the flag has no effect.
        const MAP_ASYNC = MDB_MAPASYNC;
        /// `MDB_NOTLS`. Accepted. This implementation always behaves this
        /// way: a reader slot belongs to a transaction, not to a thread.
        const NO_TLS = MDB_NOTLS;
        /// `MDB_NOLOCK`: no lock file and no cross-process locking, as in
        /// C. That means no shared mutexes or semaphores and no `fcntl`
        /// locks.
        ///
        /// Other processes are the caller's business. None may write
        /// while this one uses the environment, and none may read while
        /// this one writes.
        ///
        /// Within the process nothing changes. Write transactions are
        /// serialised. Read transactions are tracked in memory, so that
        /// writers never reuse their pages. C tracks none. See
        /// [`Environment::in_memory_readers`](crate::Environment::in_memory_readers).
        const NO_LOCK = MDB_NOLOCK;
        /// `MDB_NORDAHEAD`: advise the OS that access is random.
        const NO_READ_AHEAD = MDB_NORDAHEAD;
        /// `MDB_NOMEMINIT`. Accepted and ignored: buffers are always
        /// zeroed.
        const NO_MEM_INIT = MDB_NOMEMINIT;
        /// `MDB_PREVSNAPSHOT`: open the previous snapshot, the older of
        /// the two meta pages, instead of the latest one. The flag is LMDB
        /// 1.0's. Here it works for environments of both formats.
        ///
        /// The latest transaction is lost once a write transaction commits
        /// on top of the previous snapshot. This may help to get past some
        /// kinds of damage.
        ///
        /// # How long the flag lasts
        ///
        /// The flag lasts until the first write transaction that changes
        /// something commits. With two-phase commit that is the
        /// [`PreparedTxn::commit`], not the prepare. From then on the
        /// environment works as if it was opened without the flag, and
        /// [`Environment::flags`] no longer reports it.
        ///
        /// An empty commit, an abort and a failed commit keep the flag. A
        /// read-only environment keeps it until it is closed.
        ///
        /// # Transaction IDs and rollback
        ///
        /// While the flag lasts, the environment reports the txnid of the
        /// previous snapshot. That is one less than the txnid of the
        /// newest commit, because the meta pages hold consecutive txnids.
        ///
        /// To roll the newest commit back ([`Environment::rollback`]),
        /// pass the reported txnid plus one. The rollback is the same as
        /// without the flag. It then ends the flag, as the first commit
        /// does. C keeps the flag, and then reports the page that the
        /// rollback wrote (`KNOWN_C_BUGS.md` row 71).
        ///
        /// # Other users of the environment
        ///
        /// **Opened for writing**, the environment must be the only user
        /// of its files, as in C. The open fails with `MDB_ENV_BUSY` if
        /// another process has the environment open. Other processes that
        /// open it wait until the first commit, because C's exclusive lock
        /// on the lock file is kept until then.
        ///
        /// **Opened read-only**, it may share the environment:
        ///
        /// * If it is the only user, it keeps the exclusive lock until it
        ///   is closed, as C does.
        /// * Otherwise its read transactions take the older meta page
        ///   while they hold the writer lock for a moment. They leave the
        ///   lock file as it is (`KNOWN_C_BUGS.md` row 68).
        ///
        /// A handle may be closed while it holds the exclusive lock. That
        /// includes a writer that never committed. The close publishes the
        /// latest snapshot for the processes that waited. C leaves them
        /// the previous one (row 70).
        ///
        /// **With [`NO_LOCK`](Self::NO_LOCK)** the handle has the data file
        /// to itself in this process until the first commit. The open
        /// fails with `EBUSY` if the process already has the file open,
        /// and other opens of it fail with `EBUSY` meanwhile.
        ///
        /// [`Environment::flags`]: crate::Environment::flags
        /// [`Environment::rollback`]: crate::Environment::rollback
        /// [`PreparedTxn::commit`]: crate::PreparedTxn::commit
        const PREV_SNAPSHOT = MDB_PREVSNAPSHOT;
    }
}

bitflags::bitflags! {
    /// Database flags (`mdb_dbi_open`, "mdb_dbi_open Database Flags").
    ///
    /// All but [`DatabaseFlags::CREATE`] are persistent and stored in the
    /// database record (`MDB_db.md_flags`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct DatabaseFlags: u32 {
        /// `MDB_REVERSEKEY`: compare keys from the last byte backwards.
        const REVERSE_KEY = MDB_REVERSEKEY;
        /// `MDB_DUPSORT`: allow sorted duplicate data items per key.
        const DUP_SORT = MDB_DUPSORT;
        /// `MDB_INTEGERKEY`: keys are native `unsigned int` or `size_t`.
        const INTEGER_KEY = MDB_INTEGERKEY;
        /// `MDB_DUPFIXED`: with `DUP_SORT`, all data items have one size.
        const DUP_FIXED = MDB_DUPFIXED;
        /// `MDB_INTEGERDUP`: with `DUP_SORT`, data items are native integers.
        const INTEGER_DUP = MDB_INTEGERDUP;
        /// `MDB_REVERSEDUP`: with `DUP_SORT`, compare data from the end.
        const REVERSE_DUP = MDB_REVERSEDUP;
        /// `MDB_CREATE`: create the database if it does not exist.
        const CREATE = MDB_CREATE;
    }
}

bitflags::bitflags! {
    /// Write flags (`mdb_put`, `mdb_cursor_put`, "mdb_put Write Flags").
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct WriteFlags: u32 {
        /// `MDB_NOOVERWRITE`: fail with `KeyExist` if the key exists.
        const NO_OVERWRITE = MDB_NOOVERWRITE;
        /// `MDB_NODUPDATA`: fail with `KeyExist` if the pair exists.
        const NO_DUP_DATA = MDB_NODUPDATA;
        /// `MDB_CURRENT`: replace the item at the cursor position.
        const CURRENT = MDB_CURRENT;
        /// `MDB_RESERVE`: reserve space for the data and return it.
        const RESERVE = MDB_RESERVE;
        /// `MDB_APPEND`: append to the end of the database.
        const APPEND = MDB_APPEND;
        /// `MDB_APPENDDUP`: append to the end of the key's duplicates.
        const APPEND_DUP = MDB_APPENDDUP;
        /// `MDB_MULTIPLE`: store several `DUP_FIXED` items at once.
        const MULTIPLE = MDB_MULTIPLE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_match_c() {
        assert_eq!(EnvironmentFlags::NO_SUB_DIR.bits(), 0x4000);
        assert_eq!(EnvironmentFlags::READ_ONLY.bits(), 0x20000);
        assert_eq!(EnvironmentFlags::NO_READ_AHEAD.bits(), 0x800000);
        assert_eq!(DatabaseFlags::DUP_SORT.bits(), 0x04);
        assert_eq!(DatabaseFlags::CREATE.bits(), 0x40000);
        assert_eq!(WriteFlags::MULTIPLE.bits(), 0x80000);
        assert_eq!(WriteFlags::APPEND_DUP.bits(), 0x40000);
    }
}
