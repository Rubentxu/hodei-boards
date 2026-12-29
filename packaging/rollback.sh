#!/bin/sh
# Vuelve el enlace current a una version ya instalada (HDB-283).
# No reinstala ni copia nada: solo repunta current atomicamente
# (symlink nuevo + rename) a <prefijo>/versions/<etiqueta>.
#
# Uso: packaging/rollback.sh <prefijo> <etiqueta-de-version>
#   etiqueta  directorio bajo versions/, p. ej. 0.1.0-ab12cd34ef56
#             (versionLabel del package-manifest.json de esa version)
set -eu

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <prefix> <version-label>" >&2
    exit 2
fi
PREFIX=$1
LABEL=$2
case $LABEL in
    *[!A-Za-z0-9._-]*|"") echo "error: etiqueta de version no valida: $LABEL" >&2; exit 1 ;;
esac
case $PREFIX in
    /*) ;;
    *) PREFIX=$(pwd)/$PREFIX ;;
esac
TARGET_DIR=$PREFIX/versions/$LABEL
if [ ! -d "$TARGET_DIR" ]; then
    echo "error: la version no esta instalada: $TARGET_DIR" >&2
    ls "$PREFIX/versions" >&2 2>/dev/null || true
    exit 1
fi
if [ ! -x "$TARGET_DIR/bin/hodei-boards" ]; then
    echo "error: la version instalada no tiene binario ejecutable: $TARGET_DIR/bin/hodei-boards" >&2
    exit 1
fi
command -v python3 >/dev/null 2>&1 || {
    echo "error: python3 es necesario para el cambio atomico" >&2
    exit 1
}
REVISION=${LABEL##*-}
VERSION_LINE=$("$TARGET_DIR/bin/hodei-boards" --version 2>/dev/null || true)
case $VERSION_LINE in
    *"hodei-boards "*" (revision $REVISION, profile release)") ;;
    *) echo "error: --version de $LABEL no coincide con la etiqueta: $VERSION_LINE" >&2; exit 1 ;;
esac
PREVIOUS=$(readlink "$PREFIX/current" 2>/dev/null || echo "(sin current previo)")

python3 - "$PREFIX" "$LABEL" <<'PYEOF'
import os, sys
prefix, label = sys.argv[1], sys.argv[2]
tmp = os.path.join(prefix, f".current.tmp.{os.getpid()}")
try:
    os.unlink(tmp)
except FileNotFoundError:
    pass
os.symlink(os.path.join("versions", label), tmp)
os.replace(tmp, os.path.join(prefix, "current"))
fd = os.open(prefix, os.O_RDONLY)
os.fsync(fd)
os.close(fd)
PYEOF

echo "HDB283-PASS rollback previous=$PREVIOUS current=versions/$LABEL"
"$PREFIX/bin/hodei-boards" --version 2>/dev/null || "$TARGET_DIR/bin/hodei-boards" --version
