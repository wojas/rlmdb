/** @file rlmdb.h
 *	@brief rlmdb extensions to the LMDB C API
 *
 *	rlmdb is a rewrite of LMDB in Rust. Its C library is librlmdb (link
 *	with -lrlmdb). It is built from rlmdb-capi, as are two stubs named
 *	liblmdb that stand in for C LMDB 0.9 and 1.0.
 *
 *	The API of librlmdb is that of the lmdb.h next to this header, which
 *	is LMDB 1.0's, unmodified. The library exports every function of LMDB
 *	0.9's lmdb.h too, with the same ABI.
 *
 *	This header declares the few functions of rlmdb's own that C LMDB
 *	does not have. A program that calls them needs an rlmdb library. A
 *	program that only includes lmdb.h works with C LMDB too.
 *
 *	Include it after either lmdb.h:
 *	<ul>
 *	<li>LMDB 1.0's, which is rlmdb's API, or
 *	<li>LMDB 0.9's, for a program written for LMDB 0.9 that also uses
 *		these functions.
 *	</ul>
 *	It only needs #MDB_env and plain C types, which both have. Included
 *	without an lmdb.h before it, it includes the one next to it.
 *
 *	@section rlmdb_version_sec Which library is this?
 *	#mdb_version() of librlmdb reports rlmdb's own version, because a
 *	program links against librlmdb explicitly.
 *
 *	The LMDB 0.9 stub reports 0.9.85 and the LMDB 1.0 stub 1.0.85. That is
 *	a patch level above every real release of the series that each stands
 *	in for. So a program built for C LMDB that compares the major and
 *	minor numbers with those of its lmdb.h still runs on them.
 *
 *	#rlmdb_version() tells the rest: the rlmdb version, and the C LMDB
 *	release whose file format each supported format matches.
 *
 *	@section rlmdb_format_sec Data-file formats
 *	rlmdb reads and writes the data files of two LMDB releases:
 *	<ul>
 *	<li>LMDB 0.9 (#RLMDB_FORMAT_09, MDB_DATA_VERSION 1),
 *	<li>LMDB 1.0 (#RLMDB_FORMAT_10, MDB_DATA_VERSION 3).
 *	</ul>
 *	It handles each the way that C release does, with its lock file. So
 *	C 0.9 and C 1.0 processes can share an environment of their own format
 *	with rlmdb. The same lmdb.h functions work on both.
 *
 *	#mdb_env_open() opens an existing data file in its format. A new one
 *	is created in the first of these that applies:
 *	<ol>
 *	<li>the format requested with #rlmdb_env_set_format(),
 *	<li>the process default of #rlmdb_set_default_format(),
 *	<li>the format that the environment variable RLMDB_DEFAULT_FORMAT
 *		names, if the environment reads the variables
 *		(@ref rlmdb_environ_sec). The values are "0.9" and "1.0", and any
 *		other value is ignored.
 *	<li>the format of the library. That is LMDB 0.9 in librlmdb and in
 *		the LMDB 0.9 stub, because almost all programs are written for
 *		LMDB 0.9. It is LMDB 1.0 in the LMDB 1.0 stub. C LMDB 0.9 and 1.0
 *		each open only their own format. This default may change in a
 *		later release.
 *	</ol>
 *	RLMDB_DEFAULT_FORMAT is experimental. It may be removed or restricted
 *	in a later release, so programs should use the functions.
 *
 *	Requesting the other format of an existing file makes #mdb_env_open()
 *	fail with #MDB_VERSION_MISMATCH. There is no conversion in place.
 *	#rlmdb_sniff_format() tells which format a file has.
 *
 *	An LMDB 1.0 environment differs in these ways:
 *	<ul>
 *	<li>Keys may be longer than 511 bytes. #mdb_env_get_maxkeysize()
 *		tells the limit after the open.
 *	<li>The page size can be chosen, with LMDB 1.0's
 *		mdb_env_set_pagesize(), or with #rlmdb_env_set_pagesize() with
 *		0.9's lmdb.h.
 *	<li>Named databases are stored under their name with its terminating
 *		NUL, as C 1.0 does.
 *	</ul>
 *	Of LMDB 1.0's features beyond its data file, these work:
 *	<ul>
 *	<li>Two-phase commit (mdb_txn_prepare(), mdb_env_rollback()) and
 *		MDB_PREVSNAPSHOT, in both formats.
 *	<li>Incremental backups (mdb_env_incr_dumpfd(), mdb_env_incr_dump(),
 *		mdb_env_incr_loadfd()), in 1.0 environments. In 0.9 ones they
 *		return ENOTSUP.
 *	</ul>
 *	The others are not implemented:
 *	<ul>
 *	<li>MDB_ENCRYPT and MDB_REMAP_CHUNKS give EINVAL.
 *	<li>Opening an encrypted or checksummed 1.0 file fails with
 *		MDB_ENV_ENCRYPTION or MDB_BAD_CHECKSUM.
 *	<li>The functions of encryption, checksums and crypto modules return
 *		ENOTSUP. rlmdb-capi/DETAILS.md lists them.
 *	</ul>
 *	With 0.9's lmdb.h, LMDB 1.0's error codes are numbers without names.
 *	#mdb_strerror() knows their texts.
 *
 *	@section rlmdb_feature_sec Opt-in features
 *	A feature is behaviour of rlmdb's own that a program, or the
 *	RLMDB_FEATURES variable, enables by name for an environment.
 *
 *	Names are in kebab-case and are never renamed. So a program written
 *	for a later rlmdb runs against an earlier one: it gets
 *	#RLMDB_UNKNOWN_FEATURE for a name that the library does not know.
 *
 *	Every feature keeps the environment compatible with C LMDB. C LMDB
 *	still opens, reads and writes it, also while the feature is on in
 *	another process. What a feature writes may differ from what C writes
 *	byte for byte.
 *
 *	In a given library a feature is one of:
 *	<ul>
 *	<li>off by default (#RLMDB_FEATURE_OFF),
 *	<li>on by default (#RLMDB_FEATURE_ON),
 *	<li>always on (#RLMDB_FEATURE_FIXED).
 *	</ul>
 *	A feature that graduates to always on stays listed as fixed. So a
 *	program that asks for it by name keeps getting a true answer.
 *	#rlmdb_features() lists the names that a library knows.
 *
 *	At #mdb_env_open() the state of each feature is settled in this
 *	order:
 *	<ol>
 *	<li>The feature starts at its default.
 *	<li>RLMDB_FEATURES applies, if the environment reads the variables.
 *	<li>What the program asked for with #rlmdb_env_enable_feature() and
 *		#rlmdb_env_disable_feature() applies. It wins over the variable.
 *	</ol>
 *	RLMDB_FEATURES holds names separated by commas or whitespace, in any
 *	mix. A leading '-' disables a feature. For a name given more than once
 *	the last entry wins. An example is "RLMDB_FEATURES=a,b -c".
 *
 *	A typo is noticed, because #mdb_env_open() fails:
 *	<ul>
 *	<li>with #RLMDB_UNKNOWN_FEATURE for an unknown name in the variable,
 *	<li>with #RLMDB_FEATURE_IS_FIXED for a '-' on a fixed feature.
 *	</ul>
 *	The only feature of this release is "split-freelist", off by default.
 *	With it a write transaction that frees many pages saves them in
 *	free-list records of at most one page each, instead of one record
 *	that needs a contiguous run of overflow pages.
 *
 *	Such a transaction commits under a higher transaction ID than
 *	#mdb_txn_id() reported while it was open. It writes its snapshot into
 *	both meta pages under two consecutive IDs. After #mdb_txn_prepare(),
 *	#mdb_txn_id() reports the ID that the commit publishes.
 *
 *	Such a commit cannot be undone with mdb_env_rollback()
 *	(MDB_CANT_ROLLBACK). Its meta pages are written synchronously also
 *	with #MDB_NOMETASYNC. The files keep their format.
 *
 *	@section rlmdb_environ_sec Environment variables
 *	An environment handle reads rlmdb's environment variables when it is
 *	opened, unless the program turned that off with
 *	#rlmdb_env_read_environment(). An unmodified C program has no other
 *	way to control rlmdb's own behaviour. The Rust API reads none unless
 *	asked to.
 *
 *	What the program sets with a function always wins over a variable.
 *	The variables are, in the order in which they are read:
 *	<ol>
 *	<li>RLMDB_IGNORE_ENV: if set to anything but the empty string, none
 *		of the others is read, whatever the program asked for.
 *	<li>RLMDB_FEATURES: features to enable or disable
 *		(@ref rlmdb_feature_sec).
 *	<li>RLMDB_DEFAULT_FORMAT (experimental): the format of a new
 *		environment that asks for none (@ref rlmdb_format_sec).
 *	</ol>
 *	A setuid or setgid program reads none of them (secure_getenv()
 *	semantics).
 *
 *	@copyright See COPYRIGHT in the top-level directory of rlmdb.
 *	Redistribution and use in source and binary forms, with or without
 *	modification, are permitted only as authorized by the OpenLDAP Public
 *	License, Version 2.8 (LICENSE in the same directory, or
 *	<http://www.OpenLDAP.org/license.html>).
 */
#ifndef _RLMDB_H_
#define _RLMDB_H_

/* Both LMDB releases' lmdb.h define _LMDB_H_: whichever came first stays. */
#ifndef _LMDB_H_
#include "lmdb.h"
#endif

#ifdef __cplusplus
extern "C" {
#endif

/** @defgroup rlmdb rlmdb extensions
 *	@{
 */
/** @defgroup rlmdb_version Version
 *	@{
 */
/** @brief The version information of the rlmdb library.
 *
 * Returned by #rlmdb_version(). Fields are only ever appended: a program
 * compiled against an older rlmdb.h reads the fields it knows, and one
 * compiled against a newer header checks @ref size before it reads a field
 * the library may not have.
 */
typedef struct rlmdb_version_info {
	unsigned	size;		/**< sizeof(rlmdb_version_info) of the library */
	int		rlmdb_major, rlmdb_minor, rlmdb_patch;	/**< The rlmdb version */
	int		lmdb_major, lmdb_minor, lmdb_patch;	/**< What #mdb_version() reports: the rlmdb version in librlmdb, 0, 9, 85 in the LMDB 0.9 stub, 1, 0, 85 in the LMDB 1.0 stub */
	int		v09_major, v09_minor, v09_patch;	/**< C release the 0.9 format and API match */
	int		v10_major, v10_minor, v10_patch;	/**< C release the 1.0 format matches */
} rlmdb_version_info;

	/** @brief Return the version information of the rlmdb library.
	 *
	 * @return A pointer to a static structure, valid for the life of the
	 * process; it must not be modified or freed.
	 */
const rlmdb_version_info *rlmdb_version(void);

	/** @brief Return the version information as one line of text.
	 *
	 * In librlmdb the line is for example "rlmdb 0.0.0 (mdb_version 0.0.0;
	 * format 0.9 = LMDB 0.9.37; format 1.0 = LMDB 1.0.3)", and
	 * #mdb_version() returns the same string. In the stubs the line has
	 * "mdb_version 0.9.85" and "mdb_version 1.0.85", and #mdb_version()
	 * returns LMDB's form, "LMDB 0.9.85: (rlmdb 0.0.0)".
	 *
	 * The line is meant for logs and bug reports. Programs read the
	 * version numbers from #rlmdb_version() instead of parsing it.
	 *
	 * The opt-in features of the library come last, as
	 * "; features: a b* c!". Each name is followed by '*' if it is on by
	 * default and by '!' if it is fixed. A library without features
	 * leaves this part out. Programs use #rlmdb_features() instead.
	 * @return A static string, valid for the life of the process; it must not
	 * be modified or freed.
	 */
const char *rlmdb_version_string(void);
/**	@} */

/** @defgroup rlmdb_format Data-file formats
 *	@{
 */
	/** No format: none requested, or no data file */
#define RLMDB_FORMAT_UNKNOWN	0
	/** The LMDB 0.9 data file (MDB_DATA_VERSION 1) */
#define RLMDB_FORMAT_09	9
	/** The LMDB 1.0 data file (MDB_DATA_VERSION 3) */
#define RLMDB_FORMAT_10	10

	/** @brief Set the data-file format of an environment.
	 *
	 * A new data file is created in this format. An existing one must
	 * have it, else #mdb_env_open() fails with #MDB_VERSION_MISMATCH.
	 * This function may only be called after #mdb_env_create() and before
	 * #mdb_env_open().
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[in] format #RLMDB_FORMAT_09 or #RLMDB_FORMAT_10, or
	 * #RLMDB_FORMAT_UNKNOWN to remove the request again.
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>EINVAL - an invalid format was specified, or the environment is
	 *	already open.
	 * </ul>
	 */
int rlmdb_env_set_format(MDB_env *env, unsigned format);

	/** @brief Get the data-file format of an environment.
	 *
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[out] format The format of the open environment
	 * (#RLMDB_FORMAT_09 or #RLMDB_FORMAT_10); before #mdb_env_open() the
	 * one requested with #rlmdb_env_set_format(), or #RLMDB_FORMAT_UNKNOWN.
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>EINVAL - an invalid parameter was specified.
	 * </ul>
	 */
int rlmdb_env_get_format(MDB_env *env, unsigned *format);

	/** @brief Tell the data-file format of an environment without opening it.
	 *
	 * Reads the magic and version of the first meta page of the data file.
	 * The lock file is not touched and the file is not validated beyond
	 * that: opening it may still fail.
	 * @param[in] path The directory of the environment, or with
	 * #MDB_NOSUBDIR its data file, as given to #mdb_env_open()
	 * @param[in] flags #MDB_NOSUBDIR or 0; other flags are ignored
	 * @param[out] format #RLMDB_FORMAT_09 or #RLMDB_FORMAT_10, or
	 * #RLMDB_FORMAT_UNKNOWN if there is no data file or it is empty (opening
	 * creates a new environment). Not changed on failure.
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>#MDB_INVALID - the file is not an LMDB data file.
	 *	<li>#MDB_VERSION_MISMATCH - the file has an LMDB data version
	 *	rlmdb does not handle (version 2, from prerelease builds of
	 *	lmdb-js).
	 *	<li>EACCES - the file cannot be read; other errno values likewise.
	 *	<li>EINVAL - an invalid parameter was specified.
	 * </ul>
	 */
int rlmdb_sniff_format(const char *path, unsigned flags, unsigned *format);

	/** @brief Set the format of new environments of this process.
	 *
	 * Used by #mdb_env_open() for a new data file when no format was
	 * requested with #rlmdb_env_set_format(). It takes precedence over the
	 * RLMDB_DEFAULT_FORMAT environment variable. Existing files keep their
	 * format. The setting is process-wide and may be changed at any time.
	 * It applies to environments opened afterwards.
	 * @param[in] format #RLMDB_FORMAT_09 or #RLMDB_FORMAT_10, or
	 * #RLMDB_FORMAT_UNKNOWN to remove the process default.
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>EINVAL - an invalid format was specified.
	 * </ul>
	 */
int rlmdb_set_default_format(unsigned format);

	/** @brief Set the size of DB pages in bytes (LMDB 1.0).
	 *
	 * The same as LMDB 1.0's mdb_env_set_pagesize(), under rlmdb's prefix.
	 * It is for programs that compile against LMDB 0.9's lmdb.h, which
	 * lacks it.
	 *
	 * The size defaults to the OS page size. It only applies to a new
	 * LMDB 1.0 environment: an existing one keeps the page size recorded
	 * in its file. LMDB 0.9 has no such setting. #mdb_env_open() fails
	 * with EINVAL if the environment turns out to be an LMDB 0.9 one, so
	 * request #RLMDB_FORMAT_10 too.
	 *
	 * This function may only be called after #mdb_env_create() and before
	 * #mdb_env_open().
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[in] size A power of two from 256 to 65536
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>EINVAL - an invalid size was specified, or the environment is
	 *	already open.
	 * </ul>
	 */
int rlmdb_env_set_pagesize(MDB_env *env, unsigned size);
/**	@} */

/** @defgroup rlmdb_errors Return codes
 *	rlmdb's own return codes, from -30600 downwards. -30600 to -30699 are
 *	reserved for them, and LMDB's are -30799 to -30769. #mdb_strerror()
 *	knows their texts.
 *	@{
 */
	/** A feature name this library does not know */
#define RLMDB_UNKNOWN_FEATURE	(-30600)
	/** A fixed feature cannot be disabled */
#define RLMDB_FEATURE_IS_FIXED	(-30601)
/**	@} */

/** @defgroup rlmdb_features Opt-in features
 *	See @ref rlmdb_feature_sec.
 *	@{
 */
	/** Known, off unless enabled */
#define RLMDB_FEATURE_OFF	0
	/** Known, on unless disabled */
#define RLMDB_FEATURE_ON	1
	/** Known and always on: it cannot be disabled */
#define RLMDB_FEATURE_FIXED	2

	/** @brief Return the names of the features this library knows.
	 *
	 * @return A static array of static strings, ending with NULL, valid
	 * for the life of the process; it must not be modified or freed.
	 */
const char *const *rlmdb_features(void);

	/** @brief Get the default state of a feature in this library.
	 *
	 * @param[in] name The name of the feature
	 * @param[out] state #RLMDB_FEATURE_OFF, #RLMDB_FEATURE_ON or
	 * #RLMDB_FEATURE_FIXED. Not changed on failure.
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>#RLMDB_UNKNOWN_FEATURE - the library does not know the name.
	 *	<li>EINVAL - an invalid parameter was specified.
	 * </ul>
	 */
int rlmdb_feature_default(const char *name, int *state);

	/** @brief Enable a feature of an environment.
	 *
	 * The feature is on in the environment whatever RLMDB_FEATURES says.
	 * This replaces an earlier #rlmdb_env_disable_feature() of it. Enabling
	 * a fixed feature does nothing. This function may only be called after
	 * #mdb_env_create() and before #mdb_env_open().
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[in] name The name of the feature
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>#RLMDB_UNKNOWN_FEATURE - the library does not know the name.
	 *	<li>EINVAL - an invalid parameter was specified, or the environment
	 *	is already open.
	 * </ul>
	 */
int rlmdb_env_enable_feature(MDB_env *env, const char *name);

	/** @brief Disable a feature of an environment.
	 *
	 * The feature is off in the environment whatever RLMDB_FEATURES says.
	 * This replaces an earlier #rlmdb_env_enable_feature() of it. This
	 * function may only be called after #mdb_env_create() and before
	 * #mdb_env_open().
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[in] name The name of the feature
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>#RLMDB_UNKNOWN_FEATURE - the library does not know the name.
	 *	<li>#RLMDB_FEATURE_IS_FIXED - the feature cannot be disabled.
	 *	<li>EINVAL - an invalid parameter was specified, or the environment
	 *	is already open.
	 * </ul>
	 */
int rlmdb_env_disable_feature(MDB_env *env, const char *name);

	/** @brief Tell whether a feature of an environment is on.
	 *
	 * May be called at any time. After #mdb_env_open() it reports the
	 * state that the open settled on. Before it, it reports what the
	 * defaults and the program's requests give, because RLMDB_FEATURES is
	 * read at the open.
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[in] name The name of the feature
	 * @param[out] enabled 1 if the feature is on, else 0. Not changed on
	 * failure.
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>#RLMDB_UNKNOWN_FEATURE - the library does not know the name.
	 *	<li>EINVAL - an invalid parameter was specified.
	 * </ul>
	 */
int rlmdb_env_feature_enabled(MDB_env *env, const char *name, int *enabled);

	/** @brief Set whether an environment reads rlmdb's environment variables.
	 *
	 * A new handle reads them when it is opened (@ref rlmdb_environ_sec).
	 * A program that configures rlmdb itself can turn that off.
	 * RLMDB_IGNORE_ENV turns them off whatever this says. This function
	 * may only be called after #mdb_env_create() and before
	 * #mdb_env_open().
	 * @param[in] env An environment handle returned by #mdb_env_create()
	 * @param[in] on 0 to read none of them, anything else to read them
	 * @return A non-zero error value on failure and 0 on success. Some
	 * possible errors are:
	 * <ul>
	 *	<li>EINVAL - an invalid parameter was specified, or the environment
	 *	is already open.
	 * </ul>
	 */
int rlmdb_env_read_environment(MDB_env *env, int on);
/**	@} */
/**	@} */

#ifdef __cplusplus
}
#endif

#endif /* _RLMDB_H_ */
