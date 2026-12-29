#!/usr/bin/env python3
"""Bearer token server for the HDB-296 staging registry.

Grants short-lived RS256 JWTs scoped per repository prefix. The
users file (outside the repository) declares, per principal, the
repository patterns it may access and the actions granted on them:

    {"users": {
      "publisher": {"password": "...",
                    "repos": {"hdb296/*": ["pull", "push", "delete"]}},
      "consumer":  {"password": "...",
                    "repos": {"hdb296/*": ["pull"]}}}}

A consumer asking for the ``push`` scope receives a token without
it, and the registry itself then denies the write with 403: the
separation between the staging writer and the downloading reader
is enforced by the registry, not by courtesy of the client. A
publisher asking outside its prefix receives no access entry.

The registry validates tokens against the public certificate
bundle (``auth.token.rootcertbundle``); the matching RSA private
key stays in this server process, outside the repository, and is
never logged. Passwords are compared in constant time and never
printed. This server is an exercise/local device: a production
staging registry would use the operator's identity provider and
scoped tokens instead.

Exit codes: 0 served, 2 tool/usage error (unreadable inputs).
"""

import argparse
import base64
import hashlib
import hmac
import json
import sys
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def grant_for(users, username, scope):
    """Granted (repository, actions) list for one requested scope."""
    if not scope:
        return []
    user = users.get(username) or {}
    patterns = user.get("repos") or {}
    granted = []
    for single in scope.split(";") if ";" in scope else [scope]:
        parts = single.split(":")
        if len(parts) < 3 or parts[0] != "repository":
            continue
        name = ":".join(parts[1:-1])
        wanted = [a for a in parts[-1].split(",") if a]
        allowed = []
        for pattern, actions in patterns.items():
            if pattern.endswith("/*") and name.startswith(pattern[:-1]):
                allowed = list(actions)
                break
            if pattern == name:
                allowed = list(actions)
                break
        actions = [a for a in wanted if a in allowed]
        if actions:
            granted.append({"type": "repository", "name": name, "actions": actions})
    return granted


def make_token(signing_key, issuer, service, username, access, ttl=3600, x5c=None):
    now = int(time.time())
    header = {"alg": "RS256", "typ": "JWT"}
    if x5c:
        # distribution's token verifier needs x5c (or jwk/kid) to find
        # the signing key and verify it against the rootcertbundle.
        header["x5c"] = x5c
    payload = {
        "iss": issuer,
        "sub": username,
        "aud": service,
        "exp": now + ttl,
        "nbf": now - 10,
        "iat": now,
        "jti": uuid.uuid4().hex,
        "access": access,
    }
    signing_input = (
        b64url(json.dumps(header, sort_keys=True).encode())
        + "."
        + b64url(json.dumps(payload, sort_keys=True).encode())
    )
    signature = signing_key.sign(
        signing_input.encode(),
        padding.PKCS1v15(),
        hashes.SHA256(),
    )
    return signing_input + "." + b64url(signature)


def check_basic(header, users):
    if not header or not header.startswith("Basic "):
        return None
    try:
        decoded = base64.b64decode(header[6:]).decode()
    except (ValueError, UnicodeDecodeError):
        return None
    username, sep, password = decoded.partition(":")
    if not sep:
        return None
    entry = users.get(username)
    if entry is None:
        return None
    if not hmac.compare_digest(password, entry.get("password") or ""):
        return None
    return username


def build_handler(users, signing_key, issuer, service, x5c=None):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            pass

        def _send_json(self, code, payload):
            body = json.dumps(payload).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            parsed = urlparse(self.path)
            if parsed.path == "/healthz":
                self._send_json(200, {"ok": True})
                return
            if parsed.path != "/token":
                self._send_json(404, {"error": "not found"})
                return
            username = check_basic(self.headers.get("Authorization"), users)
            if username is None:
                self._send_json(401, {"error": "invalid credentials"})
                return
            query = parse_qs(parsed.query)
            svc = (query.get("service") or [service])[0]
            scopes = query.get("scope") or []
            access = []
            for scope in scopes:
                access.extend(grant_for(users, username, scope))
            token = make_token(signing_key, issuer, svc, username, access, x5c=x5c)
            self._send_json(200, {
                "token": token,
                "access_token": token,
                "expires_in": 3600,
            })

    return Handler


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--users", required=True, help="users JSON outside the repo")
    parser.add_argument("--signing-key", required=True, help="RSA private PEM outside the repo")
    parser.add_argument("--cert", default=None, help="signing certificate PEM (sent as JWT x5c)")
    parser.add_argument("--issuer", default="hdb296-token-service")
    parser.add_argument("--service", default="hdb296-staging")
    args = parser.parse_args(argv)
    try:
        users = (json.loads(Path(args.users).read_text(encoding="utf-8")) or {}).get("users") or {}
        key = serialization.load_pem_private_key(
            Path(args.signing_key).read_bytes(), password=None
        )
        x5c = None
        if args.cert:
            from cryptography import x509
            cert = x509.load_pem_x509_certificate(Path(args.cert).read_bytes())
            der = cert.public_bytes(serialization.Encoding.DER)
            x5c = [base64.b64encode(der).decode()]
    except (OSError, json.JSONDecodeError, ValueError) as exc:
        print(f"HDB296-TOKEN-FAIL detail=cannot load inputs: {exc}", file=sys.stderr)
        return 2
    handler = build_handler(users, key, args.issuer, args.service, x5c=x5c)
    server = ThreadingHTTPServer((args.host, args.port), handler)
    print(f"HDB296-TOKEN listening={args.host}:{args.port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
