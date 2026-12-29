#!/usr/bin/env bash
# Pilot runner for the CLI task-edit journey (HDB-265).
#
# The pilot suites are the accredited ones already used by the
# impact selector and the pipeline pilot subset:
#   cargo test --offline -p hodei-boards
#     --test task_edit_command --test task_content_edit --test cli
#
# Why this script exists: crates/hodei-boards/build.rs watches the
# checkout root (cargo:rerun-if-changed=<root>) so that any source,
# index or HEAD change refreshes the embedded build identity
# (revision plus -dirty suffix). With the default internal target
# directory (<root>/target), every cargo invocation writes inside
# the watched tree, so cargo declares hodei-boards Dirty and
# recompiles it on every run even when nothing changed. Pointing
# CARGO_TARGET_DIR outside the checkout removes that self-trigger
# without touching the identity semantics: the root watch, the
# HEAD/index/ref watches and the -dirty contract stay as they are.
#
# Isolation: the external target directory is namespaced by
# checkout (hash of the absolute checkout path), toolchain
# (rustc --version), profile label, normalized features and
# lockfile digest, so artifacts built under one key are never
# reused for another. On any doubt (unknown toolchain, missing
# lockfile, target base inside the checkout) the script either
# uses an "unknown" namespace segment or refuses to run; it never
# falls back to the internal or machine-shared target directory.
#
# Environment, process-local only (never persisted): this script
# exports GIT_OPTIONAL_LOCKS=0 so the git probes inside build.rs
# cannot refresh/write the index between runs, which would also
# trip the watched index path. It also disables the rustc wrapper
# (CARGO_BUILD_RUSTC_WRAPPER=""), matching scripts/impact_bench.py,
# so the machine-global sccache/shared target cannot distort the
# reuse signal. Neither variable leaks past this process.
#
# Each repetition is split honestly in two phases:
#   cargo phase: `cargo test --no-run` (freshness check plus any
#     compilation). A `Compiling hodei-boards` line here means the
#     rep recompiled Boards and fails the run.
#   exec phase: the three test binaries are executed directly and
#     timed, with their pass/fail counts parsed from test output.
# Output is JSON lines on stdout: one record per run plus a final
# summary with p50 (median) cargo/exec/total walls for the
# measured reps. Nothing is written inside the checkout (results
# go to stdout; scratch files live in a mktemp directory).
#
# Usage:
#   sondas/piloto.sh [--reps N] [--preheat N] [--features a,b]
#                    [--release] [--repo DIR] [--target-base DIR]
#   sondas/piloto.sh --resolve-target-dir [same options]
#       Prints the isolated target directory for the given axes
#       and exits without building (isolation evidence).
# Environment overrides: HDB265_TARGET_BASE, RUSTC.

set -uo pipefail

REPS=3
PREHEAT=1
FEATURES=""
RELEASE_FLAG=""
PROFILE_LABEL="test"
REPO_DIR=""
TARGET_BASE="${HDB265_TARGET_BASE:-}"
RESOLVE_ONLY=0

usage() {
    echo "usage: sondas/piloto.sh [--reps N] [--preheat N] [--features a,b] [--release] [--repo DIR] [--target-base DIR] [--resolve-target-dir]" >&2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --reps) REPS="${2:?missing value for --reps}"; shift 2 ;;
        --preheat) PREHEAT="${2:?missing value for --preheat}"; shift 2 ;;
        --features) FEATURES="${2:?missing value for --features}"; shift 2 ;;
        --release) RELEASE_FLAG="--release"; PROFILE_LABEL="release"; shift ;;
        --repo) REPO_DIR="${2:?missing value for --repo}"; shift 2 ;;
        --target-base) TARGET_BASE="${2:?missing value for --target-base}"; shift 2 ;;
        --resolve-target-dir) RESOLVE_ONLY=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "piloto.sh: unknown argument: $1" >&2; usage; exit 2 ;;
    esac
done

case "$REPS" in (*[!0-9]*|"") echo "piloto.sh: --reps must be a non-negative integer" >&2; exit 2 ;; esac
case "$PREHEAT" in (*[!0-9]*|"") echo "piloto.sh: --preheat must be a non-negative integer" >&2; exit 2 ;; esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
if [ -z "$REPO_DIR" ]; then
    REPO_DIR="$(dirname "$SCRIPT_DIR")"
fi
REPO_DIR="$(cd "$REPO_DIR" && pwd -P)" || { echo "piloto.sh: repo dir not found" >&2; exit 2; }

# Checkout identity segment: absolute checkout path, hashed, so a
# clone/worktree at another path can never reuse this one's target.
CHECKOUT_PATH="$(git -C "$REPO_DIR" rev-parse --show-toplevel 2>/dev/null || true)"
if [ -z "$CHECKOUT_PATH" ]; then
    CHECKOUT_PATH="$REPO_DIR"
fi
CHECKOUT_KEY="$(printf '%s' "$CHECKOUT_PATH" | sha256sum 2>/dev/null | cut -c1-16)"
[ -n "$CHECKOUT_KEY" ] || CHECKOUT_KEY="unknown"

sanitize_segment() {
    # Keep segments filesystem-safe; empty becomes "unknown" so an
    # undeterminable axis still namespaces instead of colliding.
    local cleaned
    cleaned="$(printf '%s' "${1:-}" | tr -c 'A-Za-z0-9._-' '-' | sed 's/^-*//; s/-*$//')"
    if [ -z "$cleaned" ]; then cleaned="unknown"; fi
    printf '%s' "$cleaned"
}

# Toolchain segment from the rustc this process would invoke.
RUSTC_BIN="${RUSTC:-rustc}"
TOOLCHAIN_RAW="$("$RUSTC_BIN" --version 2>/dev/null | head -n 1 || true)"
TOOLCHAIN_KEY="$(sanitize_segment "${TOOLCHAIN_RAW:-unknown}")"

# Features segment: sorted, de-duplicated; empty means defaults.
FEATURES_KEY="default"
if [ -n "$FEATURES" ]; then
    FEATURES_KEY="$(printf '%s' "$FEATURES" | tr ',' '\n' | sed 's/^ *//; s/ *$//' | grep -v '^$' | sort -u | paste -sd, - || true)"
    [ -n "$FEATURES_KEY" ] || FEATURES_KEY="default"
    FEATURES_KEY="$(sanitize_segment "$FEATURES_KEY")"
fi

# Lockfile segment: digest only (never contents).
LOCKFILE_KEY="missing"
if [ -f "$REPO_DIR/Cargo.lock" ]; then
    LOCKFILE_KEY="$(sha256sum "$REPO_DIR/Cargo.lock" 2>/dev/null | cut -c1-16 || true)"
    [ -n "$LOCKFILE_KEY" ] || LOCKFILE_KEY="missing"
fi

PROFILE_KEY="$(sanitize_segment "$PROFILE_LABEL")"

if [ -z "$TARGET_BASE" ]; then
    TARGET_BASE="${TMPDIR:-/tmp}/hodei-boards-pilot"
fi
TARGET_DIR="$TARGET_BASE/$CHECKOUT_KEY/$TOOLCHAIN_KEY/$PROFILE_KEY/$FEATURES_KEY/$LOCKFILE_KEY"

# Fail safe: the external target must never sit inside the watched
# checkout tree, or the self-trigger this script removes returns.
case "$TARGET_DIR/" in
    "$REPO_DIR"/*)
        echo "piloto.sh: target dir inside checkout refused: $TARGET_DIR" >&2
        exit 2
        ;;
esac

if [ "$RESOLVE_ONLY" = "1" ]; then
    printf '%s\n' "$TARGET_DIR"
    exit 0
fi

# Process-local environment for every cargo/git child of this script.
export GIT_OPTIONAL_LOCKS=0
export CARGO_TARGET_DIR="$TARGET_DIR"
export CARGO_BUILD_RUSTC_WRAPPER=""
# Match the machine-global test thread bound for the direct-exec
# phase (cargo would apply ~/.cargo/config.toml [env] itself).
: "${RUST_TEST_THREADS:=8}"
export RUST_TEST_THREADS

FEATURE_ARGS=()
if [ -n "$FEATURES" ]; then
    FEATURE_ARGS=(--features "$FEATURES")
fi
RELEASE_ARGS=()
if [ -n "$RELEASE_FLAG" ]; then
    RELEASE_ARGS=(--release)
fi

SCRATCH_DIR="$(mktemp -d "${TMPDIR:-/tmp}/hdb265-piloto.XXXXXX")"
trap 'rm -rf "$SCRATCH_DIR"' EXIT
mkdir -p "$TARGET_DIR"

now_s() { date +%s.%N; }

# Prints test binary paths (one per line) from cargo JSON messages.
extract_executables() {
    python3 - "$1" <<'PY'
import json, sys
seen = []
with open(sys.argv[1], encoding="utf-8", errors="replace") as handle:
    for line in handle:
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("reason") != "compiler-artifact":
            continue
        exe = msg.get("executable")
        target = msg.get("target") or {}
        if exe and target.get("name") in (
            "task_edit_command", "task_content_edit", "cli",
        ) and exe not in seen:
            seen.append(exe)
            print(exe)
PY
}

run_rep() {
    # $1 = kind (preheat|measured), $2 = index within that kind
    local kind="$1" index="$2"
    local cargo_json="$SCRATCH_DIR/cargo-$kind-$index.json"
    local cargo_err="$SCRATCH_DIR/cargo-$kind-$index.err"
    local exec_out="$SCRATCH_DIR/exec-$kind-$index.out"

    local cargo_start cargo_wall cargo_exit
    cargo_start="$(now_s)"
    cargo test --offline -p hodei-boards \
        --test task_edit_command --test task_content_edit --test cli \
        "${RELEASE_ARGS[@]}" "${FEATURE_ARGS[@]}" \
        --no-run --message-format=json \
        >"$cargo_json" 2>"$cargo_err"
    cargo_exit=$?
    cargo_wall="$(python3 - "$cargo_start" <<'PY'
import sys, time
print(round(time.time() - float(sys.argv[1]), 3))
PY
    )"

    local compiling_boards compiling_total
    compiling_boards="$(grep -cE '^[[:space:]]*Compiling hodei-boards ' "$cargo_err" || true)"
    compiling_total="$(grep -cE '^[[:space:]]*Compiling ' "$cargo_err" || true)"

    local exec_exit=0 exec_wall=0 passed=0 failed=0
    if [ "$cargo_exit" -eq 0 ]; then
        local binaries bin
        binaries="$(extract_executables "$cargo_json")"
        if [ -z "$binaries" ]; then
            echo "piloto.sh: no test executables reported by cargo" >&2
            return 1
        fi
        local exec_start
        exec_start="$(now_s)"
        : >"$exec_out"
        while IFS= read -r bin; do
            if ! "$bin" >>"$exec_out" 2>&1; then
                exec_exit=1
            fi
        done <<<"$binaries"
        exec_wall="$(python3 - "$exec_start" <<'PY'
import sys, time
print(round(time.time() - float(sys.argv[1]), 3))
PY
        )"
        passed="$(grep -o 'test result: ok\. [0-9]* passed' "$exec_out" | grep -o '[0-9]*' | paste -sd+ - | python3 -c 'import sys; print(sum(int(x) for x in sys.stdin.read().replace(chr(43), " ").split() or [0]))' 2>/dev/null || echo 0)"
        failed="$(grep -oE '[0-9]+ failed' "$exec_out" | grep -o '[0-9]*' | paste -sd+ - | python3 -c 'import sys; print(sum(int(x) for x in sys.stdin.read().replace(chr(43), " ").split() or [0]))' 2>/dev/null || echo 0)"
    fi

    python3 - "$kind" "$index" "$cargo_exit" "$cargo_wall" \
        "$compiling_boards" "$compiling_total" "$exec_exit" "$exec_wall" \
        "$passed" "$failed" "$TARGET_DIR" "$CHECKOUT_KEY" "$TOOLCHAIN_KEY" \
        "$PROFILE_KEY" "$FEATURES_KEY" "$LOCKFILE_KEY" <<'PY'
import json, sys
vals = sys.argv[1:]
record = {
    "kind": vals[0],
    "index": int(vals[1]),
    "cargoExit": int(vals[2]),
    "cargoWallS": float(vals[3]),
    "compilingHodeiBoards": int(vals[4]),
    "compilingTotal": int(vals[5]),
    "execExit": int(vals[6]),
    "execWallS": float(vals[7]),
    "passed": int(vals[8]),
    "failed": int(vals[9]),
    "targetDir": vals[10],
    "checkoutKey": vals[11],
    "toolchainKey": vals[12],
    "profileKey": vals[13],
    "featuresKey": vals[14],
    "lockfileKey": vals[15],
}
record["totalWallS"] = round(record["cargoWallS"] + record["execWallS"], 3)
print(json.dumps(record))
PY
}

RECORDS="$SCRATCH_DIR/records.jsonl"
: >"$RECORDS"
FAIL=0

rep_index=1
while [ "$rep_index" -le "$PREHEAT" ]; do
    if ! run_rep preheat "$rep_index" >>"$RECORDS"; then
        echo "piloto.sh: preheat rep $rep_index failed to produce executables" >&2
        FAIL=1; break
    fi
    rep_index=$((rep_index + 1))
done

if [ "$FAIL" -eq 0 ]; then
    rep_index=1
    while [ "$rep_index" -le "$REPS" ]; do
        if ! run_rep measured "$rep_index" >>"$RECORDS"; then
            echo "piloto.sh: measured rep $rep_index failed to produce executables" >&2
            FAIL=1; break
        fi
        rep_index=$((rep_index + 1))
    done
fi

# Fail-safe verdict: any cargo/exec failure, or any measured rep
# that recompiled hodei-boards, fails the run. Nothing is averaged
# away; the per-rep records stay on stdout for inspection.
python3 - "$RECORDS" "$FAIL" <<'PY'
import json, statistics, sys
records = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8") if line.strip()]
for record in records:
    print(json.dumps(record))
measured = [r for r in records if r["kind"] == "measured"]
def p50(rows, key):
    return round(statistics.median(r[key] for r in rows), 3) if rows else None
no_recompile = bool(measured) and all(r["compilingHodeiBoards"] == 0 for r in measured)
ok = (
    sys.argv[2] == "0"
    and bool(measured)
    and all(r["cargoExit"] == 0 and r["execExit"] == 0 for r in records)
    and all(r["failed"] == 0 for r in records)
    and no_recompile
)
summary = {
    "summary": {
        "preheatReps": sum(1 for r in records if r["kind"] == "preheat"),
        "measuredReps": len(measured),
        "p50CargoWallS": p50(measured, "cargoWallS"),
        "p50ExecWallS": p50(measured, "execWallS"),
        "p50TotalWallS": p50(measured, "totalWallS"),
        "cargoWallsS": [r["cargoWallS"] for r in measured],
        "execWallsS": [r["execWallS"] for r in measured],
        "totalWallsS": [r["totalWallS"] for r in measured],
        "compilingHodeiBoards": [r["compilingHodeiBoards"] for r in measured],
        "compilingTotal": [r["compilingTotal"] for r in measured],
        "passedPerRep": [r["passed"] for r in measured],
        "failedPerRep": [r["failed"] for r in measured],
        "allMeasuredNoRecompile": no_recompile,
        "ok": bool(ok),
    }
}
print(json.dumps(summary))
sys.exit(0 if ok else 1)
PY
