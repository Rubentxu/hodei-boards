#!/usr/bin/env bash
# Mutant candidate for the rust-anything pilot: mutates a task ID in stdout.
# Usage: mutant_id.sh <oracle-binary> <case args...>
set -u
oracle="$1"
shift
tmp_out="$(mktemp)"
tmp_err="$(mktemp)"
trap 'rm -f "$tmp_out" "$tmp_err"' EXIT
"$oracle" "$@" >"$tmp_out" 2>"$tmp_err"
status=$?
sed 's/TASK-1/TASK-9/g' "$tmp_out"
cat "$tmp_err" >&2
exit "$status"
