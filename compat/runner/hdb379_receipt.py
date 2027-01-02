#!/usr/bin/env python3
"""HDB-379 receipt: README/state documentation against the real binary.

Scope (refined, docs-only): this runner proves that the README status
section matches the binary built from the same tree, without touching
product code or hot files of other tasks (``docs/perfiles.md`` is not
checked here because HDB-414/HDB-423 own it in flight).

Checks:
- AC1: ``--version`` revision equals ``capabilities discover`` revision
  and appears in the README "Estado revisado" section; ``--help`` lists
  board/overview/workspace/portfolio/cleanup/group/open/service/remote;
  the stale "no hay todavia TUI" claim is absent from the README.
- AC2: every relative link in the README resolves on disk. External
  links are listed, never fetched (offline runner): NOT_RUN below.
- AC3: ``deploy/install-manifest.json`` channels are candidate/
  candidate/dev (none stable) and the README says so without promising
  a public download.
- AC4/DoD2: in an empty temporary HOME, a filesystem project without
  Git (``init --no-git`` + task create/list), an optional group query
  (``group projects`` with no group) and a personal project
  (``init --personal`` stores under XDG dirs, writes nothing to cwd).
- AC5: ``open --no-open --port <free>`` in a terminal with no desktop
  browser serves ``/readyz`` with the same revision and stops on
  SIGINT (exit 0). ``board --help``/pipe and ``overview`` pipe run
  without a TTY; ``workspace browse`` without a TTY refuses honestly.

NOT_RUN (declared, never simulated): desktop-icon launch (no graphical
session in the runner), two live remote clients against serve-team
(TLS fixture owned by the team-server surface), interactive TTY visual
rendering of board/workspace browse, and external link fetching.

Usage:
  CARGO_TARGET_DIR=<private target> cargo build -j2 -p hodei-boards
  python3 compat/runner/hdb379_receipt.py [--binary <path>]

Exit 0 means every check passed; 1 means a check failed; 2 runner error.
"""

import argparse
import json
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE_DIR = REPO / "compat" / "evidence" / "hdb-379"
EVIDENCE = EVIDENCE_DIR / "receipt.json"
README = REPO / "README.md"

NOT_RUN = [
    "desktop icon launch (no graphical session; terminal --no-open only)",
    "two live remote clients against serve-team (TLS fixture not run)",
    "interactive TTY rendering of board/workspace browse (pipe/help only)",
    "external link fetching (offline runner; relative links checked)",
    "public Release/npm download channel (does not exist; none promised)",
]

HELP_TOKENS = [
    "board", "overview", "workspace browse", "portfolio", "cleanup",
    "group create", "open", "service", "remote", "serve-team",
    "mcp start", "capabilities discover", "doctor",
]


class Runner:
    def __init__(self, binary: Path):
        self.binary = binary
        self.checks = []

    def check(self, cid: str, ok: bool, detail: str):
        self.checks.append({"id": cid, "result": "PASS" if ok else "FAIL",
                            "detail": detail})
        return ok

    def env(self, root: Path, cwd_project: Path | None = None):
        env = dict(os.environ)
        home = root / "home"
        env.update({
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_DATA_HOME": str(home / ".local" / "share"),
            "XDG_CACHE_HOME": str(home / ".cache"),
            "XDG_STATE_HOME": str(home / ".local" / "state"),
            "XDG_RUNTIME_DIR": str(root / "run"),
            "HODEI_BOARDS_NO_CACHE": "1",
        })
        env.pop("BACKLOG_CWD", None)
        env.pop("HODEI_BOARDS_SESSION", None)
        if cwd_project is not None:
            env["BACKLOG_CWD"] = str(cwd_project)
        return env

    def run(self, args, env, cwd, timeout=20, stdin=None):
        try:
            p = subprocess.run([str(self.binary), *args], env=env, cwd=cwd,
                               capture_output=True, text=True, timeout=timeout,
                               stdin=stdin)
            return p.returncode, p.stdout + p.stderr
        except subprocess.TimeoutExpired as e:
            return -1, f"TIMEOUT {args}: {e}"


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=None)
    args = ap.parse_args()
    binary = Path(args.binary) if args.binary else (
        Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
        / "debug" / "hodei-boards")
    if not binary.is_file():
        print(f"binary not found: {binary}", file=sys.stderr)
        return 2
    r = Runner(binary)
    failures = 0

    def ck(cid, ok, detail):
        nonlocal failures
        if not r.check(cid, bool(ok), detail):
            failures += 1

    readme = README.read_text(encoding="utf-8")
    rc, version_out = r.run(["--version"], r.env(REPO), REPO)
    m = re.search(r"revision\s+([0-9a-f]{12})", version_out)
    revision = m.group(1) if m else None
    ck("version", rc == 0 and revision, version_out.strip())
    if not revision:
        print("cannot parse revision", file=sys.stderr)
        return 2

    rc, help_out = r.run(["--help"], r.env(REPO), REPO)
    missing = [t for t in HELP_TOKENS if t not in help_out]
    ck("help_surfaces", rc == 0 and not missing,
       f"missing={missing}")

    ck("readme_no_stale_tui", "no hay todavía TUI" not in readme,
       "stale absence claim removed from README")
    ck("readme_revision_section",
       "Estado revisado" in readme and revision in readme,
       f"revision {revision} cited in Estado revisado")

    # The README links this receipt; create it before the link check so a
    # first run (which writes the real receipt at the end) can pass.
    EVIDENCE_DIR.mkdir(parents=True, exist_ok=True)
    EVIDENCE.touch(exist_ok=True)
    links = re.findall(r"\[[^\]]*\]\(([^)]+)\)", readme)
    broken = [l for l in links
              if not l.startswith(("http://", "https://", "#", "mailto:"))
              and l.split("#")[0]
              and not (README.parent / l.split("#")[0]).exists()]
    ck("readme_relative_links", not broken, f"broken={broken}")

    manifest = json.loads((REPO / "deploy" / "install-manifest.json")
                          .read_text(encoding="utf-8"))
    channels = {p.get("id") or p.get("profile"): p.get("channel")
                for p in manifest.get("profiles", [])}
    ck("channels", channels.get("local") == "candidate"
       and channels.get("private") == "candidate"
       and channels.get("team") == "dev"
       and "stable" not in channels.values()
       and "candidate" in readme,
       f"channels={channels}")

    with tempfile.TemporaryDirectory(prefix="hdb379-") as td:
        root = Path(td)
        home = root / "home"
        (root / "run").mkdir(parents=True)
        os.chmod(root / "run", 0o700)
        home.mkdir(parents=True)
        env = r.env(root)
        demo = root / "demo"
        demo.mkdir()
        rc, out = r.run(["init", "Demo", "--defaults", "--no-git"], env, demo)
        ck("tmp_init_no_git", rc == 0 and (demo / "backlog").is_dir(),
           out.strip().splitlines()[:1])
        rc, out = r.run(["task", "create", "Primera tarea temporal",
                         "--ac", "La tarea aparece en task list"], env, demo)
        ck("tmp_task_create", rc == 0 and "TASK-1" in out, out.strip()[:120])
        rc, out = r.run(["task", "list"], env, demo)
        ck("tmp_task_list", rc == 0 and "Primera tarea temporal" in out,
           "created task visible in task list")
        rc, out = r.run(["capabilities", "discover", "--json"],
                        r.env(root, demo), demo)
        try:
            caps = json.loads(out)
            caps_ok = (caps.get("revision") == revision
                       and caps.get("profile") == "local"
                       and caps.get("count") == len(caps.get("capabilities", []))
                       and f"{caps.get('count')} capacidades" in readme)
            caps_detail = (f"count={caps.get('count')} "
                           f"revision={caps.get('revision')}")
        except Exception as e:  # noqa: BLE001 - receipt records the parse error
            caps_ok, caps_detail = False, f"json parse: {e}; {out[:200]}"
        ck("capabilities_cross", caps_ok, caps_detail)
        rc, out = r.run(["group", "projects", "--json"], env, demo)
        try:
            grp = json.loads(out)
            grp_ok = rc == 0 and grp.get("partial") is False
            grp_detail = f"total={grp.get('total')} partial={grp.get('partial')}"
        except Exception as e:  # noqa: BLE001
            grp_ok, grp_detail = False, f"{e}; {out[:200]}"
        ck("group_optional", grp_ok, grp_detail)
        rc, out = r.run(["remote", "profiles"], env, demo)
        ck("remote_profiles_mechanism", "no remote profiles configured" in out,
           out.strip()[:120])
        rc, out = r.run(["doctor", "--support"], env, demo)
        ck("doctor_support", rc == 0 and revision in out and "redacted" in out,
           "redacted support bundle carries the same revision")
        rc, out = r.run(["board", "--help"], env, demo)
        ck("board_pipe_help", rc == 0 and "Kanban" in out, out.strip()[:120])
        rc, out = r.run(["overview"], env, demo, stdin=subprocess.DEVNULL)
        ck("overview_pipe", rc == 0 and "Project Overview" in out
           and "Primera tarea temporal" in out, "plain-text overview on a pipe")
        rc, out = r.run(["workspace", "browse"], env, demo,
                        stdin=subprocess.DEVNULL)
        ck("workspace_browse_needs_tty",
           "requires an interactive terminal" in out,
           f"exit={rc} (honest refusal without TTY)")
        ck("open_no_open", *_open_check(r, env, demo, revision))
        # Personal managed storage: separate empty HOME, launch dir untouched.
        proot = root / "personal"
        (proot / "run").mkdir(parents=True)
        os.chmod(proot / "run", 0o700)
        (proot / "home").mkdir(parents=True)
        launch = proot / "launch"
        launch.mkdir()
        penv = r.env(proot)
        rc, out = r.run(["init", "DemoPersonal", "--defaults", "--no-git",
                         "--personal"], penv, launch)
        store = (proot / "home" / ".local" / "share" / "hodei" / "boards"
                 / "projects" / "demopersonal")
        catalog = (proot / "home" / ".config" / "hodei" / "boards"
                   / "catalog.toml")
        ck("personal_storage", rc == 0 and store.is_dir() and catalog.is_file()
           and not any(launch.iterdir()),
           f"store={store.is_dir()} catalog={catalog.is_file()} "
           f"launch_empty={not any(launch.iterdir())}")

    head = subprocess.run(["git", "rev-parse", "--short=12", "HEAD"],
                          cwd=REPO, capture_output=True, text=True)
    receipt = {
        "schemaVersion": 1,
        "task": "HDB-379",
        "date": time.strftime("%Y-%m-%d"),
        "binary": version_out.strip(),
        "revision": revision,
        "runner_head": head.stdout.strip(),
        "external_links_not_fetched": [l for l in links
                                       if l.startswith(("http://", "https://"))],
        "checks": r.checks,
        "not_run": NOT_RUN,
    }
    EVIDENCE_DIR.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
                        encoding="utf-8")
    passed = sum(1 for c in r.checks if c["result"] == "PASS")
    print(f"HDB-379 receipt: {passed}/{len(r.checks)} PASS -> {EVIDENCE}")
    for c in r.checks:
        print(f"  {c['result']} {c['id']}: {c['detail']}")
    print(f"  NOT_RUN: {len(NOT_RUN)} items declared")
    return 1 if failures else 0


def _open_check(r: Runner, env, demo: Path, revision: str):
    port = free_port()
    log = demo / "open-hdb379.log"
    with open(log, "w", encoding="utf-8") as fh:
        proc = subprocess.Popen(
            [str(r.binary), "open", "--no-open", "--port", str(port),
             "--idle-seconds", "0"],
            env=env, cwd=demo, stdout=fh, stderr=subprocess.STDOUT)
        try:
            ready = None
            for _ in range(60):
                if proc.poll() is not None:
                    break
                try:
                    with urllib.request.urlopen(
                            f"http://127.0.0.1:{port}/readyz", timeout=2) as resp:
                        ready = json.loads(resp.read().decode())
                    break
                except Exception:  # noqa: BLE001 - poll until listening
                    time.sleep(0.25)
            ok_ready = bool(ready) and ready.get("ready") is True \
                and ready.get("revision") == revision
            proc.send_signal(signal.SIGINT)
            rc = proc.wait(timeout=10)
            return ok_ready and rc == 0, \
                f"port={port} ready={ready} stop_exit={rc}"
        except Exception as e:  # noqa: BLE001 - receipt records it
            try:
                proc.kill()
            except Exception:  # noqa: BLE001
                pass
            return False, f"open check error: {e}"


if __name__ == "__main__":
    sys.exit(main())
