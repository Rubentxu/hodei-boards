#!/usr/bin/env python3
"""HDB-18 receipt: PTY scenarios for the Rust TUI plus the pipe differential.

The PTY driver forks a real pseudo-terminal with controlled window size,
sends keystrokes/resize/signals, and asserts on the rendered stream and on
the resulting task files. It never uses pipes to drive the interactive
surfaces (AC7): the only pipe comparison is the non-TTY `board` Markdown
export, which is exactly the surface the snapshot prints on a pipe.
"""

import argparse
import fcntl
import hashlib
import json
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
LAB = REPO.parents[1]
ORACLE = LAB / "oracle-bin" / "backlog-oracle-236629be"
FIXTURE = REPO / "compat" / "fixtures" / "minimal-project"
ALT_ENTER = b"\x1b[?1049h"
ALT_LEAVE = b"\x1b[?1049l"
ANSI = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07|\x1b\([0-9A-B]")


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def screen_text(raw: bytes) -> str:
    text = ANSI.sub(b" ", raw).decode("utf-8", errors="ignore")
    return re.sub(r"\s+", " ", text)


class PtySession:
    def __init__(self, argv, cwd, rows=30, cols=100, env=None):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd)
            full_env = dict(os.environ)
            full_env["TERM"] = "xterm-256color"
            if env:
                full_env.update(env)
            os.execve(argv[0], argv, full_env)
        self.set_size(rows, cols)
        self.all = b""
        self.initial = self.drain(1.4)
        self.all += self.initial

    def set_size(self, rows, cols):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def drain(self, timeout=0.7):
        out = b""
        end = time.time() + timeout
        while time.time() < end:
            ready, _, _ = select.select([self.fd], [], [], 0.15)
            if ready:
                try:
                    chunk = os.read(self.fd, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                out += chunk
        return out

    def send(self, data: bytes) -> bytes:
        os.write(self.fd, data)
        time.sleep(0.3)
        out = self.drain(0.8)
        self.all += out
        return out

    def refresh(self, rows=24, cols=80) -> bytes:
        # A resize forces a full redraw, which makes the resulting screen
        # state assertable despite frame diffing. Alternate the size so
        # consecutive refreshes also redraw.
        self._toggle = not getattr(self, "_toggle", False)
        if self._toggle:
            rows, cols = rows + 1, cols + 1
        self.set_size(rows, cols)
        time.sleep(0.35)
        out = self.drain(0.9)
        self.all += out
        return out

    def finish(self, timeout=6):
        end = time.time() + timeout
        tail = b""
        while time.time() < end:
            done, status = os.waitpid(self.pid, os.WNOHANG)
            if done:
                tail += self.drain(0.3)
                self.all += tail
                return status, tail
            chunk = self.drain(0.3)
            tail += chunk
            self.all += chunk
        os.kill(self.pid, signal.SIGKILL)
        os.waitpid(self.pid, 0)
        return None, tail

    def quit_clean(self):
        self.send(b"q")
        return self.finish()


def run_pipe(argv, cwd, stdin=b""):
    proc = subprocess.run(argv, cwd=cwd, input=stdin, capture_output=True, timeout=30)
    return proc.returncode, proc.stdout, proc.stderr


def make_project(base: Path, candidate: str) -> Path:
    project = base / "project"
    shutil.copytree(FIXTURE, project)
    code, _, err = run_pipe(
        [candidate, "task", "create", "Alpha task", "-s", "To Do",
         "--ac", "First criterion", "--ac", "Second criterion", "--plain"],
        project)
    assert code == 0, err
    code, _, err = run_pipe(
        [candidate, "task", "edit", "TASK-1", "--check-ac", "1", "--plain"], project)
    assert code == 0, err
    code, _, err = run_pipe(
        [candidate, "task", "create", "Beta 🚀 review", "-s", "To Do", "--plain"], project)
    assert code == 0, err
    code, _, err = run_pipe(
        [candidate, "task", "create", "Gamma fix", "-s", "In Progress", "--plain"], project)
    assert code == 0, err
    return project


def task_status(project: Path, filename_hint: str) -> str:
    for path in sorted((project / "backlog" / "tasks").glob("*.md")):
        if filename_hint in path.name:
            for line in path.read_text(encoding="utf-8").splitlines():
                if line.lower().startswith("status:"):
                    return line.split(":", 1)[1].strip().strip('"')
    raise AssertionError(f"task file not found: {filename_hint}")


def scenario_list_detail_search(candidate, base, out_dir):
    project = make_project(base, candidate)
    session = PtySession([candidate, "task", "list"], project)
    checks = {
        "alt_screen_entered": ALT_ENTER in session.initial,
        "list_shows_tasks": b"TASK-1" in session.initial and b"Alpha task" in session.initial,
        "list_shows_progress": "AC 1/2".encode() in session.initial,
    }
    session.send(b"\r")
    detail = session.refresh()
    detail_text = screen_text(detail)
    checks["detail_shows_ac"] = "First criterion" in detail_text and "[x]" in detail_text
    checks["detail_shows_progress"] = "AC 1/2" in detail_text
    session.send(b"\x1b")
    session.send(b"/beta")
    session.send(b"\r")
    filtered = session.refresh()
    filtered_text = screen_text(filtered)
    checks["search_narrows_to_beta"] = "Beta" in filtered_text and "Alpha task" not in filtered_text
    status, tail = session.quit_clean()
    checks["exit_clean"] = status == 0
    checks["alt_screen_left"] = ALT_LEAVE in session.all
    (out_dir / "list-detail-search.txt").write_text(
        screen_text(session.initial + detail + filtered), encoding="utf-8")
    return all(checks.values()), checks


def scenario_board_multi_move(candidate, base, out_dir):
    project = make_project(base, candidate)
    session = PtySession([candidate, "board"], project)
    checks = {"alt_screen_entered": ALT_ENTER in session.initial}
    session.send(b"m")
    session.send(b"M")
    recruited = session.refresh()
    checks["move_mode_recruits"] = "move mode" in screen_text(recruited).lower()
    session.send(b"l")
    moved = session.refresh()
    session.send(b"\r")
    after = session.refresh()
    checks["move_message"] = "Moved 2" in screen_text(after)
    status, tail = session.quit_clean()
    checks["exit_clean"] = status == 0
    checks["alt_screen_left"] = ALT_LEAVE in session.all
    checks["task1_now_in_progress"] = task_status(project, "task-1").lower() == "in progress"
    checks["task2_now_in_progress"] = task_status(project, "task-2").lower() == "in progress"
    checks["task3_stayed_in_progress"] = task_status(project, "task-3").lower() == "in progress"
    (out_dir / "board-multi-move.txt").write_text(
        screen_text(session.initial + recruited + after), encoding="utf-8")
    return all(checks.values()), checks


def scenario_vertical_resize(candidate, base, out_dir):
    project = make_project(base, candidate)
    session = PtySession([candidate, "board", "--vertical"], project, rows=40, cols=90)
    first = session.refresh(rows=35, cols=85)
    checks = {"initial_board": ALT_ENTER in session.all and "To Do" in screen_text(first)}
    resized = session.refresh(rows=18, cols=55)
    checks["alive_after_resize"] = "Board" in screen_text(resized) or "To Do" in screen_text(resized)
    session.send(b"v")
    toggled = session.refresh(rows=30, cols=100)
    checks["layout_toggle_alive"] = "To Do" in screen_text(toggled)
    status, tail = session.quit_clean()
    checks["exit_clean"] = status == 0
    checks["alt_screen_left"] = ALT_LEAVE in session.all
    (out_dir / "vertical-resize.txt").write_text(
        screen_text(session.initial + resized + toggled), encoding="utf-8")
    return all(checks.values()), checks


def scenario_editor_handoff(candidate, base, out_dir):
    project = make_project(base, candidate)
    editor = base / "fake-editor.sh"
    editor.write_text('#!/bin/sh\nprintf "EditorLine\\n" >> "$1"\n', encoding="utf-8")
    editor.chmod(0o755)
    config_path = project / "backlog" / "config.yml"
    lines = [l for l in config_path.read_text(encoding="utf-8").splitlines()
             if not l.startswith("default_editor:")]
    config_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    session = PtySession([candidate, "task", "view", "TASK-1"], project,
                         env={"EDITOR": str(editor)})
    checks = {"detail_open": b"First criterion" in session.initial or ALT_ENTER in session.initial}
    session.send(b"e")
    time.sleep(0.6)
    back = session.refresh()
    checks["returned_to_tui"] = "Reloaded TASK-1" in screen_text(back)
    session.send(b"\x1b")
    status, tail = session.quit_clean()
    checks["exit_clean"] = status == 0
    content = ""
    for path in (project / "backlog" / "tasks").glob("*task-1*.md"):
        content = path.read_text(encoding="utf-8")
    checks["editor_change_persisted"] = "EditorLine" in content
    checks["no_liver_processes"] = status is not None
    (out_dir / "editor-handoff.txt").write_text(
        screen_text(session.initial + back + tail), encoding="utf-8")
    return all(checks.values()), checks


def scenario_signals(candidate, base, out_dir):
    project = make_project(base, candidate)
    checks = {}
    # SIGTERM: the watcher flips the loop flag; the guard restores.
    session = PtySession([candidate, "board"], project)
    os.kill(session.pid, signal.SIGTERM)
    status, tail = session.finish()
    checks["sigterm_exits_and_restores"] = ALT_LEAVE in session.all
    checks["sigterm_no_leftover"] = status is not None
    # Ctrl-C in raw mode arrives as a key and quits through the same guard.
    session = PtySession([candidate, "board"], project)
    session.send(b"\x03")
    status, tail = session.finish()
    checks["ctrl_c_exits_clean"] = status == 0
    checks["ctrl_c_restores"] = ALT_LEAVE in session.all
    (out_dir / "signals.txt").write_text("sigterm/ctrl-c transcripts: alt-screen leave observed\n",
                                          encoding="utf-8")
    return all(checks.values()), checks


def scenario_emoji(candidate, base, out_dir):
    project = make_project(base, candidate)
    session = PtySession([candidate, "board"], project)
    checks = {"emoji_rendered": "🚀".encode() in session.initial}
    status, tail = session.quit_clean()
    checks["exit_clean"] = status == 0
    (out_dir / "emoji.txt").write_text(screen_text(session.initial), encoding="utf-8")
    return all(checks.values()), checks


def sgr_mouse(button: int, x: int, y: int, press: bool = True) -> bytes:
    # SGR mouse reporting (1006): ESC [< b ; x ; y M/m, 1-based coords.
    return f"\x1b[<{button};{x};{y}{'M' if press else 'm'}".encode()


def wait_for_board(session):
    # The snapshot board still shows its loading screen for a couple of
    # seconds; wait until the columns render before driving keys/mouse.
    for _ in range(12):
        if "In Progress" in screen_text(session.all):
            return
        session.all += session.drain(0.7)


def wait_for_file(project: Path, needle: str, timeout=6.0):
    end = time.time() + timeout
    while time.time() < end:
        for path in sorted((project / "backlog" / "tasks").glob("*.md")):
            if needle in path.read_text(encoding="utf-8"):
                return path
        time.sleep(0.4)
    return None


def scenario_composer_extra_fields(candidate, base, out_dir):
    # The snapshot composer exposes title/description/due-date text fields
    # plus status/type/priority(/project) selectors and a Create button
    # (FIELD_ORDER in task-composer.ts); assignee/labels/dependencies/
    # AC/DoD are NOT in the create form. Both programs receive the SAME
    # key sequence: Enter from the title advances to description without
    # creating, Tab x4 from the due date reaches the Create button, and
    # Enter there creates. Afterwards Shift+H on the board must persist
    # hide_empty_columns to config.yml (true, then false on the second
    # toggle) leaving the rest of the file intact. Compare the resulting
    # task file modulo the creation timestamp.
    outcomes = {}
    for label, binary in (("oracle", str(ORACLE)), ("candidate", candidate)):
        project = make_project(base / label, binary)

        def created_yet():
            return any("ComposerMade" in p.read_text(encoding="utf-8")
                       for p in (project / "backlog" / "tasks").glob("*.md"))

        session = PtySession([binary, "board"], project)
        wait_for_board(session)
        session.send(b"n")
        session.send(b"ComposerMade")
        session.send(b"\r")  # Enter advances from the title; must not create.
        time.sleep(0.5)
        session.drain(0.4)
        outcomes[label + "_enter_not_created"] = not created_yet()
        session.send(b"DescText")
        session.send(b"\t")
        session.send(b"2030-01-15")
        # Tab through status/type/priority to the Create button.
        for _ in range(4):
            session.send(b"\t")
        session.send(b"\r")
        created = wait_for_file(project, "ComposerMade")
        hide_cfgs = []
        if created:
            for _ in range(2):
                session.send(b"H")  # Shift+H toggles hide-empty-columns.
                time.sleep(0.4)
                session.drain(0.4)
                hide_cfgs.append(
                    (project / "backlog" / "config.yml").read_text(encoding="utf-8"))
        session.send(b"\x1b")
        session.finish()
        outcomes[label] = created.read_text(encoding="utf-8") if created else ""
        outcomes[label + "_name"] = created.name if created else ""
        outcomes[label + "_hide1"] = hide_cfgs[0] if len(hide_cfgs) > 0 else ""
        outcomes[label + "_hide2"] = hide_cfgs[1] if len(hide_cfgs) > 1 else ""
    def masked(text):
        return re.sub(r"created_date: '[^']*'", "created_date: '<ts>'", text)
    checks = {
        "oracle_created": bool(outcomes["oracle"]),
        "candidate_created": bool(outcomes["candidate"]),
        "same_filename": outcomes["oracle_name"] == outcomes["candidate_name"] != "",
        "files_equal_modulo_created_date": masked(outcomes["oracle"]) == masked(outcomes["candidate"]) != "",
        "due_date_present": "due_date: '2030-01-15'" in outcomes["candidate"],
        "description_present": "DescText" in outcomes["candidate"],
        "oracle_enter_advances_without_creating": outcomes["oracle_enter_not_created"],
        "candidate_enter_advances_without_creating": outcomes["candidate_enter_not_created"],
        "oracle_hide_empty_persisted_true": "hide_empty_columns: true" in outcomes["oracle_hide1"],
        "candidate_hide_empty_persisted_true": "hide_empty_columns: true" in outcomes["candidate_hide1"],
        "oracle_hide_empty_persisted_false": "hide_empty_columns: false" in outcomes["oracle_hide2"],
        "candidate_hide_empty_persisted_false": "hide_empty_columns: false" in outcomes["candidate_hide2"],
        "config_rest_preserved": (
            'project_name: "Compat Fixture"' in outcomes["oracle_hide2"]
            and 'project_name: "Compat Fixture"' in outcomes["candidate_hide2"]),
    }
    (out_dir / "composer-extra-fields.txt").write_text(
        "oracle+candidate composer create with description/due-date; files compared modulo created_date\n"
        + outcomes["candidate"], encoding="utf-8")
    return all(checks.values()), checks


def scenario_mouse(candidate, base, out_dir):
    project = make_project(base, candidate)
    checks = {}
    session = PtySession([candidate, "task", "list"], project)
    # Click the second list row (SGR coords are 1-based; row 2 is y=4),
    # then Enter opens its detail: click-to-select has observable focus.
    session.send(sgr_mouse(0, 5, 4))
    session.send(sgr_mouse(0, 5, 4, press=False))
    session.send(b"\r")
    detail = session.refresh()
    checks["click_selects_task2_detail"] = "Beta" in screen_text(detail) and "TASK-2" in screen_text(detail)
    session.send(b"\x1b")
    # Wheel down (button 65) moves the selection to the third task.
    session.send(sgr_mouse(65, 5, 5))
    session.send(b"\r")
    detail = session.refresh()
    checks["wheel_down_moves_to_task3"] = "Gamma" in screen_text(detail) and "TASK-3" in screen_text(detail)
    session.send(b"\x1b")
    # Wheel up (button 64) returns to the second task.
    session.send(sgr_mouse(64, 5, 5))
    session.send(b"\r")
    detail = session.refresh()
    checks["wheel_up_returns_to_task2"] = "Beta" in screen_text(detail)
    session.send(b"\x1b")
    status, _ = session.quit_clean()
    checks["list_exit_clean"] = status == 0
    # Board: click selects the second card of the first column; a drag
    # press/move/release sweep across columns changes no status. The
    # snapshot probe (same SGR sequences on the oracle board) showed no
    # mouse effect at all there, so no-drag is the parity level.
    session = PtySession([candidate, "board"], project)
    before = {p.name: task_status(project, p.name) for p in (project / "backlog" / "tasks").glob("*.md")}
    session.send(sgr_mouse(0, 5, 5))
    session.send(sgr_mouse(0, 5, 5, press=False))
    session.send(b"\r")
    detail = session.refresh()
    checks["board_click_selects_task2"] = "Beta" in screen_text(detail)
    session.send(b"\x1b")
    session.send(sgr_mouse(0, 5, 3))
    session.send(sgr_mouse(32, 25, 3))
    session.send(sgr_mouse(32, 45, 3))
    session.send(sgr_mouse(32, 65, 3))
    session.send(sgr_mouse(0, 65, 3, press=False))
    session.refresh()
    after = {p.name: task_status(project, p.name) for p in (project / "backlog" / "tasks").glob("*.md")}
    checks["board_drag_leaves_statuses"] = before == after
    status, _ = session.quit_clean()
    checks["board_exit_clean"] = status == 0
    checks["alt_screen_left"] = ALT_LEAVE in session.all
    (out_dir / "mouse-pty.txt").write_text(
        screen_text(session.initial + detail), encoding="utf-8")
    return all(checks.values()), checks


def normalize_pipe(text: str) -> str:
    return re.sub(r"Generated on: .+", "Generated on: <normalized>", text)


def pipe_differential(candidate, base):
    # Both programs run over the SAME project directory: the snapshot
    # export order follows the OS directory sequence, so the differential
    # must share that input instead of comparing two different dirs.
    project = base / "project"
    shutil.copytree(FIXTURE, project)
    creations = [
        [str(ORACLE), "task", "create", "Alpha task", "-s", "To Do",
         "--ac", "First criterion", "--ac", "Second criterion", "--plain"],
        [str(ORACLE), "task", "create", "Beta 🚀 review", "-s", "To Do", "--plain"],
        [str(ORACLE), "task", "create", "Gamma fix", "-s", "In Progress", "--plain"],
    ]
    for index, argv in enumerate(creations):
        code, _, err = run_pipe(argv, project)
        assert code == 0, err
        if index == 0:
            # Separate the stamps by >1s so the export date order is the
            # deterministic path (equal stamps race in the snapshot).
            time.sleep(1.2)
    results = {}
    for label, binary in (("oracle", str(ORACLE)), ("candidate", candidate)):
        code, out, err = run_pipe([binary, "board"], project)
        results[label] = (code, normalize_pipe(out.decode("utf-8", errors="ignore")), err)
        code2, _, err2 = run_pipe([binary, "board", "export", label + ".md", "--force"], project)
        exported_path = project / (label + ".md")
        exported = exported_path.read_text(encoding="utf-8") if exported_path.exists() else ""
        results[label + "_export"] = (code2, normalize_pipe(exported), err2)
    checks = {
        "board_pipe_exit": results["oracle"][0] == results["candidate"][0] == 0,
        "board_pipe_text": results["oracle"][1] == results["candidate"][1],
        "board_export_exit": results["oracle_export"][0] == results["candidate_export"][0] == 0,
        "board_export_text": results["oracle_export"][1] == results["candidate_export"][1],
    }
    diff = ""
    if not checks["board_pipe_text"]:
        diff = f"oracle=\n{results['oracle'][1]}\ncandidate=\n{results['candidate'][1]}"
    if not checks["board_export_text"]:
        diff += f"\nexport oracle=\n{results['oracle_export'][1]}\ncandidate=\n{results['candidate_export'][1]}"
    # --readme/--export-version on the same shared project (separated
    # stamps above keep the column order deterministic). An explicit
    # export version makes the section title comparable; each program's
    # default label is its own CLI version by design.
    readme_results = {}
    for label, binary in (("oracle", str(ORACLE)), ("candidate", candidate)):
        readme_path = project / "README.md"
        if readme_path.exists():
            readme_path.unlink()
        code, out, err = run_pipe(
            [binary, "board", "export", "--readme", "--export-version", "9.9"], project)
        text = readme_path.read_text(encoding="utf-8") if readme_path.exists() else ""
        readme_results[label] = (code, out.decode("utf-8", errors="ignore"),
                                 normalize_pipe(text), err)
        code2, _, err2 = run_pipe(
            [binary, "board", "export", label + "-v.md", "--export-version", "9.9", "--force"], project)
        plain = project / (label + "-v.md")
        plain_text = plain.read_text(encoding="utf-8") if plain.exists() else ""
        readme_results[label + "_plain"] = (code2, normalize_pipe(plain_text), err2)
    checks["readme_exit"] = readme_results["oracle"][0] == readme_results["candidate"][0] == 0
    checks["readme_stdout"] = readme_results["oracle"][1] == readme_results["candidate"][1]
    checks["readme_text"] = readme_results["oracle"][2] == readme_results["candidate"][2]
    checks["export_version_plain_exit"] = (
        readme_results["oracle_plain"][0] == readme_results["candidate_plain"][0] == 0)
    checks["export_version_plain_text"] = (
        readme_results["oracle_plain"][1] == readme_results["candidate_plain"][1])
    if not checks["readme_text"]:
        diff += f"\nreadme oracle=\n{readme_results['oracle'][2]}\ncandidate=\n{readme_results['candidate'][2]}"
    if not checks["export_version_plain_text"]:
        diff += f"\nplain-version oracle=\n{readme_results['oracle_plain'][1]}\ncandidate=\n{readme_results['candidate_plain'][1]}"
    return all(checks.values()), checks, diff


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--output", default=str(REPO / "compat" / "evidence" / "hdb-18"))
    args = parser.parse_args()
    candidate = str(Path(args.candidate_bin).resolve())
    out_dir = Path(args.output)
    (out_dir / "transcripts").mkdir(parents=True, exist_ok=True)
    transcripts = out_dir / "transcripts"

    version = subprocess.run([candidate, "--version"], capture_output=True, text=True).stdout.strip()
    head = subprocess.run(["git", "-C", str(REPO), "rev-parse", "HEAD"],
                          capture_output=True, text=True).stdout.strip()
    dirty = bool(subprocess.run(["git", "-C", str(REPO), "status", "--porcelain"],
                                capture_output=True, text=True).stdout)

    scenarios = []
    plan = [
        ("list-detail-search", ["AC1", "AC2", "AC7"], scenario_list_detail_search),
        ("board-multi-move", ["AC1", "AC2", "AC7"], scenario_board_multi_move),
        ("vertical-resize", ["AC3", "AC7"], scenario_vertical_resize),
        ("editor-handoff", ["AC1", "AC4", "AC7"], scenario_editor_handoff),
        ("signals", ["AC5", "AC7"], scenario_signals),
        ("emoji", ["AC3", "AC7"], scenario_emoji),
        ("composer-extra-fields", ["AC1", "AC7"], scenario_composer_extra_fields),
        ("mouse-pty", ["AC3", "AC6", "AC7"], scenario_mouse),
    ]
    with tempfile.TemporaryDirectory(prefix="hdb18-") as tmp:
        base = Path(tmp)
        for name, acs, fn in plan:
            try:
                passed, checks = fn(candidate, base / name, transcripts)
            except Exception as error:  # keep the receipt honest on failure
                passed, checks = False, {"exception": repr(error)}
            scenarios.append({
                "id": name,
                "ac": acs,
                "result": "PASS" if passed else "FAIL",
                "checks": checks,
            })
        pipe_passed, pipe_checks, diff = pipe_differential(candidate, base / "pipe")
    scenarios.append({
        "id": "board-pipe-differential",
        "ac": ["AC6"],
        "result": "PASS" if pipe_passed else "FAIL",
        "checks": pipe_checks,
        "diff": diff[:4000],
    })

    receipt = {
        "task": "HDB-18",
        "candidate": {
            "path": candidate,
            "sha256": sha256(Path(candidate)),
            "version": version,
            "head": head,
            "dirty_when_built_or_run": dirty,
        },
        "oracle": {
            "commit": "236629be15381f6c3694026854d6e53441b2280c",
            "path": str(ORACLE),
            "sha256": sha256(ORACLE) if ORACLE.exists() else None,
        },
        "driver": "compat/runner/hdb18_receipt.py (PTY fork with controlled size/keys/signals; pipes only for the non-TTY board differential)",
        "scenarios": scenarios,
        "limitations": [
            "Mouse drag between columns: neither program moves a task on drag. PTY probe of the oracle board with SGR click/wheel/drag sequences (press+move+release sweeps at several rows) produced no output and no status change, and src/ui/board.ts registers no mouse/drag handlers (screen mouse:true only); the candidate implements the same no-drag level and the mouse-pty scenario asserts statuses stay unchanged. Keyboard move mode is the shared mechanism.",
            "Board export --readme/--export-version: implemented over the shared Markdown export (markers/License/append rules); the default section version is each CLI's own version (oracle 1.57.4, candidate package version), so the differential pins --export-version 9.9.",
            "Visual layout is functional, not a snapshot replica: colors/borders come from ratatui defaults, not blessed's themes (recorded per AC6).",
        "Snapshot Markdown export order with equal second-precision stamps is unstable across runs/directories (async load race observed: TASK-1/TASK-2 swapped between runs); the candidate applies the comparator stated in src/board.ts (date desc, ID desc) deterministically, and the differential compares the separated-stamps path on a shared project.",
        ],
    }
    (out_dir / "receipt.json").write_text(
        json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"result": "PASS" if all(s["result"] == "PASS" for s in scenarios) else "FAIL",
                      "scenarios": [(s["id"], s["result"]) for s in scenarios]}, indent=2))
    return 0 if all(s["result"] == "PASS" for s in scenarios) else 1


if __name__ == "__main__":
    sys.exit(main())
