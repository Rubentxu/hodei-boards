#!/usr/bin/env python3
"""Build the R9-01 synthetic seed in throwaway Rust projects (HDB-308).

Reads the Studio kit seed model (``referencia/pantallas/semilla.json``:
three projects, sixteen tasks, docs, decisions and milestones) and
imports it into fresh temporary projects *only through admitted Rust
CLI operations* (``init``, ``task create/edit/archive``, ``doc
create/update``, ``decision create/edit``, ``milestone add``). The kit
JSON is never copied as a store, and no seed file is written outside
the caller's temporary work root.

Two admitted-operation facts shape the import, both recorded in the
returned ID map instead of being hidden:

- Task numbers: the allocator assigns ``max(occupied)+1`` and archived
  tasks keep their IDs reserved, so placeholder tasks are created and
  archived until the counter reaches each seed number. The first real
  HOD task therefore lands exactly on ``HOD-101`` (the panel key of
  R9-01). Subtasks follow the Rust dotted scheme (``HOD-104.1``), not
  the flat Studio numbering (``HOD-116``); the map bridges both keys.
- Status/priority vocabularies cannot be set through ``config set``
  (the CLI itself instructs editing ``backlog/config.yml`` directly),
  so the builder rewrites the ``statuses``/``priorities`` lines of the
  throwaway config to the Studio vocabulary (Pendiente/En curso/
  Terminada, Alta/Media/Baja) right after ``init``.

Cross-project seed dependencies (HOD-101 -> ND-101, HOD-102 ->
PK-101) have no single-project store to land in: they are recorded in
the map as cross-project links, while same-project dependencies
(HOD-116 -> HOD-101) are created as real CLI dependencies. Optional
seed facets with no R9-01 contract (proposals, dossier evidence) are
recorded as ``NOT_IMPORTED`` notes, never silently dropped.

Shared immutable cache by fingerprint (HDB-355): building the seed
costs hundreds of admitted CLI operations (the placeholder fills up
to HOD-101 per project), so ``ensure_seed_cache`` publishes the
pristine ``build_seed`` output once under a fingerprint of the tested
binary bytes, the kit seed file bytes and ``SEED_BUILDER_VERSION``.
Changing the binary or the seed file changes the fingerprint and
therefore misses the cache; a hit re-verifies the published tree
fingerprint before reuse. Consumers never write into the cached
master: ``copy_seed_cache`` makes a full independent copy (no shared
files), so two copies never share writes and harness alignments
always land on the per-run copy. The cache root is
``$HDB355_SEED_CACHE_DIR`` or ``target/hdb355-seed-cache``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

STATUSES_ES = ["Pendiente", "En curso", "Terminada"]
PRIORITIES_ES = ["Alta", "Media", "Baja"]

# Bump when the import logic below changes what a built seed contains;
# the version is part of the cache fingerprint, so a logic change can
# never reuse a template built by the previous logic.
SEED_BUILDER_VERSION = "hdb308-seed-1"
SEED_CACHE_ENV = "HDB355_SEED_CACHE_DIR"
SEED_CACHE_DIRNAME = "hdb355-seed-cache"
REPO_ROOT = Path(__file__).resolve().parents[2]


def _sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def seed_cache_dir(cache_dir: Path | None = None) -> Path:
    """Cache root: explicit argument, else env, else target/ (gitignored)."""
    if cache_dir is not None:
        return Path(cache_dir)
    override = os.environ.get(SEED_CACHE_ENV, "").strip()
    if override:
        return Path(override)
    return REPO_ROOT / "target" / SEED_CACHE_DIRNAME


def seed_fingerprint(
    binary: Path,
    kit_root: Path,
    builder_version: str = SEED_BUILDER_VERSION,
) -> dict[str, str]:
    """Fingerprint binding a cached seed to binary + seed-file bytes.

    The digest is canonical JSON over the binary SHA-256, the kit
    ``semilla.json`` SHA-256 and the builder version: changing the
    tested binary or the seed model invalidates the cache by
    construction (a different fingerprint addresses a different
    entry), and a builder-logic change does the same via its version.
    """
    binary_sha = _sha256_file(Path(binary))
    seed_path = Path(kit_root) / "referencia" / "pantallas" / "semilla.json"
    seed_sha = _sha256_file(seed_path)
    payload = {
        "binary_sha256": binary_sha,
        "seed_sha256": seed_sha,
        "builder_version": builder_version,
    }
    digest = hashlib.sha256(
        json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    return {"fingerprint": digest, **payload}


def tree_fingerprint(root: Path) -> str:
    """SHA-256 over the sorted (file hash, relative path) pairs of a tree."""
    root = Path(root)
    lines: list[str] = []
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        lines.append(f"{_sha256_file(path)}  {rel}\n")
    return hashlib.sha256("".join(lines).encode("utf-8")).hexdigest()


def _cache_entry_valid(entry: Path, info: dict[str, str]) -> dict[str, Any] | None:
    """Return the stored id-map iff the entry matches info and its tree.

    Any drift -- manifest fields, tree fingerprint or a missing file --
    makes the entry a miss (the caller rebuilds), never a silent reuse
    of a mutated template.
    """
    manifest_path = entry / "manifest.json"
    master = entry / "master"
    id_map_path = entry / "id-map.json"
    if not (manifest_path.is_file() and master.is_dir() and id_map_path.is_file()):
        return None
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        id_map = json.loads(id_map_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    for field in ("fingerprint", "binary_sha256", "seed_sha256", "builder_version"):
        if manifest.get(field) != info[field]:
            return None
    if tree_fingerprint(master) != manifest.get("tree_fingerprint"):
        return None
    return id_map


def ensure_seed_cache(
    binary: Path,
    kit_root: Path,
    cache_dir: Path | None = None,
    builder: Any = None,
) -> dict[str, Any]:
    """Return the shared pristine seed for this binary+seed fingerprint.

    On a miss the seed is built once into a staging directory, sealed
    with a manifest (tree fingerprint last) and published by rename, so
    an interrupted build never leaves a half entry. The returned
    ``master`` is read-only by contract: consumers must copy it with
    :func:`copy_seed_cache` and mutate only their copy. ``builder`` is
    injectable for tests; production passes ``build_seed``.
    """
    info = seed_fingerprint(Path(binary), Path(kit_root))
    base = seed_cache_dir(cache_dir)
    base.mkdir(parents=True, exist_ok=True)
    entry = base / info["fingerprint"]
    hit_map = _cache_entry_valid(entry, info)
    if hit_map is not None:
        return {"master": entry / "master", "id_map": hit_map,
                "fingerprint_info": info, "cache_hit": True, "entry": entry}
    build = builder if builder is not None else build_seed
    staging = base / f".tmp-{info['fingerprint']}-{os.getpid()}"
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True)
    try:
        master_tmp = staging / "master"
        master_tmp.mkdir()
        id_map = build(Path(binary), Path(kit_root), master_tmp)
        (staging / "id-map.json").write_text(
            json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        manifest = {**info, "tree_fingerprint": tree_fingerprint(master_tmp),
                    "file_count": sum(1 for p in master_tmp.rglob("*") if p.is_file())}
        (staging / "manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        raced_map = _cache_entry_valid(entry, info)
        if raced_map is not None:
            return {"master": entry / "master", "id_map": raced_map,
                    "fingerprint_info": info, "cache_hit": True, "entry": entry}
        if entry.exists():
            shutil.rmtree(entry)
        os.rename(staging, entry)
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    return {"master": entry / "master", "id_map": id_map,
            "fingerprint_info": info, "cache_hit": False, "entry": entry}


def copy_seed_cache(master: Path, dest: Path) -> Path:
    """Full independent copy of a cached master into a per-run dest.

    ``shutil.copytree`` copies bytes (no hardlinks), so writes in one
    copy can never appear in the cached master or in another copy.
    """
    dest = Path(dest)
    if dest.exists() and any(dest.iterdir()):
        raise FileExistsError(f"copy dest must not exist or be empty: {dest}")
    if dest.exists():
        dest.rmdir()
    shutil.copytree(Path(master), dest)
    return dest


def run_cli(binary: Path, cwd: Path, args: list[str]) -> tuple[int, str]:
    proc = subprocess.run(
        [str(binary), *args],
        cwd=str(cwd),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
        timeout=120,
    )
    return proc.returncode, proc.stdout


def seed_key(prefix: str, num: int) -> str:
    return f"{prefix}-{num}"


def init_project(binary: Path, root: Path, name: str, prefix: str) -> None:
    code, out = run_cli(
        binary,
        root,
        ["init", "--defaults", "--no-git", "--task-prefix", prefix, name],
    )
    if code != 0:
        raise RuntimeError(f"init failed for {prefix}: {out.strip()[:400]}")
    root.mkdir(parents=True, exist_ok=True)
    config = root / "backlog" / "config.yml"
    text = config.read_text(encoding="utf-8")
    text = re.sub(r'^statuses:.*$', 'statuses: ["Pendiente", "En curso", "Terminada"]', text, count=1, flags=re.M)
    text = re.sub(r'^default_status:.*$', 'default_status: "Pendiente"', text, count=1, flags=re.M)
    if re.search(r"^priorities:", text, flags=re.M):
        text = re.sub(r"^priorities:.*$", 'priorities: ["Alta", "Media", "Baja"]', text, count=1, flags=re.M)
    else:
        text = text.replace(
            'statuses: ["Pendiente", "En curso", "Terminada"]',
            'statuses: ["Pendiente", "En curso", "Terminada"]\npriorities: ["Alta", "Media", "Baja"]',
            1,
        )
    config.write_text(text, encoding="utf-8")


def created_id(output: str) -> str | None:
    match = re.search(r"Created task (\S+)", output)
    if match:
        return match.group(1)
    match = re.search(r"Created document (\S+)", output)
    if match:
        return match.group(1)
    match = re.search(r"Created decision (\S+)", output)
    if match:
        return match.group(1)
    return None


def fill_placeholders(binary: Path, cwd: Path, prefix: str, counter: int, upto: int, notes: list[str]) -> int:
    """Create+archive placeholders until the top-level counter reaches upto."""
    while counter < upto:
        code, out = run_cli(binary, cwd, ["task", "create", f"R9-01 placeholder {counter + 1}"])
        tid = created_id(out) if code == 0 else None
        if tid is None:
            notes.append(f"placeholder create failed at {counter + 1}: {out.strip()[:200]}")
            break
        code2, out2 = run_cli(binary, cwd, ["task", "archive", tid])
        if code2 != 0:
            notes.append(f"placeholder archive failed for {tid}: {out2.strip()[:200]}")
            break
        counter += 1
    return counter


def create_milestones(binary: Path, cwd: Path, seed_ms: list[dict], notes: list[str]) -> dict[int, str]:
    titles: dict[int, str] = {}
    for ms in seed_ms:
        args = ["milestone", "add", ms["title"]]
        if ms.get("due"):
            args += ["--due-date", ms["due"]]
        code, out = run_cli(binary, cwd, args)
        if code != 0:
            notes.append(f"milestone '{ms['title']}' failed: {out.strip()[:200]}")
        titles[ms["id"]] = ms["title"]
    return titles


def create_docs_and_decisions(
    binary: Path, cwd: Path, seed_docs: list[dict], notes: list[str]
) -> tuple[dict[int, str], dict[int, str]]:
    doc_ids: dict[int, str] = {}
    decision_ids: dict[int, str] = {}
    for doc in seed_docs:
        if doc.get("kind") == "adr":
            code, out = run_cli(binary, cwd, ["decision", "create", doc["title"]])
            did = created_id(out) if code == 0 else None
            if did is None:
                notes.append(f"decision create '{doc['title']}' failed: {out.strip()[:200]}")
                continue
            decision_ids[doc["id"]] = did
            status_map = {"Aceptada": "accepted", "Propuesta": "proposed", "Rechazada": "rejected"}
            status = status_map.get(str(doc.get("status") or ""))
            if status:
                code2, out2 = run_cli(binary, cwd, ["decision", "edit", did, "--status", status])
                if code2 != 0:
                    notes.append(f"decision {did} status '{doc.get('status')}' not applied: {out2.strip()[:200]}")
            notes.append(f"decision seed doc {doc['id']} body sections not imported (R9-14 scope)")
        else:
            code, out = run_cli(binary, cwd, ["doc", "create", doc["title"]])
            did = created_id(out) if code == 0 else None
            if did is None:
                notes.append(f"doc create '{doc['title']}' failed: {out.strip()[:200]}")
                continue
            doc_ids[doc["id"]] = did
            body = (doc.get("body") or "").strip()
            if body:
                code2, out2 = run_cli(binary, cwd, ["doc", "update", did, "--content", body])
                if code2 != 0:
                    notes.append(f"doc {did} body not applied: {out2.strip()[:200]}")
    return doc_ids, decision_ids


def create_task(
    binary: Path,
    cwd: Path,
    task: dict[str, Any],
    prefix: str,
    milestone_titles: dict[int, str],
    allocated_by_seed_id: dict[int, str],
    seed_task_by_id: dict[int, dict[str, Any]],
    project_prefix_by_id: dict[int, str],
    doc_ids: dict[int, str],
    decision_ids: dict[int, str],
    notes: list[str],
) -> tuple[str | None, dict[str, Any]]:
    """Create one seed task via CLI ops; returns (allocated_id, record)."""
    record: dict[str, Any] = {
        "seed_id": task["id"],
        "seed_key": seed_key(prefix, task["num"]),
        "seed_num": task["num"],
        "project_prefix": prefix,
        "title": task["title"],
        "archived_seed": bool(task.get("archived")),
        "draft_seed": bool(task.get("draft")),
        "import_notes": [],
    }
    args = ["task", "create", task["title"]]
    if task.get("desc"):
        args += ["-d", task["desc"]]
    if task.get("a"):
        args += ["-a", task["a"]]
    if task.get("draft"):
        args += ["-s", "Draft"]
    else:
        args += ["-s", STATUSES_ES[int(task["s"])]]
    record["status_seed_index"] = int(task["s"])
    record["status_rust"] = "Draft" if task.get("draft") else STATUSES_ES[int(task["s"])]
    for label in task.get("labels") or []:
        args += ["-l", label]
    if task.get("priority"):
        args += ["--priority", task["priority"]]
    if task.get("due"):
        args += ["--due-date", task["due"]]
    milestone = int(task.get("milestone") or 0)
    if milestone and milestone in milestone_titles:
        args += ["-m", milestone_titles[milestone]]
    if task.get("plan"):
        args += ["--plan", task["plan"]]
    if task.get("notes"):
        args += ["--notes", task["notes"]]
    if task.get("summary"):
        args += ["--final-summary", task["summary"]]
    for ref in task.get("references") or []:
        args += ["--ref", ref]
    for mf in task.get("modifiedFiles") or []:
        args += ["--modified-file", mf]
    for criterion in task.get("ac") or []:
        args += ["--ac", criterion["text"]]
    args += ["--no-dod-defaults"]
    for item in task.get("dod") or []:
        args += ["--dod", item["text"]]
    parent_seed = int(task.get("parent") or 0)
    parent_allocated = allocated_by_seed_id.get(parent_seed) if parent_seed else None
    record["parent_seed_id"] = parent_seed or None
    record["parent_allocated"] = parent_allocated
    if parent_seed and parent_allocated:
        args += ["-p", parent_allocated]
    elif parent_seed:
        record["import_notes"].append(f"parent seed {parent_seed} not allocated yet; subtask link skipped")
    deps_seed = [int(d) for d in (task.get("dep") or [])]
    record["deps_seed_ids"] = deps_seed
    same_project_deps: list[str] = []
    cross_project_deps: list[str] = []
    for dep_id in deps_seed:
        dep_task = seed_task_by_id.get(dep_id)
        dep_prefix = project_prefix_by_id.get(dep_id, prefix)
        dep_key = seed_key(dep_prefix, dep_task["num"]) if dep_task else f"seed-{dep_id}"
        allocated = allocated_by_seed_id.get(dep_id)
        if dep_prefix == prefix and allocated:
            same_project_deps.append(allocated)
        else:
            cross_project_deps.append(dep_key)
    record["deps_rust"] = same_project_deps
    record["cross_project_deps"] = cross_project_deps
    for dep in same_project_deps:
        args += ["--depends-on", dep]
    code, out = run_cli(binary, cwd, args)
    allocated = created_id(out) if code == 0 else None
    if allocated is None:
        record["import_notes"].append(f"task create failed: {out.strip()[:300]}")
        notes.append(f"{record['seed_key']} create failed: {out.strip()[:200]}")
        return None, record
    record["allocated_id"] = allocated
    allocated_by_seed_id[int(task["id"])] = allocated
    edit_cmd = ["draft", "edit", allocated] if task.get("draft") else ["task", "edit", allocated]
    #Checked AC/DoD states through task/draft edit.
    check_ac = [str(i + 1) for i, c in enumerate(task.get("ac") or []) if c.get("done")]
    check_dod = [str(i + 1) for i, c in enumerate(task.get("dod") or []) if c.get("done")]
    if check_ac or check_dod:
        edit_args = [*edit_cmd]
        for idx in check_ac:
            edit_args += ["--check-ac", idx]
        for idx in check_dod:
            edit_args += ["--check-dod", idx]
        code_e, out_e = run_cli(binary, cwd, edit_args)
        if code_e != 0:
            record["import_notes"].append(f"check-state edit failed: {out_e.strip()[:200]}")
    #Documentation links (docs and the ADR decision) as real links.
    linked: list[str] = []
    for doc_seed_id in task.get("docs") or []:
        target = doc_ids.get(int(doc_seed_id)) or decision_ids.get(int(doc_seed_id))
        if not target:
            record["import_notes"].append(f"doc seed {doc_seed_id} has no allocated id in this project")
            continue
        code_e, out_e = run_cli(binary, cwd, [*edit_cmd, "--add-doc", target])
        if code_e == 0:
            linked.append(target)
        else:
            record["import_notes"].append(f"add-doc {target} failed: {out_e.strip()[:200]}")
    record["docs_rust"] = linked
    #Comments, questions and claims: best-effort facets, noted when absent.
    for comment in task.get("comments") or []:
        edit_args = [*edit_cmd, "--comment", comment["text"]]
        if comment.get("actor"):
            edit_args += ["--comment-author", comment["actor"]]
        code_e, out_e = run_cli(binary, cwd, edit_args)
        if code_e != 0:
            record["import_notes"].append(f"comment not imported: {out_e.strip()[:160]}")
    for question in task.get("questions") or []:
        code_e, out_e = run_cli(binary, cwd, ["task", "ask", allocated, question["text"]])
        if code_e != 0:
            record["import_notes"].append(f"question not imported: {out_e.strip()[:160]}")
    claim = task.get("claim")
    if claim and claim.get("actor"):
        code_e, out_e = run_cli(binary, cwd, ["task", "claim", allocated, "--actor", claim["actor"]])
        if code_e != 0:
            record["import_notes"].append(f"claim not imported: {out_e.strip()[:160]}")
    if task.get("evidence"):
        record["import_notes"].append("dossier evidence not imported (R9-11 scope)")
    if task.get("archived") and allocated:
        code_a, out_a = run_cli(binary, cwd, ["task", "archive", allocated])
        if code_a != 0:
            record["import_notes"].append(f"archive failed: {out_a.strip()[:200]}")
    return allocated, record


def build_seed(binary: Path, kit_root: Path, work_root: Path) -> dict[str, Any]:
    """Import the kit seed into throwaway projects under ``work_root``.

    Returns the ID map bridging seed keys (``HOD-101``) to allocated
    Rust ids, per-project registries and the board counts. Raises
    ``RuntimeError`` only when a project cannot be initialised at all;
    per-task failures are recorded in the map for the harness verdict.
    """
    seed_path = kit_root / "referencia" / "pantallas" / "semilla.json"
    seed = json.loads(seed_path.read_text(encoding="utf-8"))
    projects_seed = {int(p["id"]): p for p in seed["projects"]}
    seed_task_by_id = {int(t["id"]): t for t in seed["tasks"]}
    project_prefix_by_id = {
        int(t["id"]): projects_seed[int(t["p"])]["prefix"] for t in seed["tasks"]
    }
    notes: list[str] = []
    id_map: dict[str, Any] = {
        "seed_file": "referencia/pantallas/semilla.json",
        "projects": {},
        "tasks": [],
        "global_notes": notes,
    }
    allocated_by_seed_id: dict[int, str] = {}
    for project_id, project in sorted(projects_seed.items()):
        prefix = project["prefix"]
        root = work_root / f"project-{prefix.lower()}"
        root.mkdir(parents=True, exist_ok=True)
        init_project(binary, root, project["name"], prefix)
        project_ms = [m for m in seed.get("milestones") or [] if int(m["p"]) == project_id]
        project_docs = [d for d in seed.get("docs") or [] if int(d["p"]) == project_id]
        milestone_titles = create_milestones(binary, root, project_ms, notes)
        doc_ids, decision_ids = create_docs_and_decisions(binary, root, project_docs, notes)
        id_map["projects"][seed_key(prefix, 0).split("-")[0]] = {
            "seed_project_id": project_id,
            "name": project["name"],
            "prefix": prefix,
            "dir": root.name,
            "milestones": {str(k): v for k, v in milestone_titles.items()},
            "docs": {str(k): v for k, v in doc_ids.items()},
            "decisions": {str(k): v for k, v in decision_ids.items()},
        }
        counter = 0
        project_tasks = sorted(
            (t for t in seed["tasks"] if int(t["p"]) == project_id),
            key=lambda t: int(t["id"]),
        )
        for task in project_tasks:
            is_subtask = bool(int(task.get("parent") or 0))
            if not task.get("draft") and not is_subtask:
                counter = fill_placeholders(
                    binary, root, prefix, counter, int(task["num"]) - 1, notes
                )
            _allocated, record = create_task(
                binary,
                root,
                task,
                prefix,
                milestone_titles,
                allocated_by_seed_id,
                seed_task_by_id,
                project_prefix_by_id,
                doc_ids,
                decision_ids,
                notes,
            )
            record["project_dir"] = root.name
            id_map["tasks"].append(record)
            if not task.get("draft") and not is_subtask and record.get("allocated_id"):
                counter = int(task["num"])
    for proposal in seed.get("proposals") or []:
        notes.append(
            f"proposal seed {proposal.get('id')} for task seed {proposal.get('task')} "
            "not imported (R9-20 scope)"
        )
    for link in seed.get("links") or []:
        notes.append(f"seed task link {link} recorded as relation only, not imported (R9-09 scope)")
    board_tasks = [
        t for t in id_map["tasks"]
        if t["project_prefix"] == "HOD" and not t["archived_seed"] and not t["draft_seed"]
        and t.get("allocated_id")
    ]
    counts = {status: 0 for status in STATUSES_ES}
    for task in board_tasks:
        counts[task["status_rust"]] += 1
    id_map["board_counts_hod"] = counts
    id_map["board_total_hod"] = len(board_tasks)
    return id_map


def self_test() -> int:
    """Offline HDB-355 cache negatives with a fake builder (no kit/binary).

    Proves fingerprint invalidation (binary or seed bytes change ->
    different fingerprint), cold-miss/hot-hit reuse, copy isolation
    (writes in one copy never reach the master or another copy) and
    tamper repair (a mutated cached master rebuilds instead of being
    silently reused).
    """
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB308-SEED SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}")
        if not ok:
            failures.append(name)

    with tempfile.TemporaryDirectory() as td:
        base = Path(td)
        kit = base / "kit"
        seed_path = kit / "referencia" / "pantallas" / "semilla.json"
        seed_path.parent.mkdir(parents=True)
        seed_path.write_text('{"projects": []}\n', encoding="utf-8")
        binary = base / "hodei-boards-fake"
        binary.write_bytes(b"binary-v1")
        calls: list[int] = []

        def fake_builder(_binary: Path, _kit: Path, work_root: Path) -> dict[str, Any]:
            calls.append(1)
            task = work_root / "project-hod" / "backlog" / "tasks" / "HOD-101.md"
            task.parent.mkdir(parents=True, exist_ok=True)
            task.write_text("seed content\n", encoding="utf-8")
            return {"projects": {"HOD": {"dir": "project-hod"}}, "tasks": []}

        cache = base / "cache"
        fp1 = seed_fingerprint(binary, kit)
        expect("fingerprint-stable", fp1 == seed_fingerprint(binary, kit))
        binary_v2 = base / "hodei-boards-fake2"
        binary_v2.write_bytes(b"binary-v2")
        expect("binary-change-invalidates",
               seed_fingerprint(binary_v2, kit)["fingerprint"] != fp1["fingerprint"])
        seed_path.write_text('{"projects": [], "extra": 1}\n', encoding="utf-8")
        expect("seed-change-invalidates",
               seed_fingerprint(binary, kit)["fingerprint"] != fp1["fingerprint"])
        seed_path.write_text('{"projects": []}\n', encoding="utf-8")

        cold = ensure_seed_cache(binary, kit, cache, builder=fake_builder)
        expect("cold-miss-builds-once", not cold["cache_hit"] and len(calls) == 1)
        hot = ensure_seed_cache(binary, kit, cache, builder=fake_builder)
        expect("hot-hit-reuses", hot["cache_hit"] and len(calls) == 1
               and hot["master"] == cold["master"])
        master_fp = tree_fingerprint(cold["master"])
        copy_a = copy_seed_cache(cold["master"], base / "copy-a")
        copy_b = copy_seed_cache(cold["master"], base / "copy-b")
        (copy_a / "project-hod" / "backlog" / "tasks" / "HOD-101.md").write_text(
            "mutated in copy A\n", encoding="utf-8")
        expect("copies-do-not-share-writes",
               tree_fingerprint(cold["master"]) == master_fp
               and (copy_b / "project-hod" / "backlog" / "tasks" / "HOD-101.md")
               .read_text(encoding="utf-8") == "seed content\n")
        (cold["master"] / "project-hod" / "backlog" / "tasks" / "HOD-101.md").write_text(
            "tampered master\n", encoding="utf-8")
        repaired = ensure_seed_cache(binary, kit, cache, builder=fake_builder)
        expect("tampered-master-rebuilds",
               not repaired["cache_hit"] and len(calls) == 2
               and tree_fingerprint(repaired["master"]) == master_fp)
        other = ensure_seed_cache(binary_v2, kit, cache, builder=fake_builder)
        expect("new-binary-new-entry",
               not other["cache_hit"] and other["entry"] != cold["entry"]
               and len(calls) == 3)
    print(f"HDB308-SEED SELFTEST failures={failures}")
    return 1 if failures else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build the R9-01 synthetic seed (HDB-308).")
    parser.add_argument("--binary", required=False, type=Path, default=None)
    parser.add_argument("--kit", required=False, type=Path, default=None, help="Extracted Studio R9 kit root")
    parser.add_argument("--out", required=False, type=Path, default=None, help="Empty work directory for the seed")
    parser.add_argument("--self-test", action="store_true",
                        help="Offline HDB-355 seed-cache negatives (fake builder)")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.binary is None or args.kit is None or args.out is None:
        parser.error("--binary, --kit and --out are required unless --self-test")
    if args.out.exists() and any(args.out.iterdir()):
        parser.error("--out must be empty or not exist")
    args.out.mkdir(parents=True, exist_ok=True)
    id_map = build_seed(args.binary.resolve(), args.kit.resolve(), args.out)
    target = args.out / "id-map.json"
    target.write_text(json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"seed built under {args.out}; HOD board counts: {id_map['board_counts_hod']}")
    print(f"ID map written to {target}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
