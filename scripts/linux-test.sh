#!/bin/sh
# Run cargo commands for the Rust workspace inside a Linux (Debian, glibc)
# container. Used to test the Linux lock-file layout (process-shared robust
# pthread mutexes) and 4 KiB pages, which differ from macOS.
#
# Usage: scripts/linux-test.sh [cargo args...]
#   default: test --workspace
# Environment:
#   LINUX_TEST_IMAGE  image to use (default rust:1-bookworm)
#   LINUX_TEST_MEMORY memory limit of the container, swap included, for
#                     docker run --memory and --memory-swap. The default
#                     is 2g. Empty or 0 means no limit.
#
#                     Every test and benchmark must run on a machine with
#                     2 GB of RAM, build included. The default holds the
#                     whole run to that, so a regression shows up here.
#
#                     At the end the script prints the peak memory of the
#                     container, and how many processes the kernel killed
#                     for lack of memory. The peak is memory.peak of
#                     cgroup v2. It includes reclaimable page cache, so
#                     under a limit it approaches the limit whenever much
#                     is written.
#   LINUX_TEST_TMPFS  size of the tmpfs mounted at /tmp in the container.
#                     The default is 1536m. Empty or 0 leaves /tmp on the
#                     VM disk.
#
#                     The contents of the tmpfs are memory of the
#                     container and count against LINUX_TEST_MEMORY. The
#                     size only caps them. Nothing is reserved.
#
#                     1.5 GiB holds the largest scratch data there is, and
#                     leaves 0.5 GiB of a 2 GiB limit to the processes
#                     even when it is full. The largest scratch data are:
#                     - the ls data set of rlmdb-bench, about 1.1 GiB at
#                       the default --n,
#                     - an interop scenario whose file grows to 0.9 GiB,
#                       plus the tests running beside it.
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
# Cross runs (LINUX_TEST_TARGET):
#
# * Toolchain. It runs natively.
# * Image. It is built once and named
#   lmdb-rs-cross-<target>:<recipe checksum>. It adds three things to
#   LINUX_TEST_IMAGE: the GCC cross compilers of the target, the Rust
#   target, and QEMU (qemu-user-static). The cross compilers are gcc- and
#   g++-<arch>-linux-gnu. They also build the C oracle.
# * Build. The output has a target volume of its own. Its name is that of
#   the volume of the checkout, with -<target> appended.
# * Emulation. The test binaries and every program they start run through
#   the binfmt_misc handler of the kernel for the target. Those programs
#   are the C peers, tools and helpers, which are built for the target
#   too. QEMU_LD_PREFIX points the emulator at the target libraries of the
#   cross compiler.
# * Privileges. The container runs privileged, so that it can register
#   that handler itself if the Docker host has none. In CI,
#   docker/setup-qemu-action registers it on the host.
# * Rootless Docker. A rootless daemon on Linux 6.7 or later has a
#   binfmt_misc instance per user namespace, so there a handler registered
#   by another container is not seen. Once any privileged container has
#   mounted such an instance, it stays until the user namespace of the
#   daemon ends. This container and tonistiigi/binfmt are such
#   containers. Every container of that daemon then sees only the
#   handlers of the instance, not those of the VM. The entries of the
#   instance last while some container has it mounted.
# * Rosetta. For that reason the script also registers the amd64 handler
#   of the VM in the instance. That handler is the Rosetta of Lima at
#   /mnt/lima-rosetta, if the VM has it. So linux/amd64 containers of the
#   daemon work while a cross run does. Between runs the instance is empty
#   again, and only a restart of the daemon brings back the handlers of
#   the VM. The script never changes or removes an entry.
# * Robust mutexes. QEMU user mode has no robust futexes: a mutex whose
#   owner died is never marked EOWNERDEAD, in C too.
#   INTEROP_NO_ROBUST_MUTEX tells the interop tests and the capi_misuse
#   test of rlmdb-capi.
# * Partial writes. The write(2) of QEMU checks the whole buffer before
#   writing. A write that runs past a mapping therefore fails with EFAULT
#   and has written nothing, where Linux writes up to the fault.
#   INTEROP_NO_PARTIAL_WRITE tells the interop tests.
# * Speed. Emulation is slow, so run one crate at a time.
#   INTEROP_TIMEOUT_SECS, the limit of the interop tests per program,
#   defaults to 900 s here.
#
# FYI: under Rosetta, the interop tests can hang on a futex with parallel
# test threads. With --test-threads=1 they pass.
#
# /tmp is where tests and benchmarks create their environments. It is a
# tmpfs in the memory of the VM. The alternatives inside the VM are its
# virtual disk, which is an overlay on a disk image, and the virtiofs host
# mount. Neither is a local file system. fsync workloads are therefore
# not meaningful here.
#
# Mounts and volumes:
#
# * The checkout is bind-mounted read-write at /work.
# * Build output goes to a named volume, so that host and container builds
#   never mix. The volume is per checkout: its name carries a checksum of
#   the path of the checkout. Every checkout is mounted at the same /work,
#   so cargo cannot tell their artefacts apart. A shared volume once
#   served stale builds of another worktree.
# * The cargo registry is cached in another named volume.
# * The C reference sources are in the checkout (tests/lmdb-c), so the
#   container needs nothing else from the host.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
image=${LINUX_TEST_IMAGE:-rust:1-bookworm}
tmpfs=${LINUX_TEST_TMPFS-1536m}
case $tmpfs in ""|0) tmpfs_mount= ;; *) tmpfs_mount="--tmpfs /tmp:exec,size=$tmpfs" ;; esac
memory=${LINUX_TEST_MEMORY-2g}
case $memory in ""|0) memory_limit= ;; *) memory_limit="--memory=$memory --memory-swap=$memory" ;; esac
# The docker commands run with a scratch config. The config of the user
# may name a credential helper that is not installed, such as the one of
# Docker Desktop. That config also names the current context, such as the
# one of Colima or Lima. So the address of the daemon is taken from it
# first, unless DOCKER_HOST already says.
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
  # The binfmt_misc instance that the container mounts may be the one of
  # rootless Docker. That instance hides the handlers of the VM from every
  # container of that daemon, see "Cross runs" above. So register the
  # amd64 handler of the VM there too, with the line of the VM's own
  # registration. That handler is the Rosetta of Lima, if the VM has it.
  # Existing entries are left alone, and nothing is removed.
  rosetta=/mnt/lima-rosetta
  register_rosetta=
  if docker run --rm --mount "type=bind,source=$rosetta,target=/r,readonly" \
      "$cross_image" test -x /r/rosetta >/dev/null 2>&1; then
    cross_env="$cross_env --mount type=bind,source=$rosetta,target=$rosetta,readonly"
    rosetta_line=':rosetta:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00:\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:'$rosetta/rosetta:OCF
    register_rosetta="{ [ -e $bf/rosetta ] || printf '%s' '$rosetta_line' > $bf/register ||
      [ -e $bf/rosetta ] || echo 'linux-test.sh: could not register Rosetta' >&2; }"
  fi
  # Another container may register a handler between the test and the
  # write. That is fine: the write fails with EEXIST, and the test then
  # holds.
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
  # Native run. The image has no clippy component, so it is installed on
  # demand.
  set -- sh -c 'case $1 in clippy) rustup component add clippy >/dev/null 2>&1 ;; esac; exec cargo "$@"' sh "$@"
  cmd=
fi
# A checkout that the Docker VM does not share arrives as an empty /work.
# That is a checkout in a directory outside the mounts of the VM. Say so
# instead of failing in cargo.
#
# After the command, report the peak memory of the container and its OOM
# kills. The exit status of the command is kept. The cgroup is the one of
# the container and was created with it (cgroup v2 with a cgroup
# namespace), so the peak covers the whole run.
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
