#!/usr/bin/env python3
"""Parity receipt for HDB-17 (PAR-12): the MCP stdio contract.

The runner speaks the MCP protocol over stdio against both the pinned oracle
and the candidate build. Sessions are persistent: it compares initialization,
tool metadata and schemas, workflow resources, protocol and tool errors, every
tool family with its file effects, project roots and pin, init-required,
cancellation, process shutdown and the agent instruction commands.
"""

import argparse
import difflib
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
import threading
import time

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ORACLE_NAME = 'backlog-oracle-236629be'
FIXTURE = os.path.join(REPO_ROOT, 'compat', 'fixtures', 'hdb16-populated')
CONFIG_TOOLS = ('task_create', 'task_edit', 'task_list', 'task_search')

UUID_RE = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}', re.I)
ISO_RE = re.compile(r'20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ')
TS_RE = re.compile(r'20\d\d-\d\d-\d\d \d\d:\d\d')
DATE_RE = re.compile(r'20\d\d-\d\d-\d\d')


def find_oracle():
    """Locate the pinned oracle under lab/oracle-bin above this checkout."""
    current = os.path.abspath(REPO_ROOT)
    while True:
        candidate = os.path.join(current, 'lab', 'oracle-bin', ORACLE_NAME)
        if os.path.isfile(candidate):
            return candidate
        parent = os.path.dirname(current)
        if parent == current:
            return None
        current = parent


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


def bases_of(base):
    values = []
    for value in (base, os.path.realpath(base)):
        if value and value not in values:
            values.append(value)
    return sorted(values, key=len, reverse=True)


def normalize_string(text, bases):
    for value in bases:
        text = text.replace(value, '<BASE>')
    text = UUID_RE.sub('<UUID>', text)
    text = ISO_RE.sub('<ISO>', text)
    text = TS_RE.sub('<TS>', text)
    text = DATE_RE.sub('<DATE>', text)
    return text


def normalize(value, base):
    bases = bases_of(base) if isinstance(base, str) else base
    if isinstance(value, dict):
        return {key: normalize(item, bases) for key, item in sorted(value.items())}
    if isinstance(value, list):
        return [normalize(item, bases) for item in value]
    if isinstance(value, str):
        return normalize_string(value, bases)
    return value


def json_text(value):
    return json.dumps(value, ensure_ascii=False, indent=1, sort_keys=True)


def difference(left, right, limit=4000):
    lines = list(
        difflib.unified_diff(
            json_text(left).splitlines(),
            json_text(right).splitlines(),
            'oracle',
            'candidate',
            lineterm='',
        )
    )
    text = '\n'.join(lines)
    if len(text) > limit:
        return text[:limit] + '\n... (truncated)'
    return text


def snapshot_tree(root):
    entries = {}
    for directory, dirs, files in os.walk(root):
        dirs.sort()
        files.sort()
        for name in files:
            path = os.path.join(directory, name)
            rel = os.path.relpath(path, root)
            with open(path, 'rb') as handle:
                raw = handle.read()
            try:
                entries[rel] = raw.decode('utf-8')
            except UnicodeDecodeError:
                entries[rel] = '<binary:' + hashlib.sha256(raw).hexdigest()[:16] + '>'
    return entries


class Client:
    """Persistent MCP client over stdio with roots auto-answer."""

    def __init__(self, command, cwd, env=None):
        self.process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=cwd,
            env=env,
        )
        self.transcript = []
        self.stdio_lines = []
        self.stderr_lines = []
        self.roots = []
        self.root_requests = 0
        self.next_id = 1
        self.lock = threading.Lock()
        self.write_lock = threading.Lock()
        self.reader = threading.Thread(target=self._read_stdout, daemon=True)
        self.errors = threading.Thread(target=self._read_stderr, daemon=True)
        self.reader.start()
        self.errors.start()

    def _read_stdout(self):
        for raw in self.process.stdout:
            text = raw.decode('utf-8', 'replace').rstrip('\n')
            with self.lock:
                self.stdio_lines.append(text)
            try:
                message = json.loads(text)
            except Exception:
                with self.lock:
                    self.transcript.append({'non_protocol': text})
                continue
            if message.get('method') == 'roots/list' and 'id' in message:
                with self.lock:
                    self.root_requests += 1
                    self.transcript.append({'server_request': 'roots/list'})
                    roots = [{'uri': 'file://' + root} for root in self.roots]
                self._write({
                    'jsonrpc': '2.0',
                    'id': message['id'],
                    'result': {'roots': roots},
                })
                continue
            with self.lock:
                self.transcript.append(message)

    def _read_stderr(self):
        for raw in self.process.stderr:
            with self.lock:
                self.stderr_lines.append(raw.decode('utf-8', 'replace').rstrip('\n'))

    def _write(self, payload):
        line = (json.dumps(payload) + '\n').encode('utf-8')
        with self.write_lock:
            stdin = self.process.stdin
            if stdin is None or stdin.closed:
                return
            try:
                stdin.write(line)
                stdin.flush()
            except (BrokenPipeError, OSError, ValueError):
                pass

    def send(self, payload):
        self._write(payload)

    def send_batch(self, payloads):
        data = ''.join(json.dumps(item) + '\n' for item in payloads).encode('utf-8')
        with self.write_lock:
            stdin = self.process.stdin
            if stdin is None or stdin.closed:
                return
            try:
                stdin.write(data)
                stdin.flush()
            except (BrokenPipeError, OSError, ValueError):
                pass

    def notify(self, method, params=None):
        payload = {'jsonrpc': '2.0', 'method': method}
        if params is not None:
            payload['params'] = params
        self._write(payload)

    def wait_for(self, request_id, timeout=20):
        deadline = time.time() + timeout
        while time.time() < deadline:
            with self.lock:
                for message in self.transcript:
                    if (
                        isinstance(message, dict)
                        and message.get('id') == request_id
                        and ('result' in message or 'error' in message)
                    ):
                        return message
            if self.process.poll() is not None:
                time.sleep(0.1)
                with self.lock:
                    for message in self.transcript:
                        if (
                            isinstance(message, dict)
                            and message.get('id') == request_id
                            and ('result' in message or 'error' in message)
                        ):
                            return message
                return {'exited_without_response': self.process.returncode, 'id': request_id}
            time.sleep(0.005)
        return {'timeout': True, 'id': request_id}

    def request(self, method, params=None, timeout=20):
        request_id = self.next_id
        self.next_id += 1
        payload = {
            'jsonrpc': '2.0',
            'id': request_id,
            'method': method,
            'params': params if params is not None else {},
        }
        self._write(payload)
        return self.wait_for(request_id, timeout)

    def initialize(self, roots_capable=True):
        capabilities = {'roots': {'listChanged': True}} if roots_capable else {}
        result = self.request(
            'initialize',
            {
                'protocolVersion': '2025-06-18',
                'capabilities': capabilities,
                'clientInfo': {'name': 'hdb17-receipt', 'version': '1'},
            },
        )
        self.notify('notifications/initialized', {})
        return result

    def close_stdin(self):
        try:
            self.process.stdin.close()
        except Exception:
            pass

    def wait(self, timeout=10):
        try:
            return self.process.wait(timeout=timeout)
        except Exception:
            self.process.kill()
            return None


def fresh_project(base_dir, tag):
    root = os.path.join(base_dir, tag)
    shutil.copytree(FIXTURE, root)
    return root


def make_roots_fixtures(base):
    original = open(os.path.join(FIXTURE, 'backlog', 'config.yml'), encoding='utf-8').read()

    def copy(name, config=None):
        dest = os.path.join(base, name)
        shutil.copytree(FIXTURE, dest)
        if config is not None:
            with open(os.path.join(dest, 'backlog', 'config.yml'), 'w', encoding='utf-8') as handle:
                handle.write(config)
        return dest

    def variant(name, project_name, statuses, priorities, types, projects):
        config = original
        config = re.sub(r'project_name: ".*?"', 'project_name: "' + project_name + '"', config, count=1)
        config = re.sub(r'statuses: \[.*?\]', 'statuses: ' + json.dumps(statuses), config, count=1)
        config = re.sub(r'priorities: \[.*?\]', 'priorities: ' + json.dumps(priorities), config, count=1)
        config = re.sub(r'types: \[.*?\]', 'types: ' + json.dumps(types), config, count=1)
        config += 'projects: ' + json.dumps(projects) + '\n'
        return copy(name, config)

    a = copy('A')
    b = variant('B', 'Project B', ['Todo', 'Doing', 'Finished'], ['Urgent', 'Normal'], ['story', 'task'], ['core', 'web'])
    c = variant('C', 'Project C', ['Open', 'Closed'], ['P1', 'P2', 'P3'], ['epic'], ['ops'])
    broken = copy('broken', 'project_name: "Broken"\nstatuses: [unclosed\n')
    uninit = os.path.join(base, 'uninit')
    os.makedirs(uninit)
    return {'A': a, 'B': b, 'C': c, 'broken': broken, 'uninit': uninit}


TASK_CALLS = [
    ('list all', 'task_list', {}),
    ('list draft status', 'task_list', {'status': 'Draft'}),
    ('list status and type', 'task_list', {'status': 'To Do', 'type': ['feature']}),
    ('list assignee', 'task_list', {'assignee': 'ana'}),
    ('list unassigned', 'task_list', {'unassigned': True}),
    ('list assignee and unassigned', 'task_list', {'assignee': 'ana', 'unassigned': True}),
    ('list labels', 'task_list', {'labels': ['backend']}),
    ('list milestone id', 'task_list', {'milestone': 'm-0'}),
    ('list milestone title', 'task_list', {'milestone': 'Release'}),
    ('list ready', 'task_list', {'ready': True}),
    ('list needs feedback', 'task_list', {'needsFeedback': True}),
    ('list search', 'task_list', {'search': 'alpha'}),
    ('list draft search', 'task_list', {'status': 'Draft', 'search': 'idea'}),
    ('list limit', 'task_list', {'limit': 1}),
    ('search query', 'task_search', {'query': 'alpha'}),
    ('search modified files', 'task_search', {'modifiedFiles': ['src/alpha.rs']}),
    ('search type', 'task_search', {'type': ['chore']}),
    ('search empty', 'task_search', {'query': 'zzzz'}),
    ('search draft', 'task_search', {'status': 'Draft', 'query': 'idea'}),
    ('search limit', 'task_search', {'query': 'a', 'limit': 1}),
    ('search priority', 'task_search', {'priority': 'High'}),
    ('search bad filter', 'task_search', {'query': '', 'priority': 'Bogus'}),
    ('view task-1', 'task_view', {'id': 'task-1'}),
    ('view TASK-10', 'task_view', {'id': 'TASK-10'}),
    ('view task-2', 'task_view', {'id': 'task-2'}),
    ('view draft-1', 'task_view', {'id': 'draft-1'}),
    ('view missing', 'task_view', {'id': 'task-99'}),
    (
        'create full',
        'task_create',
        {
            'title': 'Created One',
            'description': 'Desc',
            'labels': ['ui'],
            'assignee': ['ana'],
            'priority': 'High',
            'type': 'feature',
            'status': 'To Do',
            'dueDate': '2026-12-31',
            'milestone': 'Release',
            'acceptanceCriteria': ['First', 'Second'],
            'definitionOfDoneAdd': ['Extra dod'],
            'dependencies': ['TASK-1'],
            'references': ['https://example.com/x'],
            'documentation': ['docs/doc-1'],
            'modifiedFiles': ['src/x.rs'],
            'finalSummary': 'Done later',
            'ordinal': 2000,
        },
    ),
    ('create ordinal null', 'task_create', {'title': 'Bad', 'ordinal': None}),
    ('create missing dependency', 'task_create', {'title': 'Bad dep', 'dependencies': ['TASK-99']}),
    (
        'edit plan and notes',
        'task_edit',
        {
            'id': 'task-1',
            'planSet': 'Plan body',
            'notesSet': 'Notes body',
            'planAppend': ['More plan'],
            'implementationNotes': 'Implementation notes',
        },
    ),
    ('edit clear plan and notes', 'task_edit', {'id': 'task-1', 'planClear': True, 'notesClear': True}),
    (
        'edit labels and dependencies',
        'task_edit',
        {'id': 'task-1', 'labels': ['ui'], 'dependencies': ['TASK-12'], 'modifiedFiles': ['src/a.rs', 'src/b.rs']},
    ),
    ('edit cycle dependency', 'task_edit', {'id': 'task-1', 'dependencies': ['TASK-10']}),
    ('edit self dependency', 'task_edit', {'id': 'task-1', 'dependencies': ['TASK-1']}),
    ('edit missing dependency', 'task_edit', {'id': 'task-1', 'dependencies': ['TASK-99']}),
    ('edit draft', 'task_edit', {'id': 'draft-1', 'title': 'Idea Edited', 'priority': 'High'}),
    ('edit promote draft', 'task_edit', {'id': 'draft-1', 'status': 'To Do'}),
    ('edit demote task', 'task_edit', {'id': 'task-12', 'status': 'Draft'}),
    ('edit missing', 'task_edit', {'id': 'task-99', 'title': 'X'}),
    ('edit ordinal null', 'task_edit', {'id': 'task-1', 'ordinal': None}),
    ('edit unknown field', 'task_edit', {'id': 'task-1', 'addLabels': ['nope']}),
    ('archive draft', 'task_archive', {'id': 'draft-1'}),
    ('archive task', 'task_archive', {'id': 'task-10'}),
    ('restore missing', 'task_restore', {'id': 'task-99'}),
    ('restore active', 'task_restore', {'id': 'task-1'}),
    ('delete active', 'task_delete', {'id': 'task-1'}),
    ('delete archived', 'task_delete', {'id': 'task-10'}),
    ('delete missing', 'task_delete', {'id': 'task-99'}),
    ('ask', 'task_ask', {'id': 'task-1', 'body': 'Why this?', 'author': 'pm'}),
    ('answer', 'task_answer', {'id': 'task-1', 'number': 1, 'body': 'Because', 'author': 'ana'}),
    ('answer missing', 'task_answer', {'id': 'task-1', 'number': 5, 'body': 'Because'}),
    ('promote answer', 'task_promote_answer', {'id': 'task-1', 'number': 1, 'title': 'Decided', 'decision': 'Use it'}),
    ('promote answer missing', 'task_promote_answer', {'id': 'task-1', 'number': 9, 'title': 'X', 'decision': 'Y'}),
]

RECORD_CALLS = [
    ('document list', 'document_list', {}),
    ('document list search', 'document_list', {'search': 'plain'}),
    ('document view managed', 'document_view', {'id': 'doc-1'}),
    ('document view file', 'document_view', {'id': './Plain Note.md'}),
    ('document view missing', 'document_view', {'id': 'doc-99'}),
    ('document search', 'document_search', {'query': 'plain'}),
    ('document search empty', 'document_search', {'query': 'zzzz'}),
    ('document update file title', 'document_update', {'id': './Plain Note.md', 'title': 'Plain Note'}),
    ('document update managed no content', 'document_update', {'id': 'doc-1', 'title': 'X'}),
    ('document archive file', 'document_archive', {'id': './Plain Note.md'}),
    ('document restore missing', 'document_restore', {'id': 'doc-99'}),
    ('document archive managed', 'document_archive', {'id': 'doc-1'}),
    ('document view archived', 'document_view', {'id': 'doc-1'}),
    ('document restore managed', 'document_restore', {'id': 'doc-1'}),
    ('document create', 'document_create', {'title': 'New Doc', 'content': 'Hello', 'type': 'guide', 'tags': ['a']}),
    ('document update managed', 'document_update', {'id': 'doc-2', 'title': 'New Doc', 'content': ' Updated \n'}),
    ('document archive created', 'document_archive', {'id': 'doc-2'}),
    ('document delete archived', 'document_delete', {'id': 'doc-2'}),
    ('document view deleted', 'document_view', {'id': 'doc-2'}),
    ('milestone list', 'milestone_list', {}),
    ('milestone add bad date', 'milestone_add', {'name': 'X', 'dueDate': 'bad'}),
    ('milestone add', 'milestone_add', {'name': 'Next', 'dueDate': '2026-12-31'}),
    ('milestone add duplicate', 'milestone_add', {'name': 'release'}),
    ('milestone rename missing', 'milestone_rename', {'from': 'Nope', 'to': 'X'}),
    ('milestone rename no change', 'milestone_rename', {'from': 'Release', 'to': 'Release'}),
    ('milestone rename', 'milestone_rename', {'from': 'Release', 'to': 'Release 2', 'dueDate': None}),
    ('milestone remove keep', 'milestone_remove', {'name': 'Later', 'taskHandling': 'keep'}),
    ('milestone remove missing', 'milestone_remove', {'name': 'Nope'}),
    ('milestone remove reassign bad', 'milestone_remove', {'name': 'Next', 'taskHandling': 'reassign', 'reassignTo': 'Nope'}),
    ('milestone remove clear', 'milestone_remove', {'name': 'Next'}),
    ('milestone archive', 'milestone_archive', {'name': 'Release 2'}),
    ('milestone archive missing', 'milestone_archive', {'name': 'Nope'}),
    ('decision list', 'decision_list', {}),
    ('decision view', 'decision_view', {'id': 'decision-1'}),
    ('decision view missing', 'decision_view', {'id': 'decision-99'}),
    ('decision update none', 'decision_update', {'id': 'decision-1'}),
    ('decision update missing', 'decision_update', {'id': 'decision-99', 'title': 'X'}),
    ('decision create', 'decision_create', {'title': 'D3'}),
    ('decision update', 'decision_update', {'id': 'decision-3', 'title': 'D3b'}),
    ('dod get', 'definition_of_done_defaults_get', {}),
    ('dod upsert', 'definition_of_done_defaults_upsert', {'items': [' one ', '', ' two ']}),
    ('dod get after', 'definition_of_done_defaults_get', {}),
    ('create after dod', 'task_create', {'title': 'After Dod'}),
]


def run_tool_sequence(binary, calls):
    base = tempfile.mkdtemp(prefix='hdb17-receipt-family-')
    root = fresh_project(base, 'project')
    client = Client([binary, 'mcp', 'start'], root)
    initialize = client.initialize(roots_capable=False)
    steps = []
    for label, name, arguments in calls:
        response = client.request('tools/call', {'name': name, 'arguments': arguments})
        steps.append(
            {
                'label': label,
                'name': name,
                'response': response,
                'tree': snapshot_tree(root),
            }
        )
    client.close_stdin()
    exit_code = client.wait()
    return {
        'base': base,
        'root': root,
        'initialize': initialize,
        'steps': steps,
        'exit': exit_code,
        'stdio_lines': list(client.stdio_lines),
    }


def compare_sequence(cases, tag, oracle_run, candidate_run):
    oracle_init = normalize(oracle_run['initialize'], oracle_run['base'])
    candidate_init = normalize(candidate_run['initialize'], candidate_run['base'])
    cases.append(
        {
            'case': tag + ': initialize response matches the oracle',
            'status': 'PASS' if oracle_init == candidate_init else 'FAIL',
            'detail': (
                {'match': True}
                if oracle_init == candidate_init
                else difference(oracle_init, candidate_init)
            ),
        }
    )
    for index, step in enumerate(oracle_run['steps']):
        candidate_step = candidate_run['steps'][index]
        assert step['label'] == candidate_step['label']
        oracle_response = normalize(step['response'], oracle_run['base'])
        candidate_response = normalize(candidate_step['response'], candidate_run['base'])
        oracle_tree = normalize(step['tree'], oracle_run['base'])
        candidate_tree = normalize(candidate_step['tree'], candidate_run['base'])
        response_ok = oracle_response == candidate_response
        tree_ok = oracle_tree == candidate_tree
        ok = response_ok and tree_ok
        detail = {
            'call': step['name'],
            'response_equal': response_ok,
            'effects_equal': tree_ok,
        }
        if not ok:
            details = []
            if not response_ok:
                details.append(difference(oracle_response, candidate_response, 2500))
            if not tree_ok:
                details.append(difference(oracle_tree, candidate_tree, 2500))
            detail = {'call': step['name'], 'diff': '\n'.join(details)}
        cases.append(
            {
                'case': tag + ': ' + step['label'],
                'status': 'PASS' if ok else 'FAIL',
                'detail': detail,
            }
        )
    protocol_only = all(
        not line.strip() or _is_json(line) for line in candidate_run['stdio_lines']
    )
    exit_ok = oracle_run['exit'] == candidate_run['exit'] == 0
    cases.append(
        {
            'case': tag + ': closing stdin ends both servers with code 0 and stdout carries only protocol',
            'status': 'PASS' if protocol_only and exit_ok else 'FAIL',
            'detail': {
                'oracle_exit': oracle_run['exit'],
                'candidate_exit': candidate_run['exit'],
                'protocol_only': protocol_only,
            },
        }
    )


def _is_json(line):
    try:
        json.loads(line)
        return True
    except Exception:
        return False


def roots_scenarios(binary, base):
    dirs = make_roots_fixtures(base)
    results = {}

    def run(label, cwd, roots, roots_capable, actions, extra_args=None, env=None):
        client = Client([binary, 'mcp', 'start'] + (extra_args or []), cwd, env=env)
        client.roots = list(roots)
        steps = []
        initialize = client.initialize(roots_capable)
        steps.append({'step': 'initialize', 'response': initialize})
        for action in actions:
            if action[0] == 'roots':
                client.roots = list(action[1])
                client.notify('notifications/roots/list_changed', {})
                steps.append({'step': 'roots/list_changed'})
                time.sleep(0.03)
            else:
                method = action[1]
                params = action[2] if len(action) > 2 else {}
                response = client.request(method, params)
                steps.append(
                    {
                        'step': method + ' ' + json.dumps(params, sort_keys=True),
                        'response': response,
                    }
                )
        time.sleep(0.1)
        client.close_stdin()
        exit_code = client.wait()
        results[label] = {
            'steps': steps,
            'transcript': list(client.transcript),
            'root_requests': client.root_requests,
            'exit': exit_code,
            'base': base,
        }

    run(
        'fallback_no_caps',
        dirs['A'],
        [],
        False,
        [
            ('call', 'resources/list', {}),
            ('call', 'tools/list', {}),
            ('call', 'tools/call', {'name': 'document_list', 'arguments': {}}),
        ],
    )
    run(
        'fallback_initial_empty',
        dirs['uninit'],
        [],
        True,
        [
            ('call', 'resources/list', {}),
            ('call', 'tools/list', {}),
            ('roots', [dirs['B']]),
            ('call', 'resources/list', {}),
            ('call', 'tools/list', {}),
            ('roots', []),
            ('call', 'resources/list', {}),
            ('call', 'tools/list', {}),
        ],
    )
    run(
        'fallback_initial_B',
        dirs['uninit'],
        [dirs['B']],
        True,
        [
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
            ('roots', []),
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
        ],
    )
    run(
        'project_start',
        dirs['A'],
        [dirs['A']],
        True,
        [
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
            ('roots', [dirs['B']]),
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
            ('roots', []),
            ('call', 'resources/list', {}),
            ('call', 'tools/list', {}),
        ],
    )
    run(
        'multi_roots',
        dirs['uninit'],
        [dirs['B'], dirs['C']],
        True,
        [
            ('call', 'tools/list', {}),
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
            ('roots', [dirs['B']]),
            ('call', 'tools/list', {}),
        ],
    )
    run(
        'pinned_cwd',
        dirs['A'],
        [dirs['B']],
        True,
        [
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
            ('roots', [dirs['C']]),
            ('call', 'tools/list', {}),
        ],
        extra_args=['--cwd', dirs['A']],
    )
    run(
        'pinned_env',
        dirs['uninit'],
        [dirs['B']],
        True,
        [('call', 'tools/list', {}), ('call', 'resources/list', {})],
        env={**os.environ, 'BACKLOG_CWD': dirs['A']},
    )
    run(
        'broken_then_B',
        dirs['uninit'],
        [dirs['broken'], dirs['B']],
        True,
        [('call', 'tools/list', {}), ('call', 'resources/list', {})],
    )
    run(
        'broken_only',
        dirs['uninit'],
        [dirs['broken']],
        True,
        [('call', 'tools/list', {}), ('call', 'resources/list', {})],
    )
    run(
        'broken_config_after_change',
        dirs['A'],
        [dirs['A']],
        True,
        [
            ('call', 'tools/list', {}),
            ('roots', [dirs['broken']]),
            ('call', 'tools/list', {}),
            ('call', 'resources/list', {}),
        ],
    )
    run(
        'start_broken',
        dirs['broken'],
        [],
        True,
        [('call', 'tools/list', {}), ('call', 'resources/list', {})],
    )
    run(
        'init_required',
        dirs['uninit'],
        [],
        True,
        [
            ('call', 'resources/list', {}),
            ('call', 'resources/read', {'uri': 'backlog://init-required'}),
            ('call', 'tools/list', {}),
        ],
    )
    return results, dirs


def scenario_snapshot(results, base):
    return {
        label: normalize(
            {
                'steps': data['steps'],
                'transcript': data['transcript'],
                'root_requests': data['root_requests'],
                'exit': data['exit'],
            },
            base,
        )
        for label, data in results.items()
    }


def schema_snapshot(tools_response):
    tools = (tools_response or {}).get('result', {}).get('tools', [])
    return {
        tool['name']: tool.get('inputSchema')
        for tool in tools
        if tool.get('name') in CONFIG_TOOLS
    }


def tools_responses(steps):
    return [
        step['response']
        for step in steps
        if step['step'].startswith('tools/list')
    ]


def check_init_required(results, dirs):
    steps = results['init_required']['steps']
    resources = next(
        step['response'] for step in steps if step['step'].startswith('resources/list')
    )
    read = next(
        step['response'] for step in steps if step['step'].startswith('resources/read')
    )
    items = resources.get('result', {}).get('resources', [])
    name = items[0].get('name', '') if items else ''
    contents = read.get('result', {}).get('contents', [])
    text = contents[0].get('text', '') if contents else ''
    return {
        'name_has_launch_root': '[' + dirs['uninit'] + ']' in name,
        'debug_blocks': text.count('## Debug'),
        'resolved_directory_markers': text.count('Resolved directory:'),
        'mentions_no_valid_project': 'No valid backlog project found' in text,
    }


def compare_main_session(cases, candidate, oracle):
    base = tempfile.mkdtemp(prefix='hdb17-receipt-main-')
    oracle_root = fresh_project(base, 'oracle-project')
    candidate_root = fresh_project(base, 'candidate-project')
    oracle_client = Client([oracle, 'mcp', 'start'], oracle_root)
    candidate_client = Client([candidate, 'mcp', 'start'], candidate_root)

    oracle_init = normalize(oracle_client.initialize(), base)
    candidate_init = normalize(candidate_client.initialize(), base)
    cases.append(
        {
            'case': 'initialize announces the same protocol, server info, version and instructions',
            'status': 'PASS' if oracle_init == candidate_init else 'FAIL',
            'detail': {'match': True}
            if oracle_init == candidate_init
            else difference(oracle_init, candidate_init),
        }
    )

    oracle_tools = oracle_client.request('tools/list')
    candidate_tools = candidate_client.request('tools/list')
    oracle_names = sorted(
        tool.get('name', '')
        for tool in oracle_tools.get('result', {}).get('tools', [])
    )
    candidate_names = sorted(
        tool.get('name', '')
        for tool in candidate_tools.get('result', {}).get('tools', [])
    )
    workspace_tools = [name for name in candidate_names if name.startswith('workspace_')]
    oracle_tools_norm = normalize(oracle_tools, base)
    candidate_tools_norm = normalize(candidate_tools, base)
    tools_ok = oracle_tools_norm == candidate_tools_norm and not workspace_tools
    cases.append(
        {
            'case': 'tools/list registers the same project tools with descriptions, annotations and schemas',
            'status': 'PASS' if tools_ok else 'FAIL',
            'detail': {'tools': len(candidate_names), 'workspace_tools': workspace_tools}
            if tools_ok
            else {
                'oracle': oracle_names,
                'candidate': candidate_names,
                'workspace_tools': workspace_tools,
                'diff': difference(oracle_tools_norm, candidate_tools_norm, 2500),
            },
        }
    )

    oracle_resources = oracle_client.request('resources/list')
    candidate_resources = candidate_client.request('resources/list')
    resources_ok = normalize(oracle_resources, base) == normalize(candidate_resources, base)
    cases.append(
        {
            'case': 'resources/list announces the same workflow resources',
            'status': 'PASS' if resources_ok else 'FAIL',
            'detail': {'match': True}
            if resources_ok
            else difference(
                normalize(oracle_resources, base), normalize(candidate_resources, base)
            ),
        }
    )

    uris = [
        item.get('uri', '')
        for item in oracle_resources.get('result', {}).get('resources', [])
    ]
    for uri in uris:
        oracle_read = oracle_client.request('resources/read', {'uri': uri})
        candidate_read = candidate_client.request('resources/read', {'uri': uri})
        left = normalize(oracle_read, base)
        right = normalize(candidate_read, base)
        cases.append(
            {
                'case': 'resources/read returns the same guide for ' + uri,
                'status': 'PASS' if left == right else 'FAIL',
                'detail': {'match': True} if left == right else difference(left, right),
            }
        )

    oracle_prompts = oracle_client.request('prompts/list')
    candidate_prompts = candidate_client.request('prompts/list')
    oracle_templates = oracle_client.request('resources/templates/list')
    candidate_templates = candidate_client.request('resources/templates/list')
    prompts_ok = (
        normalize(oracle_prompts.get('result'), base)
        == normalize(candidate_prompts.get('result'), base)
        == {'prompts': []}
        and normalize(oracle_templates.get('result'), base)
        == normalize(candidate_templates.get('result'), base)
        == {'resourceTemplates': []}
    )
    cases.append(
        {
            'case': 'prompts/list and resources/templates/list stay empty like the oracle',
            'status': 'PASS' if prompts_ok else 'FAIL',
            'detail': {
                'prompts': candidate_prompts.get('result'),
                'resourceTemplates': candidate_templates.get('result'),
            }
            if prompts_ok
            else {
                'oracle_prompts': oracle_prompts,
                'candidate_prompts': candidate_prompts,
                'oracle_templates': oracle_templates,
                'candidate_templates': candidate_templates,
            },
        }
    )

    error_requests = [
        ('unknown tool fails with the same protocol error', 'tools/call', {'name': 'nope_tool', 'arguments': {}}),
        ('tools/call without name fails with the same validation error', 'tools/call', {'arguments': {}}),
        ('tools/call with non-record arguments fails with the same validation error', 'tools/call', {'name': 'task_list', 'arguments': 'bad'}),
        ('resources/read without uri fails with the same validation error', 'resources/read', {}),
        ('resources/read unknown uri fails with the same protocol error', 'resources/read', {'uri': 'backlog://nope'}),
        ('prompts/get unknown prompt fails with the same protocol error', 'prompts/get', {'name': 'nope'}),
        ('unknown method fails with the same protocol error', 'unknown/method', {}),
    ]
    for name, method, params in error_requests:
        oracle_error = oracle_client.request(method, params)
        candidate_error = candidate_client.request(method, params)
        normalized_oracle = normalize(oracle_error, base)
        normalized_candidate = normalize(candidate_error, base)
        ok = normalized_oracle == normalized_candidate
        cases.append(
            {
                'case': name,
                'status': 'PASS' if ok else 'FAIL',
                'detail': {'match': True}
                if ok
                else difference(normalized_oracle, normalized_candidate),
            }
        )

    invalid_params_request = {
        'jsonrpc': '2.0',
        'id': 9001,
        'method': 'tools/list',
        'params': 'not-an-object',
    }
    oracle_client.send(invalid_params_request)
    candidate_client.send(invalid_params_request)
    oracle_ping = oracle_client.request('ping', {})
    candidate_ping = candidate_client.request('ping', {})
    oracle_dropped = not any(
        isinstance(message, dict) and message.get('id') == 9001
        for message in oracle_client.transcript
    )
    candidate_dropped = not any(
        isinstance(message, dict) and message.get('id') == 9001
        for message in candidate_client.transcript
    )
    params_ok = (
        oracle_dropped
        and candidate_dropped
        and oracle_ping.get('result') == {}
        and candidate_ping.get('result') == {}
    )
    cases.append(
        {
            'case': 'a request with non-object params is ignored like the oracle',
            'status': 'PASS' if params_ok else 'FAIL',
            'detail': {
                'oracle_dropped': oracle_dropped,
                'candidate_dropped': candidate_dropped,
                'oracle_ping_ok': oracle_ping.get('result') == {},
                'candidate_ping_ok': candidate_ping.get('result') == {},
            },
        }
    )

    oracle_client.close_stdin()
    candidate_client.close_stdin()
    oracle_exit = oracle_client.wait()
    candidate_exit = candidate_client.wait()
    protocol_only = all(
        not line.strip() or _is_json(line) for line in candidate_client.stdio_lines
    )
    closes_ok = oracle_exit == candidate_exit == 0 and protocol_only
    cases.append(
        {
            'case': 'closing stdin ends the server with code 0 and stdout carries only protocol',
            'status': 'PASS' if closes_ok else 'FAIL',
            'detail': {
                'oracle_exit': oracle_exit,
                'candidate_exit': candidate_exit,
                'protocol_only': protocol_only,
            },
        }
    )


def compare_roots(cases, candidate, oracle):
    oracle_base = tempfile.mkdtemp(prefix='hdb17-receipt-roots-oracle-')
    candidate_base = tempfile.mkdtemp(prefix='hdb17-receipt-roots-candidate-')
    oracle_results, oracle_dirs = roots_scenarios(oracle, oracle_base)
    candidate_results, candidate_dirs = roots_scenarios(candidate, candidate_base)
    oracle_snapshot = scenario_snapshot(oracle_results, oracle_base)
    candidate_snapshot = scenario_snapshot(candidate_results, candidate_base)
    for label in oracle_snapshot:
        left = oracle_snapshot[label]
        right = candidate_snapshot[label]
        ok = left == right
        cases.append(
            {
                'case': 'roots scenario ' + label + ': steps, logs, notifications and exit match the oracle',
                'status': 'PASS' if ok else 'FAIL',
                'detail': {'root_requests': candidate_results[label]['root_requests'], 'exit': candidate_results[label]['exit']}
                if ok
                else difference(left, right),
            }
        )

    init_info = check_init_required(candidate_results, candidate_dirs)
    init_ok = (
        init_info['name_has_launch_root']
        and init_info['debug_blocks'] == 1
        and init_info['resolved_directory_markers'] == 1
        and init_info['mentions_no_valid_project']
        and candidate_snapshot['init_required'] == oracle_snapshot['init_required']
    )
    cases.append(
        {
            'case': 'init-required names the launch root once and carries a single Debug block',
            'status': 'PASS' if init_ok else 'FAIL',
            'detail': init_info,
        }
    )

    oracle_schemas = [
        schema_snapshot(response)
        for response in tools_responses(oracle_results['project_start']['steps'])
    ]
    candidate_schemas = [
        schema_snapshot(response)
        for response in tools_responses(candidate_results['project_start']['steps'])
    ]
    schemas_ok = (
        oracle_schemas == candidate_schemas
        and len(candidate_schemas) >= 2
        and candidate_schemas[0] != candidate_schemas[1]
    )
    cases.append(
        {
            'case': 'schemas of the 4 config tools follow root changes A -> B -> empty and match the oracle',
            'status': 'PASS' if schemas_ok else 'FAIL',
            'detail': {'roots_steps': len(candidate_schemas)}
            if schemas_ok
            else {
                'oracle_steps': len(oracle_schemas),
                'candidate_steps': len(candidate_schemas),
                'diff': difference(oracle_schemas, candidate_schemas, 2500),
            },
        }
    )

    broken_labels = ['broken_only', 'broken_config_after_change']
    oracle_broken_schemas = {
        label: [schema_snapshot(response) for response in tools_responses(oracle_results[label]['steps'])]
        for label in broken_labels
    }
    candidate_broken_schemas = {
        label: [schema_snapshot(response) for response in tools_responses(candidate_results[label]['steps'])]
        for label in broken_labels
    }
    broken_schemas_ok = (
        oracle_broken_schemas == candidate_broken_schemas
        and oracle_snapshot['broken_only'] == candidate_snapshot['broken_only']
        and oracle_snapshot['broken_config_after_change'] == candidate_snapshot['broken_config_after_change']
    )
    cases.append(
        {
            'case': 'schemas of the 4 config tools with a broken config match the oracle',
            'status': 'PASS' if broken_schemas_ok else 'FAIL',
            'detail': {'snapshots': candidate_broken_schemas}
            if broken_schemas_ok
            else {
                'oracle': oracle_broken_schemas,
                'candidate': candidate_broken_schemas,
                'diff': difference(oracle_broken_schemas, candidate_broken_schemas, 2500),
            },
        }
    )


def cancellation_trial(binary, project, method, params, send_cancel):
    process = subprocess.Popen(
        [binary, 'mcp', 'start'],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=project,
    )
    messages = [
        {
            'jsonrpc': '2.0',
            'id': 1,
            'method': 'initialize',
            'params': {
                'protocolVersion': '2025-06-18',
                'capabilities': {},
                'clientInfo': {'name': 'hdb17-receipt', 'version': '1'},
            },
        },
        {'jsonrpc': '2.0', 'method': 'notifications/initialized', 'params': {}},
        {'jsonrpc': '2.0', 'id': 2, 'method': method, 'params': params},
    ]
    if send_cancel:
        messages.append(
            {
                'jsonrpc': '2.0',
                'method': 'notifications/cancelled',
                'params': {'requestId': 2, 'reason': 'receipt probe'},
            }
        )
    messages.append({'jsonrpc': '2.0', 'id': 3, 'method': 'ping', 'params': {}})
    data = ''.join(json.dumps(item) + '\n' for item in messages).encode('utf-8')
    collected = []

    def drain():
        for raw_line in process.stdout:
            collected.append(raw_line)

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    process.stdin.write(data)
    process.stdin.flush()
    time.sleep(0.6)
    try:
        process.stdin.close()
    except Exception:
        pass
    try:
        exit_code = process.wait(timeout=5)
    except Exception:
        process.kill()
        exit_code = None
    reader.join(timeout=2)
    raw = b''.join(collected).decode('utf-8', 'replace')
    ids = []
    for line in raw.splitlines():
        try:
            message = json.loads(line)
        except Exception:
            continue
        if 'id' in message and ('result' in message or 'error' in message):
            ids.append(message['id'])
    return {'ids': sorted(ids), 'exit': exit_code}


def compare_cancellation(cases, candidate, oracle):
    base = tempfile.mkdtemp(prefix='hdb17-receipt-cancel-')
    oracle_root = fresh_project(base, 'oracle-project')
    candidate_root = fresh_project(base, 'candidate-project')
    probes = [
        ('tools/list', 'tools/list', {}),
        ('resources/read', 'resources/read', {'uri': 'backlog://workflow/overview'}),
        ('tools/call', 'tools/call', {'name': 'document_list', 'arguments': {}}),
    ]
    for label, method, params in probes:
        oracle_canceled = cancellation_trial(oracle, oracle_root, method, params, True)
        candidate_canceled = cancellation_trial(candidate, candidate_root, method, params, True)
        canceled_ok = (
            oracle_canceled == candidate_canceled
            and 2 not in candidate_canceled['ids']
            and 3 in candidate_canceled['ids']
            and candidate_canceled['exit'] == 0
        )
        cases.append(
            {
                'case': 'cancellation suppresses the response to ' + label + ' and keeps the session usable',
                'status': 'PASS' if canceled_ok else 'FAIL',
                'detail': {
                    'oracle': oracle_canceled,
                    'candidate': candidate_canceled,
                },
            }
        )
        oracle_control = cancellation_trial(oracle, oracle_root, method, params, False)
        candidate_control = cancellation_trial(candidate, candidate_root, method, params, False)
        control_ok = (
            oracle_control == candidate_control
            and 2 in candidate_control['ids']
            and 3 in candidate_control['ids']
            and candidate_control['exit'] == 0
        )
        cases.append(
            {
                'case': 'control without cancellation answers ' + label + ' normally',
                'status': 'PASS' if control_ok else 'FAIL',
                'detail': {
                    'oracle': oracle_control,
                    'candidate': candidate_control,
                },
            }
        )


def shutdown_trial(binary, project, mode):
    process = subprocess.Popen(
        [binary, 'mcp', 'start'],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=project,
    )
    payload = [
        {
            'jsonrpc': '2.0',
            'id': 1,
            'method': 'initialize',
            'params': {
                'protocolVersion': '2025-06-18',
                'capabilities': {},
                'clientInfo': {'name': 'hdb17-receipt', 'version': '1'},
            },
        },
        {'jsonrpc': '2.0', 'method': 'notifications/initialized', 'params': {}},
        {'jsonrpc': '2.0', 'id': 2, 'method': 'ping', 'params': {}},
    ]
    data = ''.join(json.dumps(item) + '\n' for item in payload).encode('utf-8')
    process.stdin.write(data)
    process.stdin.flush()
    deadline = time.time() + 5
    answered = False
    while time.time() < deadline:
        line = process.stdout.readline()
        if not line:
            break
        try:
            message = json.loads(line.decode('utf-8', 'replace'))
        except Exception:
            continue
        if message.get('id') == 2 and 'result' in message:
            answered = True
            break
    if not answered:
        process.kill()
        return {'answered': False, 'exit': None}
    if mode == 'stdin_close':
        process.stdin.close()
    elif mode == 'stdout_close':
        process.stdout.close()
        try:
            process.stdin.write(
                b'{"jsonrpc":"2.0","id":3,"method":"ping","params":{}}\n'
            )
            process.stdin.flush()
        except Exception:
            pass
    else:
        process.send_signal(getattr(signal, mode))
    try:
        exit_code = process.wait(timeout=5)
    except Exception:
        process.kill()
        exit_code = None
    return {'answered': True, 'exit': exit_code}


def compare_lifecycle(cases, candidate, oracle):
    base = tempfile.mkdtemp(prefix='hdb17-receipt-exit-')
    oracle_root = fresh_project(base, 'oracle-project')
    candidate_root = fresh_project(base, 'candidate-project')
    modes = ['stdin_close', 'stdout_close', 'SIGINT', 'SIGTERM', 'SIGHUP', 'SIGPIPE']
    for mode in modes:
        oracle_result = shutdown_trial(oracle, oracle_root, mode)
        candidate_result = shutdown_trial(candidate, candidate_root, mode)
        ok = (
            oracle_result == candidate_result
            and candidate_result == {'answered': True, 'exit': 0}
        )
        cases.append(
            {
                'case': 'shutdown by ' + mode + ' ends the server with code 0 like the oracle',
                'status': 'PASS' if ok else 'FAIL',
                'detail': {'oracle': oracle_result, 'candidate': candidate_result},
            }
        )


def cli_contract(binary, args, cwd):
    finished = subprocess.run(
        [binary] + args, cwd=cwd, capture_output=True, text=True
    )
    return {
        'returncode': finished.returncode,
        'stdout': finished.stdout,
        'stderr': finished.stderr,
    }


def compare_cli(cases, candidate, oracle):
    base = tempfile.mkdtemp(prefix='hdb17-receipt-cli-')
    cwd = os.path.join(base, 'cwd')
    os.makedirs(cwd)
    commands = [
        ('instructions --list', ['instructions', '--list']),
        ('instructions overview', ['instructions', 'overview']),
        ('instructions task-creation', ['instructions', 'task-creation']),
        ('agents --help', ['agents', '--help']),
    ]
    for label, args in commands:
        oracle_result = cli_contract(oracle, args, cwd)
        candidate_result = cli_contract(candidate, args, cwd)
        ok = oracle_result == candidate_result and candidate_result['returncode'] == 0
        cases.append(
            {
                'case': 'cli ' + label + ' matches the oracle',
                'status': 'PASS' if ok else 'FAIL',
                'detail': {'match': True}
                if ok
                else {'oracle': oracle_result, 'candidate': candidate_result},
            }
        )


ANSI_RE = re.compile(r'\x1b\[[0-9;?]*[A-Za-z@`]')


def summary_lines(data):
    text = ANSI_RE.sub('', data.decode('utf-8', 'replace'))
    lines = [line.strip() for line in text.replace('\r', '\n').splitlines()]
    return [
        line
        for line in lines
        if line.startswith('Updated ') or line.startswith('No files selected')
    ]


def run_agents_tty(binary, cwd, keys, timeout=30):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 120, 0, 0))
    env = dict(os.environ)
    env['TERM'] = 'xterm-256color'
    process = subprocess.Popen(
        [binary, 'agents', '--update-instructions'],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        cwd=cwd,
        env=env,
        close_fds=True,
    )
    os.close(slave)
    buffer = b''
    sent = False
    deadline = time.time() + timeout
    while time.time() < deadline:
        ready, _, _ = select.select([master], [], [], 0.2)
        if ready:
            try:
                data = os.read(master, 65536)
            except OSError:
                data = b''
            if data:
                buffer += data
        if not sent and b'Select agent instruction files' in buffer:
            time.sleep(0.3)
            for key in keys:
                os.write(master, key)
                time.sleep(0.3)
            sent = True
        if process.poll() is not None:
            time.sleep(0.2)
            try:
                while True:
                    ready, _, _ = select.select([master], [], [], 0.2)
                    if not ready:
                        break
                    data = os.read(master, 65536)
                    if not data:
                        break
                    buffer += data
            except OSError:
                pass
            break
    if process.poll() is None:
        process.kill()
    returncode = process.wait()
    os.close(master)
    return returncode, buffer


def compare_projects_and_agents(cases, candidate, oracle):
    base = tempfile.mkdtemp(prefix='hdb17-receipt-projects-agents-')

    def record(label, ok, detail):
        cases.append(
            {'case': label, 'status': 'PASS' if ok else 'FAIL', 'detail': detail}
        )

    def with_projects(tag, projects):
        project = fresh_project(base, tag)
        config_path = os.path.join(project, 'backlog', 'config.yml')
        with open(config_path, 'a', encoding='utf-8') as handle:
            handle.write('projects: ' + json.dumps(projects) + '\n')
        return project

    def tools_schemas(binary, project):
        client = Client([binary, 'mcp', 'start'], project)
        client.initialize(roots_capable=False)
        response = client.request('tools/list', {})
        client.close_stdin()
        client.wait()
        return schema_snapshot(response)

    for label, projects in [
        ('unnormalized', ['Core', 'core', ' WEB ', '', '  ']),
        ('blank-only', [' ', '']),
    ]:
        oracle_project = with_projects('oracle-' + label, projects)
        candidate_project = with_projects('candidate-' + label, projects)
        oracle_schemas = tools_schemas(oracle, oracle_project)
        candidate_schemas = tools_schemas(candidate, candidate_project)
        ok = oracle_schemas == candidate_schemas
        record(
            'schemas with ' + label + ' projects match the oracle',
            ok,
            {'match': True}
            if ok
            else {'oracle': oracle_schemas, 'candidate': candidate_schemas},
        )
        if label == 'unnormalized':
            oracle_get = cli_contract(oracle, ['config', 'get', 'projects'], oracle_project)
            candidate_get = cli_contract(
                candidate, ['config', 'get', 'projects'], candidate_project
            )
            ok = oracle_get == candidate_get
            record(
                'cli config get projects with unnormalized values matches the oracle',
                ok,
                {'match': True}
                if ok
                else {'oracle': oracle_get, 'candidate': candidate_get},
            )

    def agents_outcome(binary, project, mode, payload):
        if mode == 'tty':
            returncode, output = run_agents_tty(binary, project, payload)
        else:
            finished = subprocess.run(
                [binary, 'agents', '--update-instructions'],
                cwd=project,
                input=payload,
                capture_output=True,
                timeout=30,
            )
            returncode, output = finished.returncode, finished.stdout
        return {
            'returncode': returncode,
            'tree': snapshot_tree(project),
            'summary': summary_lines(output),
            'prompt': b'Select agent instruction files to update' in output,
        }

    def compare_agents(label, mode, payload, seed=None):
        outcomes = {}
        for name, binary in [('oracle', oracle), ('candidate', candidate)]:
            project = fresh_project(base, label.replace(' ', '-') + '-' + name)
            if seed is not None:
                with open(
                    os.path.join(project, 'AGENTS.md'), 'w', encoding='utf-8'
                ) as handle:
                    handle.write(seed)
            outcomes[name] = agents_outcome(binary, project, mode, payload)
        ok = outcomes['oracle'] == outcomes['candidate']
        record(
            label,
            ok,
            {'match': True}
            if ok
            else {
                'oracle': {k: v for k, v in outcomes['oracle'].items() if k != 'tree'},
                'candidate': {
                    k: v for k, v in outcomes['candidate'].items() if k != 'tree'
                },
                'tree_difference': difference(
                    outcomes['oracle']['tree'], outcomes['candidate']['tree']
                ),
            },
        )

    compare_agents(
        'agents --update-instructions in a TTY writes the selected files like the oracle',
        'tty',
        [b' ', b'\x1b[B', b' ', b'\r'],
    )
    compare_agents(
        'agents --update-instructions over piped keys writes the selected files like the oracle',
        'pipe',
        b' \x1b[B \r',
    )
    compare_agents(
        'agents --update-instructions refreshes a stale block and drops the MCP block like the oracle',
        'pipe',
        b'\x1b[B \r',
        seed=(
            'Top\n<!-- BACKLOG.MD MCP GUIDELINES START -->\nMCP OLD\n'
            '<!-- BACKLOG.MD MCP GUIDELINES END -->\n'
            '<!-- BACKLOG.MD GUIDELINES START -->\n'
            '<!-- backlog.md-instructions-version: 0.0.1 -->\nOLD\n'
            '<!-- BACKLOG.MD GUIDELINES END -->\nBottom\n'
        ),
    )
    compare_agents(
        'agents --update-instructions with no selection matches the oracle',
        'pipe',
        b'\r',
    )
    compare_agents(
        'agents --update-instructions on EOF writes nothing like the oracle',
        'pipe',
        b'',
    )

    empty = os.path.join(base, 'empty')
    os.makedirs(empty)
    results = {}
    for name, binary in [('oracle', oracle), ('candidate', candidate)]:
        finished = subprocess.run(
            [binary, 'agents', '--update-instructions'],
            cwd=empty,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=30,
        )
        results[name] = (
            finished.returncode,
            b'Failed to update agent instructions' in finished.stderr,
            b'No Backlog project or workspace found.' in finished.stderr,
        )
    ok = results['oracle'] == results['candidate'] == (1, True, True)
    record(
        'agents --update-instructions outside a project fails like the oracle',
        ok,
        {'match': True} if ok else {'oracle': results['oracle'], 'candidate': results['candidate']},
    )


def run_cases(candidate, oracle):
    cases = []
    compare_main_session(cases, candidate, oracle)
    compare_cli(cases, candidate, oracle)
    compare_projects_and_agents(cases, candidate, oracle)

    oracle_tasks = run_tool_sequence(oracle, TASK_CALLS)
    candidate_tasks = run_tool_sequence(candidate, TASK_CALLS)
    compare_sequence(cases, 'tasks', oracle_tasks, candidate_tasks)

    oracle_records = run_tool_sequence(oracle, RECORD_CALLS)
    candidate_records = run_tool_sequence(candidate, RECORD_CALLS)
    compare_sequence(cases, 'records', oracle_records, candidate_records)

    compare_roots(cases, candidate, oracle)
    compare_cancellation(cases, candidate, oracle)
    compare_lifecycle(cases, candidate, oracle)
    return cases


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--candidate', required=True)
    parser.add_argument('--oracle', default=os.environ.get('HDB17_ORACLE', ''))
    parser.add_argument('--output', required=True)
    parser.add_argument('--head', default='')
    args = parser.parse_args()

    oracle_path = os.path.abspath(args.oracle) if args.oracle else find_oracle()
    if not oracle_path or not os.path.isfile(oracle_path):
        print(
            f"error: pinned oracle '{ORACLE_NAME}' not found under lab/oracle-bin "
            f"above {REPO_ROOT}; pass --oracle or set HDB17_ORACLE",
            file=sys.stderr,
        )
        return 2

    started = time.time()
    cases = run_cases(args.candidate, oracle_path)

    results = []
    failed = 0
    for item in cases:
        status = 'PASS' if item['status'] == 'PASS' else 'FAIL'
        results.append({'case': item['case'], 'status': status, 'detail': item['detail']})
        if status != 'PASS':
            failed += 1

    workspace = subprocess.run(
        ['git', '-C', REPO_ROOT, 'status', '--porcelain'],
        capture_output=True,
        text=True,
    )
    dirty = bool(workspace.stdout.strip())
    head = args.head or subprocess.run(
        ['git', '-C', REPO_ROOT, 'rev-parse', 'HEAD'],
        capture_output=True,
        text=True,
    ).stdout.strip()
    version = subprocess.run(
        [args.candidate, '--version'], capture_output=True, text=True
    ).stdout.strip()
    payload = {
        'task': 'HDB-17',
        'slice': 'PAR-12',
        'transport': 'mcp-stdio',
        'oracle': {'path': oracle_path, 'sha256': sha256_file(oracle_path)},
        'candidate': {'version': version, 'sha256': sha256_file(args.candidate)},
        'workspace': {'head': head, 'dirty': dirty},
        'cases': results,
        'counts': {
            'total': len(results),
            'passed': len(results) - failed,
            'failed': failed,
        },
        'duration_seconds': round(time.time() - started, 3),
    }
    text = json.dumps(payload, indent=1, ensure_ascii=False, sort_keys=True) + '\n'
    with open(args.output, 'w', encoding='utf-8') as handle:
        handle.write(text)
    print(f"cases={len(results)} passed={len(results) - failed} failed={failed}")
    return 0 if failed == 0 else 1


if __name__ == '__main__':
    sys.exit(main())
