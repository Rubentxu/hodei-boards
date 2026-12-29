#!/usr/bin/env python3
"""R9-01 reproducible harness and receipt (HDB-308).

Exit-code contract (no false successes):

- ``0`` — harness integrity holds: the 138 kit references verify
  against ``matrices/Visual.csv`` and ``SHA256SUMS``, the seed import
  and the CLI-after-restart comparison pass, both fixed-environment
  capture runs agree, and every negative (GUI-only label change,
  forged receipt, substituted reference) is detected. The *product*
  verdict lives in the receipt (``verdict``); the current Rust GUI is
  expected to diverge from Studio, so ``verdict`` is honestly ``FAIL``
  while the harness itself is sound. ``--strict-product`` additionally
  exits ``1`` when the product verdict is not ``PASS``.
- ``1`` — harness integrity failure: altered reference, seed/CLI
  mismatch, nondeterminism between the two runs, an undetected
  negative, or an isolation breach.
- ``2`` — BLOCKED: binary, kit, browser or Python imaging stack
  unavailable. BLOCKED never reads as PASS.

The Studio references stay outside the deliverable bundle: they are
read by hash from the external kit (``--kit``) and only their hashes
and the 138-case manifest are committed under
``compat/evidence/hdb-308/``. No reference PNG is packaged into the
binary or this repository.

Modes: full run (default), ``--verify <receipt.json>`` (recompute the
receipt self-hash and manifest binding) and ``--self-test`` (offline
negatives without building anything; wired into ``pipeline.kts``).
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb308_seed import STATUSES_ES, build_seed  # noqa: E402

VIEWPORTS = [(1440, 900), (1280, 720), (390, 844)]
FIXED_TIME_UTC = "2026-12-29T12:00:00Z"
GUI_LABEL_MARKER = "GuiOnly308"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def canonical_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def receipt_digest(receipt: dict[str, Any]) -> str:
    body = {k: v for k, v in receipt.items() if k != "receipt_sha256"}
    return sha256_bytes(canonical_json(body).encode("utf-8"))


def verify_receipt_object(receipt: dict[str, Any]) -> tuple[bool, str]:
    stored = receipt.get("receipt_sha256")
    if not isinstance(stored, str) or not stored:
        return False, "receipt_sha256 missing"
    recomputed = receipt_digest(receipt)
    if recomputed != stored:
        return False, f"receipt_sha256 mismatch: stored={stored[:16]} recomputed={recomputed[:16]}"
    return True, "receipt_sha256 ok"


def load_visual(kit_root: Path) -> tuple[list[dict[str, str]], list[dict[str, Any]]]:
    """Return Visual.csv rows and the 138-entry reference manifest."""
    visual_path = kit_root / "matrices" / "Visual.csv"
    with visual_path.open(encoding="utf-8-sig", newline="") as handle:
        rows = list(csv.DictReader(handle))
    by_reference: dict[str, dict[str, Any]] = {}
    for row in rows:
        reference = row["Referencia"]
        entry = by_reference.setdefault(
            reference,
            {
                "reference": reference,
                "sha256_expected": row["SHA256"].strip().lower(),
                "row_count": 0,
                "cases": [],
                "sizes": [],
            },
        )
        if entry["sha256_expected"] != row["SHA256"].strip().lower():
            raise ValueError(f"inconsistent SHA256 for {reference} in Visual.csv")
        entry["row_count"] += 1
        entry["cases"].append(row["Caso"])
        entry["sizes"].append(f"{row['Ancho']}x{row['Alto']}")
    manifest = [by_reference[key] for key in sorted(by_reference)]
    return rows, manifest


def parse_sha256sums(kit_root: Path) -> dict[str, str]:
    sums_path = kit_root / "SHA256SUMS"
    parsed: dict[str, str] = {}
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        digest, _, relative = line.partition("  ")
        if not relative:
            digest, _, relative = line.partition(" ")
        parsed[relative.strip()] = digest.strip().lower()
    return parsed


def verify_references(
    kit_root: Path, manifest: list[dict[str, Any]]
) -> dict[str, Any]:
    """Check every manifest reference against disk, Visual.csv and SHA256SUMS."""
    sums = parse_sha256sums(kit_root)
    altered: list[str] = []
    missing: list[str] = []
    checked = 0
    total_bytes = 0
    for entry in manifest:
        reference = entry["reference"]
        path = kit_root / reference
        if not path.is_file():
            missing.append(reference)
            continue
        digest = sha256_file(path)
        total_bytes += path.stat().st_size
        checked += 1
        if digest != entry["sha256_expected"]:
            altered.append(f"{reference}: file sha {digest[:16]} != Visual.csv")
        elif sums.get(reference) != digest:
            altered.append(f"{reference}: file sha not bound in SHA256SUMS")
    return {
        "checked": checked,
        "missing": missing,
        "altered": altered,
        "total_bytes": total_bytes,
        "sha256sums_entries": len(sums),
        "sha256sums_sha256": sha256_file(kit_root / "SHA256SUMS"),
    }


def compare_pngs(reference: Path, candidate: Path, threshold_rgb: int, max_pct: float) -> dict[str, Any]:
    """Full-frame diagnostic from the kit comparator (comparar.py semantics)."""
    from PIL import Image
    import numpy as np

    with Image.open(reference) as ref_img, Image.open(candidate) as cand_img:
        ref_size = ref_img.size
        cand_size = cand_img.size
    if ref_size != cand_size:
        return {"verdict": "TAMANO_INCORRECTO", "pct_over_threshold": None,
                "reference_size": list(ref_size), "candidate_size": list(cand_size)}
    diff = np.abs(
        np.asarray(Image.open(reference).convert("RGB"), dtype=np.int16)
        - np.asarray(Image.open(candidate).convert("RGB"), dtype=np.int16)
    )
    ratio = float((diff.max(axis=2) > threshold_rgb).mean() * 100)
    return {
        "verdict": "REQUIERE_REVISION" if ratio <= max_pct else "DIFERENCIA",
        "pct_over_threshold": round(ratio, 4),
        "reference_size": list(ref_size),
        "candidate_size": list(cand_size),
    }


def label_divergence(expected: list[str], actual: list[str]) -> dict[str, Any]:
    """Negative (a) comparator: a GUI-only label change must be caught here."""
    expected_set = list(expected)
    actual_set = list(actual)
    extra = [label for label in actual_set if label not in expected_set]
    missing = [label for label in expected_set if label not in actual_set]
    return {
        "detected": bool(extra or missing),
        "extra_in_cli": extra,
        "missing_in_cli": missing,
        "expected": expected_set,
        "actual": actual_set,
    }


def forge_receipt(receipt: dict[str, Any]) -> dict[str, Any]:
    """Negative (b): tamper a copy exactly like a forged receipt would look."""
    forged = json.loads(json.dumps(receipt))
    forged.setdefault("kit", {})["sha256sums_sha256"] = "0" * 64
    forged["verdict"] = "PASS"
    return forged


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


class Server:
    def __init__(self, binary: Path, project_dir: Path, log_path: Path):
        self.port = free_port()
        self.address = f"http://127.0.0.1:{self.port}"
        self.log_path = log_path
        self.process = subprocess.Popen(
            [str(binary), "browser", "--port", str(self.port), "--host", "127.0.0.1"],
            cwd=str(project_dir),
            stdout=log_path.open("wb"),
            stderr=subprocess.STDOUT,
        )

    def ready(self, timeout: float = 30.0) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(self.address + "/api/status", timeout=1) as response:
                    if response.status == 200:
                        return True
            except Exception:
                time.sleep(0.1)
        return False

    def stop(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=10)


def git_text(args: list[str]) -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), *args],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    return proc.stdout.strip() if proc.returncode == 0 else ""


def tree_fingerprint(root: Path) -> dict[str, str] | None:
    if not root.exists():
        return None
    fingerprint: dict[str, str] = {}
    for path in sorted(root.rglob("*")):
        if path.is_file() and ".git" not in path.parts:
            fingerprint[str(path.relative_to(root))] = sha256_file(path)
    return fingerprint


def board_counts_from_text(text: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    for status in STATUSES_ES:
        match = re.search(rf"{re.escape(status)}[^\S\n]*\n?\s*(\d+)", text)
        counts[status] = int(match.group(1)) if match else -1
    return counts


def capture_run(
    binary: Path, project_dir: Path, kit_root: Path, visual_rows: list[dict[str, str]],
    out_dir: Path, log_path: Path, detail_task_id: str = "HOD-101",
) -> dict[str, Any]:
    """Capture the six R9-01 candidate frames in the fixed environment."""
    from playwright.sync_api import sync_playwright

    out_dir.mkdir(parents=True, exist_ok=True)
    r9_01_rows = [r for r in visual_rows if r["Caso"] == "R9-01"]
    server = Server(binary, project_dir, log_path)
    cases: list[dict[str, Any]] = []
    dom_meta: dict[str, Any] = {}
    chromium_version = None
    try:
        if not server.ready():
            raise RuntimeError("candidate server did not become ready")
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu"])
            chromium_version = browser.version
            for width, height in VIEWPORTS:
                page = browser.new_page(
                    viewport={"width": width, "height": height},
                    locale="es-ES", timezone_id="Europe/Madrid", color_scheme="light",
                )
                try:
                    page.clock.set_fixed_time(FIXED_TIME_UTC)
                except Exception:
                    pass
                board_name = f"board-{width}.png"
                page.goto(server.address + "/board")
                page.get_by_text("Validar el destino de cada propuesta", exact=True).first.wait_for(timeout=15000)
                page.evaluate("document.fonts.ready")
                page.wait_for_timeout(400)
                body_text = page.locator("body").inner_text()
                dom_meta[f"board-{width}"] = {
                    "status_counts": board_counts_from_text(body_text),
                    "has_hod_101": "HOD-101" in body_text,
                    "has_ilargia": "Ilargia" in body_text,
                    "scroll_width": page.evaluate("document.documentElement.scrollWidth"),
                }
                page.screenshot(path=str(out_dir / board_name), animations="disabled")
                page.goto(server.address + f"/board?task={detail_task_id}")
                page.locator('input[aria-label="Labels"]').wait_for(timeout=15000)
                page.evaluate("document.fonts.ready")
                page.wait_for_timeout(400)
                page.screenshot(path=str(out_dir / f"detalle-{width}.png"), animations="disabled")
                page.close()
            browser.close()
    finally:
        server.stop()
    for row in r9_01_rows:
        reference = kit_root / row["Referencia"]
        candidate = out_dir / reference.name
        case: dict[str, Any] = {
            "state": row["Estado"], "width": int(row["Ancho"]), "height": int(row["Alto"]),
            "reference": row["Referencia"], "reference_sha256": row["SHA256"].strip().lower(),
            "candidate": f"captures/{out_dir.name}/{reference.name}",
        }
        if candidate.is_file():
            case["candidate_sha256"] = sha256_file(candidate)
            case.update(compare_pngs(reference, candidate, int(row["Umbral RGB"]), float(row["Máximo %"])))
        else:
            case["verdict"] = "NOT_RUN"
            case["pct_over_threshold"] = None
        cases.append(case)
    return {"cases": cases, "dom": dom_meta, "chromium_version": chromium_version}


def gui_add_label(binary: Path, project_dir: Path, allocated_id: str, log_path: Path) -> dict[str, Any]:
    """Change one label through the visible GUI control only (negative a)."""
    from playwright.sync_api import sync_playwright

    server = Server(binary, project_dir, log_path)
    result: dict[str, Any] = {"attempted": False, "marker_seen_in_gui": False}
    try:
        if not server.ready():
            result["error"] = "server not ready"
            return result
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu"])
            page = browser.new_page(
                viewport={"width": 1440, "height": 900},
                locale="es-ES", timezone_id="Europe/Madrid", color_scheme="light",
            )
            page.clock.set_fixed_time(FIXED_TIME_UTC)
            page.goto(f"{server.address}/board?task={allocated_id}")
            labels = page.locator('input[aria-label="Labels"]')
            labels.wait_for(timeout=15000)
            labels.click()
            page.keyboard.type(GUI_LABEL_MARKER)
            page.keyboard.press("Enter")
            page.wait_for_timeout(1500)
            result["attempted"] = True
            result["marker_seen_in_gui"] = GUI_LABEL_MARKER in page.locator("body").inner_text()
            browser.close()
    finally:
        server.stop()
    return result


def cli_task_view(binary: Path, project_dir: Path, allocated_id: str) -> dict[str, Any]:
    proc = subprocess.run(
        [str(binary), "task", "view", allocated_id, "--json"],
        cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, check=False, timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"task view {allocated_id} failed: {(proc.stdout + proc.stderr)[:300]}")
    payload = json.loads(proc.stdout[proc.stdout.index("{"):])
    return payload["task"]


def compare_cli_to_seed(
    seed_tasks: list[dict[str, Any]], binary: Path, work_root: Path, seed_data: dict[str, Any]
) -> dict[str, Any]:
    """Restart proof: fresh CLI processes re-read every mapped task."""
    checks: list[dict[str, Any]] = []
    mismatches: list[str] = []
    seed_by_id = {int(t["id"]): t for t in seed_data["tasks"]}
    for record in seed_tasks:
        allocated = record.get("allocated_id")
        if not allocated:
            checks.append({"seed_key": record["seed_key"], "status": "NOT_IMPORTED"})
            mismatches.append(f"{record['seed_key']}: not allocated during seed import")
            continue
        seed_task = seed_by_id[int(record["seed_id"])]
        project_dir = work_root / record["project_dir"]
        if record.get("draft_seed"):
            #task view DRAFT-n would resolve the numeric suffix as a task id;
            #drafts are re-read through draft list instead (documented here).
            proc = subprocess.run(
                [str(binary), "draft", "list", "--plain"],
                cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, check=False, timeout=60,
            )
            listing = proc.stdout + proc.stderr
            found = allocated in listing and seed_task["title"] in listing
            fields = [{
                "field": "draft_listing", "expected": f"{allocated} {seed_task['title']}",
                "actual": "found" if found else listing.strip()[:200], "ok": found,
            }]
            if not found:
                mismatches.append(f"{record['seed_key']}: draft not found in draft list")
            checks.append({
                "seed_key": record["seed_key"], "allocated_id": allocated,
                "project_dir": record["project_dir"],
                "status": "PASS" if found else "FAIL", "fields": fields,
            })
            continue
        try:
            actual = cli_task_view(binary, project_dir, allocated)
        except Exception as exc:
            checks.append({"seed_key": record["seed_key"], "allocated_id": allocated, "status": "ERROR", "detail": str(exc)[:300]})
            mismatches.append(f"{record['seed_key']}: CLI re-read failed")
            continue
        fields: list[dict[str, Any]] = []

        def check(field: str, expected: Any, got: Any) -> None:
            ok = expected == got
            fields.append({"field": field, "expected": expected, "actual": got, "ok": ok})
            if not ok:
                mismatches.append(f"{record['seed_key']}.{field}: expected {expected!r} got {got!r}")

        check("title", seed_task["title"], actual.get("title"))
        check("status", record["status_rust"] if not record["draft_seed"] else actual.get("status"), actual.get("status"))
        check("assignees", [seed_task["a"]] if seed_task.get("a") else [], actual.get("assignees"))
        check("labels", list(seed_task.get("labels") or []), list(actual.get("labels") or []))
        check("prioridad", (seed_task.get("priority") or "").lower() or None, (actual.get("priority") or None))
        check("parent", record.get("parent_allocated"), actual.get("parentTaskId"))
        check("dependencies", list(record.get("deps_rust") or []), list(actual.get("dependencies") or []))
        check("documentation", sorted(record.get("docs_rust") or []), sorted(actual.get("documentation") or []))
        check("ac_texts", [c["text"] for c in seed_task.get("ac") or []], [c["text"] for c in actual.get("acceptanceCriteria") or []])
        check("ac_checked", [bool(c.get("done")) for c in seed_task.get("ac") or []], [bool(c.get("checked")) for c in actual.get("acceptanceCriteria") or []])
        check("dod_texts", [c["text"] for c in seed_task.get("dod") or []], [c["text"] for c in actual.get("definitionOfDone") or []])
        check("dod_checked", [bool(c.get("done")) for c in seed_task.get("dod") or []], [bool(c.get("checked")) for c in actual.get("definitionOfDone") or []])
        check("archived", bool(record["archived_seed"]), bool(actual.get("archived")))
        checks.append({
            "seed_key": record["seed_key"], "allocated_id": allocated,
            "project_dir": record["project_dir"], "status": "PASS" if all(f["ok"] for f in fields) else "FAIL",
            "fields": fields,
        })
    return {"checked": len(checks), "mismatches": mismatches, "tasks": checks}


def bundle_fingerprint() -> dict[str, Any]:
    assets = REPO_ROOT / "crates" / "hodei-boards" / "assets" / "web"
    files: dict[str, str] = {}
    for path in sorted(assets.iterdir()):
        if path.is_file() and path.suffix in {".js", ".css", ".html", ".json", ".png", ".md", ".txt"}:
            files[path.name] = sha256_file(path)
    return {"assets_dir": "crates/hodei-boards/assets/web", "files_sha256": files}


def default_binary() -> Path | None:
    proc = subprocess.run(
        ["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--no-deps"],
        cwd=str(REPO_ROOT), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    if proc.returncode != 0:
        return None
    target_dir = json.loads(proc.stdout)["target_directory"]
    candidate = Path(target_dir) / "x86_64-unknown-linux-gnu" / "release" / "hodei-boards"
    return candidate if candidate.is_file() else None


def binary_fingerprint(binary: Path) -> dict[str, Any]:
    proc = subprocess.run([str(binary), "--version"], stdout=subprocess.PIPE, text=True, check=False)
    fingerprint: dict[str, Any] = {
        "path": "x86_64-unknown-linux-gnu/release/hodei-boards",
        "sha256": sha256_file(binary),
        "size_bytes": binary.stat().st_size,
        "version_line": proc.stdout.strip(),
    }
    receipt_path = REPO_ROOT / "target" / "hdb279-receipt.json"
    if receipt_path.is_file():
        build_once = json.loads(receipt_path.read_text(encoding="utf-8"))
        fingerprint["build_once_receipt_sha256"] = sha256_file(receipt_path)
        fingerprint["build_once_source_sha"] = build_once.get("source_sha")
        fingerprint["build_once_artifact_matches"] = (
            build_once.get("artifact", {}).get("sha256") == fingerprint["sha256"]
        )
    else:
        fingerprint["build_once_receipt"] = "NOT_FOUND"
    return fingerprint


def self_test() -> int:
    """Offline negatives: forged receipt, substituted reference, label drift."""
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB308-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    # Forged receipt must fail self-hash verification.
    genuine = {"task": "HDB-308", "verdict": "FAIL", "kit": {"sha256sums_sha256": "a" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    forged = forge_receipt(genuine)
    ok_forged, detail = verify_receipt_object(forged)
    expect("forged-receipt-detected", not ok_forged, detail)
    # Substituted reference must invalidate the manifest binding.
    with tempfile.TemporaryDirectory(prefix="hdb308-selftest-") as tmp:
        root = Path(tmp)
        ref_rel = "referencia/pantallas/board-1440.png"
        ref_path = root / ref_rel
        ref_path.parent.mkdir(parents=True)
        payload = b"\x89PNG synthetic reference bytes"
        ref_path.write_bytes(payload)
        digest = sha256_bytes(payload)
        (root / "SHA256SUMS").write_text(f"{digest}  {ref_rel}\n", encoding="utf-8")
        manifest = [{"reference": ref_rel, "sha256_expected": digest}]
        good = verify_references(root, manifest)
        expect("reference-verifies", good["checked"] == 1 and not good["altered"] and not good["missing"])
        tampered = bytearray(payload)
        tampered[-1] ^= 0xFF
        ref_path.write_bytes(bytes(tampered))
        bad = verify_references(root, manifest)
        expect("substituted-reference-detected", len(bad["altered"]) == 1, str(bad["altered"][:1]))
    # GUI-only label change comparator.
    same = label_divergence(["Contratos"], ["Contratos"])
    changed = label_divergence(["Contratos"], ["Contratos", GUI_LABEL_MARKER])
    expect("label-same-not-detected", not same["detected"])
    expect("label-gui-only-change-detected", changed["detected"] and GUI_LABEL_MARKER in changed["extra_in_cli"])
    # Board-count parser used for GUI DOM evidence.
    sample = "Pendiente\n4\nHOD-101\nEn curso 3\nTerminada\n3"
    counts = board_counts_from_text(sample)
    expect("board-count-parser", counts == {"Pendiente": 4, "En curso": 3, "Terminada": 3}, str(counts))
    if failures:
        print(f"HDB308-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB308-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"HDB308-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB308-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB308-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    verdict = receipt.get("verdict")
    print(f"HDB308-VERIFY product verdict recorded in receipt: {verdict} (integrity PASS)")
    return 0


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary.resolve() if args.binary else default_binary()
    if binary is None or not Path(binary).is_file():
        print("HDB308 BLOCKED: release binary not found (build with scripts/build_once.py or pass --binary)")
        return 2
    kit_root = args.kit.resolve()
    if not (kit_root / "SHA256SUMS").is_file() or not (kit_root / "matrices" / "Visual.csv").is_file():
        print(f"HDB308 BLOCKED: kit not found at {kit_root} (extract Hodei-Boards-Studio-R9.zip keeping folders)")
        return 2
    try:
        import playwright.sync_api  # noqa: F401
        import numpy  # noqa: F401
        from PIL import Image  # noqa: F401
    except Exception as exc:
        print(f"HDB308 BLOCKED: browser/imaging stack unavailable: {exc}")
        return 2
    out_dir = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    evidence_prefix = "compat/evidence/hdb-308/"

    def repo_status() -> list[str]:
        raw = git_text(["status", "--porcelain"])
        return [line for line in raw.splitlines() if evidence_prefix not in line]

    user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
    repo_status_before = repo_status()
    work_root = Path(args.workdir).resolve() if args.workdir else Path(tempfile.mkdtemp(prefix="hdb308-"))
    seed_root = work_root / "seed"
    seed_root.mkdir(parents=True, exist_ok=True)
    receipt: dict[str, Any] = {
        "task": "HDB-308",
        "case": "R9-01",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "head": git_text(["rev-parse", "HEAD"]),
        "binary": binary_fingerprint(Path(binary)),
        "bundle": bundle_fingerprint(),
    }
    integrity_failures: list[str] = []
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        manifest_doc = {
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_01_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-01"),
            "r9_28_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-28"),
            "sha256sums_entries": kit_check["sha256sums_entries"],
            "entries": [
                {
                    "reference": e["reference"],
                    "sha256": e["sha256_expected"],
                    "row_count": e["row_count"],
                    "cases": sorted(set(e["cases"])),
                    "sizes": sorted(set(e["sizes"])),
                }
                for e in manifest
            ],
        }
        manifest_path = out_dir / "reference-manifest.json"
        manifest_path.write_text(json.dumps(manifest_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        receipt["kit"] = {
            "kit_dir_name": kit_root.name,
            "location": "external kit via --kit; references are read by hash and never packaged into the binary/bundle",
            "sha256sums_sha256": kit_check["sha256sums_sha256"],
            "sha256sums_entries": kit_check["sha256sums_entries"],
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_01_rows": manifest_doc["r9_01_rows"],
            "r9_28_rows": manifest_doc["r9_28_rows"],
            "checked": kit_check["checked"],
            "missing": kit_check["missing"],
            "altered": kit_check["altered"],
            "total_reference_bytes": kit_check["total_bytes"],
            "reference_manifest_sha256": sha256_file(manifest_path),
        }
        if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
            integrity_failures.append("reference verification failed")
        seed_data = json.loads(
            (kit_root / "referencia" / "pantallas" / "semilla.json").read_text(encoding="utf-8")
        )
        id_map = build_seed(Path(binary), kit_root, seed_root)
        (seed_root / "id-map.json").write_text(
            json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        expected_counts = {"Pendiente": 4, "En curso": 3, "Terminada": 3}
        counts_ok = id_map["board_counts_hod"] == expected_counts
        if not counts_ok:
            integrity_failures.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")
        receipt["seed"] = {
            "projects": id_map["projects"],
            "board_counts_hod": id_map["board_counts_hod"],
            "board_counts_expected": expected_counts,
            "board_counts_ok": counts_ok,
            "tasks": id_map["tasks"],
            "global_notes": id_map["global_notes"],
        }
        hod_dir = seed_root / "project-hod"
        hod101_allocated = next(
            t["allocated_id"] for t in id_map["tasks"] if t["seed_key"] == "HOD-101"
        )
        run1 = capture_run(Path(binary), hod_dir, kit_root, visual_rows, out_dir / "captures" / "run1", work_root / "server-run1.log", detail_task_id=hod101_allocated)
        run2 = capture_run(Path(binary), hod_dir, kit_root, visual_rows, out_dir / "captures" / "run2", work_root / "server-run2.log", detail_task_id=hod101_allocated)
        def case_key(case: dict[str, Any]) -> tuple[str, int]:
            return (case["state"], case["width"])
        run1_by_key = {case_key(c): c for c in run1["cases"]}
        deterministic = True
        determinism_detail: list[str] = []
        for case in run2["cases"]:
            first = run1_by_key.get(case_key(case), {})
            same = first.get("verdict") == case.get("verdict") and first.get("pct_over_threshold") == case.get("pct_over_threshold")
            determinism_detail.append(f"{case['state']}-{case['width']}: run1={first.get('verdict')}/{first.get('pct_over_threshold')} run2={case.get('verdict')}/{case.get('pct_over_threshold')} same={same}")
            deterministic = deterministic and same
        if not deterministic:
            integrity_failures.append("capture runs 1 and 2 disagree in fixed environment")
        receipt["context"] = {
            "viewports": [f"{w}x{h}" for w, h in VIEWPORTS],
            "locale": "es-ES", "timezone": "Europe/Madrid", "color_scheme": "light",
            "fixed_time_utc": FIXED_TIME_UTC,
            "chromium_version": run1["chromium_version"],
            "chromium_version_run2": run2["chromium_version"],
            "dirty_excluding_evidence": repo_status_before,
        }
        receipt["visual"] = {
            "scope": "R9-01 rows (board+detalle at three sizes); remaining 132 of 138 references NOT_RUN in this task",
            "run1": run1["cases"], "run2": run2["cases"],
            "dom_run1": run1["dom"], "dom_run2": run2["dom"],
            "deterministic": deterministic, "determinism_detail": determinism_detail,
            "full_138": {"compared": len(run1["cases"]), "not_run": len(manifest) - len(run1["cases"])},
        }
        #Functional dimension: servers are stopped; fresh CLI processes re-read.
        cli_compare = compare_cli_to_seed(id_map["tasks"], Path(binary), seed_root, seed_data)
        if cli_compare["mismatches"]:
            integrity_failures.append("CLI-after-restart comparison mismatches")
        #Negative (a): label changed only through the GUI must diverge from seed.
        hod101 = next(t for t in id_map["tasks"] if t["seed_key"] == "HOD-101")
        gui_attempt = gui_add_label(Path(binary), hod_dir, hod101["allocated_id"], work_root / "server-label.log")
        after_label = cli_task_view(Path(binary), hod_dir, hod101["allocated_id"])
        divergence = label_divergence(["Contratos"], list(after_label.get("labels") or []))
        negative_label = {
            "attempted": gui_attempt.get("attempted", False),
            "marker_seen_in_gui": gui_attempt.get("marker_seen_in_gui", False),
            "cli_labels_after": after_label.get("labels"),
            "divergence": divergence,
            "detected": bool(gui_attempt.get("attempted") and divergence["detected"]),
        }
        if not negative_label["detected"]:
            integrity_failures.append("negative (a) GUI-only label change was not detected")
        #Negative (b1): forged receipt must fail self-hash verification.
        provisional = {"task": "HDB-308", "verdict": "FAIL", "kit": {"sha256sums_sha256": kit_check["sha256sums_sha256"]}}
        provisional["receipt_sha256"] = receipt_digest(provisional)
        forged_ok, forged_detail = verify_receipt_object(forge_receipt(provisional))
        negative_forged = {"detected": not forged_ok, "detail": forged_detail}
        if forged_ok:
            integrity_failures.append("negative (b) forged receipt was not detected")
        #Negative (b2): one substituted reference byte must invalidate the binding.
        with tempfile.TemporaryDirectory(prefix="hdb308-altref-") as alt_tmp:
            alt_root = Path(alt_tmp)
            rel = "referencia/pantallas/board-1440.png"
            alt_path = alt_root / rel
            alt_path.parent.mkdir(parents=True)
            original = (kit_root / rel).read_bytes()
            alt_path.write_bytes(original)
            entry = next(e for e in manifest if e["reference"] == rel)
            (alt_root / "SHA256SUMS").write_text(f"{entry['sha256_expected']}  {rel}\n", encoding="utf-8")
            tampered = bytearray(original)
            tampered[-1] ^= 0xFF
            alt_path.write_bytes(bytes(tampered))
            alt_check = verify_references(alt_root, [entry])
            negative_altered = {
                "detected": len(alt_check["altered"]) == 1,
                "altered": alt_check["altered"],
            }
        if not negative_altered["detected"]:
            integrity_failures.append("negative (b) substituted reference was not detected")
        receipt["funcional"] = {
            "cli_after_restart": {
                "checked": cli_compare["checked"],
                "mismatches": cli_compare["mismatches"],
                "tasks": cli_compare["tasks"],
            },
            "gui_opened_from_binary": True,
        }
        receipt["seguridad_regresion"] = {
            "negative_a_gui_only_label": negative_label,
            "negative_b_forged_receipt": negative_forged,
            "negative_b_substituted_reference": negative_altered,
        }
        receipt["ux"] = {
            "status": "NOT_RUN",
            "detail": "R9-01 harness captures frames and DOM counts only; keyboard/focus/screen-reader journeys belong to R9-27.",
        }
        product_pass = (
            counts_ok
            and not cli_compare["mismatches"]
            and all(c["verdict"] == "REQUIERE_REVISION" for c in run1["cases"])
            and all(c["verdict"] == "REQUIERE_REVISION" for c in run2["cases"])
        )
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "product matches Studio within R9-01 tolerances"
            if product_pass
            else "baseline diverges from Studio (expected red in R9-01); harness integrity is reported separately"
        )
    except Exception as exc:
        integrity_failures.append(f"fatal harness error: {type(exc).__name__}: {exc}")
        receipt["verdict"] = "FAIL"
        receipt["verdict_detail"] = "harness error; see integrity_failures"
    finally:
        if not args.keep_workdir:
            shutil.rmtree(work_root, ignore_errors=True)
    user_backlog_after = tree_fingerprint(REPO_ROOT / "backlog")
    isolation_ok = (
        user_backlog_before == user_backlog_after
        and repo_status_before == repo_status()
        and (args.keep_workdir or not work_root.exists())
    )
    receipt["seguridad_regresion"] = receipt.get("seguridad_regresion", {})
    receipt["seguridad_regresion"]["isolation"] = {
        "seed_only_in_temp_workdir": True,
        "workdir_removed": not work_root.exists(),
        "user_backlog_unchanged": user_backlog_before == user_backlog_after,
        "repo_status_excluding_evidence_unchanged": repo_status_before == repo_status(),
        "ok": isolation_ok,
    }
    if not isolation_ok:
        integrity_failures.append("isolation breach: user project or worktree changed outside evidence")
    receipt["harness_integrity"] = {
        "status": "PASS" if not integrity_failures else "FAIL",
        "failures": integrity_failures,
    }
    receipt["receipt_sha256"] = receipt_digest(receipt)
    receipt_path = out_dir / "receipt.json"
    receipt_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    visual_cases = receipt.get("visual", {}).get("run1", [])
    for case in visual_cases:
        print(f"HDB308 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')}")
    print(f"HDB308 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB308 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB308 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-01 harness and receipt (HDB-308).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB308_KIT", "/tmp/muse-r9-PeScm1")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-308")
    parser.add_argument("--workdir", type=Path, default=None, help="Throwaway seed workdir (default: mkdtemp)")
    parser.add_argument("--keep-workdir", action="store_true")
    parser.add_argument("--strict-product", action="store_true", help="Exit 1 also when the product verdict is FAIL")
    parser.add_argument("--self-test", action="store_true", help="Offline negatives only")
    parser.add_argument("--verify", type=Path, default=None, help="Verify a committed receipt.json")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.verify:
        return verify_mode(args.verify)
    return full_run(args)


if __name__ == "__main__":
    sys.exit(main())
