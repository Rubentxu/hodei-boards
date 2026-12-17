#!/usr/bin/env python3
"""Deterministic fixture copies for the HDB-16 runners.

Git does not version file mtimes, so a fresh checkout materialises every
fixture file with the time of the checkout. The server derives 'lastModified'
from the task file mtime, and the recorded PAR-13 corpus captured the fixture
at RECORDED_FIXTURE_MTIME_NS. Each runner copies the fixture and stamps that
constant instant on every entry before starting the servers, so the replay and
the differential receipt see the same mtimes on any clean checkout without
normalising 'lastModified'.
"""

from __future__ import annotations

import os
import shutil
from pathlib import Path

RECORDED_FIXTURE_MTIME_ISO = "2026-12-17T13:04:26.276Z"
RECORDED_FIXTURE_MTIME_NS = 1_797_512_666_276_000_000


def stamp_tree_mtime(root: Path, ns: int = RECORDED_FIXTURE_MTIME_NS) -> None:
    """Stamps the same mtime (and atime) on every entry below root and on root."""
    entries = sorted(root.rglob("*"), reverse=True)
    for path in [*entries, root]:
        os.utime(path, ns=(ns, ns))


def copy_fixture(fixture: Path, destination: Path) -> Path:
    """Copies the fixture and stamps the recorded instant on the copy."""
    if destination.exists():
        shutil.rmtree(destination)
    shutil.copytree(fixture, destination)
    stamp_tree_mtime(destination)
    return destination
