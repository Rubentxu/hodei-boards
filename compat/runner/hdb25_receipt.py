#!/usr/bin/env python3
"""HDB-25 receipt: differential board/browser export evidence.

Runs the pinned oracle and the candidate over independent copies of
`compat/fixtures/hdb25-export`, compares channels, exported files and
the static site (snapshot semantically, bundle assets and shell by
bytes), and drives the exported site in a headless browser without any
server. Writes `compat/evidence/hdb-25/receipt.json`.

Usage: python3 compat/runner/hdb25_receipt.py --candidate-bin <path>
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
FIXTURE = REPO / "compat" / "fixtures" / "hdb25-export"
EVIDENCE = REPO / "compat" / "evidence" / "hdb-25" / "receipt.json"

CASES = []


def case(case_id, ac, title):
    def wrap(fn):
        CASES.append({"id": case_id, "ac": ac, "title": title, "fn": fn})
        return fn

    return wrap


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def normalize_text(text, root, versions=()):
    text = text.replace(str(root), "{ROOT}")
    text = re.sub(r"Generated on: [^\n]*", "Generated on: {TS}", text)
    for version in versions:
        if version:
            text = text.replace(version, "{V}")
    return text


def normalize_bytes(data, root, versions=()):
    return normalize_text(data.decode("utf-8", "replace"), root, versions).encode()


def run_bin(binary, cwd, args, stdin_text=None, env_extra=None):
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.pop("HODEI_BOARDS_WORKSPACE_FILE", None)
    if env_extra:
        env.update(env_extra)
    proc = subprocess.run(
        [str(binary), *args],
        cwd=str(cwd),
        env=env,
        input=stdin_text,
        capture_output=True,
        text=True,
        timeout=60,
    )
    return proc.returncode, proc.stdout, proc.stderr


class Ctx:
    def __init__(self, oracle, candidate):
        self.oracle = Path(oracle)
        self.candidate = Path(candidate)
        self.oracle_version = self._version(self.oracle, oracle=True)
        self.candidate_version = self._version(self.candidate, oracle=False)
        self.tmp = Path(tempfile.mkdtemp(prefix="hdb25-receipt-"))
        self.counter = 0

    @staticmethod
    def _version(binary, oracle):
        out = subprocess.run([str(binary), "--version"], capture_output=True, text=True).stdout
        if oracle:
            return out.strip().split()[0]
        parts = out.strip().split()
        return parts[1] if len(parts) > 1 else out.strip()

    def fresh(self, label):
        self.counter += 1
        dest = self.tmp / f"{self.counter:02d}-{label}"
        shutil.copytree(FIXTURE, dest)
        return dest

    def versions(self):
        return (self.oracle_version, self.candidate_version)


def compare_run(ctx, oracle_root, cand_root, oracle_run, cand_run, versions=()):
    """Compares exit/stdout/stderr channels; returns list of diffs."""
    diffs = []
    o_exit, o_out, o_err = oracle_run
    c_exit, c_out, c_err = cand_run
    if o_exit != c_exit:
        diffs.append(f"exit oracle={o_exit} candidate={c_exit}")
    o_out_n = normalize_text(o_out, oracle_root, versions)
    c_out_n = normalize_text(c_out, cand_root, versions)
    if o_out_n != c_out_n:
        diffs.append(f"stdout differs\n--- oracle ---\n{o_out_n}\n--- candidate ---\n{c_out_n}")
    o_err_n = normalize_text(o_err, oracle_root, versions)
    c_err_n = normalize_text(c_err, cand_root, versions)
    if o_err_n != c_err_n:
        diffs.append(f"stderr differs\n--- oracle ---\n{o_err_n[:2000]}\n--- candidate ---\n{c_err_n[:2000]}")
    return diffs


def snapshot_of(site_dir):
    html = (Path(site_dir) / "index.html").read_text()
    match = re.search(r'id="backlog-snapshot">(.*?)</script>', html, re.S)
    if not match:
        return None, html
    return json.loads(match.group(1)), html


def board_file_case(ctx, label, args, stdin_text=None, setup=None, out_name="out.md", cwd_sub=None):
    """Runs board export on both copies and byte-compares the output file."""
    roots = {}
    runs = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"{label}-{tag}")
        if setup:
            setup(root)
        cwd = root / cwd_sub if cwd_sub else root
        runs[tag] = run_bin(binary, cwd, ["board", "export", *args], stdin_text=stdin_text)
        roots[tag] = root
    diffs = compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])
    oracle_file = roots["oracle"] / out_name
    cand_file = roots["candidate"] / out_name
    if oracle_file.exists() != cand_file.exists():
        diffs.append(f"output existence oracle={oracle_file.exists()} candidate={cand_file.exists()}")
    elif oracle_file.exists():
        o_bytes = normalize_bytes(oracle_file.read_bytes(), roots["oracle"], ctx.versions())
        c_bytes = normalize_bytes(cand_file.read_bytes(), roots["candidate"], ctx.versions())
        if o_bytes != c_bytes:
            diffs.append(
                "output bytes differ\n--- oracle ---\n"
                + o_bytes.decode()
                + "\n--- candidate ---\n"
                + c_bytes.decode()
            )
    return diffs


def no_setup(_root):
    pass


@case("B1", "AC1", "board export to file reproduces oracle bytes (rich cells, subtask grouping)")
def b1(ctx):
    return board_file_case(ctx, "b1", ["out.md", "--force"])


@case("B2", "AC1", "board export default filename Backlog.md")
def b2(ctx):
    return board_file_case(ctx, "b2", ["--force"], out_name="Backlog.md")


@case("B3", "AC1", "existing file, pipe answer n cancels and leaves file untouched")
def b3(ctx):
    def setup(root):
        (root / "out.md").write_text("KEEPME\n")

    return board_file_case(ctx, "b3", ["out.md"], stdin_text="n\n", setup=setup)


@case("B4", "AC1", "existing file, pipe answer y overwrites")
def b4(ctx):
    def setup(root):
        (root / "out.md").write_text("KEEPME\n")

    return board_file_case(ctx, "b4", ["out.md"], stdin_text="y\n", setup=setup)


@case("B5", "AC1", "existing file, empty-line answer cancels")
def b5(ctx):
    def setup(root):
        (root / "out.md").write_text("KEEPME\n")

    return board_file_case(ctx, "b5", ["out.md"], stdin_text="\n", setup=setup)


@case("B6", "AC1", "existing file, EOF on stdin cancels silently")
def b6(ctx):
    def setup(root):
        (root / "out.md").write_text("KEEPME\n")

    return board_file_case(ctx, "b6", ["out.md"], stdin_text="", setup=setup)


@case("B7", "AC1", "--force overwrites without prompting")
def b7(ctx):
    def setup(root):
        (root / "out.md").write_text("KEEPME\n")

    return board_file_case(ctx, "b7", ["out.md", "--force"], stdin_text="", setup=setup)


@case("B8", "AC1", "nested output path creates parent directories")
def b8(ctx):
    return board_file_case(
        ctx, "b8", ["deep/nested/board.md", "--force"], out_name="deep/nested/board.md"
    )


def readme_case(ctx, label, readme_text, extra_args, cwd_sub=None):
    roots = {}
    runs = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"{label}-{tag}")
        target_dir = root / cwd_sub if cwd_sub else root
        target_dir.mkdir(parents=True, exist_ok=True)
        if readme_text is not None:
            (target_dir / "README.md").write_text(readme_text)
        runs[tag] = run_bin(binary, target_dir, ["board", "export", "--readme", *extra_args])
        roots[tag] = root
    diffs = compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])
    oracle_readme = (roots["oracle"] / cwd_sub if cwd_sub else roots["oracle"]) / "README.md"
    cand_readme = (roots["candidate"] / cwd_sub if cwd_sub else roots["candidate"]) / "README.md"
    if oracle_readme.exists() != cand_readme.exists():
        diffs.append("README existence differs")
    elif oracle_readme.exists():
        versions = ctx.versions() if "--export-version" not in " ".join(extra_args) else ()
        o_bytes = normalize_bytes(oracle_readme.read_bytes(), roots["oracle"], versions)
        c_bytes = normalize_bytes(cand_readme.read_bytes(), roots["candidate"], versions)
        if o_bytes != c_bytes:
            diffs.append(
                "README bytes differ\n--- oracle ---\n"
                + o_bytes.decode()
                + "\n--- candidate ---\n"
                + c_bytes.decode()
            )
    return diffs


MARKED = (
    "# Proj\n\nBefore text.\n\n<!-- BOARD_START -->\n\nOLD BOARD\n\n"
    "<!-- BOARD_END -->\n\nAfter text.\n\n## License\n\nMIT\n"
)


@case("B9", "AC1", "README markers replaced, foreign text preserved, explicit version")
def b9(ctx):
    return readme_case(ctx, "b9", MARKED, ["--export-version", "9.9"])


@case("B10", "AC1", "README without markers inserts before License (explicit version)")
def b10(ctx):
    return readme_case(ctx, "b10", "# Proj\n\nIntro.\n\n## License\n\nMIT\n", ["--export-version", "9.9"])


@case("B11", "AC1", "README without markers or License appends at end (explicit version)")
def b11(ctx):
    return readme_case(ctx, "b11", "# Proj\n\nIntro only.\n", ["--export-version", "9.9"])


@case("B12", "AC1", "README created when missing (explicit version)")
def b12(ctx):
    return readme_case(ctx, "b12", None, ["--export-version", "9.9"])


@case("B13", "AC1", "README default version labels the section (version-normalized compare)")
def b13(ctx):
    return readme_case(ctx, "b13", MARKED, [])


@case("B14", "AC1", "README resolves in the process working directory (subdir)")
def b14(ctx):
    return readme_case(ctx, "b14", "# Sub readme\n", ["--export-version", "9.9"], cwd_sub="sub")


@case("B15", "AC1/AC5", "empty project board export (no tasks)")
def b15(ctx):
    def setup(root):
        for path in (root / "backlog" / "tasks").glob("*.md"):
            path.unlink()

    return board_file_case(ctx, "b15", ["out.md", "--force"], setup=setup)


@case("B16", "AC1/AC5", "config without statuses exports the no-statuses document")
def b16(ctx):
    def setup(root):
        cfg = root / "backlog" / "config.yml"
        text = cfg.read_text().replace('statuses: ["To Do", "In Progress", "Done"]', "statuses: []")
        cfg.write_text(text)
        for path in (root / "backlog" / "tasks").glob("*.md"):
            path.unlink()

    return board_file_case(ctx, "b16", ["out.md", "--force"], setup=setup)


@case("B17", "AC1", "pipe-mode board view prints the export document")
def b17(ctx):
    roots = {}
    runs = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"b17-{tag}")
        runs[tag] = run_bin(binary, root, ["board"])
        roots[tag] = root
    return compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])


@case("B18", "AC1", "Commander-style option errors for board export")
def b18(ctx):
    diffs = []
    scenarios = [
        ["board", "export", "--bogus"],
        ["board", "export", "-x"],
        ["board", "export", "--export-version"],
        ["board", "export", "a.md", "b.md"],
        ["board", "export", "a.md", "--force=true"],
    ]
    for args in scenarios:
        roots = {}
        runs = {}
        for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
            root = ctx.fresh("b18-" + tag)
            runs[tag] = run_bin(binary, root, args, stdin_text="")
            roots[tag] = root
        diffs += [f"{args}: {d}" for d in compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])]
    return diffs


def site_files(site_dir):
    site_dir = Path(site_dir)
    if not site_dir.exists():
        return []
    return sorted(
        str(p.relative_to(site_dir))
        for p in site_dir.rglob("*")
        if p.is_file()
    )


def compare_sites(ctx, oracle_site, cand_site):
    """Compares exported sites: file list, bundle bytes, shell bytes
    after version substitution, snapshot semantics, manifest content."""
    diffs = []
    o_files = site_files(oracle_site)
    c_files = site_files(cand_site)
    if o_files != c_files:
        diffs.append(f"site files oracle={o_files} candidate={c_files}")
        return diffs
    for name in o_files:
        o_path = Path(oracle_site) / name
        c_path = Path(cand_site) / name
        if name == "index.html":
            o_bytes = normalize_bytes(o_path.read_bytes(), oracle_site, ctx.versions())
            c_bytes = normalize_bytes(c_path.read_bytes(), cand_site, ctx.versions())
            if o_bytes != c_bytes:
                diffs.append("index.html differs after version normalization")
            o_snap, _ = snapshot_of(oracle_site)
            c_snap, _ = snapshot_of(cand_site)
            if o_snap is not None and c_snap is not None:
                o_snap["version"] = c_snap["version"] = "X"
                if o_snap != c_snap:
                    diffs.append("snapshot JSON differs semantically")
                    for key in sorted(set(o_snap) | set(c_snap)):
                        if o_snap.get(key) != c_snap.get(key):
                            diffs.append(f"snapshot key {key} differs")
                            if isinstance(o_snap.get(key), list):
                                for a, b in zip(o_snap[key], c_snap.get(key, [])):
                                    if a != b:
                                        diffs.append(f" oracle item: {json.dumps(a)[:500]}")
                                        diffs.append(f" cand item:   {json.dumps(b)[:500]}")
                                        break
        elif name == ".backlog-export-assets.json":
            if json.loads(o_path.read_text()) != json.loads(c_path.read_text()):
                diffs.append("asset manifest differs")
        else:
            if o_path.read_bytes() != c_path.read_bytes():
                diffs.append(f"asset {name} differs by bytes")
    return diffs


def browser_case(ctx, label, args, site_name="site"):
    roots = {}
    runs = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"{label}-{tag}")
        runs[tag] = run_bin(binary, root, ["browser", "export", site_name, *args])
        roots[tag] = root
    diffs = compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])
    diffs += compare_sites(ctx, roots["oracle"] / site_name, roots["candidate"] / site_name)
    return diffs


@case("R1", "AC2/AC4/AC5", "full browser export: snapshot, shell and assets")
def r1(ctx):
    return browser_case(ctx, "r1", [])


@case("R2", "AC2", "browser export --tasks only")
def r2(ctx):
    return browser_case(ctx, "r2", ["--tasks"])


@case("R3", "AC2", "browser export --docs only")
def r3(ctx):
    return browser_case(ctx, "r3", ["--docs"])


@case("R4", "AC2", "browser export --decisions only (decisionStatuses published)")
def r4(ctx):
    return browser_case(ctx, "r4", ["--decisions"])


@case("R5", "AC2", "browser export --milestones only")
def r5(ctx):
    return browser_case(ctx, "r5", ["--milestones"])


@case("R6", "AC2", "browser export --tasks --milestones")
def r6(ctx):
    return browser_case(ctx, "r6", ["--tasks", "--milestones"])


def error_line(stderr):
    match = re.search(r"^error: .*$", stderr, re.M)
    return match.group(0) if match else stderr.strip().splitlines()[-1] if stderr.strip() else ""


@case("R7", "AC2", "foreign index.html in destination is refused untouched")
def r7(ctx):
    diffs = []
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"r7-{tag}")
        site = root / "site"
        site.mkdir()
        (site / "index.html").write_text("<html>mine</html>\n")
        code, out, err = run_bin(binary, root, ["browser", "export", "site"])
        if code != 1:
            diffs.append(f"{tag} exit={code}")
        expected = f"The destination already contains an index.html outside a Backlog.md export: {site}/index.html"
        if expected not in err.replace(str(root), "{ROOT}") and "{ROOT}/site/index.html" not in err:
            if "outside a Backlog.md export" not in err:
                diffs.append(f"{tag} missing expected error: {error_line(err)[:300]}")
        if (site / "index.html").read_text() != "<html>mine</html>\n":
            diffs.append(f"{tag} modified foreign index.html")
    return diffs


@case("R8", "AC2/AC5", "re-export prunes stale attachments and manifest")
def r8(ctx):
    diffs = []

    def flow(binary, root):
        code1, _, _ = run_bin(binary, root, ["browser", "export", "site"])
        doc = next((root / "backlog" / "docs").glob("doc-1*.md"))
        original = doc.read_text()
        head = original.split("---", 2)
        body = "---\n---\n\n# API Guide\n\nNo attachments anymore.\n" if len(head) < 3 else f"---{head[1]}---\n\n# API Guide\n\nNo attachments anymore.\n"
        doc.write_text(body)
        code2, out2, err2 = run_bin(binary, root, ["browser", "export", "site"])
        return code1, code2, out2, err2

    results = {}
    roots = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"r8-{tag}")
        results[tag] = flow(binary, root)
        roots[tag] = root
    if results["oracle"][:2] != results["candidate"][:2]:
        diffs.append(f"exit codes oracle={results['oracle'][:2]} candidate={results['candidate'][:2]}")
    diffs += compare_sites(ctx, roots["oracle"] / "site", roots["candidate"] / "site")
    return diffs


@case("R9", "AC2", "unowned existing site asset refuses overwrite")
def r9(ctx):
    diffs = []
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"r9-{tag}")
        site = root / "site" / "assets"
        site.mkdir(parents=True)
        (site / "note.png").write_bytes(b"MINE")
        code, out, err = run_bin(binary, root, ["browser", "export", "site"])
        if code != 1 or "Cannot overwrite an existing site asset" not in err:
            diffs.append(f"{tag} exit={code} error={error_line(err)[:300]}")
        if (site / "note.png").read_bytes() != b"MINE":
            diffs.append(f"{tag} overwrote foreign asset")
    return diffs


@case("R10", "AC2", "nested output directory is created")
def r10(ctx):
    return browser_case(ctx, "r10", [], site_name="deep/nested/site")


@case("R11", "AC6", "browser export --file refuses the workspace form (before and after)")
def r11(ctx):
    diffs = []
    scenarios = [
        ["browser", "--file", "ws.yml", "export", "site"],
        ["browser", "export", "site", "--file", "ws.yml"],
    ]
    for args in scenarios:
        for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
            root = ctx.fresh("r11-" + tag)
            code, out, err = run_bin(binary, root, args)
            if code != 1 or "Browser export uses one project" not in err:
                diffs.append(f"{args} {tag} exit={code} error={error_line(err)[:200]}")
            if (root / "site").exists():
                diffs.append(f"{args} {tag} created site")
    return diffs


@case("R12", "AC2", "browser export argument errors")
def r12(ctx):
    diffs = []
    scenarios = [
        (["browser", "export", "site", "--bogus"], "unknown option '--bogus'"),
        (["browser", "export"], "missing required argument 'directory'"),
        (["browser", "export", "s1", "s2"], "too many arguments"),
        (["browser", "export", "site", "--tasks=true"], "unknown option '--tasks=true'"),
    ]
    for args, needle in scenarios:
        for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
            root = ctx.fresh("r12-" + tag)
            code, out, err = run_bin(binary, root, args)
            if code != 1 or needle not in err:
                diffs.append(f"{args} {tag} exit={code} error={error_line(err)[:200]}")
    return diffs


def make_duplicate(root):
    task = next((root / "backlog" / "tasks").glob("task-2 -*.md"))
    shutil.copy(task, root / "backlog" / "tasks" / "task-2-duplicate.md")


@case("B19", "AC1/AC6", "duplicate task IDs block board export before writing")
def b19(ctx):
    return board_file_case(ctx, "b19", ["out.md", "--force"], setup=make_duplicate)


@case("R13", "AC2/AC6", "duplicate task IDs block --tasks browser export, not --docs")
def r13(ctx):
    diffs = []
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.fresh(f"r13-{tag}")
        make_duplicate(root)
        code, out, err = run_bin(binary, root, ["browser", "export", "site", "--tasks"])
        if code != 1 or "duplicate task ID" not in err:
            diffs.append(f"{tag} tasks exit={code} error={error_line(err)[:200]}")
        if (root / "site").exists():
            diffs.append(f"{tag} created site despite duplicates")
        code2, out2, err2 = run_bin(binary, root, ["browser", "export", "site-docs", "--docs"])
        if code2 != 0:
            diffs.append(f"{tag} docs exit={code2} error={error_line(err2)[:200]}")
    return diffs


def git_template(ctx):
    template = ctx.tmp / "git-template"
    if template.exists():
        return template
    shutil.copytree(FIXTURE, template)
    cfg = template / "backlog" / "config.yml"
    text = cfg.read_text().replace("filesystem_only: true", "filesystem_only: false")
    text = text.replace("check_active_branches: false", "check_active_branches: true")
    cfg.write_text(text)

    def git(*args):
        subprocess.run(["git", *args], cwd=template, capture_output=True, text=True, check=True)

    git("init", "-q")
    git("config", "user.email", "probe@example.com")
    git("config", "user.name", "Probe")
    git("add", "backlog")
    git("commit", "-qm", "chore: base fixture")
    git("checkout", "-q", "-b", "feature")
    beta = next((template / "backlog" / "tasks").glob("task-3 -*.md")).read_text()
    branch_task = (
        beta.replace("id: TASK-3", "id: TASK-9")
        .replace("title: Beta task", "title: Branch only task")
        .replace("status: Done", "status: To Do")
    )
    (template / "backlog" / "tasks" / "task-9 - Branch-only-task.md").write_text(branch_task)
    git("add", "backlog")
    git("commit", "-qm", "feat: branch task")
    git("checkout", "-q", "main")
    return template


@case("B20", "AC1", "cross-branch board export resolves branch tasks (Git fixture)")
def b20(ctx):
    template = git_template(ctx)
    diffs = []
    roots = {}
    runs = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.tmp / f"b20-{tag}"
        shutil.copytree(template, root)
        runs[tag] = run_bin(binary, root, ["board", "export", "out.md", "--force"], stdin_text="")
        roots[tag] = root
    diffs += compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])
    o_bytes = normalize_bytes((roots["oracle"] / "out.md").read_bytes(), roots["oracle"], ctx.versions())
    c_bytes = normalize_bytes((roots["candidate"] / "out.md").read_bytes(), roots["candidate"], ctx.versions())
    if o_bytes != c_bytes:
        diffs.append("cross-branch board bytes differ\n--- oracle ---\n" + o_bytes.decode() + "\n--- candidate ---\n" + c_bytes.decode())
    return diffs


@case("R14", "AC2", "browser export excludes cross-branch tasks (Git fixture)")
def r14(ctx):
    template = git_template(ctx)
    roots = {}
    runs = {}
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.tmp / f"r14-{tag}"
        shutil.copytree(template, root)
        runs[tag] = run_bin(binary, root, ["browser", "export", "site", "--tasks"])
        roots[tag] = root
    diffs = compare_run(ctx, roots["oracle"], roots["candidate"], runs["oracle"], runs["candidate"])
    diffs += compare_sites(ctx, roots["oracle"] / "site", roots["candidate"] / "site")
    return diffs


def workspace_template(ctx):
    ws = ctx.tmp / "ws-template"
    ws.mkdir(parents=True, exist_ok=True)
    shutil.copytree(FIXTURE, ws / "projA")
    (ws / "backlog-workspace.yml").write_text("projects:\n  projA:\n    path: ./projA\n")
    return ws


@case("W1", "AC6", "workspace root refuses both exports; selected project exports into itself")
def w1(ctx):
    template = workspace_template(ctx)
    diffs = []
    selection = "Choose a project with --workspace-project"
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.tmp / f"w1-{tag}"
        shutil.copytree(template, root)
        code, out, err = run_bin(binary, root, ["board", "export", "out.md", "--force"], stdin_text="")
        if code != 1 or selection not in err:
            diffs.append(f"{tag} board root exit={code} err={error_line(err)[:200]} out={out[:120]}")
        code, out, err = run_bin(binary, root, ["browser", "export", "site"])
        if code != 1 or selection not in err:
            diffs.append(f"{tag} browser root exit={code} err={error_line(err)[:200]}")
        code, out, err = run_bin(binary, root, ["--workspace-project", "projA", "board", "export", "out.md", "--force"], stdin_text="")
        if code != 0 or not (root / "projA" / "out.md").exists():
            diffs.append(f"{tag} board wsproj exit={code} err={error_line(err)[:200]}")
        code, out, err = run_bin(binary, root, ["--workspace-project", "projA", "browser", "export", "site"])
        if code != 0 or not (root / "projA" / "site" / "index.html").exists():
            diffs.append(f"{tag} browser wsproj exit={code} err={error_line(err)[:200]}")
        code, out, err = run_bin(binary, root, ["browser", "export", "site2", "--file", "backlog-workspace.yml"])
        if code != 1 or "Browser export uses one project" not in err:
            diffs.append(f"{tag} browser --file exit={code} err={error_line(err)[:200]}")
    # Byte-compare the selected-project board exports.
    o_bytes = normalize_bytes((ctx.tmp / "w1-oracle" / "projA" / "out.md").read_bytes(), ctx.tmp / "w1-oracle", ctx.versions())
    c_bytes = normalize_bytes((ctx.tmp / "w1-candidate" / "projA" / "out.md").read_bytes(), ctx.tmp / "w1-candidate", ctx.versions())
    if o_bytes != c_bytes:
        diffs.append("workspace-selected board bytes differ")
    diffs += compare_sites(ctx, ctx.tmp / "w1-oracle" / "projA" / "site", ctx.tmp / "w1-candidate" / "projA" / "site")
    return diffs


@case("X1", "AC1/AC2", "no project: both exports fail without writing")
def x1(ctx):
    diffs = []
    for tag, binary in (("oracle", ctx.oracle), ("candidate", ctx.candidate)):
        root = ctx.tmp / f"x1-{tag}"
        root.mkdir(parents=True)
        for args in (["board", "export", "out.md", "--force"], ["browser", "export", "site"]):
            code, out, err = run_bin(binary, root, args, stdin_text="")
            if code == 0:
                diffs.append(f"{tag} {args} unexpectedly succeeded")
        if (root / "out.md").exists() or (root / "site").exists():
            diffs.append(f"{tag} wrote output without project")
    return diffs


@case("B22", "AC1", "candidate overwrite prompt answers over a PTY (oracle TTY loading screen not driven)")
def b22(ctx):
    import pty
    import select

    diffs = []
    for answer, expect_written in ((b"n\r", False), (b"y\r", True)):
        root = ctx.fresh("b22")
        (root / "out.md").write_text("KEEPME\n")
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(root)
            os.execv(str(ctx.candidate), [str(ctx.candidate), "board", "export", "out.md"])
        out = b""
        sent = False
        status = None
        deadline = time.time() + 10
        while time.time() < deadline:
            r, _, _ = select.select([fd], [], [], 0.3)
            if r:
                try:
                    chunk = os.read(fd, 4096)
                except OSError:
                    chunk = b""
                out += chunk
            if not sent and b"Overwrite?" in out:
                os.write(fd, answer)
                sent = True
            done, st = os.waitpid(pid, os.WNOHANG)
            if done:
                status = st
                break
        if status is None:
            os.kill(pid, 9)
            _, status = os.waitpid(pid, 0)
            diffs.append("candidate PTY prompt timed out")
            continue
        content = (root / "out.md").read_text()
        written = content != "KEEPME\n"
        if written != expect_written:
            diffs.append(f"answer {answer!r} written={written} expected={expect_written}")
        if os.waitstatus_to_exitcode(status) != 0:
            diffs.append(f"answer {answer!r} exit={os.waitstatus_to_exitcode(status)}")
    return diffs


def client_probe(site_dir, mode, launch_args=None):
    """Drives the exported site in headless Chromium (own HTTP server
    thread or file://) and returns observable navigation facts."""
    import glob
    import threading
    from functools import partial
    from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

    from playwright.sync_api import sync_playwright

    site_dir = Path(site_dir)
    server = None
    if mode == "http":

        class QuietHandler(SimpleHTTPRequestHandler):
            def log_message(self, fmt, *args):  # noqa: N802 - stdlib name
                pass

        handler = partial(QuietHandler, directory=str(site_dir))
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        start_url = f"http://127.0.0.1:{server.server_address[1]}/"
    else:
        start_url = (site_dir / "index.html").as_uri()
    candidates = sorted(glob.glob("/tmp/muse-pw-browsers/chromium-*/chrome-linux64/chrome")) + sorted(
        glob.glob(str(Path.home() / ".cache/ms-playwright/chromium-*/chrome-linux64/chrome"))
    )
    requests = []
    api_requests = []
    external = []
    info = {"mode": mode}
    try:
        with sync_playwright() as pw:
            exe = candidates[0] if candidates else None
            launch_kwargs = {"headless": True, "args": launch_args or []}
            if exe:
                launch_kwargs["executable_path"] = exe
            browser = pw.chromium.launch(**launch_kwargs)
            page = browser.new_page(viewport={"width": 1280, "height": 800})

            def on_request(req):
                requests.append(req.url)
                if "/api/" in req.url:
                    api_requests.append(req.url)
                if not req.url.startswith(("http://127.0.0.1", "file://", "data:", "blob:")):
                    external.append(req.url)

            page.on("request", on_request)
            page.goto(start_url, wait_until="networkidle", timeout=30000)
            page.wait_for_timeout(2200)
            info["title"] = page.title()
            info["body"] = page.locator("body").inner_text()
            info["buttons"] = page.locator("button").all_inner_texts()
            info["links"] = page.locator("a").all_inner_texts()
            info["has_alpha_task"] = "Alpha task" in info["body"]
            clicked = False
            for sel in ("text=TASK-2", "text=Alpha task"):
                try:
                    loc = page.locator(sel).first
                    if loc.is_visible():
                        loc.click(timeout=3000)
                        clicked = True
                        break
                except Exception:
                    pass
            info["clicked_task"] = clicked
            page.wait_for_timeout(1200)
            info["url_after_click"] = page.url
            info["detail_body"] = page.locator("body").inner_text()
            info["buttons_after_click"] = page.locator("button").all_inner_texts()
            # Fresh load of the deeplink alone.
            deeplink = page.url
            page.goto(deeplink, wait_until="networkidle", timeout=30000)
            page.wait_for_timeout(1800)
            info["deeplink_body"] = page.locator("body").inner_text()
            # Section navigation through the sidebar links.
            for label, needle in (("Docs", "API Guide"), ("Milestones", "Launch"), ("Decisions", "Use the snapshot")):
                try:
                    page.locator(f"a:has-text(\"{label}\")").first.click(timeout=3000)
                    page.wait_for_timeout(1200)
                    info[f"nav_{label.lower()}"] = needle in page.locator("body").inner_text()
                except Exception:
                    info[f"nav_{label.lower()}"] = False
            try:
                page.locator('a:has-text("Statistics")').first.click(timeout=3000)
                page.wait_for_timeout(1200)
                info["nav_statistics"] = "statistic" in page.locator("body").inner_text().lower()
            except Exception:
                info["nav_statistics"] = False
            info["external_requests"] = external
            info["api_requests"] = api_requests
            browser.close()
    finally:
        if server is not None:
            server.shutdown()
    return info


WRITE_LABEL = re.compile(r"create|new task|edit|delete|save|add task", re.I)


def write_controls(info):
    labels = list(info.get("buttons", [])) + list(info.get("buttons_after_click", []))
    return [label for label in labels if label.strip() and WRITE_LABEL.search(label)]


def export_site(ctx, tag, extra_args=()):
    root = ctx.fresh(f"client-{tag}")
    code, out, err = run_bin(
        ctx.oracle if tag == "oracle" else ctx.candidate,
        root,
        ["browser", "export", "site", *extra_args],
    )
    if code != 0:
        raise RuntimeError(f"{tag} export failed: {error_line(err)}")
    return root / "site"


@case("C1", "AC2/AC3/AC4", "static site navigation in headless browser over local HTTP (no server APIs, no external requests)")
def c1(ctx):
    diffs = []
    probes = {}
    for tag in ("oracle", "candidate"):
        site = export_site(ctx, tag)
        probes[tag] = client_probe(site, "http")
    for tag, info in probes.items():
        if "hdb25proj" not in info["title"]:
            diffs.append(f"{tag} title={info['title']!r}")
        if not info["has_alpha_task"]:
            diffs.append(f"{tag} board does not show Alpha task")
        if not info["clicked_task"] or "task=TASK-2" not in info["url_after_click"]:
            diffs.append(f"{tag} deeplink after click: {info['url_after_click']}")
        if "Alpha description" not in info["deeplink_body"]:
            diffs.append(f"{tag} fresh deeplink load lacks task detail")
        for section in ("docs", "milestones", "decisions", "statistics"):
            if not info.get(f"nav_{section}"):
                diffs.append(f"{tag} nav {section} failed")
        writes = write_controls(info)
        if writes:
            diffs.append(f"{tag} write controls present: {writes}")
        if info["external_requests"]:
            diffs.append(f"{tag} external requests: {info['external_requests']}")
        if info["api_requests"]:
            diffs.append(f"{tag} api requests: {info['api_requests']}")
    if probes["oracle"]["buttons"] != probes["candidate"]["buttons"]:
        diffs.append(
            f"button labels differ oracle={probes['oracle']['buttons']} candidate={probes['candidate']['buttons']}"
        )
    return diffs


@case("C2", "AC3/AC4", "file:// parity with oracle; fully functional from disk when the browser allows local module loads")
def c2(ctx):
    # Stock Chromium refuses ES-module loads from file:// for every
    # site (the oracle export included), so the honest contract is
    # parity there; with local file access allowed the exported files
    # themselves must navigate and deeplink without any server.
    diffs = []
    oracle_site = export_site(ctx, "oracle")
    oracle_info = client_probe(oracle_site, "file")
    cand_site = export_site(ctx, "candidate")
    cand_info = client_probe(cand_site, "file")
    if oracle_info["has_alpha_task"] != cand_info["has_alpha_task"]:
        diffs.append(
            f"file:// parity differs oracle_shows={oracle_info['has_alpha_task']} candidate_shows={cand_info['has_alpha_task']}"
        )
    flagged = client_probe(
        cand_site, "file", launch_args=["--allow-file-access-from-files"]
    )
    if not flagged["has_alpha_task"]:
        diffs.append("file:// (access allowed) board does not show Alpha task")
    if "task=TASK-2" not in flagged["url_after_click"]:
        diffs.append(f"file:// (access allowed) deeplink: {flagged['url_after_click']}")
    if "Alpha description" not in flagged["deeplink_body"]:
        diffs.append("file:// (access allowed) fresh deeplink lacks task detail")
    if flagged["external_requests"] or flagged["api_requests"]:
        diffs.append(
            f"file:// unexpected requests ext={flagged['external_requests']} api={flagged['api_requests']}"
        )
    writes = write_controls(flagged)
    if writes:
        diffs.append(f"file:// write controls present: {writes}")
    return diffs


@case("C3", "AC2/AC3", "section-limited site (--docs) keeps docs navigation and hides tasks")
def c3(ctx):
    diffs = []
    probes = {}
    for tag in ("oracle", "candidate"):
        site = export_site(ctx, tag, ("--docs",))
        probes[tag] = client_probe(site, "http")
    for tag, info in probes.items():
        if "API Guide" not in info["body"] and not info.get("nav_docs"):
            diffs.append(f"{tag} docs-only site lacks the document")
        if info["external_requests"] or info["api_requests"]:
            diffs.append(f"{tag} docs-only unexpected requests")
    oracle_nav = sorted(set(probes["oracle"]["links"]))
    cand_nav = sorted(set(probes["candidate"]["links"]))
    if oracle_nav != cand_nav:
        diffs.append(f"nav labels differ oracle={oracle_nav} candidate={cand_nav}")
    return diffs


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--keep-tmp", action="store_true")
    args = parser.parse_args()
    oracle = args.oracle_bin
    if not oracle:
        for candidate_path in (
            REPO / ".." / ".." / "oracle-bin" / "backlog-oracle-236629be",
            Path("/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/oracle-bin/backlog-oracle-236629be"),
        ):
            if candidate_path.exists():
                oracle = str(candidate_path.resolve())
                break
    if not oracle or not Path(oracle).exists():
        print("oracle binary not found", file=sys.stderr)
        return 2
    ctx = Ctx(oracle, args.candidate_bin)
    results = []
    try:
        for entry in CASES:
            try:
                diffs = entry["fn"](ctx)
            except Exception as error:  # noqa: BLE001 - receipt records the failure
                diffs = [f"driver exception: {error!r}"]
            status = "PASS" if not diffs else "FAIL"
            print(f"[{status}] {entry['id']} {entry['title']}", flush=True)
            for diff in diffs:
                print(f"    {diff[:800]}", flush=True)
            results.append(
                {
                    "id": entry["id"],
                    "ac": entry["ac"],
                    "title": entry["title"],
                    "status": status,
                    "diffs": diffs,
                }
            )
    finally:
        if not args.keep_tmp:
            shutil.rmtree(ctx.tmp, ignore_errors=True)
    passed = sum(1 for r in results if r["status"] == "PASS")
    try:
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=REPO, capture_output=True, text=True
        ).stdout.strip()
        dirty = bool(
            subprocess.run(
                ["git", "status", "--porcelain"], cwd=REPO, capture_output=True, text=True
            ).stdout.strip()
        )
    except Exception:  # noqa: BLE001
        head, dirty = "unknown", True
    receipt = {
        "task": "HDB-25",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "oracle": {
            "path": "lab/oracle-bin/backlog-oracle-236629be",
            "version": ctx.oracle_version,
            "sha256": sha256(ctx.oracle),
        },
        "candidate": {
            "version_line": subprocess.run(
                [str(ctx.candidate), "--version"], capture_output=True, text=True
            ).stdout.strip(),
            "sha256": sha256(ctx.candidate),
            "git_head": head,
            "git_dirty": dirty,
        },
        "fixture": "compat/fixtures/hdb25-export",
        "summary": {
            "total": len(results),
            "pass": passed,
            "fail": len(results) - passed,
        },
        "cases": results,
        "declared_differences": [
            "Generated-on timestamps differ per run and are normalized.",
            "Snapshot and README version labels carry each CLI's own version (oracle 1.57.4, candidate package version); byte comparisons substitute both with a placeholder, and B13 additionally normalizes the default-version README title.",
            "Oracle error output for browser export failures includes Bun source-dump lines around the final 'error: ...' line; cases compare exit codes and the decisive message, not the dump.",
            "Oracle TTY loading-screen rendering is not reproduced; prompt behavior is compared over pipes (deterministic) plus a candidate-only PTY functional case (B22).",
            "Cross-branch progress wording for remote-branch mixes follows the local-branch count wording observed in probes.",
            "Attachment discovery uses line-based Markdown link extraction (inline, reference and shortcut forms, fenced code excluded) instead of a full Markdown AST; inline code spans are not excluded.",
            "file:// opening in stock Chromium is blocked by the browser's ES-module CORS policy for the oracle export and the candidate export alike (parity case C2); with --allow-file-access-from-files both navigate from disk, and serving the folder statically always works (C1).",
            "Board export cross-branch loading follows check_active_branches: with the flag off the snapshot reads only the working copy (pinned by probe and by the B20 template using the flag on).",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(f"receipt: {EVIDENCE} ({passed}/{len(results)} PASS)")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())
