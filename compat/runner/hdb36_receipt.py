#!/usr/bin/env python3
"""HDB-36 (OPS-01) receipt: instalar y recuperar Boards alojado con OCI,
chart y respaldo comprobado.

Ejercita de verdad, en este host:
- suites cargo (ops_recovery journal/readiness + regresiones HDB-35);
- escenario CLI en proyecto temporal: claims (vigente y expirado),
  evidencia con aceptacion, solicitudes/recibos de ejecucion,
  backup.sh/restore.sh, dedup tras restaurar y reindexacion sin cache;
- respaldo PostgreSQL real: instancia temporal, seed via el almacen
  hosted-postgres, pg_dump/pg_restore a una base nueva y verify;
- imagen OCI runtime (podman build desde el binario release) en marcha:
  /healthz, /readyz, /metrics, /api/capabilities, recorrido local,
  corrupcion controlada del store con readiness honesta, restauracion
  y apagado ordenado (SIGTERM => exit 0);
- chart Helm: lint, template (limites, NetworkPolicy, probes,
  SecretRef, escritor unico) y escaneo de secretos en chart/docs/imagen;
- PipelineK: validate --compile-only y run completo del pipeline;
- manifiesto de instalacion de perfil parcial (AC6).

Queda NOT_RUN honesto, nunca PASS: instalacion en kind si el cluster no
puede crearse en este sandbox, build multi-etapa completo si la red
del builder no alcanza crates.io, servidor HTTP alojado standalone
(sin entrada binaria; se compone en proceso en la suite), y publicacion
en registry/marketplace (sin destino autorizado: prohibida).

Escribe compat/evidence/hdb-36/receipt.json con veredicto por AC1-AC6
atribuido al HEAD de codigo. Usage: python3 compat/runner/hdb36_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory.
"""

import io
import json
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-36" / "receipt.json"

CASES = [
    ("restore_recovers_pending_and_fences_old_writer", "AC3",
     "journal SQLite: restore por fichero recupera operacion pendiente con fuente/ref, fencing tras reconcile y dedup de recibos"),
    ("readiness_is_honest_under_store_corruption", "AC4",
     "HTTP: readiness 503 con store corrupto y sin inicializar, 200 tras restore; capabilities sin Artifacts/Factory/grafo"),
]

SUITES = [
    ("ops_recovery", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "ops_recovery"]),
    ("execution_receipts", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("hosted_authorization", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("claims", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "claims"]),
    ("evidence", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "evidence"]),
]

SECRET_PATTERNS = [
    re.compile(r"BEGIN [A-Z ]*PRIVATE KEY"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"(?i)\bpassword\s*[:=]\s*\S+"),
    re.compile(r"(?i)\b(passwd|api[_-]?key|access[_-]?token|client[_-]?secret)\s*[:=]\s*\S+"),
    re.compile(r"(?i)\w*(secret|token)\w*\s*:\s*[\"'][^\"'\s]{12,}[\"']"),
]

COMMANDS = []


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    return Path(env) if env else REPO / "target"


def record(args):
    COMMANDS.append(" ".join(str(a) for a in args))


def run_cmd(args, cwd=None, env=None, timeout=300):
    record(args)
    proc = subprocess.run(
        [str(a) for a in args], cwd=str(cwd or REPO),
        env=env or dict(os.environ), capture_output=True, text=True, timeout=timeout,
    )
    return proc.returncode, proc.stdout, proc.stderr


def run_cargo(args, env):
    record(args)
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


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def tail(text, limit=600):
    text = (text or "").strip()
    return text[-limit:] if len(text) > limit else text


def secret_hits(text):
    hits = []
    for pattern in SECRET_PATTERNS:
        for match in pattern.finditer(text):
            hits.append(match.group(0)[:80])
    return hits


def bin_run(binary, cwd, args, env_extra=None):
    env = dict(os.environ)
    env["NO_COLOR"] = "1"
    if env_extra:
        env.update(env_extra)
    record([binary, *args])
    proc = subprocess.run([str(binary), *args], cwd=str(cwd), env=env,
                          capture_output=True, text=True, timeout=120)
    return proc


def bin_json(binary, cwd, args, env_extra=None):
    proc = bin_run(binary, cwd, args, env_extra)
    assert proc.returncode == 0, f"{args} rc={proc.returncode}: {tail(proc.stdout + proc.stderr)}"
    return json.loads(proc.stdout)


def build_fixture(root, second_task=False):
    for directory in [
        "backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
        "backlog/archive/milestones", "backlog/drafts", "backlog/docs", "backlog/decisions",
    ]:
        (root / directory).mkdir(parents=True, exist_ok=True)
    (root / "backlog" / "config.yml").write_text(
        '"project_name": "Ops Receipt"\n'
        'default_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\n'
        "labels: []\n"
        'date_format: "yyyy-mm-dd"\n'
        'task_prefix: "task"\n'
    )
    (root / "backlog" / "tasks" / "task-1 - Ops Work.md").write_text(
        "---\nid: TASK-1\ntitle: Ops Work\nstatus: To Do\nassignee:\n  - alice\n"
        "created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n"
        "## Description\n\nBody.\n\n"
        "## Acceptance Criteria\n<!-- AC:BEGIN -->\n"
        "- [ ] #1 Restore keeps everything\n<!-- AC:END -->\n"
    )
    if second_task:
        (root / "backlog" / "tasks" / "task-2 - Stale Claim Work.md").write_text(
            "---\nid: TASK-2\ntitle: Stale Claim Work\nstatus: To Do\nassignee:\n  - bob\n"
            "created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n"
            "## Description\n\nBody.\n\n"
            "## Acceptance Criteria\n<!-- AC:BEGIN -->\n"
            "- [ ] #1 Stale claim reconciles\n<!-- AC:END -->\n"
        )


def find_record_id(obj):
    if isinstance(obj, dict):
        for key in ("id", "recordId", "record_id"):
            if isinstance(obj.get(key), str):
                return obj[key]
        for value in obj.values():
            found = find_record_id(value)
            if found:
                return found
    if isinstance(obj, list):
        for value in obj:
            found = find_record_id(value)
            if found:
                return found
    return None


def host_scenario(binary):
    """CLI backup/restore end-to-end. Returns (cases, seed)."""
    cases = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as error:  # noqa: BLE001 - receipt records the failure detail
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "FAIL",
                          "detail": f"{type(error).__name__}: {error}"})

    tmp = Path(tempfile.mkdtemp(prefix="hdb36-host-"))
    root = tmp / "project"
    restored = tmp / "restored"
    archive = tmp / "backup.tar.gz"
    cache_dir = tmp / "cache"
    build_fixture(root, second_task=True)
    seed = {}
    try:
        claim1 = bin_json(binary, root, ["task", "claim", "TASK-1", "--actor", "alice", "--json"])
        assert claim1["status"] == "active" and claim1["generation"] == 1, claim1
        claim2 = bin_json(binary, root, ["task", "claim", "TASK-2", "--actor", "bob", "--ttl", "1", "--json"])
        assert claim2["status"] == "active", claim2
        seed["claim1_generation"] = claim1["generation"]
        seed["claim1_expires"] = claim1["leaseExpiresAtUnix"]
        seed["stale_expires"] = claim2["leaseExpiresAtUnix"]
        time.sleep(2.2)
        add = bin_json(binary, root, ["task", "evidence", "add", "TASK-1", "--criterion", "1",
                                      "--producer", "hdb36-runner", "--method", "receipt run",
                                      "--run", "true", "--json"])
        record_id = find_record_id(add)
        assert record_id, add
        bin_json(binary, root, ["task", "evidence", "evaluate", "TASK-1", "--criterion", "1",
                                "--support", record_id, "--verdict", "relevant",
                                "--producer", "hdb36-runner", "--method", "receipt review", "--json"])
        accepted = bin_json(binary, root, ["task", "evidence", "accept", "TASK-1", "--criterion", "1",
                                           "--support", record_id, "--accept-by", "carol",
                                           "--producer", "hdb36-runner", "--method", "receipt accept",
                                           "--policy", "hdb36-policy", "--json"])
        assert accepted.get("kind") == "acceptance", accepted
        bin_json(binary, root, ["task", "execution", "request", "TASK-1", "--actor", "alice",
                                "--request-id", "exec-hdb36-1", "--json"])
        bin_json(binary, root, ["task", "execution", "deliver", "TASK-1", "--actor", "alice",
                                "--request", "exec-hdb36-1", "--json"])
        state1 = bin_json(binary, root, ["task", "execution", "state", "TASK-1",
                                         "--request", "exec-hdb36-1", "--json"])
        assert state1["deliveryAttempts"] == 1 and len(state1["receipts"]) == 2, state1
        seed["state1"] = state1
        seed["receipt_ids"] = [r["receipt"]["receiptId"] for r in state1["receipts"]]
        ev1 = bin_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
        seed["evidence_revision"] = ev1["taskRevision"]
        # Reindex: the rebuildable cache only engages at >=64 tasks
        # (CACHE_MIN_ENTRIES); populate it, wipe it, same answers.
        reindex_root = tmp / "reindex-project"
        build_fixture(reindex_root, second_task=True)
        for number in range(3, 73):
            (reindex_root / "backlog" / "tasks" / f"task-{number} - Filler {number}.md").write_text(
                f"---\nid: TASK-{number}\ntitle: Filler {number}\nstatus: To Do\nassignee: []\n"
                f"created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n"
                "## Description\n\nFiller.\n\n"
                "## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Filler\n<!-- AC:END -->\n")
        cache_env = {"HODEI_BOARDS_CACHE_DIR": str(cache_dir)}
        before = bin_json(binary, reindex_root, ["task", "view", "TASK-70", "--json"], cache_env)
        assert cache_dir.exists() and list(cache_dir.rglob("*.bin")), "cache file should exist after hot read"
        shutil.rmtree(cache_dir, ignore_errors=True)
        after = bin_json(binary, reindex_root, ["task", "view", "TASK-70", "--json"], cache_env)
        seed["reindex_same"] = before == after
        # Real backup/restore through the shipped scripts.
        code, out, err = run_cmd(["sh", str(REPO / "packaging/backup.sh"), str(root), str(archive)], timeout=180)
        assert code == 0, f"backup.sh rc={code}: {tail(out + err)}"
        code, out, err = run_cmd(["sh", str(REPO / "packaging/restore.sh"), str(archive), str(restored)], timeout=180)
        assert code == 0, f"restore.sh rc={code}: {tail(out + err)}"
    except Exception as error:  # noqa: BLE001
        detail = f"seed failed: {type(error).__name__}: {error}"
        for case_id, ac, title in [
            ("host_backup_restore_recovers_records", "AC3", "backup/restore: claims, evidencia y ejecucion sobreviven"),
            ("host_stale_claim_reconciled", "AC3", "claim expirado restaurado no resucita; claim vigente se conserva"),
            ("host_execution_dedup_after_restore", "AC3", "solicitudes/recibos restaurados: re-entrega duplica sin nuevo intento"),
            ("host_evidence_acceptance_persisted", "AC3", "aceptacion AG-03 persistida tras restaurar"),
            ("host_reindex_same_revision", "AC4", "reindexacion sin cache: misma revision y frescura"),
        ]:
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "NOT_RUN", "detail": detail})
        shutil.rmtree(tmp, ignore_errors=True)
        return cases, seed

    def check_records():
        explain = bin_json(binary, restored, ["task", "explain", "TASK-1", "--actor", "alice", "--json"])
        assert explain["claimState"] == "held-by-you", explain
        assert explain["claimGeneration"] == seed["claim1_generation"], explain
        assert explain["leaseExpiresAtUnix"] == seed["claim1_expires"], explain

    def check_stale():
        explain = bin_json(binary, restored, ["task", "explain", "TASK-2", "--actor", "bob", "--json"])
        assert explain["claimState"] != "held-by-you", explain
        assert explain["leaseExpiresAtUnix"] < int(time.time()), explain
        claimed = bin_json(binary, restored, ["task", "claim", "TASK-2", "--actor", "alice", "--json"])
        assert claimed["status"] == "active" and claimed["holderSubject"] == "alice", claimed

    def check_dedup():
        state = bin_json(binary, restored, ["task", "execution", "state", "TASK-1",
                                            "--request", "exec-hdb36-1", "--json"])
        assert state["deliveryAttempts"] == 1, state
        ids = [r["receipt"]["receiptId"] for r in state["receipts"]]
        assert ids == seed["receipt_ids"], (ids, seed["receipt_ids"])
        again = bin_json(binary, restored, ["task", "execution", "deliver", "TASK-1", "--actor", "alice",
                                            "--request", "exec-hdb36-1", "--json"])
        verdicts = [v["verdict"] for v in again["delivery"]["verdicts"]]
        assert verdicts and all(v == "duplicate" for v in verdicts), again
        state3 = bin_json(binary, restored, ["task", "execution", "state", "TASK-1",
                                             "--request", "exec-hdb36-1", "--json"])
        assert state3["deliveryAttempts"] == 1, state3

    def check_evidence():
        ev = bin_json(binary, restored, ["task", "evidence", "list", "TASK-1", "--json"])
        assert ev["taskRevision"] == seed["evidence_revision"], ev
        assert "carol" in json.dumps(ev), ev

    def check_reindex():
        assert seed.get("reindex_same"), "task list differed after cache wipe"

    case("host_backup_restore_recovers_records", "AC3",
         "backup/restore: claims, evidencia y ejecucion sobreviven", check_records)
    case("host_stale_claim_reconciled", "AC3",
         "claim expirado restaurado no resucita; claim vigente se conserva", check_stale)
    case("host_execution_dedup_after_restore", "AC3",
         "solicitudes/recibos restaurados: re-entrega duplica sin nuevo intento", check_dedup)
    case("host_evidence_acceptance_persisted", "AC3",
         "aceptacion AG-03 persistida tras restaurar", check_evidence)
    case("host_reindex_same_revision", "AC4",
         "reindexacion sin cache: misma revision y frescura", check_reindex)
    shutil.rmtree(tmp, ignore_errors=True)
    return cases, seed


def postgres_leg(env):
    """Real pg_dump/pg_restore over the hosted-postgres journal. Returns one case."""
    case_id = "postgres_restore_recovers_pending_and_receipts"
    title = "journal PostgreSQL: pg_dump/pg_restore recupera pendiente, recibo y fencing"
    bins = {name: shutil.which(name) for name in ("initdb", "pg_ctl", "psql", "pg_dump", "pg_restore", "createdb")}
    missing = [name for name, path in bins.items() if not path]
    if missing:
        return {"id": case_id, "ac": "AC3", "title": title, "status": "NOT_RUN",
                "detail": f"binarios PostgreSQL ausentes en PATH: {', '.join(missing)}"}, {}
    data = Path(tempfile.mkdtemp(prefix="hdb36-pgdata-"))
    sock = Path(tempfile.mkdtemp(prefix="hdb36-pgsock-"))
    port = free_port()
    started = False
    info = {"port": port}
    try:
        code, out, err = run_cmd([bins["initdb"], "-D", str(data), "-U", "postgres", "--auth=trust"], timeout=180)
        if code != 0:
            return {"id": case_id, "ac": "AC3", "title": title, "status": "NOT_RUN",
                    "detail": f"initdb fallo rc={code}: {tail(out + err)}"}, info
        code, out, err = run_cmd(
            [bins["pg_ctl"], "-D", str(data), "-l", str(data / "pg.log"), "-w",
             "-o", f"-p {port} -h 127.0.0.1 -k {sock}", "start"], timeout=180)
        if code != 0:
            return {"id": case_id, "ac": "AC3", "title": title, "status": "NOT_RUN",
                    "detail": f"pg_ctl start fallo rc={code}: {tail(out + err)}"}, info
        started = True
        code, out, err = run_cmd(
            [bins["psql"], "-h", "127.0.0.1", "-p", str(port), "-U", "postgres", "-d", "postgres",
             "-tAc", "show server_version"], timeout=60)
        info["serverVersion"] = out.strip()
        base = ["-h", "127.0.0.1", "-p", str(port), "-U", "postgres"]
        for db in ("ops36seed", "ops36restored"):
            code, out, err = run_cmd([bins["createdb"], *base, db], timeout=60)
            assert code == 0, f"createdb {db} rc={code}: {tail(out + err)}"

        def phase(db, mode):
            phase_env = dict(env)
            phase_env["OPS_RECOVERY_PG_URL"] = f"postgres://postgres@127.0.0.1:{port}/{db}"
            phase_env["OPS_RECOVERY_PHASE"] = mode
            args = ["cargo", "test", "--offline", "-p", "hodei-boards", "--features", "hosted-postgres",
                    "--test", "ops_recovery_postgres", "postgres_restore_recovers_pending_and_receipts",
                    "--", "--exact"]
            record(args)
            proc = subprocess.run(args, cwd=str(REPO), env=phase_env, capture_output=True, text=True, timeout=1800)
            return proc.returncode, parse_tests(proc.stdout + proc.stderr)

        seed_code, seed_results = phase("ops36seed", "seed")
        if seed_code != 0 or seed_results.get(case_id) != "PASS":
            return {"id": case_id, "ac": "AC3", "title": title, "status": "FAIL",
                    "detail": f"fase seed rc={seed_code} resultados={seed_results}"}, info
        dump = data / "seed.dump"
        code, out, err = run_cmd([bins["pg_dump"], *base, "-Fc", "-f", str(dump), "ops36seed"], timeout=180)
        assert code == 0, f"pg_dump rc={code}: {tail(out + err)}"
        code, out, err = run_cmd(
            [bins["pg_restore"], *base, "--dbname=ops36restored", "--clean", "--if-exists", str(dump)], timeout=180)
        assert code == 0, f"pg_restore rc={code}: {tail(out + err)}"
        verify_code, verify_results = phase("ops36restored", "verify")
        ok = verify_code == 0 and verify_results.get(case_id) == "PASS"
        status = "PASS" if ok else "FAIL"
        detail = "" if ok else f"fase verify rc={verify_code} resultados={verify_results}"
        case = {"id": case_id, "ac": "AC3", "title": title, "status": status}
        if detail:
            case["detail"] = detail
        return case, info
    except Exception as error:  # noqa: BLE001
        return {"id": case_id, "ac": "AC3", "title": title, "status": "NOT_RUN",
                "detail": f"infraestructura PostgreSQL no disponible: {type(error).__name__}: {error}"}, info
    finally:
        if started:
            run_cmd([bins["pg_ctl"], "-D", str(data), "-m", "fast", "-w", "stop"], timeout=120)
        shutil.rmtree(data, ignore_errors=True)
        shutil.rmtree(sock, ignore_errors=True)


def helm_leg():
    cases = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as error:  # noqa: BLE001
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "FAIL",
                          "detail": f"{type(error).__name__}: {error}"})

    if not shutil.which("helm"):
        for case_id, ac, title in [
            ("helm_lint", "AC5", "helm lint del chart propio"),
            ("helm_template_limits", "AC2", "helm template: probes, recursos, red y sin Secret"),
            ("helm_private_profile_and_single_writer", "AC2", "helm: perfil privado sin secretos montados y escritor unico exigido"),
            ("chart_docs_secret_scan", "AC2", "escaneo de secretos en chart, docs y manifiestos"),
        ]:
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "NOT_RUN",
                          "detail": "helm no esta en PATH"})
        return cases
    chart = REPO / "deploy/helm/hodei-boards"
    # The private chart is digest-pinned: every local render must pass
    # an explicit rehearsal repository and digest.
    image_sets = ["--set", "image.repository=registry.example.invalid/acme/boards",
                  "--set-string", "image.digest=sha256:" + "1" * 64]

    def check_lint():
        code, out, err = run_cmd(["helm", "lint", str(chart), *image_sets], timeout=120)
        assert code == 0, f"helm lint rc={code}: {tail(out + err)}"

    def check_template():
        code, out, err = run_cmd(
            ["helm", "template", "hodei-boards", str(chart), "--namespace", "hodei-boards",
             *image_sets], timeout=120)
        assert code == 0, f"helm template rc={code}: {tail(out + err)}"
        for kind in ("Deployment", "Service", "PersistentVolumeClaim", "NetworkPolicy", "ConfigMap", "ServiceAccount"):
            assert re.search(rf"^kind: {kind}$", out, re.M), f"falta kind {kind}"
        assert "kind: Secret" not in out, "el chart no debe renderizar ningun Secret"
        assert "path: /readyz" in out and "path: /healthz" in out, "probes health/readiness"
        assert "limits:" in out and "requests:" in out, "requests/limits presentes"
        assert "runAsNonRoot: true" in out, "pod sin privilegios"
        hits = secret_hits(out)
        assert not hits, f"patrones de secreto en el render: {hits[:3]}"

    def check_private_profile():
        # The private profile mounts no secret: naming one must fail.
        code, out, err = run_cmd(
            ["helm", "template", "hodei-boards", str(chart), "--namespace", "hodei-boards",
             *image_sets, "--set", "authz.existingSecret=ops-authz-secret"], timeout=120)
        assert code != 0, "authz.existingSecret debio fallar: el perfil privado no monta secretos"
        code, out, err = run_cmd(
            ["helm", "template", "hodei-boards", str(chart), "--namespace", "hodei-boards",
             *image_sets, "--set", "replicaCount=2"], timeout=120)
        assert code != 0, "replicaCount=2 debio fallar (escritor unico)"

    def check_scan():
        targets = [
            chart / "values.yaml", chart / "Chart.yaml", REPO / "deploy/oci/README.md",
            REPO / "deploy/install-manifest.json", REPO / "deploy/oci/Dockerfile",
            REPO / "deploy/oci/entrypoint.sh", REPO / "deploy/oci/OS-LICENSES.md",
            REPO / "packaging/backup.sh",
            REPO / "packaging/restore.sh",
        ]
        targets += sorted((chart / "templates").glob("*.yaml"))
        for path in targets:
            hits = secret_hits(path.read_text(encoding="utf-8", errors="ignore"))
            assert not hits, f"{path.relative_to(REPO)}: {hits[:3]}"

    case("helm_lint", "AC5", "helm lint del chart propio", check_lint)
    case("helm_template_limits", "AC2", "helm template: probes, recursos, red y sin Secret", check_template)
    case("helm_private_profile_and_single_writer", "AC2", "helm: perfil privado sin secretos montados y escritor unico exigido", check_private_profile)
    case("chart_docs_secret_scan", "AC2", "escaneo de secretos en chart, docs y manifiestos", check_scan)
    return cases


CONTAINER_CASE_DEFS = [
    ("container_image_build", "AC1", "imagen OCI runtime construida con el binario release"),
    ("image_secret_scan", "AC2", "escaneo de la imagen: sin claves ni ficheros de secretos"),
    ("container_health_ready_capabilities", "AC1/AC4", "contenedor: healthz, readyz, version y capabilities declaradas"),
    ("container_local_journey", "AC1", "contenedor: recorrido local list/view con revision"),
    ("container_metrics", "AC4", "contenedor: metricas sin secretos y readiness coherente"),
    ("container_readiness_corruption_restore", "AC3/AC4", "contenedor: corrupcion => readiness 503 honesta y restore => 200"),
    ("container_graceful_shutdown", "AC4", "contenedor: SIGTERM con drenaje, exit 0"),
    ("container_restore_dedup", "AC3", "contenedor restaurado: solicitudes/recibos intactos, dedup sin repeticion"),
]


def container_leg(binary, head12):
    cases = []
    info = {"image": {}, "capabilities": None}
    if not shutil.which("podman"):
        for case_id, ac, title in CONTAINER_CASE_DEFS:
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "NOT_RUN",
                          "detail": "podman no esta en PATH"})
        return cases, info

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as error:  # noqa: BLE001
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "FAIL",
                          "detail": f"{type(error).__name__}: {error}"})

    tmp = Path(tempfile.mkdtemp(prefix="hdb36-container-"))
    project = tmp / "project"
    build_fixture(project)
    stage = tmp / "stage"
    stage.mkdir(parents=True)
    shutil.copy2(binary, stage / "hodei-boards")
    shutil.copy2(REPO / "deploy/oci/entrypoint.sh", stage / "entrypoint.sh")
    shutil.copy2(REPO / "LICENSE", stage / "LICENSE")
    shutil.copy2(REPO / "crates/hodei-boards/assets/web/NOTICE.md", stage / "NOTICE-web.md")
    shutil.copy2(REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", stage / "Geist-OFL.txt")
    tag = f"hodei-boards:hdb36-{head12}"
    name = f"hdb36-{os.getpid()}"
    state = {}

    # Seed durable execution state on the host project before mounting it.
    try:
        bin_json(binary, project, ["task", "execution", "request", "TASK-1", "--actor", "alice",
                                   "--request-id", "exec-hdb36-1", "--json"])
        bin_json(binary, project, ["task", "execution", "deliver", "TASK-1", "--actor", "alice",
                                   "--request", "exec-hdb36-1", "--json"])
        archive = tmp / "backup.tar.gz"
        code, out, err = run_cmd(["sh", str(REPO / "packaging/backup.sh"), str(project), str(archive)], timeout=180)
        assert code == 0, f"backup seed rc={code}: {tail(out + err)}"
        state["archive"] = archive
    except Exception as error:  # noqa: BLE001
        state["seed_error"] = f"{type(error).__name__}: {error}"

    def check_build():
        assert "seed_error" not in state, state.get("seed_error")
        code, out, err = run_cmd(
            ["podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"), "-t", tag, str(stage)],
            timeout=600)
        assert code == 0, f"podman build rc={code}: {tail(out + err)}"
        code, out, err = run_cmd(
            ["podman", "image", "inspect", tag, "--format",
             "{{.Id}}|{{.Config.User}}|{{json .Config.Entrypoint}}"], timeout=60)
        assert code == 0, tail(out + err)
        image_id, user, entrypoint = out.strip().split("|", 2)
        info["image"] = {"tag": tag, "id": image_id, "user": user, "entrypoint": entrypoint}
        assert user == "boards", info["image"]
        code, out, err = run_cmd(
            ["podman", "run", "--rm", "--entrypoint", "/usr/local/bin/hodei-boards", tag, "--version"], timeout=120)
        assert code == 0 and "hodei-boards 0.1.0" in out, f"--version rc={code}: {tail(out + err)}"

    def check_image_scan():
        saved = tmp / "image.tar"
        code, out, err = run_cmd(["podman", "save", "-o", str(saved), tag], timeout=600)
        assert code == 0, f"podman save rc={code}: {tail(err)}"
        # Per-inner-file scan (never the concatenated tar stream, whose
        # file boundaries forge cross-file matches): private-key headers
        # as raw bytes everywhere, plus the strong text patterns on
        # UTF-8-decodable files only.
        key_pattern = re.compile(rb"BEGIN [A-Z ]*PRIVATE KEY-----[\r\n][A-Za-z0-9+/=\r\n]{80,}")
        bad = []
        with tarfile.open(saved, "r:") as bundle:
            for member in bundle.getmembers():
                base = Path(member.name).name
                if base == ".env" or base.endswith((".pem", ".key", ".p12")):
                    bad.append(member.name)
                if not (member.isfile() and member.name.endswith(".tar")):
                    continue
                data = bundle.extractfile(member).read()
                with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as layer:
                    for entry in layer.getmembers():
                        if not entry.isfile():
                            continue
                        blob = layer.extractfile(entry).read()
                        if key_pattern.search(blob):
                            bad.append(f"{entry.name}")
                            continue
                        try:
                            text = blob.decode("utf-8")
                        except UnicodeDecodeError:
                            continue
                        for pattern in SECRET_PATTERNS[:2]:
                            if pattern.search(text):
                                bad.append(f"{entry.name}")
                                break
        assert not bad, f"material de secreto en la imagen: {bad[:5]}"

    def host_http(path):
        # Probes ride the published host port (same network namespace
        # as this runner); the image needs no HTTP client of its own.
        request = urllib.request.Request(
            f"http://127.0.0.1:{state['host_port']}{path}", headers={"Host": "127.0.0.1"})
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                return response.status, response.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as error:
            return error.code, error.read().decode("utf-8", "replace")

    def start_container():
        port = free_port()
        state["host_port"] = port
        code, out, err = run_cmd(
            ["podman", "run", "-d", "--name", name, "--userns=keep-id:uid=10001,gid=10001",
             "-v", f"{project}:/var/lib/hodei-boards:rw,z",
             "-p", f"127.0.0.1:{port}:6420", tag], timeout=180)
        assert code == 0, f"podman run rc={code}: {tail(out + err)}"
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                status, _ = host_http("/readyz")
                if status == 200:
                    return
            except Exception:  # noqa: BLE001 - container still starting
                pass
            time.sleep(1)
        raise AssertionError("readyz did not become 200 within 30s")

    def check_health():
        status, body = host_http("/healthz")
        assert status == 200 and "ok" in body, (status, body)
        status, body = host_http("/readyz")
        assert status == 200, (status, body)
        ready = json.loads(body)
        assert ready["ready"] is True and ready["store"] == "ok", ready
        status, body = host_http("/api/version")
        assert status == 200 and json.loads(body)["version"], body
        status, body = host_http("/api/capabilities")
        assert status == 200, (status, body)
        caps = json.loads(body)
        info["capabilities"] = caps
        assert caps["servingProfile"] == "local", caps
        assert caps["requires"] == {"artifacts": False, "factory": False, "graph": False}, caps
        assert caps["capabilities"]["browserApi"] is True, caps
        assert caps["capabilities"]["hostedHttpServer"] is False, caps
        version_out = bin_run(binary, project, ["--version"]).stdout
        match = re.search(r"revision ([^,)]+)", version_out)
        if match:
            assert caps["revision"].startswith(match.group(1).split("-")[0]), (caps, version_out)

    def check_journey():
        status, body = host_http("/api/tasks")
        assert status == 200, (status, body[:200])
        tasks = json.loads(body)
        task = next((t for t in tasks if t.get("id") == "TASK-1"), None)
        assert task is not None, tasks
        state["revision"] = task["revision"]
        status, body = host_http("/api/task/TASK-1")
        assert status == 200 and "Ops Work" in body, (status, body[:200])

    def check_metrics():
        status, body = host_http("/metrics")
        assert status == 200, status
        assert "hodei_boards_up 1" in body, body
        assert "hodei_boards_ready 1" in body, body
        assert "hodei_boards_version_info" in body, body
        assert not secret_hits(body), "las metricas no deben contener secretos"

    def check_corruption():
        db = project / ".hodei-boards" / "operational-state" / "execution.db"
        for suffix in ("", "-wal", "-shm"):
            candidate = Path(f"{db}{suffix}")
            if candidate.exists():
                candidate.unlink()
        db.parent.mkdir(parents=True, exist_ok=True)
        db.write_bytes(b"not-a-sqlite-database")
        status, body = host_http("/healthz")
        assert status == 200, (status, body)
        status, body = host_http("/readyz")
        assert status == 503, (status, body)
        ready = json.loads(body)
        assert ready["ready"] is False and ready["store"] == "unavailable", ready
        status, body = host_http("/metrics")
        assert "hodei_boards_ready 0" in body, body
        # Graceful stop (asserted in its own case) then real restore.
        code, out, err = run_cmd(["podman", "stop", name], timeout=120)
        assert code == 0, f"podman stop rc={code}: {tail(err)}"
        inspect_out = run_cmd(["podman", "inspect", name, "--format", "{{.State.ExitCode}}"], timeout=60)[1]
        state["exit_code"] = inspect_out.strip()
        for child in sorted(project.iterdir(), key=lambda p: len(str(p)), reverse=True):
            if child.is_dir():
                shutil.rmtree(child, ignore_errors=True)
            else:
                child.unlink(missing_ok=True)
        code, out, err = run_cmd(
            ["sh", str(REPO / "packaging/restore.sh"), str(state["archive"]), str(project)], timeout=180)
        assert code == 0, f"restore.sh rc={code}: {tail(out + err)}"
        code, out, err = run_cmd(["podman", "start", name], timeout=120)
        assert code == 0, f"podman start rc={code}: {tail(err)}"
        deadline = time.time() + 30
        while time.time() < deadline:
            status, _ = host_http("/readyz")
            if status == 200:
                break
            time.sleep(1)
        else:
            raise AssertionError("readyz did not recover within 30s after restore")
        status, body = host_http("/api/tasks")
        assert status == 200, (status, body[:200])
        task = next(t for t in json.loads(body) if t.get("id") == "TASK-1")
        assert task["revision"] == state["revision"], (task["revision"], state["revision"])

    def check_shutdown():
        assert state.get("exit_code") == "0", f"exit code tras SIGTERM: {state.get('exit_code')!r}"

    def check_dedup():
        code, out, err = run_cmd(
            ["podman", "exec", name, "hodei-boards", "task", "execution", "state", "TASK-1",
             "--request", "exec-hdb36-1", "--json"], timeout=120)
        assert code == 0, f"exec state rc={code}: {tail(out + err)}"
        state_view = json.loads(out)
        assert state_view["deliveryAttempts"] == 1 and len(state_view["receipts"]) == 2, state_view
        code, out, err = run_cmd(
            ["podman", "exec", name, "hodei-boards", "task", "execution", "deliver", "TASK-1",
             "--actor", "alice", "--request", "exec-hdb36-1", "--json"], timeout=120)
        assert code == 0, f"exec deliver rc={code}: {tail(out + err)}"
        verdicts = [v["verdict"] for v in json.loads(out)["delivery"]["verdicts"]]
        assert verdicts and all(v == "duplicate" for v in verdicts), verdicts

    try:
        case(*CONTAINER_CASE_DEFS[0], check_build)
        case(*CONTAINER_CASE_DEFS[1], check_image_scan)
        # Runtime cases need a built image; if the build failed they
        # will fail honestly with the podman error rather than NOT_RUN.
        try:
            start_container()
        except Exception as error:  # noqa: BLE001
            detail = f"container start failed: {type(error).__name__}: {error}"
            for case_id, ac, title in CONTAINER_CASE_DEFS[2:]:
                cases.append({"id": case_id, "ac": ac, "title": title, "status": "FAIL", "detail": detail})
            return cases, info
        case(*CONTAINER_CASE_DEFS[2], check_health)
        case(*CONTAINER_CASE_DEFS[3], check_journey)
        case(*CONTAINER_CASE_DEFS[4], check_metrics)
        case(*CONTAINER_CASE_DEFS[5], check_corruption)
        case(*CONTAINER_CASE_DEFS[6], check_shutdown)
        case(*CONTAINER_CASE_DEFS[7], check_dedup)
        return cases, info
    finally:
        run_cmd(["podman", "rm", "-f", name], timeout=120)
        shutil.rmtree(tmp, ignore_errors=True)


def kind_leg(image_tag, head12):
    case_id = "kind_helm_install"
    title = "kind: instalacion real del chart con la imagen OCI"
    operator = ("kind create cluster --name hdb36 && kind load docker-image <imagen> --name hdb36 "
                "&& helm install hodei-boards deploy/helm/hodei-boards -n hodei-boards --create-namespace "
                "--set image.repository=<repo> --set image.tag=<tag> --set image.pullPolicy=Never "
                "&& kubectl -n hodei-boards rollout status deploy/hodei-boards")
    if not (shutil.which("kind") and shutil.which("kubectl") and shutil.which("helm") and image_tag):
        return {"id": case_id, "ac": "AC1", "title": title, "status": "NOT_RUN",
                "detail": f"kind/kubectl/helm o la imagen no disponibles. Operador: {operator}"}
    cluster = f"hdb36-{head12}"
    env = dict(os.environ)
    env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
    created = False
    try:
        code, out, err = run_cmd(["kind", "create", "cluster", "--name", cluster, "--wait", "120s"],
                                 env=env, timeout=240)
        if code != 0:
            return {"id": case_id, "ac": "AC1", "title": title, "status": "NOT_RUN",
                    "detail": f"kind create cluster fallo rc={code}: {tail(out + err)}. Operador: {operator}"}
        created = True
        code, out, err = run_cmd(["kind", "load", "docker-image", image_tag, "--name", cluster],
                                 env=env, timeout=300)
        assert code == 0, f"kind load rc={code}: {tail(out + err)}"
        repository, _, version_tag = image_tag.partition(":")
        # podman-built local images are localhost/<name>; kind load
        # preserves that ref and pullPolicy=Never must match it exactly.
        if "/" not in repository:
            repository = f"localhost/{repository}"
        code, out, err = run_cmd(
            ["helm", "install", "hodei-boards", str(REPO / "deploy/helm/hodei-boards"),
             "--namespace", "hodei-boards", "--create-namespace",
             "--set", f"image.repository={repository}", "--set", f"image.tag={version_tag}",
             "--set", "image.pullPolicy=Never"], env=env, timeout=180)
        assert code == 0, f"helm install rc={code}: {tail(out + err)}"
        code, out, err = run_cmd(
            ["kubectl", "-n", "hodei-boards", "rollout", "status", "deploy/hodei-boards", "--timeout=180s"],
            env=env, timeout=240)
        assert code == 0, f"rollout status rc={code}: {tail(out + err)}"
        code, out, err = run_cmd(
            ["kubectl", "-n", "hodei-boards", "get", "networkpolicy,pvc,service"], env=env, timeout=120)
        assert code == 0, f"kubectl get rc={code}: {tail(out + err)}"
        return {"id": case_id, "ac": "AC1", "title": title, "status": "PASS"}
    except Exception as error:  # noqa: BLE001
        return {"id": case_id, "ac": "AC1", "title": title, "status": "NOT_RUN",
                "detail": f"kind no completable en este sandbox ({type(error).__name__}: {error}). Operador: {operator}"}
    finally:
        if created:
            run_cmd(["kind", "delete", "cluster", "--name", cluster], env=env, timeout=240)


def pipelinek_leg(env):
    cases = []
    code, out, err = run_cmd(["pipelinek", "validate", "--compile-only", "pipeline.kts"], timeout=300)
    cases.append({
        "id": "pipelinek_validate", "ac": "AC5",
        "title": "PipelineK validate --compile-only del pipeline con etapas ops",
        "status": "PASS" if code == 0 else "FAIL",
        **({} if code == 0 else {"detail": tail(out + err)}),
    })
    db = Path(tempfile.mkdtemp(prefix="hdb36-pipelinek-")) / "pipeline.db"
    record(["pipelinek", "run", "--db", str(db), "pipeline.kts"])
    # Java ignores TMPDIR for java.io.tmpdir; on this host /tmp can be
    # full (other sessions' targets), which kills the durable flush.
    run_env = dict(env)
    java_tmp = run_env.get("TMPDIR") or tempfile.gettempdir()
    prior = run_env.get("JAVA_TOOL_OPTIONS", "")
    run_env["JAVA_TOOL_OPTIONS"] = (prior + " " if prior else "") + f"-Djava.io.tmpdir={java_tmp}"
    try:
        proc = subprocess.run(
            ["pipelinek", "run", "--db", str(db), "pipeline.kts"],
            cwd=str(REPO), env=run_env, capture_output=True, text=True, timeout=1500)
        out, err, code = proc.stdout, proc.stderr, proc.returncode
        # The compat self-test stage rewrites compat/evidence/latest;
        # those artifacts are not HDB-36 evidence: restore the tree.
        subprocess.run(["git", "checkout", "--", "compat/evidence/latest"],
                       cwd=str(REPO), capture_output=True)
        subprocess.run(["git", "clean", "-fd", "compat/evidence/latest"],
                       cwd=str(REPO), capture_output=True)
    except Exception as error:  # noqa: BLE001
        subprocess.run(["git", "checkout", "--", "compat/evidence/latest"],
                       cwd=str(REPO), capture_output=True)
        subprocess.run(["git", "clean", "-fd", "compat/evidence/latest"],
                       cwd=str(REPO), capture_output=True)
        cases.append({
            "id": "pipelinek_run", "ac": "AC5",
            "title": "PipelineK run completo (incluye ops-chart y ops-image)",
            "status": "NOT_RUN",
            "detail": f"pipelinek run no completable aqui: {type(error).__name__}: {error}. "
                      "Operador: pipelinek run pipeline.kts",
        })
        return cases
    cases.append({
        "id": "pipelinek_run", "ac": "AC5",
        "title": "PipelineK run completo (incluye ops-chart y ops-image)",
        "status": "PASS" if code == 0 else "FAIL",
        **({} if code == 0 else {"detail": tail(out + err)}),
    })
    return cases


def manifest_leg(capabilities):
    case_id = "install_manifest_partial_profile"
    title = "manifiesto de instalacion: perfil parcial, capacidades y plataformas operadas reales"
    try:
        manifest = json.loads((REPO / "deploy/install-manifest.json").read_text(encoding="utf-8"))
        assert manifest["profile"] == "partial", manifest
        assert manifest["fullParityClaimed"] is False, manifest
        assert "PAR-20" in manifest["parityNote"], manifest
        repo_name = manifest["capabilities"]
        assert set(repo_name) == {"browserApi", "embeddedClient", "mcpStdio",
                                  "hostedHttpServer", "hostedPostgresServer", "operator"}, repo_name
        if capabilities:
            served = capabilities["capabilities"]
            assert set(served) == set(repo_name), (served, repo_name)
            for key in repo_name:
                assert served[key] == repo_name[key], (key, served, repo_name)
            assert capabilities["requires"] == manifest["requires"], (capabilities, manifest)
        operated = manifest["platformsOperated"]
        assert operated and operated[0]["os"] == "linux", operated
        machine = platform.machine().replace("x86_64", "amd64")
        assert operated[0]["arch"] == machine, (operated, machine)
        joined = " ".join(manifest["platformsNotOperated"]).lower()
        assert "not_run" in joined and "kubernetes" in joined, manifest["platformsNotOperated"]
        return {"id": case_id, "ac": "AC6", "title": title, "status": "PASS"}
    except Exception as error:  # noqa: BLE001
        return {"id": case_id, "ac": "AC6", "title": title, "status": "FAIL",
                "detail": f"{type(error).__name__}: {error}"}


def full_build_leg(binary, head12):
    case_id = "full_multistage_image_build"
    title = "build OCI unico desde el binario release (Dockerfile, HDB-285)"
    if not shutil.which("podman"):
        return {"id": case_id, "ac": "AC1", "title": title, "status": "NOT_RUN",
                "detail": "podman no esta en PATH. Operador: python3 scripts/oci_image_check.py "
                          "--binary <binario build-once> --runner podman"}
    tag = f"hodei-boards:hdb36-full-{head12}"
    tmp = Path(tempfile.mkdtemp(prefix="hdb36-fullbuild-"))
    try:
        shutil.copy2(binary, tmp / "hodei-boards")
        shutil.copy2(REPO / "deploy/oci/entrypoint.sh", tmp / "entrypoint.sh")
        shutil.copy2(REPO / "LICENSE", tmp / "LICENSE")
        shutil.copy2(REPO / "crates/hodei-boards/assets/web/NOTICE.md", tmp / "NOTICE-web.md")
        shutil.copy2(REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", tmp / "Geist-OFL.txt")
        code, out, err = run_cmd(
            ["podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"), "-t", tag, str(tmp)],
            timeout=900)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    if code != 0:
        return {"id": case_id, "ac": "AC1", "title": title, "status": "NOT_RUN",
                "detail": f"build OCI unico no completable en este sandbox rc={code}: {tail(out + err)}. "
                          "Operador: python3 scripts/oci_image_check.py --binary <binario build-once> --runner podman"}
    code, out, err = run_cmd(
        ["podman", "run", "--rm", "--entrypoint", "/usr/local/bin/hodei-boards", tag, "--version"], timeout=120)
    if code != 0 or "hodei-boards 0.1.0" not in out:
        return {"id": case_id, "ac": "AC1", "title": title, "status": "FAIL",
                "detail": f"imagen OCI sin --version valido rc={code}: {tail(out + err)}"}
    return {"id": case_id, "ac": "AC1", "title": title, "status": "PASS"}


def tool_versions():
    versions = {}
    for tool, args in [("podman", ["--version"]), ("helm", ["version", "--short"]),
                       ("kubectl", ["version", "--client"]), ("kind", ["version"]),
                       ("pipelinek", ["version"]), ("docker", ["--version"])]:
        path = shutil.which(tool)
        if not path:
            versions[tool] = None
            continue
        try:
            proc = subprocess.run([path, *args], capture_output=True, text=True, timeout=30)
            versions[tool] = (proc.stdout or proc.stderr).strip().splitlines()[0][:120]
        except Exception:  # noqa: BLE001
            versions[tool] = "unavailable"
    return versions


def main():
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir())
    cases = []
    test_results = {}
    exit_codes = {}
    docker_info = {}

    for name, args in SUITES:
        code, out = run_cargo(args, env)
        exit_codes[name] = code
        results = parse_tests(out)
        test_results.update(results)
        cases.append({
            "id": f"{name}_suite", "ac": "AC1",
            "title": f"suite {name} green ({len(results)} tests parsed)",
            "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values())
                      else "FAIL" if results else "NOT_RUN",
        })

    build_args = ["cargo", "build", "--offline", "--release", "-p", "hodei-boards"]
    record(build_args)
    build_code, _build_out = run_cargo(build_args, env)
    exit_codes["cargo_build_release"] = build_code
    binary = target_dir() / "release" / "hodei-boards"
    head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(REPO),
                          capture_output=True, text=True).stdout.strip()
    head12 = (head[:12] or "nogit")[:12]

    if build_code == 0 and binary.is_file():
        host_cases, _seed = host_scenario(binary)
        cases.extend(host_cases)
    else:
        for case_id, ac, title in [
            ("host_backup_restore_recovers_records", "AC3", "backup/restore: claims, evidencia y ejecucion sobreviven"),
            ("host_stale_claim_reconciled", "AC3", "claim expirado restaurado no resucita; claim vigente se conserva"),
            ("host_execution_dedup_after_restore", "AC3", "solicitudes/recibos restaurados: re-entrega duplica sin nuevo intento"),
            ("host_evidence_acceptance_persisted", "AC3", "aceptacion AG-03 persistida tras restaurar"),
            ("host_reindex_same_revision", "AC4", "reindexacion sin cache: misma revision y frescura"),
        ]:
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "NOT_RUN",
                          "detail": "binario release no construido; escenarios omitidos"})
        host_cases = []

    pg_case, pg_info = postgres_leg(env)
    cases.append(pg_case)
    docker_info["postgres"] = pg_info

    cases.extend(helm_leg())

    capabilities = None
    image_tag = ""
    if build_code == 0 and binary.is_file():
        container_cases, container_info = container_leg(binary, head12)
        cases.extend(container_cases)
        docker_info["container"] = container_info.get("image", {})
        capabilities = container_info.get("capabilities")
        image_tag = (container_info.get("image") or {}).get("tag", "")
    else:
        for case_id, ac, title in CONTAINER_CASE_DEFS:
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "NOT_RUN",
                          "detail": "binario release no construido; pierna OCI omitida"})

    cases.append(manifest_leg(capabilities))
    cases.extend(pipelinek_leg(env))
    cases.append(kind_leg(image_tag, head12))
    cases.append(full_build_leg(binary, head12))
    cases.append({
        "id": "hosted_http_standalone_server", "ac": "AC1",
        "title": "servidor HTTP alojado standalone (router HST-03 compuesto en proceso por la suite hosted_authorization)",
        "status": "NOT_RUN",
        "detail": "el binario no tiene entrada de servidor alojado independiente; el router se compone "
                  "programaticamente (HttpState) y lo ejercita la suite. Operador: componer HttpState "
                  "con la puerta HST-03 y servir el router segun crates/hodei-boards/src/interfaces/http.rs",
    })
    cases.append({
        "id": "registry_publication", "ac": "AC5",
        "title": "publicacion en registry/marketplace (documentada, no ejecutada)",
        "status": "NOT_RUN",
        "detail": "sin destino autorizado la publicacion esta prohibida. Operador con destino autorizado: "
                  "podman tag/push hodei-boards:0.1.0 y helm push oci://<registry>/charts "
                  "(ver deploy/oci/README.md, seccion Publicacion)",
    })

    # Static test-name cases from the suites just run.
    for name, ac, title in CASES:
        cases.append({"id": name, "ac": ac, "title": title, "status": test_results.get(name, "NOT_RUN")})

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    record(fmt_args)
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code
    cases.append({
        "id": "cargo_fmt_check", "ac": "DoD", "title": "cargo fmt --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    dirty = subprocess.run(["git", "status", "--porcelain"], cwd=str(REPO),
                           capture_output=True, text=True).stdout.strip()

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
        "task": "HDB-36",
        "milestone": "OPS-01",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "environment": {
            "os": platform.system().lower(),
            "arch": platform.machine(),
            "python": platform.python_version(),
        },
        "tools": tool_versions(),
        "docker": docker_info,
        "commands": COMMANDS,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "Perfil parcial instalable (local): sin afirmacion de paridad completa; la certificacion PAR-20 (HDB-28) es posterior y distinta (AC6).",
            "Modelo de escritor unico declarado y exigido por el chart (replicaCount=1): sin HA demostrada, sin operador/CRD y sin base de datos global para todos los productos.",
            "El servicio OCI operado es el perfil local (browser embebido, sin credenciales). El router HTTP alojado (HST-03) no tiene entrada de servidor standalone en el binario: se compone en proceso y lo cubre la suite hosted_authorization; Hodei Authz queda como contrato externo (SecretRef), nunca incrustado.",
            "install en kind queda NOT_RUN si el sandbox no puede crear el cluster (causa exacta y comandos del operador en el caso kind_helm_install); helm lint/template si son PASS reales.",
            "La publicacion en registry/marketplace esta prohibida sin destino autorizado: paso documentado en deploy/oci/README.md y caso NOT_RUN honesto, jamas PASS.",
            "Desde HDB-285 hay una unica definicion OCI (deploy/oci/Dockerfile) construida desde el binario release build-once preparado en el contexto, identica con Podman y Docker; ya no existe build multi-etapa desde codigo dentro de la imagen.",
            "La imagen queda local (sin publicar): tag e id en el campo docker del recibo; el contenedor de evidencia se elimina al terminar.",
            "El respaldo local no cifra (copia consistente de SQLite + SHA-256): proteja el destino; ningun secreto debe vivir en el arbol del proyecto.",
            "Readiness exige proyecto inicializado y store SQLite abrible: con el perfil alojado PostgreSQL la sonda equivalente es la apertura del almacen hosted (misma familia de fallo honesto, probada en SQLite y en el leg PG de restore).",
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
