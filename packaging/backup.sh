#!/bin/sh
# Respaldo comprobado de un proyecto Hodei Boards (perfil local).
#
# Uso: packaging/backup.sh <raiz-del-proyecto> <destino.tar.gz>
#
# Incluye TODO el estado durable del perfil:
#   - backlog/ completo: fuente canonica (config, tareas, documentos,
#     decisiones, borradores, hitos) mas los laterales durables
#     .evidence/ (evidencia y aceptaciones AG-03), .locks/ (claims de
#     fichero AG-01) y .proposals/ (propuestas AG-04).
#   - .hodei-boards/operational-state/execution.db: journal HST-02,
#     solicitudes y recibos de ejecucion INT-01, outbox de auditoria,
#     leases de escritor, cabezas confirmadas y proyecciones. La copia
#     se hace con la API de respaldo de SQLite (python3), consistente
#     aunque el servicio este en marcha; nunca se copia el fichero en
#     caliente a pelo.
# Excluye la cache de lectura de tareas (HODEI_BOARDS_CACHE_DIR): es
# reconstruible (reindexacion) y no forma parte del respaldo.
# Los directorios mutex transitorios de claims (*.mutex) no se
# respaldan: son coordinacion efimera, no registros.
#
# El archivo contiene MANIFEST.json con SHA-256 de cada fichero, que
# packaging/restore.sh verifica antes de instalar nada.
# Ningun secreto debe vivir dentro del arbol del proyecto: el respaldo
# no cifra; proteja el destino como protege cualquier copia de datos.
set -eu

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <project-root> <destination.tar.gz>" >&2
    exit 2
fi
ROOT=$1
DEST=$2
case $DEST in
    /*) ;;
    *) DEST=$(pwd)/$DEST ;;
esac

if [ ! -f "$ROOT/backlog/config.yml" ]; then
    echo "error: no hay proyecto Hodei Boards en $ROOT (falta backlog/config.yml)" >&2
    exit 1
fi
command -v python3 >/dev/null 2>&1 || {
    echo "error: python3 es necesario para la copia consistente de SQLite" >&2
    exit 1
}

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT INT TERM

mkdir -p "$STAGE/backlog"
cp -R "$ROOT/backlog/." "$STAGE/backlog/"
if [ -d "$STAGE/backlog/.locks" ]; then
    find "$STAGE/backlog/.locks" -name '*.mutex' -type d -exec rm -rf {} + 2>/dev/null || true
fi

# Estado operacional: copia consistente de SQLite, nunca el fichero suelto.
if [ -d "$ROOT/.hodei-boards" ]; then
    mkdir -p "$STAGE/.hodei-boards"
    cp -R "$ROOT/.hodei-boards/." "$STAGE/.hodei-boards/"
    SRC_DB="$ROOT/.hodei-boards/operational-state/execution.db"
    DST_DB="$STAGE/.hodei-boards/operational-state/execution.db"
    if [ -f "$SRC_DB" ]; then
        rm -f "$DST_DB" "$DST_DB-wal" "$DST_DB-shm"
        mkdir -p "$(dirname "$DST_DB")"
        python3 - "$SRC_DB" "$DST_DB" <<'PYEOF'
import sqlite3, sys
src = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
dst = sqlite3.connect(sys.argv[2])
src.backup(dst)
dst.close()
src.close()
PYEOF
    fi
fi

python3 - "$STAGE" <<'PYEOF'
import hashlib, json, os, sys
stage = sys.argv[1]
files = []
for dirpath, dirnames, filenames in os.walk(stage):
    dirnames.sort()
    for name in sorted(filenames):
        path = os.path.join(dirpath, name)
        rel = os.path.relpath(path, stage)
        digest = hashlib.sha256()
        with open(path, "rb") as handle:
            for chunk in iter(lambda: handle.read(65536), b""):
                digest.update(chunk)
        files.append({"path": rel, "sha256": digest.hexdigest(), "bytes": os.path.getsize(path)})
manifest = {
    "tool": "hodei-boards packaging/backup.sh",
    "contents": [
        "backlog/ (fuente canonica + .evidence/ + .locks/ claims + .proposals/)",
        ".hodei-boards/operational-state/ (journal, solicitudes/recibos, auditoria, leases, proyecciones)",
    ],
    "excludes": [
        "cache de lectura de tareas (reconstruible por reindexacion)",
        "directorios mutex transitorios de claims (*.mutex)",
    ],
    "files": files,
}
with open(os.path.join(stage, "MANIFEST.json"), "w", encoding="utf-8") as handle:
    json.dump(manifest, handle, indent=2, ensure_ascii=False)
    handle.write("\n")
print(f"manifest: {len(files)} ficheros")
PYEOF

mkdir -p "$(dirname "$DEST")"
tar -czf "$DEST" -C "$STAGE" .
echo "respaldo creado: $DEST"
