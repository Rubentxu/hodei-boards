#!/usr/bin/env python3
"""Zone HOD-104 pixel decomposition for HDB-336 (board at 1440x900).

Recomputes, from the PNGs of the HDB-311 receipt (candidate before
the lock), the HDB-311 rerun receipt (candidate after the lock) and
the kit prototype reference, the numbers quoted in the HDB-336
evidence README:

- pixels over the >32 max-RGB threshold inside the prototype
  HOD-104 card rect for old-vs-prototype, new-vs-prototype and
  old-vs-new (the last isolates what the lock changed);
- the same counts restricted to the tend band (bottom 48 CSS px of
  the card), where the lock glyph lives;
- dark-pixel column clusters in that band for prototype and new
  candidate (the lock bbox must coincide).

Rects come from ``candidate_landmarks`` of the rerun receipt when
present, else from the --rect override ``x,y,w,h``.

Usage:
  hdb336_zone_diff.py --proto <kit>/referencia/pantallas/board-1440.png \
    --old compat/evidence/hdb-311/board-1440.png \
    --new compat/evidence/hdb-336/hdb311-rerun/board-1440.png \
    [--receipt compat/evidence/hdb-336/hdb311-rerun/receipt.json] \
    [--out compat/evidence/hdb-336/zona-hod104-1440.json]
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

THRESHOLD = 32
TEND_BAND_PX = 48
DARK_SUM_MAX = 450


def load_rgb(path: Path):
	from PIL import Image
	import numpy as np

	return np.array(Image.open(path).convert("RGB")).astype(int)


def over(a, b, x0: int, x1: int, y0: int, y1: int) -> int:
	diff = abs(a[y0:y1, x0:x1] - b[y0:y1, x0:x1]).max(axis=2)
	return int((diff > THRESHOLD).sum())



def set_count(old, proto, new, x0: int, x1: int, y0: int, y1: int, old_diff: bool, new_diff: bool) -> int:
	"""Pixels in the rect where old-vs-proto / new-vs-proto>,32 equal the flags."""
	do = abs(old[y0:y1, x0:x1] - proto[y0:y1, x0:x1]).max(axis=2) > THRESHOLD
	dn = abs(new[y0:y1, x0:x1] - proto[y0:y1, x0:x1]).max(axis=2) > THRESHOLD
	return int(((do == old_diff) & (dn == new_diff)).sum())


def dark_clusters(img, x0: int, x1: int, y0: int, y1: int) -> list[list[int]]:
	sub = img[y0:y1, x0:x1]
	dark = sub.sum(axis=2) < DARK_SUM_MAX
	ys, xs = __import__("numpy").where(dark)
	cols = sorted(set(xs.tolist()))
	if not cols:
		return []
	clusters: list[list[int]] = []
	start = prev = cols[0]
	for col in cols[1:]:
		if col - prev > 6:
			clusters.append([start + x0, prev + x0])
			start = col
		prev = col
	clusters.append([start + x0, prev + x0])
	return clusters


def card_rect(receipt_path: Path | None, override: str | None) -> dict:
	if override:
		x, y, w, h = (int(float(v)) for v in override.split(","))
		return {"x": x, "y": y, "w": w, "h": h}
	if receipt_path and receipt_path.is_file():
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
		for case in receipt["visual"]["run1"]:
			if case.get("state") == "board" and case.get("width") == 1440:
				cards = case["candidate_landmarks"]["elements"]["cards"]
				rect = cards["HOD-104"]
				return {k: int(round(v)) for k, v in rect.items() if k in "xywh"}
	raise SystemExit("no card rect: pass --receipt or --rect x,y,w,h")


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--proto", type=Path, required=True)
	parser.add_argument("--old", type=Path, required=True)
	parser.add_argument("--new", type=Path, required=True, dest="new")
	parser.add_argument("--receipt", type=Path, default=None)
	parser.add_argument("--rect", default=None)
	parser.add_argument("--out", type=Path, default=None)
	args = parser.parse_args()

	rect = card_rect(args.receipt, args.rect)
	x0, y0 = rect["x"], rect["y"]
	x1, y1 = x0 + rect["w"], y0 + rect["h"]
	ty0 = y1 - TEND_BAND_PX

	proto = load_rgb(args.proto)
	old = load_rgb(args.old)
	new = load_rgb(args.new)

	result = {
		"caso": "board 1440x900, zona HOD-104 (rect prototipo)",
		"rect": rect,
		"tend_band": {"y0": ty0, "y1": y1, "height_px": TEND_BAND_PX},
		"umbral_max_rgb": THRESHOLD,
		"zona": {
			"old_vs_proto": over(old, proto, x0, x1, y0, y1),
			"new_vs_proto": over(new, proto, x0, x1, y0, y1),
			"old_vs_new": over(old, new, x0, x1, y0, y1),
		},
		"banda_tend": {
			"old_vs_proto": over(old, proto, x0, x1, ty0, y1),
			"new_vs_proto": over(new, proto, x0, x1, ty0, y1),
			"old_vs_new": over(old, new, x0, x1, ty0, y1),
		},
		"desglose_candado": {
			"pixeles_old_vs_new_zona": over(old, new, x0, x1, y0, y1),
			"resueltos_por_el_candado": set_count(old, proto, new, x0, x1, y0, y1, True, False),
			"anadidos_sobre_prototipo": set_count(old, proto, new, x0, x1, y0, y1, False, True),
			"delta_new_vs_proto_menos_old_vs_proto": over(new, proto, x0, x1, y0, y1)
			- over(old, proto, x0, x1, y0, y1),
		},
		"clusters_oscuro_banda_tend": {
			"prototipo": dark_clusters(proto, x0, x1, ty0, y1),
			"candidato_nuevo": dark_clusters(new, x0, x1, ty0, y1),
			"candidato_antiguo": dark_clusters(old, x0, x1, ty0, y1),
		},
		"fuentes": {
			"proto": str(args.proto),
			"old": str(args.old),
			"new": str(args.new),
		},
	}
	text = json.dumps(result, ensure_ascii=False, indent=2) + "\n"
	if args.out:
		args.out.write_text(text, encoding="utf-8")
	print(text)
	return 0


if __name__ == "__main__":
	sys.exit(main())
