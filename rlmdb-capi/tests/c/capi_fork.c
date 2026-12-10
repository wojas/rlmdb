/* A forked child that uses the environment its parent opened, through the
 * C API.
 *
 *   capi_fork <scratch-dir>
 *
 * lmdb.h: "Use an MDB_env* in the process which opened it, not after
 * fork()." The safe way for a child to use the database: it leaves the
 * inherited transactions alone, closes the inherited MDB_env with
 * mdb_env_close, and opens the environment again with mdb_env_create and
 * mdb_env_open. The child here reads what the parent committed before the
 * fork, commits a change and closes. The parent holds a read transaction
 * that was open at the fork: it must keep its snapshot through the child's
 * commit and four commits of its own after it, see the child's commit in a
 * new transaction, and still write.
 *
 * Before closing the inherited handle, the child also opens the
 * environment a second time. C allows that (lmdb.h forbids opening an
 * environment twice in one process, but C does not check); the Rust
 * library refuses it with EBUSY, as in any process (its registry of open
 * environments is copied into the child). That is the only difference
 * (SECOND_OPEN below).
 *
 * Built against the C libraries (0.9 and 1.0, the oracles) and against the
 * Rust libraries with -DLMDB_RUST; the trace ("T ..." lines) must be the
 * same. Unix only (fork). Prints "capi_fork: N checks, F failures" and
 * exits 1 on failures.
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#include "lmdb.h"

static int checks, failures;

#define CHECK(cond) do { checks++; if (!(cond)) { failures++; \
	fprintf(stderr, "%s:%d: CHECK failed: %s\n", __FILE__, __LINE__, #cond); } } while (0)

#define RC(expr, expected) do { int rc_ = (expr), ex_ = (expected); checks++; \
	if (rc_ != ex_) { failures++; \
		fprintf(stderr, "%s:%d: %s returned %d (%s), expected %d (%s)\n", \
			__FILE__, __LINE__, #expr, rc_, mdb_strerror(rc_), ex_, mdb_strerror(ex_)); \
	} } while (0)

#define OK(expr) RC(expr, 0)

/* What a second mdb_env_open of an environment the process has open
 * returns: C does not check, the Rust library refuses. */
#ifdef LMDB_RUST
#define SECOND_OPEN EBUSY
#else
#define SECOND_OPEN 0
#endif

/* A trace line, compared between the C and Rust builds. */
#define T(...) do { printf("T "); printf(__VA_ARGS__); printf("\n"); } while (0)

#define KEYS 200
#define CHILD_KEY "written-by-child"

static char keybuf[32], valbuf[128];

static MDB_val key(unsigned i)
{
	MDB_val k;
	k.mv_size = (size_t)snprintf(keybuf, sizeof(keybuf), "key%04u", i);
	k.mv_data = keybuf;
	return k;
}

/* Long enough that the pairs fill several pages. */
static MDB_val value(unsigned round, unsigned i)
{
	MDB_val v;
	v.mv_size = (size_t)snprintf(valbuf, sizeof(valbuf),
		"round%u-value%04u-%064u", round, i, 0u);
	v.mv_data = valbuf;
	return v;
}

/* MDB_NOTLS: the parent begins read transactions while the one of the
 * fork is open in the same thread. */
static MDB_env *open_env(const char *path)
{
	MDB_env *env;
	OK(mdb_env_create(&env));
	OK(mdb_env_set_mapsize(env, 64 << 20));
	OK(mdb_env_open(env, path, MDB_NOSYNC | MDB_NOTLS, 0664));
	return env;
}

/* Writes round `round` of every value (the odd keys deleted if
 * `delete_odd`), and CHILD_KEY if `child`. */
static void write_round(MDB_env *env, unsigned round, int delete_odd, int child)
{
	MDB_txn *txn;
	MDB_dbi dbi;
	unsigned i;
	OK(mdb_txn_begin(env, NULL, 0, &txn));
	OK(mdb_dbi_open(txn, NULL, 0, &dbi));
	for (i = 0; i < KEYS; i++) {
		MDB_val k = key(i), v = value(round, i);
		if (delete_odd && i % 2 == 1)
			OK(mdb_del(txn, dbi, &k, NULL));
		else
			OK(mdb_put(txn, dbi, &k, &v, 0));
	}
	if (child) {
		MDB_val k = { sizeof(CHILD_KEY) - 1, CHILD_KEY }, v = { 1, "1" };
		OK(mdb_put(txn, dbi, &k, &v, 0));
	}
	OK(mdb_txn_commit(txn));
}

/* The keys whose value in `txn` is not round `round`'s (missing ones
 * counted in *missing), and whether CHILD_KEY is there. */
static unsigned differences(MDB_txn *txn, unsigned round, unsigned *missing, int *child)
{
	MDB_dbi dbi;
	unsigned i, wrong = 0;
	MDB_val k = { sizeof(CHILD_KEY) - 1, CHILD_KEY }, d;
	*missing = 0;
	OK(mdb_dbi_open(txn, NULL, 0, &dbi));
	for (i = 0; i < KEYS; i++) {
		MDB_val kk = key(i), v = value(round, i);
		int rc = mdb_get(txn, dbi, &kk, &d);
		if (rc == MDB_NOTFOUND)
			++*missing;
		else if (rc != 0 || d.mv_size != v.mv_size || memcmp(d.mv_data, v.mv_data, v.mv_size))
			wrong++;
	}
	*child = mdb_get(txn, dbi, &k, &d) == 0;
	return wrong;
}

/* Traces what a new read transaction sees. */
static void trace_view(MDB_env *env, const char *who, unsigned round)
{
	MDB_txn *txn;
	unsigned wrong, missing;
	int child;
	OK(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	wrong = differences(txn, round, &missing, &child);
	T("%s: txnid %zu, round %u: %u changed, %u missing, child key %d",
		who, mdb_txn_id(txn), round, wrong, missing, child);
	mdb_txn_abort(txn);
}

static int lines;

static int count_lines(const char *msg, void *ctx)
{
	(void)msg; (void)ctx;
	lines++;
	return 0;
}

/* The child: everything but closing the inherited handle and opening the
 * environment again leaves the inherited state alone. */
static void child(MDB_env *inherited, const char *path)
{
	MDB_env *env, *second = NULL;
	int dead = -1, rc;

	/* A second open while the inherited handle is open. */
	OK(mdb_env_create(&second));
	OK(mdb_env_set_mapsize(second, 64 << 20));
	rc = mdb_env_open(second, path, MDB_NOSYNC | MDB_NOTLS, 0664);
	RC(rc, SECOND_OPEN);
	mdb_env_close(second);

	/* The inherited read transaction is not touched: ending it would
	 * write into the parent's reader slot. */
	mdb_env_close(inherited);
	env = open_env(path);
	OK(mdb_reader_check(env, &dead));
	T("child: reader_check after reopening: %d dead", dead);
	trace_view(env, "child before writing", 0);
	write_round(env, 1, 0, 1);
	trace_view(env, "child after writing", 1);
	mdb_env_close(env);
}

int main(int argc, char **argv)
{
	char path[1024];
	MDB_env *env;
	MDB_txn *rtxn;
	unsigned wrong, missing, round;
	int child_key, status = 0, dead = -1;
	size_t snapshot;
	pid_t pid;

	if (argc != 2) {
		fprintf(stderr, "usage: capi_fork <scratch-dir>\n");
		return 2;
	}
	setvbuf(stdout, NULL, _IOLBF, 0);
	snprintf(path, sizeof(path), "%s/fork", argv[1]);
	mkdir(path, 0775);

	env = open_env(path);
	write_round(env, 0, 0, 0);
	OK(mdb_txn_begin(env, NULL, MDB_RDONLY, &rtxn));
	snapshot = mdb_txn_id(rtxn);
	T("parent: snapshot %zu", snapshot);

	fflush(stdout);
	fflush(stderr);
	pid = fork();
	if (pid == 0) {
		child(env, path);
		printf("capi_fork child: %d checks, %d failures\n", checks, failures);
		fflush(stdout);
		fflush(stderr);
		_exit(failures ? 1 : 0);
	}
	CHECK(pid > 0);
	CHECK(waitpid(pid, &status, 0) == pid);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);

	/* The parent's reader is the only one; nobody is dead. */
	lines = 0;
	OK(mdb_reader_list(env, count_lines, NULL));
	T("parent: reader_list after the child: %d lines", lines);
	OK(mdb_reader_check(env, &dead));
	T("parent: reader_check after the child: %d dead", dead);

	trace_view(env, "parent after the child", 1);
	for (round = 2; round <= 5; round++)
		write_round(env, round, round == 5, 0);
	trace_view(env, "parent after its commits", 5);

	CHECK(mdb_txn_id(rtxn) == snapshot);
	wrong = differences(rtxn, 0, &missing, &child_key);
	T("parent: the snapshot at the fork: %u changed, %u missing, child key %d",
		wrong, missing, child_key);
	CHECK(wrong == 0 && missing == 0 && !child_key);
	mdb_txn_abort(rtxn);
	mdb_env_close(env);

	printf("capi_fork: %d checks, %d failures\n", checks, failures);
	return failures ? 1 : 0;
}
