#!/usr/bin/env python3
"""Incremental-invalidation case for HDB-21 (AC4).

Copies the 1k corpus, warms each binary once (the continuation's hot
cache is defined as live from the second invocation onward), then proves
for the base and candidate binaries: after a one-file mutation, (a)
viewing a different task still returns its previous content, (b) viewing
the mutated task returns the new title (exact freshness), and (c) the
number of task Markdown files opened during a hot view stays small (the
candidate serves the view from its rebuildable cache and re-parses only
the changed file plus the viewed one, instead of the whole corpus the
base binary opens on every invocation). Open counts come from
`strace -e trace=openat -f`.
"""

import argparse
import json
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import time


def traced_view(binary: str, corpus: pathlib.Path, task_id: str) -> dict:
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.pop("HDB21_TIMING", None)
    trace_path = corpus / ".strace-out.txt"
    start = time.perf_counter_ns()
    proc = subprocess.run(
        ["strace", "-f", "-e", "trace=openat", "-o", str(trace_path),
         binary, "task", "view", task_id, "--plain"],
        cwd=corpus, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        timeout=300,
    )
    elapsed_ms = (time.perf_counter_ns() - start) / 1e6
    trace = trace_path.read_text(encoding="utf-8", errors="replace")
    trace_path.unlink(missing_ok=True)
    opened = re.findall(r'openat\([^,]+, "([^"]+\.md)"', trace)
    task_md = sorted({p for p in opened if "/backlog/tasks/" in p})
    return {
        "exit": proc.returncode,
        "elapsed_ms_incl_strace": round(elapsed_ms, 3),
        "stdout": proc.stdout.decode("utf-8", "replace"),
        "task_md_opens": len(opened),
        "task_md_distinct_files": len(task_md),
    }


def find_task_file(corpus: pathlib.Path, task_number: int) -> pathlib.Path:
    matches = sorted((corpus / "backlog" / "tasks").glob(f"task-{task_number} - *.md"))
    assert len(matches) == 1, matches
    return matches[0]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--corpus-1k", required=True, type=pathlib.Path)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    report = {"corpus_1k": str(args.corpus_1k), "binaries": {}, "verdicts": {}}
    for label, binary in (("base", args.base), ("optimized", args.candidate)):
        with tempfile.TemporaryDirectory(prefix="hdb21-inc-") as tmp:
            corpus = pathlib.Path(tmp) / "corpus"
            shutil.copytree(args.corpus_1k, corpus)
            warm_env = dict(os.environ)
            warm_env.pop("BACKLOG_CWD", None)
            warm_env.pop("HDB21_TIMING", None)
            subprocess.run(
                [binary, "task", "view", "TASK-501", "--plain"],
                cwd=corpus, env=warm_env,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300,
            )
            before_other = traced_view(binary, corpus, "TASK-501")
            before_self = traced_view(binary, corpus, "TASK-500")
            target = find_task_file(corpus, 500)
            original = target.read_text(encoding="utf-8")
            mutated = original.replace(
                "\ntitle: ", "\ntitle: MUTATED ", 1,
            )
            assert mutated != original
            target.write_text(mutated, encoding="utf-8")
            after_other = traced_view(binary, corpus, "TASK-501")
            after_self = traced_view(binary, corpus, "TASK-500")
            checks = {
                "other_task_unchanged": (
                    before_other["stdout"].replace(str(corpus), "<C>")
                    == after_other["stdout"].replace(str(corpus), "<C>")
                ),
                "mutated_task_fresh": "MUTATED" in after_self["stdout"],
                "hot_opens_small": (
                    after_other["task_md_opens"] <= 8
                    and after_self["task_md_opens"] <= 8
                ),
            }
            report["binaries"][label] = {
                "before_other_opens": before_other["task_md_opens"],
                "after_other_opens": after_other["task_md_opens"],
                "before_self_opens": before_self["task_md_opens"],
                "after_self_opens": after_self["task_md_opens"],
                "distinct_task_files": before_other["task_md_distinct_files"],
                "elapsed_ms_before_other": before_other["elapsed_ms_incl_strace"],
                "elapsed_ms_after_other": after_other["elapsed_ms_incl_strace"],
                "checks": checks,
            }
            report["verdicts"][label] = all(checks.values())
            print(label, checks, flush=True)
    # The base binary is the no-cache comparison point (it opens the whole
    # corpus per invocation by design); the continuation verdict is the
    # candidate's.
    report["verdict"] = report["verdicts"]["optimized"]
    pathlib.Path(args.out).write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"wrote {args.out} verdict={report['verdict']}")
    return 0 if report["verdict"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
