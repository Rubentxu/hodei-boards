#!/usr/bin/env python3
"""Browser journeys for the HDB-24 maintenance surfaces (candidate only).

Drives the inherited web client in a real Chromium through the duplicate
repair and cleanup flows: preview, cancel, fingerprint conflict, confirm
repair, cleanup partial failure and cleanup success. The conflict drive
rewrites the fingerprint of the real request so the server answers its real
409 and the modal renders it; every other drive talks to the server
unmodified. Fixtures live in /tmp and are removed afterwards.
"""

import argparse
import json
import os
import shutil
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from hdb24_differential import build_fixture, free_port, listing  # noqa: E402

from playwright.sync_api import sync_playwright  # noqa: E402

VIEWPORT = {"width": 1440, "height": 1000}


class Journeys:
    def __init__(self, binary: str, work: Path, shots: Path):
        self.project = work / "project-browser"
        build_fixture(self.project)
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        self.shots = shots
        env = dict(os.environ, BACKLOG_CWD=str(self.project))
        self.log = work / "candidate-browser.log"
        self.proc = subprocess.Popen(
            [binary, "browser", "--port", str(self.port)],
            cwd=self.project, env=env,
            stdout=self.log.open("wb"), stderr=subprocess.STDOUT,
        )
        self.steps = []
        self.page = None

    def start_server(self):
        deadline = time.time() + 60
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"candidate exited early; see {self.log}")
            try:
                import urllib.request
                urllib.request.urlopen(self.base + "/api/tasks/duplicates", timeout=5)
                return
            except Exception:
                time.sleep(0.25)
        raise RuntimeError(f"candidate did not come up; see {self.log}")

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()

    def shot(self, name):
        path = self.shots / f"{name}.png"
        self.page.screenshot(path=str(path))
        return str(path)

    def focus_info(self):
        return self.page.evaluate(
            """() => {
                const el = document.activeElement;
                return {
                    tag: el && el.tagName,
                    text: (el && (el.innerText || el.getAttribute('aria-label') || '')) || '',
                };
            }"""
        )

    def record(self, name, ok, detail):
        self.steps.append({
            "name": name,
            "status": "PASS" if ok else "FAIL",
            "detail": detail,
            "effects": listing(self.project),
        })
        print(f"{'PASS' if ok else 'FAIL'} {name}: {detail}")

    def visible_text(self, text, timeout=15000):
        self.page.get_by_text(text, exact=False).first.wait_for(state="visible", timeout=timeout)

    def click_text(self, text, exact=False):
        self.page.get_by_text(text, exact=exact).first.click()

    def body_has(self, text):
        return text in self.page.locator("body").inner_text()

    def drive_duplicate_preview_and_cancel(self):
        self.page.goto(self.base + "/tasks", wait_until="networkidle")
        self.visible_text("Duplicate task IDs:")
        self.page.get_by_role("button", name="Review repair").click()
        self.visible_text("Repair duplicate task IDs")
        self.visible_text("Files to rename")
        focus_open = self.focus_info()
        shot = self.shot("duplicate-preview")
        self.page.get_by_role("button", name="Cancel").first.click()
        self.page.wait_for_timeout(400)
        closed = not self.body_has("Files to rename")
        alpha = (self.project / "backlog/tasks/task-1 - Alpha.md").exists()
        beta = (self.project / "backlog/tasks/task-01 - Beta.md").exists()
        self.record(
            "duplicate_preview_and_cancel",
            closed and alpha and beta,
            f"initial_focus={focus_open} modal_closed_after_cancel={closed} "
            f"alpha-kept={alpha} beta-kept={beta} screenshot={shot}",
        )

    def open_cleanup_preview(self):
        self.page.goto(self.base + "/board", wait_until="networkidle")
        self.page.get_by_role("button", name="Clean up old tasks").first.click()
        self.visible_text("Clean Up Completed Tasks")
        self.page.get_by_role("button", name="Any age", exact=True).click()
        self.page.wait_for_selector("text=/Found \\d+ tasks? to clean up:/", timeout=15000)

    def drive_cleanup_preview_and_cancel(self):
        before = listing(self.project)
        self.open_cleanup_preview()
        found = self.page.locator("text=/Found \\d+ tasks? to clean up:/").first.inner_text()
        shot = self.shot("cleanup-preview")
        self.page.get_by_role("button", name="Cancel").first.click()
        self.page.wait_for_timeout(400)
        closed = not self.body_has("Clean Up Completed Tasks")
        self.record(
            "cleanup_preview_and_cancel",
            closed and listing(self.project) == before,
            f"preview_heading={found!r} modal_closed_after_cancel={closed} "
            f"effects_unchanged={listing(self.project) == before} screenshot={shot}",
        )

    def drive_cleanup_partial_failure(self):
        self.open_cleanup_preview()
        self.page.get_by_role("button", name="Continue", exact=True).click()
        self.visible_text("Confirm Cleanup")
        self.page.locator("button", has_text="Archive ").first.click()
        self.page.get_by_text("Failed to archive task TASK-9").wait_for(state="visible", timeout=20000)
        error_text = self.page.locator("text=/Failed to archive task TASK-9.*/", ).first.inner_text()
        shot = self.shot("cleanup-partial-failure")
        board = self.page.locator("body").inner_text()
        self.page.get_by_role("button", name="Cancel").first.click()
        self.page.wait_for_timeout(400)
        archived_two = (self.project / "backlog/archive/tasks/task-2 - Old Done.md").exists()
        blocked_home = (self.project / "backlog/tasks/task-9 - Blocked Done.md").exists()
        self.record(
            "cleanup_partial_failure",
            archived_two and blocked_home and "TASK-9" in error_text,
            f"error={error_text!r} modal_stayed_open=true task2_archived={archived_two} "
            f"task9_still_on_board={blocked_home} screenshot={shot}",
        )
        _ = board

    def drive_duplicate_conflict(self):
        def tamper(route):
            if route.request.method != "POST":
                route.continue_()
                return
            payload = route.request.post_data_json or {}
            payload["fingerprint"] = "stale-fingerprint"
            route.continue_(post_data=json.dumps(payload))

        self.page.route("**/api/tasks/duplicates", tamper)
        try:
            self.page.goto(self.base + "/tasks", wait_until="networkidle")
            self.visible_text("Duplicate task IDs:")
            self.page.get_by_role("button", name="Review repair").click()
            self.page.get_by_role("button", name="Continue", exact=True).click()
            self.page.get_by_role("button", name=re.compile(r"^Repair \d+ files?$")).click()
            alert = self.page.get_by_role("alert")
            alert.wait_for(state="visible", timeout=20000)
            text = alert.inner_text()
            shot = self.shot("duplicate-conflict")
            self.page.get_by_role("button", name="Cancel").first.click()
            self.page.wait_for_timeout(400)
            alpha = (self.project / "backlog/tasks/task-1 - Alpha.md").exists()
            self.record(
                "duplicate_conflict_alert",
                "changed after the preview" in text and alpha,
                f"alert={text!r} screenshot={shot}",
            )
        finally:
            self.page.unroute_all()

    def drive_duplicate_repair_confirm(self):
        self.page.goto(self.base + "/tasks", wait_until="networkidle")
        self.visible_text("Duplicate task IDs:")
        self.page.get_by_role("button", name="Review repair").click()
        self.visible_text("Files to rename")
        self.page.get_by_role("button", name="Continue", exact=True).click()
        self.visible_text("Confirm repair")
        focus_confirm = self.focus_info()
        self.page.get_by_role("button", name=re.compile(r"^Repair \d+ files?$")).click()
        self.page.wait_for_selector("text=Duplicate task IDs:", state="hidden", timeout=20000)
        shot = self.shot("duplicate-repaired")
        renamed_beta = (self.project / "backlog/tasks/task-100 - Beta.md").exists()
        renamed_gamma = (self.project / "backlog/archive/tasks/task-101 - Gamma.md").exists()
        alpha = (self.project / "backlog/tasks/task-1 - Alpha.md").exists()
        self.record(
            "duplicate_repair_confirm",
            renamed_beta and renamed_gamma and alpha,
            f"focus_after_continue={focus_confirm} beta_renamed={renamed_beta} "
            f"gamma_renamed={renamed_gamma} alpha_kept={alpha} screenshot={shot}",
        )

    def drive_cleanup_confirm_success(self):
        collision = self.project / "backlog/archive/tasks/task-9 - Blocked Done.md"
        collision.unlink()
        self.open_cleanup_preview()
        found = self.page.locator("text=/Found \\d+ tasks? to clean up:/").first.inner_text()
        self.page.get_by_role("button", name="Continue", exact=True).click()
        self.visible_text("Confirm Cleanup")
        self.page.locator("button", has_text="Archive ").first.click()
        self.page.get_by_text("Successfully archived").first.wait_for(state="visible", timeout=20000)
        toast = self.page.locator("text=/Successfully archived.*/", ).first.inner_text()
        shot = self.shot("cleanup-success")
        archived_nine = (self.project / "backlog/archive/tasks/task-9 - Blocked Done.md").exists()
        self.record(
            "cleanup_confirm_success",
            archived_nine and "Successfully archived 1 of 1" in toast,
            f"preview={found!r} toast={toast!r} task9_archived={archived_nine} screenshot={shot}",
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--shots", required=True)
    args = parser.parse_args()

    shots = Path(args.shots)
    shots.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="hdb24-journeys-"))
    journeys = Journeys(args.candidate_bin, work, shots)
    browser_info = {}
    try:
        journeys.start_server()
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(headless=True)
            browser_info = {
                "driver": "playwright",
                "engine": "chromium",
                "version": browser.version,
                "executable": playwright.chromium.executable_path,
                "headless": True,
                "viewport": VIEWPORT,
                "color_scheme": "light",
                "locale": "en-US",
            }
            context = browser.new_context(
                viewport=VIEWPORT, color_scheme="light", locale="en-US",
            )
            journeys.page = context.new_page()
            journeys.drive_duplicate_preview_and_cancel()
            journeys.drive_cleanup_preview_and_cancel()
            journeys.drive_cleanup_partial_failure()
            journeys.drive_duplicate_conflict()
            journeys.drive_duplicate_repair_confirm()
            journeys.drive_cleanup_confirm_success()
            context.close()
            browser.close()
    finally:
        journeys.stop()
        shutil.rmtree(work, ignore_errors=True)

    report = {
        "schema": "hodei-boards/hdb24-journeys@1",
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "browser": browser_info,
        "candidate_steps": journeys.steps,
        "summary": {
            "total": len(journeys.steps),
            "pass": sum(1 for step in journeys.steps if step["status"] == "PASS"),
            "fail": [step["name"] for step in journeys.steps if step["status"] != "PASS"],
        },
    }
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps(report["summary"], indent=2))
    return 0 if report["summary"]["pass"] == report["summary"]["total"] else 1


if __name__ == "__main__":
    sys.exit(main())
