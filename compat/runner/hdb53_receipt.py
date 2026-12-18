#!/usr/bin/env python3
"""HDB-53 receipt: revision freshness exposure for evidence.

Runs the focal freshness suite (`evidence_freshness`, journeys
over `task evidence list`), the HDB-47 delta suite unchanged,
and the regression suites whose contracts must stay verbatim
(evidence local/hosted, execution receipts, pure core
evidence/execution units), then checks `cargo fmt`. Writes
compat/evidence/hdb-53/receipt.json with per-AC verdicts. No
case is PASS unless exercised here.

Usage: python3 compat/runner/hdb53_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-53 when reachable, else
<repo>/target); TMPDIR chooses where temporary projects live
(keep it outside any Git repository and off a full /tmp).
"""

import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-53" / "receipt.json"

CASES = [
    ("freshness_exposure_and_required_freshness_before_after", "AC1/AC2/AC3", "freshness: default reuse survives renumbering and body-only edit verbatim; descriptive stale-task-revision exposed; --require-freshness degrades to stale-revision and stops accrediting in current; plain report shows the distinction"),
    ("code_change_is_exposed_and_degrades_only_when_freshness_is_required", "AC1/AC2/AC3", "freshness: current code revision exposed (currentCodeRevision); code move exposed as stale-code-revision without degrading by default, and degrades to stale-revision only when freshness is required"),
    ("evidence::tests::freshness_exposure_distinguishes_dimensions_without_degrading", "AC1", "core evidence: task/code freshness dimensions distinguished (current/unknown/stale-task/stale-code/stale) without degrading derivation"),
    ("evidence::tests::required_freshness_degrades_only_accreditation", "AC2/AC3", "core evidence: demanded freshness degrades only verified accreditation; declared/failed keep their meaning; absent demanded provenance fails closed"),
    ("evidence::tests::report_freshness_before_after_and_renumber_reuse", "AC1/AC2", "core evidence: report before/after (exposed vs required freshness), current code revision and required freshness stated, renumbering keeps default reuse"),
    ("evidence::tests::support_view_without_freshness_still_deserializes", "AC1", "core evidence: pre-HDB-53 support views without a freshness field still deserialize as unknown"),
    ("verdicts_stay_distinct_stale_stales_and_delta_runs_only_pending", "AC1/AC2", "regression HDB-47: delta reuse verbatim under the default derivation (evidence_delta suite unchanged)"),
    ("pass_survives_renumbering_but_not_edit_or_delete", "AC1/AC2", "regression HDB-31: renumber keeps verified; edit/delete stale to history"),
    ("moved_revision_keeps_history_and_accredits_nothing_current", "AC2", "regression HDB-35: moved revision keeps execution history, accredits nothing current"),
]

SUITES = [
    ("evidence_freshness", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_freshness"]),
    ("evidence_delta", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_delta"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
    ("execution_receipts", ["cargo", "test", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("core_evidence_execution", ["cargo", "test", "-p", "hodei-boards-core", "--lib", "--", "evidence::", "execution::"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-53"
        if candidate.is_dir():
            return candidate
    return REPO / "target"


def run_cargo(args, env):
    proc = subprocess.run(args, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800)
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
    cases = []
    test_results = {}
    commands = []
    exit_codes = {}

    for name, args in SUITES:
        commands.append(" ".join(args))
        code, out = run_cargo(args, env)
        exit_codes[name] = code
        results = parse_tests(out)
        test_results.update(results)
        cases.append({
            "id": f"{name}_suite",
            "ac": "AC1",
            "title": f"suite {name} green ({len(results)} tests parsed)",
            "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values()) else "FAIL" if results else "NOT_RUN",
        })

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        cases.append({"id": name, "ac": ac, "title": title,
                      "status": test_results.get(name, "NOT_RUN")})

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --all -- --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    acs = {}
    for case in cases:
        for part in case["ac"].split("/"):
            if part.startswith("AC"):
                if part not in acs:
                    acs[part] = case["status"]
                elif acs[part] == "PASS" and case["status"] != "PASS":
                    acs[part] = case["status"]
                elif acs[part] == "NOT_RUN" and case["status"] == "FAIL":
                    acs[part] = "FAIL"
    finished = datetime.now(timezone.utc).isoformat()

    receipt = {
        "task": "HDB-53",
        "milestone": "Correctiva de HDB-47 G1",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "design": {
            "exposed": [
                "EvidenceReport.currentCodeRevision: code revision observed now by the caller context (absent when none observed; never presumed)",
                "EvidenceReport.requiredFreshness: freshness demanded for this derivation (absent by default)",
                "SupportView.freshness: descriptive current|stale-task-revision|stale-code-revision|stale-revision (absent on the wire when unknown; pre-HDB-53 documents still deserialize)",
                "plain report: header code-revision, required-freshness line, per-support freshness= and recorded code-revision=",
            ],
            "optionalEntry": "FreshnessRequirement { taskRevision?, codeRevision? } via derive_support_state_with_freshness / build_report_with_freshness; CLI: task evidence list [--current-code-revision <rev>] [--require-freshness] (demands the observed current task revision and, when supplied, the current code revision)",
            "degradation": "only an otherwise verified (fulfilling) support degrades, to new non-crediting state stale-revision; declared/available/failed/not-run/blocked/not-available/stale keep their precise meaning",
            "defaultUnchanged": "derive_support_state and build_report keep their signatures and states; renumbering/body edits keep criterion identity and default reuse (HDB-31), HDB-47 delta assertions unchanged",
        },
        "limits": [
            "TASK-REVISION: la taskRevision es el hash de los bytes del fichero; no distingue renumerar de editar solo el cuerpo (ambos cambian los bytes). Por defecto ambas reutilizan (HDB-31/HDB-47); con frescura exigida, ambas dejan de acreditar por esa dimensión. La identidad del criterio sigue siendo la semántica HDB-31.",
            "CODE-REVISION CORRIENTE: la observa el llamante (contexto del almacén); la CLI la recibe con --current-code-revision. Ninguna superficie por defecto lee el HEAD de git ni presume una revisión de código.",
            "SUPERFICIES: solo `task evidence list` (CLI) acepta --require-freshness/--current-code-revision. MCP, API local, hosted y dossier conservan la vista por defecto (sin exigir frescura); la frescura descriptiva por taskRevision fluye en todas ellas vía build_report, y el dossier/query semántica ya manejan el estado stale-revision si una vista futura lo exige.",
            "TEMPORALES: TMPDIR y CARGO_TARGET_DIR fuera de /tmp (lab/tmp-hdb53 en esta corrida) porque /tmp estaba al 100%; las suites crean proyectos bajo TMPDIR y los borran.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    overall_fail = any(c["status"] != "PASS" for c in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
