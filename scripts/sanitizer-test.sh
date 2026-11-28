#!/bin/sh
# Run the tests of the C API (rlmdb-capi) under AddressSanitizer and
# ThreadSanitizer in the Linux container: the nightly CI's sanitizer jobs
# (.github/workflows/nightly.yml), and the command that reproduces a
# failure there.
#
# Usage: scripts/sanitizer-test.sh [address] [thread] [-- <cargo test args>]
#   default: address, then thread, each with
#     cargo test -p rlmdb-capi --no-fail-fast --tests
#   after --: other target selections and test arguments instead of
#   --tests, for example
#     scripts/sanitizer-test.sh thread -- --test capi_misuse
#     scripts/sanitizer-test.sh address -- --test capi_write -- capi_write_rust
#
# Each run is a scripts/linux-test.sh run with LINUX_TEST_SANITIZER (its
# header says how: a pinned nightly toolchain, -Zbuild-std, the sanitizer
# runtime linked into the C test programs, the reports collected from
# every process). The Rust code of every artifact and test is
# instrumented, the C code of the test programs and of the C LMDB oracle is
# not. A run fails on a failing test and on any sanitizer report, also one
# of a child process whose failure a test accepts. The container holds the
# run to 2 GB, as for every test (LINUX_TEST_MEMORY), and the script prints
# its peak at the end. --tests leaves out the documentation tests (Rust
# only, no C programs).
#
# Every step runs even if an earlier one failed; a PASS/FAIL summary per
# sanitizer is printed at the end, and the exit status is 1 if any failed.
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
sanitizers=
while [ $# -gt 0 ]; do
  case $1 in
    address|thread) sanitizers="$sanitizers $1" ;;
    --) shift; break ;;
    -h|--help) sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "sanitizer-test.sh: unknown argument: $1 (address, thread, or -- before cargo's)" >&2; exit 2 ;;
  esac
  shift
done
[ -n "$sanitizers" ] || sanitizers="address thread"
[ $# -gt 0 ] || set -- --tests

summary=""
failed=0
for san in $sanitizers; do
  echo
  echo "==> $san: cargo test -p rlmdb-capi --no-fail-fast $*"
  start=$(date +%s)
  if LINUX_TEST_SANITIZER=$san "$here/scripts/linux-test.sh" test -p rlmdb-capi --no-fail-fast "$@"; then
    result=PASS
  else
    result=FAIL
    failed=1
  fi
  secs=$(($(date +%s) - start))
  summary="$summary$(printf '%-6s %-10s %5ss' "$result" "$san" "$secs")
"
done

echo
echo "==> Summary"
printf '%s' "$summary"
exit "$failed"
