#!/usr/bin/env bash
# Runs `cargo test` exactly as given and, when CORTANA_JUNIT_DIR is set, also writes a JUnit report
# of what ran. The job log and the exit status are cargo's own: the output is only copied on its
# way to the log.
#
#   scripts/ci/cargo-test-junit.sh REPORT_NAME [cargo test arguments...]
#
# `cargo metadata` runs with --locked, so it never rewrites Cargo.lock.
#
# A report that cannot be written (the output did not add up, see scripts/ci/libtest-junit.mjs) fails
# the job even when the tests passed: a qualification run must not lose a test silently.
set -u

report_name=${1:?usage: cargo-test-junit.sh REPORT_NAME [cargo test arguments...]}
shift

if [ -z "${CORTANA_JUNIT_DIR:-}" ]; then
  exec cargo test "$@"
fi

case "$report_name" in
  *[!A-Za-z0-9._-]*) echo "cargo-test-junit: invalid report name" >&2; exit 2 ;;
esac

manifest=()
previous=""
for argument in "$@"; do
  if [ "$previous" = "--manifest-path" ]; then manifest=(--manifest-path "$argument"); fi
  case "$argument" in --manifest-path=*) manifest=("$argument") ;; esac
  previous=$argument
done

mkdir -p "$CORTANA_JUNIT_DIR"
work=$(mktemp -d "${TMPDIR:-/tmp}/cargo-test-junit.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

cargo test "$@" 2>&1 | tee "$work/output.log"
status=${PIPESTATUS[0]}

converted=0
cargo metadata --no-deps --locked --format-version 1 ${manifest[@]+"${manifest[@]}"} > "$work/metadata.json" &&
  node "$(dirname "$0")/libtest-junit.mjs" "$work/output.log" "$work/metadata.json" \
    "$CORTANA_JUNIT_DIR/$report_name.xml" "$PWD" || converted=$?

if [ "$status" -ne 0 ]; then exit "$status"; fi
if [ "$converted" -ne 0 ]; then
  echo "cargo-test-junit: the tests passed but no complete report could be written" >&2
  exit 1
fi
