#!/usr/bin/env bash
# Mutant candidate for the rust-anything pilot: appends a different stderr message.
# Usage: mutant_stderr.sh <oracle-binary> <case args...>
set -u
oracle="$1"
shift
tmp_out="$(mktemp)"
tmp_err="$(mktemp)"
trap 'rm -f "$tmp_out" "$tmp_err"' EXIT
"$oracle" "$@" >"$tmp_out" 2>"$tmp_err"
status=$?
cat "$tmp_out"
cat "$tmp_err" >&2
printf 'error: synthetic stderr mismatch\n' >&2
exit "$status"
