#!/bin/sh
# Run cargo commands for the Rust workspace inside a Linux (Debian, glibc)
# container. Used to test the Linux lock-file layout (process-shared robust
# pthread mutexes) and 4 KiB pages, which differ from macOS.
#
# Usage: scripts/linux-test.sh [cargo args...]
#   default: test --workspace
# Environment:
#   LINUX_TEST_IMAGE  image to use (default rust:1-bookworm)
#   LINUX_TEST_MEMORY memory limit of the container, swap included (docker
#                     run --memory and --memory-swap; default 2g; empty or
#                     0 for no limit). Every test and benchmark must run on
#                     a machine with 2 GB of RAM, build included, so the
#                     default holds the whole run to that and a regression
#                     shows up here. At the end the script prints the
#                     container's peak memory (cgroup v2 memory.peak; it
#                     includes reclaimable page cache, so under a limit it
#                     approaches the limit whenever much is written) and how
#                     many processes the kernel killed for lack of memory.
#   LINUX_TEST_TMPFS  size of the tmpfs mounted at /tmp in the container
#                     (default 1536m; empty or 0 leaves /tmp on the VM disk).
#                     Its contents are memory of the container and count
#                     against LINUX_TEST_MEMORY; the size only caps them
#                     (nothing is reserved). 1.5 GiB holds the largest
#                     scratch data there is (rlmdb-bench's ls data set,
#                     about 1.1 GiB at the default --n; an interop scenario
#                     whose file grows to 0.9 GiB, plus the tests running
#                     beside it) and leaves 0.5 GiB of a 2 GiB limit to the
#                     processes even when full.
#   LINUX_TEST_TARGET cross-compile for this Rust target triple and run the
#                     tests under QEMU user emulation, for example
#                     s390x-unknown-linux-gnu (big-endian, 64-bit):
#                       LINUX_TEST_TARGET=s390x-unknown-linux-gnu \
#                         scripts/linux-test.sh test -p rlmdb
#   LINUX_TEST_SANITIZER address or thread: build and run with Rust's
#                     AddressSanitizer or ThreadSanitizer, for the host's
#                     architecture. The usual way in is
#                     scripts/sanitizer-test.sh, which runs the C API tests
#                     this way. Directly:
#                       LINUX_TEST_SANITIZER=address \
#                         scripts/linux-test.sh test -p rlmdb-capi --tests
#
# Sanitizer runs (LINUX_TEST_SANITIZER):
#
# * Toolchain. The sanitizers need a nightly toolchain (-Zsanitizer). They
#   also need -Zbuild-std, so that the standard library is instrumented
#   too: ThreadSanitizer needs every Rust frame instrumented.
# * Image. It is built once and named lmdb-rs-sanitizer:<recipe checksum>.
#   It adds a nightly toolchain with rust-src to LINUX_TEST_IMAGE. The
#   nightly is pinned by date, further down in this script;
#   SANITIZER_TOOLCHAIN names another one to try. The stable toolchain
#   stays for everything else.
# * Build. cargo runs with that nightly (RUSTUP_TOOLCHAIN) and with
#   -Zbuild-std for the host's target (CARGO_UNSTABLE_BUILD_STD,
#   CARGO_BUILD_TARGET). The output goes to a directory of its own in the
#   target volume, target/sanitizer-<name>, so the plain build is kept.
# * Tests. RLMDB_TEST_SANITIZER tells the tests which sanitizer is on. They
#   then link its runtime into the C programs they build against the Rust
#   library (rlmdb-capi/tests/common/mod.rs).
# * Reports. The sanitizers write their reports to files (log_path), not
#   to stderr. After the command, the script prints every report and
#   fails. A report from a child process is seen this way too, also where
#   a test accepts that the child fails.
# * Leak detection is off. The C test programs do not free everything
#   before they exit, like the upstream ones.
# * ThreadSanitizer runs have no seccomp filter. The comment where the
#   option is set says why.
#
# Cross runs (LINUX_TEST_TARGET): the toolchain runs natively; the image
# (built once, named lmdb-rs-cross-<target>:<recipe checksum>) adds the
# target's GCC cross compilers (gcc- and g++-<arch>-linux-gnu, which also
# build the C oracle), the Rust target and QEMU (qemu-user-static) to
# LINUX_TEST_IMAGE, and the build output has a target volume of its own (the
# checkout's name with -<target> appended). The test binaries and every
# program they start (the C peers, tools and helpers, built for the target
# too) run through the kernel's binfmt_misc handler for the target. The
# container runs privileged so that it can register that handler itself if
# the Docker host has none (a rootless daemon on Linux 6.7 or later has a
# binfmt_misc instance per user namespace, so a handler registered by
# another container is not seen); in CI docker/setup-qemu-action registers
# it on the host. Such an instance, once any privileged container (this one,
# tonistiigi/binfmt) has mounted it, stays until the daemon's user namespace
# ends, and every container of that daemon then sees only its handlers, not
# the VM's; its entries last while some container has it mounted. So the
# script also registers the VM's amd64 handler there (Lima's Rosetta at
# /mnt/lima-rosetta, if the VM has it), and linux/amd64 containers of the
# daemon work while a cross run does (between runs the instance is empty
# again; only a daemon restart brings back the VM's handlers). It never
# changes or removes an entry. QEMU_LD_PREFIX points the emulator at the
# cross compiler's target libraries. QEMU user mode has no robust futexes (a
# mutex whose owner died is never marked EOWNERDEAD, in C too), which
# INTEROP_NO_ROBUST_MUTEX tells the interop tests. Its write(2) checks the
# whole buffer before writing, so one that runs past a mapping fails with
# EFAULT having written nothing, where Linux writes up to the fault
# (INTEROP_NO_PARTIAL_WRITE). Emulation is slow: run
# one crate at a time; INTEROP_TIMEOUT_SECS, the interop tests' limit per
# program, defaults to 900 s here.
#
# FYI: under Rosetta, the interop tests can hang on a futex with parallel
# test threads; --test-threads=1 passes.
#
# /tmp, where tests and benchmarks create their environments, is a tmpfs in
# the VM's memory: the alternatives inside the VM are its virtual disk
# (overlay on a disk image) or the virtiofs host mount, and neither is a
# local file system. fsync workloads are therefore not meaningful here.
#
# The checkout is bind-mounted read-write at /work; build output goes to a
# named volume so host and container builds never mix, and the cargo
# registry is cached in another named volume. The target volume is per
# checkout (its name carries a checksum of the checkout's path): every
# checkout is mounted at the same /work, so cargo cannot tell their
# artefacts apart and a shared volume served stale builds of another
# worktree. The C reference sources are in the checkout (tests/lmdb-c), so
# the container needs nothing else from the host.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
image=${LINUX_TEST_IMAGE:-rust:1-bookworm}
tmpfs=${LINUX_TEST_TMPFS-1536m}
case $tmpfs in ""|0) tmpfs_mount= ;; *) tmpfs_mount="--tmpfs /tmp:exec,size=$tmpfs" ;; esac
memory=${LINUX_TEST_MEMORY-2g}
case $memory in ""|0) memory_limit= ;; *) memory_limit="--memory=$memory --memory-swap=$memory" ;; esac
# The docker commands run with a scratch config: a credential helper named
# in the user's config (Docker Desktop's) may not be installed. That config
# also names the current context (Colima's, Lima's), so the daemon's
# address is taken from it first, unless DOCKER_HOST already says.
if [ -z "${DOCKER_HOST:-}" ]; then
  host=$(docker context inspect --format '{{(index .Endpoints "docker").Host}}' 2>/dev/null || true)
  case $host in
    unix://*|tcp://*|ssh://*|npipe://*) export DOCKER_HOST=$host ;;
  esac
fi
export DOCKER_CONFIG=${DOCKER_CONFIG:-/tmp/lmdb-rs-dockercfg}
mkdir -p "$DOCKER_CONFIG"
[ -f "$DOCKER_CONFIG/config.json" ] || echo '{}' > "$DOCKER_CONFIG/config.json"
if [ -z "${DOCKER_HOST:-}" ]; then
  for sock in "$HOME/.lima/docker/sock/docker.sock" "$HOME/.colima/default/docker.sock"; do
    if [ -S "$sock" ]; then export DOCKER_HOST="unix://$sock"; break; fi
  done
fi
if [ $# -eq 0 ]; then set -- test --workspace; fi
target_vol="lmdb-rs-target-linux-$(printf '%s' "$here" | cksum | cut -d' ' -f1)"
cross_env=
cmd=cargo
if [ -n "${LINUX_TEST_TARGET:-}" ]; then
  triple=$LINUX_TEST_TARGET
  gnu=$(printf '%s' "$triple" | sed 's/-unknown-/-/')  # s390x-linux-gnu
  tvar=$(printf '%s' "$triple" | tr 'a-z-' 'A-Z_')     # S390X_UNKNOWN_LINUX_GNU
  cvar=$(printf '%s' "$triple" | tr '-' '_')           # s390x_unknown_linux_gnu
  dockerfile=$(printf '%s\n' "FROM $image" \
    "RUN apt-get update && apt-get install -y --no-install-recommends gcc-$gnu g++-$gnu qemu-user-static && rm -rf /var/lib/apt/lists/*" \
    "RUN rustup target add $triple")
  # The tag follows the recipe, so a changed recipe builds a new image.
  cross_image="lmdb-rs-cross-$triple:$(printf '%s' "$dockerfile" | cksum | cut -d' ' -f1)"
  if ! docker image inspect "$cross_image" >/dev/null 2>&1; then
    printf '%s\n' "$dockerfile" | docker build -q -t "$cross_image" - >&2
  fi
  image=$cross_image
  target_vol="$target_vol-$triple"
  # Every word is one -e NAME=value; values have no spaces.
  cross_env="-e CARGO_BUILD_TARGET=$triple
    -e CARGO_TARGET_${tvar}_LINKER=$gnu-gcc
    -e CC_$cvar=$gnu-gcc -e CXX_$cvar=$gnu-g++ -e AR_$cvar=$gnu-ar
    -e CC=$gnu-gcc -e CXX=$gnu-g++ -e AR=$gnu-ar
    -e QEMU_LD_PREFIX=/usr/$gnu -e INTEROP_NO_ROBUST_MUTEX=1 -e INTEROP_NO_PARTIAL_WRITE=1
    -e INTEROP_TIMEOUT_SECS=${INTEROP_TIMEOUT_SECS:-900} --privileged"
  qemu=${gnu%%-*}
  bf=/proc/sys/fs/binfmt_misc
  # The binfmt_misc instance the container mounts may be rootless Docker's
  # own, which hides the VM's handlers from every container of that daemon
  # (see above). So register the VM's amd64 handler (Lima's Rosetta, if the
  # VM has it) there too, with the line of the VM's own registration;
  # existing entries are left alone, nothing is removed.
  rosetta=/mnt/lima-rosetta
  register_rosetta=
  if docker run --rm --mount "type=bind,source=$rosetta,target=/r,readonly" \
      "$cross_image" test -x /r/rosetta >/dev/null 2>&1; then
    cross_env="$cross_env --mount type=bind,source=$rosetta,target=$rosetta,readonly"
    rosetta_line=':rosetta:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00:\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:'$rosetta/rosetta:OCF
    register_rosetta="{ [ -e $bf/rosetta ] || printf '%s' '$rosetta_line' > $bf/register ||
      [ -e $bf/rosetta ] || echo 'linux-test.sh: could not register Rosetta' >&2; }"
  fi
  # A handler that appears between the test and the write (another
  # container registering it) is fine: EEXIST, then the test holds.
  set -- sh -c "{ [ -e $bf/register ] || mount -t binfmt_misc binfmt_misc $bf; } &&
    { [ -e $bf/qemu-$qemu ] || cat /usr/lib/binfmt.d/qemu-$qemu.conf > $bf/register ||
      [ -e $bf/qemu-$qemu ]; } &&
    ${register_rosetta:-:} &&
    exec cargo \"\$@\"" sh "$@"
  cmd=
fi
san_env=
if [ -n "${LINUX_TEST_SANITIZER:-}" ]; then
  san=$LINUX_TEST_SANITIZER
  case $san in
    address) san_opts=ASAN_OPTIONS ;;
    thread) san_opts=TSAN_OPTIONS ;;
    *) echo "linux-test.sh: LINUX_TEST_SANITIZER must be address or thread, not $san" >&2; exit 2 ;;
  esac
  if [ -n "${LINUX_TEST_TARGET:-}" ]; then
    echo "linux-test.sh: LINUX_TEST_SANITIZER and LINUX_TEST_TARGET cannot be combined" >&2
    exit 2
  fi
  # The nightly toolchain of the sanitizer runs. It is pinned, because a
  # newer one may change the flags or find new reports. Moving to a newer
  # one is then a change of its own.
  #
  # The pin is older than the newest nightly on purpose. The nightlies
  # from 2026-10-22 to at least 2026-11-12 build programs that crash at
  # start under ThreadSanitizer on Linux arm64, even a "hello world".
  toolchain=${SANITIZER_TOOLCHAIN:-nightly-2026-10-15}
  dockerfile=$(printf '%s\n' "FROM $image" \
    "RUN rustup toolchain install $toolchain --profile minimal --component rust-src")
  san_image="lmdb-rs-sanitizer:$(printf '%s' "$dockerfile" | cksum | cut -d' ' -f1)"
  if ! docker image inspect "$san_image" >/dev/null 2>&1; then
    printf '%s\n' "$dockerfile" | docker build -q -t "$san_image" - >&2
  fi
  image=$san_image
  arch=$(docker run --rm "$image" uname -m)
  reports=/tmp/sanitizer-reports
  # The settings of the container, one "-e NAME=value" per line. The
  # string is split at spaces, so no value may contain one. That is why
  # CARGO_UNSTABLE_BUILD_STD has a single entry: a list there would be
  # separated by spaces.
  #
  # * allow_addr2line: the image has no llvm-symbolizer. binutils'
  #   addr2line then names the functions and lines in the reports.
  # * CARGO_INCREMENTAL=0 and line tables only: the reports need no more
  #   debug information. This halves the target directory of a run, to
  #   about 2.5 GB.
  san_env="-e RUSTUP_TOOLCHAIN=$toolchain
    -e CARGO_BUILD_TARGET=$arch-unknown-linux-gnu
    -e CARGO_UNSTABLE_BUILD_STD=std
    -e CARGO_TARGET_DIR=/work/target/sanitizer-$san
    -e CARGO_INCREMENTAL=0
    -e CARGO_PROFILE_DEV_DEBUG=line-tables-only
    -e RUSTFLAGS=-Zsanitizer=$san
    -e RLMDB_TEST_SANITIZER=$san
    -e $san_opts=log_path=$reports/report:allow_addr2line=1:detect_leaks=0
    -e LINUX_TEST_REPORTS=$reports"
  # ThreadSanitizer needs the seccomp filter off. Its runtime cannot place
  # its shadow memory in an address space with high mmap randomisation
  # (vm.mmap_rnd_bits above 28, which current kernels have). It then runs
  # the program again with ASLR off. That needs personality(2), which
  # Docker's default seccomp profile refuses ("unable to disable ASLR").
  if [ "$san" = thread ]; then san_env="$san_env --security-opt seccomp=unconfined"; fi
fi
if [ "$cmd" = cargo ]; then
  # Native run: the image has no clippy component; install it on demand.
  set -- sh -c 'case $1 in clippy) rustup component add clippy >/dev/null 2>&1 ;; esac; exec cargo "$@"' sh "$@"
  cmd=
fi
# A checkout the Docker VM does not share (a directory outside its mounts)
# arrives as an empty /work: say so instead of failing in cargo. Then report
# the container's peak memory and OOM kills after the command (its exit
# status is kept). The cgroup is the container's own (cgroup v2 with a
# cgroup namespace), created with it, so the peak covers the whole run.
set -- sh -c 'if ! [ -e /work/Cargo.toml ]; then
    echo "linux-test.sh: the checkout is not visible in the container (/work is empty):" \
      "the Docker VM does not share its directory; run from a directory the VM mounts" >&2
    exit 2
  fi
  if [ -n "${LINUX_TEST_REPORTS:-}" ]; then mkdir -p "$LINUX_TEST_REPORTS"; fi
  "$@"; status=$?
  if [ -n "${LINUX_TEST_REPORTS:-}" ] && [ -d "$LINUX_TEST_REPORTS" ]; then
    n=$(ls "$LINUX_TEST_REPORTS" | wc -l)
    if [ "$n" -gt 0 ]; then
      for f in "$LINUX_TEST_REPORTS"/*; do echo "==> $f" >&2; cat "$f" >&2; done
      echo "linux-test.sh: $n sanitizer report(s), printed above" >&2
      status=1
    fi
  fi
  cg=/sys/fs/cgroup
  if [ -r $cg/memory.peak ]; then
    limit=$(cat $cg/memory.max)
    case $limit in max) limit=none ;; *) limit="$((limit / 1048576)) MiB" ;; esac
    kills=$(sed -n "s/^oom_kill //p" $cg/memory.events)
    echo "linux-test.sh: peak memory $(($(cat $cg/memory.peak) / 1048576)) MiB (limit $limit), OOM kills ${kills:-0}" >&2
  fi
  exit $status' sh "$@"
# shellcheck disable=SC2086  # $tmpfs_mount, $memory_limit, $cross_env, $san_env and $cmd are words or empty
exec docker run --rm -i \
  --ulimit core=0 \
  $memory_limit \
  $tmpfs_mount \
  $cross_env \
  $san_env \
  -v "$here:/work" \
  -v "$target_vol:/work/target" \
  -v lmdb-rs-cargo-registry:/usr/local/cargo/registry \
  -w /work \
  -e CARGO_TERM_COLOR=never \
  "$image" $cmd "$@"
