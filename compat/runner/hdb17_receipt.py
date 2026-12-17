#!/usr/bin/env python3
"""Parity receipt for HDB-17 (PAR-12): the MCP stdio contract.

The runner speaks the MCP protocol over stdio against both the pinned oracle
and the candidate build, and compares tools, schemas, annotations, resources,
errors and the process lifecycle. Cases that only exist on the CLI or over
HTTP are reused for shared rules and are never reported as MCP certification.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ORACLE_NAME = 'backlog-oracle-236629be'
FIXTURE = os.path.join(REPO_ROOT, 'compat', 'fixtures', 'minimal-project')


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


class Client:
    """Minimal MCP client over stdio."""

    def __init__(self, command, cwd, env=None):
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, cwd=cwd, env=env)
        self.inbox = []
        self.seen = set()
        self.next_id = 1
        self.roots = []
        self.stdout_lines = []
        self.lock = threading.Lock()
        self.reader = threading.Thread(target=self._read_stdout, daemon=True)
        self.reader.start()
        self.errors = threading.Thread(target=self._read_stderr, daemon=True)
        self.stderr_text = []
        self.errors.start()

    def _read_stdout(self):
        for line in self.process.stdout:
            text = line.decode('utf-8', 'replace').rstrip('\n')
            with self.lock:
                self.stdout_lines.append(text)
                self.inbox.append(text)

    def _read_stderr(self):
        for line in self.process.stderr:
            with self.lock:
                self.stderr_text.append(line.decode('utf-8', 'replace').rstrip('\n'))

    def send(self, payload):
        data = (json.dumps(payload) + '\n').encode('utf-8')
        self.process.stdin.write(data)
        self.process.stdin.flush()

    def request(self, method, params=None, timeout=20):
        request_id = self.next_id
        self.next_id += 1
        self.send({'jsonrpc': '2.0', 'id': request_id, 'method': method,
                   'params': params or {}})
        deadline = time.time() + timeout
        while time.time() < deadline:
            with self.lock:
                pending = [item for item in self.inbox if item not in self.seen]
            for raw in pending:
                with self.lock:
                    self.seen.add(raw)
                try:
                    message = json.loads(raw)
                except Exception:
                    self.non_protocol_lines.append(raw)
                    continue
                if 'method' in message and 'id' in message:
                    self.send({'jsonrpc': '2.0', 'id': message['id'],
                               'result': {'roots': self.roots}})
                    continue
                if message.get('id') == request_id:
                    return message
            time.sleep(0.02)
        return None

    def notify(self, method, params=None):
        self.send({'jsonrpc': '2.0', 'method': method, 'params': params or {}})

    def initialize(self, roots_capable=True):
        capabilities = {'roots': {'listChanged': True}} if roots_capable else {}
        result = self.request('initialize', {
            'protocolVersion': '2025-06-18',
            'capabilities': capabilities,
            'clientInfo': {'name': 'hdb17-receipt', 'version': '1'}})
        self.notify('notifications/initialized')
        return result

    def close_stdin(self):
        self.process.stdin.close()

    def wait(self, timeout=10):
        try:
            return self.process.wait(timeout=timeout)
        except Exception:
            self.process.kill()
            return None

    @property
    def non_protocol_lines(self):
        return getattr(self, '_non_protocol', [])


def make_client(command, cwd, env=None):
    client = Client(command, cwd, env)
    client._non_protocol = []
    return client


def fresh_project(tag):
    root = os.path.join(tempfile.mkdtemp(prefix='hdb17-'), tag)
    shutil.copytree(FIXTURE, root)
    return root


def bare_dir(tag):
    root = os.path.join(tempfile.mkdtemp(prefix='hdb17-'), tag)
    os.makedirs(root, exist_ok=True)
    return root


def tool_map(result):
    tools = (result or {}).get('result', {}).get('tools', [])
    return {tool['name']: tool for tool in tools}


def normalize(value):
    if isinstance(value, dict):
        return {key: normalize(item) for key, item in sorted(value.items())}
    if isinstance(value, list):
        return [normalize(item) for item in value]
    return value


def text_of(message):
    result = (message or {}).get('result', {})
    parts = result.get('content', [])
    if not parts:
        return ''
    return parts[0].get('text', '')


def run_cases(candidate, oracle):
    """Runs every MCP case against both servers and compares the outcome."""
    cases = []

    project = fresh_project('project')
    oracle_client = make_client(oracle, project)
    candidate_client = make_client(candidate, project)
    oracle_client.initialize()
    candidate_client.initialize()

    oracle_tools = tool_map(oracle_client.request('tools/list'))
    candidate_tools = tool_map(candidate_client.request('tools/list'))
    cases.append(('tools/list announces the same project tools',
                  sorted(oracle_tools) == sorted(candidate_tools),
                  {'oracle': sorted(oracle_tools), 'candidate': sorted(candidate_tools)}))

    names = sorted(set(oracle_tools) & set(candidate_tools))
    mismatched = []
    for name in names:
        left = oracle_tools[name]
        right = candidate_tools.get(name, {})
        if left.get('description') != right.get('description'):
            mismatched.append(f'{name}:description')
        if normalize(left.get('annotations')) != normalize(right.get('annotations')):
            mismatched.append(f'{name}:annotations')
        if normalize(left.get('inputSchema')) != normalize(right.get('inputSchema')):
            mismatched.append(f'{name}:schema')
    cases.append(('tools/list keeps name, description, annotations and schema',
                  not mismatched, {'mismatched': mismatched}))

    workspace_tools = [name for name in candidate_tools if name.startswith('workspace_')]
    cases.append(('workspace tools are not announced before PAR-17',
                  not workspace_tools, {'workspace_tools': workspace_tools}))

    oracle_resources = (oracle_client.request('resources/list') or {}).get('result', {})
    candidate_resources = (candidate_client.request('resources/list') or {}).get('result', {})
    cases.append(('resources/list announces the same workflow resources',
                  normalize(oracle_resources) == normalize(candidate_resources),
                  {'oracle': oracle_resources, 'candidate': candidate_resources}))

    guide_ok = True
    guide_detail = {}
    for uri in [item['uri'] for item in oracle_resources.get('resources', [])]:
        left = (oracle_client.request('resources/read', {'uri': uri}) or {}).get('result', {})
        right = (candidate_client.request('resources/read', {'uri': uri}) or {}).get('result', {})
        same = normalize(left) == normalize(right)
        guide_detail[uri] = same
        guide_ok = guide_ok and same
    cases.append(('resources/read returns the same workflow guides', guide_ok, guide_detail))

    prompts = (candidate_client.request('prompts/list') or {}).get('result', {})
    templates = (candidate_client.request('resources/templates/list') or {}).get('result', {})
    cases.append(('prompts/list and resources/templates/list stay empty',
                  prompts == {'prompts': []} and templates == {'resourceTemplates': []},
                  {'prompts': prompts, 'templates': templates}))

    oracle_unknown = oracle_client.request('tools/call', {'name': 'nope_tool', 'arguments': {}})
    candidate_unknown = candidate_client.request('tools/call', {'name': 'nope_tool', 'arguments': {}})
    cases.append(('unknown tool fails with the same protocol error',
                  normalize(oracle_unknown.get('error')) == normalize(candidate_unknown.get('error')),
                  {'oracle': oracle_unknown.get('error'),
                   'candidate': candidate_unknown.get('error')}))

    oracle_invalid = oracle_client.request('tools/call', {'name': 'task_view', 'arguments': {}})
    candidate_invalid = candidate_client.request('tools/call', {'name': 'task_view', 'arguments': {}})
    cases.append(('invalid arguments fail with the same validation error',
                  text_of(oracle_invalid) == text_of(candidate_invalid)
                  and normalize((oracle_invalid or {}).get('result', {}).get('structuredContent'))
                  == normalize((candidate_invalid or {}).get('result', {}).get('structuredContent')),
                  {'oracle': oracle_invalid, 'candidate': candidate_invalid}))

    oracle_missing = oracle_client.request('tools/call',
                                           {'name': 'task_view', 'arguments': {'id': 'task-99'}})
    candidate_missing = candidate_client.request('tools/call',
                                                 {'name': 'task_view', 'arguments': {'id': 'task-99'}})
    cases.append(('missing task fails with the same tool error',
                  text_of(oracle_missing) == text_of(candidate_missing),
                  {'oracle': text_of(oracle_missing), 'candidate': text_of(candidate_missing)}))

    oracle_instructions = oracle_client.request('tools/call',
                                                {'name': 'get_backlog_instructions', 'arguments': {}})
    candidate_instructions = candidate_client.request('tools/call',
                                                      {'name': 'get_backlog_instructions', 'arguments': {}})
    cases.append(('instructions are consumable by current clients',
                  text_of(oracle_instructions) == text_of(candidate_instructions)
                  and 'Backlog.md Overview' in text_of(candidate_instructions),
                  {'length_oracle': len(text_of(oracle_instructions)),
                   'length_candidate': len(text_of(candidate_instructions))}))

    oracle_client.close_stdin()
    candidate_client.close_stdin()
    oracle_exit = oracle_client.wait()
    candidate_exit = candidate_client.wait()
    cases.append(('closing stdin ends the server with exit code 0',
                  oracle_exit == 0 and candidate_exit == 0,
                  {'oracle': oracle_exit, 'candidate': candidate_exit}))

    protocol_only = True
    noise = []
    for line in candidate_client.stdout_lines:
        if not line.strip():
            continue
        try:
            json.loads(line)
        except Exception:
            protocol_only = False
            noise.append(line)
    cases.append(('stdout carries protocol messages only', protocol_only,
                  {'noise': noise}))

    fallback = bare_dir('fallback')
    fallback_client = make_client(candidate, fallback)
    fallback_client.initialize()
    fallback_tools = tool_map(fallback_client.request('tools/list'))
    fallback_resources = (fallback_client.request('resources/list') or {}).get('result', {})
    fallback_read = fallback_client.request('resources/read',
                                            {'uri': 'backlog://init-required'})
    cases.append(('a project that is not initialized exposes init-required',
                  fallback_tools == {}
                  and len(fallback_resources.get('resources', [])) == 1
                  and fallback_resources['resources'][0]['uri'] == 'backlog://init-required'
                  and 'contents' in (fallback_read or {}).get('result', {}),
                  {'tools': sorted(fallback_tools), 'resources': fallback_resources}))
    fallback_client.close_stdin()
    fallback_client.wait()

    pinned = fresh_project('pinned')
    pinned_client = make_client(candidate[:1] + ['mcp', 'start', '--cwd', pinned], bare_dir('elsewhere'))
    pinned_client.initialize()
    pinned_tools = tool_map(pinned_client.request('tools/list'))
    pinned_client.close_stdin()
    pinned_client.wait()
    cases.append(('an explicit pin selects the project of the pin',
                  'task_create' in pinned_tools, {'tools': sorted(pinned_tools)}))

    roots_project = fresh_project('roots')
    roots_client = make_client(candidate, bare_dir('launch'))
    roots_client.roots = [{'uri': 'file://' + roots_project, 'name': 'roots'}]
    roots_client.initialize()
    roots_tools = tool_map(roots_client.request('tools/list'))
    roots_client.close_stdin()
    roots_client.wait()
    cases.append(('client roots select the same project source',
                  'task_create' in roots_tools, {'tools': sorted(roots_tools)}))

    schema_project = fresh_project('schemas')
    config_path = os.path.join(schema_project, 'backlog', 'config.yml')
    with open(config_path, 'r', encoding='utf-8') as handle:
        content = handle.read()
    content = content.replace('statuses: ["To Do", "In Progress", "Done"]',
                            'statuses: ["Pendiente", "Hecho"]')
    with open(config_path, 'w', encoding='utf-8') as handle:
        handle.write(content)
    schema_client = make_client(candidate[:1] + ['mcp', 'start', '--cwd', schema_project],
                                bare_dir('schemas-launch'))
    schema_client.initialize()
    schema_tools = tool_map(schema_client.request('tools/list'))
    schema_client.close_stdin()
    schema_client.wait()
    enum_values = schema_tools.get('task_create', {}).get('inputSchema', {})
    enum_values = enum_values.get('properties', {}).get('status', {}).get('enum', [])
    cases.append(('schemas follow the configuration of the selected project',
                  'Pendiente' in enum_values and 'Hecho' in enum_values,
                  {'enum': enum_values}))

    cancel_client = make_client(candidate, fresh_project('cancel'))
    cancel_client.initialize()
    cancel_client.notify('notifications/cancelled',
                          {'requestId': 999, 'reason': 'probe'})
    cancel_result = cancel_client.request('tools/list')
    cancel_client.close_stdin()
    cancel_exit = cancel_client.wait()
    cases.append(('a cancelled request leaves the session usable',
                  cancel_result is not None and cancel_exit == 0,
                  {'exit': cancel_exit}))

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
        print(f"error: pinned oracle '{ORACLE_NAME}' not found under lab/oracle-bin "
              f"above {REPO_ROOT}; pass --oracle or set HDB17_ORACLE",
              file=sys.stderr)
        return 2

    candidate = [args.candidate, 'mcp', 'start']
    oracle = [oracle_path, 'mcp', 'start']
    started = time.time()
    cases = run_cases(candidate, oracle)

    results = []
    failed = 0
    for name, ok, detail in cases:
        results.append({'case': name, 'status': 'PASS' if ok else 'FAIL',
                        'detail': detail})
        if not ok:
            failed += 1

    workspace = subprocess.run(['git', '-C', REPO_ROOT, 'status', '--porcelain'],
                               capture_output=True, text=True)
    dirty = bool(workspace.stdout.strip())
    head = args.head or subprocess.run(['git', '-C', REPO_ROOT, 'rev-parse', 'HEAD'],
                                        capture_output=True, text=True).stdout.strip()
    version = subprocess.run([args.candidate, '--version'], capture_output=True,
                              text=True).stdout.strip()
    payload = {
        'task': 'HDB-17',
        'slice': 'PAR-12',
        'transport': 'mcp-stdio',
        'oracle': {'path': oracle_path,
                   'sha256': sha256_file(oracle_path)},
        'candidate': {'version': version, 'sha256': sha256_file(args.candidate)},
        'workspace': {'head': head, 'dirty': dirty},
        'cases': results,
        'counts': {'total': len(results),
                   'passed': len(results) - failed,
                   'failed': failed},
        'duration_seconds': round(time.time() - started, 3),
    }
    text = json.dumps(payload, indent=1, ensure_ascii=False, sort_keys=True) + '\n'
    with open(args.output, 'w', encoding='utf-8') as handle:
        handle.write(text)
    print(f"cases={len(results)} passed={len(results) - failed} failed={failed}")
    return 0 if failed == 0 else 1


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


if __name__ == '__main__':
    sys.exit(main())
