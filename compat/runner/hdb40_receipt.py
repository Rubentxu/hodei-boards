#!/usr/bin/env python3
"""HDB-40 (UX-02) receipt: planning by teams and iterations.

Runs the new planning suites (pure core planning rules, surgical
extension writer, CLI integration) plus the regression suites this
surface touches (work experience UX-01, portable extension EXT-01,
planning HDB-11, local API, execution receipts, ops recovery,
hosted authorization/claims/isolation, semantic query, context
capsule), then drives the built binary end-to-end in temporary
projects (under $TMPDIR when set): a Kanban project with no
planning fields stays byte-identical while planning is armed on
one task, assignment preserves foreign frontmatter, known
extension identity/links and unknown extension fields, the fixed
Backlog.md oracle edits an assigned task and preserves the
`hodei.planning` block verbatim (original -> Rust -> original
round-trip), hierarchy is distinguished from dependencies,
circular links are rejected without writes, the bulk iteration
change previews and applies per task with conflicts kept and
idempotent retries, and the browser API serves planning views
under scope switching without leaking the previous scope. Writes
compat/evidence/hdb-40/receipt.json with per-AC verdicts. No case
is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb40_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-40 when reachable, else
<repo>/target); TMPDIR chooses where temporary projects live;
HDB40_ORACLE_BIN overrides the fixed oracle binary location.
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-40" / "receipt.json"

CASES = [
    ("planning::tests::iteration_view_groups_by_configured_statuses_without_scope_leak", "AC4", "unit: iteration view groups by configured statuses; foreign scope never appears"),
    ("planning::tests::backlog_view_shows_unassigned_and_not_interpreted_separately", "AC4", "unit: backlog shows unassigned apart from not-interpreted extension"),
    ("planning::tests::filter_matches_planning_clauses", "AC4", "unit: team/iteration/unassigned filter clauses over the shared WorkFilter"),
    ("planning::tests::hierarchy_distinguishes_parent_from_dependencies", "AC3", "unit: parent/children apart from dependencies/dependents"),
    ("planning::tests::parent_and_dependency_cycles_are_rejected_with_paths", "AC3", "unit: circular parent and dependency links rejected naming the path"),
    ("planning::tests::bulk_preview_keeps_conflicts_per_task_and_is_idempotent_input", "AC5", "unit: bulk preview per-task outcomes; foreign and absent ids answer identically; completed/cyclic conflict"),
    ("extension::tests::patch_inserts_extension_block_without_touching_other_lines", "AC1/AC2", "unit: inserting the extension preserves every baseline line and is idempotent"),
    ("extension::tests::patch_updates_existing_planning_preserving_unknown_extension_fields", "AC2", "unit: updating planning changes only its line; unknown extension fields survive"),
    ("extension::tests::patch_clears_fields_and_drops_the_empty_planning_block", "AC2", "unit: clearing fields drops the empty block and keeps identity/links"),
    ("extension::tests::patch_refuses_unknown_version_flow_duplicates_and_bad_values", "AC2/AC3", "unit: unknown version, flow style, duplicates and bad values refused fail-closed"),
    ("kanban_project_without_iterations_is_untouched_by_planning", "AC1", "cli: Kanban project works with no iterations; arming planning changes only extension lines of one task"),
    ("assign_preserves_foreign_extension_and_document", "AC2", "cli: assignment + portable export preserve foreign frontmatter, identity, links, unknown fields and body"),
    ("hierarchy_cli_distinguishes_parent_from_dependencies", "AC3", "cli: hierarchy view keeps parent/children apart from dependencies/dependents"),
    ("circular_parent_and_dependency_links_are_rejected_without_writes", "AC3", "cli: circular parent view, circular CLI dependency edit and hand-written dependency cycle rejected without writes"),
    ("iteration_view_uses_configured_statuses_and_declares_absent_data", "AC4", "cli: configured statuses (Spanish project), unconfigured group, absent metrics declared, unassigned never own work"),
    ("iteration_view_in_other_project_does_not_show_foreign_tasks", "AC1/AC4", "cli: same iteration name in another project shows none of the foreign tasks"),
    ("bulk_move_preview_and_per_task_conflicts", "AC5", "cli: preview writes nothing; apply moves only applicable tasks; conflicts per task; retry idempotent"),
    ("bulk_preview_conflicts_on_surgical_shapes", "AC5", "cli: bulk preview simulates the surgical writer (flow, duplicated, nested) and previews conflict with the apply reason without writing (P2-1)"),
    ("backlog_declares_flow_tabs_and_duplicate_root_not_interpreted", "AC4", "cli: flow, tab-indented and duplicate-root planning declared planning-not-interpreted, never unassigned, and never written (P2-2/P2-3)"),
    ("extension::tests::planning_reader_declares_surgical_shapes_uninterpretable", "AC2/AC4", "unit: planning reader declares flow/duplicated/nested/tab/duplicate-root uninterpretable while unknown extension fields stay known and patchable"),
]

SUITES = [
    ("planning_work", ["cargo", "test", "-p", "hodei-boards", "--test", "planning_work"]),
    ("planning_core", ["cargo", "test", "-p", "hodei-boards-core", "planning::"]),
    ("experience_core", ["cargo", "test", "-p", "hodei-boards-core", "experience::"]),
    ("extension_writer", ["cargo", "test", "-p", "hodei-boards-backlog", "extension::"]),
    ("work_experience", ["cargo", "test", "-p", "hodei-boards", "--test", "work_experience"]),
    ("extension_cli", ["cargo", "test", "-p", "hodei-boards", "--test", "extension"]),
    ("planning_hdb11", ["cargo", "test", "-p", "hodei-boards", "--test", "planning"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("execution_receipts", ["cargo", "test", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("ops_recovery", ["cargo", "test", "-p", "hodei-boards", "--test", "ops_recovery"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("hosted_claims", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("hosted_isolation", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_isolation"]),
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-40"
        if candidate.is_dir():
            return candidate
    return REPO / "target"


def oracle_bin():
    env = os.environ.get("HDB40_ORACLE_BIN")
    if env:
        candidate = Path(env)
        return candidate if candidate.is_file() else None
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "oracle-bin" / "backlog-oracle-236629be"
        if candidate.is_file():
            return candidate
        candidate = ancestor / "oracle-bin" / "backlog-oracle-236629be"
        if candidate.is_file():
            return candidate
    return None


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


def make_project(tag):
    root = Path(tempfile.mkdtemp(prefix=f"hdb40-{tag}-", dir=str(tmp_root())))
    for rel in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
                "backlog/decisions"]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(
        'project_name: "Receipt ' + tag + '"\ndefault_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\nlabels: []\n'
        'date_format: "yyyy-mm-dd"\ntask_prefix: "TASK"\n'
    )
    return root


def write_task(root, filename, content):
    path = root / "backlog/tasks" / filename
    path.write_text(content)
    return path


def plain_task(task_id, title, status, assignee_block, extra="", body=""):
    return (
        f"---\nid: {task_id}\ntitle: {title}\nstatus: {status}\n{assignee_block}"
        f"created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n{extra}---\n\n"
        f"## Description\n\nBody {task_id}. {body}\n"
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


def snapshot_tasks(root):
    tasks_dir = root / "backlog/tasks"
    return {
        path.name: path.read_bytes()
        for path in sorted(tasks_dir.glob("*.md"))
    }


def groups_by_key(view):
    return {group["key"]: group for group in view["groups"]}


def item_ids(group):
    return [item["taskId"] for item in group["items"]]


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
    """End-to-end drives in temporary projects. Returns (cases, residuals)."""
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
        write_task(root, "task-1 - First.md", plain_task(
            "TASK-1", "First", "To Do", "assignee:\n  - '@alice'\n",
            body="\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 It works\n<!-- AC:END -->\n"))
        rich_task2 = (
            "---\nid: TASK-2\ntitle: Second\nstatus: Done\nassignee: []\n"
            "created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n"
            "hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n"
            "    taskId: 'TASK-2'\n    incarnation: 'inc-01'\n  planning:\n    team: 'core'\n"
            "    iteration: '2026-11'\n  reviewed_by: keeper\n---\n\n## Description\n\nBody TASK-2.\n"
        )
        write_task(root, "task-2 - Second.md", rich_task2)
        child = (
            "---\nid: TASK-3\ntitle: Child\nstatus: To Do\nassignee: []\n"
            "created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n  - TASK-2\n"
            "parent_task_id: TASK-1\n---\n\n## Description\n\nBody TASK-3.\n"
        )
        write_task(root, "task-3 - Child.md", child)

        def check_kanban_and_oracle():
            before = snapshot_tasks(root)
            backlog = cli_json(binary, root, ["plan", "backlog", "--json"])
            groups = groups_by_key(backlog)
            assert item_ids(groups["unassigned"]) == ["TASK-1", "TASK-3"], backlog
            assert item_ids(groups["2026-11"]) == ["TASK-2"], backlog
            assert snapshot_tasks(root) == before, "read views wrote bytes"
            assigned = cli_json(binary, root, ["plan", "assign", "TASK-1",
                "--team", "core", "--iteration", "2026-12", "--json"])
            assert assigned["changed"] is True, assigned
            after = snapshot_tasks(root)
            assert after["task-2 - Second.md"] == before["task-2 - Second.md"]
            assert after["task-3 - Child.md"] == before["task-3 - Child.md"]
            text1 = after["task-1 - First.md"].decode()
            assert "    iteration: '2026-12'" in text1, text1
            assert "status: To Do" in text1 and "#1 It works" in text1, text1
            assert "updated_date" not in text1, text1
            oracle = oracle_bin()
            assert oracle is not None, "oracle binary not found (HDB40_ORACLE_BIN)"
            proc = run_bin(oracle, root, ["task", "edit", "TASK-1", "--add-label", "demo", "--plain"])
            assert proc.returncode == 0, f"oracle edit failed: {proc.stdout} {proc.stderr}"
            roundtripped = (root / "backlog/tasks/task-1 - First.md").read_text()
            assert "    team: 'core'" in roundtripped, roundtripped
            assert "    iteration: '2026-12'" in roundtripped, roundtripped
            assert "demo" in roundtripped, roundtripped
            view = cli_json(binary, root, ["plan", "iteration", "2026-12", "--json"])
            assert item_ids(groups_by_key(view)["To Do"]) == ["TASK-1"], view
            residuals.append({"oracle": str(oracle)})
        case("scenario_kanban_armed_and_oracle_roundtrip", "AC1/AC2",
             "Kanban armed by one assignment (only extension lines); oracle edit preserves hodei.planning verbatim and Rust still reads it", check_kanban_and_oracle)

        def check_hierarchy():
            view = cli_json(binary, root, ["plan", "hierarchy", "TASK-3", "--json"])
            assert view["parentTaskId"] == "TASK-1", view
            assert view["ancestors"] == ["TASK-1"], view
            assert view["dependencies"][0]["taskId"] == "TASK-2", view
            assert view["dependencies"][0]["state"] == "resolved-completed", view
            parent = cli_json(binary, root, ["plan", "hierarchy", "TASK-1", "--json"])
            assert parent["childrenTaskIds"] == ["TASK-3"], parent
            assert parent["dependencies"] == [], parent
        case("scenario_hierarchy_vs_dependencies", "AC3",
             "hierarchy separates native parent from direct dependencies", check_hierarchy)

        def check_bulk():
            before = snapshot_tasks(root)
            preview = cli_json(binary, root, ["plan", "move-iteration", "2027-01",
                "--tasks", "TASK-1,TASK-2,TASK-99", "--json"])
            assert preview["previewOnly"] is True, preview
            by_id = {entry["taskId"]: entry for entry in preview["entries"]}
            assert by_id["TASK-1"]["action"] == "apply", by_id
            assert by_id["TASK-2"]["action"] == "conflict", by_id
            assert "completed" in by_id["TASK-2"]["reason"], by_id
            assert by_id["TASK-99"]["action"] == "conflict", by_id
            assert snapshot_tasks(root) == before, "preview wrote bytes"
            applied = cli_json(binary, root, ["plan", "move-iteration", "2027-01",
                "--tasks", "TASK-1,TASK-2,TASK-99", "--apply", "--json"])
            by_id = {entry["taskId"]: entry for entry in applied["entries"]}
            assert by_id["TASK-1"]["action"] == "applied", by_id
            assert by_id["TASK-2"]["action"] == "conflict", by_id
            assert by_id["TASK-99"]["action"] == "conflict", by_id
            mid = snapshot_tasks(root)
            assert mid["task-2 - Second.md"] == before["task-2 - Second.md"]
            assert "    iteration: '2027-01'" in mid["task-1 - First.md"].decode()
            assert "  reviewed_by: keeper" in mid["task-2 - Second.md"].decode()
            retried = cli_json(binary, root, ["plan", "move-iteration", "2027-01",
                "--tasks", "TASK-1,TASK-2,TASK-99", "--apply", "--json"])
            by_id = {entry["taskId"]: entry for entry in retried["entries"]}
            assert by_id["TASK-1"]["action"] == "unchanged", by_id
            assert snapshot_tasks(root) == mid, "idempotent retry wrote bytes"
        case("scenario_bulk_preview_apply_idempotent", "AC5",
             "bulk preview writes nothing; apply moves only applicable tasks; retry is byte-idempotent", check_bulk)

        def check_api_scope():
            nonlocal server
            server = BrowserServer(binary, root)
            status, view = server.call("GET", "/api/work/iteration?iteration=2027-01")
            assert status == 200, (status, view)
            assert item_ids(groups_by_key(view)["To Do"]) == ["TASK-1"], view
            status, backlog = server.call("GET", "/api/work/backlog")
            assert status == 200 and backlog["totalItems"] == 3, (status, backlog)
            # Cache a derived view the way the shell does, so the
            # scope switch below has something real to purge.
            status, mine = server.call("GET", "/api/work/my-work?actor=alice")
            assert status == 200 and mine["items"], (status, mine)
            status, shell = server.call("GET", "/api/work/shell?actor=alice")
            assert status == 200, (status, shell)
            local_scope = shell["scope"]
            status, switched = server.call("POST", "/api/work/scope", {
                "account": "other-tenant", "projectId": "proj-b",
                "sourceId": "src-b", "actor": "alice"})
            assert status == 200 and switched["purged"] >= 1, (status, switched)
            status, foreign = server.call("GET", "/api/work/iteration?iteration=2027-01")
            assert status == 200 and foreign["totalItems"] == 0, (status, foreign)
            assert "First" not in json.dumps(foreign), foreign
            status, _ = server.call("GET", "/api/work/hierarchy/TASK-3")
            assert status == 404, (status, _)
            status, _ = server.call("POST", "/api/work/scope", {
                "account": local_scope["account"],
                "projectId": local_scope["projectId"],
                "sourceId": local_scope["sourceId"], "actor": "alice"})
            assert status == 200
            status, restored = server.call("GET", "/api/work/iteration?iteration=2027-01")
            assert status == 200 and restored["totalItems"] == 1, (status, restored)
            status, hierarchy = server.call("GET", "/api/work/hierarchy/TASK-3")
            assert status == 200 and hierarchy["parentTaskId"] == "TASK-1", (status, hierarchy)
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
            server = None
        case("scenario_api_scope_switch_no_leak", "AC1/AC4",
             "browser API: planning views follow shell scope; foreign scope returns empty views and 404 hierarchy", check_api_scope)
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
        "task": "HDB-40",
        "milestone": "UX-02",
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
            "Extensión: equipo/tipo/iteración viven solo en hodei.planning (EXT-01 v1) de la propia tarea; el escritor quirúrgico edita solo esas líneas y rechaza sin escribir versión desconocida, bloque no parseable, estilo flow, duplicados y valores anidados bajo campos tocados.",
            "IDEMPOTENCIA Y COMPLETADAS: repetir assign/massive no cambia bytes; en la masiva una tarea completada (estado terminal configurado) es conflicto y nunca se mueve, mientras que la asignación individual explícita a una tarea completada no archivada sí se permite y así se declara; las archivadas se rechazan como solo lectura.",
            "JERARQUÍA: se reutiliza parent_task_id nativo tal cual (crear con --parent o editar con el original); no se añadió reasignación de padre por CLI en esta tarea, y los ciclos de padre solo pueden venir de ficheros editados a mano o por el original: las vistas y la masiva los detectan y rechazan/preservan sin escrituras parciales.",
            "VISTAS: leen el corpus activo (las archivadas quedan fuera, igual que My Work); la proyección hosted sin bytes de fichero lee raw_content y declara planificación ausente en vez de interpretarla; la ruta hosted de planificación se ejercitó solo a nivel de composición/scope puro, sin servidor alojado real en este runner.",
            "SIN TUI: no hay superficie de planificación en la TUI; CLI y API local consumen el mismo motor puro de core. La superficie React preconstruida no se tocó (sin fuente editable en el repo).",
            "ORÁCULO: la ida/vuelta original->Rust->original se ejercitó con el binario fijado backlog-oracle-236629be (edit --add-label) solo si el binario está presente (HDB40_ORACLE_BIN o lab/oracle-bin); si falta, ese escenario se registra FAIL/NOT_RUN y nunca PASS.",
            "TEMPORALES: los proyectos del escenario viven bajo $TMPDIR (en esta corrida, lab/tmp-hdb40) porque /tmp estaba al 99%; el runner respeta TMPDIR cuando está definido.",
            "SIN MÉTRICAS: ninguna vista calcula capacidad, puntos, velocidad ni productividad; absentData los declara ausentes en cada vista y ningún ítem lleva esos campos.",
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
