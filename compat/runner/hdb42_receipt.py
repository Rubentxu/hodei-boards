#!/usr/bin/env python3
"""HDB-42 (UX-04) receipt: work dossier and interventions.

Runs the new dossier suites (pure core rules and the CLI/API
integration) plus the regression suites this surface touches
(portfolio, planning, work experience, evidence, execution
receipts, ops recovery, hosted authorization/claims/isolation,
semantic query, context capsule, claims and local API), then
drives the built binary end-to-end in one temporary project
(under $TMPDIR when set): the three planes stay distinguished
with the shared capsule verbatim, an external Done stays
visible with no invented acceptance, renumbering keeps
fulfillment while editing files evidence to history, a lost
response reads unknown-result and blocks blind retry until
reconciliation, pause/cancel/adopt stay honestly unavailable
while claim and handoff create nothing new, and the browser
API returns the same authorized view as the CLI with uniform
absence across scopes. Writes compat/evidence/hdb-42/receipt.json
with per-AC verdicts. No case is PASS unless exercised here.

Usage: python3 compat/runner/hdb42_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-42 when reachable, else
<repo>/target); TMPDIR chooses where temporary projects live.
"""

import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-42" / "receipt.json"

CASES = [
    ("dossier::tests::external_done_stays_visible_without_invented_approval", "AC1", "unit: external Done stays visible; no acceptance invented"),
    ("dossier::tests::renumber_keeps_fulfillment_edit_moves_to_history_without_accrediting", "AC2", "unit: renumber keeps, edit stales without accrediting new text"),
    ("dossier::tests::unknown_result_blocks_retry_and_dedupes_interventions", "AC3/AC4", "unit: unknown blocks retry; tray deduplicates by cause+revision"),
    ("dossier::tests::phases_distinguish_solicitud_acuse_and_observed", "AC4", "unit: solicitud registrada / acuse / estado observado phases"),
    ("dossier::tests::foreign_execution_is_withheld_and_expired_lease_is_not_stopped", "AC4/AC6", "unit: foreign execution withheld; expired lease never reads stopped"),
    ("dossier::tests::pause_cancel_adopt_never_offered_by_reference_base", "AC4", "unit: pause/cancel/adopt unavailable in the reference base"),
    ("planes_distinguish_native_observed_evidence_and_capsule_verbatim", "AC1/AC6", "cli: three planes with revisions; capsule verbatim vs context"),
    ("external_done_visible_without_acceptance_or_reopen", "AC1", "cli: Done visible, acceptance absent then observed-external, bytes unchanged"),
    ("renumber_keeps_edit_stales_without_accrediting_and_keeps_review_history", "AC2", "cli: renumber #3 fulfilled; edit stales history with evaluation kept"),
    ("unknown_result_blocks_blind_retry_until_reconcile", "AC3/AC4", "cli: lost response unknown, retry blocked, reconcile resolves, tray stable"),
    ("admitted_phase_is_acuse_not_result", "AC4", "service: admitted-only receipt is acuse, result receipt is observado"),
    ("controls_only_when_adapter_offers_and_handoff_without_reservation", "AC4/AC5", "cli: real controls only; claim unchanged; handoff checkpoint+candidate"),
    ("questions_and_decisions_join_chronology_and_tray", "AC2/AC3", "cli: questions/decisions in chronology; open question in tray"),
    ("api_matches_cli_and_foreign_scope_is_uniform", "AC6", "api/cli: same view modulo clock; foreign scope equals missing"),
    ("missing_task_is_uniform_not_found", "AC6", "cli: missing dossier task is uniform not-found"),
]

SUITES = [
    ("dossier_work", ["cargo", "test", "-p", "hodei-boards", "--test", "dossier_work"]),
    ("dossier_core", ["cargo", "test", "-p", "hodei-boards-core", "dossier::"]),
    ("portfolio_work", ["cargo", "test", "-p", "hodei-boards", "--test", "portfolio_work"]),
    ("planning_work", ["cargo", "test", "-p", "hodei-boards", "--test", "planning_work"]),
    ("work_experience", ["cargo", "test", "-p", "hodei-boards", "--test", "work_experience"]),
    ("planning_hdb11", ["cargo", "test", "-p", "hodei-boards", "--test", "planning"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("execution_receipts", ["cargo", "test", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("claims", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("ops_recovery", ["cargo", "test", "-p", "hodei-boards", "--test", "ops_recovery"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("hosted_claims", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("hosted_isolation", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_isolation"]),
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-42"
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


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def clean_env(extra=None):
    env = {
        key: value
        for key, value in os.environ.items()
        if "FACTORY" not in key.upper() and "ARTIFACT" not in key.upper()
    }
    env.pop("BACKLOG_CWD", None)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    if extra:
        env.update(extra)
    return env


def tmp_root():
    configured = os.environ.get("TMPDIR")
    if configured:
        root = Path(configured)
        root.mkdir(parents=True, exist_ok=True)
        return root
    return Path(tempfile.gettempdir())


FULL_CONFIG = (
    'project_name: "{name}"\ndefault_status: "To Do"\n'
    'statuses: ["To Do", "In Progress", "Done"]\nlabels: []\n'
    'date_format: "yyyy-mm-dd"\nmax_column_width: 20\n'
    'default_editor: "/bin/true"\nauto_open_browser: false\n'
    'default_port: 6420\nbrowser_hostname: "127.0.0.1"\n'
    "remote_operations: false\nauto_commit: false\nfilesystem_only: false\n"
    "bypass_git_hooks: false\ncheck_active_branches: false\n"
    'active_branch_days: 30\ntask_prefix: "TASK"\n'
)


def make_project(tag):
    root = Path(tempfile.mkdtemp(prefix=f"hdb42-{tag}-", dir=str(tmp_root())))
    for rel in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
                "backlog/decisions"]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(FULL_CONFIG.format(name="Dossier Receipt"))
    return root


def write_task(root, status, criteria, extra_body=""):
    lines = "\n".join(
        f"- [ ] #{index + 1} {text}" for index, text in enumerate(criteria)
    )
    path = root / "backlog/tasks/task-1 - Dossier Work.md"
    path.write_text(
        f"---\nid: TASK-1\ntitle: Dossier Work\nstatus: {status}\nassignee:\n"
        f"  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n"
        f"dependencies: []\n---\n\n## Description\n\nBody.\n{extra_body}\n"
        f"## Acceptance Criteria\n<!-- AC:BEGIN -->\n{lines}\n<!-- AC:END -->\n"
    )
    return path


def run_bin(binary, cwd, args, env=None):
    return subprocess.run(
        [str(binary), *args], cwd=str(cwd),
        env=env or clean_env(), capture_output=True, text=True, timeout=120,
    )


def cli_json(binary, cwd, args, env=None):
    proc = run_bin(binary, cwd, args, env=env)
    assert proc.returncode == 0, f"{args} failed: {proc.stdout} {proc.stderr}"
    return json.loads(proc.stdout)


def strip_clock_fields(value):
    if isinstance(value, dict):
        value.pop("issuedAt", None)
        value.pop("checkpointIssuedAt", None)
        for child in value.values():
            strip_clock_fields(child)
    elif isinstance(value, list):
        for child in value:
            strip_clock_fields(child)
    return value


def control_named(view, control_id):
    for entry in view["controls"]:
        if entry["id"] == control_id:
            return entry
    raise AssertionError(f"control {control_id} missing")


def intervention_codes(view):
    return [f"{entry['kind']}:{entry['causeCode']}" for entry in view["interventions"]]


def execution_named(view, request_id):
    for entry in view["observed"]["executions"]:
        if entry["requestId"] == request_id:
            return entry
    raise AssertionError(f"execution {request_id} missing in {view['observed']['executions']}")


class BrowserServer:
    """Ephemeral local API server (the surface that serves work)."""

    def __init__(self, binary, cwd):
        self.port = free_port()
        self.proc = subprocess.Popen(
            [str(binary), "browser", "--port", str(self.port), "--host", "127.0.0.1"],
            cwd=str(cwd), env=clean_env(),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )

    def call(self, method, path, body=None):
        url = f"http://127.0.0.1:{self.port}{path}"
        deadline = time.time() + 60
        last_error = None
        payload = None if body is None else json.dumps(body).encode()
        while time.time() < deadline:
            request = urllib.request.Request(
                url, data=payload, method=method,
                headers={"Content-Type": "application/json"},
            )
            try:
                with urllib.request.urlopen(request, timeout=5) as response:
                    return response.status, json.loads(response.read().decode())
            except urllib.error.HTTPError as error:
                raw = error.read().decode(errors="replace")
                try:
                    return error.code, json.loads(raw)
                except json.JSONDecodeError:
                    return error.code, {"raw": raw}
            except (urllib.error.URLError, TimeoutError, ConnectionError) as exc:
                last_error = exc
                if self.proc.poll() is not None:
                    raise AssertionError(
                        f"browser server exited early rc={self.proc.returncode}: {last_error}"
                    )
                time.sleep(0.25)
        raise AssertionError(f"browser server never answered {path}: {last_error}")

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=10)
        return self.proc.returncode


def scenario(binary):
    """End-to-end drives in one temporary project."""
    cases = []
    residuals = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as exc:  # recorded, never hidden
            cases.append({"id": case_id, "ac": ac,
                          "title": f"{title} [{type(exc).__name__}: {exc}]",
                          "status": "FAIL"})

    root = make_project("main")
    server = None
    try:
        path = write_task(root, "To Do", ["First criterion holds", "Second criterion renders"])
        before_bytes = path.read_bytes()
        support = cli_json(binary, root, [
            "task", "evidence", "add", "TASK-1", "--criterion", "2", "--producer", "runner",
            "--method", "cmd:true", "--run", "true", "--json"])
        support_id = support["id"]
        cli_json(binary, root, [
            "task", "execution", "request", "TASK-1", "--criterion", "2", "--actor", "alice",
            "--request-id", "exec-receipt-1", "--now", "1900000000", "--json"])

        def check_planes():
            view = cli_json(binary, root, [
                "dossier", "TASK-1", "--json", "--request", "exec-receipt-1",
                "--now", "1900000100"])
            assert view["native"]["status"] == "To Do", view["native"]
            assert view["native"]["statusClass"] == "pending"
            assert len(view["native"]["source"]["fileRevision"]) == 64
            execution = view["observed"]["executions"][0]
            assert execution["phase"] == "registered", execution
            assert execution["receipts"] == []
            assert view["evidence"]["criteria"][1]["fulfilledByVerifiedSupport"] is True
            assert view["criteria"][1]["supportCandidate"]["recordId"] == support_id
            assert view["criteria"][0]["gaps"][0]["code"] == "missing"
            kinds = [entry["kind"] for entry in view["chronology"]]
            assert kinds.index("evidence-record") < kinds.index("execution-request"), kinds
            capsule = cli_json(binary, root, ["context", "TASK-1", "--json"])
            assert view["capsule"]["capsuleId"] == capsule["capsuleId"]
            assert view["capsule"]["manifest"] == capsule["manifest"]
            assert view["handoff"]["pendingRequestIds"] == ["exec-receipt-1"]
            assert view["handoff"]["createsReservation"] is False
            assert view["handoff"]["reexecutesWork"] is False
            assert path.read_bytes() == before_bytes, "dossier read wrote task bytes"
        case("scenario_planes_capsule_chronology", "AC1/AC6",
             "three planes with revisions; capsule verbatim; chronology ordered; no task byte written",
             check_planes)

        def check_done_external():
            done_path = write_task(root, "Done", ["First criterion holds", "Second criterion renders"])
            done_before = done_path.read_bytes()
            view = cli_json(binary, root, ["dossier", "TASK-1", "--json",
                                           "--request", "exec-receipt-1"])
            assert view["native"]["status"] == "Done"
            assert view["native"]["statusClass"] == "completed"
            assert not view["evidence"]["criteria"][1].get("acceptances")
            assert all("accept" not in code for code in intervention_codes(view)), intervention_codes(view)
            assert done_path.read_bytes() == done_before
        case("scenario_done_external_no_approval", "AC1",
             "external Done stays visible with no acceptance and no invented approval",
             check_done_external)

        def check_renumber_edit():
            write_task(root, "To Do",
                       ["Inserted first criterion", "First criterion holds", "Second criterion renders"])
            view = cli_json(binary, root, ["dossier", "TASK-1", "--json"])
            kept = [c for c in view["criteria"] if c["criterionText"] == "Second criterion renders"][0]
            assert kept["currentIndex"] == 3 and kept["fulfilledByVerifiedSupport"] is True, kept
            write_task(root, "To Do",
                       ["Inserted first criterion", "First criterion holds", "Second criterion renders!"])
            view = cli_json(binary, root, ["dossier", "TASK-1", "--json"])
            current = view["criteria"][2]
            assert current["fulfilledByVerifiedSupport"] is False
            assert current["gaps"][0]["code"] == "missing"
            historical = [c for c in view["criteria"] if c["historical"]][0]
            assert historical["supportRecordIds"] == [support_id]
            assert any(gap["code"] == "stale" for gap in historical["gaps"])
            assert "evidence-stale:criterion-stale" in intervention_codes(view)
        case("scenario_renumber_edit_history", "AC2",
             "renumber keeps fulfillment; edit stales history without accrediting new text",
             check_renumber_edit)

        def check_unknown_reconcile():
            cli_json(binary, root, [
                "task", "execution", "request", "TASK-1", "--criterion", "1", "--actor", "alice",
                "--request-id", "exec-receipt-2", "--now", "1900001000", "--json"])
            lost = cli_json(binary, root, [
                "task", "execution", "deliver", "TASK-1", "--request", "exec-receipt-2",
                "--actor", "alice", "--now", "1900001010", "--lose-response", "--json"])
            assert lost["delivery"]["responseLost"] is True
            view = cli_json(binary, root, [
                "dossier", "TASK-1", "--json", "--request", "exec-receipt-2",
                "--now", "1900001020"])
            execution = execution_named(view, "exec-receipt-2")
            assert execution["phase"] == "unknown-result", execution
            retry = control_named(view, "retry")
            assert retry["available"] is False and retry["state"] == "blocked-unknown-result", retry
            assert "lookup" in (retry["nextAction"] or "")
            assert control_named(view, "deliver")["state"] == "blocked-unknown-result"
            assert "unknown-result:result-indeterminate" in intervention_codes(view)
            again = cli_json(binary, root, [
                "dossier", "TASK-1", "--json", "--request", "exec-receipt-2",
                "--now", "1900001020"])
            first_ids = [entry["id"] for entry in view["interventions"]]
            again_ids = [entry["id"] for entry in again["interventions"]]
            assert first_ids == again_ids, "tray must rebuild identically"
            assert len(set(first_ids)) == len(first_ids), "tray duplicated an entry"
            reconciled = cli_json(binary, root, [
                "task", "execution", "reconcile", "TASK-1", "--request", "exec-receipt-2",
                "--actor", "alice", "--now", "1900001030", "--json"])
            assert reconciled["projection"]["state"] == "admitted", reconciled
            view = cli_json(binary, root, [
                "dossier", "TASK-1", "--json", "--request", "exec-receipt-2",
                "--now", "1900001040"])
            assert execution_named(view, "exec-receipt-2")["phase"] == "observed-result"
            assert "unknown-result:result-indeterminate" not in intervention_codes(view)
        case("scenario_unknown_blocks_reconcile", "AC3/AC4",
             "lost response is unknown-result; retry/deliver blocked until reconcile; tray stable",
             check_unknown_reconcile)

        def check_controls_handoff():
            claimed = cli_json(binary, root, [
                "task", "claim", "TASK-1", "--actor", "alice", "--json"])
            generation = claimed["generation"]
            task_before = path.read_bytes()
            view = cli_json(binary, root, [
                "dossier", "TASK-1", "--json", "--request", "exec-receipt-2"])
            assert control_named(view, "orient")["available"] is True
            assert control_named(view, "request-execution")["available"] is True
            assert control_named(view, "reconcile")["available"] is True
            for control_id, marker in [("pause", "no pause operation"),
                                       ("cancel", "no cancel operation"),
                                       ("adopt", "no adoption operation")]:
                entry = control_named(view, control_id)
                assert entry["available"] is False, entry
                assert entry["state"] == "unavailable", entry
                assert marker in entry["reason"], entry
            assert view["observed"]["claim"]["generation"] == generation
            assert view["observed"]["claim"]["holderSubject"] == "alice"
            assert len(view["handoff"]["candidateReceiptIds"]) == 1, view["handoff"]
            assert view["handoff"]["capsule"]["capsuleId"] == view["capsule"]["capsuleId"]
            assert (view["handoff"]["capsule"]["checkpointManifestDigest"]
                    == view["capsule"]["checkpoint"]["manifestDigest"])
            assert view["handoff"]["createsReservation"] is False
            assert view["handoff"]["reexecutesWork"] is False
            again = cli_json(binary, root, [
                "dossier", "TASK-1", "--json", "--request", "exec-receipt-2"])
            assert again["observed"]["claim"]["generation"] == generation
            assert path.read_bytes() == task_before, "handoff reads wrote task bytes"
        case("scenario_controls_handoff_no_reservation", "AC4/AC5",
             "pause/cancel/adopt unavailable; claim stable; handoff from checkpoint+receipts reserves nothing",
             check_controls_handoff)

        def check_api_parity():
            nonlocal server
            server = BrowserServer(binary, root)
            status, api_view = server.call("GET", "/api/work/tasks/TASK-1/dossier")
            assert status == 200, (status, api_view)
            cli_view = cli_json(binary, root, ["dossier", "TASK-1", "--json"])
            assert strip_clock_fields(api_view) == strip_clock_fields(cli_view), "API/CLI diverge"
            status, missing_body = server.call("GET", "/api/work/tasks/TASK-99/dossier")
            assert status == 404, (status, missing_body)
            status, shell = server.call("GET", "/api/work/shell?actor=alice")
            assert status == 200, (status, shell)
            status, _ = server.call("POST", "/api/work/scope", {
                "account": "other-tenant", "projectId": "proj-b",
                "sourceId": "src-b", "actor": "alice"})
            assert status == 200
            status, foreign_body = server.call("GET", "/api/work/tasks/TASK-1/dossier")
            assert status == 404, (status, foreign_body)
            assert foreign_body == missing_body, "foreign scope must answer like missing"
            assert "Dossier Work" not in json.dumps(foreign_body)
            status, _ = server.call("POST", "/api/work/scope", {
                "account": shell["scope"]["account"],
                "projectId": shell["scope"]["projectId"],
                "sourceId": shell["scope"]["sourceId"], "actor": "alice"})
            assert status == 200
            status, restored = server.call("GET", "/api/work/tasks/TASK-1/dossier")
            assert status == 200 and restored["taskId"] == "TASK-1", (status, restored)
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
            server = None
        case("scenario_api_cli_parity_scope", "AC6",
             "browser API dossier equals CLI (modulo clock fields); foreign scope answers like missing",
             check_api_parity)
    finally:
        if server is not None:
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
        shutil.rmtree(root, ignore_errors=True)
    return cases, residuals


def main():
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir())
    tmp_root()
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

    build_args = ["cargo", "build", "-p", "hodei-boards"]
    commands.append(" ".join(build_args))
    build_code, _build_out = run_cargo(build_args, env)
    exit_codes["cargo_build"] = build_code
    binary = target_dir() / "debug" / "hodei-boards"
    scenario_residuals = []
    if build_code == 0 and binary.is_file():
        scenario_cases, scenario_residuals = scenario(binary)
        cases.extend(scenario_cases)
    else:
        cases.append({"id": "scenario_binary", "ac": "AC1",
                      "title": "built binary missing; E2E scenarios NOT_RUN",
                      "status": "NOT_RUN"})

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        status = test_results.get(name, "NOT_RUN")
        cases.append({"id": name, "ac": ac, "title": title, "status": status})

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --all -- --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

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
        "task": "HDB-42",
        "milestone": "UX-04",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "residualsAfterStop": scenario_residuals,
        "limits": [
            "DESCUBRIMIENTO: el journal INT-01 no lista por tarea; el expediente observa los ids --request explicitos, los deterministicos de los criterios actuales ya emitidos y los pendientes del outbox de la tarea (una entrega de revision superada solo entra si se nombra).",
            "SUPERFICIES: CLI dossier y API local GET /api/work/tasks/{id}/dossier sobre el mismo motor puro; sin herramienta MCP nueva ni superficie TUI de expediente (la capsula AG-02 compartida con MCP viaja verbatim y la bandeja es una lista ordenada consumible por el FocusList de UX-01).",
            "HOSTED: tras la puerta alojada el expediente compone nativo, capsula, evidencia y claim lavado, y declara ejecuciones y decisiones desconocidas por no componer esos proveedores en esta base; los controles de ejecucion quedan no disponibles alli.",
            "CONTROLES: pausa, cancelacion y adopcion no existen en el adaptador de referencia INT-01 y se declaran unavailable sin simularlos; deliver/reconcile/retry operan solo contra ese ejecutor (harness en proceso por invocacion CLI, recibos durables en el journal). Sin Factory/Fabric real, como pide el limite literal.",
            "JOURNAL: abrir el expediente abre el SQLite local del ejecutor (puede crear .hodei-boards/operational-state si ausente, como task execution state) pero no escribe bytes de tarea ni registros nuevos; la capsula usa el budget por defecto y declara sus omissions.",
            "TEMPORALES: los proyectos del escenario viven bajo $TMPDIR (lab/tmp-hdb42 en esta corrida) porque /tmp estaba al 99%; el runner respeta TMPDIR cuando esta definido y borra sus proyectos al terminar.",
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



