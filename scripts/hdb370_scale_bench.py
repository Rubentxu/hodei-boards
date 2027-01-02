#!/usr/bin/env python3
"""Scale regression and cost measurement for HDB-370 (R12-PERF).

Runs the release hodei-boards server over synthetic corpora generated
by position (1,000 / 10,000 / 100,000 tasks; 300,000 optional via
--scales), compares cold and warm start, measures bytes transferred,
p95 latency per board endpoint, Markdown opens, server memory,
browser requests, DOM nodes and JS heap, cursor-walk duplicate checks
(AC5), an /api/metrics scrape (AC4), and evaluates the predeclared
HDB-370 budgets. Derived from scripts/hdb363_scale_bench.py with the
same corpus generator and method; the HDB-363 evidence is untouched.

Corpus generation is deterministic by position and lives outside the
repository (--work-dir); no synthetic corpus is ever committed.

Usage (exact command is recorded in the evidence JSON):
  python3 scripts/hdb370_scale_bench.py \
      --binary /path/to/release/hodei-boards \
      --work-dir /tmp/muse-hdb370-bench \
      --out compat/evidence/hdb-370/measurements.json

Measurements are only taken with the release binary. Browser probes use
Playwright through scripts/hdb363_browser_probe.mjs. Markdown opens are
counted with strace on dedicated cold/warm runs so tracing overhead never
pollutes the latency samples.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import glob
import hashlib
import http.client
import json
import math
import os
import platform
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

SCALES = [1000, 10000, 100000]

# HDB-370 budgets, fixed BEFORE any measurement of this task and never
# moved afterwards (documented in compat/evidence/hdb-370/README.md).
# warmP95Ms / serverPeakRssMiB / cold budgets / zero warm Markdown opens
# are AC1 verbatim; the browser/entry/idle budgets are inherited from
# HDB-363 unchanged as regression guards. The 300,000 degradation
# bounds are declared now, before the optional 300k run: at most 3x the
# 100k corpus implies at most ~3x validation cost and ~3x index
# memory, bounded at 1,500 ms p95 / 2,048 MiB peak RSS / 20,000 ms cold
# entry; exceeding the product corpus cap answers a typed budget error
# instead (AC3), never an unbounded scan.
BUDGETS = {
    "warmP95Ms": 250.0,
    "coldReadyMs": 5000.0,
    "coldEntryTotalMs": 5000.0,
    "serverPeakRssMiB": 512.0,
    "warmHotMdOpens": 0,
    "degradation300kWarmP95Ms": 1500.0,
    "degradation300kServerPeakRssMiB": 2048.0,
    "degradation300kColdEntryTotalMs": 20000.0,
    "browserJsHeapMiB": 32.0,
    "browserDomNodes": 4000,
    "browserBoardTransferKiB": 512.0,
    "boardApiEntryBytes": 256 * 1024,
    "fullCorpusApiRequests": 0,
    "boardBrowserTransferPctOfCorpusAtMaxScale": 1.0,
    "idleRssGrowthPct": 10.0,
}

BOARD_ENTRY = [
    ("summary", "/api/board/summary"),
    ("cards_todo", "/api/board/cards?statusId=To%20Do&limit=20"),
    ("cards_doing", "/api/board/cards?statusId=In%20Progress&limit=20"),
    ("cards_done", "/api/board/cards?statusId=Done&limit=20"),
]

WARM_ENDPOINTS = BOARD_ENTRY + [
    ("cards_global", "/api/board/cards?limit=20"),
    ("history_all", "/api/history/tasks?limit=20"),
    ("history_completed", "/api/history/tasks?scope=completed&limit=20"),
    ("history_archived", "/api/history/tasks?scope=archived&limit=20"),
    # AC5 windows: overlapping completed+archived union bounded by a
    # calendar range, plus text-filtered and Unknown-only windows.
    ("history_window", "/api/history/tasks?from=2026-01-01&until=2026-01-31&limit=20"),
    ("history_q", "/api/history/tasks?q=Synthetic%20task%201&limit=20"),
    ("history_assignee", "/api/history/tasks?assignee=ana&limit=20"),
    ("history_unknown", "/api/history/tasks?unknownDate=1&limit=20"),
]

CONFIG = """project_name: "HDB-370 Synthetic"
default_status: "To Do"
statuses: ["To Do", "In Progress", "Done"]
labels: ["backend", "frontend", "ops"]
date_format: "yyyy-mm-dd"
max_column_width: 20
default_editor: '/usr/bin/true'
auto_open_browser: false
default_port: 6420
browser_hostname: "127.0.0.1"
remote_operations: false
auto_commit: false
filesystem_only: true
bypass_git_hooks: false
check_active_branches: false
active_branch_days: 30
task_prefix: "task"
"""

BASE_TIME = dt.datetime(2026, 1, 1, 0, 0, 0, tzinfo=dt.timezone.utc)


def classify(position: int) -> str:
    """Distribution by position: 55% To Do, 27% In Progress, 7% Done active,
    5% archived (archive/tasks with stamps), 6% legacy (completed/ without
    any lifecycle stamp, so their event date reads as Unknown)."""
    mod = position % 100
    if mod < 55:
        return "todo"
    if mod < 82:
        return "doing"
    if mod < 89:
        return "done"
    if mod < 94:
        return "archived"
    return "legacy"


def task_text(position: int) -> tuple[str, bool, str]:
    kind = classify(position)
    status = {"todo": "To Do", "doing": "In Progress", "done": "Done", "archived": "Done", "legacy": "Done"}[kind]
    assignee = ("ana", "bob", "carol")[position % 3]
    label = ("backend", "frontend", "ops")[position % 3]
    lines = [
        "---",
        f"id: TASK-{position}",
        f"title: Synthetic task {position}",
        f"status: {status}",
        f"assignee: [{assignee}]",
        "created_date: '2026-01-01T00:00:00Z'",
        "updated_date: '2026-01-01T00:00:00Z'",
        f"labels: [{label}]",
        "dependencies: []",
        "priority: medium",
    ]
    if kind in ("todo", "doing", "done"):
        lines.append(f"ordinal: {position}")
    # legacy: deliberately no completed_at/archived_at stamps (Unknown date)
    if kind in ("done", "archived"):
        completed = BASE_TIME + dt.timedelta(seconds=position * 10)
        stamp = completed.strftime("%Y-%m-%dT%H:%M:%SZ")
        lines.append(f"completed_at: '{stamp}'")
        lines.append("completed_at_origin: shared-write")
    if kind == "archived":
        archived = BASE_TIME + dt.timedelta(days=1, seconds=position * 10)
        stamp = archived.strftime("%Y-%m-%dT%H:%M:%SZ")
        lines.append(f"archived_at: '{stamp}'")
        lines.append("archived_at_origin: shared-write")
    lines += [
        "---",
        "",
        "## Description",
        "",
        f"Synthetic task {position} generated by position for the HDB-370 scale measurement.",
        "",
        "## Acceptance Criteria",
        "",
        f"- [ ] Criterion {position}",
        "",
    ]
    if position % 10 == 0:
        # A checked second item exercises checklist counts on cards.
        lines[-2:-2] = [f"- [x] Checked criterion {position}", ""]
    return "\n".join(lines), kind in ("archived", "legacy"), kind


def generate_corpus(root: Path, count: int) -> dict:
    if root.exists():
        shutil.rmtree(root)
    backlog = root / "backlog"
    for sub in ("tasks", "archive/tasks", "completed", "drafts", "docs", "decisions", "milestones", ".locks"):
        (backlog / sub).mkdir(parents=True, exist_ok=True)
    (backlog / "config.yml").write_text(CONFIG, encoding="utf-8")

    tasks_dir = backlog / "tasks"
    archive_dir = backlog / "archive/tasks"
    legacy_dir = backlog / "completed"

    def write_one(position: int) -> tuple[int, bool, str]:
        text, _archived, kind = task_text(position)
        directory = {"archived": archive_dir, "legacy": legacy_dir}.get(kind, tasks_dir)
        file = directory / f"task-{position} - Synthetic task {position}.md"
        file.write_text(text, encoding="utf-8")
        return len(text.encode("utf-8")), _archived, kind

    by_status = {"todo": 0, "doing": 0, "done": 0, "archived": 0, "legacy": 0}
    total_bytes = 0
    started = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        for size, archived, kind in pool.map(write_one, range(1, count + 1), chunksize=256):
            total_bytes += size
            by_status[kind] += 1
    return {
        "tasks": count,
        "files": count,
        "markdownBytes": total_bytes,
        "byStatus": by_status,
        "generationSeconds": round(time.perf_counter() - started, 3),
        "generator": "scripts/hdb370_scale_bench.py::generate_corpus (deterministic by position, shared-write stamps)",
    }


def mem_available_gib() -> float:
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return round(int(line.split()[1]) / (1024 * 1024), 2)
    except OSError:
        pass
    return -1.0


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def find_server_pid(root_pid: int) -> int:
    """Returns root_pid unless a child process (strace wrapper) is the server."""
    try:
        children = Path(f"/proc/{root_pid}/task/{root_pid}/children").read_text().split()
    except OSError:
        return root_pid
    for child in children:
        try:
            comm = Path(f"/proc/{child}/comm").read_text().strip()
        except OSError:
            continue
        if comm == "hodei-boards":
            return int(child)
        nested = find_server_pid(int(child))
        if nested != int(child):
            return nested
    return root_pid


def rss_kb(pid: int) -> dict:
    try:
        status = Path(f"/proc/{pid}/status").read_text()
    except OSError:
        return {"vmRssKb": None, "vmHwmKb": None}
    values = {}
    for line in status.splitlines():
        if line.startswith("VmRSS:"):
            values["vmRssKb"] = int(line.split()[1])
        elif line.startswith("VmHWM:"):
            values["vmHwmKb"] = int(line.split()[1])
    return {"vmRssKb": values.get("vmRssKb"), "vmHwmKb": values.get("vmHwmKb")}


def start_server(binary: Path, corpus_root: Path, cache_dir: Path, strace_log: Path | None = None) -> dict:
    port = free_port()
    env = os.environ.copy()
    env["HODEI_BOARDS_CACHE_DIR"] = str(cache_dir)
    env["XDG_CACHE_HOME"] = str(cache_dir.parent / "xdg-cache")
    env["NO_COLOR"] = "1"
    cmd = [str(binary), "browser", "--port", str(port), "--host", "127.0.0.1"]
    if strace_log is not None:
        cmd = [
            "strace", "-f", "-e", "trace=openat,open", "-y", "-s", "512",
            "-o", str(strace_log), "--",
        ] + cmd
    started = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        cwd=str(corpus_root),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        start_new_session=True,
    )
    deadline = time.perf_counter() + 180.0
    ready = False
    while time.perf_counter() < deadline:
        if proc.poll() is not None:
            out = proc.stdout.read() if proc.stdout else ""
            raise RuntimeError(f"server exited early ({proc.returncode}): {out[-2000:]}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                ready = True
                break
        except OSError:
            time.sleep(0.01)
    if not ready:
        try:
            os.killpg(os.getpgid(proc.pid), 9)
        except OSError:
            pass
        raise RuntimeError("server did not start listening within 180s")
    ready_ms = (time.perf_counter() - started) * 1000.0
    return {
        "proc": proc,
        "port": port,
        "readyMs": round(ready_ms, 2),
        "pid": find_server_pid(proc.pid),
        "straceLog": str(strace_log) if strace_log else None,
    }


def stop_server(server: dict) -> None:
    proc = server["proc"]
    try:
        os.killpg(os.getpgid(proc.pid), 15)
    except OSError:
        pass
    try:
        proc.wait(timeout=15)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(proc.pid), 9)
        except OSError:
            pass
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
    if proc.stdout:
        try:
            proc.stdout.close()
        except OSError:
            pass


def http_get(port: int, path: str, timeout: float = 300.0) -> dict:
    started = time.perf_counter()
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request("GET", path, headers={"Connection": "close"})
        response = conn.getresponse()
        body = response.read()
        status = response.status
    finally:
        conn.close()
    elapsed_ms = (time.perf_counter() - started) * 1000.0
    info = {
        "path": path,
        "status": status,
        "ms": round(elapsed_ms, 3),
        "bytes": len(body),
    }
    if path.startswith("/api/board/") or path.startswith("/api/history/"):
        try:
            page = json.loads(body)
            info["items"] = len(page.get("items", [])) if isinstance(page.get("items"), list) else None
            info["totalVisible"] = page.get("totalVisible")
            info["hasNextCursor"] = page.get("nextCursor") is not None
            if page.get("nextCursor") is not None:
                info["nextCursor"] = page["nextCursor"]
        except Exception:
            pass
    return info


def p95_ms(samples: list[float]) -> float:
    ordered = sorted(samples)
    index = max(0, math.ceil(0.95 * len(ordered)) - 1)
    return ordered[index]


def percentile(samples: list[float], fraction: float) -> float:
    ordered = sorted(samples)
    index = max(0, math.ceil(fraction * len(ordered)) - 1)
    return ordered[index]


def count_md_opens(trace_path: Path, corpus_root: Path) -> dict:
    root = str(corpus_root.resolve())
    opens = 0
    distinct = set()
    lines = 0
    if not trace_path.exists():
        return {"mdOpens": None, "distinctMarkdown": None, "traceLines": 0, "note": "trace missing"}
    with trace_path.open("r", errors="replace") as handle:
        for line in handle:
            lines += 1
            if ".md\"" not in line:
                continue
            if root not in line:
                continue
            if "openat(" not in line and "open(" not in line:
                continue
            opens += 1
            start = line.find('"')
            end = line.find('"', start + 1)
            if start >= 0 and end > start:
                distinct.add(line[start + 1:end])
    return {"mdOpens": opens, "distinctMarkdown": len(distinct), "traceLines": lines}


def trace_phase(binary: Path, corpus_root: Path, scale_dir: Path, expected_files: int) -> dict:
    cache = scale_dir / "cache-trace"
    if cache.exists():
        shutil.rmtree(cache)
    cache.mkdir(parents=True)
    result = {}

    # Startup baseline: the server spawns its watcher before listening and the
    # watcher's initial scan opens every Markdown file once, cache or not.
    # Request-time opens are the traced total minus this baseline.
    baseline_log = scale_dir / "strace-startup-only.log"
    server = start_server(binary, corpus_root, cache, strace_log=baseline_log)
    # Wait for the watcher's initial scan to finish (one open per Markdown
    # file) so the baseline is complete at every scale; a fixed short sleep
    # would truncate it on large corpora and inflate the per-request count.
    baseline_deadline = time.perf_counter() + 180.0
    last_opened = 0
    stable_since = None
    while time.perf_counter() < baseline_deadline:
        time.sleep(0.5)
        opened = count_md_opens(baseline_log, corpus_root).get("mdOpens") or 0
        if opened >= expected_files:
            time.sleep(0.5)
            break
        if opened != last_opened:
            last_opened = opened
            stable_since = time.perf_counter()
        elif stable_since is not None and time.perf_counter() - stable_since > 5.0:
            break
    stop_server(server)
    baseline = count_md_opens(baseline_log, corpus_root)
    result["startupBaseline"] = {"trace": str(baseline_log), **baseline}

    cold_log = scale_dir / "strace-cold.log"
    server = start_server(binary, corpus_root, cache, strace_log=cold_log)
    cold_entries = [http_get(server["port"], path) for _, path in BOARD_ENTRY]
    stop_server(server)
    cold_counts = count_md_opens(cold_log, corpus_root)
    result["cold"] = {
        "trace": str(cold_log),
        "entries": [{k: e[k] for k in ("path", "status", "ms", "bytes")} for e in cold_entries],
        **cold_counts,
        "requestMdOpens": (cold_counts["mdOpens"] - (baseline["mdOpens"] or 0)) if cold_counts["mdOpens"] is not None else None,
    }

    warm_log = scale_dir / "strace-warm.log"
    server = start_server(binary, corpus_root, cache, strace_log=warm_log)
    warm_entries = [http_get(server["port"], path) for _, path in BOARD_ENTRY]
    # Second page (via the first page cursor): enrichment cost must not
    # depend on reaching this page either. Walking to the last page is
    # not attempted: every page load is O(N) server-side (see README),
    # so a full cursor walk at 100,000 would be O(N^2) by construction.
    second_page = None
    cursor = warm_entries[1].get("nextCursor")
    if cursor:
        import urllib.parse

        path2 = "/api/board/cards?statusId=To%20Do&limit=20&after=" + urllib.parse.quote(cursor, safe="")
        second_page = http_get(server["port"], path2)
        second_page = {k: second_page[k] for k in ("path", "status", "ms", "bytes", "items", "totalVisible")}
    stop_server(server)
    warm_counts = count_md_opens(warm_log, corpus_root)
    result["warm"] = {
        "trace": str(warm_log),
        "entries": [{k: e[k] for k in ("path", "status", "ms", "bytes")} for e in warm_entries],
        "secondPage": second_page,
        **warm_counts,
        "requestMdOpens": (warm_counts["mdOpens"] - (baseline["mdOpens"] or 0)) if warm_counts["mdOpens"] is not None else None,
    }
    return result


def find_playwright() -> str | None:
    pattern = os.path.expanduser("~/.npm/_npx/*/node_modules/playwright")
    matches = sorted(glob.glob(pattern))
    if matches:
        return matches[-1]
    return None


def run_browser_probe(script: Path, playwright_module: str | None, port: int, out: Path, width: int, height: int) -> dict:
    if not script.exists():
        return {"ok": False, "error": f"probe script missing: {script}"}
    env = os.environ.copy()
    if playwright_module:
        env["PLAYWRIGHT_MODULE"] = playwright_module
    cmd = [
        "node", str(script),
        "--url", f"http://127.0.0.1:{port}/board",
        "--out", str(out),
        "--width", str(width),
        "--height", str(height),
    ]
    try:
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=180)
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": "browser probe timed out"}
    if out.exists():
        try:
            data = json.loads(out.read_text())
        except Exception as exc:
            return {"ok": False, "error": f"invalid probe json: {exc}", "stderr": proc.stderr[-1000:]}
        if not data.get("ok"):
            data.setdefault("stderr", proc.stderr[-1000:])
        return data
    return {"ok": False, "error": "probe wrote no output", "stderr": proc.stderr[-1500:], "returncode": proc.returncode}


def binary_version(binary: Path) -> dict:
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    try:
        version = subprocess.run([str(binary), "--version"], capture_output=True, text=True, timeout=30).stdout.strip()
    except Exception as exc:
        version = f"unavailable: {exc}"
    return {"sha256": digest, "bytes": binary.stat().st_size, "versionOutput": version}


def environment() -> dict:
    cpu_model = "unknown"
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    rustc = "unknown"
    try:
        rustc = subprocess.run(["rustc", "--version"], capture_output=True, text=True, timeout=30).stdout.strip()
    except Exception:
        pass
    commit = "unknown"
    try:
        commit = subprocess.run(
            ["git", "-C", str(Path(__file__).resolve().parent.parent), "rev-parse", "HEAD"],
            capture_output=True, text=True, timeout=30,
        ).stdout.strip()
    except Exception:
        pass
    return {
        "platform": platform.platform(),
        "kernel": platform.release(),
        "machine": platform.machine(),
        "cpuModel": cpu_model,
        "logicalCpus": os.cpu_count(),
        "rustc": rustc,
        "gitHead": commit,
        "python": platform.python_version(),
        "bun": subprocess.run(["bun", "--version"], capture_output=True, text=True).stdout.strip() if shutil.which("bun") else "absent",
        "node": subprocess.run(["node", "--version"], capture_output=True, text=True).stdout.strip() if shutil.which("node") else "absent",
        "memTotalGiB": round(os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES") / (1024 ** 3), 1),
    }


def raw_get_text(port: int, path: str, timeout: float = 300.0) -> dict:
    """GET returning the decoded body text (metrics scrape, AC4)."""
    started = time.perf_counter()
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request("GET", path, headers={"Connection": "close"})
        response = conn.getresponse()
        body = response.read()
        status = response.status
        headers = {k.lower(): v for k, v in response.getheaders()}
    finally:
        conn.close()
    return {
        "path": path,
        "status": status,
        "ms": round((time.perf_counter() - started) * 1000.0, 3),
        "bytes": len(body),
        "retryAfter": headers.get("retry-after"),
        "text": body.decode("utf-8", errors="replace"),
    }


def raw_get_json(port: int, path: str, timeout: float = 300.0) -> dict:
    """GET returning the parsed JSON page (cursor walks, AC5)."""
    started = time.perf_counter()
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request("GET", path, headers={"Connection": "close"})
        response = conn.getresponse()
        body = response.read()
        status = response.status
    finally:
        conn.close()
    page = json.loads(body) if body else {}
    return {
        "status": status,
        "ms": round((time.perf_counter() - started) * 1000.0, 3),
        "page": page,
    }


def cursor_walk(port: int, base_path: str, max_pages: int) -> dict:
    """AC5: follow nextCursor page by page collecting task ids.

    Records page count, item count, duplicate count (an id seen
    twice across the walk), whether the walk reached the end of the
    universe (nextCursor null) and the wall time. max_pages caps
    large-corpus walks; reachedEnd=False with stopReason=pageCap is
    a declared partial walk, not a failure.
    """
    import urllib.parse

    seen: list[str] = []
    seen_set: set[str] = set()
    duplicates = 0
    pages = 0
    cursor = None
    stop_reason = "cursorExhausted"
    started = time.perf_counter()
    while True:
        path = base_path if cursor is None else base_path + "&after=" + urllib.parse.quote(cursor, safe="")
        outcome = raw_get_json(port, path)
        if outcome["status"] != 200:
            stop_reason = f"http{outcome['status']}"
            break
        pages += 1
        for item in outcome["page"].get("items", []):
            task_id = item.get("taskRef", {}).get("id", "")
            if task_id in seen_set:
                duplicates += 1
            seen_set.add(task_id)
            seen.append(task_id)
        cursor = outcome["page"].get("nextCursor")
        if cursor is None:
            break
        if pages >= max_pages:
            stop_reason = "pageCap"
            break
    return {
        "basePath": base_path,
        "pages": pages,
        "items": len(seen),
        "distinctIds": len(seen_set),
        "duplicates": duplicates,
        "reachedEnd": cursor is None and stop_reason == "cursorExhausted",
        "stopReason": stop_reason,
        "wallMs": round((time.perf_counter() - started) * 1000.0, 3),
    }


def run_scale(
    binary: Path,
    work_root: Path,
    scale: int,
    iterations: int,
    probe_script: Path,
    playwright_module: str | None,
    skip_browser: bool,
    skip_trace: bool,
    reuse_corpus: bool,
) -> dict:
    scale_dir = work_root / f"scale-{scale}"
    scale_dir.mkdir(parents=True, exist_ok=True)
    corpus_root = scale_dir / "project"
    marker = corpus_root / ".hdb363-generated"
    if reuse_corpus and marker.exists():
        corpus = json.loads(marker.read_text())
    else:
        corpus = generate_corpus(corpus_root, scale)
        marker.write_text(json.dumps(corpus))
    print(f"[{scale}] corpus: {corpus['markdownBytes']} bytes, {corpus['files']} files", flush=True)

    cache_dir = scale_dir / "cache"
    if cache_dir.exists():
        shutil.rmtree(cache_dir)
    cache_dir.mkdir(parents=True)

    # COLD run: fresh cache.
    mem_before = mem_available_gib()
    server = start_server(binary, corpus_root, cache_dir)
    cold_start_ms = server["readyMs"]
    cold_entries = [http_get(server["port"], path) for _, path in BOARD_ENTRY]
    cold_rss = rss_kb(server["pid"])
    stop_server(server)
    cold = {
        "serverStartReadyMs": cold_start_ms,
        "entries": cold_entries,
        "totalMs": round(sum(e["ms"] for e in cold_entries), 3),
        "totalBytes": sum(e["bytes"] for e in cold_entries),
        "peakRssKb": cold_rss.get("vmHwmKb"),
        "rssAfterSequenceKb": cold_rss.get("vmRssKb"),
        "memAvailableBeforeGiB": mem_before,
        "memAvailableAfterGiB": mem_available_gib(),
    }
    print(f"[{scale}] cold ready {cold_start_ms} ms, summary {cold_entries[0]['ms']} ms, total {cold['totalMs']} ms", flush=True)

    # WARM run: populated cache.
    server = start_server(binary, corpus_root, cache_dir)
    warm_start_ms = server["readyMs"]
    warm_entries = [http_get(server["port"], path) for _, path in BOARD_ENTRY]
    # Background-download check (AC2): after the board entry flow the
    # harness issues no further request and waits; any server-side
    # catch-up work would show up as RSS growth during the wait. The
    # browser probe's request list is the primary evidence (no
    # /api/tasks or /api/search at all); this is the server-side twin.
    rss_before_idle = rss_kb(server["pid"])
    time.sleep(3)
    rss_after_idle = rss_kb(server["pid"])
    _b = rss_before_idle.get("vmRssKb")
    _a = rss_after_idle.get("vmRssKb")
    background_check = {
        "method": "harness issues zero requests and sleeps 3s after the warm board entry; VmRSS sampled before/after via /proc/<pid>/status",
        "requestsIssuedDuringWait": 0,
        "waitSeconds": 3,
        "rssBeforeKb": _b,
        "rssAfterKb": _a,
        "rssGrowthPct": round((_a - _b) / _b * 100.0, 2) if _b and _a is not None else None,
    }
    p95 = {}
    rss_samples = [rss_kb(server["pid"])]
    for name, path in WARM_ENDPOINTS:
        for _ in range(2):
            warmup = http_get(server["port"], path)
            if warmup["status"] != 200:
                raise RuntimeError(f"warmup {path} failed: {warmup}")
        samples = []
        bytes_seen = 0
        for _ in range(iterations):
            outcome = http_get(server["port"], path)
            if outcome["status"] != 200:
                raise RuntimeError(f"{path} failed: {outcome}")
            samples.append(outcome["ms"])
            bytes_seen = outcome["bytes"]
        rss_samples.append(rss_kb(server["pid"]))
        p95[name] = {
            "path": path,
            "p50Ms": round(percentile(samples, 0.50), 3),
            "p95Ms": round(p95_ms(samples), 3),
            "maxMs": round(max(samples), 3),
            "minMs": round(min(samples), 3),
            "samples": iterations,
            "bytes": bytes_seen,
            "samplesMs": samples,
        }
    # AC5 cursor walks + AC4 metrics scrape, still on the warm server
    # whose index the p95 loops just exercised. Full walks at <=10,000
    # (550 / 50 pages); capped partial walks at larger scales are
    # declared via stopReason=pageCap in the walk record.
    todo_walk_cap = 100000 if scale <= 10000 else 200
    ac5 = {
        "cardsTodoWalk": cursor_walk(server["port"], "/api/board/cards?statusId=To%20Do&limit=20", todo_walk_cap),
        "historyArchivedWalk": cursor_walk(server["port"], "/api/history/tasks?scope=archived&limit=20", 100000),
    }
    print(
        f"[{scale}] ac5 todo walk pages={ac5['cardsTodoWalk']['pages']} items={ac5['cardsTodoWalk']['items']} "
        f"dups={ac5['cardsTodoWalk']['duplicates']} end={ac5['cardsTodoWalk']['reachedEnd']}; "
        f"archived walk pages={ac5['historyArchivedWalk']['pages']} items={ac5['historyArchivedWalk']['items']} "
        f"dups={ac5['historyArchivedWalk']['duplicates']} end={ac5['historyArchivedWalk']['reachedEnd']}",
        flush=True,
    )
    metrics_scrape = raw_get_text(server["port"], "/api/metrics")
    metrics_board_lines = [
        line for line in metrics_scrape["text"].splitlines()
        if line.startswith("hodei_boards_board") or line.startswith("hodei_boards_corpus") or line.startswith("hodei_boards_index") or line.startswith("hodei_boards_cache") or line.startswith("hodei_boards_rss")
    ]
    ac5["metricsScrape"] = {
        "path": metrics_scrape["path"],
        "status": metrics_scrape["status"],
        "ms": metrics_scrape["ms"],
        "bytes": metrics_scrape["bytes"],
        "boardLines": metrics_board_lines,
    }
    warm_rss = rss_kb(server["pid"])
    warm = {
        "serverStartReadyMs": warm_start_ms,
        "entries": warm_entries,
        "totalMs": round(sum(e["ms"] for e in warm_entries), 3),
        "totalBytes": sum(e["bytes"] for e in warm_entries),
        "backgroundCheck": background_check,
        "ac5": ac5,
        "p95": p95,
        "peakRssKb": warm_rss.get("vmHwmKb"),
        "rssAfterLoopsKb": warm_rss.get("vmRssKb"),
        "rssSamples": rss_samples,
        "memAvailableAfterGiB": mem_available_gib(),
    }
    print(
        f"[{scale}] warm ready {warm_start_ms} ms, p95 "
        + ", ".join(f"{name}={values['p95Ms']}ms" for name, values in p95.items()),
        flush=True,
    )

    browsers = {}
    if skip_browser:
        browsers = {"desktop": {"ok": False, "notRun": True, "reason": "--skip-browser"}, "mobile": {"ok": False, "notRun": True, "reason": "--skip-browser"}}
    else:
        for label, width, height in (("desktop", 1440, 900), ("mobile", 390, 844)):
            out = scale_dir / f"browser-{label}.json"
            browsers[label] = run_browser_probe(probe_script, playwright_module, server["port"], out, width, height)
            browsers[label]["viewport"] = {"width": width, "height": height}
            status = "ok" if browsers[label].get("ok") else f"FAILED: {browsers[label].get('error')}"
            print(f"[{scale}] browser {label}: {status}", flush=True)
    stop_server(server)

    # Full-corpus search reference, on its own server run so its cost
    # never pollutes the board budgets above. Bytes only: this is the
    # contrast for the board entry flow, not a measured endpoint.
    search_server = start_server(binary, corpus_root, cache_dir)
    try:
        outcome = http_get(search_server["port"], "/api/search?query=Synthetic", timeout=900.0)
        search_rss = rss_kb(search_server["pid"])
        search_reference = {
            "path": "/api/search?query=Synthetic",
            "status": outcome["status"],
            "ms": outcome["ms"],
            "bytes": outcome["bytes"],
            "peakRssKb": search_rss.get("vmHwmKb"),
            "note": "separate run after the warm board measurement; excluded from board budgets",
        }
    finally:
        stop_server(search_server)
    print(f"[{scale}] search reference: {search_reference['bytes']} bytes in {search_reference['ms']} ms", flush=True)

    trace = {"notRun": True, "reason": "--skip-trace"} if skip_trace else trace_phase(binary, corpus_root, scale_dir, corpus["files"])
    if not skip_trace:
        print(
            f"[{scale}] md opens cold={trace['cold'].get('mdOpens')} warm={trace['warm'].get('mdOpens')}",
            flush=True,
        )

    return {"scale": scale, "corpus": corpus, "cold": cold, "warm": warm, "browsers": browsers, "markdownOpens": trace, "searchReference": search_reference}


def evaluate(results: list[dict]) -> dict:
    checks = []

    def check(name: str, value, limit, unit: str, detail: str = "") -> None:
        ok = value is not None and value <= limit
        checks.append({"check": name, "value": value, "budget": limit, "unit": unit, "ok": ok, "detail": detail})

    # AC1 budgets apply at scales <=100,000. A 300,000 result, when
    # present, is judged only against the declared degradation bounds
    # (its checks are named as such); it never relaxes the 100k checks.
    max_warm_p95 = 0.0
    worst_p95 = None
    peak_by_class = {"std": 0, "deg300k": 0}
    max_heap = 0
    max_dom = 0
    max_transfer = 0
    max_api_entry = 0
    full_corpus_requests = 0
    browser_failures = []
    max_cold_ready_ms = 0.0
    max_cold_total_ms = 0.0
    deg_max_p95 = 0.0
    deg_worst_p95 = None
    deg_cold_total_ms = 0.0
    max_hot_opens = None
    for result in results:
        scale = result["scale"]
        max_api_entry = max(max_api_entry, result["cold"]["totalBytes"], result["warm"]["totalBytes"])
        if scale <= 100000:
            max_cold_ready_ms = max(max_cold_ready_ms, result["cold"]["serverStartReadyMs"])
            max_cold_total_ms = max(max_cold_total_ms, result["cold"]["totalMs"])
            for name, values in result["warm"]["p95"].items():
                if values["p95Ms"] > max_warm_p95:
                    max_warm_p95 = values["p95Ms"]
                    worst_p95 = f"{scale}/{name}"
            for key in ("cold", "warm"):
                peak = result[key].get("peakRssKb")
                if peak:
                    peak_by_class["std"] = max(peak_by_class["std"], peak)
            trace_warm = result.get("markdownOpens", {}).get("warm", {})
            if isinstance(trace_warm, dict) and trace_warm.get("requestMdOpens") is not None:
                max_hot_opens = trace_warm["requestMdOpens"] if max_hot_opens is None else max(max_hot_opens, trace_warm["requestMdOpens"])
        else:
            deg_cold_total_ms = max(deg_cold_total_ms, result["cold"]["totalMs"])
            for name, values in result["warm"]["p95"].items():
                if values["p95Ms"] > deg_max_p95:
                    deg_max_p95 = values["p95Ms"]
                    deg_worst_p95 = f"{scale}/{name}"
            for key in ("cold", "warm"):
                peak = result[key].get("peakRssKb")
                if peak:
                    peak_by_class["deg300k"] = max(peak_by_class["deg300k"], peak)
        for label, browser in result["browsers"].items():
            if not browser.get("ok"):
                if browser.get("notRun"):
                    continue
                browser_failures.append(f"{scale}/{label}: {browser.get('error')}")
                continue
            max_heap = max(max_heap, browser["jsHeap"]["usedBytes"])
            max_dom = max(max_dom, browser["dom"]["domNodes"])
            max_transfer = max(max_transfer, browser["transfer"].get("apiTransferBytes", browser["transfer"]["totalBytes"]))
            full_corpus_requests += len(browser.get("fullCorpusApiRequests", []))

    check("warm p95 (peor endpoint, escala<=100k)", round(max_warm_p95, 3), BUDGETS["warmP95Ms"], "ms", worst_p95 or "")
    check("arranque frio: ready (escala<=100k)", round(max_cold_ready_ms, 3), BUDGETS["coldReadyMs"], "ms")
    check("arranque frio: entrada completa summary+3 columnas (escala<=100k)", round(max_cold_total_ms, 3), BUDGETS["coldEntryTotalMs"], "ms")
    check("pico RSS servidor (escala<=100k)", round(peak_by_class["std"] / 1024.0, 1) if peak_by_class["std"] else None, BUDGETS["serverPeakRssMiB"], "MiB")
    if max_hot_opens is not None:
        check("aperturas Markdown por peticion caliente (strace, peor fase)", max_hot_opens, BUDGETS["warmHotMdOpens"], "opens")
    if any(r["scale"] > 100000 for r in results):
        check("DEGRADACION 300k: warm p95 (peor endpoint)", round(deg_max_p95, 3), BUDGETS["degradation300kWarmP95Ms"], "ms", deg_worst_p95 or "")
        check("DEGRADACION 300k: pico RSS servidor", round(peak_by_class["deg300k"] / 1024.0, 1) if peak_by_class["deg300k"] else None, BUDGETS["degradation300kServerPeakRssMiB"], "MiB")
        check("DEGRADACION 300k: entrada completa en frio", round(deg_cold_total_ms, 3), BUDGETS["degradation300kColdEntryTotalMs"], "ms")
    check("heap JS tras GC", round(max_heap / (1024 * 1024), 2) if max_heap else None, BUDGETS["browserJsHeapMiB"], "MiB")
    check("nodos DOM tablero", max_dom or None, BUDGETS["browserDomNodes"], "nodes")
    check("transferencia datos API en /board (navegador, sin shell estatico)", round(max_transfer / 1024.0, 1) if max_transfer else None, BUDGETS["browserBoardTransferKiB"], "KiB")
    check("respuesta API entrada tablero (summary+3 columnas)", round(max_api_entry / 1024.0, 1), BUDGETS["boardApiEntryBytes"] / 1024.0, "KiB")
    check("peticiones API corpus completo en /board (/api/tasks|/api/search)", full_corpus_requests, BUDGETS["fullCorpusApiRequests"], "requests")
    for result in results:
        idle = result["warm"].get("backgroundCheck", {}).get("rssGrowthPct")
        if idle is not None:
            check(f"crecimiento RSS en reposo tras la entrada ({result['scale']})", idle, BUDGETS["idleRssGrowthPct"], "%")

    # AC2 ratio check at the largest scale. Partial runs (e.g. --scales 10000
    # alone) compare against the largest included scale, not 100,000, and can
    # fail this 1% budget for that reason alone; the full verdict needs all scales.
    largest = max(results, key=lambda r: r["scale"])
    for label, browser in largest["browsers"].items():
        if browser.get("ok") and largest["corpus"]["markdownBytes"]:
            pct = browser["transfer"].get("apiTransferBytes", browser["transfer"]["totalBytes"]) / largest["corpus"]["markdownBytes"] * 100.0
            check(
                f"transferencia navegador vs corpus ({largest['scale']}/{label})",
                round(pct, 4),
                BUDGETS["boardBrowserTransferPctOfCorpusAtMaxScale"],
                "%",
            )

    return {
        "budgets": BUDGETS,
        "checks": checks,
        "allWithinBudget": all(c["ok"] for c in checks),
        "browserFailures": browser_failures,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="HDB-370 scale regression and cost harness")
    parser.add_argument("--binary", required=True, type=Path, help="release hodei-boards binary")
    parser.add_argument("--work-dir", default="/var/tmp/hdb370-bench", type=Path, help="outside the repo; corpus and cache live here")
    parser.add_argument("--out", required=True, type=Path, help="measurements JSON output path")
    parser.add_argument("--scales", nargs="+", type=int, default=SCALES)
    parser.add_argument("--iterations", type=int, default=50)
    parser.add_argument("--probe-script", type=Path, default=Path(__file__).resolve().parent / "hdb363_browser_probe.mjs")
    parser.add_argument("--playwright", default=None, help="playwright module directory")
    parser.add_argument("--skip-browser", action="store_true")
    parser.add_argument("--skip-trace", action="store_true")
    parser.add_argument("--reuse-corpus", action="store_true")
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        print(f"error: binary not found: {binary}", file=sys.stderr)
        return 2
    work_root = args.work_dir.resolve()
    work_root.mkdir(parents=True, exist_ok=True)
    playwright_module = args.playwright or find_playwright()
    started = dt.datetime.now(dt.timezone.utc).isoformat()
    results = []
    for scale in args.scales:
        results.append(
            run_scale(
                binary,
                work_root,
                scale,
                args.iterations,
                args.probe_script,
                playwright_module,
                args.skip_browser,
                args.skip_trace,
                args.reuse_corpus,
            )
        )

    evidence = {
        "task": "HDB-370",
        "schema": "hodei-boards/hdb370-scale-evidence@1",
        "startedUtc": started,
        "finishedUtc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "command": " ".join([sys.executable] + sys.argv),
        "binary": binary_version(binary),
        "environment": environment(),
        "playwrightModule": playwright_module,
        "assumptions": [
            "Corpus sintetico generado por posicion (determinista, sin semilla aleatoria: la posicion ES la semilla): 55% To Do, 27% In Progress, 7% Done activas con completed_at, 5% archivadas en archive/tasks con completed_at y archived_at, 6% legacy en completed/ sin ningun sello (fecha Unknown); ordinal = posicion en activas; titulos, etiquetas y responsables rotan por posicion; 1 de cada 10 tareas lleva un segundo criterio marcado para ejercitar conteos de checklist. Claims: no incluidos (sin coste desproporcionado declarado).",
            "No es el backlog real: el backlog real del home repo no se toca; el corpus vive fuera del repo en --work-dir.",
            "p50/p95/max = nearest-rank sobre 50 muestras calientes secuenciales tras 2 de calentamiento por endpoint; latencias medidas cliente-servidor por HTTP en loopback, un solo cliente.",
            "Chequeo de fondo (AC2, lado servidor): tras la entrada en caliente el harness no emite ninguna peticion y espera 3 s; el crecimiento de VmRSS en esa ventana es el presupuesto idleRssGrowthPct. La evidencia primaria sigue siendo la lista de peticiones del navegador (0 a /api/tasks y /api/search).",
            "Referencia de contraste: GET /api/search?query=Synthetic completo en una ejecucion separada tras la medicion del tablero; sus bytes/RSS no entran en los presupuestos del tablero.",
            "Modo hosted: el binario local no arranca con HODEI_BOARDS_HOSTED_MODE (fail-closed al inicio), asi que la desviacion hosted se cuantifica en proceso con el arnes de load-stats (tests/hdb370_load_stats.rs), no por HTTP. Segunda pagina del tablero medida en la pasada strace en caliente; la ultima pagina por cursor NO se recorre (cada pagina es O(N) en servidor: recorrerla seria O(N^2) por construccion).",
            "Arranque frio = servidor recien arrancado con cache de lectura vacia (primera peticion construye la cache); caliente = servidor re-arrancado con la cache poblada.",
            "Aperturas de Markdown medidas con strace (openat/open, -f, -y) en ejecuciones dedicadas: se resta la linea base de arranque (el watcher escanea una vez todos los .md antes de escuchar, con o sin cache) para aislar las aperturas por peticion.",
            "Bytes del navegador = transferSize de Resource Timing y de navegacion con cache deshabilitada en contexto nuevo; se separan los datos /api/* del shell estatico (bundle JS/CSS/favicon/HTML), que es constante y no es corpus. DOM y heap via CDP (HeapProfiler.collectGarbage + Runtime.getHeapUsage, Memory.getDOMCounters).",
            "Viewport escritorio 1440x900 y movil 390x844; Chromium headless de Playwright.",
            "HDB-370: los presupuestos AC1 (p95 caliente <=250 ms en todos los endpoints del tablero, RSS pico <=512 MiB, arranque frio <=5 s, aperturas Markdown en caliente = 0) se fijaron en BUDGETS antes de medir y no se mueven. A 300.000 la degradacion acotada declarada es p95 <=1.500 ms, RSS <=2.048 MiB y entrada en frio <=20.000 ms; por encima del tope de corpus del producto la respuesta es un error tipado de presupuesto (AC3), no un escaneo sin limite.",
            "HDB-370 AC5: ademas de los endpoints de entrada se miden ventanas solapadas (scope all/completed/archived), una ventana de calendario from/until, filtros de texto q/assignee y unknownDate=1; el recorrido por cursor sigue nextCursor pagina a pagina contando ids duplicados (completo a <=10.000; en 100.000 el walk de To Do se topa a 200 paginas declaradas y el de archivadas recorre el universo entero). El scrape de /api/metrics tras los bucles p95 deja las lineas del tablero en warm.ac5.metricsScrape para contraste con el arnes (AC4).",
        ],
        "budgets": BUDGETS,
        "results": results,
    }
    evidence["verdict"] = evaluate(results)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(evidence, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(evidence["verdict"], indent=2, ensure_ascii=False))
    print(f"evidence written to {args.out}")
    return 0 if evidence["verdict"]["allWithinBudget"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
