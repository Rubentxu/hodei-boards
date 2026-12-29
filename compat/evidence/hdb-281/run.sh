#!/usr/bin/env bash
# HDB-281 (KUBE-19) end-to-end evidence for the explicit team server.
#
# Builds the binary, mints a throwaway loopback certificate, serves
# a copied fixture project over HTTPS with synthetic identities,
# and checks both acceptance criteria through the real process:
#   AC1 two identities see only permitted records on the hosted
#       API and the browser API, with one shared audit trail;
#   AC2 missing keys, invalid tokens and cross-account access fail
#       closed (no local-browser fallback, no plain HTTP).
# No real secret exists: tokens below are synthetic labels whose
# SHA-256 digests are all the server ever sees. Loopback only.
set -u

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT" || exit 1

echo "== versions =="
echo "openssl: $(openssl version)"
echo "curl: $(curl --version | head -n 1)"
cargo build --offline -p hodei-boards >/dev/null 2>&1 \
  || { echo "FAIL build"; exit 1; }
TARGET_DIR="$(cargo metadata --offline --format-version 1 --no-deps 2>/dev/null \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BIN="$TARGET_DIR/debug/hodei-boards"
[ -x "$BIN" ] || { echo "FAIL binary missing at $BIN"; exit 1; }
"$BIN" --version

WORK="$(mktemp -d)"
SERVER_PID=""
cleanup() {
  [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
  rm -rf "$WORK"
}
trap cleanup EXIT

cp -R compat/fixtures/hdb16-populated "$WORK/project"

cat > "$WORK/policy.cedar" <<'POLICY'
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
POLICY

ALICE_TOKEN="alice-team-token-synthetic"
BOB_TOKEN="bob-team-token-synthetic"
CAROL_TOKEN="carol-team-token-synthetic"
ADMIN_TOKEN="admin-team-token-synthetic"
digest() { printf '%s' "$1" | openssl dgst -sha256 -r | cut -d' ' -f1; }
{
  printf 'hrn:hodei:iam:global:acme:User/alice\tacme\tuser\t%s\n' "$(digest "$ALICE_TOKEN")"
  printf 'hrn:hodei:iam:global:acme:User/bob\tacme\tuser\t%s\n' "$(digest "$BOB_TOKEN")"
  printf 'hrn:hodei:iam:global:other:User/carol\tother\tuser\t%s\n' "$(digest "$CAROL_TOKEN")"
  printf 'hrn:hodei:iam:global:acme:ServiceAccount/admin\tacme\tadmin\t%s\n' "$(digest "$ADMIN_TOKEN")"
} > "$WORK/identities.tsv"

openssl req -x509 -newkey rsa:2048 -keyout "$WORK/key.pem" -out "$WORK/cert.pem" \
  -days 3650 -nodes -subj "/CN=127.0.0.1" \
  -addext "subjectAltName=IP:127.0.0.1" \
  -addext "basicConstraints=critical,CA:FALSE" \
  -addext "keyUsage=critical,digitalSignature,keyEncipherment" \
  -addext "extendedKeyUsage=serverAuth" >/dev/null 2>&1 \
  || { echo "FAIL openssl cert mint"; exit 1; }

free_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}
PORT="$(free_port)"; ADMIN_PORT="$(free_port)"
BASE="https://127.0.0.1:$PORT"
ADMIN="http://127.0.0.1:$ADMIN_PORT"

ARGS=(
  serve-team
  --host 127.0.0.1 --port "$PORT"
  --admin-host 127.0.0.1 --admin-port "$ADMIN_PORT"
  --project "$WORK/project"
  --account acme --source src-main --project-id proj-main
  --policy "$WORK/policy.cedar" --policy-revision hdb281-e2e-1
  --identities "$WORK/identities.tsv"
  --tls-cert "$WORK/cert.pem" --tls-key "$WORK/key.pem"
  --audit-file "$WORK/audit.jsonl"
)
"$BIN" "${ARGS[@]}" > "$WORK/server.out" 2> "$WORK/server.err" &
SERVER_PID=$!

FAILURES=0
check() { # check <label> <expected-substring-or-code> <actual>
  if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1 (want [$2] got [$3])"; FAILURES=$((FAILURES+1)); fi
}
contains() { # contains <label> <haystack> <needle> <want:yes|no>
  case "$2" in *"$3"*) got=yes;; *) got=no;; esac
  check "$1" "$4" "$got"
}
status_of() { # status_of <curl args...> -> http code
  curl -sk -o "$WORK/last-body" -w '%{http_code}' "$@"
}

# Readiness: TLS healthz answers before any credential check list.
for _ in $(seq 1 50); do
  code="$(status_of "$BASE/healthz")"
  [ "$code" = "200" ] && break
  sleep 0.2
done
check "AC1 healthz over TLS without credentials" "200" "$code"
contains "AC1 server banner names revision" "$(cat "$WORK/server.out")" "policyRevision=hdb281-e2e-1" "yes"

echo "== AC1 hosted API =="
code="$(status_of -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/sources/acme/src-main/tasks")"
check "AC1 alice hosted list status" "200" "$code"
body="$(cat "$WORK/last-body")"
contains "AC1 alice hosted sees TASK-1" "$body" "TASK-1" "yes"
contains "AC1 alice hosted sees Alpha" "$body" "Alpha" "yes"
contains "AC1 alice hosted cannot see Beta" "$body" "Beta" "no"

code="$(status_of -H "Authorization: Bearer $BOB_TOKEN" "$BASE/sources/acme/src-main/tasks")"
check "AC1 bob hosted list status" "200" "$code"
body="$(cat "$WORK/last-body")"
contains "AC1 bob hosted sees TASK-2" "$body" "TASK-2" "yes"
contains "AC1 bob hosted cannot see TASK-1" "$body" "TASK-1" "no"
contains "AC1 bob hosted cannot see Alpha" "$body" "Alpha" "no"

echo "== AC1 browser API (same authorization) =="
code="$(status_of -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/tasks")"
check "AC1 alice browser list status" "200" "$code"
body="$(cat "$WORK/last-body")"
contains "AC1 alice browser sees Alpha" "$body" "Alpha" "yes"
contains "AC1 alice browser cannot see Beta" "$body" "Beta" "no"

code="$(status_of -H "Authorization: Bearer $BOB_TOKEN" "$BASE/api/tasks")"
check "AC1 bob browser list status" "200" "$code"
body="$(cat "$WORK/last-body")"
contains "AC1 bob browser sees Beta" "$body" "Beta" "yes"
contains "AC1 bob browser cannot see Alpha" "$body" "Alpha" "no"

code="$(status_of -H "Authorization: Bearer $BOB_TOKEN" "$BASE/api/tasks/TASK-1")"
body="$(cat "$WORK/last-body")"
if [ "$code" != "200" ]; then echo "PASS AC1 bob browser single TASK-1 refused ($code)"; else echo "FAIL AC1 bob browser single TASK-1 status=$code"; FAILURES=$((FAILURES+1)); fi
contains "AC1 bob browser single leaks no Alpha" "$body" "Alpha" "no"

echo "== AC2 negatives (fail closed, no local fallback) =="
code="$(status_of "$BASE/api/tasks")"
check "AC2 browser without token" "401" "$code"
code="$(status_of "$BASE/sources/acme/src-main/tasks")"
check "AC2 hosted without token" "401" "$code"
code="$(status_of -H "Authorization: Bearer mallory-forged" "$BASE/sources/acme/src-main/tasks")"
check "AC2 hosted invalid token" "401" "$code"
code="$(status_of -H "Authorization: Bearer $CAROL_TOKEN" "$BASE/sources/acme/src-main/tasks")"
check "AC2 carol cross-account hosted" "403" "$code"
code="$(status_of -H "Authorization: Bearer $CAROL_TOKEN" "$BASE/api/tasks")"
check "AC2 carol cross-account browser" "404" "$code"
code="$(status_of -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/tasks")"
check "AC2 admin token is not a user" "401" "$code"
# Plain HTTP against the TLS port must not answer as HTTP.
plain="$(curl -s -m 3 -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT/healthz" 2>/dev/null || echo fail)"
if [ "$plain" != "200" ]; then echo "PASS AC2 plain HTTP on TLS port refused ($plain)"; else echo "FAIL AC2 plain HTTP answered 200"; FAILURES=$((FAILURES+1)); fi

echo "== administration separation =="
code="$(status_of "$ADMIN/admin/healthz")"
check "admin healthz on loopback listener" "200" "$code"
code="$(status_of "$ADMIN/admin/diagnostics")"
check "admin diagnostics without token" "401" "$code"
code="$(status_of -H "Authorization: Bearer $ALICE_TOKEN" "$ADMIN/admin/diagnostics")"
check "admin diagnostics rejects user token" "401" "$code"
code="$(status_of -H "Authorization: Bearer $ADMIN_TOKEN" "$ADMIN/admin/diagnostics")"
check "admin diagnostics with admin token" "200" "$code"
body="$(cat "$WORK/last-body")"
contains "admin diagnostics names revision" "$body" "hdb281-e2e-1" "yes"
contains "admin diagnostics leaks no token" "$body" "$ADMIN_TOKEN" "no"
contains "admin diagnostics leaks no subject" "$body" "User/alice" "no"

echo "== shared audit trail =="
sleep 0.3
audit="$(cat "$WORK/audit.jsonl")"
contains "audit records alice" "$audit" "User/alice" "yes"
contains "audit records bob denial" "$audit" '"outcome":"denied"' "yes"
contains "audit records unauthenticated" "$audit" '"actor":"unauthenticated"' "yes"
for token in "$ALICE_TOKEN" "$BOB_TOKEN" "$CAROL_TOKEN" "$ADMIN_TOKEN"; do
  contains "audit carries no raw token" "$audit" "$token" "no"
done

echo "== startup negatives =="
kill "$SERVER_PID" 2>/dev/null; wait "$SERVER_PID" 2>/dev/null; SERVER_PID=""
"$BIN" serve-team --project "$WORK/project" --account acme --source src-main \
  --project-id proj-main --policy "$WORK/policy.cedar" \
  --identities "$WORK/identities.tsv" --tls-cert "$WORK/absent.pem" \
  --tls-key "$WORK/key.pem" >"$WORK/neg.out" 2>"$WORK/neg.err"
neg_code=$?
if [ "$neg_code" != "0" ]; then echo "PASS AC2 missing TLS cert exits nonzero ($neg_code)"; else echo "FAIL AC2 missing TLS cert started"; FAILURES=$((FAILURES+1)); fi
contains "AC2 missing cert reason on stderr" "$(cat "$WORK/neg.err")" "TLS certificate" "yes"
contains "AC2 never listens degraded" "$(cat "$WORK/neg.out")" "listening" "no"

echo "== summary =="
if [ "$FAILURES" = "0" ]; then echo "HDB-281 E2E: PASS (all checks)"; exit 0; fi
echo "HDB-281 E2E: FAIL ($FAILURES checks)"
exit 1
