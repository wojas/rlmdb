/* cpeer.h - shared declarations of the C interop peer.
 *
 * `cpeer` implements the peer command protocol documented in
 * interop/README.md. It uses only the public LMDB API (lmdb.h), except for
 * `check-freelist`, which reads the data file directly to audit page usage.
 * A Rust peer (`rpeer`) implements the same protocol. The test harness runs
 * both against one environment and compares what they see.
 *
 * Files:
 *   cpeer.c           main(), option parsing, env open helpers
 *   dataset.c         the deterministic data set (keys, values, comparators)
 *   cpeer_data.c      fill, verify, delete, drop, dump
 *   cpeer_loops.c     hold-reader, hold-env, hold-writer, prepare, rollback,
 *                     writer-loop, reader-loop
 *   cpeer_misc.c      create, stat, readers, reader-check, copy, nested-test, gen
 *   cpeer_pagewalk.c  check-freelist (raw page walk of a pinned snapshot)
 */
#ifndef CPEER_H
#define CPEER_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

/* pthreads, getpid, mkdir, pread, ... on Windows (POSIX: the system headers). */
#include "../../tests/compat/posix_compat.h"

#include "lmdb.h"
#ifdef LMDB_RUST
/* cpeer_capi: rlmdb's own functions (data-file formats). */
#include "rlmdb.h"
#endif

/* Exit codes of every command. */
#define EXIT_MISMATCH	1	/* data or invariant check failed */
#define EXIT_USAGE	2	/* bad command line */
#define EXIT_LMDB	3	/* an LMDB call failed unexpectedly */
#define EXIT_NOT_IMPLEMENTED	4	/* command not implemented by this peer */

/* ---- Deterministic data set (dataset.c) -------------------------------- */

/* The parameters that define a data set. fill writes it, verify checks it,
 * delete removes a deterministic subset of it. See README.md for the exact
 * definition, which the Rust peer reproduces byte for byte. */
struct dataset {
	const char	*db;		/* named DB, or NULL for the main DB */
	uint32_t	count;		/* number of keys (items i = 0..count-1) */
	uint32_t	seed;
	unsigned int	dbflags;	/* MDB_DUPSORT, MDB_INTEGERKEY, ... */
	uint32_t	valsize;	/* value size (max size for DUPSORT) */
	uint32_t	big;		/* if > 0: items with i % 3 == 0 get big values */
	uint32_t	dups;		/* max number of values per key (DUPSORT) */
	uint32_t	deleted_every;	/* 0, or the --every N of a prior delete */
};

/* Longest key the data set produces. */
#define DS_MAX_KEY	24

uint32_t fmix32(uint32_t h);
uint64_t splitmix64(uint64_t *state);

/* Fill in defaults that depend on the flags. Returns 0 or an error message. */
const char *ds_finish(struct dataset *ds);
size_t ds_key(const struct dataset *ds, uint32_t i, unsigned char *buf);
uint32_t ds_ndups(const struct dataset *ds, uint32_t i);
size_t ds_vlen(const struct dataset *ds, uint32_t i, uint32_t d);
void ds_value(const struct dataset *ds, uint32_t i, uint32_t d,
	unsigned char *buf, size_t len);
/* Does item (i, d) survive `delete --every deleted_every`? */
int ds_present(const struct dataset *ds, uint32_t i, uint32_t d);
/* Does `delete --every every` delete the whole key i? */
int ds_delete_key(uint32_t every, uint32_t i);
/* Does `delete --every every` delete dup d of key i individually? */
int ds_delete_dup(const struct dataset *ds, uint32_t every, uint32_t i, uint32_t d);

MDB_cmp_func *ds_key_cmp(unsigned int dbflags);
MDB_cmp_func *ds_dup_cmp(unsigned int dbflags);

/* The expected content of a DB: items sorted by the DB's comparators. */
struct model_item {
	uint32_t	i;
	MDB_val		key;
	uint32_t	nvals;
	MDB_val		*vals;		/* sorted by the dup comparator */
};
struct model {
	struct model_item *items;
	size_t		nitems;		/* keys present */
	size_t		nentries;	/* key/value pairs present */
	uint32_t	*absent;	/* indexes of keys that must be absent */
	size_t		nabsent;
};
int model_build(const struct dataset *ds, struct model *m);
void model_free(struct model *m);

/* ---- Command line (cpeer.c) -------------------------------------------- */

#define MAX_POS	8

struct opts {
	const char	*cmd;
	const char	*pos[MAX_POS];	/* positional arguments after the command */
	int		npos;

	/* environment options, valid for every command */
	int		nosubdir, notls, nosync, nometasync, writemap;
	int		prevsnapshot;	/* --prevsnapshot: MDB_PREVSNAPSHOT (LMDB 1.0's) */
	size_t		mapsize;	/* 0: keep the environment's size */
	unsigned int	maxdbs, maxreaders;
	int		format;		/* --format: 0 (not given), 9 (0.9) or 10 (1.0) */
	unsigned int	pagesize;	/* --pagesize (LMDB 1.0): 0, or a new env's page size */

	/* data set and command options */
	struct dataset	ds;
	uint32_t	per_txn;	/* fill/delete: items per transaction, 0 = all */
	uint32_t	every;		/* delete --every */
	int		append, reserve, compact, all, until_stdin, check;
	int		del;		/* drop --delete */
	int		abort_txn;	/* prepare --abort */
	uint32_t	keys;		/* writer-loop key space */
	uint64_t	max_commits;	/* writer-loop: stop after this many, 0 = no limit */
};

/* Print a message to stderr (prefixed "cpeer: ") and exit with `code`. */
void die(int code, const char *fmt, ...)
	__attribute__((format(printf, 2, 3), noreturn));
/* Exit with EXIT_LMDB if rc != 0, naming the failed call. */
void check_rc(int rc, const char *what);
#define CHECK(call)	check_rc((call), #call)

/* Top-level write transactions: die() aborts the open one. */
MDB_txn *begin_write(MDB_env *env);
void commit_write(MDB_txn *txn);
void abort_write(MDB_txn *txn);

/* Fill o->ds from the positional arguments <db|-> <count> <seed> that start
 * at o->pos[first]. */
void parse_dataset_args(struct opts *o, int first);

/* Open the environment named by o->pos[0] (path) with the global options. */
MDB_env *open_env(const struct opts *o, unsigned int extra_flags);
/* Is the open environment `env` an LMDB 1.0 environment? Never in cpeer,
 * always in cpeer10. In cpeer_capi it is what rlmdb_env_get_format() says. */
int env_is_10(MDB_env *env);
/* The name of the named DB whose record in the main DB has key `key`, as
 * a malloc'd C string. NULL if `key` cannot be a DB name. A name has no
 * NUL byte. In LMDB 1.0 the key is the name with its terminating NUL, in
 * 0.9 without. */
char *subdb_name(int v10, const MDB_val *key);
/* Parse an unsigned number, or die with a usage error. */
uint64_t parse_u64(const char *s, const char *what);
uint32_t parse_u32(const char *s, const char *what);
double parse_seconds(const char *s);
double now_seconds(void);
void sleep_seconds(double s);
/* Hex-encode `len` bytes to `out` (2*len+1 bytes). */
void hex_encode(const void *data, size_t len, char *out);
void print_hex(FILE *f, const void *data, size_t len);
/* The DB name as printed in outputs: "-" for the main DB. */
const char *db_label(const char *db);

/* Commands. Each returns the process exit code. */
int cmd_create(struct opts *o);
int cmd_fill(struct opts *o);
int cmd_verify(struct opts *o);
int cmd_delete(struct opts *o);
int cmd_drop(struct opts *o);
int cmd_dump(struct opts *o);
int cmd_stat(struct opts *o);
int cmd_readers(struct opts *o);
int cmd_reader_check(struct opts *o);
int cmd_hold_reader(struct opts *o);
int cmd_hold_env(struct opts *o);
int cmd_hold_writer(struct opts *o);
int cmd_prepare(struct opts *o);
int cmd_rollback(struct opts *o);
/* Whether the library has the two-phase commit of LMDB 1.0
 * (mdb_txn_prepare, mdb_env_rollback). cpeer10 and cpeer_capi have it.
 * cpeer, which is LMDB 0.9, does not. */
#if MDB_VERSION_MAJOR >= 1 || defined(LMDB_RUST)
#define HAVE_TWO_PHASE_COMMIT 1
#else
#define HAVE_TWO_PHASE_COMMIT 0
#endif
#if defined(LMDB_RUST) && MDB_VERSION_MAJOR < 1
/* cpeer_capi is compiled against LMDB 0.9's lmdb.h, which does not
 * declare them. librlmdb exports the functions of LMDB 1.0, and rlmdb.h
 * declares only rlmdb's own. mdb_size_t is size_t on every supported
 * platform. */
int mdb_txn_prepare(MDB_txn *txn);
int mdb_env_rollback(MDB_env *env, size_t txnid);
#endif
int cmd_writer_loop(struct opts *o);
int cmd_reader_loop(struct opts *o);
int cmd_check_freelist(struct opts *o);
int cmd_nested_test(struct opts *o);
int cmd_copy(struct opts *o);
int cmd_gen(struct opts *o);

/* Put the data set o->ds into DB dbi in the write transaction txn, in index
 * order. This is fill without its options. */
void fill_in_txn(MDB_txn *txn, MDB_dbi dbi, const struct opts *o);

/* Verify the data set `ds` inside an existing transaction. verify and
 * hold-reader --verify share it. Returns 0, or EXIT_MISMATCH after printing
 * the first difference to stderr. */
int verify_in_txn(MDB_txn *txn, const struct dataset *ds, int quiet);

#endif /* CPEER_H */
