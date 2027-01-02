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

HDB-437 splits the bundle per route: patch 0174 enables Bun code
splitting in the oracle web build and lazy-loads the non-landing route
components (plus the task panel and the workspace overview), so the
build emits many `chunk-*.js` files instead of one. The entry chunk
keeps the constant served name from `web_assets.rs` (`APP_JS_PATH`) and
every other chunk keeps its built name; `--write-assets` embeds all of
them, deletes stale chunk files, and regenerates the Rust chunk table
in `src/interfaces/web_chunks.rs`. The manifest also records the
initial-JS measurement per route (entry static closure plus the shared
chunks each lazy route imports) against the 2 MiB budget.

HDB-277 adds a license gate on top of the hash comparison: from the patched
sources it re-derives the exact JavaScript dependency graph (Bun metafile
of `src/web/main.tsx`) and rejects the bundle (exit 1) when the Backlog.md
MIT text, the full Geist OFL 1.1 text, or any transitive notice line is
missing from `assets/web/NOTICE.md`, `assets/web/Geist-OFL.txt` or the
built script's About section, or when a bundled package declares no
license at all. A package that declares a license but ships no license
text in the pinned artifact must say so explicitly in its notice line.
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
DEFAULT_WEB_CHUNKS_RS = (
    REPO_ROOT / "crates" / "hodei-boards" / "src" / "interfaces" / "web_chunks.rs"
)
JS_INITIAL_BUDGET_BYTES = 2 * 1024 * 1024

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


def entry_asset_name(index_html: bytes, suffix: str) -> str | None:
    """Basename of the asset with `suffix` referenced by the built shell."""
    text = index_html.decode("utf-8", errors="replace")
    for match in re.finditer(r'(?:src|href)="[^"]*/([^"/]+)"', text):
        if match.group(1).endswith(suffix):
            return match.group(1)
    return None


_STATIC_REF_RE = re.compile(r'(?:from|import)"\./([^"]+\.js)"')
_DYNAMIC_REF_RE = re.compile(r'import\("\./([^"]+\.js)"\)')


def measure_js_initial(
    chunks: dict[str, bytes], entry_name: str
) -> dict[str, Any]:
    """Initial JS per route from the built chunks' import graph (HDB-437).

    The entry static closure is what every route downloads first. Each
    lazy chunk reachable by a dynamic import from that closure adds its
    own static closure (minus files already in the entry closure): the
    union is the initial JS of a direct landing on that route. Bytes are
    decoded (on-disk) sizes, matching the probe's decoded-body metric.
    """

    def refs(name: str) -> tuple[list[str], list[str]]:
        text = chunks.get(name, b"").decode("utf-8", errors="replace")
        return _STATIC_REF_RE.findall(text), _DYNAMIC_REF_RE.findall(text)

    def closure(start: str) -> set[str]:
        seen: set[str] = set()
        stack = [start]
        while stack:
            current = stack.pop()
            if current in seen or current not in chunks:
                continue
            seen.add(current)
            stack.extend(refs(current)[0])
        return seen

    def total(names: set[str]) -> int:
        return sum(len(chunks[name]) for name in names)

    entry_closure = closure(entry_name)
    dynamic_targets: set[str] = set()
    for name in entry_closure:
        dynamic_targets.update(refs(name)[1])
    routes = []
    for target in sorted(dynamic_targets):
        if target not in chunks:
            continue
        target_closure = closure(target)
        routes.append(
            {
                "chunk": target,
                "closure_bytes": total(target_closure),
                "closure_files": len(target_closure),
                "initial_bytes": total(entry_closure | target_closure),
            }
        )
    routes.sort(key=lambda route: -route["initial_bytes"])
    entry_bytes = total(entry_closure)
    return {
        "budget_bytes": JS_INITIAL_BUDGET_BYTES,
        "entry_chunk": entry_name,
        "entry_initial_bytes": entry_bytes,
        "entry_initial_files": sorted(entry_closure),
        "entry_within_budget": entry_bytes <= JS_INITIAL_BUDGET_BYTES,
        "max_route_initial_bytes": max(
            (route["initial_bytes"] for route in routes), default=entry_bytes
        ),
        "routes": routes,
    }


def reachable_js_chunks(
    chunks: dict[str, bytes], entry_name: str
) -> set[str]:
    """Chunks the served web app can load from the entry (HDB-437).

    The split build also emits CLI-side chunks in the same outdir
    (server graph of `src/cli.ts`, including Bun's embedded file-list
    chunk with per-run etags). Those are not web assets: embedding
    them would serve dead bytes and break byte-for-byte rebuilds.
    """
    seen: set[str] = set()
    stack = [entry_name]
    while stack:
        current = stack.pop()
        if current in seen or current not in chunks:
            continue
        seen.add(current)
        text = chunks[current].decode("utf-8", errors="replace")
        stack.extend(_STATIC_REF_RE.findall(text))
        stack.extend(_DYNAMIC_REF_RE.findall(text))
    return seen


def render_web_chunks_rs(js_names: list[str], css_names: list[str]) -> str:
    """Rust tables embedding every non-entry chunk by served name."""

    def table(var: str, names: list[str]) -> list[str]:
        lines = [f"pub(crate) static {var}: &[(&str, &[u8])] = &["]
        for name in names:
            lines.append(
                f'    ("{name}", include_bytes!("../../assets/web/{name}")),'
            )
        lines.append("];")
        return lines

    lines = [
        "//! Generated by `scripts/rebuild_web_bundle.py --write-assets` (HDB-437).",
        "//! Do not edit by hand: rerun the rebuild after changing the web",
        "//! bundle. Every non-entry chunk of the split build, by served name;",
        "//! the entry JS/CSS keep their constant names in `web_assets.rs`.",
        "",
    ]
    lines.extend(table("WEB_JS_CHUNKS", js_names))
    lines.append("")
    lines.extend(table("WEB_CSS_CHUNKS", css_names))
    lines.append("")
    return "\n".join(lines)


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


NO_TEXT_SUFFIX = (
    " (declared in package.json; no license text shipped in the pinned package)"
)


def normalize_ws(text: str) -> str:
    return " ".join(text.split())


def license_expression(data: dict[str, Any]) -> str | None:
    declared = data.get("license") or data.get("licenses")
    if isinstance(declared, str) and declared.strip():
        return " ".join(declared.split())
    if isinstance(declared, list):
        parts = [
            item.get("type", "?") if isinstance(item, dict) else str(item)
            for item in declared
        ]
        return " OR ".join(parts) if parts else None
    if isinstance(declared, dict):
        return declared.get("type")
    return None


def license_evidence_file(pkg_dir: Path) -> Path | None:
    """First license-text evidence shipped by a package, if any."""
    if not pkg_dir.is_dir():
        return None
    for cand in sorted(pkg_dir.iterdir()):
        if cand.is_file() and re.match(r"(?i)^(licen[cs]e|copying)", cand.name):
            return cand
    dist = pkg_dir / "dist"
    if dist.is_dir():
        for cand in sorted(dist.iterdir()):
            if cand.is_file() and "LICENSE" in cand.name.upper():
                return cand
    readme = pkg_dir / "README.md"
    if readme.is_file() and re.search(
        r"(?im)^#{1,6}\s+license", readme.read_text(errors="replace")
    ):
        return readme
    return None


def package_author(data: dict[str, Any], evidence: Path | None) -> str:
    author = data.get("author")
    if isinstance(author, str) and author.strip():
        return " ".join(author.split())
    if isinstance(author, dict) and author.get("name"):
        return str(author["name"])
    if evidence is not None:
        for line in evidence.read_text(errors="replace").splitlines():
            if "copyright" in line.lower():
                return " ".join(line.split())
    return "unknown"


def notice_line(entry: dict[str, Any]) -> str:
    line = (
        f"- {entry['name']}@{entry['version']} \u2014 "
        f"{entry['license']} \u2014 {entry['author']}"
    )
    if entry["license_text"] is None:
        line += NO_TEXT_SUFFIX
    return line


def compute_js_graph(
    src_dir: Path, tmp: Path, bun_bin: str
) -> list[dict[str, Any]]:
    """Exact bundled packages from the Bun metafile of the patched web entry."""
    meta_out = tmp / "meta-out"
    meta_path = tmp / "meta.json"
    subprocess.run(
        [
            bun_bin,
            "build",
            "src/web/main.tsx",
            "--target",
            "browser",
            "--minify",
            f"--outdir={meta_out}",
            f"--metafile={meta_path}",
        ],
        cwd=str(src_dir),
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    metafile = json.loads(meta_path.read_text(encoding="utf-8"))
    # Key by concrete package directory: the same name may be bundled at
    # several versions (top-level plus nested copies, e.g. unist-util-visit).
    pkg_dirs: dict[tuple[str, str], Path] = {}
    for input_path in metafile.get("inputs", {}):
        marker = input_path.rfind("node_modules/")
        if marker < 0:
            continue
        rest = input_path[marker + len("node_modules/") :]
        parts = rest.split("/")
        if rest.startswith("@"):
            name = "/".join(parts[:2])
            segments = 2
        else:
            name = parts[0]
            segments = 1
        pkg_rel = input_path[: marker + len("node_modules/")] + "/".join(
            parts[:segments]
        )
        pkg_dirs[(name, pkg_rel)] = src_dir / pkg_rel
    entries: list[dict[str, Any]] = []
    for (name, _rel), pkg_dir in sorted(pkg_dirs.items()):
        data = json.loads((pkg_dir / "package.json").read_text(errors="replace"))
        evidence = license_evidence_file(pkg_dir)
        entries.append(
            {
                "name": name,
                "version": data.get("version"),
                "license": license_expression(data),
                "author": package_author(data, evidence),
                "license_text": evidence.name if evidence else None,
            }
        )
    by_name_version: dict[tuple[str, str], dict[str, Any]] = {}
    for entry in entries:
        by_name_version.setdefault((entry["name"], str(entry["version"])), entry)
    return [by_name_version[key] for key in sorted(by_name_version)]


def check_licenses(
    src_dir: Path,
    tmp: Path,
    bun_bin: str,
    assets_dir: Path,
    built_js: bytes,
    built_css: bytes,
) -> dict[str, Any]:
    """Reject missing or drifted license notices (HDB-277, AC2)."""
    errors: list[str] = []
    mit_oracle = (src_dir / "LICENSE").read_text(encoding="utf-8")
    ofl_oracle = (src_dir / "src" / "web" / "fonts" / "OFL.txt").read_bytes()

    notice_path = assets_dir / "NOTICE.md"
    if notice_path.is_file():
        notice_text = notice_path.read_text(encoding="utf-8")
    else:
        notice_text = ""
        errors.append(f"missing license notice file: {notice_path}")
    if normalize_ws(mit_oracle) not in normalize_ws(notice_text):
        errors.append(
            "NOTICE.md does not contain the full Backlog.md MIT text "
            "(oracle LICENSE)"
        )

    ofl_path = assets_dir / "Geist-OFL.txt"
    if not ofl_path.is_file():
        errors.append(f"missing Geist OFL text file: {ofl_path}")
    elif ofl_path.read_bytes() != ofl_oracle:
        errors.append(
            "Geist-OFL.txt differs byte-for-byte from the pinned oracle "
            "src/web/fonts/OFL.txt"
        )

    css_text = built_css.decode("utf-8", errors="replace")
    if ofl_oracle.decode("utf-8", errors="replace").strip() not in css_text:
        errors.append("built CSS does not embed the full Geist OFL text")
    if "/*! tailwindcss" not in css_text:
        errors.append("built CSS lost the preserved tailwindcss license comment")

    js_text = built_js.decode("utf-8", errors="replace")
    for marker in (
        "Copyright (c) 2025 Backlog.md",
        "Permission is hereby granted",
        "SIL OPEN FONT LICENSE Version 1.1",
        "OTHER DEALINGS IN THE FONT SOFTWARE",
    ):
        if marker not in js_text:
            errors.append(f"built JS About section missing marker: {marker}")

    # The About section must render exactly once per Settings component
    # (interactive settings and published snapshot settings); a duplicated
    # render would duplicate every data-testid on the page (HDB-277 fix).
    settings_path = src_dir / "src" / "web" / "components" / "Settings.tsx"
    settings_text = settings_path.read_text(encoding="utf-8")
    interactive_at = settings_text.find("const Settings = () => {")
    published_at = settings_text.find("function PublishedSettings(")
    if interactive_at < 0 or published_at < 0 or published_at <= interactive_at:
        errors.append("Settings.tsx: Settings/PublishedSettings markers not found")
    else:
        interactive_part = settings_text[interactive_at:published_at]
        published_part = settings_text[published_at:]
        for label, part in (
            ("Settings", interactive_part),
            ("PublishedSettings", published_part),
        ):
            renders = part.count("<LegalSection />")
            if renders != 1:
                errors.append(
                    f"Settings.tsx: {label} renders <LegalSection /> "
                    f"{renders} time(s), expected exactly 1"
                )

    graph = compute_js_graph(src_dir, tmp, bun_bin)
    for entry in graph:
        if not entry["license"]:
            errors.append(
                f"bundled package declares no license: {entry['name']}"
            )
            continue
        line = notice_line(entry)
        if line not in notice_text:
            errors.append(f"NOTICE.md missing transitive notice: {line}")
        if line not in js_text:
            errors.append(
                f"built JS About section missing transitive notice: {line}"
            )

    return {
        "ok": not errors,
        "errors": errors,
        "backlog_mit_bytes": len(mit_oracle.encode("utf-8")),
        "backlog_mit_sha256": sha256_bytes(mit_oracle.encode("utf-8")),
        "geist_ofl_bytes": len(ofl_oracle),
        "geist_ofl_sha256": sha256_bytes(ofl_oracle),
        "js_packages": graph,
        "js_packages_count": len(graph),
        "js_packages_without_text": [
            e["name"] for e in graph if e["license_text"] is None
        ],
    }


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
    web_chunks_rs: Path,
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
        # HDB-437: the split build emits many chunks; the shell references
        # the entry JS/CSS, every other chunk keeps its built name.
        built_index_path = out_dir / "web" / "index.html"
        if not built_index_path.is_file():
            raise SystemExit(
                f"error: missing built index.html at {built_index_path}"
            )
        raw_index = built_index_path.read_bytes()
        built_js_paths = sorted(out_dir.glob("chunk-*.js"))
        if not built_js_paths:
            raise SystemExit(f"error: no JS chunks in {out_dir}")
        built_css_paths = sorted(out_dir.glob("chunk-*.css"))
        if not built_css_paths:
            raise SystemExit(f"error: no CSS chunks in {out_dir}")
        entry_js_name = entry_asset_name(raw_index, ".js") or built_js_paths[0].name
        entry_css_name = entry_asset_name(raw_index, ".css") or built_css_paths[0].name
        built_js_path = out_dir / entry_js_name
        built_css_path = out_dir / entry_css_name
        if not built_js_path.is_file() or not built_css_path.is_file():
            raise SystemExit("error: built shell entry assets not found in output")
        built_favicon_path = find_single(out_dir, "favicon-*.png", "favicon")

        normalized_index = normalize_index_html(
            raw_index,
            built_js_path.name,
            built_css_path.name,
            built_favicon_path.name,
            served_js,
            served_css,
            served_favicon,
        )

        # Only chunks reachable from the web entry are embedded assets;
        # CLI-side split artifacts in the same outdir are not served.
        all_chunk_bytes = {p.name: p.read_bytes() for p in built_js_paths}
        reachable = reachable_js_chunks(all_chunk_bytes, entry_js_name)
        embedded_js_paths = [p for p in built_js_paths if p.name in reachable]
        served_js_extra = [
            p.name for p in embedded_js_paths if p.name != entry_js_name
        ]
        served_css_extra = [p.name for p in built_css_paths if p.name != entry_css_name]
        served_chunk_names = {
            served_js_name,
            served_css_name,
            served_favicon_name,
            *served_js_extra,
            *served_css_extra,
        }

        # Bun's split HTML build emits CSS for lazy route groups (e.g.
        # the markdown editor stylesheet) as separate chunk files that
        # no script tag loads; link every extra CSS chunk from the
        # shell, as the pre-split single stylesheet did (HDB-437).
        if served_css_extra:
            extra_links = "".join(
                f'<link rel="stylesheet" href="/{name}">' for name in served_css_extra
            )
            normalized_index = normalized_index.replace(
                b"</head>", extra_links.encode("utf-8") + b"</head>", 1
            )

        if write_assets:
            (assets_dir / served_js_name).write_bytes(built_js_path.read_bytes())
            for extra in embedded_js_paths:
                if extra.name != entry_js_name:
                    (assets_dir / extra.name).write_bytes(extra.read_bytes())
            (assets_dir / served_css_name).write_bytes(built_css_path.read_bytes())
            for extra in built_css_paths:
                if extra.name != entry_css_name:
                    (assets_dir / extra.name).write_bytes(extra.read_bytes())
            (assets_dir / served_favicon_name).write_bytes(
                built_favicon_path.read_bytes()
            )
            (assets_dir / "index.html").write_bytes(normalized_index)
            for stale in sorted(assets_dir.glob("chunk-*.js")) + sorted(
                assets_dir.glob("chunk-*.css")
            ):
                if stale.name not in served_chunk_names:
                    stale.unlink()
            web_chunks_rs.write_text(
                render_web_chunks_rs(served_js_extra, served_css_extra),
                encoding="utf-8",
            )

        # NOTICE.md is an embedded asset served at /legal/NOTICE-web.md
        # (HDB-322 goldfish correction): register its SHA-256 in the
        # manifest like the built assets, built from itself.
        notice_path = assets_dir / "NOTICE.md"
        notice_data = notice_path.read_bytes() if notice_path.is_file() else None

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
        for extra in embedded_js_paths:
            if extra.name != entry_js_name:
                built_map.append(
                    (extra.name, extra.name, extra.read_bytes(), f"/{extra.name}")
                )
        for extra in built_css_paths:
            if extra.name != entry_css_name:
                built_map.append(
                    (extra.name, extra.name, extra.read_bytes(), f"/{extra.name}")
                )
        if notice_data is not None:
            built_map.append(
                ("NOTICE.md", "NOTICE.md", notice_data, "/legal/NOTICE-web.md")
            )

        # The license markers may live in any chunk of the split build;
        # search the concatenation in deterministic (sorted-name) order.
        built_js_bytes = b"".join(p.read_bytes() for p in embedded_js_paths)
        built_css_bytes = built_css_path.read_bytes()
        licenses = check_licenses(
            src_dir, tmp, bun_bin, assets_dir, built_js_bytes, built_css_bytes
        )
        js_initial = measure_js_initial(
            {p.name: all_chunk_bytes[p.name] for p in embedded_js_paths}, entry_js_name
        )

        assets_manifest: dict[str, dict[str, Any]] = {}
        all_match = True
        for served_name, built_name, built_data, route in built_map:
            b_bytes = len(built_data)
            b_sha = sha256_bytes(built_data)
            embedded_path = assets_dir / served_name
            if embedded_path.is_file():
                e_bytes, e_sha = sha256_file(embedded_path)
            else:
                e_bytes, e_sha = 0, ""
            matched = embedded_path.is_file() and (b_bytes == e_bytes) and (b_sha == e_sha)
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

        # Embedded chunk files the build no longer emits are drift too:
        # they would be served (or exported) without a manifest entry.
        embedded_orphans = sorted(
            item.name
            for item in list(assets_dir.glob("chunk-*.js"))
            + list(assets_dir.glob("chunk-*.css"))
            if item.name not in served_chunk_names
        )
        if embedded_orphans:
            all_match = False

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
        "embedded_orphans": embedded_orphans,
        "js_initial": js_initial,
        "licenses": licenses,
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
        "--web-chunks-rs",
        type=Path,
        default=DEFAULT_WEB_CHUNKS_RS,
        help="Path to the generated src/interfaces/web_chunks.rs table.",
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
        web_chunks_rs=args.web_chunks_rs,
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
    if not args.no_verify and not manifest["licenses"]["ok"]:
        for error in manifest["licenses"]["errors"]:
            sys.stderr.write(f"error: license gate: {error}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
