#!/usr/bin/env python3
"""Idle-cost bench for the daemon Markdown watch (HDB-105).

Measures, for one daemon binary, the at-rest cost of watching
`--projects` directories with `--entries` files each over a
`--window` second idle window (no edits during the window):

- CPU percent and tick delta from /proc/<pid>/stat (utime+stime),
- context-switch and read/write syscall deltas from /proc,
- status latency p50/p95/max over a Unix-socket probe connection,
- with --trace, total syscall counts from an strace -c summary
  (the daemon runs under strace and is stopped gracefully, so
  strace prints its summary on exit; run the no-trace mode for
  undistorted CPU numbers).

Example (before/after comparison, same scenario):

  python3 scripts/watch_idle_bench.py --binary /path/to/before \
      --projects 4 --entries 10000 --window 12
  python3 scripts/watch_idle_bench.py --binary /path/to/after \
      --projects 4 --entries 10000 --window 12
  python3 scripts/watch_idle_bench.py --binary /path/to/after \
      --projects 4 --entries 10000 --window 12 --trace

Output is KEY=VALUE lines on stdout; diagnostics go to stderr.
The temporary trees, socket and state database are removed on
exit unless --keep is passed.
"""

import argparse
import json
import os
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time


def log(message):
    print(message, file=sys.stderr, flush=True)


def read_proc(pid):
    stat = open(f"/proc/{pid}/stat").read().split()
    # comm may contain spaces/parens in theory; ours does not.
    utime, stime = int(stat[13]), int(stat[14])
    status = open(f"/proc/{pid}/status").read()
    ctxt = 0
    for line in status.splitlines():
        if line.startswith(("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")):
            ctxt += int(line.split()[1])
    io = {}
    for line in open(f"/proc/{pid}/io"):
        key, _, value = line.partition(":")
        io[key] = int(value.strip())
    return utime + stime, ctxt, io.get("syscr", 0), io.get("syscw", 0)


def call_once(sock_path, request, timeout=10.0):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(timeout)
        sock.connect(sock_path)
        stream = sock.makefile("rwb")
        started = time.perf_counter()
        stream.write((json.dumps(request) + "\n").encode())
        stream.flush()
        line = stream.readline()
        elapsed = time.perf_counter() - started
    return json.loads(line), elapsed


def wait_ready(sock_path, deadline_s=30.0):
    deadline = time.time() + deadline_s
    while time.time() < deadline:
        try:
            response, _ = call_once(sock_path, {"op": "ping"}, timeout=2.0)
            if response.get("ok"):
                return True
        except Exception:
            pass
        time.sleep(0.1)
    return False


def status_probe(sock_path, rounds, spread=False):
    """Status latencies; with spread, one call every 100 ms so the
    samples land across watch walks instead of in one burst between
    them."""
    latencies_ms = []
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(10.0)
        sock.connect(sock_path)
        stream = sock.makefile("rwb")
        for _ in range(rounds):
            if spread:
                time.sleep(0.1)
            started = time.perf_counter()
            stream.write(b'{"op": "status"}\n')
            stream.flush()
            line = stream.readline()
            latencies_ms.append((time.perf_counter() - started) * 1000.0)
            if not line:
                break
    latencies_ms.sort()
    return latencies_ms


def percentile(sorted_values, pct):
    if not sorted_values:
        return 0.0
    rank = min(len(sorted_values) - 1, int(len(sorted_values) * pct))
    return sorted_values[rank]


def parse_trace_summary(path):
    """Sum a `strace -f -c -o` file. With -f there is one summary
    block per thread and the columns drop the errors field when it
    is zero (5 fields) or keep it (6 fields); call counts are
    accumulated across blocks."""
    totals = {}
    try:
        lines = open(path).read().splitlines()
    except OSError:
        return totals
    for line in lines:
        parts = line.split()
        if len(parts) not in (5, 6):
            continue
        name = parts[-1]
        calls_field = parts[-2] if len(parts) == 5 else parts[-3]
        try:
            calls = int(calls_field)
        except ValueError:
            continue
        if name == "total":
            totals["syscalls_total"] = totals.get("syscalls_total", 0) + calls
        elif name in ("getdents64", "newfstatat", "statx", "openat", "read"):
            totals[name] = totals.get(name, 0) + calls
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="hodei-boards binary to bench")
    parser.add_argument("--projects", type=int, default=1)
    parser.add_argument("--entries", type=int, default=10000)
    parser.add_argument("--window", type=float, default=12.0, help="idle window seconds")
    parser.add_argument("--warmup", type=float, default=3.0, help="settle seconds before sampling")
    parser.add_argument("--probe-rounds", type=int, default=100)
    parser.add_argument("--trace", action="store_true", help="run under strace -c for syscall totals")
    parser.add_argument("--keep", action="store_true", help="keep the temporary workdir")
    args = parser.parse_args()

    binary = os.path.abspath(args.binary)
    hz = os.sysconf("SC_CLK_TCK")
    work = tempfile.mkdtemp(prefix="hdb105-bench-")
    log(f"workdir: {work}")
    proc = None
    try:
        watch_dirs = []
        for project in range(args.projects):
            project_dir = os.path.join(work, f"proj{project}")
            os.makedirs(project_dir)
            body = b"# Title\nbody text\n"
            for index in range(args.entries):
                with open(os.path.join(project_dir, f"f{index:05d}.md"), "wb") as handle:
                    handle.write(body)
            watch_dirs.append(project_dir)
        sock_path = os.path.join(work, "daemon.sock")
        state_path = os.path.join(work, "state.db")
        runtime_dir = os.path.join(work, "runtime")
        os.makedirs(runtime_dir)

        command = [binary, "daemon", "run", "--socket", sock_path,
                   "--state", state_path, "--runtime-dir", runtime_dir,
                   "--debounce-ms", "50"]
        for watch_dir in watch_dirs:
            command += ["--watch", watch_dir]
        trace_path = os.path.join(work, "strace.txt")
        if args.trace:
            command = ["strace", "-f", "-c", "-o", trace_path] + command
        log("starting: " + " ".join(command))
        proc = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        daemon_pid = proc.pid
        if args.trace:
            # strace forks the daemon; find the child via status probe pid field.
            pass
        if not wait_ready(sock_path):
            raise RuntimeError("daemon did not answer ping")
        response, _ = call_once(sock_path, {"op": "ping"})
        if args.trace:
            daemon_pid = int(response["pid"])
        log(f"daemon pid={daemon_pid} (wrapper pid={proc.pid})")
        time.sleep(args.warmup)

        ticks0, ctxt0, syscr0, syscw0 = read_proc(daemon_pid)
        started = time.time()
        rounds = min(args.probe_rounds, max(1, int(args.window / 0.1)))
        if args.trace:
            # Under strace each status round-trip is slowed by orders
            # of magnitude; keep the wall window comparable.
            rounds = min(rounds, 10)
        latencies = status_probe(sock_path, rounds, spread=True)
        remaining = args.window - (time.time() - started)
        if remaining > 0:
            time.sleep(remaining)
        elapsed = time.time() - started
        ticks1, ctxt1, syscr1, syscw1 = read_proc(daemon_pid)

        cpu_pct = ((ticks1 - ticks0) / hz) / elapsed * 100.0 if elapsed > 0 else 0.0
        results = {
            "binary": binary,
            "projects": args.projects,
            "entries_per_project": args.entries,
            "window_s": round(elapsed, 3),
            "trace": "1" if args.trace else "0",
            "cpu_ticks_delta": ticks1 - ticks0,
            "cpu_pct": round(cpu_pct, 3),
            "ctxt_switches_delta": ctxt1 - ctxt0,
            "syscr_delta": syscr1 - syscr0,
            "syscw_delta": syscw1 - syscw0,
            "status_n": len(latencies),
            "status_p50_ms": round(percentile(latencies, 0.50), 3),
            "status_p95_ms": round(percentile(latencies, 0.95), 3),
            "status_max_ms": round(max(latencies), 3) if latencies else 0.0,
            "status_mean_ms": round(statistics.fmean(latencies), 3) if latencies else 0.0,
        }

        # Graceful stop so strace (if any) writes its summary.
        try:
            call_once(sock_path, {"op": "shutdown"}, timeout=5.0)
        except Exception:
            pass
        try:
            proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)
        proc = None
        if args.trace:
            results.update(parse_trace_summary(trace_path))

        for key, value in results.items():
            print(f"{key}={value}")
        return 0
    finally:
        if proc is not None:
            proc.kill()
            try:
                proc.wait(timeout=10)
            except Exception:
                pass
        if args.keep:
            log(f"kept workdir: {work}")
        else:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
