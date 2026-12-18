#!/usr/bin/env python3
"""HDB-39 (UX-01) receipt: work experience.

Runs the work-experience integration suite, the pure core
experience tests, the TUI App transition tests and the regression
suites this surface touches (context capsule, semantic query,
claims, evidence, hosted claims/evidence, federation, task
changes, local API), then drives the built binary end-to-end in
temporary projects under /tmp: scope switching over the real
browser API without leaking the previous scope, a deep link from
another project answering exactly like a missing task, My Work
with assignee / claim holder distinguished, a saved query whose
visibility grants no access (foreign scope file copied into the
second project returns zero hits), panels embedding the same
capsule and semantic sections the agent commands return, and the
TUI entry refusing to start without an interactive terminal
(visual keyboard journey is NOT_RUN here; it is covered by the
pure App/FocusList transition tests, declared in limits).
Writes compat/evidence/hdb-39/receipt.json with per-AC verdicts.
No case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb39_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-39 when reachable, else
<repo>/target).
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-39" / "receipt.json"

CASES = [
    ("experience::tests::shell_scope_switch_purges_caches_and_focus", "AC1", "unit: shell scope switch purges caches, focus and marks"),
    ("experience::tests::deep_link_authorizes_at_open_without_oracle", "AC1", "unit: deep link authorized at open; foreign scope and withheld answer identically"),
    ("scope_switch_over_api_purges_derived_views_without_leaking", "AC1", "api: scope switch over HTTP purges derived views; previous-scope data never served"),
    ("deep_link_from_other_scope_answers_like_missing_task", "AC1", "cli: foreign deep link stderr identical to missing task in the other project"),
    ("experience::tests::my_work_distinguishes_assignee_claim_holder_and_agent_execution", "AC2", "unit: assignee, claim holder and agent execution are distinct fields and roles"),
    ("my_work_cli_distinguishes_assignee_and_claim_holder", "AC2", "cli: My Work includes assigned and claim-held tasks with roles apart"),
    ("my_work_agent_execution_is_reference_never_role", "AC2", "composition: agent-held task is a reference, never the asker's role or work"),
    ("experience::tests::saved_query_execution_needs_scope_and_authorized_slice", "AC3", "unit: executing another principal's visible query returns only the authorized in-scope slice"),
    ("saved_query_saved_in_other_scope_returns_no_items_here", "AC3", "composition: foreign-scope saved query conserves its definition but returns zero hits here"),
    ("hosted_work_surfaces_follow_visibility_without_oracle", "AC1/AC2/AC3/AC5", "hosted api: my-work, panels, deep link and saved execution follow visibility; withheld == missing"),
    ("experience::tests::focus_list_keyboard_journey_and_bulk_marks", "AC4", "unit: focus movement clamped, focus preserved by id, bulk marks, empty/error states"),
    ("tui::tests::my_work_keyboard_focus_marks_detail_and_copy", "AC4", "tui: keyboard journey over App transitions, Space marks, Enter detail, bulk copy"),
    ("tui::tests::my_work_empty_and_error_states_hold_no_stale_rows", "AC4", "tui: empty and error states hold no stale rows or marks"),
    ("panels_embed_same_capsule_and_semantic_sections_as_agents", "AC5", "cli: panels embed the identical capsule identity/data and semantic sections as agent commands"),
    ("visible_sources_hosted_hides_unreadable_source", "AC1", "federation composition: only readable/administrable sources listed with sync state; withheld counted"),
    ("shell_cli_reports_scope_saved_queries_and_source_sync", "AC1", "cli: shell reports scope, saved queries and source sync state"),
]

SUITES = [
    ("work_experience", ["cargo", "test", "-p", "hodei-boards", "--test", "work_experience"]),
    ("experience_core", ["cargo", "test", "-p", "hodei-boards-core", "experience::"]),
    ("tui_unit", ["cargo", "test", "-p", "hodei-boards", "--lib", "tui::tests"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("claims_local", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("evidence_local", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("claims_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
    ("federation", ["cargo", "test", "-p", "hodei-boards", "--test", "federation"]),
    ("task_changes", ["cargo", "test", "-p", "hodei-boards", "--test", "task_changes"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-39"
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


def make_project(tag):
    root = Path(tempfile.mkdtemp(prefix=f"hdb39-{tag}-"))
    for rel in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
                "backlog/decisions"]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(
        f'"project_name": "Receipt {tag}"\ndefault_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\nlabels: []\n'
        'date_format: "yyyy-mm-dd"\ntask_prefix: "TASK"\n'
    )
    return root


def write_task(root, task_id, title, assignees, criteria):
    slug = task_id.lower()
    if assignees:
        block = "assignee:\n" + "".join(f"  - {name}\n" for name in assignees)
    else:
        block = "assignee: []\n"
    crit = "\n".join(f"- [ ] #{i + 1} {text}" for i, text in enumerate(criteria))
    ac = f"\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{crit}\n<!-- AC:END -->\n" if criteria else ""
    (root / f"backlog/tasks/{slug} - {title}.md").write_text(
        f"---\nid: {task_id}\ntitle: {title}\nstatus: To Do\n{block}"
        f"created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n"
        f"## Description\n\nBody {task_id}.\n{ac}"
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


class BrowserServer:
    """Ephemeral local API server (the surface that serves the shell)."""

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

    root_a = make_project("alpha")
    root_b = make_project("beta")
    server = None
    try:
        write_task(root_a, "TASK-1", "Alpha assigned", ["alice"], ["It works"])
        write_task(root_a, "TASK-2", "Beta claimed", ["bob"], [])
        write_task(root_b, "TASK-1", "Beta only title", ["alice"], [])
        (root_a / "artifact.txt").write_text("evidence")
        cli_json(binary, root_a, ["task", "evidence", "add", "TASK-1",
            "--criterion", "1", "--producer", "hdb39-runner", "--method", "run:true",
            "--run", "true", "--artifact", "artifact.txt", "--json"])
        cli_json(binary, root_a, ["task", "claim", "TASK-2", "--actor", "alice",
                                  "--ttl", "3600", "--json"])

        def check_roles_and_link():
            mine = cli_json(binary, root_a,
                            ["work", "my-work", "--actor", "alice", "--json"])
            items = {item["taskId"]: item for item in mine["items"]}
            assert set(items) == {"TASK-1", "TASK-2"}, items
            assert items["TASK-1"]["roles"] == ["assignee"], items["TASK-1"]
            assert items["TASK-1"]["isAssignee"] is True
            assert items["TASK-2"]["roles"] == ["claim-holder"], items["TASK-2"]
            assert items["TASK-2"]["isAssignee"] is False
            assert items["TASK-2"]["claimRole"]["holderSubject"] == "alice"
            assert "agentExecution" not in items["TASK-2"]
            link = items["TASK-1"]["deepLink"]
            opened = cli_json(binary, root_a,
                              ["work", "open", link, "--actor", "alice", "--json"])
            assert opened["item"]["taskId"] == "TASK-1"
            assert opened["item"]["title"] == "Alpha assigned"
            return link

        holder = {}
        def capture_link():
            holder["link"] = check_roles_and_link()
        case("scenario_my_work_roles_and_open", "AC1/AC2",
             "CLI my-work distinguishes assignee/claim-holder; own deep link opens with content", capture_link)

        def check_foreign_link():
            link = holder["link"]
            foreign = run_bin(binary, root_b, ["work", "open", link, "--actor", "alice", "--json"])
            assert foreign.returncode != 0
            assert "task not found" in foreign.stderr, foreign.stderr
            assert "Beta only title" not in foreign.stdout
            scope_b = cli_json(binary, root_b, ["work", "shell", "--actor", "alice", "--json"])["scope"]
            missing = run_bin(binary, root_b, ["work", "open",
                f"boards://{scope_b['account']}/{scope_b['sourceId']}/TASK-99",
                "--actor", "alice"])
            assert missing.returncode != 0
            assert foreign.stderr.strip() == missing.stderr.strip(), (
                foreign.stderr, missing.stderr)
        case("scenario_foreign_deep_link_no_oracle", "AC1",
             "foreign deep link stderr byte-identical to missing task in the other project", check_foreign_link)

        def check_saved_query():
            saved = cli_json(binary, root_a, ["work", "saved-queries", "save", "open",
                "--actor", "alice", "--title", "Open", "--status", "To Do", "--json"])
            assert saved["scope"]["account"] == "local"
            as_bob = cli_json(binary, root_a, ["work", "saved-queries", "execute", "open",
                                               "--actor", "bob", "--json"])
            assert as_bob["scopeMatches"] is True
            ids = [item["taskId"] for item in as_bob["items"]]
            assert ids == ["TASK-1", "TASK-2"], ids
            by_id = {item["taskId"]: item for item in as_bob["items"]}
            assert by_id["TASK-2"]["isAssignee"] is True  # projected for the executor
            # Copying the definition file into project B conserves
            # the foreign scope there: execution returns no hits.
            src = root_a / "backlog/.work/saved-queries.json"
            dst_dir = root_b / "backlog/.work"
            dst_dir.mkdir(parents=True, exist_ok=True)
            shutil.copy(src, dst_dir / "saved-queries.json")
            foreign = cli_json(binary, root_b, ["work", "saved-queries", "execute", "open",
                                                "--actor", "alice", "--json"])
            assert foreign["scopeMatches"] is False, foreign
            assert foreign["items"] == [], foreign
        case("scenario_saved_query_grants_no_access", "AC3",
             "saved query executes for another actor over authorized data; copied foreign definition returns zero hits", check_saved_query)

        def check_panels():
            capsule = cli_json(binary, root_a, ["context", "TASK-1", "--json"])
            semantic = cli_json(binary, root_a, ["task", "semantic-explain", "TASK-1",
                                                 "--actor", "alice", "--json"])
            panels = cli_json(binary, root_a, ["work", "panels", "TASK-1",
                                               "--actor", "alice", "--json"])
            assert panels["context"]["capsule"]["identity"] == capsule["identity"]
            assert panels["context"]["capsule"]["data"] == capsule["data"]
            assert panels["eligibility"]["section"] == semantic["eligibility"]
            assert panels["evidence"]["section"] == semantic["evidence"]
            assert panels["evidence"]["section"]["criteria"][0]["status"] == "verified"
            assert panels["eligibility"]["meta"]["source"] == "local-file-claims"
            assert panels["evidence"]["meta"]["source"] == "local-evidence-store"
            assert panels["context"]["meta"]["status"] == "complete"
            assert str(root_a) not in json.dumps(panels)
        case("scenario_panels_same_services", "AC5",
             "panels embed identical capsule/semantic DTOs; evidence verified; no server paths", check_panels)

        def check_api_scope():
            nonlocal server
            server = BrowserServer(binary, root_a)
            status, shell = server.call("GET", "/api/work/shell?actor=alice")
            assert status == 200, (status, shell)
            local_scope = shell["scope"]
            status, mine = server.call("GET", "/api/work/my-work?actor=alice")
            assert status == 200 and len(mine["items"]) == 2, (status, mine)
            status, switched = server.call("POST", "/api/work/scope", {
                "account": "other-tenant", "projectId": "proj-b",
                "sourceId": "src-b", "actor": "alice"})
            assert status == 200 and switched["purged"] >= 1, (status, switched)
            status, mine = server.call("GET", "/api/work/my-work?actor=alice")
            assert status == 200 and mine["items"] == [], (status, mine)
            assert mine["scope"]["account"] == "other-tenant"
            status, panels = server.call("GET", "/api/work/tasks/TASK-1/panels?actor=alice")
            assert status == 404, (status, panels)
            status, shell2 = server.call("GET", "/api/work/shell?actor=alice")
            assert shell2["cachedViews"] == 0 and shell2["sources"] == [], shell2
            status, _ = server.call("POST", "/api/work/scope", {
                "account": local_scope["account"],
                "projectId": local_scope["projectId"],
                "sourceId": local_scope["sourceId"], "actor": "alice"})
            assert status == 200
            status, mine = server.call("GET", "/api/work/my-work?actor=alice")
            assert status == 200 and len(mine["items"]) == 2, (status, mine)
            status, panels = server.call("GET", "/api/work/tasks/TASK-1/panels?actor=alice")
            assert status == 200 and panels["taskId"] == "TASK-1", (status, panels)
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
            server = None
        case("scenario_api_scope_switch_purge", "AC1/AC5",
             "browser API: scope switch purges caches; previous-scope panels answer 404; switching back restores", check_api_scope)

        def check_tui_refusal():
            proc = run_bin(binary, root_a, ["work", "my-work", "--tui", "--actor", "alice"])
            assert proc.returncode != 0
            assert "interactive terminal" in proc.stderr, proc.stderr
        case("scenario_tui_requires_terminal", "AC4",
             "TUI entry refuses without a TTY (visual journey NOT_RUN here; pure transitions covered by unit tests)", check_tui_refusal)
    finally:
        if server is not None:
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
        shutil.rmtree(root_a, ignore_errors=True)
        shutil.rmtree(root_b, ignore_errors=True)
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
        "task": "HDB-39",
        "milestone": "UX-01",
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
            "Superficie elegida: motor puro en hodei-boards-core::experience consumido por CLI (work), API local (/api/work/*) y TUI (vista My Work), sobre los mismos servicios que los agentes (capsula AG-02, claims/eligibilidad AG-01, evidencia AG-03, semantica SEM-01, federacion HST-04). La UI React preconstruida no se toco: en el repo solo existen assets compilados, sin fuente editable.",
            "AC4 visual/manual: NOT_RUN en este entorno sin TTY. El recorrido de teclado/foco/estados/masas se verifico con tests de transiciones puras (FocusList de core y App de la TUI: j/k, Home/End, pagina, Space, Enter, copia masiva, vacio/error/carga sin filas viejas). Queda pendiente la comprobacion visual real en terminal (foco REVERSED visible, textos de estado y legibilidad a 80x24) en una sesion interactiva.",
            "Claims hosted: sin servicio de claims compuesto el gate declara claimRole unknown (nunca libre ni retenido inventado); con servicio, el titular ajeno se lava igual que en eligibility (solo se expone el propio), por lo que la referencia de ejecucion de agente de terceros solo es visible en el perfil local y para el propio principal.",
            "Administracion de fuentes hosted por la API local: una unica fuente del gate con sync unknown declarado (la federacion no esta compuesta en esa superficie). La administracion federada completa (visibles/administrables segun Authz, sync por proveedor, conteo anonimo de retenidas) se ejercito en composicion con un adapter falso etiquetado como fixture local; ningun proveedor remoto real fue ejercido.",
            "Escrituras de consultas guardadas en hosted: cerradas (el gate exige WriteSource y el handler responde 503); la ejecucion si esta disponible sobre el corpus visible. El almacen local de consultas escribe con rename atomico sin lock de proceso: escritores simultaneos CLI+API pueden pisarse (ultimo gana).",
            "Deep links: se autorizan al abrir contra el scope actual y el corpus autorizado del momento (local: corpus completo incl. archivadas, paridad con la capsula; hosted: corpus activo visible). Un enlace de otro scope y una tarea ausente responden el mismo 404 uniforme en API y el mismo stderr en CLI.",
            "Scope por API local: el proceso sirve un solo proyecto; cambiar a un scope foraneo purga caches y deja la vista vacia (no abre otro proyecto). El cambio multi-proyecto real sigue viviendo en el router workspace y en el perfil hosted existentes.",
            "My Work incluye asignacion humana y claim vigente del principal; la ejecucion de agente ajena no incluye la tarea por si sola (solo se referencia). La actividad autorizada adicional (evidencia producida, claims liberados) no se incluye en esta entrega.",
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
