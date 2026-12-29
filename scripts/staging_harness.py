#!/usr/bin/env python3
"""Local staging registry harness for HDB-296 (exercise and lane test).

Starts the two local pieces a real staging registry needs here:
the Bearer token server (``scripts/staging_token_server.py``,
scope-granting publisher/consumer principals over the ``hdb296/*``
prefix) and a ``registry:2`` container published on loopback with
token auth and blob deletion enabled, storage bind-mounted in the
caller's work directory. Everything is loopback-only, credential
material lives outside the repository, and ``stop`` removes the
container and the token server.

This module is infrastructure for the exercise runner and the
PipelineK ``publish-staging`` lane test; it is not part of the
product. A production staging registry would be the operator's
own registry instance with the same token-scope contract.
"""

import base64
import http.client
import json
import secrets
import socket
import subprocess
import sys
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

REGISTRY_IMAGE = "docker.io/library/registry:2"
ISSUER = "hdb296-token-service"
SERVICE = "hdb296-staging"


def repo_root():
    return Path(__file__).resolve().parent.parent


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def make_rsa_key_and_cert(workdir):
    """Exercise RSA key + self-signed cert bundle for token signing."""
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.x509.oid import NameOID

    workdir = Path(workdir)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_path = workdir / "token-signing.key"
    key_path.write_bytes(key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.TraditionalOpenSSL,
        serialization.NoEncryption(),
    ))
    subject = x509.Name([
        x509.NameAttribute(NameOID.COMMON_NAME, ISSUER),
        x509.NameAttribute(NameOID.ORGANIZATION_NAME, "hodei-boards HDB-296 exercise"),
    ])
    now = datetime.now(timezone.utc)
    cert = (
        x509.CertificateBuilder()
        .subject_name(subject)
        .issuer_name(subject)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - timedelta(days=1))
        .not_valid_after(now + timedelta(days=30))
        .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
        .add_extension(
            x509.KeyUsage(
                digital_signature=True, content_commitment=False,
                key_encipherment=False, data_encipherment=False,
                key_agreement=False, key_cert_sign=True, crl_sign=True,
                encipher_only=False, decipher_only=False,
            ),
            critical=True,
        )
        .add_extension(
            x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False
        )
        .sign(key, hashes.SHA256())
    )
    cert_path = workdir / "auth.cert"
    cert_path.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    return key_path, cert_path


def make_credentials(workdir, prefix="hdb296"):
    """Publisher (pull+push) and consumer (pull) secrets, files outside the repo."""
    workdir = Path(workdir)
    creds = {}
    users = {"users": {}}
    for principal, actions in (("publisher", ["pull", "push", "delete"]), ("consumer", ["pull"])):
        password = secrets.token_urlsafe(24)
        users["users"][principal] = {
            "password": password,
            "repos": {f"{prefix}/*": actions},
        }
        creds[principal] = {"username": principal, "password": password}
    users_path = workdir / "staging-users.json"
    users_path.write_text(json.dumps(users, indent=2) + "\n")
    token_files = {}
    authfiles = {}
    for principal, entry in creds.items():
        token_path = workdir / f"{principal}-token.json"
        token_path.write_text(json.dumps(entry) + "\n")
        token_files[principal] = token_path
    return users_path, token_files, creds


def make_authfile(workdir, staging_url, creds):
    """Podman authfile for one principal (test/exercise containers only)."""
    host = staging_url.split("://", 1)[-1].rstrip("/")
    basic = base64.b64encode(
        f"{creds['username']}:{creds['password']}".encode()
    ).decode()
    path = Path(workdir) / f"{creds['username']}-auth.json"
    path.write_text(json.dumps({"auths": {host: {"auth": basic}}}) + "\n")
    return path


def _poll(port, path, timeout=90):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
            conn.request("GET", path)
            resp = conn.getresponse()
            resp.read()
            conn.close()
            if resp.status in (200, 401):
                return True
        except OSError:
            pass
        time.sleep(0.5)
    return False


def registry_config(token_port):
    return (
        "version: 0.1\n"
        "storage:\n"
        "  delete:\n"
        "    enabled: true\n"
        "  filesystem:\n"
        "    rootdirectory: /var/lib/registry\n"
        "http:\n"
        "  addr: :5000\n"
        "auth:\n"
        "  token:\n"
        f"    realm: http://127.0.0.1:{token_port}/token\n"
        f"    service: {SERVICE}\n"
        f"    issuer: {ISSUER}\n"
        "    rootcertbundle: /auth/auth.cert\n"
    )


class StagingStack:
    def __init__(self, workdir, container_name=None):
        self.workdir = Path(workdir)
        self.workdir.mkdir(parents=True, exist_ok=True)
        self.container_name = container_name or f"hdb296-reg-{secrets.token_hex(4)}"
        self.token_port = free_port()
        self.registry_port = free_port()
        while self.registry_port == self.token_port:
            self.registry_port = free_port()
        self.token_proc = None
        self.storage_dir = self.workdir / "registry-storage"
        self.storage_dir.mkdir(parents=True, exist_ok=True)

    @property
    def staging_url(self):
        return f"http://127.0.0.1:{self.registry_port}"

    def start(self):
        key_path, cert_path = make_rsa_key_and_cert(self.workdir)
        users_path, token_files, creds = make_credentials(self.workdir)
        self.creds = creds
        self.token_files = token_files
        log_path = self.workdir / "token-server.log"
        log = open(log_path, "ab")
        server = repo_root() / "scripts" / "staging_token_server.py"
        self.token_proc = subprocess.Popen(
            [sys.executable, str(server),
             "--port", str(self.token_port),
             "--users", str(users_path),
             "--signing-key", str(key_path),
             "--cert", str(cert_path),
             "--issuer", ISSUER, "--service", SERVICE],
            stdout=log, stderr=subprocess.STDOUT,
        )
        if not _poll(self.token_port, "/healthz"):
            raise RuntimeError("token server did not become healthy")
        config_path = self.workdir / "registry-config.yml"
        config_path.write_text(registry_config(self.token_port))
        auth_dir = self.workdir / "auth"
        auth_dir.mkdir(exist_ok=True)
        (auth_dir / "auth.cert").write_bytes(cert_path.read_bytes())
        subprocess.run(["podman", "rm", "-f", self.container_name],
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        proc = subprocess.run(
            ["podman", "run", "-d", "--name", self.container_name,
             "-p", f"127.0.0.1:{self.registry_port}:5000",
             "-v", f"{config_path}:/etc/docker/registry/config.yml:ro,z",
             "-v", f"{auth_dir}:/auth:ro,z",
             "-v", f"{self.storage_dir}:/var/lib/registry:z",
             REGISTRY_IMAGE],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=300, check=False,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"registry container failed to start: {proc.stderr[-400:]}")
        if not _poll(self.registry_port, "/v2/"):
            logs = subprocess.run(
                ["podman", "logs", self.container_name],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
            )
            raise RuntimeError(f"registry did not become healthy: {(logs.stdout + logs.stderr)[-800:]}")
        return self

    def stop(self):
        subprocess.run(["podman", "rm", "-f", self.container_name],
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        if self.token_proc is not None:
            self.token_proc.terminate()
            try:
                self.token_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.token_proc.kill()
            self.token_proc = None
