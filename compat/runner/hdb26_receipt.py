#!/usr/bin/env python3
"""HDB-26 receipt: PTY scenarios for records/overview/workspace TUI.

Reuses the hdb18 PTY driver (real pseudo-terminal, keystrokes, asserts on
the rendered stream and on resulting files). One sequence per record
family plus overview, workspace browse (list/detail/create/move),
scope guard, readonly and recoverable-error cases, attributed to the
candidate binary and compared against the oracle where the surface
exists there (overview pipe, workspace browse menu rows).
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import hdb18_receipt as h18

REPO = Path(__file__).resolve().parents[2]
LAB = REPO.parents[1]
ORACLE = LAB / "oracle-bin" / "backlog-oracle-236629be"
FIXTURE = REPO / "compat" / "fixtures" / "minimal-project"


def run_pipe(argv, cwd):
    proc = subprocess.run(argv, cwd=cwd, capture_output=True, timeout=30)
    return proc.returncode, proc.stdout, proc.stderr


def must(argv, cwd):
    code, out, err = run_pipe(argv, cwd)
    assert code == 0, (argv, out.decode(errors="ignore"), err.decode(errors="ignore"))
    return out


def make_editor(base: Path) -> Path:
    editor = base / "editor.sh"
    editor.write_text('#!/bin/sh\necho EDITED-LINE >> "$1"\n', encoding="utf-8")
    editor.chmod(0o755)
    return editor


def use_fake_editor(project: Path) -> None:
    """Drop default_editor so EDITOR wins, like the hdb18 handoff scenario."""
    config_path = project / "backlog" / "config.yml"
    lines = [line for line in config_path.read_text(encoding="utf-8").splitlines()
             if not line.startswith("default_editor:")]
    config_path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def make_project(base: Path, candidate: str) -> Path:
    project = base / "project"
    shutil.copytree(FIXTURE, project)
    must([candidate, "task", "create", "Alpha task", "-s", "To Do",
          "--milestone", "M1 launch", "--plain"], project)
    must([candidate, "task", "create", "Beta task", "-s", "Done",
          "--priority", "high", "--plain"], project)
    must([candidate, "draft", "create", "Draft idea"], project)
    must([candidate, "doc", "create", "Guide doc", "--plain"], project)
    must([candidate, "decision", "create", "Use Rust", "--plain"], project)
    must([candidate, "decision", "create", "Move me", "--plain"], project)
    must([candidate, "milestone", "add", "M1 launch"], project)
    # Unanswered question in the managed section of TASK-1.
    task_file = next((project / "backlog" / "tasks").glob("*task-1*.md"))
    with task_file.open("a", encoding="utf-8") as fh:
        fh.write(
            "\n## Questions & answers\n\n"
            "<!-- SECTION:QUESTIONS:BEGIN -->\n"
            "### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which approach?\n\n"
            "<!-- SECTION:QUESTIONS:END -->\n"
        )
    return project


def doc_file(project: Path, archived: bool = False) -> Path:
    folder = project / "backlog" / ("archive/docs" if archived else "docs")
    return next(folder.glob("*doc-1*.md"))


def session(candidate, argv, cwd, env=None):
    return h18.PtySession([candidate] + argv, cwd, env=env)


def quit_check(checks, sess):
    status, _ = sess.quit_clean()
    checks["exit_clean"] = status == 0
    checks["alt_screen_left"] = h18.ALT_LEAVE in sess.all


def scenario_overview(candidate, base, out_dir):
    project = make_project(base, candidate)
    checks = {}
    # Pipe shape compared against the oracle on the same project.
    code_c, out_c, _ = run_pipe([candidate, "overview"], project)
    code_o, out_o, _ = run_pipe([str(ORACLE), "overview"], project)
    checks["pipe_candidate_ok"] = code_c == 0
    checks["pipe_oracle_ok"] = code_o == 0
    for needle in (b"Project Overview", b"Status Overview:", b"Total Tasks: 2",
                   b"Priority Breakdown:", b"Project Health:"):
        checks[f"pipe_both_{needle.decode()[:12]}"] = needle in out_c and needle in out_o
    # Pipe error is recoverable: no project -> exit 1 with the snapshot line.
    empty = base / "empty"
    empty.mkdir()
    code_e, _, err_e = run_pipe([candidate, "overview"], empty)
    checks["pipe_no_project_fails"] = code_e == 1 and b"No backlog project found" in err_e
    # Default-init project (config without a priorities key): the breakdown
    # falls back to High/Medium/Low and Recently Updated requires an
    # updatedDate, mirroring the oracle on the same project.
    init_proj = base / "initproj"
    init_proj.mkdir()
    must([candidate, "init", "ProbeInit", "--no-git"], init_proj)
    must([candidate, "task", "create", "InitTaskHigh", "--priority", "high",
          "--plain"], init_proj)
    _, out_ic, _ = run_pipe([candidate, "overview"], init_proj)
    _, out_io, _ = run_pipe([str(ORACLE), "overview"], init_proj)
    checks["init_default_high_breakdown"] = (
        b"High: 1 tasks (100%)" in out_ic and b"High: 1 tasks (100%)" in out_io)
    checks["init_default_no_recent_updated"] = (
        b"No tasks updated in the last 7 days" in out_ic
        and b"No tasks updated in the last 7 days" in out_io)
    # Priority values present on tasks but absent from the configured set are
    # still counted in the breakdown (appended after the configured rows):
    # with a custom priorities config that lacks the value, and with no
    # priorities key at all for a value outside the defaults.
    for key, cfg_line, value, needle in (
        ("extra_config_high_breakdown", 'priorities: ["Urgent", "Normal"]\n',
         "high", b"High: 1 tasks (100%)"),
        ("extra_default_critical_breakdown", "",
         "critical", b"Critical: 1 tasks (100%)"),
    ):
        extra_proj = base / key
        extra_proj.mkdir()
        must([candidate, "init", "ProbeExtra", "--no-git"], extra_proj)
        must([candidate, "task", "create", "ExtraTask", "--plain"], extra_proj)
        task_file = next((extra_proj / "backlog" / "tasks").glob("*task-1*.md"))
        text = task_file.read_text(encoding="utf-8").replace(
            "status: To Do\n", f"status: To Do\npriority: {value}\n", 1)
        task_file.write_text(text, encoding="utf-8")
        if cfg_line:
            cfg = extra_proj / "backlog" / "config.yml"
            cfg.write_text(cfg.read_text(encoding="utf-8") + cfg_line, encoding="utf-8")
        _, out_xc, _ = run_pipe([candidate, "overview"], extra_proj)
        _, out_xo, _ = run_pipe([str(ORACLE), "overview"], extra_proj)
        checks[key] = needle in out_xc and needle in out_xo
    # Root entry (no command) on the pipe mirrors the oracle sections:
    # Local instructions plus the task view/create workflow lines.
    _, root_c, _ = run_pipe([candidate], project)
    _, root_o, _ = run_pipe([str(ORACLE)], project)
    for needle in (b"Local instructions:", b"task view TASK-123", b"task create"):
        checks[f"root_both_{needle.decode()[:12]}"] = needle in root_c and needle in root_o
    # Interactive overview from the habitual entry and from the task list (`o`).
    sess = session(candidate, ["overview"], project)
    checks["tty_entered"] = h18.ALT_ENTER in sess.initial
    text = h18.screen_text(sess.initial)
    checks["tty_shows_overview"] = "Project Overview" in text and "Total Tasks: 2" in text
    checks["tty_shows_status"] = "Status Overview" in text and "To Do: 1" in text
    checks["tty_shows_drafts"] = "Drafts: 1" in text
    sess.send(b"\x1b")
    back = sess.refresh()
    checks["tty_esc_exits"] = h18.ALT_LEAVE in sess.all
    sess.finish()
    (out_dir / "overview.txt").write_text(text, encoding="utf-8")
    sess2 = session(candidate, ["task", "list"], project)
    sess2.send(b"o")
    over = sess2.refresh()
    checks["list_o_opens_overview"] = "Project Overview" in h18.screen_text(over)
    sess2.send(b"\x1b")
    sess2.refresh()
    quit_check(checks, sess2)
    return all(checks.values()), checks


def scenario_records_docs(candidate, base, out_dir):
    project = make_project(base, candidate)
    editor = make_editor(base)
    use_fake_editor(project)
    env = {"EDITOR": str(editor)}
    sess = session(candidate, ["task", "list"], project, env=env)
    checks = {}
    sess.send(b"r")
    menu = sess.refresh()
    checks["menu_lists_families"] = all(
        word in h18.screen_text(menu)
        for word in ("Documents", "Decisions", "Drafts", "Milestones", "Questions"))
    sess.send(b"\r")  # Documents
    listing = sess.refresh()
    checks["docs_listed"] = "Guide doc" in h18.screen_text(listing)
    sess.send(b"\r")  # detail
    detail = sess.refresh()
    checks["doc_detail"] = "doc-1" in h18.screen_text(detail)
    sess.send(b"e")   # editor hand-off appends EDITED-LINE
    after_edit = sess.refresh()
    checks["editor_reload_message"] = "Reloaded" in h18.screen_text(after_edit)
    checks["editor_persisted"] = "EDITED-LINE" in doc_file(project).read_text(encoding="utf-8")
    sess.send(b"\x1b")  # back to list
    sess.refresh()
    sess.send(b"a")     # archive the document
    after_archive = sess.refresh()
    checks["archive_message"] = "Archived doc-1" in h18.screen_text(after_archive)
    checks["archive_moved_file"] = doc_file(project, archived=True).exists()
    sess.send(b"e")     # readonly on the archived row
    ro = sess.refresh()
    checks["readonly_blocks_editor"] = "readonly" in h18.screen_text(ro)
    checks["readonly_no_extra_edit"] = (
        doc_file(project, archived=True).read_text(encoding="utf-8").count("EDITED-LINE") == 1)
    sess.send(b"\x1b")  # menu
    sess.refresh()
    sess.send(b"\x1b")  # back to task list
    back = sess.refresh()
    checks["back_to_tasks"] = "Tasks" in h18.screen_text(back) and "Alpha task" in h18.screen_text(back)
    quit_check(checks, sess)
    (out_dir / "records-docs.txt").write_text(
        h18.screen_text(menu + listing + detail + after_edit), encoding="utf-8")
    return all(checks.values()), checks


def open_family(sess, index):
    """From the records menu,open family at `index` (0-based from Documents)."""
    for _ in range(index):
        sess.send(b"j")
    sess.send(b"\r")
    return sess.refresh()


def scenario_records_decisions_drafts_milestones(candidate, base, out_dir):
    project = make_project(base, candidate)
    checks = {}
    sess = session(candidate, ["task", "list"], project)
    sess.send(b"r")
    sess.refresh()
    listing = open_family(sess, 1)  # Decisions
    checks["decisions_listed"] = "Use Rust" in h18.screen_text(listing)
    sess.send(b"\r")
    detail = sess.refresh()
    dtext = h18.screen_text(detail)
    checks["decision_detail"] = "decision-1" in dtext or "Use Rust" in dtext
    sess.send(b"\x1b")
    sess.refresh()
    sess.send(b"a")  # archive decision-1
    archived = sess.refresh()
    checks["decision_archive_file"] = (
        project / "backlog" / "archive" / "decisions").exists() and any(
        "decision-1" in p.name for p in (project / "backlog" / "archive" / "decisions").glob("*.md"))
    checks["decision_archive_message"] = "Archived decision-1" in h18.screen_text(archived)
    sess.send(b"\x1b")  # menu
    sess.refresh()
    listing = open_family(sess, 2)  # Drafts
    checks["drafts_listed"] = "Draft idea" in h18.screen_text(listing)
    sess.send(b"\r")  # draft detail
    sess.refresh()
    sess.send(b"w")   # questions on a draft: snapshot message, no modal
    wafter = sess.refresh()
    checks["draft_w_questions_message"] = (
        "Questions are available on tasks after draft promotion."
        in h18.screen_text(wafter))
    sess.send(b"\x1b")  # back to the drafts list
    sess.refresh()
    sess.send(b"p")  # promote
    promoted = sess.refresh()
    checks["draft_promote_message"] = "Promoted DRAFT-1" in h18.screen_text(promoted)
    checks["draft_promoted_file"] = any(
        "draft-idea" in p.name.lower()
        for p in (project / "backlog" / "tasks").glob("*.md"))
    sess.send(b"\x1b")
    sess.refresh()
    listing = open_family(sess, 3)  # Milestones
    checks["milestones_listed"] = "M1 launch" in h18.screen_text(listing)
    sess.send(b"\x1b")
    sess.refresh()
    listing = open_family(sess, 4)  # Questions
    qtext = h18.screen_text(listing)
    checks["questions_listed"] = "Alpha task" in qtext
    sess.send(b"\r")
    qdetail = sess.refresh()
    checks["question_detail"] = "Which approach?" in h18.screen_text(qdetail)
    sess.send(b"\x1b\x1b")
    sess.refresh()
    quit_check(checks, sess)
    (out_dir / "records-families.txt").write_text(
        h18.screen_text(listing + qdetail), encoding="utf-8")
    return all(checks.values()), checks


def scenario_questions_editor_and_milestone_filter(candidate, base, out_dir):
    project = make_project(base, candidate)
    editor = make_editor(base)
    use_fake_editor(project)
    env = {"EDITOR": str(editor)}
    checks = {}
    sess = session(candidate, ["task", "list"], project, env=env)
    sess.send(b"\r")  # detail of TASK-1 (list order)
    detail = sess.refresh()
    dtext = h18.screen_text(detail)
    checks["detail_shows_question"] = "Which approach?" in dtext
    checks["detail_shows_milestone"] = "M1 launch" in dtext
    sess.send(b"w")   # questions editor hand-off
    after = sess.refresh()
    checks["questions_editor_reload"] = "Reloaded TASK-1" in h18.screen_text(after)
    sess.send(b"\x1b")
    sess.refresh()
    # Milestone filter through the f-focus slots (slot 5).
    sess.send(b"f")
    for _ in range(5):
        sess.send(b"\x1b[C")  # Right
    sess.send(b"\x1b[B")      # Down cycles the milestone value
    sess.send(b"\x1b")        # leave filter focus
    filtered = sess.refresh()
    ftext = h18.screen_text(filtered)
    checks["milestone_filter_applied"] = "milestone:M1 launch" in ftext
    checks["milestone_filter_narrows"] = "Alpha task" in ftext and "Beta task" not in ftext
    quit_check(checks, sess)
    (out_dir / "questions-milestone-filter.txt").write_text(
        h18.screen_text(detail + filtered), encoding="utf-8")
    return all(checks.values()), checks


def scenario_scope_guard(candidate, base, out_dir):
    project = make_project(base, candidate)
    checks = {}
    sess = session(candidate, ["task", "list"], project)
    sess.send(b"n")  # composer: a pending write
    composer = sess.refresh()
    checks["composer_open"] = "New task" in h18.screen_text(composer)
    sess.send(b"r")  # would open records; stays in the composer as text
    after = sess.refresh()
    atext = h18.screen_text(after)
    checks["scope_change_blocked"] = "New task" in atext or "Title:" in atext
    checks["context_preserved"] = "Alpha task" not in atext or "New task" in atext
    sess.send(b"\x1b")  # cancel composer
    back = sess.refresh()
    checks["composer_cancel_returns"] = "Alpha task" in h18.screen_text(back)
    quit_check(checks, sess)
    (out_dir / "scope-guard.txt").write_text(h18.screen_text(composer + after), encoding="utf-8")
    return all(checks.values()), checks


def make_workspace(base: Path, candidate: str, project: Path) -> Path:
    ws = base / "ws"
    ws.mkdir()
    (ws / "backlog-workspace.yml").write_text(
        "projects:\n  alpha:\n    name: Alpha\n    path: ../project\n", encoding="utf-8")
    must([candidate, "workspace", "decision", "create", "Ws decision", "--plain"], ws)
    (base / "project" / "ws-project-marker").write_text("", encoding="utf-8")
    return ws


def scenario_workspace_browse(candidate, base, out_dir):
    project = make_project(base, candidate)
    ws = make_workspace(base, candidate, project)
    editor = make_editor(base)
    use_fake_editor(project)
    env = {"EDITOR": str(editor)}
    checks = {}
    # Oracle menu comparison on the same workspace (pipe-free PTY both).
    ora = h18.PtySession([str(ORACLE), "workspace", "browse"], ws)
    otext = h18.screen_text(ora.initial)
    ora.send(b"\x03")
    ora.finish(timeout=3)
    sess = session(candidate, ["workspace", "browse"], ws, env=env)
    checks["alt_screen_entered"] = h18.ALT_ENTER in sess.initial
    text = h18.screen_text(sess.initial)
    for needle in ("Workspace records", "Documents", "Decisions",
                   "Create a document", "Create a decision",
                   "Move a project decision", "Quit"):
        checks[f"menu_row_{needle[:10]}"] = needle in text and needle in otext
    sess.send(b"j")  # Decisions
    sess.send(b"\r")
    decs = sess.refresh()
    checks["ws_decisions_listed"] = "Ws decision" in h18.screen_text(decs)
    sess.send(b"\r")
    dec_detail = sess.refresh()
    checks["ws_decision_detail"] = "Ws decision" in h18.screen_text(dec_detail)
    sess.send(b"\x1b")  # back to decisions list
    sess.refresh()
    sess.send(b"\x1b")  # back to workspace menu
    sess.refresh()
    # Create a document: title input, then the editor edits the body.
    sess.send(b"j")
    sess.send(b"j")
    sess.send(b"\r")
    sess.refresh()
    sess.send(b"Ws new doc")
    typed = sess.refresh()
    checks["ws_create_title_echo"] = "Ws new doc" in h18.screen_text(typed)
    sess.send(b"\r")
    created = sess.refresh()
    checks["ws_create_message"] = "Created workspace" in h18.screen_text(created)
    checks["ws_create_file"] = any(
        "Ws new doc" in p.read_text(encoding="utf-8", errors="ignore")
        for p in (ws / "backlog" / "docs").glob("*.md")) if (ws / "backlog" / "docs").exists() else False
    # Move a project decision: picker -> project -> search -> confirm y.
    sess.send(b"j")
    sess.send(b"j")
    sess.send(b"j")
    sess.send(b"j")
    sess.send(b"\r")
    picker = sess.refresh()
    checks["move_picker_projects"] = "alpha" in h18.screen_text(picker)
    sess.send(b"\r")
    dec_picker = sess.refresh()
    checks["move_picker_decisions"] = "Move me" in h18.screen_text(dec_picker)
    sess.send(b"/")
    sess.send(b"Move")
    sess.send(b"\r")
    sess.refresh()
    sess.send(b"\r")
    confirm = sess.refresh()
    checks["move_confirm_prompt"] = "(y/n)" in h18.screen_text(confirm)
    sess.send(b"y")
    moved = sess.refresh()
    checks["move_done_message"] = "Moved alpha/decision-2" in h18.screen_text(moved)
    checks["move_file_in_workspace"] = any(
        "Move me" in p.read_text(encoding="utf-8", errors="ignore")
        for p in (ws / "backlog" / "decisions").glob("*.md")) if (ws / "backlog" / "decisions").exists() else False
    quit_check(checks, sess)
    (out_dir / "workspace-browse.txt").write_text(
        text + h18.screen_text(decs + created + moved), encoding="utf-8")
    return all(checks.values()), checks


def scenario_workspace_error(candidate, base, out_dir):
    project = make_project(base, candidate)
    ws = make_workspace(base, candidate, project)
    checks = {}
    # Non-TTY refuses with the snapshot line.
    code, _, err = run_pipe([candidate, "workspace", "browse"], ws)
    checks["pipe_refused"] = code == 1 and b"interactive terminal" in err
    # Missing manifest: menu still opens, action error is recoverable.
    sess = session(candidate, ["workspace", "browse", "--file", "missing.yml"], ws)
    checks["menu_opens_anyway"] = "Documents" in h18.screen_text(sess.initial)
    sess.send(b"\r")
    err_screen = sess.refresh()
    etext = h18.screen_text(err_screen)
    checks["error_is_recoverable"] = h18.ALT_LEAVE not in err_screen
    checks["error_shown"] = ("No such" in etext or "missing" in etext
                             or "error" in etext.lower())
    sess.send(b"j")
    sess.refresh()
    quit_check(checks, sess)
    (out_dir / "workspace-error.txt").write_text(etext, encoding="utf-8")
    return all(checks.values()), checks


SCENARIOS = [
    ("overview", scenario_overview),
    ("records-docs", scenario_records_docs),
    ("records-families", scenario_records_decisions_drafts_milestones),
    ("questions-milestone", scenario_questions_editor_and_milestone_filter),
    ("scope-guard", scenario_scope_guard),
    ("workspace-browse", scenario_workspace_browse),
    ("workspace-error", scenario_workspace_error),
]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--out-dir", default=None)
    parser.add_argument("--only", default=None)
    args = parser.parse_args()
    candidate = str(Path(args.candidate_bin).resolve())
    out_dir = Path(args.out_dir) if args.out_dir else REPO / "compat" / "evidence" / "hdb-26"
    transcripts = out_dir / "transcripts"
    transcripts.mkdir(parents=True, exist_ok=True)
    git_rev = subprocess.run(
        ["git", "-C", str(REPO), "rev-parse", "HEAD"],
        capture_output=True, text=True, timeout=10).stdout.strip()
    results = {}
    only = args.only.split(",") if args.only else None
    for name, fn in SCENARIOS:
        if only and name not in only:
            continue
        base = Path(tempfile.mkdtemp(prefix=f"hdb26-{name}-"))
        try:
            ok, checks = fn(candidate, base, transcripts)
            results[name] = {"status": "PASS" if ok else "FAIL", "checks": checks}
        except Exception as exc:  # keep the receipt honest on harness failure
            results[name] = {"status": "FAIL", "error": repr(exc), "checks": {}}
        finally:
            shutil.rmtree(base, ignore_errors=True)
    receipt = {
        "task": "HDB-26",
        "candidate": {
            "bin": candidate,
            "sha256": hashlib.sha256(Path(candidate).read_bytes()).hexdigest(),
            "git_rev": git_rev,
        },
        "oracle": str(ORACLE),
        "scenarios": results,
        "limitations": [
            "Workspace create uses the external editor for the body (scratch file); "
            "the oracle uses inline clack multiline prompts. Same store effects.",
            "Questions edit reuses the external editor hand-off on the task file; "
            "the oracle edits them in an inline blessed modal (`w`).",
            "Project records (docs/decisions/drafts/milestones/questions) have no "
            "dedicated screen in the oracle unified view; they are reached here "
            "through the `r` records menu, an access extension registered in the README.",
            "Overview TUI renders the plain-text statistics as scrollable lines; "
            "the oracle draws separate blessed boxes. Content compared on the pipe.",
            "Root entry omits the oracle ASCII logo; sections and commands mirror "
            "formatRootEntry for the hodei-boards binary name.",
        ],
    }
    (out_dir / "receipt.json").write_text(
        json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    failed = [n for n, r in results.items() if r["status"] != "PASS"]
    print(json.dumps({"scenarios": {n: r["status"] for n, r in results.items()},
                      "failed": failed}, indent=2))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
