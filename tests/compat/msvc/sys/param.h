/* sys/param.h for MSVC, which has none. It has the byte-order macros that
 * the unmodified chacha8.c of LMDB 1.0 takes from the BSD and glibc
 * header. chacha8.c is the cipher of the encryption tests of 1.0
 * (tests/lmdb-c/1.0). Every Windows target is little-endian.
 *
 * It is only on the include path of MSVC builds (interop/build.rs, with
 * tests/compat/msvc/unistd.h). The <sys/param.h> of MinGW-w64 defines the
 * same values.
 */
#ifndef RLMDB_MSVC_SYS_PARAM_H
#define RLMDB_MSVC_SYS_PARAM_H

#define LITTLE_ENDIAN	1234
#define BIG_ENDIAN	4321
#define BYTE_ORDER	LITTLE_ENDIAN

#endif /* RLMDB_MSVC_SYS_PARAM_H */
