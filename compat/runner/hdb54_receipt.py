#!/usr/bin/env python3
"""HDB-54 receipt: dossier/capsule promoted-decision link unification.

Runs the focal seam units (`linked_promoted_decision` rejection
reasons in hodei-boards-backlog), the dossier integration tests
(valid promotion links, reused id and active+archived duplicate
never link), the MCP parity test (MCP task view and dossier
capsule agree in the three cases) and the unchanged regression
suites (decisions_questions, context_capsule, mcp_stdio), then
checks `cargo fmt`. Writes compat/evidence/hdb-54/receipt.json
with per-AC verdicts. No case is PASS unless exercised here.

Usage: python3 compat/runner/hdb54_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <repo>/target); TMPDIR chooses where temporary
projects live (keep it outside any Git repository and off a
full /tmp).
"""

import json
import os
import re
import subprocess
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-54" / "receipt.json"

CASES = [
    (
        "decisions::promoted_link_tests::linked_only_for_the_single_matching_promotion",
        "AC1/AC2",
        "seam: valid promotion links; reused id (other task/promotion) is PromotionMismatch; active+archived duplicate is Ambiguous and links nothing",
    ),
    (
        "decisions::promoted_link_tests::unpromoted_and_missing_ids_link_nothing",
        "AC1",
        "seam: no promoted id is NoPromotedId; unknown id is NotFound",
    ),
    (
        "dossier_links_a_valid_promotion_like_the_task_view",
        "AC1/AC3",
        "dossier: valid promotion shows decisionId and the decision; CLI task view shows 'Project decision: decision-1'",
    ),
    (
        "dossier_never_links_a_reused_decision_id",
        "AC2/AC3",
        "dossier: reused id links nothing (pre-fix it showed decision-1); CLI task view reports 'Project decision unavailable'",
    ),
    (
        "dossier_never_links_an_ambiguous_active_and_archived_id",
        "AC2/AC3",
        "dossier: active+archived duplicate id links nothing; CLI task view reports unavailable",
    ),
    (
        "questions_and_decisions_join_chronology_and_tray",
        "AC1",
        "regression: existing dossier questions/decisions chronology and tray stay green unmodified",
    ),
    (
        "mcp_view_and_dossier_capsule_agree_on_promoted_decision_links",
        "AC1/AC2/AC3",
        "parity: MCP task_view and dossier capsule agree in linked, reused-id and duplicate-id cases; task_context_capsule answers in all three",
    ),
    (
        "questions_decisions_and_delete_tools_keep_parity",
        "AC1",
        "regression: MCP questions/decisions tools keep parity (mcp_stdio suite unchanged)",
    ),
    (
        "interrupted_promotion_recovers_and_reused_ids_never_relink_old_answers",
        "AC1/AC2",
        "regression HDB-44: CLI task view promotion/link behaviour unchanged (decisions_questions suite unmodified)",
    ),
]

SUITES = [
    ("backlog_lib_promoted_link", ["cargo", "test", "-p", "hodei-boards-backlog", "--lib", "--", "promoted_link"]),
    ("dossier_work", ["cargo", "test", "-p", "hodei-boards", "--test", "dossier_work"]),
    ("mcp_stdio", ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio"]),
    ("decisions_questions", ["cargo", "test", "-p", "hodei-boards", "--test", "decisions_questions"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    return REPO / "target"


def run_cargo(args, env):
    proc = subprocess.run(
        args, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800
    )
    return proc.returncode, proc.stdout + proc.stderr


def parse_tests(output):
    results = {}
    for line in output.splitlines():
        match = re.match(r"test (\S+) \.\.\. (ok|FAILED)$", line.strip())
        if match:
            results[match.group(1)] = "PASS" if match.group(2) == "ok" else "FAIL"
    return results


def main():
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env["CARGO_TARGET_DIR"] = str(target_dir())

    exit_codes = {}
    seen = {}
    for name, args in SUITES:
        code, output = run_cargo(args, env)
        exit_codes[name] = code
        seen.update(parse_tests(output))
        if code != 0:
            print(f"SUITE {name}: exit {code}")
            print("\n".join(output.splitlines()[-40:]))

    fmt_code, _ = run_cargo(["cargo", "fmt", "--all", "--", "--check"], env)
    exit_codes["cargo_fmt_check"] = fmt_code

    cases = []
    for test_name, ac, title in CASES:
        status = seen.get(test_name, "NOT_RUN")
        cases.append(
            {"id": test_name, "ac": ac, "title": title, "status": status}
        )

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    )
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    )

    receipt = {
        "task": "HDB-54",
        "milestone": "Correctiva de HDB-44 P3: unificar el enlace de decisiones en dossier/capsula con la vista de tarea",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "head": head.stdout.strip(),
        "treeDirtyAtGeneration": bool(dirty.stdout.strip()),
        "targetDir": str(target_dir()),
        "commands": [" ".join(args) for _, args in SUITES]
        + ["cargo fmt --all -- --check"],
        "exitCodes": exit_codes,
        "cases": cases,
        "summary": {
            "pass": sum(1 for c in cases if c["status"] == "PASS"),
            "fail": sum(1 for c in cases if c["status"] == "FAIL"),
            "notRun": sum(1 for c in cases if c["status"] == "NOT_RUN"),
        },
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps(receipt["summary"]))
    print(f"receipt: {EVIDENCE}")
    return 0 if receipt["summary"]["fail"] == 0 and receipt["summary"]["notRun"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
