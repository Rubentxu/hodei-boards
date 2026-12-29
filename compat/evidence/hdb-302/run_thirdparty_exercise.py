#!/usr/bin/env python3
"""Third-party first-install exercise for HDB-302 (KUBE-30).

Reproducible, secret-free, no telemetry: every third-party step runs
in a clean environment (fresh empty prefix and HOME under a temp
work dir, minimal PATH) exactly as a third party following
docs/ejemplo-cinco-minutos.md would, and is timed locally.

Steps (AC1): install the HDB-283 package with packaging/install.sh,
verify --version, init the first project (--no-git), create the
first task by CLI, generate the MCP stdio client configuration
(HDB-290) and complete a real initialize/tools-list handshake
against the installed binary, then verify with task list and
`doctor --support`.

Redaction (AC2): a second project carries planted credential-shaped
lines and a marker title; `doctor --support` output (stdout+stderr)
is grepped negatively for every marker. The plain corpus doctor is
also exercised on duplicate IDs whose reference line carries a
planted bearer token. New docs/SECURITY are grepped for URLs to
unpublished channels (Releases/npm); none may exist as links.

N-1: a mechanical rollback proves packaging/rollback.sh repoints
`current` between installed labels (same bytes, second label); the
real two-build rollback proof is HDB-283's exercise. Uninstall must
preserve the user's project outside the prefix.

Package setup: with --package <tarball> the prebuilt HDB-283 package
is used (setup time recorded separately); without it, the runner
builds via scripts/build_once.py + packaging/make_package.py into
the temp work dir (requires a clean tree).

Run from a clean tree:
    python3 compat/evidence/hdb-302/run_thirdparty_exercise.py
    python3 compat/evidence/hdb-302/run_thirdparty_exercise.py --package /tmp/pkg.tar.gz
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
HERE = Path(__file__).resolve().parent
TITLE = "Primera tarea de ejemplo"


def mem_available_kb():
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemAvailable:"):
            return line.split(":", 1)[1].strip()
    return "unknown"


def glibc_host(run):
    proc = run(["ldd", "--version"])
    text = proc.stdout.splitlines()[0] if proc.stdout.strip() else ""
    match = re.search(r"(\d+\.\d+)", text)
    return match.group(1) if match else None


def mcp_probe(binary, demo, config_path, base_env=None):
    """Real stdio handshake against the installed server.

    The probe runs with a minimal explicit environment (PATH, LANG,
    the caller's HOME from base_env, plus the generated entry's own
    env): it never inherits the runner's full os.environ.
    """
    import select

    config = json.loads(Path(config_path).read_text(encoding="utf-8"))
    entry = next(iter(config["mcpServers"].values()))
    # mcp config canonicalizes the invoked symlink path to the real
    # versions/<label>/bin/hodei-boards path. Compare resolved paths
    # and spawn exactly what a real client would spawn: the entry.
    assert Path(entry["command"]).resolve() == Path(binary).resolve(), entry
    assert "--cwd" in entry["args"] and str(demo) in entry["args"], entry
    probe_env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "LANG": "C.UTF-8"}
    if base_env and "HOME" in base_env:
        probe_env["HOME"] = base_env["HOME"]
    probe_env.update(entry.get("env", {}))
    proc = subprocess.Popen(
        [entry["command"], *entry["args"]],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        cwd=entry.get("cwd") or str(demo),
        env=probe_env,
    )

    def send(payload):
        proc.stdin.write(json.dumps(payload) + "\n")
        proc.stdin.flush()

    send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "hdb302-exercise", "version": "1.0"}}})
    send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    send({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
    frames = {}
    deadline = time.time() + 20
    while time.time() < deadline and len(frames) < 2:
        ready, _, _ = select.select([proc.stdout], [], [], 1.0)
        if not ready:
            continue
        line = proc.stdout.readline()
        if not line:
            break
        if line.strip():
            frame = json.loads(line)
            if "id" in frame:
                frames[frame["id"]] = frame
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
    init = frames.get(1, {}).get("result", {})
    tools = frames.get(2, {}).get("result", {}).get("tools", [])
    return {
        "protocolVersion": init.get("protocolVersion"),
        "serverInfo": init.get("serverInfo"),
        "tools": len(tools),
        "stdoutProtocolOnly": all(
            json.loads(line).get("jsonrpc") == "2.0"
            for line in [json.dumps(f) for f in frames.values()]
        ),
    }


def main(argv=None):
    import argparse

    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--package", default=None,
                        help="prebuilt HDB-283 tarball (skip setup build)")
    parser.add_argument("--work", default=None,
                        help="work directory (default: mkdtemp)")
    parser.add_argument("--out", default=str(HERE / "receipt.json"))
    args = parser.parse_args(argv)

    work = Path(args.work) if args.work else Path(
        tempfile.mkdtemp(prefix="hdb302-"))
    work.mkdir(parents=True, exist_ok=True)
    home = work / "home"
    home.mkdir(exist_ok=True)
    prefix = work / "prefix"
    demo = work / "demo"
    demo2 = work / "demo-secret"
    checks = []
    commands = []
    timings = []
    clean_env = {
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "HOME": str(home),
        "LANG": "C.UTF-8",
    }

    def check(cid, ac, ok, detail):
        checks.append({"id": cid, "ac": ac,
                       "status": "PASS" if ok else "FAIL", "detail": detail})

    def run(cmd, cwd=None, env=None, timeout=600):
        commands.append(" ".join(str(c) for c in cmd))
        return subprocess.run(
            [str(c) for c in cmd], cwd=str(cwd) if cwd else None,
            env=env if env is not None else dict(os.environ),
            capture_output=True, text=True, timeout=timeout, check=False,
        )

    def timed_step(name, fn):
        start = time.perf_counter()
        result = fn()
        elapsed = round(time.perf_counter() - start, 3)
        timings.append({"step": name, "seconds": elapsed})
        return result

    receipt = {
        "task": "HDB-302",
        "title": "Facilitar la primera instalación y el soporte",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "memAvailableAtStart": mem_available_kb(),
        "workDir": str(work),
        "checks": checks,
        "commands": commands,
        "timingsThirdParty": timings,
    }

    # --- Setup (not counted in the third-party five minutes). ---
    setup_start = time.perf_counter()
    if args.package:
        package = Path(args.package)
        setup_mode = f"prebuilt package {package} sha256="
        digest = subprocess.run(
            ["sha256sum", str(package)], capture_output=True, text=True)
        setup_mode += digest.stdout.split()[0][:16] if digest.stdout else "?"
        check("setup_package_provided", "AC1", package.is_file(), setup_mode)
    else:
        target_dir = work / "cargo-target"
        env = dict(os.environ)
        env["CARGO_TARGET_DIR"] = str(target_dir)
        env["CARGO_BUILD_JOBS"] = "2"
        sha = run(["git", "rev-parse", "HEAD"], env=env).stdout.strip()
        build = run(["python3", str(REPO / "scripts/build_once.py"),
                     "--expect-sha", sha,
                     "--receipt", str(work / "hdb279-receipt.json")], env=env)
        check("setup_build_once", "AC1", build.returncode == 0,
              (build.stdout + build.stderr).strip().splitlines()[-1:]
              and (build.stdout + build.stderr).strip().splitlines()[-1] or "")
        binary = target_dir / "x86_64-unknown-linux-gnu/release/hodei-boards"
        package = work / "hodei-boards-paquete.tar.gz"
        pack = run(["python3", str(REPO / "packaging/make_package.py"),
                    "--binary", str(binary),
                    "--receipt", str(work / "hdb279-receipt.json"),
                    "--out", str(work / "paquete"),
                    "--tarball", str(package)], env=env)
        check("setup_package_built", "AC1", pack.returncode == 0,
              (pack.stdout + pack.stderr).strip().splitlines()[-1:]
              and (pack.stdout + pack.stderr).strip().splitlines()[-1] or "")
    receipt["setupSeconds"] = round(time.perf_counter() - setup_start, 3)
    receipt["setupMode"] = "prebuilt" if args.package else "built by runner"

    bin_path = prefix / "bin" / "hodei-boards"

    def step_install():
        return run(["sh", str(REPO / "packaging/install.sh"),
                    str(package), str(prefix)], cwd=work, env=clean_env)

    proc = timed_step("1-install-package", step_install)
    check("install_clean_prefix", "AC1", proc.returncode == 0
          and bin_path.exists(),
          (proc.stdout + proc.stderr).strip().splitlines()[-1]
          if (proc.stdout + proc.stderr).strip() else "")

    def step_version():
        return run([str(bin_path), "--version"], env=clean_env)

    proc = timed_step("2-version", step_version)
    version_line = proc.stdout.strip()
    receipt["binaryVersionLine"] = version_line
    receipt["hostGlibc"] = glibc_host(
        lambda c: run(c, env=clean_env))
    check("installed_version_line", "AC1", proc.returncode == 0
          and version_line.startswith("hodei-boards 0.1.0 (revision ")
          and ", profile release)" in version_line, version_line)

    def step_init():
        demo.mkdir(parents=True, exist_ok=True)
        return run([str(bin_path), "init", "Demo cinco minutos",
                    "--defaults", "--no-git"], cwd=demo, env=clean_env)

    proc = timed_step("3-init-project", step_init)
    check("init_first_project", "AC1", proc.returncode == 0
          and (demo / "backlog" / "config.yml").is_file(),
          (proc.stdout + proc.stderr).strip().splitlines()[-1]
          if (proc.stdout + proc.stderr).strip() else "")

    def step_task():
        created = run([str(bin_path), "task", "create", TITLE,
                       "--ac", "La tarea aparece en task list"],
                      cwd=demo, env=clean_env)
        listed = run([str(bin_path), "task", "list"],
                     cwd=demo, env=clean_env)
        return created, listed

    created, listed = timed_step("4-create-first-task", step_task)
    check("create_first_task", "AC1", created.returncode == 0
          and TITLE in listed.stdout,
          f"create rc={created.returncode} listed_contains_title="
          f"{TITLE in listed.stdout}")

    def step_mcp():
        cfg = work / "mcp.json"
        gen = run([str(bin_path), "mcp", "config", "--client", "generic",
                   "--cwd", str(demo), "--output", str(cfg)],
                  cwd=demo, env=clean_env)
        probe = mcp_probe(bin_path, demo, cfg, base_env=clean_env) \
            if gen.returncode == 0 else {}
        return gen, probe

    gen, probe = timed_step("5-mcp-config-and-handshake", step_mcp)
    receipt["mcpProbe"] = probe
    check("mcp_config_and_handshake", "AC1", gen.returncode == 0
          and probe.get("protocolVersion") == "2025-06-18"
          and probe.get("tools", 0) > 0,
          f"protocolVersion={probe.get('protocolVersion')} "
          f"tools={probe.get('tools')} serverInfo={probe.get('serverInfo')}")

    def step_verify():
        listed2 = run([str(bin_path), "task", "list"], cwd=demo, env=clean_env)
        support = run([str(bin_path), "doctor", "--support"],
                      cwd=demo, env=clean_env)
        return listed2, support

    listed2, support = timed_step("6-verify-and-support", step_verify)
    (HERE / "support-bundle.txt").write_text(
        support.stdout, encoding="utf-8")
    check("verify_task_and_support_bundle", "AC1",
          TITLE in listed2.stdout and support.returncode == 0
          and "counts.tasks: 1" in support.stdout
          and "corpus.healthy: true" in support.stdout,
          "task list relee la tarea; support counts.tasks=1 healthy=true")
    check("support_bundle_has_no_task_content", "AC2",
          TITLE not in support.stdout and TITLE not in support.stderr,
          "titulo de la tarea ausente del paquete de soporte")
    receipt["thirdPartyTotalSeconds"] = round(
        sum(t["seconds"] for t in timings), 3)

    # --- Published example script, re-run exactly as published. ---
    # docs/ejemplo-cinco-minutos.sh gets the same prebuilt package and
    # its own clean work/HOME dirs; its stdout (EJEMPLO-PASS line and
    # coarse per-step times) is recorded in the receipt. This run is
    # not part of timingsThirdParty: the fine timing above is this
    # runner's, the script's own coarse timing is its stdout.
    ejemplo_work = work / "ejemplo-published"
    ejemplo_home = work / "home-ejemplo"
    ejemplo_home.mkdir(parents=True, exist_ok=True)
    ejemplo_env = dict(clean_env)
    ejemplo_env["HOME"] = str(ejemplo_home)
    ejemplo_cmd = ["sh", str(REPO / "docs" / "ejemplo-cinco-minutos.sh"),
                   str(package), str(ejemplo_work)]
    ejemplo_proc = run(ejemplo_cmd, cwd=work, env=ejemplo_env, timeout=300)
    ejemplo_stdout_lines = ejemplo_proc.stdout.strip().splitlines()
    ejemplo_pass = (ejemplo_proc.returncode == 0
                    and "EJEMPLO-PASS" in ejemplo_proc.stdout)
    receipt["publishedExampleScript"] = {
        "command": " ".join(ejemplo_cmd),
        "returncode": ejemplo_proc.returncode,
        "stdout": ejemplo_proc.stdout,
        "stderr": ejemplo_proc.stderr,
        "ejemploPass": ejemplo_pass,
        "passLine": next((line for line in ejemplo_stdout_lines
                           if "EJEMPLO-PASS" in line), ""),
    }
    check("published_example_script_ejemplo_pass", "AC1", ejemplo_pass,
          (ejemplo_stdout_lines[-1] if ejemplo_stdout_lines else "")
          + f" rc={ejemplo_proc.returncode}")

    # --- AC2: planted secrets never reach doctor --support. ---
    markers = ["-".join(parts) for parts in (
        ("SUPPORT", "TOKEN", "MARKER"), ("SUPPORT", "ASSIGN", "MARKER"),
        ("SUPPORT", "PASS", "MARKER"), ("SUPPORT", "URLPASS", "MARKER"),
        ("SUPPORT", "PEM", "MARKER"), ("SUPPORT", "TITLE", "MARKER"),
        ("SUPPORT", "DOCTOR", "TOKEN"))]
    demo2.mkdir(parents=True, exist_ok=True)
    run([str(bin_path), "init", "Secret Fixture", "--defaults", "--no-git"],
        cwd=demo2, env=clean_env)
    secret_body = (
        f"Authorization: Bearer {markers[0]}\n"
        f"token={markers[1]} password: {markers[2]}\n"
        f"https://user:{markers[3]}@example.invalid/hook\n"
        "-----BEGIN PRIVATE KEY-----\n"
        f"{markers[4]}\n"
        "-----END PRIVATE KEY-----\n"
        "Ordinary prose that must stay inside the task file.\n")
    (demo2 / "backlog" / "tasks").mkdir(parents=True, exist_ok=True)
    (demo2 / "backlog" / "tasks" / f"task-1 - {markers[5]}.md").write_text(
        "---\nid: task-1\n"
        f"title: {markers[5]}\n"
        "status: To Do\n"
        "created_date: '2026-01-01T00:00:00Z'\n"
        "dependencies: []\n---\n\n## Description\n\n" + secret_body,
        encoding="utf-8")
    secret_support = run([str(bin_path), "doctor", "--support"],
                         cwd=demo2, env=clean_env)
    leaked = [m for m in markers[:6]
              if m in secret_support.stdout or m in secret_support.stderr]
    leaked += [m for m in ("Ordinary prose", "task-1 -")
               if m in secret_support.stdout]
    check("support_redacts_planted_secrets", "AC2",
          secret_support.returncode == 0 and not leaked,
          f"filtrationes={leaked}")

    # --- AC2: plain doctor preview redacts bearer tokens in references. ---
    (demo2 / "backlog" / "tasks" / "task-1 - Second.md").write_text(
        (demo2 / "backlog" / "tasks" / f"task-1 - {markers[5]}.md")
        .read_text(encoding="utf-8"), encoding="utf-8")
    (demo2 / "backlog" / "tasks" / "task-3 - Reviewer.md").write_text(
        "---\nid: task-3\ntitle: Reviewer\nstatus: To Do\n"
        "created_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n"
        "## Description\n\nSee task-1. Authorization: Bearer "
        f"{markers[6]}\n", encoding="utf-8")
    # New spelling forms (HDB-302 correction): spaced '=', JSON with
    # spaces, hyphenated key, multi-word password:, second URL.
    new_markers = ["SUPPORT-SPACE-EQ-MARKER", "SUPPORT-JSON-MARKER",
                   "SUPPORT-HYPHEN-MARKER", "SUPPORT-MULTI-A-MARKER",
                   "SUPPORT-MULTI-B-MARKER", "SUPPORT-URL2-MARKER",
                   "SUPPORT-URL3-MARKER"]
    (demo2 / "backlog" / "tasks" / "task-4 - Forms.md").write_text(
        "---\nid: task-4\ntitle: Forms\nstatus: To Do\n"
        "created_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n"
        "## Description\n\n"
        f"See task-1 token = {new_markers[0]} "
        f'{{\"token\": \"{new_markers[1]}\"}} '
        f"api-key={new_markers[2]} "
        f"password: {new_markers[3]} {new_markers[4]} "
        f"https://example.invalid/plain "
        f"https://user:{new_markers[5]}@example.invalid/x "
        f"https://admin:{new_markers[6]}@example.invalid/y\n",
        encoding="utf-8")
    plain = run([str(bin_path), "doctor"], cwd=demo2, env=clean_env)
    check("doctor_preview_redacts_bearer", "AC2",
          markers[6] not in plain.stdout and "<redacted>" in plain.stdout
          and "See task-1" in plain.stdout,
          "token plantado ausente, marcador presente, texto ordinario vivo")
    leaked_new = [m for m in new_markers if m in plain.stdout]
    check("doctor_preview_redacts_new_forms", "AC2",
          not leaked_new and "<redacted>" in plain.stdout,
          f"formas nuevas filtradas={leaked_new}")

    # --- AC2: no links to unpublished channels in the new docs. ---
    doc_files = [REPO / "docs" / "perfiles.md",
                 REPO / "docs" / "ejemplo-cinco-minutos.md",
                 REPO / "docs" / "politica-n-1.md",
                 REPO / "SECURITY.md"]
    url_hits = []
    channel_hits = []
    for path in doc_files:
        text = path.read_text(encoding="utf-8")
        # External URLs only: loopback curl examples (127.0.0.1) are real
        # commands, not channel links. Markdown link targets count too.
        if re.search(r"https?://(?!127\.0\.0\.1(?:[:/\s]|$)|localhost(?:[:/\s]|$))", text):
            url_hits.append(path.name)
        for pattern in (r"releases/download", r"npmjs\.org",
                        r"registry\.npmjs", r"/releases(?:/|\s|$)"):
            if re.search(pattern, text):
                channel_hits.append(f"{path.name}:{pattern}")
    check("no_pending_channel_links", "AC2",
          not url_hits and not channel_hits,
          f"urls={url_hits} channels={channel_hits} (pendiente solo en texto)")

    # --- N-1 mechanical rollback between installed labels. ---
    labels = sorted(p.name for p in (prefix / "versions").iterdir()
                    if p.is_dir())
    label1 = labels[0] if labels else ""
    revision = label1.rsplit("-", 1)[-1] if label1 else ""
    label2 = f"0.1.1-{revision}"
    shutil.copytree(prefix / "versions" / label1,
                    prefix / "versions" / label2)
    rb = run(["sh", str(REPO / "packaging/rollback.sh"), str(prefix), label2],
             cwd=work, env=clean_env)
    back = run(["sh", str(REPO / "packaging/rollback.sh"), str(prefix), label1],
               cwd=work, env=clean_env)
    current = os.readlink(prefix / "current") if (prefix / "current").exists() else ""
    check("rollback_mechanical_repoint", "AC1",
          rb.returncode == 0 and back.returncode == 0
          and current == f"versions/{label1}",
          f"label1={label1} label2={label2} final_current={current} "
          "(misma bytes; prueba real de dos builds en HDB-283)")

    # --- Uninstall preserves the user project outside the prefix. ---
    task_files_before = sorted(
        p.name for p in (demo / "backlog" / "tasks").glob("*.md"))
    un = run(["sh", str(REPO / "packaging/uninstall.sh"), str(prefix)],
             cwd=work, env=clean_env)
    task_files_after = sorted(
        p.name for p in (demo / "backlog" / "tasks").glob("*.md"))
    check("uninstall_preserves_project", "AC1",
          un.returncode == 0 and task_files_before == task_files_after
          and bool(task_files_after),
          f"uninstall rc={un.returncode} tareas conservadas={task_files_after}")

    receipt["abandonmentPoints"] = [
        {"point": "PATH sin prefix/bin tras instalar",
         "observed": "command not found si se omite el export",
         "adjustment": "paso 1 exporta PATH y verifica con --version"},
        {"point": "binario suelto sin paquete",
         "observed": "install.sh exige manifiesto (HDB-283)",
         "adjustment": "la guia parte del paquete tarball/dir"},
        {"point": "init sin nombre o sin repo Git",
         "observed": "init exige nombre; sin --no-git exige repo",
         "adjustment": "nombre entrecomillado + --no-git en el ejemplo"},
        {"point": "build-once con CARGO_TARGET_DIR compartido sucio",
         "observed": "lock-cache-mismatch en el host del ejercicio",
         "adjustment": "destino dedicado al construir el paquete"},
        {"point": "esperar una URL de MCP",
         "observed": "el transporte es stdio, sin URL ni puerto",
         "adjustment": "el paso 4 lo declara y prueba el handshake"},
        {"point": "mcp config canoniza la ruta del binario",
         "observed": "config apunta a versions/<etiqueta>/bin/... y no a prefix/bin/... (mismo binario resuelto)",
         "adjustment": "la sonda lanza la entrada generada tal cual; regenerar tras rollback"},
        {"point": "adjuntar salidas sin redactar a una incidencia",
         "observed": "doctor clasico imprime lineas de referencia",
         "adjustment": "doctor --support redactado; plantilla lo exige"},
    ]
    receipt["notRun"] = [
        "Clientes MCP reales de terceros (Claude/Cursor/VS Code): NOT_RUN, igual que HDB-290; handshake con cliente sintético propio.",
        "Instalación en clúster real (perfiles Kubernetes): NOT_RUN; ver deploy/oci/README.md y validate_chart.",
        "Rollback real de dos builds distintos: cubierto por HDB-283; aquí solo repuntado mecánico.",
        "Publicación externa Release/npm: pendiente, sin enlaces en la documentación.",
    ]

    passed = sum(1 for c in checks if c["status"] == "PASS")
    receipt["summary"] = f"{passed}/{len(checks)} checks PASS"
    receipt["ac1"] = "PASS" if all(
        c["status"] == "PASS" for c in checks if c["ac"] == "AC1") else "FAIL"
    receipt["ac2"] = "PASS" if all(
        c["status"] == "PASS" for c in checks if c["ac"] == "AC2") else "FAIL"
    out_path = Path(args.out)
    out_path.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n",
                        encoding="utf-8")
    print(receipt["summary"], "AC1", receipt["ac1"], "AC2", receipt["ac2"])
    print(f"third-party total: {receipt['thirdPartyTotalSeconds']}s "
          f"(setup {receipt['setupMode']}: {receipt['setupSeconds']}s)")
    for timing in timings:
        print(f"  {timing['step']}: {timing['seconds']}s")
    print(f"receipt: {out_path}")
    return 0 if passed == len(checks) else 1


if __name__ == "__main__":
    sys.exit(main())
