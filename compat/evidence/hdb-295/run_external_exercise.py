#!/usr/bin/env python3
"""Ejercicio externo HDB-295: MCP remoto Streamable HTTP (KUBE-25).

Declara el cliente usado: un cliente HTTP sintetico propio en
Python (http.client sobre TLS con certificado autofirmado efimero).
No es un cliente MCP oficial; habla directamente el transporte
Streamable HTTP (POST JSON-RPC, cabeceras Mcp-Session-Id y
Mcp-Protocol-Version, notificaciones de cancelacion).

Levanta el servidor de equipo real (`serve-team`) sobre un fixture
efimero, ejecuta con dos clientes externos (alice y eve) el viaje
descubrimiento -> llamada -> cancelacion, todos los negativos
obligatorios (sesion ajena, audiencia ajena, token revocado en
caliente, origen no admitido, proyecto fuera de alcance) y vuelca
receipt.json con los ids correlacionados leidos del fichero de
auditoria del propio servidor. Sin secretos: todos los tokens son
sinteticos y solo viajan sus digests SHA-256 al servidor.
"""

import argparse
import hashlib
import http.client
import json
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
FIXTURE = ROOT / "compat" / "fixtures" / "hdb16-populated"
AUDIENCE = "hrn:hodei:boards:global:acme:Project/proj-main"
OTHER_AUDIENCE = "hrn:hodei:boards:global:acme:Project/other-proj"
MCP_PATH = "/mcp/acme/proj-main"

TOKENS = {
    "alice": "alice-mcp-remote-synthetic",
    "eve": "eve-mcp-remote-synthetic",
    "mallory": "mallory-other-audience-synthetic",
    "dave": "dave-other-project-synthetic",
    "admin": "admin-mcp-remote-synthetic",
}

POLICY = """
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"""


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def digest(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def write_identities(path: Path) -> None:
    rows = [
        ("alice", "acme", "user", TOKENS["alice"], AUDIENCE, "proj-main"),
        ("eve", "acme", "user", TOKENS["eve"], AUDIENCE, "proj-main"),
        ("mallory", "acme", "user", TOKENS["mallory"], OTHER_AUDIENCE, "proj-main"),
        ("dave", "acme", "user", TOKENS["dave"], AUDIENCE, "other-proj"),
    ]
    lines = [
        f"hrn:hodei:iam:global:acme:User/{name}\t{account}\t{kind}\t{digest(token)}\t{aud}\t{proj}"
        for name, account, kind, token, aud, proj in rows
    ]
    lines.append(
        f"hrn:hodei:iam:global:acme:ServiceAccount/admin\tacme\tadmin\t{digest(TOKENS['admin'])}"
    )
    path.write_text("\n".join(lines) + "\n")


def make_cert(workdir: Path) -> tuple[Path, Path]:
    cert, key = workdir / "cert.pem", workdir / "key.pem"
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048",
            "-keyout", str(key), "-out", str(cert), "-days", "3650",
            "-nodes", "-subj", "/CN=127.0.0.1",
            "-addext", "subjectAltName=IP:127.0.0.1",
            "-addext", "basicConstraints=critical,CA:FALSE",
            "-addext", "keyUsage=critical,digitalSignature,keyEncipherment",
            "-addext", "extendedKeyUsage=serverAuth",
        ],
        check=True, capture_output=True,
    )
    return cert, key


class Client:
    def __init__(self, port: int, steps: list[dict]):
        self.port = port
        self.steps = steps
        self.ctx = ssl._create_unverified_context()

    def post(self, step, body, token=None, session=None, origin=None, path=MCP_PATH):
        headers = {
            "Accept": "application/json, text/event-stream",
            "Content-Type": "application/json",
        }
        if token:
            headers["Authorization"] = f"Bearer {token}"
        if session:
            headers["Mcp-Session-Id"] = session
        if origin:
            headers["Origin"] = origin
        conn = http.client.HTTPSConnection("127.0.0.1", self.port, context=self.ctx, timeout=10)
        conn.request("POST", path, body=json.dumps(body), headers=headers)
        resp = conn.getresponse()
        raw = resp.read().decode()
        conn.close()
        parsed = {}
        if raw:
            try:
                parsed = json.loads(raw)
            except json.JSONDecodeError:
                parsed = {"raw": raw[:200]}
        entry = {
            "step": step,
            "status": resp.status,
            "sessionId": resp.getheader("Mcp-Session-Id"),
            "requestId": body.get("id") if isinstance(body, dict) else None,
            "method": body.get("method") if isinstance(body, dict) else None,
        }
        if isinstance(parsed, dict) and "result" in parsed:
            result = parsed["result"]
            if isinstance(result, dict) and "structuredContent" in result:
                entry["structuredContentId"] = result["structuredContent"].get("id")
            if isinstance(result, dict) and "protocolVersion" in result:
                entry["negotiated"] = result["protocolVersion"]
            if isinstance(result, dict) and "tools" in result:
                entry["tools"] = [t.get("name") for t in result["tools"]]
        self.steps.append(entry)
        return resp.status, resp.getheader("Mcp-Session-Id"), parsed

    def admin_revoke(self, subject: str, token: str) -> int:
        conn = http.client.HTTPConnection("127.0.0.1", self.admin_port, timeout=10)
        conn.request(
            "POST", "/admin/revoke",
            body=json.dumps({"subject": subject}),
            headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
        )
        resp = conn.getresponse()
        resp.read()
        conn.close()
        return resp.status


def rpc(rid, method, params):
    return {"jsonrpc": "2.0", "id": rid, "method": method, "params": params}


def notification(method, params):
    return {"jsonrpc": "2.0", "method": method, "params": params}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="ruta al binario hodei-boards")
    parser.add_argument("--receipt", default=str(Path(__file__).with_name("receipt.json")))
    args = parser.parse_args()
    binary = Path(args.binary).resolve()
    if not binary.is_file():
        print(f"binario no encontrado: {binary}", file=sys.stderr)
        return 2

    workdir = Path(tempfile.mkdtemp(prefix="hdb295-evidence-"))
    steps: list[dict] = []
    checks: list[dict] = []

    def check(name: str, ok: bool, detail: str = "") -> None:
        checks.append({"check": name, "ok": ok, "detail": detail})

    public_port, admin_port = free_port(), free_port()
    server = None
    try:
        project = workdir / "project"
        shutil.copytree(FIXTURE, project)
        policy = workdir / "policy.cedar"
        policy.write_text(POLICY)
        identities = workdir / "identities.tsv"
        write_identities(identities)
        cert, key = make_cert(workdir)
        audit_file = workdir / "audit.jsonl"
        server = subprocess.Popen(
            [
                str(binary), "serve-team",
                "--host", "127.0.0.1", "--port", str(public_port),
                "--public-host", "127.0.0.1",
                "--admin-host", "127.0.0.1", "--admin-port", str(admin_port),
                "--project", str(project),
                "--account", "acme", "--source", "src-main",
                "--project-id", "proj-main",
                "--policy", str(policy), "--policy-revision", "evidence-1",
                "--identities", str(identities),
                "--tls-cert", str(cert), "--tls-key", str(key),
                "--audit-file", str(audit_file),
            ],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        deadline = time.time() + 30
        healthy = False
        while time.time() < deadline:
            try:
                conn = http.client.HTTPConnection("127.0.0.1", admin_port, timeout=2)
                conn.request("GET", "/admin/healthz")
                resp = conn.getresponse()
                resp.read()
                conn.close()
                healthy = resp.status == 200
                break
            except OSError:
                time.sleep(0.2)
        check("server_starts", healthy, f"admin healthz on {admin_port}")
        if not healthy:
            raise RuntimeError("el servidor no arranco")

        client = Client(public_port, steps)
        client.admin_port = admin_port
        info = {"name": "hdb295-synthetic-python-client", "version": "0.1.0"}

        # --- Alice: initialize (negocia 2025-03-26), discovery, call, cancel.
        status, alice_session, body = client.post(
            "alice.initialize",
            rpc(1, "initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": info}),
            token=TOKENS["alice"],
        )
        check("alice_initialize_negotiates", status == 200 and body.get("result", {}).get("protocolVersion") == "2025-03-26", f"status={status}")
        client.post("alice.initialized", notification("notifications/initialized", {}), token=TOKENS["alice"], session=alice_session)
        status, _, body = client.post("alice.tools_list", rpc(2, "tools/list", {}), token=TOKENS["alice"], session=alice_session)
        names = [t.get("name") for t in body.get("result", {}).get("tools", [])]
        check("alice_tools_list", status == 200 and "get_task" in names, f"tools={names}")
        status, _, body = client.post(
            "alice.get_task", rpc(3, "tools/call", {"name": "get_task", "arguments": {"taskId": "TASK-1"}}),
            token=TOKENS["alice"], session=alice_session,
        )
        check("alice_get_task", status == 200 and body.get("result", {}).get("structuredContent", {}).get("id") == "TASK-1", f"status={status}")
        status, _, _ = client.post(
            "alice.cancelled_99", notification("notifications/cancelled", {"requestId": 99, "reason": "ejercicio externo"}),
            token=TOKENS["alice"], session=alice_session,
        )
        check("alice_cancellation_accepted", status == 202, f"status={status}")

        # --- Eve: segundo cliente externo completo.
        status, eve_session, body = client.post(
            "eve.initialize",
            rpc(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": info}),
            token=TOKENS["eve"],
        )
        check("eve_initialize_negotiates", status == 200 and body.get("result", {}).get("protocolVersion") == "2025-06-18" and eve_session != alice_session, f"status={status}")
        status, _, _ = client.post("eve.tools_list", rpc(2, "tools/list", {}), token=TOKENS["eve"], session=eve_session)
        check("eve_tools_list", status == 200, f"status={status}")
        status, _, body = client.post(
            "eve.counts", rpc(3, "tools/call", {"name": "counts", "arguments": {}}),
            token=TOKENS["eve"], session=eve_session,
        )
        check("eve_counts_call", status == 200 and body.get("result", {}).get("isError") is False, f"status={status}")

        # --- Negativos.
        status, _, _ = client.post("neg.foreign_session", rpc(8, "tools/list", {}), token=TOKENS["eve"], session=alice_session)
        check("foreign_session_rejected", status == 403, f"status={status}")
        status, _, _ = client.post(
            "neg.other_audience",
            rpc(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": info}),
            token=TOKENS["mallory"],
        )
        check("other_audience_rejected", status == 403, f"status={status}")
        status, _, _ = client.post(
            "neg.project_out_of_scope",
            rpc(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": info}),
            token=TOKENS["dave"],
        )
        check("project_out_of_scope_rejected", status == 403, f"status={status}")
        status, _, _ = client.post(
            "neg.evil_origin", rpc(11, "tools/list", {}),
            token=TOKENS["alice"], session=alice_session, origin="https://evil.example",
        )
        check("evil_origin_rejected", status == 403, f"status={status}")
        status, _, _ = client.post("alice.still_works", rpc(12, "ping", {}), token=TOKENS["alice"], session=alice_session)
        check("alice_unaffected_by_negatives", status == 200, f"status={status}")

        # --- Revocacion en caliente via admin.
        rev_status = client.admin_revoke("hrn:hodei:iam:global:acme:User/alice", TOKENS["admin"])
        check("admin_revokes_alice", rev_status == 200, f"status={rev_status}")
        status, _, _ = client.post("neg.revoked_token", rpc(13, "tools/list", {}), token=TOKENS["alice"], session=alice_session)
        check("revoked_token_rejected_hot", status == 401, f"status={status}")
        status, _, _ = client.post("eve.still_works", rpc(14, "ping", {}), token=TOKENS["eve"], session=eve_session)
        check("eve_unaffected_by_revocation", status == 200, f"status={status}")

        # --- Recibo correlacionado desde la auditoria del servidor.
        time.sleep(0.3)
        audit_lines = []
        if audit_file.is_file():
            for line in audit_file.read_text().splitlines():
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if record.get("action") == "mcp_remote":
                    audit_lines.append({
                        "actor": record.get("actor"),
                        "outcome": record.get("outcome"),
                        "operationKey": record.get("operationKey"),
                    })

        def key_has(session, rid) -> bool:
            return any(
                r["operationKey"] and session in r["operationKey"] and f":{rid}" in r["operationKey"]
                for r in audit_lines
            )

        check("receipt_correlates_initialize", key_has(alice_session, 1) and key_has(eve_session, 1), "")
        check("receipt_correlates_calls", key_has(alice_session, 3) and key_has(eve_session, 3), "")
        check("receipt_correlates_cancellation", key_has(alice_session, 99), "")
        check("receipt_records_negatives", any(r["outcome"] == "foreign_session" for r in audit_lines) and any(r["outcome"] == "audience_rejected" for r in audit_lines) and any(r["outcome"] == "revoked" for r in audit_lines), "")

        git_rev = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
        rustc = subprocess.run(["rustc", "--version"], capture_output=True, text=True).stdout.strip()
        receipt = {
            "task": "HDB-295",
            "binary": binary.name,
            "binarySha256Prefix": hashlib.sha256(binary.read_bytes()).hexdigest()[:16],
            "gitRev": git_rev or "sin-git",
            "rustc": rustc,
            "client": "cliente HTTP sintetico propio en Python (http.client/TLS); no es un cliente MCP oficial",
            "steps": steps,
            "checks": checks,
            "auditReceipts": audit_lines,
            "sessions": {"alice": alice_session, "eve": eve_session},
            "verdict": "PASS" if all(c["ok"] for c in checks) else "FAIL",
        }
        Path(args.receipt).write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
        print(f"receipt: {args.receipt} verdict={receipt['verdict']} checks={sum(c['ok'] for c in checks)}/{len(checks)}")
        return 0 if receipt["verdict"] == "PASS" else 1
    finally:
        if server is not None:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
