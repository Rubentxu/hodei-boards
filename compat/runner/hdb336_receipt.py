#!/usr/bin/env python3
"""HDB-336 evidence harness: task claim in the list payload and the
reservation lock on the shared Studio tile (board and list).

Extends the R9-04 harness (``hdb311_receipt.py``) and the seed builder
(``hdb308_seed.py``): the same kit references, R9 seed rebuilt by CLI
(HOD-104 carries a claim imported by the seed), candidate server in
workspace mode, and real Chromium captures. On top of that this
harness proves, against the running Rust binary:

- AC1: ``GET /api/tasks`` reports ``claimState``,
  ``claimHolderSubject``, ``claimGeneration`` and
  ``leaseExpiresAtUnix`` per task with the eligibility names and null
  semantics, and for the reserved seed task they coincide field by
  field with ``GET /api/tasks/{id}/eligibility`` (persisted in
  ``api-cotejo.json``). A task without a record reports ``free``
  with the three fields declared as JSON null.
- AC2: the shared Studio tile paints the ``lock-keyhole`` glyph
  (``data-testid="studio-claim-lock"``) on HOD-104 in board AND list,
  and on no other card; an expired reservation (claimed through the
  API with a 1s lease, then read after expiry) paints no lock; after
  releasing HOD-104 through the API no lock remains anywhere and the
  HOD-104 tile and lane heights are unchanged (delta 0), so the glyph
  costs no height.
- AC3 (collection regression) is covered by the focal suites run
  alongside this harness: ``capability_traversal`` and a full
  ``hdb311_receipt.py`` rerun persisted under
  ``compat/evidence/hdb-336/hdb311-rerun/``.

Exit-code contract (no false successes):
- ``0`` — every check passed and the receipt verified.
- ``1`` — a check or integrity condition failed.
- ``2`` — BLOCKED: binary, kit or browser unavailable.

Modes: full run (default), ``--verify <receipt.json>`` and offline
``--self-test`` (tampered receipts must be detected).
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb308_receipt import (  # noqa: E402
	FIXED_TIME_UTC,
	binary_fingerprint,
	bundle_fingerprint,
	load_visual,
	sha256_file,
	verify_references,
)
from hdb308_seed import build_seed  # noqa: E402
from hdb309_receipt import WsServer  # noqa: E402

CLAIM_FIELDS = [
	"claimState",
	"claimHolderSubject",
	"claimGeneration",
	"leaseExpiresAtUnix",
]
RESERVED_SEED_TASK = "HOD-104"
FREE_SEED_TASK = "HOD-101"
EXPIRING_TASK = "HOD-102"
CORRUPT_TASK = "HOD-103"
AC1_PASS_LABEL = "PASS (perfil local/workspace, sin actor)"
AC1_DIVERGENCIAS = [
	"con ?actor=<titular>, eligibility puede decir held-by-you mientras la lista (sin actor) dice held-by-other; holder, generación y lease coinciden en ambos casos",
	"en perfil hosted la lista declara siempre unknown con nulls frente a eligibility, que resuelve por el servicio journal del gate",
	"ante un error de lectura del claim (registro corrupto), eligibility local devuelve 500 mientras la lista y la búsqueda degradan esa tarea a unknown con nulls, nunca a free (ejercitado en el recorrido)",
]

MEASURE_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const tiles = {};
  document.querySelectorAll('[data-testid="studio-task-card"], [data-testid="studio-task-row"]').forEach((c) => {
    const smalls = Array.from(c.querySelectorAll('small')).map((s) => (s.textContent || '').trim());
    const id = smalls.find((t) => /^[A-Z]+-\d+/.test(t)) || smalls[0] || '';
    const lock = c.querySelector('[data-testid="studio-claim-lock"]');
    tiles[id] = {
      rect: rect(c),
      lock: lock ? {label: lock.getAttribute('aria-label'), rect: rect(lock)} : null,
    };
  });
  return {
    mode: document.querySelector('[data-testid="studio-task-row"]') ? 'lista' : 'board',
    tiles,
    lanes: Array.from(document.querySelectorAll('.studio-board-lane')).map(rect),
    lockCount: document.querySelectorAll('[data-testid="studio-claim-lock"]').length,
  };
}
"""


def http_json(
	address: str, method: str, path: str, body: dict[str, Any] | None = None
) -> tuple[int, Any]:
	data = None if body is None else json.dumps(body).encode("utf-8")
	req = urllib.request.Request(
		address + path,
		data=data,
		method=method,
		headers={"Content-Type": "application/json"} if data else {},
	)
	try:
		with urllib.request.urlopen(req, timeout=15) as resp:
			raw = resp.read().decode("utf-8")
			return resp.status, json.loads(raw) if raw else None
	except urllib.error.HTTPError as exc:
		raw = exc.read().decode("utf-8")
		try:
			return exc.code, json.loads(raw)
		except Exception:
			return exc.code, raw


def claim_fields_of(value: dict[str, Any]) -> dict[str, Any]:
	return {field: value.get(field, "<absent>") for field in CLAIM_FIELDS}


def listed_task(tasks: list[dict[str, Any]], task_id: str) -> dict[str, Any] | None:
	for task in tasks:
		if task.get("id") == task_id:
			return task
	return None


def receipt_digest(receipt: dict[str, Any]) -> str:
	body = {k: v for k, v in receipt.items() if k != "receipt_sha256"}
	encoded = json.dumps(body, ensure_ascii=False, sort_keys=True).encode("utf-8")
	return hashlib.sha256(encoded).hexdigest()


def verify_receipt_object(receipt: dict[str, Any], base_dir: Path) -> list[str]:
	"""Independent receipt check: digest, evidence hashes, verdicts."""
	failures: list[str] = []
	if receipt.get("receipt_sha256") != receipt_digest(receipt):
		failures.append("receipt digest mismatch")
	for name, expected in (receipt.get("evidence_sha256") or {}).items():
		path = base_dir / name
		if not path.is_file():
			failures.append(f"evidence missing: {name}")
		elif sha256_file(path) != expected:
			failures.append(f"evidence altered: {name}")
	checks = receipt.get("checks") or []
	if not checks or not all(c.get("pass") for c in checks):
		failures.append("not every check passes")
	verdicts = receipt.get("verdicts") or {}
	for key in ("integridad_arnes", "AC2"):
		if verdicts.get(key) != "PASS":
			failures.append(f"verdict {key} is not PASS: {verdicts.get(key)!r}")
	api_checks = [c for c in checks if str(c.get("name", "")).startswith("api_")]
	api_pass = bool(api_checks) and all(c.get("pass") for c in api_checks)
	expected_ac1 = AC1_PASS_LABEL if api_pass else "FAIL"
	if verdicts.get("AC1") != expected_ac1:
		failures.append(f"verdict AC1 mal rotulado: {verdicts.get('AC1')!r} (esperado {expected_ac1!r})")
	if api_pass and len(receipt.get("divergencias_ac1") or []) != 3:
		failures.append("AC1 PASS sin las tres divergencias declaradas")
	return failures


class Checks:
	def __init__(self) -> None:
		self.items: list[dict[str, Any]] = []

	def add(self, name: str, passed: bool, detail: str = "") -> None:
		self.items.append({"name": name, "pass": bool(passed), "detail": detail})

	def names(self, prefix: str) -> bool:
		selected = [c for c in self.items if c["name"].startswith(prefix)]
		return bool(selected) and all(c["pass"] for c in selected)


def measure(page: Any) -> dict[str, Any]:
	return page.evaluate(MEASURE_JS)


def capture(
	browser: Any, server: WsServer, route: str, shot: Path, kind: str
) -> dict[str, Any]:
	context = browser.new_context(
		viewport={"width": 1440, "height": 900},
		locale="es-ES",
		timezone_id="Europe/Madrid",
		color_scheme="light",
	)
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}"
	)
	page = context.new_page()
	try:
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(server.address + route)
		page.wait_for_selector(
			'[data-testid="studio-task-card"], [data-testid="studio-task-row"]',
			timeout=30000,
		)
		page.wait_for_timeout(1200)
		page.evaluate("document.fonts.ready")
		page.evaluate(
			"() => { if (document.activeElement instanceof HTMLElement) document.activeElement.blur(); }"
		)
		result = measure(page)
		page.screenshot(path=str(shot), animations="disabled")
	finally:
		context.close()
	result["screenshot"] = shot.name
	result["route"] = route
	result["kind"] = kind
	return result


def full_run(args: argparse.Namespace) -> int:
	from hdb308_receipt import default_binary

	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB336 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB336 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright
	except Exception as exc:  # noqa: BLE001
		print(f"HDB336 BLOCKED: playwright unavailable: {exc}")
		return 2

	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb336-"))
	checks = Checks()
	integrity: list[str] = []
	api_cotejo: dict[str, Any] = {}
	captures: dict[str, Any] = {}

	visual_rows, manifest = load_visual(kit_root)
	kit_check = verify_references(kit_root, manifest)
	manifest_doc = {
		"visual_rows": len(visual_rows),
		"unique_references": len(manifest),
		"checked": kit_check["checked"],
		"missing": kit_check["missing"],
		"altered": kit_check["altered"],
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
	(out_dir / "reference-manifest.json").write_text(
		json.dumps(manifest_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
	)
	if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
		integrity.append("reference verification failed")

	master = work_root / "master-seed"
	master.mkdir(parents=True, exist_ok=True)
	id_map = build_seed(Path(binary), kit_root, master)
	(master / "id-map.json").write_text(
		json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
	)
	ws_lines = ["projects:"]
	for prefix in ("HOD", "PK", "ND"):
		ws_lines.append(f"  {prefix.lower()}: {{path: {id_map['projects'][prefix]['dir']}}}")
	(master / "backlog-workspace.yml").write_text("\n".join(ws_lines) + "\n", encoding="utf-8")
	expected_counts = {"Pendiente": 4, "En curso": 3, "Terminada": 3}
	if id_map["board_counts_hod"] != expected_counts:
		integrity.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")

	seed_copy = work_root / "seed"
	shutil.copytree(master, seed_copy)
	server = WsServer(Path(binary), seed_copy, work_root / "server.log", "/api/workspace")
	try:
		if not server.ready():
			integrity.append("server did not become ready")
			raise RuntimeError("server not ready")
		base = "/projects/hod/api"

		# AC1 cotejo: lista contra eligibility para la reservada, la libre.
		status, listed = http_json(server.address, "GET", base + "/tasks")
		checks.add("api_lista_http_200", status == 200 and isinstance(listed, list), f"status={status}")
		listed = listed if isinstance(listed, list) else []
		for task_id, label in ((RESERVED_SEED_TASK, "reservada"), (FREE_SEED_TASK, "libre")):
			entry = listed_task(listed, task_id)
			_, eligibility = http_json(
				server.address, "GET", f"{base}/tasks/{task_id}/eligibility"
			)
			api_cotejo[task_id] = {
				"etiqueta": label,
				"lista": claim_fields_of(entry or {}),
				"eligibility": claim_fields_of(eligibility or {}),
				"coincide": bool(entry and eligibility)
				and claim_fields_of(entry) == claim_fields_of(eligibility),
			}
		reserved = api_cotejo[RESERVED_SEED_TASK]
		checks.add(
			"api_lista_coincide_eligibility_reservada",
			reserved["coincide"]
			and reserved["lista"]["claimState"] == "held-by-other"
			and reserved["lista"]["claimGeneration"] not in (None, "<absent>"),
			json.dumps(reserved, ensure_ascii=False),
		)
		free = api_cotejo[FREE_SEED_TASK]
		checks.add(
			"api_lista_libre_nulls_declarados",
			free["coincide"]
			and free["lista"]["claimState"] == "free"
			and free["lista"]["claimHolderSubject"] is None
			and free["lista"]["claimGeneration"] is None
			and free["lista"]["leaseExpiresAtUnix"] is None,
			json.dumps(free, ensure_ascii=False),
		)
		holder = reserved["lista"]["claimHolderSubject"]
		generation = reserved["lista"]["claimGeneration"]

		# El tablero web lee sus tarjetas de /api/search: mismo cotejo.
		status, searched = http_json(
			server.address, "GET", base + "/search?includeReadiness=true"
		)
		search_entry = None
		if isinstance(searched, list):
			for entry in searched:
				task = (entry or {}).get("task") or {}
				if task.get("id") == RESERVED_SEED_TASK:
					search_entry = task
		_, eligibility_search = http_json(
			server.address, "GET", f"{base}/tasks/{RESERVED_SEED_TASK}/eligibility"
		)
		api_cotejo[RESERVED_SEED_TASK + "_search"] = {
			"etiqueta": "reservada via search (fuente del tablero web)",
			"lista": claim_fields_of(search_entry or {}),
			"eligibility": claim_fields_of(eligibility_search or {}),
			"coincide": bool(search_entry and eligibility_search)
			and claim_fields_of(search_entry) == claim_fields_of(eligibility_search),
		}
		checks.add(
			"api_search_coincide_eligibility_reservada",
			status == 200 and api_cotejo[RESERVED_SEED_TASK + "_search"]["coincide"],
			json.dumps(api_cotejo[RESERVED_SEED_TASK + "_search"], ensure_ascii=False),
		)

		with sync_playwright() as playwright:
			browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
			try:
				board = capture(
					browser, server, "/projects/hod/board",
					out_dir / "tablero-con-candado-1440.png", "board",
				)
				captures["tablero_con"] = board
				tiles = board["tiles"]
				lock = (tiles.get(RESERVED_SEED_TASK) or {}).get("lock") or {}
				checks.add(
					"tablero_candado_en_reservada",
					lock.get("label") is not None
					and tiles[RESERVED_SEED_TASK]["lock"] is not None
					and str(holder) in (lock.get("label") or ""),
					f"label={lock.get('label')!r} holder={holder!r}",
				)
				checks.add(
					"tablero_un_solo_candado",
					board["lockCount"] == 1,
					f"lockCount={board['lockCount']}",
				)
				checks.add(
					"tablero_sin_candado_en_libres",
					tiles.get(FREE_SEED_TASK, {}).get("lock") is None
					and tiles.get(EXPIRING_TASK, {}).get("lock") is None,
					"",
				)

				lista = capture(
					browser, server, "/projects/hod/tasks",
					out_dir / "lista-con-candado-1440.png", "lista",
				)
				captures["lista_con"] = lista
				ltiles = lista["tiles"]
				checks.add(
					"lista_candado_en_reservada",
					(ltiles.get(RESERVED_SEED_TASK) or {}).get("lock") is not None
					and lista["lockCount"] == 1,
					f"lockCount={lista['lockCount']}",
				)
				checks.add(
					"lista_sin_candado_en_libres",
					ltiles.get(FREE_SEED_TASK, {}).get("lock") is None
					and ltiles.get(EXPIRING_TASK, {}).get("lock") is None,
					"",
				)

				# Expirada: reserva de 1s por API, lectura tras vencer.
				status, created = http_json(
					server.address, "POST", f"{base}/tasks/{EXPIRING_TASK}/claim",
					{"actor": "Hdb336Exp", "leaseTtlSeconds": 1},
				)
				checks.add("api_claim_expirable_creado", status == 200, f"status={status} body={created!r}")
				time.sleep(2.2)
				_, listed2 = http_json(server.address, "GET", base + "/tasks")
				_, eligibility2 = http_json(
					server.address, "GET", f"{base}/tasks/{EXPIRING_TASK}/eligibility"
				)
				entry2 = listed_task(listed2, EXPIRING_TASK) or {}
				api_cotejo[EXPIRING_TASK] = {
					"etiqueta": "expirada",
					"lista": claim_fields_of(entry2),
					"eligibility": claim_fields_of(eligibility2 or {}),
					"coincide": claim_fields_of(entry2) == claim_fields_of(eligibility2 or {}),
				}
				checks.add(
					"api_expirada_coincide_eligibility",
					api_cotejo[EXPIRING_TASK]["coincide"]
					and entry2.get("claimState") == "expired"
					and entry2.get("claimGeneration") is not None,
					json.dumps(api_cotejo[EXPIRING_TASK], ensure_ascii=False),
				)
				board_exp = capture(
					browser, server, "/projects/hod/board",
					out_dir / "tablero-expirada-1440.png", "board",
				)
				captures["tablero_expirada"] = board_exp
				checks.add(
					"tablero_sin_candado_si_expirada",
					board_exp["tiles"].get(EXPIRING_TASK, {}).get("lock") is None
					and board_exp["tiles"].get(RESERVED_SEED_TASK, {}).get("lock") is not None
					and board_exp["lockCount"] == 1,
					f"lockCount={board_exp['lockCount']}",
				)

				# Liberar la reservada: sin candado y alturas intactas.
				status, released = http_json(
					server.address, "POST", f"{base}/tasks/{RESERVED_SEED_TASK}/release",
					{"actor": holder, "generation": generation},
				)
				checks.add("api_release_reservada", status == 200, f"status={status} body={released!r}")
				_, listed3 = http_json(server.address, "GET", base + "/tasks")
				entry3 = listed_task(listed3, RESERVED_SEED_TASK) or {}
				_, eligibility3 = http_json(
					server.address, "GET", f"{base}/tasks/{RESERVED_SEED_TASK}/eligibility"
				)
				api_cotejo[RESERVED_SEED_TASK + "_tras_release"] = {
					"etiqueta": "liberada",
					"lista": claim_fields_of(entry3),
					"eligibility": claim_fields_of(eligibility3 or {}),
					"coincide": bool(entry3 and eligibility3)
					and claim_fields_of(entry3) == claim_fields_of(eligibility3),
				}
				checks.add(
					"api_liberada_estado_released",
					entry3.get("claimState") == "released",
					json.dumps(api_cotejo[RESERVED_SEED_TASK + "_tras_release"], ensure_ascii=False),
				)
				checks.add(
					"api_liberada_coincide_eligibility",
					api_cotejo[RESERVED_SEED_TASK + "_tras_release"]["coincide"],
					json.dumps(api_cotejo[RESERVED_SEED_TASK + "_tras_release"], ensure_ascii=False),
				)
				board_sin = capture(
					browser, server, "/projects/hod/board",
					out_dir / "tablero-sin-candado-1440.png", "board",
				)
				captures["tablero_sin"] = board_sin
				lista_sin = capture(
					browser, server, "/projects/hod/tasks",
					out_dir / "lista-sin-candado-1440.png", "lista",
				)
				captures["lista_sin"] = lista_sin
				checks.add(
					"sin_candado_tras_liberar",
					board_sin["lockCount"] == 0 and lista_sin["lockCount"] == 0,
					f"board={board_sin['lockCount']} lista={lista_sin['lockCount']}",
				)
				h_con = ((board["tiles"].get(RESERVED_SEED_TASK) or {}).get("rect") or {}).get("h")
				h_sin = ((board_sin["tiles"].get(RESERVED_SEED_TASK) or {}).get("rect") or {}).get("h")
				r_con = ((lista["tiles"].get(RESERVED_SEED_TASK) or {}).get("rect") or {}).get("h")
				r_sin = ((lista_sin["tiles"].get(RESERVED_SEED_TASK) or {}).get("rect") or {}).get("h")
				lanes_con = [lane["h"] for lane in board["lanes"] if lane]
				lanes_sin = [lane["h"] for lane in board_sin["lanes"] if lane]
				checks.add(
					"alturas_sin_cambio_con_sin_candado",
					h_con is not None and h_con == h_sin and r_con == r_sin and lanes_con == lanes_sin,
					f"tarjeta {h_con}->{h_sin} fila {r_con}->{r_sin} lanes {lanes_con}->{lanes_sin}",
				)

				# Fail-closed ejercitado: registro de claim corrupto en la
				# copia aislada del arnés; se restaura y se cotejan hashes.
				status, created_c = http_json(
					server.address, "POST", f"{base}/tasks/{CORRUPT_TASK}/claim",
					{"actor": "Hdb336Corrupt", "leaseTtlSeconds": 3600},
				)
				checks.add("api_claim_corrupto_creado", status == 200, f"status={status}")
				record_files = sorted(seed_copy.rglob(f"claim-{CORRUPT_TASK.lower()}.json"))
				corrupt_info: dict[str, Any] = {
					"etiqueta": "registro corrupto forzado en la copia aislada",
					"ficheros": [str(q.relative_to(seed_copy)) for q in record_files],
				}
				if record_files:
					originals = {q: q.read_bytes() for q in record_files}
					hashes_before = {
						str(q.relative_to(seed_copy)): hashlib.sha256(b).hexdigest()
						for q, b in originals.items()
					}
					for q in record_files:
						q.write_bytes(b"{corrupt-json\n")
					_, listed_c = http_json(server.address, "GET", base + "/tasks")
					entry_c = listed_task(listed_c, CORRUPT_TASK) or {}
					_, searched_c = http_json(
						server.address, "GET", base + "/search?includeReadiness=true"
					)
					search_c = None
					if isinstance(searched_c, list):
						for entry in searched_c:
							task_v = (entry or {}).get("task") or {}
							if task_v.get("id") == CORRUPT_TASK:
								search_c = task_v
					elig_status, elig_c = http_json(
						server.address, "GET", f"{base}/tasks/{CORRUPT_TASK}/eligibility"
					)
					corrupt_info.update({
						"hashes_antes": hashes_before,
						"lista": claim_fields_of(entry_c),
						"search": claim_fields_of(search_c or {}),
						"eligibility_status": elig_status,
						"eligibility": claim_fields_of(elig_c or {})
						if isinstance(elig_c, dict)
						else str(elig_c)[:200],
					})
					for q, b in originals.items():
						q.write_bytes(b)
					corrupt_info["hashes_despues"] = {
						str(q.relative_to(seed_copy)): hashlib.sha256(q.read_bytes()).hexdigest()
						for q in record_files
					}
					_, listed_r = http_json(server.address, "GET", base + "/tasks")
					corrupt_info["lista_tras_restaurar"] = claim_fields_of(
						listed_task(listed_r, CORRUPT_TASK) or {}
					)
				api_cotejo[CORRUPT_TASK + "_corrupto"] = corrupt_info
				nulls_unknown = lambda f: (  # noqa: E731
					f.get("claimState") == "unknown"
					and f.get("claimHolderSubject") is None
					and f.get("claimGeneration") is None
					and f.get("leaseExpiresAtUnix") is None
				)
				checks.add(
					"api_corrupto_unknown_en_lista_y_search",
					bool(record_files)
					and nulls_unknown(corrupt_info.get("lista") or {})
					and nulls_unknown(corrupt_info.get("search") or {})
					and corrupt_info.get("eligibility_status") == 500
					and corrupt_info.get("hashes_antes") == corrupt_info.get("hashes_despues")
					and (corrupt_info.get("lista_tras_restaurar") or {}).get("claimState")
					== "held-by-other",
					json.dumps(corrupt_info, ensure_ascii=False),
				)
			finally:
				browser.close()
	except Exception as exc:  # noqa: BLE001
		integrity.append(f"harness exception: {exc!r}")
	finally:
		server.stop()

	(out_dir / "api-cotejo.json").write_text(
		json.dumps(api_cotejo, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
	)
	zona_path = out_dir / "zona-hod104-1440.json"
	zona_info = (
		json.loads(zona_path.read_text(encoding="utf-8")) if zona_path.is_file() else None
	)
	evidence_names = sorted(
		{"api-cotejo.json", "reference-manifest.json"}
		| {c["screenshot"] for c in captures.values() if c and c.get("screenshot")}
		| ({"zona-hod104-1440.json"} if zona_info else set())
	)
	verdicts = {
		"integridad_arnes": "PASS" if not integrity and checks.names("") else "FAIL",
		"AC1": AC1_PASS_LABEL if checks.names("api_") else "FAIL",
		"AC2": "PASS"
		if checks.names("tablero_") and checks.names("lista_") and checks.names("sin_") and checks.names("alturas_")
		else "FAIL",
		"AC3_regresion_hdb311": "NOT_RUN_EN_ESTE_RECIBO (ver hdb311-rerun/ y capability-traversal.txt)",
	}
	receipt: dict[str, Any] = {
		"tarea": "HDB-336",
		"alcance": "claim de tarea en el payload de lista (local_api) y candado en TaskCard Studio (tablero y lista)",
		"metodo": {
			"semilla": "R9 reconstruida por CLI (hdb308_seed.build_seed); HOD-104 con claim importado por la semilla",
			"api": "GET /projects/hod/api/tasks cotejado campo a campo contra GET /api/tasks/{id}/eligibility (api-cotejo.json)",
			"navegador": "Playwright/Chromium real contra el binario Rust en modo workspace; candado = [data-testid=studio-claim-lock]",
			"expirada": "claim API con leaseTtlSeconds=1 sobre HOD-102, relectura tras 2,2s",
			"alturas": "rects DOM de tarjeta/fila/carriles con candado frente a tras liberar (misma sesion)",
		},
		"kit": {
			"unique_references": len(manifest),
			"visual_rows": len(visual_rows),
			"checked": kit_check["checked"],
			"missing": kit_check["missing"],
			"altered": kit_check["altered"],
			"reference_manifest_sha256": sha256_file(out_dir / "reference-manifest.json"),
		},
		"binario": binary_fingerprint(Path(binary)),
		"bundle": bundle_fingerprint(),
		"seed": {
			"projects": id_map["projects"],
			"board_counts_hod": id_map["board_counts_hod"],
			"board_counts_ok": id_map["board_counts_hod"] == expected_counts,
		},
		"api_cotejo": api_cotejo,
		"capturas": captures,
		"checks": checks.items,
		"integrity_failures": integrity,
		"verdicts": verdicts,
		"divergencias_ac1": AC1_DIVERGENCIAS,
		"zona_hod104_1440": zona_info,
		"evidence_sha256": {
			name: sha256_file(out_dir / name) for name in evidence_names if (out_dir / name).is_file()
		},
	}
	receipt["receipt_sha256"] = receipt_digest(receipt)
	receipt_path = out_dir / "receipt.json"
	receipt_path.write_text(
		json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
	)
	print(f"HDB336 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	for check in checks.items:
		print(f"{'PASS' if check['pass'] else 'FAIL'} {check['name']}" + (f" — {check['detail']}" if check["detail"] else ""))
	print(f"verdicts: {verdicts}")
	if integrity:
		print(f"integrity failures: {integrity}")
	failures = verify_receipt_object(receipt, out_dir)
	if failures:
		print(f"receipt self-verify failures: {failures}")
		return 1
	return 0 if verdicts["integridad_arnes"] == "PASS" else 1


def verify_mode(receipt_path: Path) -> int:
	receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	failures = verify_receipt_object(receipt, receipt_path.parent)
	for failure in failures:
		print(f"FAIL {failure}")
	if not failures:
		print("HDB336 receipt verify: PASS")
	return 1 if failures else 0


def self_test() -> int:
	base: dict[str, Any] = {
		"tarea": "HDB-336",
		"checks": [{"name": "api_x", "pass": True}],
		"verdicts": {"integridad_arnes": "PASS", "AC1": AC1_PASS_LABEL, "AC2": "PASS"},
		"divergencias_ac1": ["a", "b", "c"],
		"evidence_sha256": {},
	}
	base["receipt_sha256"] = receipt_digest(base)
	cases: list[tuple[str, dict[str, Any], bool]] = []
	cases.append(("clean receipt verifies", copy.deepcopy(base), True))
	tampered = copy.deepcopy(base)
	tampered["checks"][0]["pass"] = False
	tampered["receipt_sha256"] = receipt_digest(tampered)
	cases.append(("flipped check detected", tampered, False))
	tampered2 = copy.deepcopy(base)
	tampered2["verdicts"]["AC1"] = "FAIL"
	tampered2["receipt_sha256"] = receipt_digest(tampered2)
	cases.append(("flipped verdict detected", tampered2, False))
	tampered3 = copy.deepcopy(base)
	tampered3["evidence_sha256"] = {"nope.png": "0" * 64}
	tampered3["receipt_sha256"] = receipt_digest(tampered3)
	cases.append(("missing evidence detected", tampered3, False))
	failed = 0
	for name, obj, expect_clean in cases:
		failures = verify_receipt_object(obj, REPO_ROOT)
		clean = not failures
		ok = clean == expect_clean
		failed += 0 if ok else 1
		print(f"{'PASS' if ok else 'FAIL'} self-test: {name}")
	print("HDB336 self-test: PASS" if not failed else "HDB336 self-test: FAIL")
	return 1 if failed else 0


def main() -> int:
	parser = argparse.ArgumentParser(description="HDB-336 receipt harness")
	parser.add_argument("--binary", type=Path, default=None)
	parser.add_argument(
		"--kit",
		type=Path,
		default=Path(os.environ.get("HDB336_KIT", "/tmp/muse-r9-hdb336")),
	)
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-336")
	parser.add_argument("--workdir", type=Path, default=None)
	parser.add_argument("--self-test", action="store_true")
	parser.add_argument("--verify", type=Path, default=None)
	args = parser.parse_args()
	if args.self_test:
		return self_test()
	if args.verify:
		return verify_mode(args.verify)
	return full_run(args)


if __name__ == "__main__":
	raise SystemExit(main())

