#!/usr/bin/env python3
"""Deterministic sanitized corpus generator for HDB-21 (PERF-01).

Generates 1k/10k/100k task corpora with a fixed seed. Task i of a smaller
corpus is byte-identical to task i of a larger one: generation depends only
on the index and on a seeded RNG consumed in index order, never on the
requested size. No personal data: names, titles and paths are synthetic.

The corpus itself is never committed. Commit this generator plus the
manifest with sizes and SHA-256 digests, and regenerate the corpus outside
the tree (for example under lab/perf/) before measuring:

    python3 generate_corpus.py --out-root <dir> --sizes 1000,10000,100000 \
        --manifest-out corpus-manifest.json
"""

import argparse
import datetime
import hashlib
import json
import pathlib
import random
import shutil
import sys

SEED = 20261217

CONFIG_YML = """project_name: "Perf Corpus"
default_status: "To Do"
statuses: ["To Do", "In Progress", "Done"]
labels: ["backend", "ui", "auth", "data", "ops"]
priorities: ["High", "Medium", "Low"]
types: ["bug", "feature", "chore"]
date_format: "yyyy-mm-dd"
task_prefix: "task"
auto_commit: false
filesystem_only: true
max_column_width: 80
auto_open_browser: true
default_port: 6420
remote_operations: false
bypass_git_hooks: false
check_active_branches: false
active_branch_days: 30
"""

TOPICS = [
    "Authentication Service", "Payment Portal", "Search Index",
    "User Profile", "Data Export", "Notification Service",
    "Report Builder", "Cache Layer", "API Gateway", "Audit Log",
]
ACTIONS = ["implementation", "refactor", "hardening", "migration", "audit"]
WORDS = [
    "index", "query", "cache", "token", "session", "portal", "export",
    "report", "gateway", "audit", "profile", "search", "payment",
    "notification", "migration", "validation", "throughput", "latency",
    "indexing", "ranking", "filter", "cursor", "batch", "stream",
]
ASSIGNEES = ["ana", "bruno", "carmen", "david", "elena", "fabio"]
LABEL_POOL = ["backend", "ui", "auth", "data", "ops"]
PRIORITIES = ["high", "medium", "low"]
TYPES = ["feature", "bug", "chore"]
MODULES = ["auth", "search", "portal", "data", "notify", "report", "cache", "api"]


def sentence(rng: random.Random) -> str:
    words = [rng.choice(WORDS) for _ in range(rng.randint(6, 11))]
    text = " ".join(words)
    return text[0].upper() + text[1:] + "."


def task_markdown(index: int, rng: random.Random) -> tuple[str, str]:
    topic = TOPICS[index % len(TOPICS)]
    action = ACTIONS[(index // len(TOPICS)) % len(ACTIONS)]
    title = f"{topic} {action} {index}"
    bucket = index % 10
    status = "To Do" if bucket < 5 else "In Progress" if bucket < 8 else "Done"
    assignee = [] if index % 4 == 0 else [ASSIGNEES[index % len(ASSIGNEES)]]
    labels = LABEL_POOL[index % len(LABEL_POOL): index % len(LABEL_POOL) + 2]
    dependencies: list[str] = []
    if index > 1 and index % 7 == 0:
        dependencies.append(f"TASK-{index - 1}")
    if index > 2 and index % 11 == 0:
        dependencies.append(f"TASK-{index - 2}")
    modified = (
        []
        if index % 3 == 0
        else [f"src/{MODULES[index % len(MODULES)]}/{index % 97}.rs"]
    )
    created = datetime.date(2026, 1, 1) + datetime.timedelta(days=index % 300)

    head = [
        "---",
        f"id: TASK-{index}",
        f"title: {title}",
        f"status: {status}",
        "assignee:",
    ]
    if assignee:
        head.append(f"  - {assignee[0]}")
    else:
        head[-1] = "assignee: []"
    head += [
        f"created_date: '{created.isoformat()}T00:00:00Z'",
        "labels:",
    ]
    head += [f"  - {label}" for label in labels]
    if dependencies:
        head.append("dependencies:")
        head += [f"  - {dep}" for dep in dependencies]
    else:
        head.append("dependencies: []")
    head += [
        f"priority: {PRIORITIES[index % len(PRIORITIES)]}",
        f"type: {TYPES[index % len(TYPES)]}",
    ]
    if modified:
        head.append("modified_files:")
        head += [f"  - {path}" for path in modified]
    head.append("---")
    head.append("")

    body = ["## Description", "", sentence(rng), ""]
    body += ["## Acceptance Criteria", ""]
    for item in range(2 + index % 3):
        mark = "x" if (index + item) % 3 == 0 else " "
        body.append(f"- [{mark}] {sentence(rng)}")
    body.append("")
    if index % 3 == 0:
        body += ["## Implementation Plan", "", sentence(rng), ""]
    if index % 4 == 0:
        body += ["## Implementation Notes", "", sentence(rng), ""]
    if index % 5 == 0:
        body += ["## Comments", "", sentence(rng), ""]
    return title, "\n".join(head) + "\n" + "\n".join(body) + "\n"


def generate_corpus(out_dir: pathlib.Path, size: int) -> dict:
    if out_dir.exists():
        shutil.rmtree(out_dir)
    tasks_dir = out_dir / "backlog" / "tasks"
    for sub in [
        "backlog/archive/drafts", "backlog/archive/milestones",
        "backlog/archive/tasks", "backlog/decisions", "backlog/docs",
        "backlog/drafts", "backlog/milestones", "backlog/tasks",
    ]:
        (out_dir / sub).mkdir(parents=True, exist_ok=True)
    (out_dir / "backlog" / "config.yml").write_text(CONFIG_YML, encoding="utf-8")
    rng = random.Random(SEED)
    total_bytes = 0
    for index in range(1, size + 1):
        title, content = task_markdown(index, rng)
        data = content.encode("utf-8")
        (tasks_dir / f"task-{index} - {title}.md").write_bytes(data)
        total_bytes += len(data)
    digest_lines = []
    for path in sorted(tasks_dir.glob("*.md")):
        file_digest = hashlib.sha256(path.read_bytes()).hexdigest()
        rel = f"backlog/tasks/{path.name}"
        digest_lines.append(f"{file_digest}  {rel}\n")
    corpus_digest = hashlib.sha256("".join(digest_lines).encode("utf-8")).hexdigest()
    return {
        "tasks": size,
        "task_bytes": total_bytes,
        "config_sha256": hashlib.sha256(CONFIG_YML.encode("utf-8")).hexdigest(),
        "corpus_sha256": corpus_digest,
        "digest_command": "sha256 over sorted '<file-sha256>  backlog/tasks/<name>' lines",
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-root", required=True, type=pathlib.Path)
    parser.add_argument("--sizes", default="1000,10000,100000")
    parser.add_argument("--manifest-out", type=pathlib.Path)
    args = parser.parse_args()
    sizes = [int(part) for part in args.sizes.split(",") if part.strip()]
    manifest = {
        "generator": "compat/evidence/hdb-21/generate_corpus.py",
        "seed": SEED,
        "sizes": {},
    }
    for size in sizes:
        out_dir = args.out_root / f"corpus-{size}"
        info = generate_corpus(out_dir, size)
        manifest["sizes"][str(size)] = info
        print(f"corpus-{size}: {info['tasks']} tasks, {info['corpus_sha256']}")
    text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
    if args.manifest_out:
        args.manifest_out.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
