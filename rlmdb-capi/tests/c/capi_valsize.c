/* Keys and data whose size a put refuses.
 *
 *   capi_valsize <scratch-dir>
 *
 * The program is built four times: against C LMDB 0.9 and 1.0, the
 * oracles, and against rlmdb's 0.9 and 1.0 libraries (-DLMDB_RUST). Each
 * library creates environments of its own format. Every build must pass
 * the same checks.
 *
 * What C refuses with MDB_BAD_VALSIZE:
 *
 *   - a key that is empty or longer than mdb_env_get_maxkeysize;
 *   - data longer than MAXDATASIZE (0xffffffff).
 *
 * C refuses them after its other checks, and without reading the bytes.
 * The values here claim sizes far larger than their 8-byte buffer, up to
 * SIZE_MAX, and some have no buffer at all. So the library under test
 * must not read them either.
 *
 * Prints "capi_valsize: N checks, F failures" and exits 1 on failures.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
/* mkdir; its Windows form (tests/compat). */
#include "../../../tests/compat/posix_compat.h"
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

static char buf[8] = "abcdefg";

static MDB_val bv(void *p, size_t n)
{
	MDB_val v;
	v.mv_size = n;
	v.mv_data = p;
	return v;
}

int main(int argc, char **argv)
{
	char path[1200];
	MDB_env *env;
	MDB_txn *txn, *child;
	MDB_cursor *cp, *cd, *cf;
	MDB_dbi plain, dup, fixed;
	MDB_val one = bv(buf, 1), k, d, m[2];
	size_t maxkey, i;
	MDB_stat st;

	if (argc != 2) {
		fprintf(stderr, "usage: capi_valsize <scratch-dir>\n");
		return 2;
	}
	snprintf(path, sizeof(path), "%s/valsize", argv[1]);
	mkdir(path, 0775);
	OK(mdb_env_create(&env));
	OK(mdb_env_set_maxdbs(env, 4));
	OK(mdb_env_open(env, path, 0, 0664));
	maxkey = (size_t)mdb_env_get_maxkeysize(env);
	OK(mdb_txn_begin(env, NULL, 0, &txn));
	OK(mdb_dbi_open(txn, "plain", MDB_CREATE, &plain));
	OK(mdb_dbi_open(txn, "dup", MDB_CREATE | MDB_DUPSORT, &dup));
	OK(mdb_dbi_open(txn, "fixed", MDB_CREATE | MDB_DUPSORT | MDB_DUPFIXED, &fixed));
	OK(mdb_cursor_open(txn, plain, &cp));
	OK(mdb_cursor_open(txn, dup, &cd));
	OK(mdb_cursor_open(txn, fixed, &cf));

	{
		/* Keys too long, with and without a buffer. */
		MDB_val keys[] = {
			bv(buf, SIZE_MAX), bv(buf, (size_t)1 << 40), bv(buf, maxkey + 1),
			bv(NULL, SIZE_MAX), bv(NULL, maxkey + 1),
		};
		for (i = 0; i < sizeof(keys) / sizeof(keys[0]); i++) {
			k = keys[i];
			d = one;
			RC(mdb_put(txn, plain, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_put(txn, dup, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_put(txn, plain, &k, &d, MDB_RESERVE), MDB_BAD_VALSIZE);
			RC(mdb_put(txn, plain, &k, &d, MDB_NOOVERWRITE), MDB_BAD_VALSIZE);
			RC(mdb_cursor_put(cp, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_cursor_put(cd, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_cursor_put(cp, &k, &d, MDB_RESERVE), MDB_BAD_VALSIZE);
			m[0] = bv(buf, 1);
			m[1] = bv(NULL, 1);
			RC(mdb_cursor_put(cf, &k, m, MDB_MULTIPLE), MDB_BAD_VALSIZE);
		}
	}
	{
		/* Data too long, with and without a buffer. */
		MDB_val data[] = {
			bv(buf, SIZE_MAX), bv(buf, (size_t)1 << 40), bv(buf, (size_t)1 << 32),
			bv(NULL, SIZE_MAX), bv(NULL, (size_t)1 << 32),
		};
		for (i = 0; i < sizeof(data) / sizeof(data[0]); i++) {
			k = one;
			d = data[i];
			RC(mdb_put(txn, plain, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_put(txn, dup, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_put(txn, plain, &k, &d, MDB_NOOVERWRITE), MDB_BAD_VALSIZE);
			RC(mdb_put(txn, plain, &k, &d, MDB_RESERVE), MDB_BAD_VALSIZE);
			RC(mdb_cursor_put(cp, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_cursor_put(cd, &k, &d, 0), MDB_BAD_VALSIZE);
			RC(mdb_cursor_put(cp, &k, &d, MDB_RESERVE), MDB_BAD_VALSIZE);
		}
	}
	{
		/* MDB_MULTIPLE items too long for an MDB_DUPSORT database. */
		size_t sizes[] = { SIZE_MAX, (size_t)1 << 40, maxkey + 1 };
		for (i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++) {
			k = one;
			m[0] = bv(buf, sizes[i]);
			m[1] = bv(NULL, 1);
			RC(mdb_cursor_put(cf, &k, m, MDB_MULTIPLE), MDB_BAD_VALSIZE);
			CHECK(m[1].mv_size == 0);
			m[0] = bv(NULL, sizes[i]);
			m[1] = bv(NULL, 1);
			RC(mdb_cursor_put(cf, &k, m, MDB_MULTIPLE), MDB_BAD_VALSIZE);
		}
		/* Overflow of size * count: checked first, as in C. */
		m[0] = bv(buf, SIZE_MAX);
		m[1] = bv(NULL, 2);
		RC(mdb_cursor_put(cf, &k, m, MDB_MULTIPLE), MDB_BAD_VALSIZE);
	}

	/* The other checks come first. A parent with an active child is
	 * blocked, so a put in it fails before the size is looked at. The
	 * parent's cursors are not blocked: they act in the child. */
	OK(mdb_txn_begin(env, txn, 0, &child));
	k = bv(buf, SIZE_MAX);
	d = one;
	RC(mdb_put(txn, plain, &k, &d, 0), MDB_BAD_TXN);
	RC(mdb_put(txn, plain, &k, &d, MDB_RESERVE), MDB_BAD_TXN);
	k = one;
	d = bv(buf, SIZE_MAX);
	RC(mdb_put(txn, plain, &k, &d, 0), MDB_BAD_TXN);
	RC(mdb_put(txn, dup, &k, &d, 0), MDB_BAD_TXN);
	mdb_txn_abort(child);

	/* The refusals change nothing and leave the transaction usable. */
	k = one;
	d = one;
	OK(mdb_put(txn, plain, &k, &d, 0));
	OK(mdb_put(txn, dup, &k, &d, 0));
	OK(mdb_cursor_put(cf, &k, &d, 0));
	OK(mdb_txn_commit(txn));
	OK(mdb_txn_begin(env, NULL, MDB_RDONLY, &txn));
	OK(mdb_stat(txn, plain, &st));
	CHECK(st.ms_entries == 1);
	OK(mdb_stat(txn, dup, &st));
	CHECK(st.ms_entries == 1);
	OK(mdb_stat(txn, fixed, &st));
	CHECK(st.ms_entries == 1);
	mdb_txn_abort(txn);
	mdb_env_close(env);

	printf("capi_valsize: %d checks, %d failures\n", checks, failures);
	return failures ? 1 : 0;
}
