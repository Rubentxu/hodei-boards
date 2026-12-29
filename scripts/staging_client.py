#!/usr/bin/env python3
"""Minimal OCI registry client for the HDB-296 staging lane.

Speaks the Docker/OCI registry HTTP API (V2) over loopback HTTP:
monolithic blob uploads, manifest put/get by tag or digest, blob
download by ``sha256:`` digest and blob deletion. Authentication
uses the registry Bearer token flow: a 401 challenge carries the
token realm, service and scope; the client fetches a JWT from the
realm with HTTP Basic credentials (the exercise token server in
``scripts/staging_token_server.py`` grants pull-only scopes to the
consumer principal and pull+push scopes to the publisher, scoped
to the ``hdb296/*`` repository prefix).

Only the standard library is used. Every failure raises
``RegistryError`` with a stable machine ``reason`` so the publish
and verify lanes can fail closed with a declared cause instead of
a traceback.
"""

import base64
import hashlib
import json
import re
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

MANIFEST_ACCEPT = ", ".join([
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
])
EMPTY_CONFIG_BYTES = b"{}"
EMPTY_CONFIG_DIGEST = "sha256:" + hashlib.sha256(EMPTY_CONFIG_BYTES).hexdigest()
_AUTH_PARAM = re.compile(r'(\w+)="([^"]*)"')


_DIRECT_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def _urlopen(req, timeout):
    """Loopback registries are always contacted directly, never via a proxy."""
    host = urllib.parse.urlparse(req.full_url).hostname
    if host in ("127.0.0.1", "localhost", "::1"):
        return _DIRECT_OPENER.open(req, timeout=timeout)
    return urllib.request.urlopen(req, timeout=timeout)


class RegistryError(Exception):
    def __init__(self, reason, detail, status=None):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail
        self.status = status


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def digest_of(data):
    return "sha256:" + sha256_bytes(data)


class RegistryClient:
    """One principal (username/password) against one registry base URL."""

    def __init__(self, base_url, username=None, password=None, timeout=180):
        self.base_url = base_url.rstrip("/")
        self.username = username
        self.password = password
        self.timeout = timeout
        self._tokens = {}
        self._realms = {}

    @staticmethod
    def _repo_of(path):
        parts = [p for p in urllib.parse.urlparse(path).path.split("/") if p]
        if len(parts) < 3 or parts[0] != "v2":
            return None
        repo = []
        for part in parts[1:]:
            if part in ("blobs", "manifests", "tags"):
                break
            repo.append(part)
        return "/".join(repo) or None

    def _preemptive_auth(self, method, path):
        """Cached Bearer header for a repository, once its realm is known.

        Sending the token up front matters for uploads with a body:
        answering a 401 only after the body was streamed can race
        the server closing the connection (connection reset).
        """
        repo = self._repo_of(path)
        if not repo or repo not in self._realms or not self.username:
            return None
        realm, service = self._realms[repo]
        if method in ("GET", "HEAD"):
            actions = "pull"
        elif method == "DELETE":
            actions = "delete"
        else:
            actions = "pull,push"
        token = self._fetch_token(realm, service, f"repository:{repo}:{actions}")
        return f"Bearer {token}"

    # -- token flow -------------------------------------------------------

    def _fetch_token(self, realm, service, scope):
        key = (realm, service, scope)
        if key in self._tokens:
            return self._tokens[key]
        if not self.username:
            raise RegistryError(
                "registry-unauthorized",
                "registry requires authentication and no credentials were supplied",
                status=401,
            )
        query = {}
        if service:
            query["service"] = service
        if scope:
            query["scope"] = scope
        url = realm
        if query:
            url += ("&" if "?" in url else "?") + urllib.parse.urlencode(query)
        basic = base64.b64encode(
            f"{self.username}:{self.password or ''}".encode()
        ).decode()
        req = urllib.request.Request(
            url, headers={"Authorization": f"Basic {basic}"}, method="GET"
        )
        try:
            with _urlopen(req, timeout=self.timeout) as resp:
                payload = json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            raise RegistryError(
                "registry-unauthorized",
                f"token realm rejected the credentials (HTTP {exc.code})",
                status=exc.code,
            ) from exc
        except (OSError, json.JSONDecodeError) as exc:
            raise RegistryError(
                "registry-unreachable", f"token fetch failed: {exc}"
            ) from exc
        token = payload.get("token") or payload.get("access_token")
        if not token:
            raise RegistryError(
                "registry-unauthorized", "token realm returned no token", status=401
            )
        self._tokens[key] = token
        return token

    def _open(self, req):
        """Open a request, answering one Bearer challenge if issued."""
        try:
            return _urlopen(req, timeout=self.timeout)
        except urllib.error.HTTPError as exc:
            if exc.code != 401:
                raise
            challenge = exc.headers.get("WWW-Authenticate") or ""
            params = dict(_AUTH_PARAM.findall(challenge))
            realm = params.get("realm")
            if not realm:
                raise
            realm = urllib.parse.urljoin(self.base_url + "/", realm)
            repo = self._repo_of(urllib.parse.urlparse(req.full_url).path)
            if repo:
                self._realms[repo] = (realm, params.get("service", ""))
            token = self._fetch_token(
                realm, params.get("service", ""), params.get("scope", "")
            )
            retry = urllib.request.Request(
                req.full_url,
                data=req.data,
                headers=dict(req.header_items()),
                method=req.get_method(),
            )
            retry.add_header("Authorization", f"Bearer {token}")
            return _urlopen(retry, timeout=self.timeout)

    def request(self, method, path, body=None, headers=None):
        """Return (status, headers-lowercase-dict, body-bytes)."""
        url = self.base_url + path
        hdrs = dict(headers or {})
        auth = self._preemptive_auth(method, path)
        if auth:
            hdrs["Authorization"] = auth
        req = urllib.request.Request(url, data=body, headers=hdrs, method=method)
        try:
            with self._open(req) as resp:
                data = resp.read() if method != "HEAD" else b""
                hdrs = {k.lower(): v for k, v in resp.headers.items()}
                return resp.status, hdrs, data
        except urllib.error.HTTPError as exc:
            detail = ""
            try:
                detail = exc.read().decode("utf-8", "replace")[:300]
            except OSError:
                pass
            raise RegistryError(
                _reason_for(exc.code),
                f"{method} {path} -> HTTP {exc.code} {detail}".strip(),
                status=exc.code,
            ) from exc
        except OSError as exc:
            raise RegistryError(
                "registry-unreachable", f"{method} {path} failed: {exc}"
            ) from exc

    # -- blobs ------------------------------------------------------------

    def blob_exists(self, repo, digest):
        try:
            self.request("HEAD", f"/v2/{repo}/blobs/{digest}")
            return True
        except RegistryError as exc:
            if exc.status == 404:
                return False
            raise

    def upload_blob(self, repo, data):
        """Monolithic upload; returns the ``sha256:`` digest."""
        digest = digest_of(data)
        if self.blob_exists(repo, digest):
            return digest
        _status, hdrs, _ = self.request(
            "POST", f"/v2/{repo}/blobs/uploads/", body=b"", headers={"Content-Length": "0"}
        )
        location = hdrs.get("location")
        if not location:
            raise RegistryError(
                "registry-protocol", f"blob upload for {repo} returned no Location"
            )
        url = urllib.parse.urljoin(self.base_url + "/", location)
        sep = "&" if "?" in url else "?"
        put_headers = {"Content-Type": "application/octet-stream"}
        auth = self._preemptive_auth("PUT", f"/v2/{repo}/blobs/uploads/")
        if auth:
            put_headers["Authorization"] = auth
        req = urllib.request.Request(
            f"{url}{sep}digest={urllib.parse.quote(digest)}",
            data=data,
            method="PUT",
            headers=put_headers,
        )
        try:
            with self._open(req) as resp:
                if resp.status not in (201, 200, 204):
                    raise RegistryError(
                        "registry-protocol",
                        f"blob upload PUT -> HTTP {resp.status}",
                        status=resp.status,
                    )
        except urllib.error.HTTPError as exc:
            raise RegistryError(
                _reason_for(exc.code),
                f"blob upload PUT for {repo} -> HTTP {exc.code}",
                status=exc.code,
            ) from exc
        except OSError as exc:
            raise RegistryError(
                "registry-unreachable", f"blob upload PUT for {repo} failed: {exc}"
            ) from exc
        return digest

    def download_blob(self, repo, digest):
        try:
            _status, _hdrs, data = self.request("GET", f"/v2/{repo}/blobs/{digest}")
        except RegistryError as exc:
            if exc.status == 404:
                raise RegistryError(
                    "blob-missing", f"no blob {digest} in repository {repo}", status=404
                ) from exc
            raise
        if digest_of(data) != digest:
            raise RegistryError(
                "blob-digest-mismatch",
                f"blob served for {digest} in {repo} hashes differently",
            )
        return data

    def delete_blob(self, repo, digest):
        try:
            self.request("DELETE", f"/v2/{repo}/blobs/{digest}")
            return True
        except RegistryError as exc:
            if exc.status == 404:
                return False
            raise

    # -- manifests and tags -----------------------------------------------

    def get_manifest(self, repo, ref):
        """Return (bytes, digest, content_type) for a tag or digest ref."""
        try:
            _status, hdrs, data = self.request(
                "GET",
                f"/v2/{repo}/manifests/{ref}",
                headers={"Accept": MANIFEST_ACCEPT},
            )
        except RegistryError as exc:
            if exc.status == 404:
                raise RegistryError(
                    "manifest-missing",
                    f"no manifest {ref} in repository {repo}",
                    status=404,
                ) from exc
            raise
        digest = hdrs.get("docker-content-digest") or digest_of(data)
        return data, digest, hdrs.get("content-type", "")

    def head_manifest_digest(self, repo, tag):
        """Digest currently behind a tag, or None when the tag is absent."""
        try:
            _status, hdrs, _data = self.request(
                "HEAD",
                f"/v2/{repo}/manifests/{tag}",
                headers={"Accept": MANIFEST_ACCEPT},
            )
        except RegistryError as exc:
            if exc.status == 404:
                return None
            raise
        return hdrs.get("docker-content-digest")

    def put_manifest(self, repo, tag, data, media_type):
        _status, hdrs, _ = self.request(
            "PUT",
            f"/v2/{repo}/manifests/{tag}",
            body=data,
            headers={"Content-Type": media_type},
        )
        return hdrs.get("docker-content-digest") or digest_of(data)

    def list_tags(self, repo):
        try:
            _status, _hdrs, data = self.request("GET", f"/v2/{repo}/tags/list")
        except RegistryError as exc:
            if exc.status == 404:
                return []
            raise
        payload = json.loads(data.decode("utf-8"))
        return list(payload.get("tags") or [])

    def health(self):
        _status, _hdrs, _data = self.request("GET", "/v2/")
        return True


def _reason_for(status):
    if status in (401, 403):
        return "registry-unauthorized"
    if status == 404:
        return "registry-not-found"
    return "registry-error"


def load_token_file(path, repo=None):
    """Read {username, password} JSON; refuse a file inside the repo."""
    path = Path(path)
    if repo is not None:
        try:
            path.resolve().relative_to(Path(repo).resolve())
            raise RegistryError(
                "token-in-repo",
                "staging credentials must live outside the repository; refusing",
            )
        except ValueError:
            pass
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise RegistryError(
            "token-unreadable", f"cannot read staging token file: {exc}"
        ) from exc
    if not data.get("username"):
        raise RegistryError("token-unreadable", "token file declares no username")
    return data.get("username"), data.get("password") or ""


def empty_config_descriptor():
    return {
        "mediaType": "application/vnd.oci.empty.v1+json",
        "digest": EMPTY_CONFIG_DIGEST,
        "size": len(EMPTY_CONFIG_BYTES),
    }
