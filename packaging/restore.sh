#!/bin/sh
# Restauracion comprobada de un proyecto Hodei Boards (perfil local).
#
# Uso: packaging/restore.sh <archivo.tar.gz> <raiz-destino>
#
# El destino debe estar vacio o no existir. Antes de instalar nada se
# verifica el SHA-256 de cada fichero contra MANIFEST.json del archivo
# y la integridad de la base SQLite operacional
# (PRAGMA integrity_check). Tras la instalacion, la reconciliacion es
# obligatoria ANTES de aceptar escritores (ver deploy/oci/README.md):
#   1. El servicio arranca sin afirmar readiness hasta recuperar la
#      autoridad (GET /readyz responde 503); la liveness no miente.
#   2. Las operaciones del journal que queden Prepared/Indeterminate
#      se reconcilian contra la fuente observada; un escritor nuevo
#      es rechazado (UnresolvedEffects) mientras existan.
#   3. Los claims restaurados con lease expirado estan expirados (no
#      se resucitan): `task explain` los muestra y otro actor puede
#      reclamar; los claims vigentes se conservan.
# Este script solo instala ficheros verificados; no arranca el servicio.
set -eu

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <archive.tar.gz> <destination-root>" >&2
    exit 2
fi
ARCHIVE=$1
DEST=$2

if [ ! -f "$ARCHIVE" ]; then
    echo "error: archivo no encontrado: $ARCHIVE" >&2
    exit 1
fi
if [ -e "$DEST" ] && [ -n "$(ls -A "$DEST" 2>/dev/null)" ]; then
    echo "error: el destino no esta vacio: $DEST" >&2
    exit 1
fi
command -v python3 >/dev/null 2>&1 || {
    echo "error: python3 es necesario para verificar el respaldo" >&2
    exit 1
}

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT INT TERM

tar -xzf "$ARCHIVE" -C "$STAGE"
if [ ! -f "$STAGE/MANIFEST.json" ]; then
    echo "error: el archivo no contiene MANIFEST.json (no es un respaldo de backup.sh)" >&2
    exit 1
fi

python3 - "$STAGE" <<'PYEOF'
import hashlib, json, os, sqlite3, sys
stage = sys.argv[1]
with open(os.path.join(stage, "MANIFEST.json"), encoding="utf-8") as handle:
    manifest = json.load(handle)
for entry in manifest["files"]:
    path = os.path.join(stage, entry["path"])
    if not os.path.isfile(path):
        sys.exit(f"error: falta {entry['path']}")
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    if digest.hexdigest() != entry["sha256"]:
        sys.exit(f"error: SHA-256 no coincide en {entry['path']}")
db = os.path.join(stage, ".hodei-boards", "operational-state", "execution.db")
if os.path.isfile(db):
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    try:
        result = conn.execute("PRAGMA integrity_check").fetchone()[0]
    finally:
        conn.close()
    if result != "ok":
        sys.exit(f"error: integrity_check de SQLite no es ok: {result}")
print(f"verificado: {len(manifest['files'])} ficheros, SHA-256 e integridad SQLite correctos")
PYEOF

mkdir -p "$DEST"
if [ -d "$STAGE/backlog" ]; then
    mkdir -p "$DEST/backlog"
    cp -R "$STAGE/backlog/." "$DEST/backlog/"
fi
if [ -d "$STAGE/.hodei-boards" ]; then
    mkdir -p "$DEST/.hodei-boards"
    cp -R "$STAGE/.hodei-boards/." "$DEST/.hodei-boards/"
fi
rm -f "$DEST/.hodei-boards/operational-state/execution.db-wal" \
      "$DEST/.hodei-boards/operational-state/execution.db-shm"
if [ -d "$DEST/backlog/.locks" ]; then
    find "$DEST/backlog/.locks" -name '*.mutex' -type d -exec rm -rf {} + 2>/dev/null || true
fi

echo "restaurado en: $DEST"
echo "siguiente paso obligatorio: reconciliar claims y operaciones pendientes antes de aceptar escritores (deploy/oci/README.md)"
