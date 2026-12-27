#!/bin/sh
# HDB-109 deterministic reference harness for the real-agent
# tier in convergence_real_agents.rs. It drives the real
# binary exactly as a production agent runner would have to:
# claim its task as its actor, register verified evidence by
# executing a real command, and (session 2) recover session
# 1's evidence record. It then writes the receipt JSON the
# test contrasts against authoritative re-reads. Marker
# files are never created: they would not accredit anything.
#
# Required environment (exported by the test):
#   HDB109_AGENT_SESSION  1 or 2
#   HDB109_AGENT_ACTOR    session actor identity
#   HDB109_AGENT_TASK     task to reserve
#   HDB109_AGENT_BINARY   absolute path of hodei-boards
#   HDB109_AGENT_RECEIPT  receipt JSON destination
# Session 2 additionally reads:
#   HDB109_AGENT_RECOVER_TASK  task whose evidence to recover
set -eu

fail() {
    echo "hdb109_agent_harness: $1" >&2
    exit 2
}

[ -n "${HDB109_AGENT_SESSION:-}" ] || fail "HDB109_AGENT_SESSION is unset"
[ -n "${HDB109_AGENT_ACTOR:-}" ] || fail "HDB109_AGENT_ACTOR is unset"
[ -n "${HDB109_AGENT_TASK:-}" ] || fail "HDB109_AGENT_TASK is unset"
[ -n "${HDB109_AGENT_BINARY:-}" ] || fail "HDB109_AGENT_BINARY is unset"
[ -n "${HDB109_AGENT_RECEIPT:-}" ] || fail "HDB109_AGENT_RECEIPT is unset"
command -v python3 >/dev/null 2>&1 || fail "python3 is required to parse binary JSON output"

work_dir=$(mktemp -d)
trap 'rm -rf "$work_dir"' EXIT

# Reserve the task as this session's actor.
"$HDB109_AGENT_BINARY" task claim "$HDB109_AGENT_TASK" \
    --actor "$HDB109_AGENT_ACTOR" --ttl 3600 --json \
    > "$work_dir/claim.json"

# Register verified evidence by really executing `true`.
"$HDB109_AGENT_BINARY" task evidence add "$HDB109_AGENT_TASK" \
    --criterion 1 --producer "$HDB109_AGENT_ACTOR" \
    --method "hdb109-reference-harness" --run true --json \
    > "$work_dir/evidence.json"

recovered_id=""
if [ "$HDB109_AGENT_SESSION" = "2" ]; then
    [ -n "${HDB109_AGENT_RECOVER_TASK:-}" ] \
        || fail "HDB109_AGENT_RECOVER_TASK is unset for session 2"
    # Recover session 1's work: list its task evidence and
    # take the first verified support record identity.
    "$HDB109_AGENT_BINARY" task evidence list "$HDB109_AGENT_RECOVER_TASK" \
        --json > "$work_dir/recovered.json"
    recovered_id=$(python3 - "$work_dir/recovered.json" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    report = json.load(handle)
for criterion in report.get("criteria", []):
    if criterion.get("fulfilledByVerifiedSupport") is not True:
        continue
    for support in criterion.get("supports", []):
        if support.get("derivedState") == "verified":
            print(support["record"]["id"])
            raise SystemExit(0)
raise SystemExit("no verified support found to recover")
PY
)
    [ -n "$recovered_id" ] || fail "session 2 recovered no evidence record"
fi

python3 - "$work_dir/claim.json" "$work_dir/evidence.json" \
    "$HDB109_AGENT_RECEIPT" "$HDB109_AGENT_SESSION" \
    "$HDB109_AGENT_ACTOR" "$HDB109_AGENT_TASK" "$recovered_id" <<'PY'
import json, sys

claim_path, evidence_path, receipt_path = sys.argv[1], sys.argv[2], sys.argv[3]
session, actor, task_id, recovered_id = sys.argv[4], sys.argv[5], sys.argv[6], sys.argv[7]
with open(claim_path, encoding="utf-8") as handle:
    claim = json.load(handle)
with open(evidence_path, encoding="utf-8") as handle:
    evidence = json.load(handle)
receipt = {
    "session": int(session),
    "actor": actor,
    "taskId": task_id,
    "generation": claim["generation"],
    "holderSubject": claim["holderSubject"],
    "evidenceRecordId": evidence["id"],
    "criterionHash": evidence["criterionHash"],
}
if recovered_id:
    receipt["recoveredEvidenceRecordId"] = recovered_id
with open(receipt_path, "w", encoding="utf-8") as handle:
    json.dump(receipt, handle, indent=2)
    handle.write("\n")
PY

echo "hdb109_agent_harness: session $HDB109_AGENT_SESSION claimed $HDB109_AGENT_TASK as $HDB109_AGENT_ACTOR"
