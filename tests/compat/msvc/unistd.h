/* unistd.h for MSVC, which has none. It has what these programs need from
 * it:
 *
 * - The unmodified upstream LMDB tools. mdb_stat.c, mdb_dump.c,
 *   mdb_load.c and the mdb_drop.c of 1.0 include <unistd.h> for getopt.
 *   mdb_stat.c also uses ssize_t, which POSIX declares in <sys/types.h>
 *   and MSVC nowhere.
 * - The C test programs of rlmdb.
 *
 * It is only on the include path of MSVC builds (rlmdb/tests/common,
 * rlmdb-capi/tests/common, rlmdb-tools/tests/common, interop/build.rs).
 * MinGW has its own <unistd.h>.
 *
 * getopt behaves like the one of MinGW-w64, as measured on Windows 10. So
 * the C tools act the same with both Windows toolchains, and the Rust
 * tools match them (the getopt of rlmdb-tools, Flavor::Mingw). The
 * options end at the first operand or at "--", as with the getopt of BSD.
 * The messages are "<argv[0]>: unknown option -- x" and
 * "<argv[0]>: option requires an argument -- x".
 *
 * Each program is a single translation unit, so the getopt state is
 * static to it.
 */
#ifndef RLMDB_MSVC_UNISTD_H
#define RLMDB_MSVC_UNISTD_H

#include <io.h>
#include <process.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifndef getpid
#define getpid()	_getpid()
#endif

/* ssize_t, as MinGW-w64 declares it, and under the guard of MinGW-w64.
 * tests/compat/posix_compat.h uses that guard too. */
#ifndef _SSIZE_T_DEFINED
#define _SSIZE_T_DEFINED
#include <stdint.h>
typedef intptr_t ssize_t;
#endif

static char *optarg;
static int optind = 1, opterr = 1, optopt;

/* Position inside a cluster of options ("-abc"). */
static char *getopt_place_ = "";

static __inline int
getopt(int argc, char *const argv[], const char *opts)
{
	const char *oli;

	optarg = NULL;
	if (!*getopt_place_) {
		if (optind >= argc || argv[optind][0] != '-' || !argv[optind][1])
			return -1;
		if (!strcmp(argv[optind], "--")) {
			optind++;
			return -1;
		}
		getopt_place_ = argv[optind] + 1;
	}
	optopt = (unsigned char)*getopt_place_++;
	oli = optopt == ':' ? NULL : strchr(opts, optopt);
	if (!oli) {
		if (!*getopt_place_)
			optind++;
		if (opterr && *opts != ':')
			fprintf(stderr, "%s: unknown option -- %c\n", argv[0], optopt);
		return '?';
	}
	if (oli[1] != ':') {
		if (!*getopt_place_)
			optind++;
		return optopt;
	}
	if (*getopt_place_) {
		optarg = getopt_place_;
	} else if (optind + 1 < argc) {
		optarg = argv[++optind];
	} else {
		getopt_place_ = "";
		optind++;
		if (*opts == ':')
			return ':';
		if (opterr)
			fprintf(stderr, "%s: option requires an argument -- %c\n", argv[0], optopt);
		return '?';
	}
	getopt_place_ = "";
	optind++;
	return optopt;
}

#endif /* RLMDB_MSVC_UNISTD_H */
