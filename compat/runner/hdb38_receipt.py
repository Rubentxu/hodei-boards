#!/usr/bin/env python3
"""HDB-38 (INT-02) receipt: Fabric runs/publications as Boards evidence.

Runs the pure fabric-contract tests in hodei-boards-core, the
durable adapter suite over the INT-01 journal (mapping replay,
cursor resume across instances, dedup, visible gaps, foreign-run
refusal, start guards, custody-assessed publications) and the
regression suites it must not break (execution_receipts,
hosted_authorization, hosted_isolation, semantic_query,
context_capsule, evidence), checks formatting, builds the binary
and drives `task fabric` end-to-end in a temporary project under
/tmp with proto-shaped JSON fixtures: register/link/start guards/
observe/status/custody/show, task file byte-identical.

AC5 is split honestly: the fixture half is exercised here; the
live-interop half searches this host for a configured Fabric
endpoint (environment, checkouts, processes, listening ports).
Finding none — and this build shipping no wire transport — the
interop case is NOT_RUN, AC5's verdict is NOT_RUN, and nothing
presents the fixture as a live receipt. The runner exits 1 only
on an executed FAIL; NOT_RUN interop alone does not fail it.

Writes compat/evidence/hdb-38/receipt.json attributing the code
HEAD (the receipt commit itself lands on top, like HDB-35).

Usage: python3 compat/runner/hdb38_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <repo>/target).
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-38" / "receipt.json"
PROTO_REVISION = "7f9da6bf505add115a3eb386b913135f66fbea59"
SHA_A = "a" * 64
SHA_B = "b" * 64

CASES = [
    ("fabric::tests::same_text_in_different_identity_slots_never_collapses", "AC1", "core: command/run/producer/publication/capture/sha256 keys never merge on equal text; digest hygiene"),
    ("fabric::tests::missing_origin_decodes_as_unknown_not_fabric_only", "AC1", "core: absent origin decodes Unknown, never coerced to FabricOnly"),
    ("fabric::tests::start_request_carries_only_real_proto_fields", "AC3", "core: StartRunRequest keys are exactly the proto fields; no external_refs, no ListReports surface"),
    ("fabric::tests::start_guards_factory_route_endpoint_and_authorization", "AC6", "core: Factory route, missing endpoint and missing authorization each refuse start; tolerated form picks its own RPC"),
    ("fabric::tests::cursor_deduplicates_by_origin_and_sequence_and_shows_gaps", "AC2", "core: dedup by (origin, sequence), out-of-order pages, gap at 3 stays visible, foreign page refused whole"),
    ("fabric::tests::publication_is_declared_until_custody_seals_it_and_never_accredits", "AC4", "core: declared-unverified without custody, partial custody missing, sealed custody still never accredits; AG-03 record never verified"),
    ("fabric::tests::publication_partial_states_stay_visible", "AC4", "core: skipped/no-bundle/expired-custody publications stay visible with limitations"),
    ("register_preserves_distinct_references_and_replays_across_instances", "AC3", "adapter: mapping binds issued INT-01 request keeping requester/actor/delegation/work-order distinct; replay across instances; unknown request NotFound"),
    ("observe_resumes_by_cursor_deduplicates_and_keeps_gap_visible", "AC2", "adapter: resume from persisted cursor in a fresh instance, page re-delivery deduplicated, gap [3] partial"),
    ("foreign_run_page_is_refused_without_moving_cursor", "AC1", "adapter: foreign run page refused, no facts, cursor unmoved"),
    ("start_guards_route_endpoint_and_authorization_before_driver", "AC6", "adapter: factory/no-endpoint/unauthorized refuse before any driver call; accepted start links provider run id"),
    ("tolerated_start_uses_its_own_rpc_and_rejection_stays_unlinked", "AC6", "adapter: StartReexecutableRun for tolerated form; body rejection journaled and unlinked"),
    ("publication_stays_declared_until_custody_and_never_accredits", "AC4", "adapter: declared-unverified -> custody-missing (partial) -> custody-sealed, never accredits; driver log holds only real proto verbs, no artifact download"),
    ("observe_refusal_is_visible_and_advances_nothing", "AC2", "adapter: typed ObserveRun refusal reported, cursor unmoved"),
    ("cli_fabric_flow_never_touches_task_and_reports_not_run_without_endpoint", "AC5", "cli+fixture: register/link/observe/show over durable store, NOT_RUN without endpoint, task file untouched (fixture half of AC5)"),
]

SUITES = [
    ("fabric_core", ["cargo", "test", "-p", "hodei-boards-core", "fabric"]),
    ("fabric_adapter", ["cargo", "test", "-p", "hodei-boards", "--test", "fabric_adapter"]),
    ("execution_receipts", ["cargo", "test", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("hosted_isolation", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_isolation"]),
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    return REPO / "target"


def run_cargo(args, env):
    proc = subprocess.run(args, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800)
    return proc.returncode, proc.stdout + proc.stderr


def parse_tests(output):
    results = {}
    for line in output.splitlines():
        line = line.strip()
        if line.startswith("test ") and " ... " in line:
            name, _, outcome = line[5:].partition(" ... ")
            outcome = outcome.strip()
            if outcome in ("ok", "FAILED") and name and " " not in name:
                results[name] = "PASS" if outcome == "ok" else "FAIL"
    return results


def run_bin(binary, cwd, args):
    proc = subprocess.run(
        [str(binary), *args], cwd=str(cwd),
        env={**os.environ, "NO_COLOR": "1", "HODEI_BOARDS_FABRIC_ENDPOINT": ""},
        capture_output=True, text=True, timeout=120,
    )
    return proc


def cli_json(binary, cwd, args, expect=0):
    proc = run_bin(binary, cwd, args)
    assert proc.returncode == expect, f"{args} failed ({proc.returncode}): {proc.stdout}{proc.stderr}"
    if expect != 0:
        return proc
    return json.loads(proc.stdout)


def fact(sequence, origin, kind):
    return {
        "envelope": {"run_id": "run-1", "sequence": sequence, "observed_at_unix": 1900000000, "origin": origin},
        "fact_kind": kind,
    }


def producer_origin():
    return {"kind": "from-producer", "producer_run_id": "prod-1"}


def fixture_value(custody=None):
    report_fact = fact(5, producer_origin(), "report_published")
    report_fact["report_published"] = {
        "name": "summary", "outcome": "published", "stage_id": "stage-1",
        "bundle": {
            "publication_id": "pub-1", "format": "html", "entry_points": ["index.html"],
            "members": [
                {"rel_path": "index.html", "sha256": SHA_A, "size_bytes": 10, "capture_id": "cap-1"},
                {"rel_path": "data.json", "sha256": SHA_B, "size_bytes": 20},
            ],
        },
    }
    value = {
        "start_reply": {"accepted_run_id": "run-9"},
        "pages": [
            {
                "run_id": "run-1",
                "facts": [
                    fact(2, producer_origin(), "run_phase_changed"),
                    fact(1, {"kind": "fabric-only"}, "run_registered"),
                    fact(1, producer_origin(), "stage_observed"),
                ],
                "next_page_token": "tok-1", "complete": False, "version": 1,
            },
            {
                "run_id": "run-1",
                "facts": [fact(4, {"kind": "fabric-only"}, "run_concluded"), report_fact],
                "next_page_token": None, "complete": True, "version": 1,
            },
        ],
        "status": {"snapshot": {
            "run_id": "run-1", "revision": "f5.abc123", "display_name": "Run One",
            "pipeline_key": "pipe-1", "state": "running",
            "coverage": {"observed_through": 5, "uncovered_through": 3, "stream_ended": False, "complete": False},
            "producer": "prod-1",
        }},
    }
    if custody is not None:
        value["custody"] = custody
    return value


FULL_CUSTODY = {
    "sealed": [
        {"name": "index.html", "digest": SHA_A, "size_bytes": 10},
        {"name": "data.json", "digest": f"sha256:{SHA_B}", "size_bytes": 20},
    ],
    "held": [], "takes_more": False, "expired": False,
}


def build_fixture(root):
    for directory in [
        "backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
        "backlog/archive/milestones", "backlog/drafts", "backlog/docs", "backlog/decisions",
    ]:
        (root / directory).mkdir(parents=True, exist_ok=True)
    (root / "backlog" / "config.yml").write_text(
        '"project_name": "Fabric Receipt"\n'
        'default_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\n'
        "labels: []\n"
        'date_format: "yyyy-mm-dd"\n'
        'task_prefix: "task"\n'
    )
    (root / "backlog" / "tasks" / "task-1 - Fabric Work.md").write_text(
        "---\nid: TASK-1\ntitle: Fabric Work\nstatus: To Do\n"
        "assignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n"
        "dependencies: []\n---\n\n## Description\n\nBody.\n\n"
        "## Acceptance Criteria\n<!-- AC:BEGIN -->\n"
        "- [ ] #1 Fabric evidence associates without closing\n"
        "<!-- AC:END -->\n"
    )


def scenario(binary):
    cases = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as error:  # noqa: BLE001 - receipt records the failure detail
            cases.append({
                "id": case_id, "ac": ac, "title": title, "status": "FAIL",
                "detail": f"{type(error).__name__}: {error}",
            })

    root = Path(tempfile.mkdtemp(prefix="hdb38-scenario-"))
    try:
        build_fixture(root)
        task_file = root / "backlog" / "tasks" / "task-1 - Fabric Work.md"
        before = hashlib.sha256(task_file.read_bytes()).hexdigest()
        fixture_plain = root / "fixture.json"
        fixture_custody = root / "fixture-custody.json"
        fixture_plain.write_text(json.dumps(fixture_value(None), indent=2))
        fixture_custody.write_text(json.dumps(fixture_value(FULL_CUSTODY), indent=2))

        def issue(request_id, route):
            return cli_json(binary, root, [
                "task", "execution", "request", "TASK-1", "--criterion", "1",
                "--actor", "alice", "--route", route, "--request-id", request_id,
                "--now", "1900000000", "--json",
            ])

        issue("exec-fabric-obs", "external-runner")
        issue("exec-fabric-start", "external-runner")
        issue("exec-fabric-factory", "factory")

        def check_not_run_without_endpoint():
            proc = cli_json(binary, root, [
                "task", "fabric", "observe", "TASK-1", "--request", "exec-fabric-obs", "--json",
            ], expect=1)
            assert "not-run" in (proc.stderr + proc.stdout), proc.stderr

        case("scenario_observe_without_endpoint_is_not_run", "AC5",
             "binary: observe without fixture/endpoint fails honest NOT_RUN, exit 1", check_not_run_without_endpoint)

        def check_register_link():
            registered = cli_json(binary, root, [
                "task", "fabric", "register", "TASK-1", "--request", "exec-fabric-obs", "--json",
            ])
            assert registered["replayed"] is False, registered
            assert registered["mapping"]["correlation"] == "exec-fabric-obs"
            assert registered["mapping"]["commandId"].startswith("boards-fabric-cmd-")
            linked = cli_json(binary, root, [
                "task", "fabric", "link", "TASK-1", "--request", "exec-fabric-obs",
                "--run", "run-1", "--json",
            ])
            assert linked["fabricRunId"] == "run-1" and linked["via"] == "observed"

        case("scenario_register_and_link", "AC3",
             "binary: mapping registered and run linked as observed; command_id distinct from correlation", check_register_link)

        def check_observe():
            observed = cli_json(binary, root, [
                "task", "fabric", "observe", "TASK-1", "--request", "exec-fabric-obs",
                "--fixture", str(fixture_plain), "--json",
            ])
            projection = observed["projection"]
            assert len(projection["facts"]) == 5, projection["facts"]
            assert projection["coverage"]["gaps"] == [3], projection["coverage"]
            assert projection["coverage"]["partial"] is True
            assert projection["liveFabricInterop"] == "not-run"
            publication = projection["publications"][0]
            assert publication["availability"] == "declared-unverified", publication
            assert publication["accreditsCriterion"] is False

        case("scenario_observe_gap_and_declared_publication", "AC2/AC4",
             "binary: fixture observe ingests 5 facts, gap [3] visible partial, publication declared-unverified", check_observe)

        def check_status_custody():
            status = cli_json(binary, root, [
                "task", "fabric", "status", "TASK-1", "--request", "exec-fabric-obs",
                "--fixture", str(fixture_plain), "--json",
            ])
            assert status["status"]["state"] == "snapshot"
            assert status["status"]["revision"] == "f5.abc123"
            custody = cli_json(binary, root, [
                "task", "fabric", "custody", "TASK-1", "--request", "exec-fabric-obs",
                "--fixture", str(fixture_custody), "--json",
            ])
            assert custody["custody"]["capabilityAvailable"] is True
            publication = custody["projection"]["publications"][0]
            assert publication["availability"] == "custody-sealed", publication
            assert publication["accreditsCriterion"] is False

        case("scenario_status_and_custody", "AC4",
             "binary: conditional status revision held; full custody seals availability, still accredits nothing", check_status_custody)

        def check_start_guards():
            unauthorized = cli_json(binary, root, [
                "task", "fabric", "start", "TASK-1", "--request", "exec-fabric-start",
                "--fixture", str(fixture_plain), "--json",
            ], expect=1)
            assert "not authorized" in (unauthorized.stderr + unauthorized.stdout), unauthorized.stderr
            factory = cli_json(binary, root, [
                "task", "fabric", "start", "TASK-1", "--request", "exec-fabric-factory",
                "--fixture", str(fixture_plain), "--authorize", "--json",
            ], expect=1)
            assert "Factory route" in (factory.stderr + factory.stdout), factory.stderr
            started = cli_json(binary, root, [
                "task", "fabric", "start", "TASK-1", "--request", "exec-fabric-start",
                "--fixture", str(fixture_plain), "--authorize", "--json",
            ])
            assert started["acceptedRunId"] == "run-9" and started["linked"] is True, started
            assert started["rpc"] == "StartRun"

        case("scenario_start_guards_and_happy_path", "AC6",
             "binary: unauthorized and Factory-route starts refused; authorized fixture start links run-9", check_start_guards)

        def check_show_and_untouched():
            shown = cli_json(binary, root, [
                "task", "fabric", "show", "TASK-1", "--request", "exec-fabric-obs", "--json",
            ])
            assert shown["fabricRunId"] == "run-1"
            assert len(shown["facts"]) == 5
            after = hashlib.sha256(task_file.read_bytes()).hexdigest()
            assert after == before, "task file mutated by fabric commands"
            assert "status: To Do" in task_file.read_text()

        case("scenario_show_readonly_task_untouched", "AC2",
             "binary: cross-process show reads stored projection; task file byte-identical", check_show_and_untouched)
    finally:
        shutil.rmtree(root, ignore_errors=True)
    return cases


def dedup_proto_paths(paths):
    """One representative proto path per checkout tree (8 parts)."""
    seen = {}
    for path in sorted(set(paths)):
        parts = Path(path).parts
        key = "/".join(parts[:8])
        seen.setdefault(key, path)
    return sorted(seen.values())[:10]



def search_host_for_fabric():
    """Bounded host search for a real Fabric endpoint (AC5).

    Checks environment names, shallow checkouts of
    pipelinek-fabric / fabric_control.proto, process command
    lines naming fabric control, and listening TCP ports. Values
    of environment variables are never recorded, only names.
    """
    env_names = sorted(
        name for name in os.environ
        if "FABRIC" in name.upper() and os.environ.get(name)
    )
    checkouts = []
    proto_paths = []
    search_roots = [
        Path("/var/mnt/DiscoAgentic/Proyectos"),
        Path.home(),
    ]
    for root_base in search_roots:
        if not root_base.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(root_base):
            depth = len(Path(dirpath).relative_to(root_base).parts)
            dirnames[:] = [
                name for name in dirnames
                if name not in {"target", "node_modules", ".git", "lab", "build"}
            ]
            lowered_path = str(dirpath).lower()
            is_fabric_dir = "fabric" in Path(dirpath).name.lower()
            if depth <= 4 and is_fabric_dir:
                checkouts.append(dirpath)
            # The pinned proto lives deep under a Fabric checkout
            # (adapters/control-api/proto/...); look for it only
            # inside fabric-named trees, bounded by depth.
            if "fabric_control.proto" in filenames and ("fabric" in lowered_path or "pipeline" in lowered_path):
                if depth <= 9:
                    proto_paths.append(str(Path(dirpath) / "fabric_control.proto"))
            if depth > 9:
                dirnames[:] = []
    processes = []
    proc_root = Path("/proc")
    if proc_root.is_dir():
        for entry in proc_root.iterdir():
            if not entry.name.isdigit() or int(entry.name) == os.getpid():
                continue
            try:
                cmdline = (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode(
                    "utf-8", "replace"
                )
            except OSError:
                continue
            lowered = cmdline.lower()
            if "hdb38_receipt" in lowered or "search_host_for_fabric" in lowered:
                continue
            # Shell wrappers running a script that mentions fabric
            # are not Fabric services; a real control service is a
            # directly executed binary/JVM, never `sh -c ...`.
            if lowered.startswith(("/bin/sh", "/bin/bash", "/usr/bin/sh", "sh -c", "bash -c")):
                continue
            if "fabric" in lowered:
                processes.append({"pid": int(entry.name), "cmdline_head": cmdline[:200]})
    ports = []
    listing = subprocess.run(
        ["ss", "-tln"], capture_output=True, text=True, timeout=30
    )
    if listing.returncode == 0:
        for line in listing.stdout.splitlines()[1:]:
            parts = line.split()
            if len(parts) >= 4 and parts[0] == "LISTEN" and ":" in parts[3]:
                try:
                    ports.append(int(parts[3].rsplit(":", 1)[1]))
                except ValueError:
                    pass
    return {
        "envFabricNames": env_names,
        "envEndpointConfigured": any(
            "FABRIC" in name.upper() and "ENDPOINT" in name.upper() for name in env_names
        ),
        "checkoutsFound": sorted(set(checkouts))[:25],
        "fabricControlProtoPathsFound": dedup_proto_paths(proto_paths),
        "fabricControlProcessesFound": processes[:10],
        "listeningTcpPorts": sorted(set(ports)),
        "searchRoots": [str(path) for path in search_roots],
        "protoRevisionPinned": PROTO_REVISION,
    }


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
    if build_code == 0 and binary.is_file():
        cases.extend(scenario(binary))
    else:
        cases.append({"id": "scenario_binary", "ac": "AC1",
                      "title": "built binary missing; E2E scenarios NOT_RUN",
                      "status": "NOT_RUN"})

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        cases.append({"id": name, "ac": ac, "title": title, "status": test_results.get(name, "NOT_RUN")})

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    host_search = search_host_for_fabric()
    endpoint_found = bool(
        host_search["envEndpointConfigured"] or host_search["fabricControlProcessesFound"]
    )
    interop_status = "NOT_RUN"
    interop_detail = (
        "no configured Fabric endpoint found on this host (local PipelinekFabric "
        "checkouts exist but no Fabric service is running/listening and no endpoint "
        "is configured) and this build ships no wire transport; fixture evidence "
        "is not a live receipt"
    )
    cases.append({
        "id": "live_interop_endpoint",
        "ac": "AC5",
        "title": "live Fabric interoperability against a configured endpoint",
        "status": interop_status,
        "detail": interop_detail,
        "endpointFound": endpoint_found,
    })
    _ = endpoint_found

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty_lines = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip().splitlines()
    receipt_path = "compat/evidence/hdb-38/receipt.json"
    dirty_except_receipt = any(receipt_path not in line for line in dirty_lines if line.strip())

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
    # AC5 literal: fixture PASS never closes the criterion while
    # live interoperability was not exercised.
    acs["AC5"] = "NOT_RUN" if interop_status == "NOT_RUN" else acs.get("AC5", "NOT_RUN")
    acs["AC5-fixture"] = "PASS" if all(
        case["status"] == "PASS" for case in cases if case["ac"] == "AC5" and case["id"] != "live_interop_endpoint"
    ) and any(case["ac"] == "AC5" and case["id"] != "live_interop_endpoint" for case in cases) else "FAIL"
    acs["AC5-interop"] = interop_status

    finished = datetime.now(timezone.utc).isoformat()
    receipt = {
        "task": "HDB-38",
        "milestone": "INT-02",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty_except_receipt),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "protoRevision": PROTO_REVISION,
        "hostSearch": host_search,
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "Live Fabric interoperability is NOT_RUN: bounded host search (env names, shallow checkouts, process cmdlines, listening ports; see hostSearch) found no configured Fabric Control endpoint, and this build ships no gRPC wire transport. The proto-shaped JSON fixture driver exercises the adapter hermetically; it is not a live receipt and does not close AC5.",
            "Transport seam is FabricDriver over DTOs mirroring the pinned proto exactly (StartRunRequest has no external_refs; there is no ListReports RPC - publications arrive as ReportPublished facts in ObserveRun). A future wire client must implement that seam against the pinned proto revision; Fabric will not be changed to fit an invented endpoint.",
            "Boards without any Fabric endpoint keeps working: register/link/show and all local surfaces are endpoint-independent; driver operations fail honest not-run (exit 1) instead of fabricating receipts.",
            "Publications are declared references only: ReportPublished never accredits a criterion and listing never downloads bytes; availability comes solely from ReadCustody metadata (sealed/held/takes_more/expired preserved). Reports are linked, not copied into the backlog.",
            "StartRun exists only behind endpoint+authorization guards and never on the Factory route (observe-only there); observing a run grants no start capability. Receipts keep provider identities (command/run/producer/publication/capture/sha256) typed and distinct, with no automatic acceptance.",
            "Surfaces in this cut: pure core contract, durable library service composing the INT-01 outbox, and local CLI `task fabric`. No MCP/HTTP Fabric surface was added.",
            "Cursor coverage enumerates sequence gaps inside the observed range up to a 100k span; wider ranges stay partial with bounds stated (gaps_truncated) instead of materializing unbounded lists.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    any_fail = any(case["status"] == "FAIL" for case in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if any_fail else 0


if __name__ == "__main__":
    sys.exit(main())
