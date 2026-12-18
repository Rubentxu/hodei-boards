#!/usr/bin/env python3
"""Semantic differential comparison for HDB-21 (PERF-01), criterion AC2.

Runs the same read commands with a reference binary (pinned oracle or base
candidate) and a candidate binary over two byte-identical corpus copies and
compares exit codes, stderr, and stdout field by field. JSON documents are
compared as parsed values (floats with 1e-9 absolute tolerance); plain text
is compared exactly after normalizing the corpus root path. Ranking is
checked explicitly through the order of ids in list/search results.

Example:

    python3 compare_semantics.py --reference <oracle-bin> \
        --candidate <candidate-bin> --reference-corpus <copy-a> \
        --candidate-corpus <copy-b> --out semantics.json
"""

import argparse
import json
import os
import subprocess
import sys

COMMANDS = {
    "view_plain": ["task", "view", "TASK-5000", "--plain"],
    "view_json": ["task", "view", "TASK-5000", "--json"],
    "view_dep_plain": ["task", "view", "TASK-77", "--plain"],
    "view_dep_json": ["task", "view", "TASK-77", "--json"],
    "view_missing": ["task", "view", "TASK-999999", "--plain"],
    "list_json": ["task", "list", "--json"],
    "list_plain": ["task", "list", "--plain"],
    "list_count": ["task", "list", "--count", "--plain"],
    "list_status_json": ["task", "list", "--json", "--status", "To Do"],
    "search_json_portal": ["search", "portal", "--json"],
    "search_plain_portal": ["search", "portal", "--plain"],
    "search_json_auth": ["search", "authentication", "--json"],
    "search_filtered": ["search", "portal", "--json", "--status", "To Do"],
    "search_no_match": ["search", "zzqqxnomatch", "--json"],
}

MAX_DIFFS = 50


def normalize(text: str, corpus: str) -> str:
    return text.replace(os.path.abspath(corpus), "<CORPUS>")


def run(binary: str, corpus: str, argv: list[str]) -> dict:
    # Capture through files, not PIPE: the pinned Bun oracle truncates
    # plain search output at exactly 64 KiB when stdout is a pipe (observed
    # 3/3), while file redirection yields the complete byte stream. The
    # candidate is unaffected either way; file capture compares both fairly.
    import tempfile
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.pop("HDB21_TIMING", None)
    env["NO_COLOR"] = "1"
    env["TZ"] = "UTC"
    with tempfile.TemporaryFile() as out_file, tempfile.TemporaryFile() as err_file:
        proc = subprocess.run(
            [binary, *argv], cwd=corpus, env=env,
            stdout=out_file, stderr=err_file, timeout=900,
        )
        out_file.seek(0)
        err_file.seek(0)
        stdout = out_file.read().decode("utf-8", "replace")
        stderr = err_file.read().decode("utf-8", "replace")
    return {
        "exit": proc.returncode,
        "stdout": normalize(stdout, corpus),
        "stderr": normalize(stderr, corpus),
    }


def deep_diff(ref, cand, path, diffs):
    if len(diffs) >= MAX_DIFFS:
        return
    if isinstance(ref, dict) and isinstance(cand, dict):
        for key in sorted(set(ref) | set(cand)):
            if key not in ref:
                diffs.append({"path": f"{path}.{key}", "reference": "<absent>", "candidate": cand[key]})
            elif key not in cand:
                diffs.append({"path": f"{path}.{key}", "reference": ref[key], "candidate": "<absent>"})
            else:
                deep_diff(ref[key], cand[key], f"{path}.{key}", diffs)
    elif isinstance(ref, list) and isinstance(cand, list):
        if len(ref) != len(cand):
            diffs.append({"path": path, "reference": f"len={len(ref)}", "candidate": f"len={len(cand)}"})
        for index, (left, right) in enumerate(zip(ref, cand)):
            deep_diff(left, right, f"{path}[{index}]", diffs)
            if len(diffs) >= MAX_DIFFS:
                return
    elif isinstance(ref, float) or isinstance(cand, float):
        if not (isinstance(ref, (int, float)) and isinstance(cand, (int, float))):
            diffs.append({"path": path, "reference": ref, "candidate": cand})
        elif abs(float(ref) - float(cand)) > 1e-9:
            diffs.append({"path": path, "reference": ref, "candidate": cand})
    elif ref != cand:
        diffs.append({"path": path, "reference": ref, "candidate": cand})


def result_ids(document) -> list | None:
    if not isinstance(document, dict):
        return None
    for key in ("tasks", "results"):
        items = document.get(key)
        if isinstance(items, list):
            ids = []
            for item in items:
                if isinstance(item, dict) and "id" in item:
                    ids.append(item["id"])
                elif isinstance(item, dict) and isinstance(item.get("data"), dict):
                    ids.append(item["data"].get("id", "<no-id>"))
                else:
                    ids.append("<no-id>")
            return ids
    return None


def compare_one(name, argv, reference, candidate, ref_corpus, cand_corpus):
    ref = run(reference, ref_corpus, argv)
    cand = run(candidate, cand_corpus, argv)
    entry = {
        "argv": argv,
        "reference_exit": ref["exit"],
        "candidate_exit": cand["exit"],
        "reference_stdout_bytes": len(ref["stdout"].encode()),
        "candidate_stdout_bytes": len(cand["stdout"].encode()),
    }
    diffs = []
    if ref["exit"] != cand["exit"]:
        diffs.append({"path": "$exit", "reference": ref["exit"], "candidate": cand["exit"]})
    parsed_ref = parsed_cand = None
    try:
        parsed_ref = json.loads(ref["stdout"])
        parsed_cand = json.loads(cand["stdout"])
    except (ValueError, TypeError):
        parsed_ref = parsed_cand = None
    if parsed_ref is not None and parsed_cand is not None:
        deep_diff(parsed_ref, parsed_cand, "$", diffs)
        ref_ids = result_ids(parsed_ref)
        cand_ids = result_ids(parsed_cand)
        entry["ids_equal"] = ref_ids == cand_ids
        entry["result_count"] = len(ref_ids) if ref_ids is not None else None
        if ref_ids != cand_ids:
            diffs.append({"path": "$ids", "reference": "order differs", "candidate": "order differs"})
        entry["mode"] = "json-deep"
    else:
        entry["mode"] = "text-exact"
        if ref["stdout"] != cand["stdout"]:
            ref_lines = ref["stdout"].splitlines()
            cand_lines = cand["stdout"].splitlines()
            first = next(
                (i for i, pair in enumerate(zip(ref_lines, cand_lines)) if pair[0] != pair[1]),
                min(len(ref_lines), len(cand_lines)),
            )
            diffs.append({
                "path": "$stdout",
                "reference": f"line {first}: {ref_lines[first][:200] if first < len(ref_lines) else '<none>'}",
                "candidate": f"line {first}: {cand_lines[first][:200] if first < len(cand_lines) else '<none>'}",
                "reference_lines": len(ref_lines),
                "candidate_lines": len(cand_lines),
            })
    entry["stderr_equal"] = ref["stderr"] == cand["stderr"]
    if ref["stderr"] != cand["stderr"]:
        entry["reference_stderr"] = ref["stderr"][:500]
        entry["candidate_stderr"] = cand["stderr"][:500]
    entry["diff_count"] = len(diffs)
    entry["diffs"] = diffs[:MAX_DIFFS]
    entry["verdict"] = "PASS" if not diffs else "DIFF"
    return entry


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--reference-corpus", required=True)
    parser.add_argument("--candidate-corpus", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--commands", default=",".join(COMMANDS))
    args = parser.parse_args()
    names = [part.strip() for part in args.commands.split(",") if part.strip()]
    report = {
        "reference": os.path.abspath(args.reference),
        "candidate": os.path.abspath(args.candidate),
        "reference_corpus": os.path.abspath(args.reference_corpus),
        "candidate_corpus": os.path.abspath(args.candidate_corpus),
        "float_tolerance": 1e-9,
        "commands": {},
    }
    failed = 0
    for name in names:
        entry = compare_one(
            name, COMMANDS[name], args.reference, args.candidate,
            args.reference_corpus, args.candidate_corpus,
        )
        report["commands"][name] = entry
        if entry["verdict"] != "PASS":
            failed += 1
        print(f"{name}: {entry['verdict']} diffs={entry['diff_count']} "
              f"bytes={entry['reference_stdout_bytes']}/{entry['candidate_stdout_bytes']} "
              f"exit={entry['reference_exit']}/{entry['candidate_exit']}", flush=True)
    report["verdict"] = "PASS" if failed == 0 else "DIFF"
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2, sort_keys=False)
        handle.write("\n")
    print(f"wrote {args.out} verdict={report['verdict']}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
