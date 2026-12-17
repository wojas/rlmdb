/* capi_misuse.c - programs that misuse the LMDB C API, one case per process.
 *
 *   capi_misuse <case> <dir> [9|10]    run one case in the empty <dir>
 *   capi_misuse list                   print the names of the cases
 *
 * The cases are mistakes a C program can make: NULL handles and
 * arguments, handles used after they ended, a second mdb_env_open of one
 * environment, stale database handles, keys of the wrong size,
 * transactions moved between threads, and comparison functions that call
 * back into the library.
 *
 * The harness, tests/capi_misuse.rs, holds the table of cases. For each
 * case the table has the result with rlmdb, or the reason why the case is
 * not run (its behaviour is undefined, or it shows a known defect). It
 * also has the result with C LMDB 0.9 where C does not crash. The module
 * documentation of the harness says how to run one case by hand.
 *
 * Output, on stdout:
 *
 *   - One line per misused call: "<call>: <result>". The result is a
 *     return code by name (0, EINVAL, MDB_BAD_TXN, ...) or a value.
 *   - Then "done", if the case ran to its end. The end includes a correct
 *     use of the environment after the misuse (followup()), which this
 *     program checks.
 *
 * A setup step or a follow-up that fails prints a message on stderr and
 * exits with status 2. Output is flushed after every line, so a case that
 * crashes keeps what it printed before.
 *
 * The optional format asks for LMDB 0.9 or 1.0 environments, through
 * rlmdb_env_set_format. It exists in the Rust builds only.
 *
 * The program is written for LMDB 0.9's lmdb.h. It is built against
 * librlmdb, and against C LMDB 0.9 for the cases that have a C result in
 * the table.
 */
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
/* pthreads, mkdir, unistd.h; their Windows forms (tests/compat). */
#include "../../../tests/compat/posix_compat.h"
#include "lmdb.h"
#ifdef LMDB_RUST
#include "rlmdb.h"
#endif

static const char *dir;
static unsigned format;

/* ------------------------------------------------------------------ */
/* Output and setup                                                    */
/* ------------------------------------------------------------------ */

static void say(const char *fmt, ...)
{
	va_list ap;
	va_start(ap, fmt);
	vprintf(fmt, ap);
	va_end(ap);
	putchar('\n');
	fflush(stdout);
}

/* The name of return code rc: the codes the cases can see. */
static const char *rc_name(int rc)
{
	static char buf[32];
	/* A path whose directory does not exist gives ENOENT. On Windows it
	 * gives the system's code instead, as with C LMDB. */
	if (rc == COMPAT_ENOENT_DIR)
		return "ENOENT";
	switch (rc) {
	case 0: return "0";
	case EINVAL: return "EINVAL";
	case EBUSY: return "EBUSY";
	case EACCES: return "EACCES";
	case EPERM: return "EPERM";
	case EDEADLK: return "EDEADLK";
	case ENOMEM: return "ENOMEM";
	case MDB_NOTFOUND: return "MDB_NOTFOUND";
	case MDB_BAD_TXN: return "MDB_BAD_TXN";
	case MDB_BAD_DBI: return "MDB_BAD_DBI";
	case MDB_BAD_VALSIZE: return "MDB_BAD_VALSIZE";
	case MDB_BAD_RSLOT: return "MDB_BAD_RSLOT";
	case MDB_MAP_FULL: return "MDB_MAP_FULL";
	case MDB_INCOMPATIBLE: return "MDB_INCOMPATIBLE";
	}
	snprintf(buf, sizeof buf, "%d", rc);
	return buf;
}

/* Prints "<what>: <rc>" and returns rc. */
static int rc_line(const char *what, int rc)
{
	say("%s: %s", what, rc_name(rc));
	return rc;
}

/* A setup or follow-up step that must succeed. */
#define MUST(expr) do { int rc_ = (expr); if (rc_) { \
	fprintf(stderr, "%s:%d: %s failed: %s\n", __FILE__, __LINE__, #expr, mdb_strerror(rc_)); \
	exit(2); } } while (0)

/* A condition a setup or follow-up step checks. */
#define ENSURE(cond) do { if (!(cond)) { \
	fprintf(stderr, "%s:%d: %s does not hold\n", __FILE__, __LINE__, #cond); \
	exit(2); } } while (0)

/* The handle of the main database (mdb.c's MAIN_DBI). */
#define MAIN_DBI 1
#define NKEYS 200
#define VALSZ 100
#define MAPSIZE (8 * 1024 * 1024)

static MDB_val val(const void *p, size_t n)
{
	MDB_val v;
	v.mv_data = (void *)p;
	v.mv_size = n;
	return v;
}

static void key_of(char *buf, int i) { snprintf(buf, 16, "k%03d", i); }

/* The value of key i in generation gen: VALSZ bytes. */
static void value_of(char *buf, int i, int gen)
{
	memset(buf, 'a' + gen % 26, VALSZ);
	memcpy(buf, "v", 1);
	buf[1] = (char)('0' + i / 100);
	buf[2] = (char)('0' + i / 10 % 10);
	buf[3] = (char)('0' + i % 10);
}

static int is_value(const MDB_val *d, int i, int gen)
{
	char v[VALSZ];
	value_of(v, i, gen);
	return d->mv_size == VALSZ && memcmp(d->mv_data, v, VALSZ) == 0;
}

/* A handle for dir (or path) with the format asked for, not opened. */
static MDB_env *create_env(int maxdbs)
{
	MDB_env *env = NULL;
	MUST(mdb_env_create(&env));
	MUST(mdb_env_set_mapsize(env, MAPSIZE));
	if (maxdbs)
		MUST(mdb_env_set_maxdbs(env, maxdbs));
#ifdef LMDB_RUST
	if (format)
		MUST(rlmdb_env_set_format(env, format));
#endif
	return env;
}

/* Opens dir, and opens the main database once. C sets the order of the
 * main database only in mdb_dbi_open. rlmdb does not need the call. */
static MDB_env *open_env(unsigned flags, int maxdbs)
{
	MDB_env *env = create_env(maxdbs);
	MDB_txn *txn;
	MDB_dbi dbi;
	MUST(mdb_env_open(env, dir, flags, 0664));
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_dbi_open(txn, NULL, 0, &dbi));
	mdb_txn_abort(txn);
	return env;
}

/* Writes the NKEYS keys of generation gen into the main database. */
static void write_gen(MDB_env *env, int gen)
{
	MDB_txn *txn;
	char k[16], v[VALSZ];
	int i;
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	for (i = 0; i < NKEYS; i++) {
		MDB_val kv, dv;
		key_of(k, i);
		value_of(v, i, gen);
		kv = val(k, strlen(k));
		dv = val(v, VALSZ);
		MUST(mdb_put(txn, MAIN_DBI, &kv, &dv, 0));
	}
	MUST(mdb_txn_commit(txn));
}

/* An environment in dir holding generation 0. */
static MDB_env *setup(unsigned flags)
{
	MDB_env *env = open_env(flags, 0);
	write_gen(env, 0);
	return env;
}

/* Key i must hold generation gen's value in a new read transaction. */
static void check_key(MDB_env *env, int i, int gen)
{
	MDB_txn *txn;
	MDB_val k, d;
	char kb[16];
	key_of(kb, i);
	k = val(kb, strlen(kb));
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_get(txn, MAIN_DBI, &k, &d));
	ENSURE(is_value(&d, i, gen));
	mdb_txn_abort(txn);
}

/* Checks that the environment still works after the misuse. Reads
 * generation gen, writes another generation, reads that, and closes. */
static void followup(MDB_env *env, int gen)
{
	check_key(env, 7, gen);
	write_gen(env, 50);
	check_key(env, 7, 50);
	mdb_env_close(env);
}

/* ------------------------------------------------------------------ */
/* NULL handles and arguments                                          */
/* ------------------------------------------------------------------ */

/* Environment functions with a NULL handle. */
static void null_env(void)
{
	MDB_stat st;
	MDB_envinfo info;
	const char *path;
	unsigned flags;
	rc_line("mdb_env_create(NULL)", mdb_env_create(NULL));
	rc_line("mdb_env_open(NULL)", mdb_env_open(NULL, dir, 0, 0664));
	rc_line("mdb_env_stat(NULL)", mdb_env_stat(NULL, &st));
	rc_line("mdb_env_info(NULL)", mdb_env_info(NULL, &info));
	rc_line("mdb_env_sync(NULL)", mdb_env_sync(NULL, 1));
	rc_line("mdb_env_copy(NULL)", mdb_env_copy(NULL, dir));
	rc_line("mdb_env_get_path(NULL)", mdb_env_get_path(NULL, &path));
	rc_line("mdb_env_get_flags(NULL)", mdb_env_get_flags(NULL, &flags));
	rc_line("mdb_env_set_mapsize(NULL)", mdb_env_set_mapsize(NULL, MAPSIZE));
	mdb_env_close(NULL);
	say("mdb_env_close(NULL): returned");
}

/* Functions of an environment that was created but not opened. */
static void env_not_open(void)
{
	MDB_env *env = create_env(0);
	MDB_stat st;
	MDB_envinfo info;
	MDB_txn *txn = NULL;
	rc_line("mdb_env_stat", mdb_env_stat(env, &st));
	rc_line("mdb_env_info", mdb_env_info(env, &info));
	rc_line("mdb_txn_begin", mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	rc_line("mdb_env_sync", mdb_env_sync(env, 1));
	rc_line("mdb_env_copy", mdb_env_copy(env, dir));
	mdb_env_close(env);
	followup(setup(0), 0);
}

/* Transaction functions with a NULL transaction: C checks these too. */
static void null_txn(void)
{
	rc_line("mdb_txn_commit(NULL)", mdb_txn_commit(NULL));
	rc_line("mdb_txn_renew(NULL)", mdb_txn_renew(NULL));
	say("mdb_txn_id(NULL): %zu", (size_t)mdb_txn_id(NULL));
	say("mdb_txn_env(NULL): %s", mdb_txn_env(NULL) ? "a handle" : "NULL");
	mdb_txn_reset(NULL);
	say("mdb_txn_reset(NULL): returned");
	mdb_txn_abort(NULL);
	say("mdb_txn_abort(NULL): returned");
}

/* Functions with a NULL transaction or output where C dereferences it. */
static void null_txn_args(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn = NULL;
	MDB_dbi dbi;
	MDB_stat st;
	MDB_val k = val("k001", 4), d = val("x", 1);
	unsigned flags;
	rc_line("mdb_txn_begin(NULL env)", mdb_txn_begin(NULL, NULL, MDB_RDONLY, &txn));
	rc_line("mdb_txn_begin(NULL out)", mdb_txn_begin(env, NULL, MDB_RDONLY, NULL));
	rc_line("mdb_dbi_open(NULL txn)", mdb_dbi_open(NULL, NULL, 0, &dbi));
	rc_line("mdb_get(NULL txn)", mdb_get(NULL, MAIN_DBI, &k, &d));
	rc_line("mdb_put(NULL txn)", mdb_put(NULL, MAIN_DBI, &k, &d, 0));
	rc_line("mdb_del(NULL txn)", mdb_del(NULL, MAIN_DBI, &k, NULL));
	rc_line("mdb_stat(NULL txn)", mdb_stat(NULL, MAIN_DBI, &st));
	rc_line("mdb_dbi_flags(NULL txn)", mdb_dbi_flags(NULL, MAIN_DBI, &flags));
	rc_line("mdb_drop(NULL txn)", mdb_drop(NULL, MAIN_DBI, 0));
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	rc_line("mdb_dbi_open(NULL out)", mdb_dbi_open(txn, NULL, 0, NULL));
	rc_line("mdb_stat(NULL out)", mdb_stat(txn, MAIN_DBI, NULL));
	rc_line("mdb_dbi_flags(NULL out)", mdb_dbi_flags(txn, MAIN_DBI, NULL));
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* NULL keys and data, which C checks too. */
static void null_vals(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_val k = val("k001", 4), d = val("x", 1);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	rc_line("mdb_get(NULL key)", mdb_get(txn, MAIN_DBI, NULL, &d));
	rc_line("mdb_get(NULL data)", mdb_get(txn, MAIN_DBI, &k, NULL));
	rc_line("mdb_put(NULL key)", mdb_put(txn, MAIN_DBI, NULL, &d, 0));
	rc_line("mdb_put(NULL data)", mdb_put(txn, MAIN_DBI, &k, NULL, 0));
	rc_line("mdb_del(NULL key)", mdb_del(txn, MAIN_DBI, NULL, NULL));
	MUST(mdb_txn_commit(txn));
	followup(env, 0);
}

/* MDB_vals with a NULL mv_data and a size of 4, where C reads at NULL. */
static void null_val_data(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_val nk = val(NULL, 4), k = val("k001", 4), d = val("x", 1), nd = val(NULL, 4);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	rc_line("mdb_get(key {NULL, 4})", mdb_get(txn, MAIN_DBI, &nk, &d));
	rc_line("mdb_put(key {NULL, 4})", mdb_put(txn, MAIN_DBI, &nk, &d, 0));
	rc_line("mdb_put(data {NULL, 4})", mdb_put(txn, MAIN_DBI, &k, &nd, 0));
	rc_line("mdb_del(key {NULL, 4})", mdb_del(txn, MAIN_DBI, &nk, NULL));
	MUST(mdb_txn_commit(txn));
	followup(env, 0);
}

/* Cursor functions with NULL arguments that C checks too. */
static void null_cursor_args(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur;
	MDB_val k = val("k001", 4), d = val("x", 1);
	size_t n;
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	rc_line("mdb_cursor_open(NULL out)", mdb_cursor_open(txn, MAIN_DBI, NULL));
	rc_line("mdb_cursor_get(NULL)", mdb_cursor_get(NULL, &k, &d, MDB_FIRST));
	rc_line("mdb_cursor_put(NULL)", mdb_cursor_put(NULL, &k, &d, 0));
	rc_line("mdb_cursor_count(NULL)", mdb_cursor_count(NULL, &n));
	rc_line("mdb_cursor_renew(NULL cursor)", mdb_cursor_renew(txn, NULL));
	say("mdb_cursor_txn(NULL): %s", mdb_cursor_txn(NULL) ? "a handle" : "NULL");
	mdb_cursor_close(NULL);
	say("mdb_cursor_close(NULL): returned");
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	rc_line("mdb_cursor_put(NULL key)", mdb_cursor_put(cur, NULL, &d, 0));
	mdb_cursor_close(cur);
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* Cursor functions with NULL arguments that C dereferences. */
static void null_cursor_handles(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur = NULL;
	MDB_val k = val("k001", 4);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	rc_line("mdb_cursor_open(NULL txn)", mdb_cursor_open(NULL, MAIN_DBI, &cur));
	rc_line("mdb_cursor_del(NULL)", mdb_cursor_del(NULL, 0));
	say("mdb_cursor_dbi(NULL): %u", (unsigned)mdb_cursor_dbi(NULL));
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	rc_line("mdb_cursor_put(NULL data)", mdb_cursor_put(cur, &k, NULL, 0));
	rc_line("mdb_cursor_count(NULL out)", mdb_cursor_count(cur, NULL));
	mdb_cursor_close(cur);
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* ------------------------------------------------------------------ */
/* Read cursors after their transaction                                */
/* ------------------------------------------------------------------ */

/* A read cursor after its transaction ended (aborted, or committed). */
static void read_cursor_after_end(int commit)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur;
	MDB_val k, d;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	MUST(mdb_cursor_get(cur, &k, &d, MDB_FIRST));
	if (commit)
		MUST(mdb_txn_commit(txn));
	else
		mdb_txn_abort(txn);
	rc_line("mdb_cursor_get(MDB_FIRST)", mdb_cursor_get(cur, &k, &d, MDB_FIRST));
	rc_line("mdb_cursor_get(MDB_NEXT)", mdb_cursor_get(cur, &k, &d, MDB_NEXT));
	say("mdb_cursor_txn: %s", mdb_cursor_txn(cur) ? "a handle" : "NULL");
	mdb_cursor_close(cur);
	say("mdb_cursor_close: returned");
	followup(env, 0);
}
static void read_cursor_after_abort(void) { read_cursor_after_end(0); }
static void read_cursor_after_commit(void) { read_cursor_after_end(1); }

/* A read cursor of a reset transaction. Then the same cursor after
 * mdb_txn_renew, without mdb_cursor_renew. */
static void read_cursor_after_reset(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur;
	MDB_val k = val("k100", 4), d;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	MUST(mdb_cursor_get(cur, &k, &d, MDB_SET));
	mdb_txn_reset(txn);
	rc_line("reset: mdb_cursor_get(MDB_GET_CURRENT)", mdb_cursor_get(cur, &k, &d, MDB_GET_CURRENT));
	MUST(mdb_txn_renew(txn));
	rc_line("renewed: mdb_cursor_get(MDB_GET_CURRENT)", mdb_cursor_get(cur, &k, &d, MDB_GET_CURRENT));
	if (!rc_line("renewed: mdb_cursor_get(MDB_NEXT)", mdb_cursor_get(cur, &k, &d, MDB_NEXT)))
		say("renewed: key %.*s", (int)k.mv_size, (char *)k.mv_data);
	mdb_cursor_close(cur);
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* ------------------------------------------------------------------ */
/* Opening environments                                                */
/* ------------------------------------------------------------------ */

/* A second handle opens the environment the first has open. */
static void env_open_twice(unsigned flags)
{
	MDB_env *env = setup(flags), *env2 = create_env(0);
	MDB_txn *txn;
	MDB_val k = val("k003", 4), d;
	if (!rc_line("second mdb_env_open", mdb_env_open(env2, dir, flags, 0664))) {
		MDB_dbi dbi;
		MUST(mdb_txn_begin(env2, NULL, MDB_RDONLY, &txn));
		MUST(mdb_dbi_open(txn, NULL, 0, &dbi));
		rc_line("second handle: mdb_get", mdb_get(txn, dbi, &k, &d));
		mdb_txn_abort(txn);
	}
	mdb_env_close(env2);
	followup(env, 0);
}
static void env_open_twice_same_path(void) { env_open_twice(0); }
static void env_open_twice_nolock(void) { env_open_twice(MDB_NOLOCK); }

/* mdb_env_open on a handle that is open. */
static void env_open_on_open_handle(void)
{
	MDB_env *env = setup(0);
	rc_line("mdb_env_open again", mdb_env_open(env, dir, 0, 0664));
	followup(env, 0);
}

/* mdb_env_open after a failed mdb_env_open on the same handle. */
static void env_open_after_failed_open(void)
{
	MDB_env *env = create_env(0);
	char missing[4096];
	snprintf(missing, sizeof missing, "%s/missing", dir);
	rc_line("mdb_env_open(missing directory)", mdb_env_open(env, missing, 0, 0664));
	if (!rc_line("mdb_env_open(dir)", mdb_env_open(env, dir, 0, 0664))) {
		write_gen(env, 0);
		followup(env, 0);
	} else {
		mdb_env_close(env);
	}
}

/* mdb_env_set_mapsize while a transaction is active. */
static void set_mapsize_with_txn(unsigned txn_flags)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_val k = val("k005", 4), d;
	MUST(mdb_txn_begin(env, NULL, txn_flags, &txn));
	MUST(mdb_get(txn, MAIN_DBI, &k, &d));
	rc_line("mdb_env_set_mapsize", mdb_env_set_mapsize(env, 2 * MAPSIZE));
	say("value still read: %d", is_value(&d, 5, 0));
	mdb_txn_abort(txn);
	followup(env, 0);
}
static void set_mapsize_with_write_txn(void) { set_mapsize_with_txn(0); }
static void set_mapsize_with_read_txn(void) { set_mapsize_with_txn(MDB_RDONLY); }

/* ------------------------------------------------------------------ */
/* Database handles                                                    */
/* ------------------------------------------------------------------ */

/* Makes the named databases "named1" and "named2", each with one value
 * under "key". Then reopens the environment and opens "named1". Its
 * handle is returned in *dbi1. */
static MDB_env *named_setup(MDB_dbi *dbi1)
{
	MDB_env *env = open_env(0, 8);
	MDB_txn *txn;
	MDB_dbi a, b;
	MDB_val k = val("key", 3), v1 = val("named1-val", 10), v2 = val("named2-val", 10);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	MUST(mdb_dbi_open(txn, "named1", MDB_CREATE, &a));
	MUST(mdb_dbi_open(txn, "named2", MDB_CREATE, &b));
	MUST(mdb_put(txn, a, &k, &v1, 0));
	MUST(mdb_put(txn, b, &k, &v2, 0));
	MUST(mdb_txn_commit(txn));
	write_gen(env, 0);
	mdb_env_close(env);
	env = open_env(0, 8);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	MUST(mdb_dbi_open(txn, "named1", 0, dbi1));
	MUST(mdb_txn_commit(txn));
	return env;
}

/* Prints the result of mdb_get(txn, dbi, "key") and the value found. */
static void get_named(const char *what, MDB_txn *txn, MDB_dbi dbi)
{
	MDB_val k = val("key", 3), d;
	char line[128];
	int rc = mdb_get(txn, dbi, &k, &d);
	if (rc)
		snprintf(line, sizeof line, "%s: %s", what, rc_name(rc));
	else
		snprintf(line, sizeof line, "%s: 0 %.*s", what, (int)(d.mv_size < 20 ? d.mv_size : 20),
			 (char *)d.mv_data);
	say("%s", line);
}

/* A handle closed with mdb_dbi_close, used in a new transaction. */
static void dbi_closed_then_new_txn(void)
{
	MDB_dbi dbi;
	MDB_env *env = named_setup(&dbi);
	MDB_txn *txn;
	mdb_dbi_close(env, dbi);
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	get_named("mdb_get(closed handle)", txn, dbi);
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* A handle closed while a transaction that used it is active. */
static void dbi_closed_under_txn(void)
{
	MDB_dbi dbi;
	MDB_env *env = named_setup(&dbi);
	MDB_txn *txn;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	get_named("mdb_get before the close", txn, dbi);
	mdb_dbi_close(env, dbi);
	get_named("mdb_get after the close", txn, dbi);
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* The number of a closed handle is given to another database. Then an
 * old transaction and a new one use that number. */
static void dbi_number_reused(void)
{
	MDB_dbi dbi, dbi2;
	MDB_env *env = named_setup(&dbi);
	MDB_txn *txn, *t2;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	get_named("old txn: mdb_get before the close", txn, dbi);
	mdb_dbi_close(env, dbi);
	/* A write transaction: C allows one read transaction per thread. */
	MUST(mdb_txn_begin(env, NULL, 0, &t2));
	MUST(mdb_dbi_open(t2, "named2", 0, &dbi2));
	say("named2 has the old number: %d", dbi2 == dbi);
	MUST(mdb_txn_commit(t2));
	get_named("old txn: mdb_get(old number)", txn, dbi);
	mdb_txn_abort(txn);
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &t2));
	get_named("new txn: mdb_get(old number)", t2, dbi);
	mdb_txn_abort(t2);
	followup(env, 0);
}

/* The first handle of "named2" is opened in a transaction that then ends
 * in one of four ways. The handle is used in a read transaction after
 * that.
 *
 * lmdb.h says that the handle is private to the transaction until it
 * commits, and that an abort closes it. C also closes it at mdb_txn_reset.
 * rlmdb keeps it open in all four ways.
 *
 * The environment is opened again before each way. "named2" then has no
 * handle yet, so each way opens the first one. */
static void dbi_first_open_txn_ends(void)
{
	static const char *ways[] = {
		"read txn reset and renewed",
		"read txn aborted",
		"write txn aborted",
		"read txn committed",
	};
	MDB_dbi dbi;
	MDB_env *env = named_setup(&dbi);
	unsigned i;
	for (i = 0; i < sizeof ways / sizeof ways[0]; i++) {
		MDB_txn *txn;
		char what[64];
		mdb_env_close(env);
		env = open_env(0, 8);
		MUST(mdb_txn_begin(env, NULL, i == 2 ? 0 : MDB_RDONLY, &txn));
		MUST(mdb_dbi_open(txn, "named2", 0, &dbi));
		if (i == 0) {
			mdb_txn_reset(txn);
			MUST(mdb_txn_renew(txn));
		} else {
			if (i == 3)
				MUST(mdb_txn_commit(txn));
			else
				mdb_txn_abort(txn);
			MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
		}
		snprintf(what, sizeof what, "%s: mdb_get", ways[i]);
		get_named(what, txn, dbi);
		mdb_txn_abort(txn);
	}
	followup(env, 0);
}

/* ------------------------------------------------------------------ */
/* Keys and items of the wrong size                                    */
/* ------------------------------------------------------------------ */

/* Puts a key and gets it again.
 *
 * Integer keys of an odd size make the comparison read one byte outside
 * each key. That is the byte before the key on a little-endian host and
 * the byte after it on a big-endian host. rlmdb takes that byte as zero
 * for the caller's key and reads it from the page for a stored key.
 *
 * So the key is found again only if the byte next to the stored key is
 * zero:
 *
 *   - Before the key is the high byte of the key size, which is zero.
 *   - After the key comes the first byte of the data in LMDB 0.9, and a
 *     zero padding byte in LMDB 1.0. The data starts with a zero byte, so
 *     that this byte is zero in both formats. */
static void put_get(MDB_txn *txn, MDB_dbi dbi, const char *what, const void *kp, size_t ks)
{
	char line[128];
	MDB_val k = val(kp, ks), d = val("\0data", 5), out;
	snprintf(line, sizeof line, "mdb_put(%s)", what);
	rc_line(line, mdb_put(txn, dbi, &k, &d, 0));
	k = val(kp, ks);
	snprintf(line, sizeof line, "mdb_get(%s)", what);
	rc_line(line, mdb_get(txn, dbi, &k, &out));
}

/* MDB_INTEGERKEY keys of 3 and 5 bytes, one at an odd address, and an
 * MDB_INTEGERDUP item of 3 bytes. Each key is in a malloc buffer of its
 * exact size, so that a sanitizer sees a read past it. */
static void intkey_bad_size(void)
{
	MDB_env *env = open_env(0, 4);
	MDB_txn *txn;
	MDB_dbi ik, idup;
	unsigned i, n;
	unsigned char *k3 = malloc(3), *k5 = malloc(5), *odd = malloc(5);
	MDB_val k = val("key", 3), d;
	ENSURE(k3 && k5 && odd);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	MUST(mdb_dbi_open(txn, "ik", MDB_CREATE | MDB_INTEGERKEY, &ik));
	for (i = 0; i < 100; i++) {
		unsigned key = i * 1000;
		MDB_val kv = val(&key, sizeof key), dv = val("data", 4);
		MUST(mdb_put(txn, ik, &kv, &dv, 0));
	}
	MUST(mdb_txn_commit(txn));
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	memcpy(k3, "\x01\x02\x03", 3);
	memcpy(k5, "\x01\x02\x03\x04\x05", 5);
	n = 4321;
	memcpy(odd + 1, &n, 4);
	put_get(txn, ik, "3-byte key", k3, 3);
	put_get(txn, ik, "5-byte key", k5, 5);
	put_get(txn, ik, "4-byte key at an odd address", odd + 1, 4);
	MUST(mdb_dbi_open(txn, "idup", MDB_CREATE | MDB_DUPSORT | MDB_DUPFIXED | MDB_INTEGERDUP, &idup));
	n = 7;
	d = val(&n, 4);
	rc_line("mdb_put(4-byte item)", mdb_put(txn, idup, &k, &d, 0));
	n = 9;
	rc_line("mdb_put(another 4-byte item)", mdb_put(txn, idup, &k, &d, 0));
	d = val(k3, 3);
	rc_line("mdb_put(3-byte item)", mdb_put(txn, idup, &k, &d, 0));
	rc_line("mdb_txn_commit", mdb_txn_commit(txn));
	free(k3);
	free(k5);
	free(odd);
	mdb_env_close(env);
}

/* ------------------------------------------------------------------ */
/* Threads                                                             */
/* ------------------------------------------------------------------ */

#define NTHREADS 4
static MDB_env *g_env;
static MDB_txn *g_txn;

static void *begin_read(void *arg)
{
	(void)arg;
	MUST(mdb_txn_begin(g_env, NULL, MDB_RDONLY, &g_txn));
	return NULL;
}

static void *get_one(void *arg)
{
	MDB_val k = val("k003", 4), d;
	(void)arg;
	if (!rc_line("thread B: mdb_get", mdb_get(g_txn, MAIN_DBI, &k, &d)))
		say("thread B: value ok: %d", is_value(&d, 3, 0));
	return NULL;
}

static void *abort_txn(void *arg)
{
	(void)arg;
	mdb_txn_abort(g_txn);
	say("thread C: mdb_txn_abort: returned");
	return NULL;
}

static void run_thread(void *(*fn)(void *), void *arg)
{
	pthread_t th;
	ENSURE(pthread_create(&th, NULL, fn, arg) == 0);
	ENSURE(pthread_join(th, NULL) == 0);
}

/* A read transaction is begun on thread A, used on thread B and aborted
 * on thread C, one after the other. */
static void read_txn_across_threads(void)
{
	g_env = setup(0);
	run_thread(begin_read, NULL);
	run_thread(get_one, NULL);
	run_thread(abort_txn, NULL);
	followup(g_env, 0);
}

static void *put_all(void *arg)
{
	char kb[16], v[VALSZ];
	int i, errors = 0;
	(void)arg;
	for (i = 0; i < NKEYS; i++) {
		MDB_val k, d;
		key_of(kb, i);
		value_of(v, i, 1);
		k = val(kb, strlen(kb));
		d = val(v, VALSZ);
		if (mdb_put(g_txn, MAIN_DBI, &k, &d, 0))
			errors++;
	}
	say("thread 2: %d put errors", errors);
	return NULL;
}

/* A write transaction is begun and committed on the main thread. In
 * between, another thread writes in it while the main thread waits. */
static void write_txn_used_on_other_thread(void)
{
	MDB_txn *txn;
	int i, good = 0;
	g_env = setup(0);
	MUST(mdb_txn_begin(g_env, NULL, 0, &g_txn));
	run_thread(put_all, NULL);
	rc_line("main: mdb_txn_commit", mdb_txn_commit(g_txn));
	MUST(mdb_txn_begin(g_env, NULL, MDB_RDONLY, &txn));
	for (i = 0; i < NKEYS; i++) {
		char kb[16];
		MDB_val k, d;
		key_of(kb, i);
		k = val(kb, strlen(kb));
		if (!mdb_get(txn, MAIN_DBI, &k, &d) && is_value(&d, i, 1))
			good++;
	}
	say("main: %d of %d values are thread 2's", good, NKEYS);
	mdb_txn_abort(txn);
	followup(g_env, 1);
}

struct counts { int id; int errors; int wrong; };

static void *open_and_read(void *arg)
{
	struct counts *c = arg;
	char name[16], want[32];
	int n;
	snprintf(name, sizeof name, "db%d", c->id);
	snprintf(want, sizeof want, "value-of-db%d", c->id);
	for (n = 0; n < 300; n++) {
		MDB_txn *txn;
		MDB_dbi dbi;
		MDB_val k = val("key", 3), d;
		if (mdb_txn_begin(g_env, NULL, MDB_RDONLY, &txn)) {
			c->errors++;
			continue;
		}
		if (mdb_dbi_open(txn, name, 0, &dbi) || mdb_get(txn, dbi, &k, &d))
			c->errors++;
		else if (d.mv_size != strlen(want) || memcmp(d.mv_data, want, d.mv_size))
			c->wrong++;
		mdb_txn_abort(txn);
	}
	return NULL;
}

/* Threads open named databases at the same time, each in its own read
 * transaction. lmdb.h forbids it. In C, handles get freed twice. */
static void dbi_open_concurrent(void)
{
	MDB_txn *txn;
	pthread_t th[NTHREADS];
	struct counts c[NTHREADS];
	int i, errors = 0, wrong = 0;
	g_env = open_env(0, 16);
	MUST(mdb_txn_begin(g_env, NULL, 0, &txn));
	for (i = 0; i < NTHREADS; i++) {
		char name[16], v[32];
		MDB_dbi dbi;
		MDB_val k = val("key", 3), d;
		snprintf(name, sizeof name, "db%d", i);
		snprintf(v, sizeof v, "value-of-db%d", i);
		d = val(v, strlen(v));
		MUST(mdb_dbi_open(txn, name, MDB_CREATE, &dbi));
		MUST(mdb_put(txn, dbi, &k, &d, 0));
	}
	MUST(mdb_txn_commit(txn));
	write_gen(g_env, 0);
	mdb_env_close(g_env);
	g_env = open_env(0, 16);
	for (i = 0; i < NTHREADS; i++) {
		c[i].id = i;
		c[i].errors = c[i].wrong = 0;
		ENSURE(pthread_create(&th[i], NULL, open_and_read, &c[i]) == 0);
	}
	for (i = 0; i < NTHREADS; i++) {
		ENSURE(pthread_join(th[i], NULL) == 0);
		errors += c[i].errors;
		wrong += c[i].wrong;
	}
	say("errors %d, wrong values %d", errors, wrong);
	followup(g_env, 0);
}

/* Write transactions on the wrong thread.
 *
 * rlmdb looks at the thread only when a top-level write transaction
 * begins and when it ends. On some systems the writer lock belongs to the
 * thread that took it: a robust pthread mutex on Linux and FreeBSD, a
 * mutex on Windows. There only that thread can commit or abort the
 * transaction. */

static MDB_txn *g_child;

static void *commit_txn(void *arg)
{
	(void)arg;
	rc_line("thread 2: mdb_txn_commit", mdb_txn_commit(g_txn));
	return NULL;
}

static void *abort_write_txn(void *arg)
{
	(void)arg;
	mdb_txn_abort(g_txn);
	say("thread 2: mdb_txn_abort: returned");
	return NULL;
}

/* Whether the key "extra" is in env (1) or not (0). */
static int has_extra(MDB_env *env)
{
	MDB_txn *txn;
	MDB_val k = val("extra", 5), d;
	int rc;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	rc = mdb_get(txn, MAIN_DBI, &k, &d);
	ENSURE(rc == 0 || rc == MDB_NOTFOUND);
	mdb_txn_abort(txn);
	return rc == 0;
}

/* Thread 1 of write_txn_commit_other_thread. It begins a write
 * transaction, has thread 2 commit it, and then tries to begin another
 * one. */
static void *begin_commit_elsewhere(void *arg)
{
	MDB_val k = val("extra", 5), d = val("x", 1);
	MDB_txn *txn;
	(void)arg;
	MUST(mdb_txn_begin(g_env, NULL, 0, &g_txn));
	MUST(mdb_put(g_txn, MAIN_DBI, &k, &d, 0));
	run_thread(commit_txn, NULL);
	if (!rc_line("thread 1: mdb_txn_begin", mdb_txn_begin(g_env, NULL, 0, &txn)))
		mdb_txn_abort(txn);
	return NULL;
}

/* A write transaction is committed on another thread than its own.
 *
 * Where the writer lock belongs to the thread that began the transaction:
 *
 *   - The commit fails and commits nothing. It still ends the
 *     transaction, because C frees the handle of a failed commit.
 *   - The lock stays held by thread 1. The next write transaction of
 *     thread 1 is refused.
 *   - When thread 1 exits, the next writer takes the lock over. That is
 *     the follow-up, which writes on the main thread. */
static void write_txn_commit_other_thread(unsigned flags)
{
	g_env = setup(flags);
	run_thread(begin_commit_elsewhere, NULL);
	say("extra committed: %d", has_extra(g_env));
	followup(g_env, 0);
}
static void write_txn_commit_on_other_thread(void) { write_txn_commit_other_thread(0); }
static void write_txn_commit_on_other_thread_nolock(void) { write_txn_commit_other_thread(MDB_NOLOCK); }

/* A write transaction aborted on another thread than its own. */
static void write_txn_abort_other_thread(unsigned flags)
{
	MDB_val k = val("extra", 5), d = val("x", 1);
	g_env = setup(flags);
	MUST(mdb_txn_begin(g_env, NULL, 0, &g_txn));
	MUST(mdb_put(g_txn, MAIN_DBI, &k, &d, 0));
	run_thread(abort_write_txn, NULL);
	say("extra committed: %d", has_extra(g_env));
	followup(g_env, 0);
}
static void write_txn_abort_on_other_thread(void) { write_txn_abort_other_thread(0); }
static void write_txn_abort_on_other_thread_nolock(void) { write_txn_abort_other_thread(MDB_NOLOCK); }

static void *commit_child(void *arg)
{
	(void)arg;
	rc_line("thread 2: mdb_txn_commit(child)", mdb_txn_commit(g_child));
	return NULL;
}

static void *abort_child(void *arg)
{
	(void)arg;
	mdb_txn_abort(g_child);
	say("thread 2: mdb_txn_abort(child): returned");
	return NULL;
}

/* Nested transactions are ended on another thread than their parent's.
 * That works, because they hold no lock of their own. The first child
 * commits a put, which is kept. The second child deletes "extra" and
 * aborts, which undoes the delete. */
static void nested_txn_ended_on_other_thread(void)
{
	MDB_val k = val("extra", 5), d = val("x", 1);
	g_env = setup(0);
	MUST(mdb_txn_begin(g_env, NULL, 0, &g_txn));
	MUST(mdb_txn_begin(g_env, g_txn, 0, &g_child));
	MUST(mdb_put(g_child, MAIN_DBI, &k, &d, 0));
	run_thread(commit_child, NULL);
	MUST(mdb_txn_begin(g_env, g_txn, 0, &g_child));
	MUST(mdb_del(g_child, MAIN_DBI, &k, NULL));
	run_thread(abort_child, NULL);
	rc_line("main: mdb_txn_commit", mdb_txn_commit(g_txn));
	say("extra committed: %d", has_extra(g_env));
	followup(g_env, 0);
}

/* A thread that has a write transaction open begins a second one. A
 * read-only transaction is fine there. With MDB_NOLOCK, C hands out the
 * open transaction a second time. */
static void write_txn_twice(unsigned flags)
{
	MDB_env *env = setup(flags);
	MDB_txn *t1, *t2 = NULL, *r;
	MUST(mdb_txn_begin(env, NULL, 0, &t1));
	if (!rc_line("second mdb_txn_begin", mdb_txn_begin(env, NULL, 0, &t2)))
		say("second handle is the first: %d", t2 == t1);
	if (!rc_line("mdb_txn_begin(MDB_RDONLY)", mdb_txn_begin(env, NULL, MDB_RDONLY, &r)))
		mdb_txn_abort(r);
	mdb_txn_abort(t1);
	followup(env, 0);
}
static void write_txn_twice_on_one_thread(void) { write_txn_twice(0); }
static void write_txn_twice_on_one_thread_nolock(void) { write_txn_twice(MDB_NOLOCK); }

/* ------------------------------------------------------------------ */
/* Comparison functions that call back into the library               */
/* ------------------------------------------------------------------ */

/* What the comparison function does once, on its next call. */
static enum {
	CMP_NOTHING, CMP_GET, CMP_ABORT, CMP_CURSOR_CLOSE, CMP_RESET_RENEW,
	CMP_STAT, CMP_CHILD, CMP_MDB_CMP, CMP_BEGIN_READ, CMP_BEGIN_WRITE,
	CMP_CURSOR_RENEW
} cmp_action;
static MDB_cursor *g_cur;

static int plain_order(const MDB_val *a, const MDB_val *b)
{
	size_t n = a->mv_size < b->mv_size ? a->mv_size : b->mv_size;
	int r = n ? memcmp(a->mv_data, b->mv_data, n) : 0;
	return r ? r : (a->mv_size > b->mv_size) - (a->mv_size < b->mv_size);
}

static int reentering_cmp(const MDB_val *a, const MDB_val *b)
{
	int action = cmp_action;
	cmp_action = CMP_NOTHING;
	switch (action) {
	case CMP_GET: {
		MDB_val k = val("k001", 4), d;
		rc_line("cmp: mdb_get", mdb_get(g_txn, MAIN_DBI, &k, &d));
		break;
	}
	case CMP_ABORT:
		mdb_txn_abort(g_txn);
		say("cmp: mdb_txn_abort: returned");
		break;
	case CMP_CURSOR_CLOSE:
		mdb_cursor_close(g_cur);
		say("cmp: mdb_cursor_close: returned");
		break;
	case CMP_RESET_RENEW:
		mdb_txn_reset(g_txn);
		say("cmp: mdb_txn_reset: returned");
		rc_line("cmp: mdb_txn_renew", mdb_txn_renew(g_txn));
		break;
	case CMP_STAT: {
		MDB_stat st;
		rc_line("cmp: mdb_stat", mdb_stat(g_txn, MAIN_DBI, &st));
		break;
	}
	case CMP_CHILD: {
		MDB_txn *child = NULL;
		rc_line("cmp: mdb_txn_begin(child)", mdb_txn_begin(g_env, g_txn, 0, &child));
		break;
	}
	case CMP_MDB_CMP:
		say("cmp: mdb_cmp: %d", mdb_cmp(g_txn, MAIN_DBI, a, b));
		break;
	case CMP_BEGIN_READ: {
		MDB_txn *t;
		if (!rc_line("cmp: mdb_txn_begin(MDB_RDONLY)", mdb_txn_begin(g_env, NULL, MDB_RDONLY, &t)))
			mdb_txn_abort(t);
		break;
	}
	case CMP_BEGIN_WRITE: {
		MDB_txn *t;
		if (!rc_line("cmp: mdb_txn_begin", mdb_txn_begin(g_env, NULL, 0, &t)))
			mdb_txn_abort(t);
		break;
	}
	case CMP_CURSOR_RENEW:
		rc_line("cmp: mdb_cursor_renew", mdb_cursor_renew(g_txn, g_cur));
		break;
	}
	return plain_order(a, b);
}

/* The named database "c" ordered by reentering_cmp, holding k000..k009;
 * generation 0 in the main database. */
static MDB_dbi cmp_setup(void)
{
	MDB_txn *txn;
	MDB_dbi dbi;
	char kb[16];
	int i;
	g_env = open_env(0, 4);
	write_gen(g_env, 0);
	MUST(mdb_txn_begin(g_env, NULL, 0, &txn));
	MUST(mdb_dbi_open(txn, "c", MDB_CREATE, &dbi));
	MUST(mdb_set_compare(txn, dbi, reentering_cmp));
	for (i = 0; i < 10; i++) {
		MDB_val k, d = val("v", 1);
		key_of(kb, i);
		k = val(kb, strlen(kb));
		MUST(mdb_put(txn, dbi, &k, &d, 0));
	}
	MUST(mdb_txn_commit(txn));
	return dbi;
}

/* The comparison function of mdb_put calls mdb_get with the transaction
 * being written. */
static void cmp_reads_txn_during_put(void)
{
	MDB_dbi dbi = cmp_setup();
	MDB_val k = val("k005", 4), d = val("w", 1);
	MUST(mdb_txn_begin(g_env, NULL, 0, &g_txn));
	MUST(mdb_set_compare(g_txn, dbi, reentering_cmp));
	cmp_action = CMP_GET;
	rc_line("mdb_put", mdb_put(g_txn, dbi, &k, &d, 0));
	rc_line("mdb_txn_commit", mdb_txn_commit(g_txn));
	followup(g_env, 0);
}

/* mdb_get runs in a read transaction. Its comparison function does
 * `action` with that transaction or with its cursor. */
static void cmp_during_read(int action, int use_cursor)
{
	MDB_dbi dbi = cmp_setup();
	MDB_val k = val("k005", 4), d;
	MUST(mdb_txn_begin(g_env, NULL, MDB_RDONLY, &g_txn));
	MUST(mdb_set_compare(g_txn, dbi, reentering_cmp));
	MUST(mdb_cursor_open(g_txn, dbi, &g_cur));
	cmp_action = action;
	if (use_cursor)
		rc_line("mdb_cursor_get(MDB_SET)", mdb_cursor_get(g_cur, &k, &d, MDB_SET));
	else
		rc_line("mdb_get", mdb_get(g_txn, dbi, &k, &d));
	mdb_cursor_close(g_cur);
	mdb_txn_abort(g_txn);
	followup(g_env, 0);
}
static void cmp_aborts_txn_during_get(void) { cmp_during_read(CMP_ABORT, 0); }
static void cmp_closes_cursor_during_get(void) { cmp_during_read(CMP_CURSOR_CLOSE, 1); }
static void cmp_resets_txn_during_get(void) { cmp_during_read(CMP_RESET_RENEW, 0); }
static void cmp_renews_cursor_during_get(void) { cmp_during_read(CMP_CURSOR_RENEW, 1); }

/* mdb_txn_commit writes the record of the named database "a" into the
 * main database, and calls the main database's comparison function for
 * it. That function does `action` with the transaction being committed. */
static void cmp_during_commit(int action)
{
	MDB_dbi a;
	MDB_val k = val("k", 1), d = val("v", 1);
	g_env = open_env(0, 4);
	MUST(mdb_txn_begin(g_env, NULL, 0, &g_txn));
	MUST(mdb_set_compare(g_txn, MAIN_DBI, reentering_cmp));
	MUST(mdb_dbi_open(g_txn, "a", MDB_CREATE, &a));
	MUST(mdb_put(g_txn, a, &k, &d, 0));
	cmp_action = action;
	rc_line("mdb_txn_commit", mdb_txn_commit(g_txn));
	mdb_env_close(g_env);
}
static void cmp_aborts_txn_during_commit(void) { cmp_during_commit(CMP_ABORT); }
static void cmp_stats_txn_during_commit(void) { cmp_during_commit(CMP_STAT); }
static void cmp_begins_child_during_commit(void) { cmp_during_commit(CMP_CHILD); }
static void cmp_begins_write_txn_during_commit(void) { cmp_during_commit(CMP_BEGIN_WRITE); }

/* mdb_dbi_open searches the main database for a named database, and
 * calls the main database's comparison function for it. That function
 * does `action`. The open runs in a read transaction, or creates the
 * database in a write transaction. */
static void cmp_during_dbi_open(int action, int write)
{
	MDB_txn *txn;
	MDB_dbi b;
	MUST(mdb_env_create(&g_env));
	MUST(mdb_env_set_maxdbs(g_env, 4));
#ifdef LMDB_RUST
	if (format)
		MUST(rlmdb_env_set_format(g_env, format));
#endif
	MUST(mdb_env_open(g_env, dir, 0, 0664));
	MUST(mdb_txn_begin(g_env, NULL, 0, &txn));
	MUST(mdb_set_compare(txn, MAIN_DBI, reentering_cmp));
	MUST(mdb_dbi_open(txn, "b", MDB_CREATE, &b));
	MUST(mdb_txn_commit(txn));
	/* So that the next open of "b" searches the main database. */
	mdb_dbi_close(g_env, b);
	MUST(mdb_txn_begin(g_env, NULL, write ? 0 : MDB_RDONLY, &g_txn));
	cmp_action = action;
	rc_line("mdb_dbi_open", mdb_dbi_open(g_txn, write ? "c" : "b", write ? MDB_CREATE : 0, &b));
	mdb_txn_abort(g_txn);
	mdb_env_close(g_env);
}
static void cmp_calls_mdb_cmp_during_dbi_open(void) { cmp_during_dbi_open(CMP_MDB_CMP, 0); }
static void cmp_begins_txn_during_dbi_open(void) { cmp_during_dbi_open(CMP_BEGIN_READ, 0); }
static void cmp_reads_txn_during_dbi_create(void) { cmp_during_dbi_open(CMP_GET, 1); }

/* ------------------------------------------------------------------ */
/* Cursors renewed across threads, sizes no buffer has                 */
/* ------------------------------------------------------------------ */

static MDB_dbi g_dbi;
static MDB_txn *g_t1;
static MDB_cursor *g_curs[16];

static void *reset_and_renew(void *arg)
{
	int i;
	(void)arg;
	for (i = 0; i < 5000; i++) {
		MDB_cursor *c;
		if (mdb_txn_renew(g_t1))
			continue;
		if (!mdb_cursor_open(g_t1, g_dbi, &c))
			mdb_cursor_close(c);
		mdb_txn_reset(g_t1);
	}
	return NULL;
}

static void *renew_cursors(void *arg)
{
	MDB_txn *t2;
	int i;
	(void)arg;
	MUST(mdb_txn_begin(g_env, NULL, MDB_RDONLY, &t2));
	for (i = 0; i < 5000; i++)
		mdb_cursor_renew(t2, g_curs[i % 16]);
	mdb_txn_abort(t2);
	return NULL;
}

/* Thread A resets and renews the read transaction T1 and opens cursors
 * on it. Thread B takes cursors that were opened on T1 and renews them
 * onto its own transaction T2. Each transaction is used by one thread
 * only, but the cursors move between the two. */
static void cursor_renew_race(void)
{
	pthread_t a, b;
	int i;
	g_env = setup(0);
	g_dbi = MAIN_DBI;
	MUST(mdb_txn_begin(g_env, NULL, MDB_RDONLY, &g_t1));
	for (i = 0; i < 16; i++)
		MUST(mdb_cursor_open(g_t1, g_dbi, &g_curs[i]));
	mdb_txn_reset(g_t1);
	ENSURE(pthread_create(&a, NULL, reset_and_renew, NULL) == 0);
	ENSURE(pthread_create(&b, NULL, renew_cursors, NULL) == 0);
	ENSURE(pthread_join(a, NULL) == 0);
	ENSURE(pthread_join(b, NULL) == 0);
	for (i = 0; i < 16; i++)
		mdb_cursor_close(g_curs[i]);
	mdb_txn_abort(g_t1);
	followup(g_env, 0);
}

/* mdb_put with a key size or a data size of SIZE_MAX. The bytes that the
 * size claims do not exist. C returns MDB_BAD_VALSIZE and does not read
 * them. */
static void huge_val_size(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	char buf[8] = "abcdefg";
	MDB_val k = val(buf, (size_t)-1), d = val(buf, 1);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	rc_line("mdb_put(key size SIZE_MAX)", mdb_put(txn, MAIN_DBI, &k, &d, 0));
	k = val(buf, 1);
	d = val(buf, (size_t)-1);
	rc_line("mdb_put(data size SIZE_MAX)", mdb_put(txn, MAIN_DBI, &k, &d, 0));
	mdb_txn_abort(txn);
	followup(env, 0);
}

/* ------------------------------------------------------------------ */
/* Undefined: handles used after they ended                            */
/* ------------------------------------------------------------------ */

static void read_txn_double_abort(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	mdb_txn_abort(txn);
	mdb_txn_abort(txn);
	say("second mdb_txn_abort: returned");
	followup(env, 0);
}

static void write_txn_double_abort(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	mdb_txn_abort(txn);
	mdb_txn_abort(txn);
	say("second mdb_txn_abort: returned");
	followup(env, 0);
}

static void txn_abort_after_commit(unsigned flags)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MUST(mdb_txn_begin(env, NULL, flags, &txn));
	MUST(mdb_txn_commit(txn));
	mdb_txn_abort(txn);
	say("mdb_txn_abort after the commit: returned");
	followup(env, 0);
}
static void write_txn_abort_after_commit(void) { txn_abort_after_commit(0); }
static void read_txn_abort_after_commit(void) { txn_abort_after_commit(MDB_RDONLY); }

static void write_txn_use_after_commit(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_val k = val("k001", 4), d = val("x", 1), out;
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	MUST(mdb_txn_commit(txn));
	rc_line("mdb_get after the commit", mdb_get(txn, MAIN_DBI, &k, &out));
	rc_line("mdb_put after the commit", mdb_put(txn, MAIN_DBI, &k, &d, 0));
	followup(env, 0);
}

static void read_txn_use_after_abort(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_val k = val("k001", 4), out;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	mdb_txn_abort(txn);
	rc_line("mdb_get after the abort", mdb_get(txn, MAIN_DBI, &k, &out));
	followup(env, 0);
}

static void write_cursor_after_end(int commit, int use)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur;
	MDB_val k = val("extra", 5), d = val("x", 1);
	MUST(mdb_txn_begin(env, NULL, 0, &txn));
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	MUST(mdb_cursor_put(cur, &k, &d, 0));
	if (commit)
		MUST(mdb_txn_commit(txn));
	else
		mdb_txn_abort(txn);
	if (use) {
		rc_line("mdb_cursor_get(MDB_FIRST)", mdb_cursor_get(cur, &k, &d, MDB_FIRST));
	} else {
		mdb_cursor_close(cur);
		say("mdb_cursor_close: returned");
	}
	followup(env, 0);
}
static void write_cursor_close_after_commit(void) { write_cursor_after_end(1, 0); }
static void write_cursor_close_after_abort(void) { write_cursor_after_end(0, 0); }
static void write_cursor_use_after_commit(void) { write_cursor_after_end(1, 1); }

static void read_cursor_double_close(void)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	mdb_cursor_close(cur);
	mdb_cursor_close(cur);
	say("second mdb_cursor_close: returned");
	mdb_txn_abort(txn);
	followup(env, 0);
}

static void env_close_with_txn(unsigned flags, int end_txn)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MUST(mdb_txn_begin(env, NULL, flags, &txn));
	mdb_env_close(env);
	say("mdb_env_close: returned");
	if (end_txn) {
		mdb_txn_abort(txn);
		say("mdb_txn_abort: returned");
	}
	followup(open_env(0, 0), 0);
}
static void env_close_with_read_txn(void) { env_close_with_txn(MDB_RDONLY, 1); }
static void env_close_with_write_txn(void) { env_close_with_txn(0, 1); }
static void env_close_with_write_txn_left(void) { env_close_with_txn(0, 0); }

static void env_double_close(void)
{
	MDB_env *env = setup(0);
	mdb_env_close(env);
	mdb_env_close(env);
	say("second mdb_env_close: returned");
	followup(open_env(0, 0), 0);
}

static void env_use_after_close(void)
{
	MDB_env *env = setup(0);
	MDB_stat st;
	mdb_env_close(env);
	rc_line("mdb_env_stat after the close", mdb_env_stat(env, &st));
	followup(open_env(0, 0), 0);
}

static void dbi_close_after_env_close(void)
{
	MDB_dbi dbi;
	MDB_env *env = named_setup(&dbi);
	mdb_env_close(env);
	mdb_dbi_close(env, dbi);
	say("mdb_dbi_close: returned");
	followup(open_env(0, 8), 0);
}

/* A handle of one type passed as another. */
static void wrong_handle_type(int which)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_cursor *cur;
	MDB_stat st;
	MDB_val k = val("k001", 4), d;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_cursor_open(txn, MAIN_DBI, &cur));
	if (which == 0)
		rc_line("mdb_env_stat(a txn)", mdb_env_stat((MDB_env *)txn, &st));
	else if (which == 1)
		rc_line("mdb_get(an env)", mdb_get((MDB_txn *)env, MAIN_DBI, &k, &d));
	else
		say("mdb_txn_id(a cursor): %zu", (size_t)mdb_txn_id((MDB_txn *)cur));
	mdb_cursor_close(cur);
	mdb_txn_abort(txn);
	followup(env, 0);
}
static void txn_as_env(void) { wrong_handle_type(0); }
static void env_as_txn(void) { wrong_handle_type(1); }
static void cursor_as_txn(void) { wrong_handle_type(2); }

/* A value read after its transaction ended, or after the environment was
 * closed. */
static void val_after_end(int close_env)
{
	MDB_env *env = setup(0);
	MDB_txn *txn;
	MDB_val k = val("k009", 4), d;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_get(txn, MAIN_DBI, &k, &d));
	mdb_txn_abort(txn);
	if (close_env)
		mdb_env_close(env);
	say("value after the end: %d", is_value(&d, 9, 0));
	if (!close_env)
		followup(env, 0);
}
static void val_after_read_txn(void) { val_after_end(0); }
static void val_after_env_close(void) { val_after_end(1); }

/* A write through the mv_data of a value read from the map. */
static void write_through_val(unsigned flags)
{
	MDB_env *env = setup(flags);
	MDB_txn *txn;
	MDB_val k = val("k011", 4), d;
	MUST(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	MUST(mdb_get(txn, MAIN_DBI, &k, &d));
	((volatile char *)d.mv_data)[0] ^= 0x20;
	say("write through mv_data: returned");
	mdb_txn_abort(txn);
	followup(env, 0);
}
static void write_through_val_default(void) { write_through_val(0); }
static void write_through_val_writemap(void) { write_through_val(MDB_WRITEMAP); }

/* ------------------------------------------------------------------ */
/* Undefined: threads                                                  */
/* ------------------------------------------------------------------ */

static void *gets_in_shared_txn(void *arg)
{
	struct counts *c = arg;
	char kb[16];
	int n;
	for (n = 0; n < 20000; n++) {
		int i = (c->id * 7919 + n * 13) % NKEYS;
		MDB_val k, d;
		key_of(kb, i);
		k = val(kb, strlen(kb));
		if (mdb_get(g_txn, MAIN_DBI, &k, &d))
			c->errors++;
		else if (!is_value(&d, i, 0))
			c->wrong++;
	}
	return NULL;
}

static void *cursors_in_shared_txn(void *arg)
{
	struct counts *c = arg;
	MDB_cursor *cur;
	int pass;
	if (mdb_cursor_open(g_txn, MAIN_DBI, &cur)) {
		c->errors++;
		return NULL;
	}
	for (pass = 0; pass < 50; pass++) {
		MDB_val k, d;
		int i = 0, rc = mdb_cursor_get(cur, &k, &d, MDB_FIRST);
		for (; !rc; i++, rc = mdb_cursor_get(cur, &k, &d, MDB_NEXT))
			if (!is_value(&d, i, 0))
				c->wrong++;
		if (rc != MDB_NOTFOUND || i != NKEYS)
			c->errors++;
	}
	mdb_cursor_close(cur);
	return NULL;
}

/* Threads that use one read transaction at the same time. */
static void read_txn_shared(void *(*fn)(void *))
{
	pthread_t th[NTHREADS];
	struct counts c[NTHREADS];
	int i, errors = 0, wrong = 0;
	g_env = setup(0);
	MUST(mdb_txn_begin(g_env, NULL, MDB_RDONLY, &g_txn));
	for (i = 0; i < NTHREADS; i++) {
		c[i].id = i;
		c[i].errors = c[i].wrong = 0;
		ENSURE(pthread_create(&th[i], NULL, fn, &c[i]) == 0);
	}
	for (i = 0; i < NTHREADS; i++) {
		ENSURE(pthread_join(th[i], NULL) == 0);
		errors += c[i].errors;
		wrong += c[i].wrong;
	}
	say("errors %d, wrong values %d", errors, wrong);
	mdb_txn_abort(g_txn);
	followup(g_env, 0);
}
static void read_txn_shared_gets(void) { read_txn_shared(gets_in_shared_txn); }
static void read_txn_shared_cursors(void) { read_txn_shared(cursors_in_shared_txn); }

/* ------------------------------------------------------------------ */
/* A parent of another environment                                     */
/* ------------------------------------------------------------------ */

/* A nested transaction whose parent belongs to another environment. */
static void parent_of_other_env(void)
{
	MDB_env *env = setup(0), *env2;
	MDB_txn *parent, *child = NULL;
	char sub[4096];
	snprintf(sub, sizeof sub, "%s/other", dir);
	ENSURE(mkdir(sub, 0775) == 0);
	env2 = create_env(0);
	MUST(mdb_env_open(env2, sub, 0, 0664));
	MUST(mdb_txn_begin(env, NULL, 0, &parent));
	rc_line("mdb_txn_begin(env2, parent of env)", mdb_txn_begin(env2, parent, 0, &child));
	if (child)
		mdb_txn_abort(child);
	mdb_txn_abort(parent);
	mdb_env_close(env2);
	followup(env, 0);
}

/* ------------------------------------------------------------------ */
/* The cases                                                           */
/* ------------------------------------------------------------------ */

static const struct {
	const char *name;
	void (*fn)(void);
} cases[] = {
	{"null_env", null_env},
	{"env_not_open", env_not_open},
	{"null_txn", null_txn},
	{"null_txn_args", null_txn_args},
	{"null_vals", null_vals},
	{"null_val_data", null_val_data},
	{"null_cursor_args", null_cursor_args},
	{"null_cursor_handles", null_cursor_handles},
	{"read_cursor_after_abort", read_cursor_after_abort},
	{"read_cursor_after_commit", read_cursor_after_commit},
	{"read_cursor_after_reset", read_cursor_after_reset},
	{"env_open_twice_same_path", env_open_twice_same_path},
	{"env_open_twice_nolock", env_open_twice_nolock},
	{"env_open_on_open_handle", env_open_on_open_handle},
	{"env_open_after_failed_open", env_open_after_failed_open},
	{"set_mapsize_with_write_txn", set_mapsize_with_write_txn},
	{"set_mapsize_with_read_txn", set_mapsize_with_read_txn},
	{"dbi_closed_then_new_txn", dbi_closed_then_new_txn},
	{"dbi_closed_under_txn", dbi_closed_under_txn},
	{"dbi_number_reused", dbi_number_reused},
	{"dbi_first_open_txn_ends", dbi_first_open_txn_ends},
	{"intkey_bad_size", intkey_bad_size},
	{"read_txn_across_threads", read_txn_across_threads},
	{"write_txn_used_on_other_thread", write_txn_used_on_other_thread},
	{"dbi_open_concurrent", dbi_open_concurrent},
	{"write_txn_commit_on_other_thread", write_txn_commit_on_other_thread},
	{"write_txn_commit_on_other_thread_nolock", write_txn_commit_on_other_thread_nolock},
	{"write_txn_abort_on_other_thread", write_txn_abort_on_other_thread},
	{"write_txn_abort_on_other_thread_nolock", write_txn_abort_on_other_thread_nolock},
	{"nested_txn_ended_on_other_thread", nested_txn_ended_on_other_thread},
	{"write_txn_twice_on_one_thread", write_txn_twice_on_one_thread},
	{"write_txn_twice_on_one_thread_nolock", write_txn_twice_on_one_thread_nolock},
	{"cmp_reads_txn_during_put", cmp_reads_txn_during_put},
	{"cmp_aborts_txn_during_get", cmp_aborts_txn_during_get},
	{"cmp_closes_cursor_during_get", cmp_closes_cursor_during_get},
	{"cmp_resets_txn_during_get", cmp_resets_txn_during_get},
	{"cmp_renews_cursor_during_get", cmp_renews_cursor_during_get},
	{"cmp_aborts_txn_during_commit", cmp_aborts_txn_during_commit},
	{"cmp_stats_txn_during_commit", cmp_stats_txn_during_commit},
	{"cmp_begins_child_during_commit", cmp_begins_child_during_commit},
	{"cmp_begins_write_txn_during_commit", cmp_begins_write_txn_during_commit},
	{"cmp_calls_mdb_cmp_during_dbi_open", cmp_calls_mdb_cmp_during_dbi_open},
	{"cmp_begins_txn_during_dbi_open", cmp_begins_txn_during_dbi_open},
	{"cmp_reads_txn_during_dbi_create", cmp_reads_txn_during_dbi_create},
	{"cursor_renew_race", cursor_renew_race},
	{"huge_val_size", huge_val_size},
	{"read_txn_double_abort", read_txn_double_abort},
	{"write_txn_double_abort", write_txn_double_abort},
	{"write_txn_abort_after_commit", write_txn_abort_after_commit},
	{"read_txn_abort_after_commit", read_txn_abort_after_commit},
	{"write_txn_use_after_commit", write_txn_use_after_commit},
	{"read_txn_use_after_abort", read_txn_use_after_abort},
	{"write_cursor_close_after_commit", write_cursor_close_after_commit},
	{"write_cursor_close_after_abort", write_cursor_close_after_abort},
	{"write_cursor_use_after_commit", write_cursor_use_after_commit},
	{"read_cursor_double_close", read_cursor_double_close},
	{"env_close_with_read_txn", env_close_with_read_txn},
	{"env_close_with_write_txn", env_close_with_write_txn},
	{"env_close_with_write_txn_left", env_close_with_write_txn_left},
	{"env_double_close", env_double_close},
	{"env_use_after_close", env_use_after_close},
	{"dbi_close_after_env_close", dbi_close_after_env_close},
	{"txn_as_env", txn_as_env},
	{"env_as_txn", env_as_txn},
	{"cursor_as_txn", cursor_as_txn},
	{"val_after_read_txn", val_after_read_txn},
	{"val_after_env_close", val_after_env_close},
	{"write_through_val", write_through_val_default},
	{"write_through_val_writemap", write_through_val_writemap},
	{"read_txn_shared_gets", read_txn_shared_gets},
	{"read_txn_shared_cursors", read_txn_shared_cursors},
	{"parent_of_other_env", parent_of_other_env},
};

int main(int argc, char **argv)
{
	size_t i;
	if (argc == 2 && !strcmp(argv[1], "list")) {
		for (i = 0; i < sizeof cases / sizeof cases[0]; i++)
			printf("%s\n", cases[i].name);
		return 0;
	}
	if (argc != 3 && argc != 4) {
		fprintf(stderr, "usage: capi_misuse <case> <dir> [9|10] | capi_misuse list\n");
		return 2;
	}
	dir = argv[2];
	if (argc == 4) {
		format = (unsigned)atoi(argv[3]);
#ifndef LMDB_RUST
		if (format != 9) {
			fprintf(stderr, "capi_misuse: C LMDB 0.9 has format 9 only\n");
			return 2;
		}
		format = 0;
#endif
	}
	for (i = 0; i < sizeof cases / sizeof cases[0]; i++) {
		if (!strcmp(argv[1], cases[i].name)) {
			cases[i].fn();
			say("done");
			return 0;
		}
	}
	fprintf(stderr, "capi_misuse: no case %s\n", argv[1]);
	return 2;
}
