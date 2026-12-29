#!/usr/bin/env python3
"""Rebuild and verify the embedded Backlog.md web bundle from pinned sources.

This script reconstructs the modified frontend served by `hodei-boards`
starting from the pinned Backlog.md oracle commit in `compat/oracle.lock`
and applying the versioned patch series in
`crates/hodei-boards/assets/web/patches/`.

It never mutates the oracle checkout and never edits minified JS directly.
Every run builds in a fresh temporary directory, normalizes `web/index.html`
to the root asset paths declared in `src/interfaces/web_assets.rs`, and
emits a deterministic JSON manifest comparing built bytes/SHA-256 against
the embedded assets.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ORACLE_LOCK = REPO_ROOT / "compat" / "oracle.lock"
DEFAULT_ASSETS_DIR = REPO_ROOT / "crates" / "hodei-boards" / "assets" / "web"
DEFAULT_PATCHES_DIR = DEFAULT_ASSETS_DIR / "patches"
DEFAULT_HODEI_ASSETS_DIR = REPO_ROOT / "crates" / "hodei-boards" / "assets" / "hodei"
DEFAULT_WEB_ASSETS_RS = (
    REPO_ROOT / "crates" / "hodei-boards" / "src" / "interfaces" / "web_assets.rs"
)

ORACLE_REF_JS = "chunk-x36h4g4n.js"
ORACLE_REF_JS_BYTES = 7376255
ORACLE_REF_JS_SHA256 = (
    "a02c93ca5bd89dfef35822e7de99f335b9a04c9c8eb342b7f1f9309e8467c788"
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> tuple[int, str]:
    data = path.read_bytes()
    return len(data), sha256_bytes(data)


def load_oracle_lock(lock_path: Path) -> dict[str, Any]:
    with lock_path.open("rb") as fh:
        data = tomllib.load(fh)
    snapshot = data["snapshot"]
    return {
        "upstream": snapshot["upstream"],
        "commit": snapshot["commit"],
        "package_version": snapshot["package_version"],
        "checkout": snapshot["checkout"],
    }


def resolve_oracle_dir(explicit: str | None, lock_checkout: str) -> Path:
    if explicit:
        path = Path(explicit).resolve()
        if not path.is_dir():
            raise SystemExit(f"error: oracle directory not found: {path}")
        return path

    # Try workspace root (2 levels above repo root when inside lab/worktrees/<id>,
    # or 1 level above repo root for a direct sibling checkout).
    candidates = [
        REPO_ROOT.parent / lock_checkout,
        REPO_ROOT.parent.parent / lock_checkout,
        REPO_ROOT.parent.parent.parent / lock_checkout,
    ]
    for candidate in candidates:
        if (candidate / ".git").exists() and (candidate / "node_modules").is_dir():
            return candidate.resolve()

    raise SystemExit(
        "error: could not locate oracle checkout with node_modules; "
        "pass --oracle <path>"
    )


def parse_web_assets_rs(rs_path: Path) -> dict[str, str]:
    text = rs_path.read_text(encoding="utf-8")
    routes: dict[str, str] = {}
    for const_name in ("APP_JS_PATH", "APP_CSS_PATH", "FAVICON_PATH"):
        match = re.search(
            rf'pub const {const_name}:\s*&str\s*=\s*"([^"]+)";', text
        )
        if not match:
            raise SystemExit(
                f"error: could not find {const_name} in {rs_path}"
            )
        routes[const_name] = match.group(1)
    return routes


def detect_bun_version(bun_bin: str) -> str:
    proc = subprocess.run(
        [bun_bin, "--version"],
        check=True,
        capture_output=True,
        text=True,
    )
    return proc.stdout.strip()


def list_patches(patches_dir: Path) -> list[Path]:
    if not patches_dir.is_dir():
        raise SystemExit(f"error: patches directory not found: {patches_dir}")
    patches = sorted(patches_dir.glob("*.patch"))
    if not patches:
        raise SystemExit(f"error: no *.patch files found in {patches_dir}")
    return patches


def find_single(directory: Path, pattern: str, label: str) -> Path:
    matches = sorted(directory.glob(pattern))
    if len(matches) != 1:
        names = [m.name for m in matches]
        raise SystemExit(
            f"error: expected exactly 1 {label} ({pattern}) in {directory}, found {names}"
        )
    return matches[0]


def normalize_index_html(
    raw_html: bytes,
    built_js: str,
    built_css: str,
    built_favicon: str,
    served_js: str,
    served_css: str,
    served_favicon: str,
) -> bytes:
    html = raw_html.decode("utf-8")
    replacements = [
        (f'href="../{built_favicon}"', f'href="{served_favicon}"'),
        (f'href="../{built_css}"', f'href="{served_css}"'),
        (f'src="../{built_js}"', f'src="{served_js}"'),
        (f'href="./{built_favicon}"', f'href="{served_favicon}"'),
        (f'href="./{built_css}"', f'href="{served_css}"'),
        (f'src="./{built_js}"', f'src="{served_js}"'),
        (f'href="/{built_favicon}"', f'href="{served_favicon}"'),
        (f'href="/{built_css}"', f'href="{served_css}"'),
        (f'src="/{built_js}"', f'src="{served_js}"'),
    ]
    for old, new in replacements:
        html = html.replace(old, new)
    return html.encode("utf-8")


def run_build(
    oracle_dir: Path,
    base_commit: str,
    package_version: str,
    patches: list[Path],
    bun_bin: str,
    routes: dict[str, str],
    assets_dir: Path,
    hodei_assets_dir: Path,
    write_assets: bool,
) -> dict[str, Any]:
    served_js = routes["APP_JS_PATH"]
    served_css = routes["APP_CSS_PATH"]
    served_favicon = routes["FAVICON_PATH"]
    served_js_name = served_js.lstrip("/")
    served_css_name = served_css.lstrip("/")
    served_favicon_name = served_favicon.lstrip("/")

    with tempfile.TemporaryDirectory(prefix="hodei-web-build-") as tmp_str:
        tmp = Path(tmp_str)
        src_dir = tmp / "src"
        out_dir = tmp / "out"
        src_dir.mkdir(parents=True, exist_ok=True)
        out_dir.mkdir(parents=True, exist_ok=True)

        # 1. Extract pinned base commit without touching the oracle checkout.
        archive = subprocess.Popen(
            ["git", "-C", str(oracle_dir), "archive", base_commit],
            stdout=subprocess.PIPE,
        )
        assert archive.stdout is not None
        extract = subprocess.run(
            ["tar", "-x", "-C", str(src_dir)],
            stdin=archive.stdout,
            check=True,
        )
        archive.stdout.close()
        if archive.wait() != 0 or extract.returncode != 0:
            raise SystemExit(
                f"error: failed to archive oracle commit {base_commit}"
            )

        # 2. Apply versioned patches strictly in sorted order.
        patch_entries: list[dict[str, Any]] = []
        for patch in patches:
            p_bytes, p_sha = sha256_file(patch)
            subprocess.run(
                ["git", "-C", str(src_dir), "apply", "--check", str(patch)],
                check=True,
            )
            subprocess.run(
                ["git", "-C", str(src_dir), "apply", str(patch)],
                check=True,
            )
            patch_entries.append(
                {
                    "bytes": p_bytes,
                    "file": patch.name,
                    "sha256": p_sha,
                }
            )

        # 3. Link read-only node_modules from oracle checkout and run offline build.
        os.symlink(oracle_dir / "node_modules", src_dir / "node_modules")
        env = os.environ.copy()
        env["BACKLOG_BUILD_OUTDIR"] = str(out_dir)
        env["BACKLOG_BUILD_VERSION"] = package_version
        subprocess.run(
            [bun_bin, "scripts/build.ts"],
            cwd=str(src_dir),
            env=env,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

        # 4. Inspect built web assets (cli.js is not part of the embedded browser bundle).
        built_js_path = find_single(out_dir, "chunk-*.js", "JS chunk")
        built_css_path = find_single(out_dir, "chunk-*.css", "CSS chunk")
        built_favicon_path = find_single(out_dir, "favicon-*.png", "favicon")
        built_index_path = out_dir / "web" / "index.html"
        if not built_index_path.is_file():
            raise SystemExit(
                f"error: missing built index.html at {built_index_path}"
            )

        normalized_index = normalize_index_html(
            built_index_path.read_bytes(),
            built_js_path.name,
            built_css_path.name,
            built_favicon_path.name,
            served_js,
            served_css,
            served_favicon,
        )

        if write_assets:
            (assets_dir / served_js_name).write_bytes(built_js_path.read_bytes())
            (assets_dir / served_css_name).write_bytes(built_css_path.read_bytes())
            (assets_dir / served_favicon_name).write_bytes(
                built_favicon_path.read_bytes()
            )
            (assets_dir / "index.html").write_bytes(normalized_index)

        built_map: list[tuple[str, str, bytes, str]] = [
            ("index.html", "web/index.html", normalized_index, "/"),
            (
                served_js_name,
                built_js_path.name,
                built_js_path.read_bytes(),
                served_js,
            ),
            (
                served_css_name,
                built_css_path.name,
                built_css_path.read_bytes(),
                served_css,
            ),
            (
                served_favicon_name,
                built_favicon_path.name,
                built_favicon_path.read_bytes(),
                served_favicon,
            ),
        ]

        assets_manifest: dict[str, dict[str, Any]] = {}
        all_match = True
        for served_name, built_name, built_data, route in built_map:
            b_bytes = len(built_data)
            b_sha = sha256_bytes(built_data)
            embedded_path = assets_dir / served_name
            e_bytes, e_sha = sha256_file(embedded_path)
            matched = (b_bytes == e_bytes) and (b_sha == e_sha)
            if not matched:
                all_match = False
            entry: dict[str, Any] = {
                "built_bytes": b_bytes,
                "built_name": built_name,
                "built_sha256": b_sha,
                "byte_identical": matched,
                "embedded_bytes": e_bytes,
                "embedded_sha256": e_sha,
                "route": route,
            }
            if served_name == served_js_name:
                entry["oracle_ref_bytes"] = ORACLE_REF_JS_BYTES
                entry["oracle_ref_delta_bytes"] = b_bytes - ORACLE_REF_JS_BYTES
                entry["oracle_ref_name"] = ORACLE_REF_JS
                entry["oracle_ref_sha256"] = ORACLE_REF_JS_SHA256
            assets_manifest[served_name] = entry

    separate_hodei: dict[str, dict[str, Any]] = {}
    if hodei_assets_dir.is_dir():
        for item in sorted(hodei_assets_dir.iterdir()):
            if item.is_file():
                s_bytes, s_sha = sha256_file(item)
                separate_hodei[item.name] = {
                    "bytes": s_bytes,
                    "sha256": s_sha,
                    "served_by": "src/interfaces/local_api.rs",
                }

    return {
        "all_match": all_match,
        "assets": assets_manifest,
        "bun_version": detect_bun_version(bun_bin),
        "oracle_base_commit": base_commit,
        "package_version": package_version,
        "patches": patch_entries,
        "patches_count": len(patch_entries),
        "schema": "hodei-boards/web-bundle-manifest@1",
        "separate_hodei_assets": separate_hodei,
        "served_routes": routes,
    }


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Rebuild and verify the embedded web bundle from pinned oracle sources."
    )
    parser.add_argument(
        "--oracle",
        help="Path to the read-only Backlog.md oracle checkout with node_modules.",
    )
    parser.add_argument(
        "--oracle-lock",
        type=Path,
        default=DEFAULT_ORACLE_LOCK,
        help="Path to compat/oracle.lock.",
    )
    parser.add_argument(
        "--patches-dir",
        type=Path,
        default=DEFAULT_PATCHES_DIR,
        help="Directory containing ordered *.patch files.",
    )
    parser.add_argument(
        "--assets-dir",
        type=Path,
        default=DEFAULT_ASSETS_DIR,
        help="Directory containing embedded web assets.",
    )
    parser.add_argument(
        "--hodei-assets-dir",
        type=Path,
        default=DEFAULT_HODEI_ASSETS_DIR,
        help="Directory containing separate Hodei auxiliary web assets.",
    )
    parser.add_argument(
        "--web-assets-rs",
        type=Path,
        default=DEFAULT_WEB_ASSETS_RS,
        help="Path to src/interfaces/web_assets.rs.",
    )
    parser.add_argument(
        "--bun",
        default="bun",
        help="Path to the bun executable (default: bun).",
    )
    parser.add_argument(
        "--out-manifest",
        help="Write the JSON manifest to this path (use '-' for stdout).",
    )
    parser.add_argument(
        "--write-assets",
        action="store_true",
        help="Overwrite embedded assets in --assets-dir with the rebuilt output.",
    )
    parser.add_argument(
        "--no-verify",
        action="store_true",
        help="Do not exit non-zero when built assets differ from embedded assets.",
    )
    args = parser.parse_args()

    lock = load_oracle_lock(args.oracle_lock)
    oracle_dir = resolve_oracle_dir(args.oracle, lock["checkout"])
    routes = parse_web_assets_rs(args.web_assets_rs)
    patches = list_patches(args.patches_dir)

    manifest = run_build(
        oracle_dir=oracle_dir,
        base_commit=lock["commit"],
        package_version=lock["package_version"],
        patches=patches,
        bun_bin=args.bun,
        routes=routes,
        assets_dir=args.assets_dir,
        hodei_assets_dir=args.hodei_assets_dir,
        write_assets=args.write_assets,
    )

    encoded = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
    if args.out_manifest == "-" or args.out_manifest is None:
        sys.stdout.write(encoded)
    else:
        out_path = Path(args.out_manifest)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(encoded, encoding="utf-8")

    if not args.no_verify and not manifest["all_match"]:
        sys.stderr.write(
            "error: rebuilt web assets do not match embedded assets byte-for-byte\n"
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
