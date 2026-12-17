#!/usr/bin/env python3
"""HDB-16 receipt: the local API of Hodei Boards against the pinned oracle.

The runner compares the full JSON body, status and Content-Type of every
project operation route of the candidate against the oracle server over a
populated fixture, compares init, asset, mutation and open-in-editor requests
against the oracle in order (including the project tree written after every
step and the editor failures of terminal, failing and missing editors), runs
the audited cases of the local surface (host guard, project-file boundary
including symbolic links, WebSocket single-event delivery, create-lock
containment and stale recovery, conflict on a stale revision) and records the
identity of the workspace, the candidate and the oracle.

Usage:
    python3 -B compat/runner/hdb16_receipt.py --candidate-bin <binary>
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
WORKSPACE = REPO.parent
ORACLE_NAME = "backlog-oracle-236629be"

sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb16_fixture import RECORDED_FIXTURE_MTIME_ISO, copy_fixture  # noqa: E402


def find_oracle() -> Path | None:
    """Locates the pinned oracle binary from the repository or its workspace."""
    for parent in [REPO, *REPO.parents]:
        candidate = parent / "lab" / "oracle-bin" / ORACLE_NAME
        if candidate.exists():
            return candidate
    return None


ORACLE = find_oracle()
FIXTURE = REPO / "compat" / "fixtures" / "hdb16-populated"

# Project operation routes compared body-for-body against the oracle.
DIFFERENTIAL_CASES: list[tuple[str, str, str | None]] = [
    ("GET", "/api/version", None),
    ("GET", "/api/workspace", None),
    ("GET", "/api/statuses", None),
    ("GET", "/api/status", None),
    ("GET", "/api/config", None),
    ("GET", "/api/tasks", None),
    ("GET", "/api/tasks?status=To%20Do", None),
    ("GET", "/api/tasks?priority=High", None),
    ("GET", "/api/tasks?label=backend", None),
    ("GET", "/api/tasks?excludeStatus=Done", None),
    ("GET", "/api/tasks?assignee=ana", None),
    ("GET", "/api/tasks/task-1", None),
    ("GET", "/api/tasks/task-2", None),
    ("GET", "/api/tasks/task-10", None),
    ("GET", "/api/tasks/task-12", None),
    ("GET", "/api/tasks/task-3", None),
    ("GET", "/api/tasks/task-404", None),
    ("GET", "/api/task/task-1", None),
    ("GET", "/api/drafts", None),
    ("GET", "/api/drafts/draft-1", None),
    ("GET", "/api/docs", None),
    ("GET", "/api/doc/doc-1", None),
    ("GET", "/api/doc/missing", None),
    ("GET", "/api/document-files?path=Plain%20Note.md", None),
    ("GET", "/api/document-files?path=../config.yml", None),
    ("GET", "/api/document-files?path=", None),
    ("GET", "/api/document-files?path=missing.md", None),
    ("GET", "/api/document-files?path=doc-1%20-%20Architecture.md", None),
    ("GET", "/api/decisions", None),
    ("GET", "/api/decision/decision-1", None),
    ("GET", "/api/decision/decision-2", None),
    ("GET", "/api/decision/missing", None),
    ("GET", "/api/decision-statuses", None),
    ("GET", "/api/milestones", None),
    ("GET", "/api/milestones/archived", None),
    ("GET", "/api/milestones/m-0", None),
    ("GET", "/api/milestones/m-1", None),
    ("GET", "/api/milestones/missing", None),
    ("GET", "/api/statistics", None),
    ("GET", "/api/search?query=alpha", None),
    ("GET", "/api/search?query=store", None),
    ("GET", "/api/search?query=beta", None),
    ("GET", "/api/search", None),
    ("GET", "/api/search?limit=2", None),
    ("GET", "/api/search?type=task&query=alpha", None),
    ("GET", "/api/search?type=document&query=search", None),
    ("GET", "/api/search?type=decision&query=fuse", None),
    ("GET", "/api/search?query=zzzmissing", None),
    ("GET", "/api/search?limit=0", None),
    ("GET", "/api/search?type=bad", None),
    ("GET", "/api/project-file?path=backlog/config.yml", None),
    ("GET", "/api/project-file?path=../outside.txt", None),
    ("GET", "/api/project-file?path=/etc/passwd", None),
    ("GET", "/api/project-file?path=backlog/../backlog/config.yml", None),
    ("GET", "/api/project-file?path=backlog/tasks", None),
    ("GET", "/api/project-file?path=", None),
    ("GET", "/nope", None),
    ("GET", "/", None),
    ("GET", "/tasks", None),
    ("GET", "/chunk-x36h4g4n.js", None),
    ("GET", "/chunk-t03whq8k.css", None),
    ("GET", "/favicon-nj6r3f8v.png", None),
    ("GET", "/api/init", None),
    ("GET", "/api/tasks?priority=Bogus", None),
    ("GET", "/api/tasks?excludeStatus=Bogus", None),
    ("GET", "/api/tasks?crossBranch=false", None),
    ("GET", "/api/tasks?status=To%20Do&status=Done", None),
    ("GET", "/api/tasks?label=backend&label=ui", None),
    ("GET", "/api/tasks?excludeStatus=Done&excludeStatus=To%20Do", None),
    ("GET", "/api/tasks?assignee=ana&assignee=bruno", None),
    ("GET", "/api/search?type=task&types=document&query=alpha", None),
    ("GET", "/api/search?type=bad&type=task&query=alpha", None),
    ("GET", "/api/search?type=bad&types=nope", None),
    ("GET", "/api/search?limit=2abc", None),
    ("GET", "/api/search?priority=Bogus", None),
    ("GET", "/api/search?excludeStatus=Bogus", None),
    ("GET", "/api/search?project=missing", None),
    ("GET", "/api/search?status=To%20Do&status=Done", None),
]

# Mutating, initialization, asset and editor routes compared over fresh
# fixture copies: each request runs against both servers in the same order and
# the project tree is compared after every step.
MUTATION_CASES: list[tuple[str, str, str, str | None]] = [
    ("init-missing-name", "POST", "/api/init", "{}"),
    ("init-already-initialized", "POST", "/api/init", '{"projectName":"X"}'),
    ("init-empty-body", "POST", "/api/init", ""),
    ("init-invalid-json", "POST", "/api/init", "notjson"),
    ("init-invalid-prefix", "POST", "/api/init", '{"projectName":"X","advancedConfig":{"taskPrefix":"1bad"}}'),
    ("init-reserved-prefix", "POST", "/api/init", '{"projectName":"X","advancedConfig":{"taskPrefix":"doc"}}'),
    ("asset-root", "GET", "/assets", None),
    ("asset-text", "GET", "/assets/logo.txt", None),
    ("asset-svg", "GET", "/assets/sub/x.svg", None),
    ("asset-dot-segments", "GET", "/assets/sub/../logo.txt", None),
    ("asset-encoded-dot", "GET", "/assets/sub/%2e%2e/logo.txt", None),
    ("asset-traversal-raw", "GET", "/assets/../config.yml", None),
    ("asset-traversal-encoded", "GET", "/assets/..%2Fconfig.yml", None),
    ("asset-missing", "GET", "/assets/missing.txt", None),
    ("asset-directory", "GET", "/assets/sub", None),
    ("create-task", "POST", "/api/tasks", '{"title":"New Task"}'),
    ("list-tasks-after-create", "GET", "/api/tasks", None),
    ("get-task-initial", "GET", "/api/tasks/task-1", None),
    ("put-task-title", "PUT", "/api/tasks/task-1", '{"title":"Alpha Edited"}'),
    ("get-task-after-title", "GET", "/api/tasks/task-1", None),
    ("get-task-repeated", "GET", "/api/tasks/task-1", None),
    ("list-tasks-after-title", "GET", "/api/tasks", None),
    ("statistics-after-title", "GET", "/api/statistics", None),
    ("put-task-empty-title", "PUT", "/api/tasks/task-1", '{"title":""}'),
    ("put-task-invalid-priority", "PUT", "/api/tasks/task-1", '{"priority":"bogus"}'),
    ("put-task-labels", "PUT", "/api/tasks/task-1", '{"labels":["x"],"unknownField":1}'),
    ("put-task-missing", "PUT", "/api/tasks/missing", '{"title":"x"}'),
    ("put-task-description", "PUT", "/api/tasks/task-1", '{"description":"new body"}'),
    ("put-task-stale-revision", "PUT", "/api/tasks/task-1", '{"title":"Stale","expectedRevision":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"}'),
    ("create-task-empty-title", "POST", "/api/tasks", '{"title":""}'),
    ("create-task-subtask", "POST", "/api/tasks", '{"title":"Sub","parentTaskId":"task-1"}'),
    ("archive-task", "POST", "/api/tasks/task-2/archive", None),
    ("list-tasks-after-archive", "GET", "/api/tasks", None),
    ("promote-draft", "POST", "/api/drafts/draft-1/promote", None),
    ("list-tasks-after-promote", "GET", "/api/tasks", None),
    ("list-drafts-after-promote", "GET", "/api/drafts", None),
    ("create-milestone-bad-due-date", "POST", "/api/milestones", '{"title":"M","dueDate":"bad"}'),
    ("create-milestone-duplicate-id", "POST", "/api/milestones", '{"title":"m-0"}'),
    ("create-milestone-duplicate-numeric", "POST", "/api/milestones", '{"title":"0"}'),
    ("create-milestone", "POST", "/api/milestones", '{"title":"M","description":"d","dueDate":"2026-12-31"}'),
    ("put-milestone", "PUT", "/api/milestones/m-0", '{"title":"Release Two","updateTasks":false,"dueDate":null}'),
    ("put-milestone-empty-body", "PUT", "/api/milestones/m-0", "{}"),
    ("put-milestone-bad-due-date", "PUT", "/api/milestones/m-0", '{"title":"Release Two","dueDate":"bad"}'),
    ("put-milestone-missing", "PUT", "/api/milestones/missing", '{"title":"X"}'),
    ("delete-milestone-no-body", "DELETE", "/api/milestones/m-1", None),
    ("delete-milestone-missing", "DELETE", "/api/milestones/missing", None),
    ("delete-milestone-invalid-handling", "DELETE", "/api/milestones/m-0", '{"taskHandling":"invalid"}'),
    ("delete-milestone-keep", "DELETE", "/api/milestones/m-0", '{"taskHandling":"keep"}'),
    ("archive-milestone", "POST", "/api/milestones/m-2/archive", None),
    ("archive-milestone-missing", "POST", "/api/milestones/missing/archive", None),
    ("reorder-task", "POST", "/api/tasks/reorder", '{"taskId":"task-12","targetStatus":"To Do","orderedTaskIds":["task-12","task-2"],"targetMilestone":null}'),
    ("reorder-task-status", "POST", "/api/tasks/reorder", '{"taskId":"task-2","targetStatus":"Done","orderedTaskIds":["task-2"]}'),
    ("reorder-task-missing", "POST", "/api/tasks/reorder", '{"taskId":"task-404","targetStatus":"To Do","orderedTaskIds":["task-404"]}'),
    ("reorder-task-missing-fields", "POST", "/api/tasks/reorder", '{"taskId":"task-2"}'),
    ("move-task", "POST", "/api/tasks/move", '{"taskIds":["task-12"],"targetStatus":"Done","targetMilestone":"m-0"}'),
    ("move-task-with-failure", "POST", "/api/tasks/move", '{"taskIds":["task-404","task-1"],"targetStatus":"Done"}'),
    ("move-task-missing-fields", "POST", "/api/tasks/move", "{}"),
    ("create-decision-unknown-field", "POST", "/api/decisions", '{"title":"Decision X","bogus":1}'),
    ("create-decision", "POST", "/api/decisions", '{"title":"Decision X"}'),
    ("create-decision-duplicate", "POST", "/api/decisions", '{"title":"Decision X"}'),
    ("create-decision-full", "POST", "/api/decisions", '{"title":"D","status":"proposed","context":"c","decision":"d","consequences":"x","alternatives":"y"}'),
    ("create-decision-empty-title", "POST", "/api/decisions", '{"title":""}'),
    ("create-decision-non-string", "POST", "/api/decisions", '{"title":"D2","status":1}'),
    ("put-decision", "PUT", "/api/decisions/decision-1", '{"title":"Adopt Fuse v2"}'),
    ("put-decision-unknown-field", "PUT", "/api/decisions/decision-1", '{"title":"x","bogus":1}'),
    ("put-decision-missing", "PUT", "/api/decisions/missing", '{"title":"x"}'),
    ("put-decision-status", "PUT", "/api/decisions/decision-2", '{"status":"accepted"}'),
    ("promote-answer", "POST", "/api/tasks/task-12/promote-answer", '{"index":1,"title":"Use shared store","decision":"Use shared store"}'),
    ("archive-decision", "POST", "/api/decisions/decision-1/archive", None),
    ("archive-decision-missing", "POST", "/api/decisions/missing/archive", None),
    ("archive-document", "POST", "/api/docs/doc-1/archive", None),
    ("archive-document-missing", "POST", "/api/docs/missing/archive", None),
    ("create-document", "POST", "/api/docs", '{"title":"New Doc","content":"body"}'),
    ("create-document-empty-title", "POST", "/api/docs", '{"title":""}'),
    ("put-document", "PUT", "/api/docs/doc-1", '{"content":"changed"}'),
    ("put-document-unknown-field", "PUT", "/api/docs/doc-1", '{"bogus":1}'),
    ("put-document-non-string-content", "PUT", "/api/docs/doc-1", '{"content":5}'),
    ("put-document-missing", "PUT", "/api/docs/missing", '{"content":"x"}'),
    ("put-document-file", "PUT", "/api/document-files?path=Plain%20Note.md", '{"content":"changed file"}'),
    ("put-document-file-title", "PUT", "/api/document-files?path=Plain%20Note.md", '{"title":"Plain Note"}'),
    ("open-project-file", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/config.yml"}'),
    ("open-project-file-outside", "POST", "/api/project-file/open-in-editor", '{"path":"../outside.txt"}'),
    ("open-project-file-absolute", "POST", "/api/project-file/open-in-editor", '{"path":"/etc/passwd"}'),
    ("open-project-file-missing", "POST", "/api/project-file/open-in-editor", '{"path":"missing"}'),
    ("open-project-file-folder", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/tasks"}'),
    ("open-project-file-empty", "POST", "/api/project-file/open-in-editor", '{"path":""}'),
    ("open-project-file-no-path", "POST", "/api/project-file/open-in-editor", "{}"),
    ("open-project-file-invalid-json", "POST", "/api/project-file/open-in-editor", "notjson"),
    ("open-project-file-escape-link", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/docs/escape-link.md"}'),
    ("open-project-file-broken-link", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/docs/broken-link.md"}'),
    ("open-project-file-dot", "POST", "/api/project-file/open-in-editor", '{"path":"."}'),
    ("open-project-file-double-slash", "POST", "/api/project-file/open-in-editor", '{"path":"backlog//config.yml"}'),
    ("open-project-file-dir-slash", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/docs/"}'),
    ("open-project-file-null-path", "POST", "/api/project-file/open-in-editor", '{"path":null}'),
    ("open-project-file-number-path", "POST", "/api/project-file/open-in-editor", '{"path":5}'),
    ("open-project-file-array-body", "POST", "/api/project-file/open-in-editor", "[]"),
    ("open-document-file", "POST", "/api/document-files/open-in-editor?path=Plain%20Note.md", None),
    ("open-document-file-traversal", "POST", "/api/document-files/open-in-editor?path=../config.yml", None),
    ("open-document-file-encoded-traversal", "POST", "/api/document-files/open-in-editor?path=..%2Fconfig.yml", None),
    ("open-document-file-missing", "POST", "/api/document-files/open-in-editor?path=missing.md", None),
    ("open-document-file-empty-path", "POST", "/api/document-files/open-in-editor?path=", None),
    ("open-document-file-managed-path", "POST", "/api/document-files/open-in-editor?path=doc-1%20-%20Architecture.md", None),
    ("open-document-file-non-markdown", "POST", "/api/document-files/open-in-editor?path=notes.txt", None),
    ("open-document-file-absolute", "POST", "/api/document-files/open-in-editor?path=/etc/passwd", None),
    ("open-document-file-nested", "POST", "/api/document-files/open-in-editor?path=sub/../Plain%20Note.md", None),
    ("open-document-file-first-query", "POST", "/api/document-files/open-in-editor?path=Plain%20Note.md&path=missing.md", None),
    ("open-document-file-body-ignored", "POST", "/api/document-files/open-in-editor", '{"path":"Plain Note.md"}'),
    ("open-document", "POST", "/api/docs/doc-1/open-in-editor", None),
    ("open-document-missing", "POST", "/api/docs/missing/open-in-editor", None),
    ("open-document-file-selector", "POST", "/api/docs/Plain%20Note.md/open-in-editor", None),
    ("open-decision", "POST", "/api/decisions/decision-2/open-in-editor", None),
    ("open-decision-missing", "POST", "/api/decisions/missing/open-in-editor", None),
    ("method-get-init", "GET", "/api/init", None),
    ("method-post-version", "POST", "/api/version", None),
    ("method-put-search", "PUT", "/api/search", "{}"),
    ("init-null-body", "POST", "/api/init", "null"),
    ("create-milestone-title-number", "POST", "/api/milestones", '{"title":5}'),
    ("create-milestone-title-object", "POST", "/api/milestones", '{"title":{}}'),
    ("create-milestone-null-body", "POST", "/api/milestones", "null"),
    ("create-milestone-empty-body", "POST", "/api/milestones", ""),
    ("create-milestone-array-body", "POST", "/api/milestones", "[]"),
    ("put-task-array-noop", "PUT", "/api/tasks/task-1", "[]"),
    ("put-task-null-body", "PUT", "/api/tasks/task-1", "null"),
    ("put-task-invalid-json", "PUT", "/api/tasks/task-1", "notjson"),
    ("post-task-invalid-json", "POST", "/api/tasks", "notjson"),
    ("put-task-acceptance-items", "PUT", "/api/tasks/task-1", '{"acceptanceCriteriaItems":[{"text":"AC one","checked":true},{"text":"","checked":false},{"text":"AC two","checked":false}]}'),
    ("put-task-dod-add-check", "PUT", "/api/tasks/task-1", '{"definitionOfDoneAdd":["DOD extra"],"definitionOfDoneCheck":[1]}'),
    ("put-task-dod-remove-negative", "PUT", "/api/tasks/task-1", '{"definitionOfDoneRemove":[-1]}'),
    ("put-task-dod-remove-bad-type", "PUT", "/api/tasks/task-1", '{"definitionOfDoneRemove":["x"]}'),
    ("put-task-milestone-clear", "PUT", "/api/tasks/task-1", '{"milestone":null,"project":null}'),
    ("put-task-self-dependency", "PUT", "/api/tasks/task-1", '{"dependencies":["task-1"]}'),
    ("put-task-comments-ask", "PUT", "/api/tasks/task-1", '{"commentsAppend":["note"],"commentAuthor":"ana"}'),
    ("put-task-ask-question", "PUT", "/api/tasks/task-1", '{"askQuestion":{"body":"Q?","author":"ana"}}'),
    ("post-task-acceptance-items", "POST", "/api/tasks", '{"title":"AC Task","acceptanceCriteriaItems":[{"text":"first","checked":true}],"definitionOfDoneAdd":["extra"],"disableDefinitionOfDoneDefaults":true}'),
    ("post-task-null-body", "POST", "/api/tasks", "null"),
    ("post-task-array-body", "POST", "/api/tasks", "[]"),
    ("put-task-dependencies-object", "PUT", "/api/tasks/task-1", '{"dependencies":[{"id":"task-2"}]}'),
    ("put-task-dependencies-number", "PUT", "/api/tasks/task-1", '{"dependencies":[123]}'),
    ("put-task-dependencies-null", "PUT", "/api/tasks/task-1", '{"dependencies":[null]}'),
    ("put-task-dependencies-nested", "PUT", "/api/tasks/task-1", '{"dependencies":[["task-2"]]}'),
    ("put-task-labels-number", "PUT", "/api/tasks/task-1", '{"labels":[123]}'),
    ("put-task-labels-mixed-types", "PUT", "/api/tasks/task-1", '{"labels":[123,true,null,{"x":1}]}'),
    ("put-task-references-number", "PUT", "/api/tasks/task-1", '{"references":[123]}'),
    ("put-task-modified-files-number", "PUT", "/api/tasks/task-1", '{"modifiedFiles":[123]}'),
    ("put-task-assignee-number", "PUT", "/api/tasks/task-1", '{"assignee":[123]}'),
    ("put-task-dependencies-scalar", "PUT", "/api/tasks/task-1", '{"dependencies":"task-2"}'),
    ("put-task-labels-scalar", "PUT", "/api/tasks/task-1", '{"labels":"x"}'),
    ("post-task-dependencies-number", "POST", "/api/tasks", '{"title":"Coerce Dep Number","dependencies":[123]}'),
    ("post-task-dependencies-object", "POST", "/api/tasks", '{"title":"Coerce Dep Object","dependencies":[{"id":"task-2"}]}'),
    ("post-task-dependencies-nested", "POST", "/api/tasks", '{"title":"Coerce Dep Nested","dependencies":[["task-2"]]}'),
    ("post-task-dependencies-scalar", "POST", "/api/tasks", '{"title":"Coerce Dep Scalar","dependencies":"task-2"}'),
    ("post-task-dependencies-scalar-number", "POST", "/api/tasks", '{"title":"Coerce Dep Scalar Number","dependencies":123}'),
    ("post-task-labels-number", "POST", "/api/tasks", '{"title":"Coerce Labels Number","labels":[123]}'),
    ("post-task-labels-null-element", "POST", "/api/tasks", '{"title":"Coerce Labels Null","labels":[null]}'),
    ("post-task-labels-scalar", "POST", "/api/tasks", '{"title":"Coerce Labels Scalar","labels":"x"}'),
    ("post-task-assignee-null", "POST", "/api/tasks", '{"title":"Coerce Assignee Null","assignee":null}'),
    ("post-task-references-number", "POST", "/api/tasks", '{"title":"Coerce References Number","references":[123]}'),
    ("post-task-modified-files-number", "POST", "/api/tasks", '{"title":"Coerce Modified Number","modifiedFiles":[123]}'),
    ("reorder-task-number-id", "POST", "/api/tasks/reorder", '{"taskId":"task-12","targetStatus":"To Do","orderedTaskIds":[123,"task-12","task-2"]}'),
    ("reorder-task-only-number", "POST", "/api/tasks/reorder", '{"taskId":"task-12","targetStatus":"To Do","orderedTaskIds":[123]}'),
    ("reorder-task-null-id", "POST", "/api/tasks/reorder", '{"taskId":"task-12","targetStatus":"To Do","orderedTaskIds":[null,"task-12","task-2"]}'),
    ("move-task-number-id", "POST", "/api/tasks/move", '{"taskIds":[123,"task-12"],"targetStatus":"Done"}'),
    ("put-task-acceptance-items-nonstring-text", "PUT", "/api/tasks/task-1", '{"acceptanceCriteriaItems":[{"text":123,"checked":true},123,null]}'),
    ("put-task-dod-add-and-comments-number", "PUT", "/api/tasks/task-1", '{"definitionOfDoneAdd":[123],"commentsAppend":[456]}'),
    ("put-config-definition-of-done-number", "PUT", "/api/config", '{"definitionOfDone":[123]}'),
    ("put-config-definition-of-done-scalar", "PUT", "/api/config", '{"definitionOfDone":"x"}'),
    ("put-task-labels-nested-multi", "PUT", "/api/tasks/task-1", '{"labels":[["a","b"]]}'),
    ("put-task-labels-comma-value", "PUT", "/api/tasks/task-1", '{"labels":["a,b"]}'),
    ("post-task-labels-nested-multi", "POST", "/api/tasks", '{"title":"Nested Labels Multi","labels":[["a","b"]]}'),
    ("post-task-labels-comma-value", "POST", "/api/tasks", '{"title":"Comma Labels Value","labels":["a,b"]}'),
    ("put-task-assignee-nested-multi", "PUT", "/api/tasks/task-1", '{"assignee":[["a","b"]]}'),
    ("put-task-assignee-comma-value", "PUT", "/api/tasks/task-1", '{"assignee":["a,b"]}'),
    ("post-task-assignee-nested-multi", "POST", "/api/tasks", '{"title":"Nested Assignee Multi","assignee":[["a","b"]]}'),
    ("post-task-assignee-comma-value", "POST", "/api/tasks", '{"title":"Comma Assignee Value","assignee":["a,b"]}'),
    ("put-task-references-nested-multi", "PUT", "/api/tasks/task-1", '{"references":[["a","b"]]}'),
    ("put-task-references-comma-value", "PUT", "/api/tasks/task-1", '{"references":["a,b"]}'),
    ("post-task-references-nested-multi", "POST", "/api/tasks", '{"title":"Nested References Multi","references":[["a","b"]]}'),
    ("post-task-references-comma-value", "POST", "/api/tasks", '{"title":"Comma References Value","references":["a,b"]}'),
    ("put-task-modified-files-nested-multi", "PUT", "/api/tasks/task-1", '{"modifiedFiles":[["a","b"]]}'),
    ("put-task-modified-files-comma-value", "PUT", "/api/tasks/task-1", '{"modifiedFiles":["a,b"]}'),
    ("post-task-modified-files-nested-multi", "POST", "/api/tasks", '{"title":"Nested Modified Multi","modifiedFiles":[["a","b"]]}'),
    ("post-task-modified-files-comma-value", "POST", "/api/tasks", '{"title":"Comma Modified Value","modifiedFiles":["a,b"]}'),
    ("post-task-dependencies-nested-multi", "POST", "/api/tasks", '{"title":"Nested Dependencies Multi","dependencies":[["task-3","task-10"]]}'),
    ("post-task-dependencies-comma-value", "POST", "/api/tasks", '{"title":"Comma Dependencies Value","dependencies":["task-3,task-10"]}'),
]

# Cold sequences: each scenario runs against a freshly started pair of
# servers whose only readiness probe is GET /api/status (which initializes
# neither content store), so the first step observes the cold metadata
# state exactly as a client that has not read anything yet. They pin the
# 'lastModified' inclusion rule of a detail read after a failed update:
# the mutation load initializes the oracle content store before validating,
# so the next detail read drops the cached metadata for every task, while
# request-level rejections and creates never initialize it.
COLD_SCENARIOS: list[tuple[str, list[tuple[str, str, str, str | None]]]] = [
    ("detail-control", [("get-task", "GET", "/api/tasks/task-1", None)]),
    (
        "put-object-dependency-detail",
        [
            ("put-object-dependency", "PUT", "/api/tasks/task-1", '{"dependencies":[{"id":"task-2"}]}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-object-dependency-other-detail",
        [
            ("put-object-dependency", "PUT", "/api/tasks/task-1", '{"dependencies":[{"id":"task-2"}]}'),
            ("get-other-task-after", "GET", "/api/tasks/task-2", None),
        ],
    ),
    (
        "put-object-dependency-list",
        [
            ("put-object-dependency", "PUT", "/api/tasks/task-1", '{"dependencies":[{"id":"task-2"}]}'),
            ("list-tasks-after", "GET", "/api/tasks", None),
        ],
    ),
    (
        "put-self-dependency-detail",
        [
            ("put-self-dependency", "PUT", "/api/tasks/task-1", '{"dependencies":["task-1"]}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-stale-revision-detail",
        [
            ("put-stale-revision", "PUT", "/api/tasks/task-1", '{"title":"Stale","expectedRevision":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-missing-dependency-detail",
        [
            ("put-missing-dependency", "PUT", "/api/tasks/task-1", '{"dependencies":["task-999"]}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-not-found-detail",
        [
            ("put-not-found", "PUT", "/api/tasks/task-404", '{"title":"x"}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-archived-detail",
        [
            ("put-archived", "PUT", "/api/tasks/task-3", '{"title":"Nope"}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "post-failed-detail",
        [
            ("post-empty-title", "POST", "/api/tasks", '{"title":""}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-early-revision-detail",
        [
            ("put-empty-revision", "PUT", "/api/tasks/task-1", '{"expectedRevision":""}'),
            ("get-task-after", "GET", "/api/tasks/task-1", None),
        ],
    ),
    (
        "put-ok-other-detail",
        [
            ("put-title", "PUT", "/api/tasks/task-1", '{"title":"Renamed"}'),
            ("get-other-task-after", "GET", "/api/tasks/task-2", None),
        ],
    ),
]

TERMINAL_EDITOR_CASES: list[tuple[str, str, str, str | None]] = [
    ("open-project-file-terminal", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/config.yml"}'),
    ("open-document-file-terminal", "POST", "/api/document-files/open-in-editor?path=Plain%20Note.md", None),
    ("open-document-terminal", "POST", "/api/docs/doc-1/open-in-editor", None),
    ("open-decision-terminal", "POST", "/api/decisions/decision-1/open-in-editor", None),
]

FAILED_EDITOR_CASES: list[tuple[str, str, str, str | None]] = [
    ("open-project-file-editor-failure", "POST", "/api/project-file/open-in-editor", '{"path":"backlog/config.yml"}'),
    ("open-document-file-editor-failure", "POST", "/api/document-files/open-in-editor?path=Plain%20Note.md", None),
]

# Routes owned by the repair surface: outside the certified scope of this cut.
MAINTENANCE_CASES: list[tuple[str, str, str | None]] = [
    ("GET", "/api/tasks/cleanup", None),
    ("GET", "/api/tasks/duplicates", None),
    ("POST", "/api/tasks/cleanup/execute", "{}"),
    ("POST", "/api/tasks/duplicates", "{}"),
]

NORMALIZATIONS = [
    "the absolute fixture root path is replaced by the placeholder <ROOT> "
    "before comparing JSON bodies and project files: both servers run on their own copy",
    "the version field of /api/version is replaced by <VERSION>: each build "
    "reports its own version string",
    "the GET channel compares the full canonical JSON body (all keys and list "
    "order), the HTTP status and the exact Content-Type; no field, message or "
    "list element is excluded",
    "non-JSON bodies (HTML shell, hashed client assets, unknown-route text) "
    "are compared byte-for-byte and recorded by SHA-256 digest",
    "the mutation and open-in-editor channels compare status, Content-Type and "
    "the full JSON body after replacing only values generated during the "
    "request: timestamps within ten minutes of the run become <TIMESTAMP>, "
    "generated UUIDs become <UUID>, and the derived task 'revision' field becomes "
    "<REVISION>; fixture timestamps and every field, message and key stay compared",
    "after every mutation step the normalized project tree of both servers is "
    "compared file by file with the same generated-timestamp and generated-UUID "
    "replacements, so the written files are compared as well",
]

LIMITATIONS = [
    "Git no versiona los mtimes del fixture: el runner copia el fixture y estampa de forma determinista el instante constante de la grabacion "
    f"({RECORDED_FIXTURE_MTIME_ISO}, 1797512666276000000 ns) antes de arrancar los servidores, de modo que 'lastModified' es estable entre copias sin normalizarlo.",
    "En las rutas mutantes el instante 'updatedDate'/'lastModified' y el identificador de promocion los genera cada servidor al ejecutar; la comparacion normaliza solo esos valores generados y despues comprueba que cada 'revision' devuelta por el candidato coincide con el SHA-256 del fichero referido por filePath.",
    "La inicializacion correcta de un proyecto sin configuracion se acredita en el driver Rust; la comparacion diferencial de /api/init cubre los rechazos 400 sobre un proyecto ya inicializado, que es el contrato observable del servidor oraculo en ese estado.",
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def fetch(
    port: int,
    method: str,
    path: str,
    body: str | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30,
) -> tuple[int, str, bytes]:
    url = f"http://127.0.0.1:{port}{path}"
    data = body.encode("utf-8") if body is not None else None
    request = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        request.add_header("Content-Type", "application/json")
    for name, value in (headers or {}).items():
        request.add_header(name, value)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, response.headers.get("Content-Type", ""), response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.headers.get("Content-Type", ""), error.read()
    except Exception as error:  # noqa: BLE001 - the failure is recorded as evidence
        return 0, "", str(error).encode("utf-8")


def raw_fetch(
    port: int, method: str, path: str, headers: dict[str, str] | None = None
) -> tuple[int, str, bytes]:
    """Sends an exact Host/Origin header over a raw socket."""
    lines = [f"{method} {path} HTTP/1.1", f"Host: {headers.pop('Host', '127.0.0.1') if headers else '127.0.0.1'}"]
    for name, value in (headers or {}).items():
        lines.append(f"{name}: {value}")
    lines.append("Connection: close")
    request = ("\r\n".join(lines) + "\r\n\r\n").encode("utf-8")
    with socket.create_connection(("127.0.0.1", port), timeout=10) as stream:
        stream.sendall(request)
        chunks = []
        while True:
            chunk = stream.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
    raw = b"".join(chunks)
    head, _, body = raw.partition(b"\r\n\r\n")
    head_lines = head.decode("latin-1").split("\r\n")
    status = 0
    if head_lines:
        parts = head_lines[0].split()
        if len(parts) > 1:
            status = int(parts[1])
    content_type = ""
    for line in head_lines[1:]:
        if line.lower().startswith("content-type:"):
            content_type = line.split(":", 1)[1].strip()
    return status, content_type, body


def normalize_json(value: object, root: str) -> object:
    if isinstance(value, str):
        return value.replace(root, "<ROOT>")
    if isinstance(value, list):
        return [normalize_json(entry, root) for entry in value]
    if isinstance(value, dict):
        return {key: normalize_json(entry, root) for key, entry in value.items()}
    return value


def diff_values(left: object, right: object, path: str = "$") -> list[str]:
    if type(left) is not type(right):
        return [f"{path}: type {type(left).__name__}={left!r} vs {type(right).__name__}={right!r}"]
    if isinstance(left, dict):
        out: list[str] = []
        for key in sorted(set(left) | set(right)):
            if key not in left:
                out.append(f"{path}.{key}: missing in candidate, oracle={right[key]!r}")
            elif key not in right:
                out.append(f"{path}.{key}: candidate={left[key]!r}, missing in oracle")
            else:
                out.extend(diff_values(left[key], right[key], f"{path}.{key}"))
        return out
    if isinstance(left, list):
        out = []
        if len(left) != len(right):
            out.append(f"{path}: length {len(left)} vs {len(right)}")
        for index in range(min(len(left), len(right))):
            out.extend(diff_values(left[index], right[index], f"{path}[{index}]"))
        return out
    if left != right:
        return [f"{path}: candidate={left!r} vs oracle={right!r}"]
    return []



TIMESTAMP_PATTERN = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z")
UUID_PATTERN = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
SHA256_PATTERN = re.compile(r"^[0-9a-f]{64}$")
GENERATED_TIMESTAMP_WINDOW_SECS = 600


def normalize_generated_timestamp(match: re.Match[str]) -> str:
    """Replaces only timestamps produced during the run, keeping fixture dates."""
    raw = match.group(0)
    parse_format = (
        "%Y-%m-%dT%H:%M:%S.%f%z" if "." in raw else "%Y-%m-%dT%H:%M:%S%z"
    )
    try:
        parsed = datetime.strptime(raw.replace("Z", "+00:00"), parse_format)
    except ValueError:
        return raw
    if abs(parsed.timestamp() - time.time()) <= GENERATED_TIMESTAMP_WINDOW_SECS:
        return "<TIMESTAMP>"
    return raw


def normalize_mutation_text(text: str, root: str) -> str:
    normalized = text.replace(root, "<ROOT>")
    normalized = TIMESTAMP_PATTERN.sub(normalize_generated_timestamp, normalized)
    return UUID_PATTERN.sub("<UUID>", normalized)


def normalize_mutation_value(value: object, root: str) -> object:
    if isinstance(value, str):
        return normalize_mutation_text(value, root)
    if isinstance(value, list):
        return [normalize_mutation_value(entry, root) for entry in value]
    if isinstance(value, dict):
        normalized: dict[str, object] = {}
        for key, entry in value.items():
            if (
                key == "revision"
                and isinstance(entry, str)
                and SHA256_PATTERN.match(entry)
            ):
                normalized[key] = "<REVISION>"
            else:
                normalized[key] = normalize_mutation_value(entry, root)
        return normalized
    return value


def snapshot_project_tree(root: Path) -> dict[str, str]:
    """Snapshots the project tree with the generated-value normalizations."""
    entries: dict[str, str] = {}
    for path in sorted(root.rglob("*")):
        relative = str(path.relative_to(root))
        if relative.startswith("backlog/.locks") or relative == ".locks":
            continue
        if path.is_symlink():
            entries[relative] = "symlink: -> " + normalize_mutation_text(
                os.readlink(path), str(root)
            )
        elif path.is_file():
            entries[relative] = normalize_mutation_text(
                path.read_text(encoding="utf-8", errors="replace"), str(root)
            )
    return entries


def changed_tree_paths(
    before: dict[str, str], after: dict[str, str]
) -> list[str]:
    return sorted(
        key
        for key in set(before) | set(after)
        if before.get(key) != after.get(key)
    )


def describe_tree_differences(
    candidate_tree: dict[str, str], oracle_tree: dict[str, str]
) -> list[str]:
    differences: list[str] = []
    for key in sorted(set(candidate_tree) | set(oracle_tree)):
        candidate_entry = candidate_tree.get(key)
        oracle_entry = oracle_tree.get(key)
        if candidate_entry == oracle_entry:
            continue
        if candidate_entry is None:
            differences.append(f"file {key}: missing in candidate")
            continue
        if oracle_entry is None:
            differences.append(f"file {key}: missing in oracle")
            continue
        differences.append(f"file {key}: content differs")
        diff = list(
            difflib.unified_diff(
                oracle_entry.splitlines(),
                candidate_entry.splitlines(),
                "oracle",
                "candidate",
                lineterm="",
            )
        )
        differences.extend(diff[:20])
        if len(differences) >= 80:
            break
    return differences[:80]


def candidate_revision_checks(
    content_type: str, payload: bytes, root: Path
) -> tuple[int, list[str]]:
    """Checks that every Candidate revision is the SHA-256 of its file."""
    if content_type.split(";")[0].strip().lower() != "application/json":
        return 0, []
    try:
        parsed = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return 0, []
    checked = 0
    mismatches: list[str] = []

    def walk(value: object) -> None:
        nonlocal checked
        if isinstance(value, dict):
            revision = value.get("revision")
            file_path = value.get("filePath")
            if (
                isinstance(revision, str)
                and SHA256_PATTERN.match(revision)
                and isinstance(file_path, str)
            ):
                path = Path(file_path)
                if not path.is_absolute():
                    path = root / path
                if path.is_file():
                    checked += 1
                    actual = hashlib.sha256(path.read_bytes()).hexdigest()
                    if actual != revision:
                        mismatches.append(
                            f"{file_path}: revision {revision} != sha256 {actual}"
                        )
                elif path.name:
                    checked += 1
                    mismatches.append(f"{file_path}: file missing for revision")
            for entry in value.values():
                walk(entry)
        elif isinstance(value, list):
            for entry in value:
                walk(entry)

    walk(parsed)
    return checked, mismatches


def run_differential_sequence(
    workspace: Path,
    binary: Path,
    oracle: Path,
    editor: str,
    cases: list[tuple[str, str, str, str | None]],
    channel: str,
    prefix: str,
) -> list[dict]:
    """Runs an ordered request sequence against both servers and diffs effects."""
    candidate_root = copy_fixture(FIXTURE, workspace / "candidate")
    oracle_root = copy_fixture(FIXTURE, workspace / "oracle")
    for root in (candidate_root, oracle_root):
        os.symlink("/etc/passwd", root / "backlog" / "docs" / "escape-link.md")
        os.symlink(
            root / "missing-target.md",
            root / "backlog" / "docs" / "broken-link.md",
        )
    candidate_port = free_port()
    oracle_port = free_port()
    env = {
        **os.environ,
        "EDITOR": editor,
        "BACKLOG_BROWSER_AUTO_OPEN": "false",
    }
    candidate = subprocess.Popen(
        [str(binary), "browser", "--port", str(candidate_port), "--host", "127.0.0.1"],
        cwd=candidate_root,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
        env=env,
    )
    oracle_process = subprocess.Popen(
        [
            str(oracle),
            "browser",
            "--port",
            str(oracle_port),
            "--host",
            "127.0.0.1",
            "--no-open",
        ],
        cwd=oracle_root,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
        env=env,
    )
    cases_out: list[dict] = []
    try:
        candidate_ready = wait_ready(candidate_port, "/api/status", candidate)
        oracle_ready = wait_ready(oracle_port, "/api/status", oracle_process)
        if not candidate_ready or not oracle_ready:
            for label, method, path, _body in cases:
                cases_out.append(
                    {
                        "id": f"{prefix}:{label}",
                        "channel": channel,
                        "status": "BLOCKED",
                        "method": method,
                        "path": path,
                        "reason": (
                            "the candidate server did not become ready"
                            if not candidate_ready
                            else "the oracle server did not become ready"
                        ),
                    }
                )
            return cases_out

        candidate_tree = snapshot_project_tree(candidate_root)
        oracle_tree = snapshot_project_tree(oracle_root)
        for label, method, path, body in cases:
            candidate_response = fetch(candidate_port, method, path, body)
            oracle_response = fetch(oracle_port, method, path, body)
            candidate_status, candidate_type, candidate_body = candidate_response
            oracle_status, oracle_type, oracle_body = oracle_response
            differences: list[str] = []
            detail: dict[str, object] = {}
            if candidate_status != oracle_status:
                differences.append(
                    f"status {candidate_status} vs {oracle_status}"
                )
            if candidate_type != oracle_type:
                differences.append(
                    f"content-type {candidate_type!r} vs {oracle_type!r}"
                )
            candidate_is_json = (
                candidate_type.split(";")[0].strip().lower() == "application/json"
            )
            oracle_is_json = (
                oracle_type.split(";")[0].strip().lower() == "application/json"
            )
            if candidate_is_json and oracle_is_json:
                try:
                    candidate_json = normalize_mutation_value(
                        json.loads(candidate_body.decode("utf-8")),
                        str(candidate_root),
                    )
                    oracle_json = normalize_mutation_value(
                        json.loads(oracle_body.decode("utf-8")),
                        str(oracle_root),
                    )
                    body_diff = diff_values(candidate_json, oracle_json)
                    differences.extend(body_diff)
                    detail["body_equal"] = not body_diff
                except (UnicodeDecodeError, json.JSONDecodeError) as error:
                    differences.append(f"invalid JSON body: {error}")
            else:
                candidate_text = normalize_mutation_text(
                    candidate_body.decode("utf-8", "replace"), str(candidate_root)
                )
                oracle_text = normalize_mutation_text(
                    oracle_body.decode("utf-8", "replace"), str(oracle_root)
                )
                if candidate_text != oracle_text:
                    differences.append(
                        "body differs: candidate="
                        f"{candidate_text[:200]!r} oracle={oracle_text[:200]!r}"
                    )
                detail["body_equal"] = candidate_text == oracle_text
            revision_checked, revision_mismatches = candidate_revision_checks(
                candidate_type, candidate_body, candidate_root
            )
            detail["revision_checked"] = revision_checked
            if revision_mismatches:
                differences.extend(
                    f"candidate revision mismatch: {entry}"
                    for entry in revision_mismatches[:10]
                )
            next_candidate_tree = snapshot_project_tree(candidate_root)
            next_oracle_tree = snapshot_project_tree(oracle_root)
            changed_candidate = changed_tree_paths(candidate_tree, next_candidate_tree)
            changed_oracle = changed_tree_paths(oracle_tree, next_oracle_tree)
            tree_equal = next_candidate_tree == next_oracle_tree
            file_effects: dict[str, object] = {
                "equal": tree_equal,
                "changed_paths_candidate": changed_candidate,
                "changed_paths_oracle": changed_oracle,
                "files_compared": len(next_oracle_tree),
            }
            if not tree_equal:
                file_differences = describe_tree_differences(
                    next_candidate_tree, next_oracle_tree
                )
                file_effects["differences"] = file_differences
                differences.append(
                    f"project tree differs in {len(file_differences)} reported lines"
                )
            candidate_tree = next_candidate_tree
            oracle_tree = next_oracle_tree
            status = (
                "PASS"
                if candidate_status == oracle_status
                and candidate_type == oracle_type
                and not differences
                else "FAIL"
            )
            if differences:
                detail["differences"] = differences[:25]
                detail["difference_count"] = len(differences)
            kind = (
                "init"
                if path.startswith("/api/init")
                else "asset"
                if path.startswith("/assets")
                else "open-in-editor"
                if "open-in-editor" in path
                else "mutation"
            )
            cases_out.append(
                {
                    "id": f"{prefix}:{label}",
                    "channel": channel,
                    "kind": kind,
                    "status": status,
                    "method": method,
                    "path": path,
                    "request_body": body,
                    "candidate": {
                        "status": candidate_status,
                        "content_type": candidate_type,
                    },
                    "oracle": {
                        "status": oracle_status,
                        "content_type": oracle_type,
                    },
                    "detail": detail,
                    "file_effects": file_effects,
                }
            )
    finally:
        for process in (candidate, oracle_process):
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
    return cases_out


def wait_ready(port: int, path: str, process: subprocess.Popen, timeout: float = 60.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if process.poll() is not None:
            return False
        status, _, _ = fetch(port, "GET", path, timeout=5)
        if status == 200:
            return True
        time.sleep(0.2)
    return False


def git_identity(worktree: Path) -> tuple[str, bool]:
    head = subprocess.run(
        ["git", "-C", str(worktree), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    status = subprocess.run(
        ["git", "-C", str(worktree), "status", "--porcelain"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    return head, bool(status)


def candidate_version(binary: Path) -> str:
    result = subprocess.run(
        [str(binary), "--version"], capture_output=True, text=True, check=False
    )
    return result.stdout.strip() or result.stderr.strip()


def run_cargo_tests(
    worktree: Path, arguments: list[str], label: str
) -> dict:
    command = ["cargo", "test", "--offline", *arguments]
    environment = dict(os.environ)
    environment.setdefault(
        "CARGO_TARGET_DIR", "/var/mnt/DiscoChino2-fast/cargo-targets-hdb-16fix"
    )
    result = subprocess.run(
        command,
        cwd=worktree,
        capture_output=True,
        text=True,
        check=False,
        env=environment,
    )
    cases = []
    for line in result.stdout.splitlines():
        stripped = line.strip()
        if stripped.startswith("test ") and stripped.endswith("... ok"):
            cases.append(
                {"name": stripped[5:].split("...")[0].strip(), "status": "PASS"}
            )
        elif stripped.startswith("test ") and "FAILED" in stripped:
            cases.append(
                {"name": stripped[5:].split("...")[0].strip(), "status": "FAIL"}
            )
    passed = sum(1 for case in cases if case["status"] == "PASS")
    failed = sum(1 for case in cases if case["status"] == "FAIL")
    return {
        "instrument": "cargo test --offline " + " ".join(arguments),
        "label": label,
        "exit_code": result.returncode,
        "passed": passed,
        "failed": failed,
        "cases": cases,
        "stderr_tail": result.stderr[-2000:] if result.returncode != 0 else "",
    }


def driver_case(driver: dict, names: list[str]) -> dict:
    by_name = {case["name"]: case["status"] for case in driver["cases"]}
    observed = {name: by_name.get(name, "MISSING") for name in names}
    passed = all(status == "PASS" for status in observed.values()) and driver["exit_code"] == 0
    return {"status": "PASS" if passed else "FAIL", "tests": observed}


def audit_project_file(address: int, audited_root: Path) -> list[dict]:
    cases: list[dict] = []
    os.symlink("/etc/passwd", audited_root / "backlog" / "docs" / "escape-link.md")
    os.symlink(
        audited_root / "missing-target.md",
        audited_root / "backlog" / "docs" / "broken-link.md",
    )

    def expect(case_id: str, path: str, status: int, message: str, contains: str | None, absent: str | None) -> None:
        observed_status, content_type, payload = fetch(address, "GET", path)
        text = payload.decode("utf-8", "replace")
        # Project-file errors answer with a JSON envelope carrying the message.
        try:
            parsed = json.loads(text)
        except ValueError:
            parsed = None
        error_message = (
            parsed.get("error") if isinstance(parsed, dict) else text
        )
        ok = observed_status == status and error_message == message
        if contains is not None:
            ok = ok and contains in text
        if absent is not None:
            ok = ok and absent not in text
        cases.append(
            {
                "id": case_id,
                "channel": "audited",
                "status": "PASS" if ok else "FAIL",
                "request": path,
                "expected_status": status,
                "observed_status": observed_status,
                "content_type": content_type,
                "observed_body": text[:200],
                "leak_checked": absent,
            }
        )

    expect(
        "audited:project-file-symlink-outside",
        "/api/project-file?path=backlog/docs/escape-link.md",
        403,
        "backlog/docs/escape-link.md is outside the project folder.",
        None,
        "root:",
    )
    expect(
        "audited:project-file-broken-symlink",
        "/api/project-file?path=backlog/docs/broken-link.md",
        404,
        "backlog/docs/broken-link.md is not in this checkout.",
        None,
        None,
    )
    expect(
        "audited:project-file-absolute-path",
        "/api/project-file?path=/etc/passwd",
        403,
        "/etc/passwd is outside the project folder.",
        None,
        "root:",
    )
    observed_status, content_type, payload = fetch(
        address, "GET", "/api/project-file?path=backlog/../backlog/config.yml"
    )
    text = payload.decode("utf-8", "replace")
    cases.append(
        {
            "id": "audited:project-file-relative-sibling",
            "channel": "audited",
            "status": "PASS"
            if observed_status == 200 and "project_name" in text and "backlog/../backlog/config.yml" in text
            else "FAIL",
            "request": "/api/project-file?path=backlog/../backlog/config.yml",
            "expected_status": 200,
            "observed_status": observed_status,
            "content_type": content_type,
            "observed_body_excerpt": text[:200],
        }
    )
    expect(
        "audited:project-file-folder",
        "/api/project-file?path=backlog/tasks",
        422,
        "backlog/tasks is a folder, not a file.",
        None,
        None,
    )
    expect(
        "audited:project-file-empty-path",
        "/api/project-file?path=",
        400,
        "The file path is empty or not valid.",
        None,
        None,
    )
    return cases


def audit_create_lock(address: int, audited_root: Path) -> dict:
    lock_dir = audited_root / "backlog" / ".locks" / "create"
    lock_dir.mkdir(parents=True, exist_ok=True)
    outcome: dict[str, object] = {}

    def create_request() -> None:
        outcome["create"] = fetch(
            address, "POST", "/api/tasks", json.dumps({"title": "Blocked by create lock"})
        )

    thread = threading.Thread(target=create_request, daemon=True)
    thread.start()
    time.sleep(0.35)
    started = time.monotonic()
    status, _, body = fetch(address, "GET", "/api/tasks")
    elapsed = time.monotonic() - started
    pending_alive = thread.is_alive()
    shutil.rmtree(lock_dir)
    thread.join(timeout=15)
    created = outcome.get("create")
    create_status = created[0] if created else 0
    create_body = created[2].decode("utf-8", "replace") if created else ""
    ok = (
        status == 200
        and elapsed < 1.0
        and pending_alive
        and create_status == 201
    )
    return {
        "id": "audited:create-lock-does-not-block-reads",
        "channel": "audited",
        "status": "PASS" if ok else "FAIL",
        "get_status": status,
        "get_elapsed_ms": round(elapsed * 1000, 1),
        "create_was_pending_before_release": pending_alive,
        "create_status_after_release": create_status,
        "create_body_excerpt": create_body[:200],
        "get_body_excerpt": body.decode("utf-8", "replace")[:200],
    }


def audit_stale_create_lock(address: int, audited_root: Path) -> dict:
    lock_dir = audited_root / "backlog" / ".locks" / "create"
    lock_dir.mkdir(parents=True, exist_ok=True)
    old = time.time() - 25
    os.utime(lock_dir, (old, old))
    started = time.monotonic()
    status, _, body = fetch(
        address, "POST", "/api/tasks", json.dumps({"title": "Reclaims the stale lock"})
    )
    elapsed = time.monotonic() - started
    ok = status == 201 and elapsed < 5.0
    return {
        "id": "audited:create-lock-stale-recovery",
        "channel": "audited",
        "status": "PASS" if ok else "FAIL",
        "status_code": status,
        "elapsed_ms": round(elapsed * 1000, 1),
        "body_excerpt": body.decode("utf-8", "replace")[:200],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="HDB-16 receipt")
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--output", default=str(REPO / "compat" / "evidence" / "hdb-16" / "receipt.json"))
    parser.add_argument("--worktree", default=str(REPO))
    parser.add_argument("--skip-oracle", action="store_true")
    arguments = parser.parse_args()

    binary = Path(arguments.candidate_bin).resolve()
    worktree = Path(arguments.worktree).resolve()
    head, dirty = git_identity(worktree)

    cases: list[dict] = []
    with tempfile.TemporaryDirectory(prefix="hdb16-") as workspace:
        candidate_root = copy_fixture(FIXTURE, Path(workspace) / "candidate")
        oracle_root = copy_fixture(FIXTURE, Path(workspace) / "oracle")
        audited_root = copy_fixture(FIXTURE, Path(workspace) / "audited")
        candidate_port = free_port()
        oracle_port = free_port()
        audited_port = free_port()
        candidate = subprocess.Popen(
            [str(binary), "browser", "--port", str(candidate_port), "--host", "127.0.0.1"],
            cwd=candidate_root,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        oracle = None
        audited = None
        try:
            candidate_ready = wait_ready(candidate_port, "/api/status", candidate)
            if not arguments.skip_oracle and ORACLE is not None:
                oracle = subprocess.Popen(
                    [
                        str(ORACLE),
                        "browser",
                        "--port",
                        str(oracle_port),
                        "--host",
                        "127.0.0.1",
                        "--no-open",
                    ],
                    cwd=oracle_root,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    env={**os.environ, "BACKLOG_BROWSER_AUTO_OPEN": "false"},
                )
                oracle_ready = wait_ready(oracle_port, "/api/status", oracle)
            else:
                oracle_ready = False

            for method, path, body in DIFFERENTIAL_CASES:
                candidate_response = fetch(candidate_port, method, path, body)
                case_id = f"http:{method} {path}"
                if not candidate_ready:
                    cases.append(
                        {
                            "id": case_id,
                            "channel": "http",
                            "status": "BLOCKED",
                            "reason": "the candidate server did not become ready",
                        }
                    )
                    continue
                if not oracle_ready:
                    cases.append(
                        {
                            "id": case_id,
                            "channel": "http",
                            "status": "BLOCKED",
                            "reason": "the oracle server did not become ready",
                            "candidate": {
                                "status": candidate_response[0],
                                "content_type": candidate_response[1],
                            },
                        }
                    )
                    continue
                oracle_response = fetch(oracle_port, method, path, body)
                candidate_status, candidate_type, candidate_body = candidate_response
                oracle_status, oracle_type, oracle_body = oracle_response
                detail: dict[str, object] = {}
                differences: list[str] = []
                if candidate_status != oracle_status:
                    differences.append(f"status {candidate_status} vs {oracle_status}")
                if candidate_type != oracle_type:
                    differences.append(f"content-type {candidate_type!r} vs {oracle_type!r}")
                is_json = (
                    candidate_type.split(";")[0].strip().lower() == "application/json"
                    and oracle_type.split(";")[0].strip().lower() == "application/json"
                )
                if is_json:
                    try:
                        candidate_json = normalize_json(
                            json.loads(candidate_body.decode("utf-8")), str(candidate_root)
                        )
                        oracle_json = normalize_json(
                            json.loads(oracle_body.decode("utf-8")), str(oracle_root)
                        )
                        if path == "/api/version":
                            if isinstance(candidate_json, dict) and "version" in candidate_json:
                                candidate_json["version"] = "<VERSION>"
                            if isinstance(oracle_json, dict) and "version" in oracle_json:
                                oracle_json["version"] = "<VERSION>"
                        differences.extend(diff_values(candidate_json, oracle_json))
                        detail["body_equal"] = not differences
                        detail["body_sha256_candidate"] = sha256_bytes(
                            json.dumps(candidate_json, sort_keys=True, ensure_ascii=False).encode("utf-8")
                        )
                        detail["body_sha256_oracle"] = sha256_bytes(
                            json.dumps(oracle_json, sort_keys=True, ensure_ascii=False).encode("utf-8")
                        )
                    except (UnicodeDecodeError, json.JSONDecodeError) as error:
                        differences.append(f"invalid JSON body: {error}")
                else:
                    if candidate_body != oracle_body:
                        differences.append(
                            f"body bytes differ: candidate {len(candidate_body)} B vs oracle {len(oracle_body)} B"
                        )
                    detail["body_equal"] = candidate_body == oracle_body
                    detail["body_sha256_candidate"] = sha256_bytes(candidate_body)
                    detail["body_sha256_oracle"] = sha256_bytes(oracle_body)
                    detail["body_bytes"] = len(candidate_body)
                if differences:
                    detail["differences"] = differences[:25]
                    detail["difference_count"] = len(differences)
                status = (
                    "PASS"
                    if candidate_status == oracle_status
                    and candidate_type == oracle_type
                    and not differences
                    else "FAIL"
                )
                cases.append(
                    {
                        "id": case_id,
                        "channel": "http",
                        "status": status,
                        "candidate": {
                            "status": candidate_status,
                            "content_type": candidate_type,
                        },
                        "oracle": {
                            "status": oracle_status,
                            "content_type": oracle_type,
                        },
                        "detail": detail,
                    }
                )

            if not candidate_ready:
                cases.append(
                    {
                        "id": "audited:server-not-ready",
                        "channel": "audited",
                        "status": "BLOCKED",
                        "reason": "the candidate server did not become ready",
                    }
                )
            else:
                for method, path, body in MAINTENANCE_CASES:
                    response = fetch(candidate_port, method, path, body)
                    honest = response[0] == 501 and b"error" in response[2]
                    cases.append(
                        {
                            "id": f"http:{method} {path}",
                            "channel": "audited",
                            "status": "PASS" if honest else "FAIL",
                            "scope": "PAR-21 out of the certified scope of this cut",
                            "candidate": {
                                "status": response[0],
                                "content_type": response[1],
                            },
                        }
                    )

                host_headers = {"Host": "evil.example.com"}
                host_status, host_type, host_body = raw_fetch(
                    candidate_port, "GET", "/api/tasks", host_headers
                )
                oracle_host = None
                if oracle is not None and oracle_ready:
                    oracle_host = raw_fetch(
                        oracle_port, "GET", "/api/tasks", {"Host": "evil.example.com"}
                    )
                host_ok = (
                    host_status == 403
                    and host_type == "text/plain;charset=utf-8"
                    and host_body == b"Forbidden"
                    and (oracle_host is None or oracle_host[0] == 403)
                )
                cases.append(
                    {
                        "id": "audited:host-guard",
                        "channel": "audited",
                        "status": "PASS" if host_ok else "FAIL",
                        "request": "Host: evil.example.com",
                        "expected_status": 403,
                        "observed_status": host_status,
                        "content_type": host_type,
                        "body": host_body.decode("utf-8", "replace"),
                        "oracle_status": oracle_host[0] if oracle_host else None,
                    }
                )
                origin_headers = {"Host": "127.0.0.1", "Origin": "http://evil.example.com"}
                origin_status, _, origin_body = raw_fetch(
                    candidate_port, "GET", "/api/tasks", dict(origin_headers)
                )
                cases.append(
                    {
                        "id": "audited:origin-guard",
                        "channel": "audited",
                        "status": "PASS" if origin_status == 403 else "FAIL",
                        "request": "Origin: http://evil.example.com",
                        "expected_status": 403,
                        "observed_status": origin_status,
                        "body": origin_body.decode("utf-8", "replace"),
                    }
                )

                audited = subprocess.Popen(
                    [str(binary), "browser", "--port", str(audited_port), "--host", "127.0.0.1"],
                    cwd=audited_root,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                )
                if wait_ready(audited_port, "/api/status", audited):
                    cases.extend(audit_project_file(audited_port, audited_root))
                    cases.append(audit_create_lock(audited_port, audited_root))
                    cases.append(audit_stale_create_lock(audited_port, audited_root))

                    created = fetch(
                        audited_port,
                        "POST",
                        "/api/tasks",
                        json.dumps({"title": "Receipt task"}),
                    )
                    task_id = ""
                    try:
                        task_id = json.loads(created[2].decode("utf-8")).get("id", "")
                    except (UnicodeDecodeError, json.JSONDecodeError):
                        task_id = ""
                    stale = fetch(
                        audited_port,
                        "PUT",
                        f"/api/tasks/{task_id}",
                        json.dumps(
                            {
                                "title": "Stale receipt edit",
                                "expectedRevision": "0" * 64,
                            }
                        ),
                    )
                    cases.append(
                        {
                            "id": "audited:conflict-on-stale-revision",
                            "channel": "audited",
                            "status": "PASS" if stale[0] == 409 else "FAIL",
                            "expected_status": 409,
                            "observed_status": stale[0],
                            "create_status": created[0],
                            "body_excerpt": stale[2].decode("utf-8", "replace")[:200],
                        }
                    )
                else:
                    cases.append(
                        {
                            "id": "audited:audited-server-not-ready",
                            "channel": "audited",
                            "status": "BLOCKED",
                            "reason": "the audited candidate server did not become ready",
                        }
                    )
        finally:
            for process in (candidate, oracle, audited):
                if process is None:
                    continue
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()

    if ORACLE is not None and ORACLE.exists() and not arguments.skip_oracle:
        with tempfile.TemporaryDirectory(prefix="hdb16-mutations-") as workspace:
            cases.extend(
                run_differential_sequence(
                    Path(workspace),
                    binary,
                    ORACLE,
                    "true",
                    MUTATION_CASES,
                    "differential",
                    "differential",
                )
            )
        for scenario, steps in COLD_SCENARIOS:
            with tempfile.TemporaryDirectory(prefix=f"hdb16-{scenario}-") as workspace:
                cases.extend(
                    run_differential_sequence(
                        Path(workspace),
                        binary,
                        ORACLE,
                        "true",
                        steps,
                        "cold",
                        f"cold:{scenario}",
                    )
                )
        for editor, editor_cases, prefix in [
            ("nano", TERMINAL_EDITOR_CASES, "open-in-editor:terminal"),
            ("false", FAILED_EDITOR_CASES, "open-in-editor:failed"),
            (
                "missing-hdb16-editor",
                FAILED_EDITOR_CASES,
                "open-in-editor:missing",
            ),
        ]:
            with tempfile.TemporaryDirectory(prefix="hdb16-editor-") as workspace:
                cases.extend(
                    run_differential_sequence(
                        Path(workspace),
                        binary,
                        ORACLE,
                        editor,
                        editor_cases,
                        "open-in-editor",
                        prefix,
                    )
                )
    else:
        cases.append(
            {
                "id": "differential:oracle-unavailable",
                "channel": "differential",
                "status": "BLOCKED",
                "reason": "the pinned oracle is unavailable or --skip-oracle was passed",
            }
        )

    workspace_tests = run_cargo_tests(
        worktree, ["-p", "hodei-boards", "--test", "api_local"], "api_local"
    )
    cases.append(
        {
            "id": "audited:websocket-contract-driver",
            "channel": "audited",
            "status": "PASS"
            if workspace_tests["failed"] == 0
            and workspace_tests["passed"] > 0
            and workspace_tests["exit_code"] == 0
            else "FAIL",
            "driver": workspace_tests,
            "scope": (
                "WebSocket upgrade, external edit, reconnection, configuration "
                "change, single-event local writes, project-file boundary, "
                "create-lock containment and stale recovery are covered by the "
                "Rust driver"
            ),
        }
    )
    for case_id, names in [
        (
            "audited:websocket-single-event",
            ["a_local_mutation_emits_one_tasks_updated_event"],
        ),
        (
            "audited:create-lock-containment-driver",
            [
                "reads_are_not_blocked_by_a_held_create_lock",
                "a_stale_create_lock_is_reclaimed_after_the_stale_interval",
            ],
        ),
        (
            "audited:project-file-boundary-driver",
            ["the_project_file_boundary_rejects_escapes_and_reports_missing"],
        ),
        (
            "audited:websocket-external-edit-and-reconnection-driver",
            ["the_websocket_reports_external_edits_and_survives_a_reconnection"],
        ),
        (
            "audited:oracle-field-contracts",
            [
                "put_and_create_map_core_fields_and_oracle_errors",
                "task_list_and_search_preserve_repeated_parameters_and_validation",
                "method_and_error_shapes_follow_the_oracle",
            ],
        ),
        (
            "audited:websocket-loading-sequence-and-noop-events",
            [
                "the_websocket_reports_external_edits_and_survives_a_reconnection",
                "a_local_mutation_emits_one_tasks_updated_event",
                "watcher_ignores_touches_and_idempotent_config_writes",
                "put_task_rejects_empty_title_and_reports_cached_last_modified",
            ],
        ),
    ]:
        verdict = driver_case(workspace_tests, names)
        cases.append(
            {
                "id": case_id,
                "channel": "audited",
                "status": verdict["status"],
                "tests": verdict["tests"],
            }
        )

    browser_tests = run_cargo_tests(
        worktree, ["-p", "hodei-boards", "--lib", "browser::tests"], "browser_unit"
    )
    browser_verdict = driver_case(
        browser_tests,
        [
            "browser::tests::numeric_hosts_bind_as_given",
            "browser::tests::hostnames_resolve_through_the_system_resolver",
            "browser::tests::an_unresolvable_host_is_reported",
        ],
    )
    cases.append(
        {
            "id": "audited:host-resolution-driver",
            "channel": "audited",
            "status": browser_verdict["status"],
            "tests": browser_verdict["tests"],
            "driver": browser_tests,
        }
    )

    passed = sum(1 for case in cases if case["status"] == "PASS")
    failed = sum(1 for case in cases if case["status"] == "FAIL")
    blocked = sum(1 for case in cases if case["status"] == "BLOCKED")
    receipt = {
        "schema": "hodei-boards/hdb16-receipt@3",
        "task": "HDB-16",
        "surface": "PAR-13",
        "workspace": {"head": head, "dirty": dirty},
        "fixture": str(FIXTURE.relative_to(REPO)),
        "candidate": {
            "binary": str(binary),
            "version": candidate_version(binary),
            "sha256": sha256_file(binary),
        },
        "oracle": {
            "binary": str(ORACLE) if ORACLE else "",
            "sha256": sha256_file(ORACLE) if ORACLE and ORACLE.exists() else "",
        },
        "normalizations": NORMALIZATIONS,
        "limitations": LIMITATIONS,
        "cases": cases,
        "summary": {
            "total": len(cases),
            "passed": passed,
            "failed": failed,
            "blocked": blocked,
        },
    }
    output = Path(arguments.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(receipt["summary"], ensure_ascii=False))
    return 0 if failed == 0 and blocked == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
