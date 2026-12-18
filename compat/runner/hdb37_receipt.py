#!/usr/bin/env python3
"""HDB-37 (SEM-01) receipt: bounded semantic explanation.

Runs the semantic-query integration suite plus the regression
suites it touches (claims, evidence, hosted evidence/claims, local
API, MCP stdio), then drives the built binary end-to-end in
temporary projects under /tmp: identical DTO across CLI, MCP
stdio and the local API (browser server on an ephemeral port,
stopped afterwards), causes with references and concrete next
checks, budget exhaustion (depth/nodes/time/pagination), hidden
dependencies counted unnamed, a labelled simulated provider
failure (locally corrupted stores — a fixture, never presented as
real-provider interoperability), support withdrawal at the owning
authority (one support, then the last), and a no-write/no-execution
walk (task-tree hash identical, marker command never re-run).
Writes compat/evidence/hdb-37/receipt.json with per-AC verdicts.
No case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb37_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-37 when reachable, else
<repo>/target).
"""

import hashlib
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-37" / "receipt.json"

CASES = [
    ("same_semantic_dto_across_cli_mcp_and_api_without_writing", "AC1", "surfaces: CLI, MCP stdio and local API return the identical semantic DTO; querying writes nothing"),
    ("budget_exhaustion_is_explicit_partiality_never_absent", "AC3", "budgets: depth/nodes/time/pagination exhaustion is explicit partiality, clamped values reported"),
    ("withdrawing_supports_at_origin_changes_applicability_without_rewriting_history", "AC4", "withdrawal: removing one artifact at its origin keeps the other support; removing the last flips to not-available; history preserved, stale after edit"),
    ("corrupt_stores_answer_unknown_sections_without_server_paths", "AC3", "simulated provider failure (labelled local fixture): corrupt evidence/claim stores answer unknown sections, never proven absence, no server paths"),
    ("hosted_semantic_explain_follows_visibility_without_oracle", "AC3", "hosted gate: visible principal reads the explanation; withheld dependency counted unnamed; claim unknown without service; withheld task == missing task"),
    ("same_claim_and_eligibility_query_across_cli_mcp_and_api", "AC1", "regression: AG-01 same eligibility query across surfaces"),
    ("same_evidence_across_cli_mcp_and_api", "AC1", "regression: AG-03 same evidence view across surfaces"),
    ("hosted_evidence_list_follows_visibility_without_existence_oracle", "AC3", "regression: hosted evidence visibility without oracle"),
    ("hosted_eligibility_washes_hidden_dependencies_and_declares_provider", "AC3", "regression: hosted eligibility washes hidden ids, unknown claim state declared"),
    ("claims::tests::ready_is_not_free_when_a_holder_is_live", "AC1", "unit: ready is not free (AG-01 composed, not reimplemented)"),
    ("claims::tests::hidden_dependencies_are_counted_never_named", "AC3", "unit: hidden dependencies counted, never named"),
]

SUITES = [
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("claims_local", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("evidence_local", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
    ("claims_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("mcp_stdio", ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio"]),
    ("claims_unit", ["cargo", "test", "-p", "hodei-boards-backlog", "claims::tests"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-37"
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
    """Local-only environment: no Factory/Artifacts routes present."""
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


def make_project(tag):
    root = Path(tempfile.mkdtemp(prefix=f"hdb37-{tag}-"))
    for rel in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
                "backlog/decisions"]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(
        '"project_name": "Semantic Receipt"\ndefault_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\nlabels: []\n'
        'date_format: "yyyy-mm-dd"\ntask_prefix: "task"\n'
    )
    return root


def write_task(root, task_id, deps, criteria, status="To Do"):
    slug = task_id.lower()
    if deps:
        dep_lines = "dependencies:\n" + "".join(f"  - {dep}\n" for dep in deps)
    else:
        dep_lines = "dependencies: []\n"
    crit = "\n".join(f"- [ ] #{i + 1} {text}" for i, text in enumerate(criteria))
    ac = (
        f"\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{crit}\n<!-- AC:END -->\n"
        if criteria else ""
    )
    (root / f"backlog/tasks/{slug} - Title {task_id}.md").write_text(
        f"---\nid: {task_id}\ntitle: Title {task_id}\nstatus: {status}\n"
        f"assignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n"
        f"{dep_lines}---\n\n## Description\n\nBody.\n{ac}"
    )


def run_bin(binary, cwd, args, env=None):
    return subprocess.run(
        [str(binary), *args], cwd=str(cwd),
        env=env or clean_env(), capture_output=True, text=True, timeout=120,
    )


def cli_json(binary, cwd, args, env=None):
    proc = run_bin(binary, cwd, args, env=env)
    assert proc.returncode == 0, f"{args} failed: {proc.stdout} {proc.stderr}"
    return json.loads(proc.stdout)


def backlog_tree_hash(root):
    """Hash of the backlog subtree (tasks, evidence, locks, archive)."""
    base = root / "backlog"
    out = {}
    for path in sorted(base.rglob("*")):
        if path.is_file() and not path.is_symlink():
            rel = str(path.relative_to(base))
            out[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
    return out


class McpSession:
    def __init__(self, binary, cwd):
        self.proc = subprocess.Popen(
            [str(binary), "mcp", "start"], cwd=str(cwd), env=clean_env(),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        self.next_id = 1

    def request(self, method, params):
        request_id = self.next_id
        self.next_id += 1
        payload = json.dumps({"jsonrpc": "2.0", "id": request_id,
                              "method": method, "params": params}) + "\n"
        self.proc.stdin.write(payload)
        self.proc.stdin.flush()
        while True:
            line = self.proc.stdout.readline()
            assert line, "MCP server closed stdout"
            message = json.loads(line)
            if message.get("method") is not None:
                if message.get("id") is not None:
                    reply = json.dumps({"jsonrpc": "2.0", "id": message["id"],
                                        "result": {"roots": []}}) + "\n"
                    self.proc.stdin.write(reply)
                    self.proc.stdin.flush()
                continue
            if message.get("id") == request_id:
                return message

    def initialize(self):
        self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "hdb37-receipt", "version": "1"},
        })
        self.proc.stdin.write(
            json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n"
        )
        self.proc.stdin.flush()

    def call_tool(self, name, arguments):
        return self.request("tools/call", {"name": name, "arguments": arguments})

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except BrokenPipeError:
            pass
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=10)
        return self.proc.returncode


class BrowserServer:
    """Ephemeral local API server (the surface that serves the UI)."""

    def __init__(self, binary, cwd):
        self.port = free_port()
        self.proc = subprocess.Popen(
            [str(binary), "browser", "--port", str(self.port), "--host", "127.0.0.1"],
            cwd=str(cwd), env=clean_env(),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )

    def get(self, path):
        url = f"http://127.0.0.1:{self.port}{path}"
        deadline = time.time() + 60
        last_error = None
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(url, timeout=5) as response:
                    return response.status, json.loads(response.read().decode())
            except urllib.error.HTTPError as error:
                # A server answer (even an error status) proves readiness.
                body = error.read().decode(errors="replace")
                try:
                    return error.code, json.loads(body)
                except json.JSONDecodeError:
                    return error.code, {"raw": body}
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
    """End-to-end drives in /tmp projects. Returns (cases, residuals)."""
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

    # --- Main fixture: identity, budgets, AC4, simulated failure ---
    root = make_project("e2e")
    server = None
    session = None
    try:
        write_task(root, "TASK-2", [], ["Dependency criterion"])
        write_task(root, "TASK-1", ["TASK-2", "TASK-9-secret"],
                   ["First criterion holds", "Second criterion renders fast"])
        (root / "artifact-a.txt").write_text("a")
        (root / "artifact-b.txt").write_text("b")
        support1 = cli_json(binary, root, ["task", "evidence", "add", "TASK-1",
            "--criterion", "2", "--producer", "hdb37-runner", "--method", "run:true",
            "--run", "true", "--artifact", "artifact-a.txt", "--json"])
        support2 = cli_json(binary, root, ["task", "evidence", "add", "TASK-1",
            "--criterion", "2", "--producer", "hdb37-runner", "--method", "run:true",
            "--run", "true", "--artifact", "artifact-b.txt", "--json"])
        cli_json(binary, root, ["task", "evidence", "claim", "TASK-1",
            "--criterion", "2", "--producer", "alice", "--method", "review",
            "--support", support1["id"], "--json"])
        cli_json(binary, root, ["task", "evidence", "evaluate", "TASK-1",
            "--criterion", "2", "--producer", "bob", "--method", "scope",
            "--verdict", "relevant", "--support", support1["id"], "--json"])
        cli_json(binary, root, ["task", "claim", "TASK-1", "--actor", "alice",
                                "--ttl", "3600", "--json"])
        crit_hash = support1["criterionHash"]

        def semantic(*extra):
            return cli_json(binary, root,
                            ["task", "semantic-explain", "TASK-1", "--json", *extra])

        def check_identity():
            nonlocal server, session
            cli_dto = semantic("--actor", "bob")
            session = McpSession(binary, root)
            session.initialize()
            tools = session.request("tools/list", {})
            names = [t["name"] for t in tools["result"]["tools"]]
            assert "task_semantic_explain" in names, names
            mcp = session.call_tool("task_semantic_explain",
                                    {"id": "TASK-1", "actor": "bob"})
            mcp_dto = mcp["result"]["structuredContent"]
            session.close()
            session = None
            server = BrowserServer(binary, root)
            status, api_dto = server.get(
                "/api/tasks/TASK-1/semantic-explanation?actor=bob")
            assert status == 200, (status, api_dto)
            server.stop()
            server = None
            assert mcp_dto == cli_dto, "MCP DTO diverges from CLI"
            assert api_dto == cli_dto, "API DTO diverges from CLI"
            rendered = json.dumps(cli_dto)
            assert "TASK-9-secret" not in rendered, "hidden dependency leaked"
            assert str(root) not in rendered, "server path leaked"
            assert cli_dto["globalAtomicSnapshot"] is False
            assert cli_dto["mutatesWork"] is False
            causes = cli_dto["eligibility"]["causes"]
            assert causes and all(c.get("nextCheck") for c in causes), causes
            blocked = [c for c in causes if c["code"] == "blocked-by-dependencies"][0]
            assert "TASK-2" in blocked["nextCheck"], blocked
            relations = cli_dto["graph"]["relations"]
            pair = {(r["relationType"], r["knowledgeClass"]) for r in relations
                    if r["fromNode"] == "task:TASK-1" and r["toNode"] == "task:TASK-2"}
            assert ("task-dependency", "declared") in pair, pair
            assert ("eligibility-blocking", "derived") in pair, pair
            crits = {c["criterionHash"]: c for c in cli_dto["evidence"]["criteria"]}
            assert crits[crit_hash]["status"] == "verified"
            assert crits[crit_hash]["fulfilledByVerifiedSupport"] is True
        case("scenario_identity_cli_mcp_api", "AC1/AC2/AC3",
             "same focus: identical DTO in CLI, MCP and local API; causes with references/next checks; hidden counted unnamed; same pair in two relation types", check_identity)

        def check_budgets():
            depth0 = semantic("--max-depth", "0")
            assert depth0["partial"] is True
            assert depth0["graph"]["truncatedDepth"] is True
            assert any(c["code"] == "depth-budget-exhausted"
                       for c in depth0["graph"]["causes"])
            nodes1 = semantic("--max-depth", "2", "--max-nodes", "1")
            assert nodes1["graph"]["truncatedNodes"] is True
            assert nodes1["graph"]["nodes"] == ["TASK-1"]
            time0 = semantic("--max-time-ms", "0")
            assert time0["graph"]["truncatedTime"] is True
            page1 = semantic("--page-size", "1")
            assert page1["evidence"]["pagination"]["hasMore"] is True
            assert page1["evidence"]["pagination"]["nextOffset"] == 1
            clamped = semantic("--max-depth", "99")
            assert clamped["budget"]["maxDepth"] == 5
            assert "maxDepth" in clamped["budget"]["clamped"]
            nodes_clamped = semantic("--max-nodes", "9999")
            assert nodes_clamped["budget"]["maxNodes"] == 200
            assert "maxNodes" in nodes_clamped["budget"]["clamped"]
            nodes_under = semantic("--max-nodes", "10")
            assert nodes_under["budget"]["maxNodes"] == 10
            assert "maxNodes" not in nodes_under["budget"]["clamped"]
        case("scenario_budgets_partial", "AC3",
             "depth/nodes/time/pagination exhaustion yields explicit partiality; over-cap values clamped and reported", check_budgets)

        def check_ac4():
            def group(dto):
                return [c for c in dto["evidence"]["criteria"]
                        if c["criterionHash"] == crit_hash][0]
            (root / "artifact-a.txt").unlink()
            dto = semantic()
            grp = group(dto)
            states = {s["recordId"]: s["derivedState"] for s in grp["supports"]}
            assert states[support1["id"]] == "not-available", states
            assert states[support2["id"]] == "verified", states
            assert grp["fulfilledByVerifiedSupport"] is True
            assert any(c["code"] == "support-artifact-unavailable"
                       and c["reference"]["id"] == support1["id"]
                       for c in grp["causes"]), grp["causes"]
            (root / "artifact-b.txt").unlink()
            dto = semantic()
            grp = group(dto)
            assert grp["status"] == "not-available", grp
            assert grp["fulfilledByVerifiedSupport"] is False
            assert len(grp["supports"]) == 2, "history must be preserved"
            write_task(root, "TASK-1", ["TASK-2", "TASK-9-secret"],
                       ["First criterion holds", "Second criterion renders fasT"])
            dto = semantic()
            historical = [c for c in dto["evidence"]["historical"]
                          if c["criterionHash"] == crit_hash]
            assert historical and historical[0]["status"] == "stale", historical
            assert len(historical[0]["supports"]) == 2
        case("scenario_ac4_withdrawal", "AC4",
             "withdrawing one artifact at its origin keeps the other support; withdrawing the last flips applicability; history kept and stale after edit, never reassigned", check_ac4)

        def check_provider_down_simulated():
            evidence_file = root / "backlog/.evidence/TASK-1.json"
            good = evidence_file.read_text()
            evidence_file.write_text("{ corrupt-simulated-fixture")
            try:
                dto = semantic()
                assert dto["evidence"]["section"]["status"] == "unknown", dto["evidence"]
                assert dto["partial"] is True
                assert dto["evidence"]["causes"][0]["code"] == "evidence-store-unavailable"
                assert dto["evidence"]["pagination"]["totalCriteria"] is None
                assert str(root) not in json.dumps(dto)
            finally:
                evidence_file.write_text(good)
        case("fixture_provider_down_simulated_not_real_provider", "AC3",
             "SIMULATED fixture (locally corrupted evidence store, labelled; not a real provider): section unknown, explicit partiality, never proven absence", check_provider_down_simulated)
    finally:
        if session is not None:
            session.close()
        if server is not None:
            server.stop()
        shutil.rmtree(root, ignore_errors=True)

    # --- No-write / no-execution walk over a fresh project ---
    root2 = make_project("nowrite")
    server2 = None
    session2 = None
    try:
        write_task(root2, "TASK-1", [], ["Only criterion"])
        cli_json(binary, root2, ["task", "evidence", "add", "TASK-1",
            "--criterion", "1", "--producer", "hdb37-runner", "--method", "run:touch",
            "--run", "touch marker-ran.txt", "--json"])
        marker = root2 / "marker-ran.txt"
        assert marker.exists(), "record-time run must have executed once"
        marker.unlink()
        cli_json(binary, root2, ["task", "claim", "TASK-1", "--actor", "alice", "--json"])

        def check_no_write_no_exec():
            nonlocal server2, session2
            before = backlog_tree_hash(root2)
            # Cache-bypassing query forces a fresh projection read.
            env = clean_env({"HODEI_BOARDS_NO_CACHE": "1"})
            cli_json(binary, root2,
                     ["task", "semantic-explain", "TASK-1", "--json"], env=env)
            session2 = McpSession(binary, root2)
            session2.initialize()
            mcp = session2.call_tool("task_semantic_explain", {"id": "TASK-1"})
            assert mcp["result"]["structuredContent"]["taskId"] == "TASK-1"
            session2.close()
            session2 = None
            server2 = BrowserServer(binary, root2)
            status, _dto = server2.get("/api/tasks/TASK-1/semantic-explanation")
            assert status == 200, status
            server2.stop()
            server2 = None
            after = backlog_tree_hash(root2)
            assert after == before, (
                f"backlog tree changed by querying: "
                f"added={sorted(set(after) - set(before))} "
                f"removed={sorted(set(before) - set(after))} "
                f"changed={[k for k in before if k in after and before[k] != after[k]]}"
            )
            assert not marker.exists(), "query re-ran the recorded command"
        case("scenario_no_write_no_execution", "AC5",
             "querying (CLI+MCP+API, fresh projection read) leaves the backlog tree byte-identical and launches zero executions", check_no_write_no_exec)

        def check_local_only():
            offenders = [k for k in clean_env()
                         if "FACTORY" in k.upper() or "ARTIFACT" in k.upper()]
            assert not offenders, offenders
            dto = cli_json(binary, root2,
                           ["task", "semantic-explain", "TASK-1", "--json"])
            assert dto["evidence"]["section"]["source"] == "local-evidence-store"
            assert dto["eligibility"]["section"]["source"] == "local-file-claims"
        case("scenario_local_without_factory_or_artifacts", "AC5",
             "local walk consumes only filesystem stores with no Factory/Artifacts environment present", check_local_only)
    finally:
        if session2 is not None:
            session2.close()
        if server2 is not None:
            server2.stop()
        shutil.rmtree(root2, ignore_errors=True)
    return cases, residuals


def main():
    env = dict(os.environ)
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
        "title": "cargo fmt --check clean",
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
        "task": "HDB-37",
        "milestone": "SEM-01",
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
            "Alcance remoto real: ningun proveedor remoto accesible en este entorno y ninguna federacion remota ejercida. El fixture de proveedor caido es local y simulado (stores corruptos), etiquetado como tal; nunca se presenta como interoperabilidad con un proveedor real.",
            "Recorrido local: solo sistema de archivos local (archivos de tarea, .evidence y .locks); el entorno del runner no contiene rutas Factory ni Artifacts variables y el camino local no hace llamadas externas.",
            "Puerta alojada sin servicio de claims compuesto: claimState unknown (fallo cerrado declarado), ejercitado por hosted_semantic_explain_follows_visibility_without_oracle; no se inventa reserva alguna.",
            "Superficie UI: vista minima sobre la API local existente (GET /api/tasks/{id}/semantic-explanation, servida por el mismo proceso browser que sirve la UI); no se construyo app nueva y la TUI no se toco por coste desproporcionado.",
            "La consulta nunca crea dependencias, permisos, aceptacion ni tareas por inferencia; sugerencia no reserva (suggestionDoesNotReserve=true, mutatesWork=false).",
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

