#!/usr/bin/env python3
"""HDB-41 (UX-03) receipt: portfolio and unlocks across projects.

Runs the new portfolio suites (pure core rules and the CLI/API
multi-project integration) plus the regression suites this
surface touches (planning UX-02, work experience UX-01, planning
HDB-11, execution receipts, ops recovery, hosted authorization /
claims / isolation, semantic query, context capsule, local API
and federation HST-04), then drives the built binary end-to-end
in two temporary projects (under $TMPDIR when set): the same
TASK-1 id in both projects stays distinct under the complete
global key, a portable link crosses only to its authorized
owner (uniform not-found otherwise), a shared descendant is
counted once, unknown dependencies are never unblocked, a down
source degrades to partial coverage while the rest stays useful,
rebuilding the derived index writes no task byte, editing
through the portfolio returns the owning source receipt, and
the browser API returns the same authorized view as the CLI.
Writes compat/evidence/hdb-41/receipt.json with per-AC verdicts.
No case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb41_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-41 when reachable, else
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-41" / "receipt.json"

CASES = [
    ("portfolio::tests::same_visible_id_in_two_sources_stays_distinct_and_global_link_crosses_to_owner", "AC1", "unit: same visible id in two sources stays distinct; portable links cross to the owner"),
    ("portfolio::tests::open_link_to_foreign_or_missing_owner_is_one_uniform_not_found", "AC1", "unit: foreign owner, wrong incarnation and missing task answer one uniform not-found"),
    ("portfolio::tests::shared_descendant_is_counted_once_and_unlockable_names_sole_blocker", "AC2", "unit: shared descendant counted once; unlockable names the sole remaining blocker"),
    ("portfolio::tests::unknown_dependency_is_never_ready_or_unblocked", "AC2", "unit: unknown dependency is never ready or unblocked and never unlocks"),
    ("portfolio::tests::down_or_stale_source_is_partial_with_served_revision_and_others_stay_useful", "AC3", "unit: down and stale sources are partial with served revision; other sources stay useful"),
    ("portfolio::tests::denied_source_is_redacted_and_all_down_is_unknown_coverage", "AC3", "unit: denied source is redacted; no servable source is unknown coverage"),
    ("portfolio::tests::portfolio_key_round_trips_and_identity_converts", "AC1", "unit: complete global key round-trips and converts with the EXT-01 identity"),
    ("same_id_in_two_projects_stays_distinct_and_link_crosses_to_owner", "AC1", "cli: two projects with TASK-1 keep distinct tasks; opens reach only the owner; foreign/wrong/missing are uniform"),
    ("shared_descendant_counted_once_unknown_never_unblocked_parent_not_blocker", "AC2", "cli: shared descendant counted once across paths/projects; unknown never unblocked; parent is not a blocker"),
    ("down_source_is_partial_useful_and_rebuild_writes_no_byte", "AC3/AC4", "cli: down source is partial and useful; rebuild re-derives with every task byte identical"),
    ("stale_source_keeps_served_revision_and_dependents_stay_unknown", "AC3", "adapter: stale source keeps its served git revision; dependents into it stay unknown"),
    ("edit_through_portfolio_uses_owner_service_and_returns_receipt", "AC4", "cli: portfolio edit goes through the owning source, returns receipt/revision; stale and foreign edits write nothing"),
    ("api_and_cli_return_the_same_authorized_portfolio", "AC5", "api/cli: same authorized portfolio (modulo clock fields), API edit receipt, foreign shell scope answers empty unknown"),
    ("portfolio::tests::dependency_cycle_is_blocked_without_self_blocker_or_unlock", "AC2", "unit: dependency cycle stays blocked, root never lists/counts itself, no cycle pair is unlockable; healthy sole blocker intact"),
    ("portfolio::tests::self_dependency_is_blocked_without_counting_itself", "AC2", "unit: self-dependency stays blocked with empty transitive blockers, zero unique count and no unlock pair"),
    ("portfolio::tests::exact_duplicate_key_open_is_uniform_not_found", "AC1", "unit: exact duplicate key in one source opens as the same uniform not-found as an absent task"),
    ("cycle_and_self_dependency_list_blocked_without_self_counting_or_unlocking", "AC2", "cli: cycle and self-dependency list blocked without self-counting or unlock pairs; healthy pair intact"),
    ("dirty_git_source_is_partial_with_dirty_revision_and_new_content_served", "AC3", "cli: uncommitted source content is served under a HEAD+dirty declaration with partial coverage, never under HEAD alone"),
    ("tasks_path_replaced_by_file_is_unavailable_partial_keeping_head", "AC3", "cli: backlog/tasks replaced by a file degrades the source to unavailable (failedSources>=1) keeping HEAD; the rest stays useful"),
    ("future_view_instant_declares_stale_through_cli_now", "AC3", "cli: --now far in the future over --max-age declares stale by age for real (sources observed at load)"),
    ("exact_duplicate_key_open_is_uniform_not_found_and_edit_writes_nothing", "AC1", "cli: exact duplicate key open is uniform task not found identical to absent; edit writes nothing"),
]

SUITES = [
    ("portfolio_work", ["cargo", "test", "-p", "hodei-boards", "--test", "portfolio_work"]),
    ("portfolio_core", ["cargo", "test", "-p", "hodei-boards-core", "portfolio::"]),
    ("planning_work", ["cargo", "test", "-p", "hodei-boards", "--test", "planning_work"]),
    ("work_experience", ["cargo", "test", "-p", "hodei-boards", "--test", "work_experience"]),
    ("planning_hdb11", ["cargo", "test", "-p", "hodei-boards", "--test", "planning"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("federation", ["cargo", "test", "-p", "hodei-boards", "--test", "federation"]),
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
        candidate = ancestor / "lab" / "targets" / "hdb-41"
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


def make_project(tag, name):
    root = Path(tempfile.mkdtemp(prefix=f"hdb41-{tag}-", dir=str(tmp_root())))
    for rel in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
                "backlog/decisions"]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(FULL_CONFIG.format(name=name))
    return root


def write_task(root, filename, task_id, title, status, deps=(), parent=None, identity=None):
    if deps:
        deps_block = "dependencies:\n" + "".join(f"  - {dep}\n" for dep in deps)
    else:
        deps_block = "dependencies: []\n"
    parent_block = f"parent_task_id: {parent}\n" if parent else ""
    identity_block = ""
    if identity:
        account, source, incarnation = identity
        identity_block = (
            "hodei:\n  schemaVersion: 1\n  identity:\n"
            f"    account: '{account}'\n    sourceId: '{source}'\n"
            f"    taskId: '{task_id}'\n    incarnation: '{incarnation}'\n"
        )
    path = root / "backlog/tasks" / filename
    path.write_text(
        f"---\nid: {task_id}\ntitle: {title}\nstatus: {status}\nassignee: []\n"
        f"created_date: '2026-01-01T00:00:00Z'\nlabels: []\n{deps_block}"
        f"{parent_block}{identity_block}---\n\n## Description\n\nBody {task_id}.\n"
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


def snapshot_tasks(roots):
    out = {}
    for root in roots:
        tasks_dir = root / "backlog/tasks"
        for path in sorted(tasks_dir.glob("*.md")):
            out[f"{root.name}:{path.name}"] = path.read_bytes()
    return out


def entry_by_key(view, canonical):
    for entry in view["entries"]:
        if entry["canonicalKey"] == canonical:
            return entry
    raise AssertionError(f"entry {canonical} missing in {view}")


def strip_clock_fields(value):
    if isinstance(value, dict):
        value.pop("observedAtUnix", None)
        value.pop("ageSeconds", None)
        for child in value.values():
            strip_clock_fields(child)
    elif isinstance(value, list):
        for child in value:
            strip_clock_fields(child)
    return value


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
    """End-to-end drives in two temporary projects."""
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

    alpha = make_project("alpha", "Alpha")
    beta = make_project("beta", "Beta")
    server = None
    try:
        write_task(alpha, "task-1 - Alpha one.md", "TASK-1", "Alpha one", "To Do",
                   identity=("acme", "src-a", "a1"))
        write_task(alpha, "task-2 - Alpha two.md", "TASK-2", "Alpha two", "To Do",
                   deps=["boards://acme/src-b/TASK-5@s1"])
        write_task(alpha, "task-3 - Alpha three.md", "TASK-3", "Alpha three", "To Do",
                   deps=["TASK-1", "boards://acme/src-b/TASK-5@s1"])
        write_task(alpha, "task-4 - Alpha four.md", "TASK-4", "Alpha four", "To Do",
                   deps=["TASK-99"])
        write_task(alpha, "task-6 - Alpha six.md", "TASK-6", "Alpha six", "To Do",
                   deps=["TASK-1"])
        write_task(alpha, "task-8 - Alpha eight.md", "TASK-8", "Alpha eight", "To Do",
                   parent="TASK-1")
        write_task(beta, "task-1 - Beta one.md", "TASK-1", "Beta one", "To Do",
                   identity=("acme", "src-b", "b1"))
        write_task(beta, "task-5 - Shared.md", "TASK-5", "Shared", "To Do",
                   identity=("acme", "src-b", "s1"))
        write_task(beta, "task-7 - Beta seven.md", "TASK-7", "Beta seven", "Done")

        both = ["--source", str(alpha), "--source", str(beta)]

        def check_same_id_and_links():
            before = snapshot_tasks([alpha, beta])
            view = cli_json(binary, alpha, ["portfolio", "list", *both, "--json"])
            assert view["coverageStatus"] == "complete", view
            assert view["totalItems"] == 9, view
            one_a = entry_by_key(view, "acme/src-a/Alpha/TASK-1@a1")
            one_b = entry_by_key(view, "acme/src-b/Beta/TASK-1@b1")
            assert one_a["title"] == "Alpha one" and one_b["title"] == "Beta one", view
            three = entry_by_key(view, "local/Alpha/Alpha/TASK-3")
            bare = [d for d in three["dependencies"] if d["written"] == "TASK-1"][0]
            assert bare["resolvedKey"] == "acme/src-a/Alpha/TASK-1@a1", bare
            for link in ["boards://acme/src-b/TASK-1@b1", "acme/src-b/Beta/TASK-1@b1"]:
                opened = cli_json(binary, beta, ["portfolio", "open", link, *both, "--json"])
                assert opened["title"] == "Beta one", opened
            for link in ["acme/src-a/Alpha/TASK-1@zz", "acme/src-a/Alpha/TASK-9"]:
                proc = run_bin(binary, alpha, ["portfolio", "open", link, *both, "--json"])
                assert proc.returncode != 0, link
                assert "task not found" in proc.stdout + proc.stderr, (link, proc.stdout, proc.stderr)
            proc = run_bin(binary, alpha, ["portfolio", "open", "boards://acme/src-b/TASK-1@b1",
                                           "--source", str(alpha), "--json"])
            assert proc.returncode != 0
            assert "task not found" in proc.stdout + proc.stderr, proc.stdout + proc.stderr
            assert snapshot_tasks([alpha, beta]) == before, "read views wrote bytes"
        case("scenario_same_id_distinct_links_no_oracle", "AC1",
             "same TASK-1 in both projects stays distinct; links cross only to the owner; foreign/wrong/missing are uniform", check_same_id_and_links)

        def check_shared_and_unknown():
            view = cli_json(binary, alpha, ["portfolio", "list", *both, "--json"])
            assert view["uniqueBlockerCount"] == 2, view
            shared = entry_by_key(view, "acme/src-b/Beta/TASK-5@s1")
            assert shared["unlocks"] == ["local/Alpha/Alpha/TASK-2"], shared
            pairs = sorted((p["blockerKey"], p["dependentKey"]) for p in view["unlockable"])
            assert pairs == [
                ("acme/src-a/Alpha/TASK-1@a1", "local/Alpha/Alpha/TASK-6"),
                ("acme/src-b/Beta/TASK-5@s1", "local/Alpha/Alpha/TASK-2"),
            ], pairs
            four = entry_by_key(view, "local/Alpha/Alpha/TASK-4")
            assert four["state"] == "unknown" and four["ready"] is False and four["unblocked"] is False, four
            eight = entry_by_key(view, "local/Alpha/Alpha/TASK-8")
            assert eight["state"] == "open" and eight["parentKey"] == "acme/src-a/Alpha/TASK-1@a1", eight
        case("scenario_shared_once_unknown_parent", "AC2",
             "shared descendant counted once; sole-blocker unlocks listed; unknown never unblocked; parent is not a blocker", check_shared_and_unknown)

        def check_down_and_rebuild():
            before = snapshot_tasks([alpha, beta])
            missing = alpha.parent / "no-such-project-hdb41"
            view = cli_json(binary, alpha, ["portfolio", "list", "--source", str(alpha),
                                            "--source", str(missing), "--json"])
            assert view["coverageStatus"] == "partial" and view["failedSources"] == 1, view
            assert view["totalItems"] == 6, view
            two = entry_by_key(view, "local/Alpha/Alpha/TASK-2")
            assert two["state"] == "unknown" and two["ready"] is False, two
            rebuilt = cli_json(binary, alpha, ["portfolio", "rebuild", *both, "--json"])
            assert rebuilt["coverageStatus"] == "complete" and rebuilt["totalItems"] == 9, rebuilt
            listed = cli_json(binary, alpha, ["portfolio", "list", *both, "--json"])
            assert listed["entries"] == rebuilt["entries"]
            assert snapshot_tasks([alpha, beta]) == before, "rebuild wrote bytes"
        case("scenario_down_partial_rebuild_bytes", "AC3/AC4",
             "down source is partial with the rest useful; rebuild leaves every task byte identical", check_down_and_rebuild)

        def check_edit_receipt():
            beta_before = snapshot_tasks([beta])
            view = cli_json(binary, alpha, ["portfolio", "list", *both, "--json"])
            observed = entry_by_key(view, "acme/src-a/Alpha/TASK-1@a1")["fileRevision"]
            report = cli_json(binary, alpha, ["portfolio", "edit", "acme/src-a/Alpha/TASK-1@a1",
                                              "--status", "In Progress",
                                              "--expected-revision", observed, *both, "--json"])
            assert report["receiptId"].startswith("rcpt-"), report
            assert report["revision"] == report["fileRevision"] != observed, report
            assert snapshot_tasks([beta]) == beta_before, "edit touched the foreign source"
            stale_before = snapshot_tasks([alpha, beta])
            proc = run_bin(binary, alpha, ["portfolio", "edit", "acme/src-a/Alpha/TASK-1@a1",
                                           "--status", "Done",
                                           "--expected-revision", observed, *both, "--json"])
            assert proc.returncode != 0, "stale edit must fail"
            assert snapshot_tasks([alpha, beta]) == stale_before, "stale edit wrote bytes"
            proc = run_bin(binary, alpha, ["portfolio", "edit", "boards://acme/src-b/TASK-1@b1",
                                           "--status", "Done", "--source", str(alpha), "--json"])
            assert proc.returncode != 0
            assert "task not found" in proc.stdout + proc.stderr
            assert snapshot_tasks([alpha, beta]) == stale_before
        case("scenario_edit_owner_receipt", "AC4",
             "portfolio edit returns the owning source receipt/revision; stale and foreign edits write nothing", check_edit_receipt)

        def check_api_parity():
            nonlocal server
            server = BrowserServer(binary, alpha)
            status, api_view = server.call("GET", "/api/work/portfolio")
            assert status == 200, (status, api_view)
            cli_view = cli_json(binary, alpha, ["portfolio", "list", "--json"])
            assert strip_clock_fields(api_view) == strip_clock_fields(cli_view), "API/CLI diverge"
            observed = entry_by_key(api_view, "acme/src-a/Alpha/TASK-1@a1")["fileRevision"]
            status, report = server.call("POST", "/api/work/portfolio/edit", {
                "link": "acme/src-a/Alpha/TASK-1@a1",
                "status": "Done",
                "expectedRevision": observed,
            })
            assert status == 200 and report["receiptId"].startswith("rcpt-"), (status, report)
            after = cli_json(binary, alpha, ["portfolio", "list", "--json"])
            edited = entry_by_key(after, "acme/src-a/Alpha/TASK-1@a1")
            assert edited["status"] == "Done" and edited["fileRevision"] == report["fileRevision"], edited
            status, shell = server.call("GET", "/api/work/shell?actor=alice")
            assert status == 200, (status, shell)
            status, _ = server.call("POST", "/api/work/scope", {
                "account": "other-tenant", "projectId": "proj-b",
                "sourceId": "src-b", "actor": "alice"})
            assert status == 200
            status, foreign = server.call("GET", "/api/work/portfolio")
            assert status == 200 and foreign["totalItems"] == 0, (status, foreign)
            assert foreign["coverageStatus"] == "unknown", foreign
            assert "Alpha one" not in json.dumps(foreign), foreign
            status, _ = server.call("POST", "/api/work/scope", {
                "account": shell["scope"]["account"],
                "projectId": shell["scope"]["projectId"],
                "sourceId": shell["scope"]["sourceId"], "actor": "alice"})
            assert status == 200
            status, restored = server.call("GET", "/api/work/portfolio")
            assert status == 200 and restored["totalItems"] == 6, (status, restored)
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
            server = None
        case("scenario_api_cli_parity_scope", "AC5",
             "browser API portfolio equals CLI (modulo clock fields); API edit receipt matches CLI state; foreign scope answers empty unknown", check_api_parity)
    finally:
        if server is not None:
            server.stop()
            residuals.append({"serverExit": server.proc.returncode})
        shutil.rmtree(alpha, ignore_errors=True)
        shutil.rmtree(beta, ignore_errors=True)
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
        "task": "HDB-41",
        "milestone": "UX-03",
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
            "CORPUS: las vistas leen el corpus activo de cada fuente (las archivadas quedan fuera, como en UX-01/UX-02); una dependencia a una tarea archivada o no incluida en la fuente pedida es desconocida, nunca resuelta.",
            "SUPERFICIES: la cartera multiproyecto es la CLI (--source repetible); la API local sirve el proyecto abierto como unica fuente y en el perfil alojado el corpus visible del principal (la edicion alojada sigue la ruta de federacion por fuente propietaria, no duplicada aqui).",
            "SIN TUI NI GRAFO INTERACTIVO: no hay superficie de cartera en la TUI ni grafo visual; CLI y API consumen el mismo motor puro y la lista/tabla es la proyeccion unica (sin BD de grafos y sin scheduler global de cartera).",
            "IDENTIDAD: la cuenta/fuente de la clave sale de la identidad portable EXT-01 valida de cada tarea (o del scope local si no hay identidad); una fuente local se nombra en cobertura por su identidad dominante cuando todas las identidades de la fuente coinciden.",
            "READINESS: la cartera reutiliza la semantica de dependencias directas por fuente propietaria (terminal/inicial configurados de cada proyecto); ready exige ademas el estado inicial configurado, y lo desconocido/stale/caido nunca se presenta como desbloqueado.",
            "TEMPORALES: los proyectos del escenario viven bajo $TMPDIR (lab/tmp-hdb41 en esta corrida) porque /tmp estaba al 99%; el runner respeta TMPDIR cuando esta definido y borra sus proyectos al terminar.",
            "GIT SUCIO (decision de la correccion): si el arbol servido difiere de HEAD en la ruta backlog de la fuente (modificado, staged o sin commitear, detectado con git status acotado a esa ruta), las tareas se sirven pero la cobertura es partial y la revision se declara HEAD con dirty=true (campo dirty de la fuente y revision.dirty); el SHA a secas nunca afirma que el contenido nuevo esta en HEAD. Sin HEAD no hay dirty que declarar.",
            "CORPUS ILEGIBLE: backlog/tasks ausente o sustituido por un fichero (u otro error de carga tras abrir el proyecto) degrada la fuente a unavailable con failedSources>=1 y revision HEAD conservada cuando existe; cero items solo con cobertura degradada declarada, nunca complete silencioso.",
            "ANTIGUEDAD CABLEADA: las fuentes locales se observan al cargar (reloj real en el adaptador) y --now fija el instante de la vista; una edad mayor que --max-age declara la fuente stale de verdad, ejercitable por CLI (--now/--max-age) y por el adaptador/motor con observed_at explicito. No queda declarada sin cablear.",
            "CICLOS: en un ciclo o auto-dependencia la raiz nunca es su propio bloqueante (no aparece en transitiveBlockerKeys ni en uniqueBlockerCount, estado blocked conservado) y unlockable suprime los pares cuyo bloqueante depende transitivamente del dependiente.",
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


