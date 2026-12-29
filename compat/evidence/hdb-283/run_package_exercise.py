#!/usr/bin/env python3
"""Clean-machine install exercise for HDB-283 (KUBE-06).

Reproducible, secret-free. Orchestrates the real lane end to end:

1. ``scripts/build_once.py`` builds version 1 from the clean tree
   (HDB-279 receipt) and ``packaging/make_package.py`` packages it
   (directory + deterministic tarball).
2. ``packaging/install.sh`` installs the tarball into an empty
   prefix in a temporary "clean machine" directory: integrity and
   platform are verified before anything is touched, then the
   versioned directory and the atomic ``current`` switch happen.
3. Negatives against the live prefix: a byte-altered package file, a
   simulated foreign platform and a simulated old glibc must each
   fail leaving the prefix snapshot byte-identical (AC2).
4. A second real version is built in a temporary detached worktree
   (one marker commit on top of HEAD, hence a new embedded revision),
   packaged and installed; ``packaging/rollback.sh`` returns
   ``current`` to N-1 without reinstalling.
5. ``packaging/uninstall.sh`` removes only what the installer owns;
   a sentinel user project outside the prefix and a stray file
   inside it must survive intact.

Cargo runs serially with ``CARGO_BUILD_JOBS=2`` in a dedicated
target directory. The receipt records exact commands, versions,
hashes, the host platform/glibc and available memory. Nothing here
touches the network or any secret; the temporary worktree is removed
when the exercise ends.

Run from a clean tree:
    python3 compat/evidence/hdb-283/run_package_exercise.py
"""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
TRIPLE = "x86_64-unknown-linux-gnu"


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(cmd, cwd=None, env_extra=None, timeout=1800):
    env = dict(os.environ)
    env.pop("HDB283_SIMULATE_TARGET", None)
    env.pop("HDB283_SIMULATE_GLIBC", None)
    if env_extra:
        env.update(env_extra)
    proc = subprocess.run(
        cmd, cwd=str(cwd) if cwd else None, env=env,
        capture_output=True, text=True, timeout=timeout, check=False,
    )
    return proc


def snapshot(root):
    root = Path(root)
    if not root.exists():
        return None
    result = {}
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root).as_posix()
        if path.is_symlink():
            result[f"link:{rel}"] = os.readlink(path)
        elif path.is_file():
            result[rel] = sha256_file(path)
    return result


def mem_available():
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemAvailable:"):
            return line.split(":", 1)[1].strip()
    return "unknown"


def glibc_host():
    proc = run(["ldd", "--version"])
    match = re.search(r"(\d+\.\d+)", proc.stdout.splitlines()[0] if proc.stdout.strip() else "")
    return match.group(1) if match else None


def main(argv=None):
    import argparse

    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--work", default=None, help="work directory (default: mkdtemp)")
    parser.add_argument(
        "--out",
        default=str(Path(__file__).resolve().parent / "receipt.json"),
        help="receipt JSON path",
    )
    args = parser.parse_args(argv)

    work = Path(args.work) if args.work else Path(tempfile.mkdtemp(prefix="hdb283-"))
    work.mkdir(parents=True, exist_ok=True)
    target_dir = work / "cargo-target"
    receipt_path = Path(args.out)
    checks = []
    commands = []

    def check(cid, ac, ok, detail):
        checks.append({"id": cid, "ac": ac, "status": "PASS" if ok else "FAIL", "detail": detail})

    def sh(cmd, **kw):
        commands.append(" ".join(str(c) for c in cmd))
        return run(cmd, **kw)

    head = sh(["git", "-C", str(REPO), "rev-parse", "HEAD"]).stdout.strip()
    status = sh(["git", "-C", str(REPO), "status", "--porcelain"]).stdout
    cargo_env = {"CARGO_BUILD_JOBS": "2", "CARGO_TARGET_DIR": str(target_dir)}
    info = {
        "task": "HDB-283",
        "generatedAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": {
            "kernel": run(["uname", "-a"]).stdout.strip(),
            "glibc": glibc_host(),
            "memAvailable": mem_available(),
            "head": head,
            "treeCleanAtStart": status.strip() == "",
        },
        "checks": checks,
        "commands": commands,
    }
    if status.strip():
        check("clean-tree", "AC1", False, f"worktree not clean at start: {status.splitlines()[0]}")
        receipt_path.write_text(json.dumps(info, indent=2, sort_keys=True) + "\n")
        print("HDB283-FAIL clean-tree required", file=sys.stderr)
        return 1

    binary = target_dir / TRIPLE / "release" / "hodei-boards"
    builds = {}
    try:
        # --- Version 1: build-once + package -------------------------------
        receipt1 = work / "receipt-v1.json"
        proc = sh(
            [sys.executable, str(REPO / "scripts/build_once.py"), "--repo", str(REPO),
             "--receipt", str(receipt1)],
            env_extra=cargo_env,
        )
        check("build_v1", "AC1", proc.returncode == 0, (proc.stdout.strip().splitlines() or [""])[-1])
        if proc.returncode != 0:
            raise RuntimeError(f"build v1 failed: {proc.stderr[-400:]}")
        v1 = json.loads(receipt1.read_text())
        pkg1 = work / "pkg-v1"
        tar1 = work / "pkg-v1.tar.gz"
        proc = sh([
            sys.executable, str(REPO / "packaging/make_package.py"), "--repo", str(REPO),
            "--binary", str(binary), "--receipt", str(receipt1),
            "--out", str(pkg1), "--tarball", str(tar1),
        ])
        check("package_v1", "AC1", proc.returncode == 0, proc.stdout.strip())
        if proc.returncode != 0:
            raise RuntimeError(f"package v1 failed: {proc.stderr[-400:]}")
        manifest1 = json.loads((pkg1 / "package-manifest.json").read_text())
        builds["v1"] = {
            "sourceSha": v1["source_sha"],
            "versionLine": run([str(binary), "--version"]).stdout.strip(),
            "artifactSha256": v1["artifact"]["sha256"],
            "glibcRequired": v1["glibc_required"],
            "glibcBasis": v1["glibc_required_basis"],
            "packageManifestSha256": sha256_file(pkg1 / "package-manifest.json"),
            "tarballSha256": sha256_file(tar1),
            "packageFiles": len(manifest1["files"]),
            "versionLabel": manifest1["versionLabel"],
        }
        label1 = manifest1["versionLabel"]

        # --- Install v1 from tarball into a clean prefix -------------------
        prefix = work / "prefix"
        proc = sh(["sh", str(REPO / "packaging/install.sh"), str(tar1), str(prefix)])
        version_line = run([str(prefix / "bin/hodei-boards"), "--version"]).stdout.strip()
        current = os.readlink(prefix / "current") if (prefix / "current").is_symlink() else None
        check(
            "install_v1_from_tarball_clean_prefix", "AC1",
            proc.returncode == 0 and current == f"versions/{label1}" and label1.rsplit("-", 1)[1] in version_line,
            f"rc={proc.returncode} current={current} version={version_line}",
        )
        if proc.returncode != 0:
            raise RuntimeError(f"install v1 failed: {proc.stderr[-400:]}")

        # --- AC2 negatives against the live prefix -------------------------
        before = snapshot(prefix)
        bad_pkg = work / "pkg-bad"
        shutil.copytree(pkg1, bad_pkg)
        victim = bad_pkg / "share/hodei-boards/completions/hodei-boards.bash"
        data = bytearray(victim.read_bytes())
        data[0] ^= 0xFF
        victim.write_bytes(bytes(data))
        proc = sh(["sh", str(REPO / "packaging/install.sh"), str(bad_pkg), str(prefix)])
        check(
            "tampered_byte_rejected_prefix_untouched", "AC2",
            proc.returncode != 0 and "HDB283-FAIL" in proc.stderr and snapshot(prefix) == before,
            f"rc={proc.returncode} err={proc.stderr.strip()[:160]}",
        )
        proc = sh(
            ["sh", str(REPO / "packaging/install.sh"), str(pkg1), str(prefix)],
            env_extra={"HDB283_SIMULATE_TARGET": "aarch64-unknown-linux-gnu"},
        )
        check(
            "wrong_platform_rejected_prefix_untouched", "AC2",
            proc.returncode != 0 and "platform-mismatch" in proc.stderr and snapshot(prefix) == before,
            f"rc={proc.returncode} err={proc.stderr.strip()[:160]}",
        )
        proc = sh(
            ["sh", str(REPO / "packaging/install.sh"), str(pkg1), str(prefix)],
            env_extra={"HDB283_SIMULATE_GLIBC": "2.36"},
        )
        check(
            "old_glibc_rejected_prefix_untouched", "AC2",
            proc.returncode != 0 and "glibc-too-old" in proc.stderr and snapshot(prefix) == before,
            f"rc={proc.returncode} err={proc.stderr.strip()[:160]}",
        )

        # --- Sentinel project outside the prefix ---------------------------
        sentinel = work / "sentinel-project"
        shutil.copytree(REPO / "compat/fixtures/minimal-project", sentinel)
        (sentinel / "SENTINEL.txt").write_text("proyecto centinela HDB-283\n")
        (prefix / "keep-me.txt").write_text("fichero ajeno al instalador\n")
        sentinel_before = snapshot(sentinel)

        # --- Version 2: temporary worktree, marker commit, real build ------
        v2src = work / "v2src"
        proc = sh(["git", "-C", str(REPO), "worktree", "add", "--detach", str(v2src), "HEAD"])
        check("v2_worktree", "AC1", proc.returncode == 0, proc.stderr.strip()[:160])
        if proc.returncode != 0:
            raise RuntimeError(f"worktree add failed: {proc.stderr[-400:]}")
        try:
            marker = v2src / "compat/evidence/hdb-283/.v2-marker"
            marker.write_text("segunda version construida para el ejercicio HDB-283\n")
            sh(["git", "-C", str(v2src), "add", "compat/evidence/hdb-283/.v2-marker"])
            proc = sh([
                "git", "-C", str(v2src),
                "-c", "user.name=HDB-283 exercise", "-c", "user.email=hdb283@example.invalid",
                "commit", "-qm", "chore(evidencia): marcador de segunda version (HDB-283)",
            ])
            check("v2_marker_commit", "AC1", proc.returncode == 0, proc.stderr.strip()[:160])
            receipt2 = work / "receipt-v2.json"
            proc = sh(
                [sys.executable, str(REPO / "scripts/build_once.py"), "--repo", str(v2src),
                 "--receipt", str(receipt2)],
                env_extra=cargo_env,
            )
            check("build_v2", "AC1", proc.returncode == 0, (proc.stdout.strip().splitlines() or [""])[-1])
            if proc.returncode != 0:
                raise RuntimeError(f"build v2 failed: {proc.stderr[-400:]}")
            v2 = json.loads(receipt2.read_text())
            pkg2 = work / "pkg-v2"
            proc = sh([
                sys.executable, str(REPO / "packaging/make_package.py"), "--repo", str(REPO),
                "--binary", str(binary), "--receipt", str(receipt2), "--out", str(pkg2),
            ])
            check("package_v2", "AC1", proc.returncode == 0, proc.stdout.strip())
            if proc.returncode != 0:
                raise RuntimeError(f"package v2 failed: {proc.stderr[-400:]}")
            manifest2 = json.loads((pkg2 / "package-manifest.json").read_text())
            builds["v2"] = {
                "sourceSha": v2["source_sha"],
                "versionLine": run([str(binary), "--version"]).stdout.strip(),
                "artifactSha256": v2["artifact"]["sha256"],
                "packageManifestSha256": sha256_file(pkg2 / "package-manifest.json"),
                "versionLabel": manifest2["versionLabel"],
            }
            label2 = manifest2["versionLabel"]

            proc = sh(["sh", str(REPO / "packaging/install.sh"), str(pkg2), str(prefix)])
            version_line = run([str(prefix / "bin/hodei-boards"), "--version"]).stdout.strip()
            current = os.readlink(prefix / "current") if (prefix / "current").is_symlink() else None
            check(
                "install_v2_switches_current", "AC1",
                proc.returncode == 0 and current == f"versions/{label2}" and label2.rsplit("-", 1)[1] in version_line,
                f"rc={proc.returncode} current={current} version={version_line}",
            )

            proc = sh(["sh", str(REPO / "packaging/rollback.sh"), str(prefix), label1])
            version_line = run([str(prefix / "bin/hodei-boards"), "--version"]).stdout.strip()
            current = os.readlink(prefix / "current") if (prefix / "current").is_symlink() else None
            check(
                "rollback_to_nminus1_without_reinstall", "AC1",
                proc.returncode == 0 and current == f"versions/{label1}" and label1.rsplit("-", 1)[1] in version_line,
                f"rc={proc.returncode} current={current} version={version_line}",
            )
        finally:
            run(["git", "-C", str(REPO), "worktree", "remove", "--force", str(v2src)])

        # --- Uninstall preserves user projects ------------------------------
        proc = sh(["sh", str(REPO / "packaging/uninstall.sh"), str(prefix)])
        check(
            "uninstall_removes_only_installer_owned", "AC1",
            proc.returncode == 0
            and not (prefix / "versions").exists()
            and not (prefix / "current").exists()
            and not (prefix / "current").is_symlink(),
            f"rc={proc.returncode} out={proc.stdout.strip()[:200]}",
        )
        check(
            "uninstall_preserves_sentinel_project", "AC1",
            snapshot(sentinel) == sentinel_before
            and (prefix / "keep-me.txt").read_text() == "fichero ajeno al instalador\n",
            f"sentinel files={len(sentinel_before or {})} stray_survived={(prefix / 'keep-me.txt').exists()}",
        )
    except RuntimeError as exc:
        check("exercise_completed", "AC1", False, str(exc)[:300])

    info["builds"] = builds
    info["workDir"] = str(work)
    passed = sum(1 for c in checks if c["status"] == "PASS")
    info["verdicts"] = {
        ac: "PASS"
        if any(c["ac"] == ac for c in checks)
        and all(c["status"] == "PASS" for c in checks if c["ac"] == ac)
        else "FAIL"
        for ac in ("AC1", "AC2")
    }
    info["counts"] = {"passed": passed, "failed": len(checks) - passed, "total": len(checks)}
    info["notRun"] = [
        "windows y macos: sin host; el instalador rechaza triples ajenos por el chequeo de plataforma",
        "firma criptografica: inexistente en el repo (HDB-28); la integridad es manifiesto SHA-256 + recibo build-once embebido",
        "instalacion en cluster real y publicacion: fuera de alcance (KUBE-13), sin secretos en la evidencia",
    ]
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    receipt_path.write_text(json.dumps(info, indent=2, sort_keys=True) + "\n")
    print(f"HDB283 exercise: {passed}/{len(checks)} checks PASS verdicts={info['verdicts']}")
    print(f"receipt written to {receipt_path}")
    return 0 if passed == len(checks) and checks else 1


if __name__ == "__main__":
    sys.exit(main())
