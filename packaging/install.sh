#!/bin/sh
# Instalacion verificada y versionada de Hodei Boards (HDB-283, KUBE-06).
#
# Uso: packaging/install.sh <paquete> [prefijo]
#   paquete  directorio de paquete o .tar.gz producido por
#            packaging/make_package.py desde el recibo build-once
#            (HDB-279). El antiguo modo "<binario> [prefijo]" queda
#            retirado: un binario suelto no trae manifiesto de hashes
#            ni recibo que verificar.
#   prefijo  prefijo sin root (por defecto: $HOME/.local)
#
# Antes de tocar el prefijo se verifica, contra el paquete:
#   1. plataforma destino (sistema/arquitectura/glibc) frente a los
#      requisitos declarados en package-manifest.json (del recibo
#      build-once: glibc_required y target triple);
#   2. SHA-256 y tamano de cada fichero listado en el manifiesto;
#   3. coherencia del recibo build-once embebido: hash del artefacto,
#      version, revision y perfil coinciden con el manifiesto.
# Un archivo modificado o una plataforma ajena fallan aqui, sin crear
# ni modificar nada del prefijo (AC2).
#
# No hay firma criptografica en el repo (HDB-28 no la tenia): la
# integridad se fija con el manifiesto SHA-256 por fichero mas el
# recibo build-once embebido. Fije fuera del paquete el SHA-256 de
# package-manifest.json si necesita un ancla externa; ninguna clave
# se genera ni se almacena aqui.
#
# Solo tras verificar se instala en <prefijo>/versions/<etiqueta>/ y
# el enlace <prefijo>/current se cambia atomicamente (symlink nuevo +
# rename). <prefijo>/bin/hodei-boards apunta a traves de current.
# Los proyectos del usuario viven fuera del prefijo y este instalador
# nunca los toca; packaging/uninstall.sh conserva esa separacion.
#
# Ganchos de prueba documentados (simulacion de plataforma ajena):
#   HDB283_SIMULATE_TARGET  sustituye el triple detectado
#   HDB283_SIMULATE_GLIBC   sustituye la glibc detectada (p. ej. 2.36)
#
# Ancla de confianza opcional (HDB-421): si HDB421_EXPECTED_MANIFEST_SHA256
# llega en el entorno, debe coincidir con el SHA-256 de package-manifest.json
# del paquete verificado; si no, el instalador falla antes de tocar el
# prefijo. Asi el consumidor activa exactamente los bytes que verifico.
set -eu

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo "usage: $0 <package-dir|package.tar.gz> [prefix]" >&2
    exit 2
fi
PKG_SRC=$1
PREFIX=${2:-"$HOME/.local"}
command -v python3 >/dev/null 2>&1 || {
    echo "error: python3 es necesario para verificar el paquete" >&2
    exit 1
}
case $PKG_SRC in
    /*) ;;
    *) PKG_SRC=$(pwd)/$PKG_SRC ;;
esac
case $PREFIX in
    /*) ;;
    *) PREFIX=$(pwd)/$PREFIX ;;
esac
if [ ! -e "$PKG_SRC" ]; then
    echo "error: paquete no encontrado: $PKG_SRC" >&2
    exit 1
fi

WORK=$(mktemp -d)
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT INT TERM

# Paquete .tar.gz: extraccion segura solo en el area temporal.
PKG_ROOT=$PKG_SRC
case $PKG_SRC in
    *.tar.gz|*.tgz)
        mkdir -p "$WORK/pkg"
        python3 - "$PKG_SRC" "$WORK/pkg" <<'PYEOF'
import sys, tarfile
from pathlib import Path
src, dest = sys.argv[1], Path(sys.argv[2])
with tarfile.open(src, "r:gz") as tar:
    for member in tar.getmembers():
        parts = Path(member.name).parts
        if member.name.startswith("/") or ".." in parts or member.issym() or member.islnk():
            sys.exit(f"HDB283-FAIL reason=unsafe-tarball detail={member.name}")
    try:
        tar.extractall(dest, filter="data")
    except TypeError:
        tar.extractall(dest)
PYEOF
        PKG_ROOT=$WORK/pkg
        ;;
esac
if [ ! -f "$PKG_ROOT/package-manifest.json" ]; then
    echo "HDB283-FAIL reason=manifest-missing detail=no package-manifest.json in $PKG_SRC" >&2
    exit 1
fi

# Verificacion previa a tocar el prefijo (integridad + plataforma).
set +e
python3 - "$PKG_ROOT" >"$WORK/verify.out" 2>"$WORK/verify.err" <<'PYEOF'
import hashlib, json, os, platform, re, subprocess, sys
from pathlib import Path

root = Path(sys.argv[1])

def fail(reason, detail):
    print(f"HDB283-FAIL reason={reason} detail={detail}", file=sys.stderr)
    sys.exit(1)

def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()

def detect_target():
    sim = os.environ.get("HDB283_SIMULATE_TARGET")
    if sim:
        return sim
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "linux":
        arch = {"x86_64": "x86_64", "amd64": "x86_64", "aarch64": "aarch64", "arm64": "aarch64"}.get(machine, machine)
        return f"{arch}-unknown-linux-gnu"
    if system == "darwin":
        arch = {"x86_64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
        return f"{arch}-apple-darwin"
    return f"{machine}-unknown-{system}"

def detect_glibc():
    sim = os.environ.get("HDB283_SIMULATE_GLIBC")
    if sim:
        return sim
    try:
        out = subprocess.run(["ldd", "--version"], capture_output=True, text=True, timeout=10).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    match = re.search(r"(\d+)\.(\d+)", out.splitlines()[0] if out.strip() else "")
    return f"{match.group(1)}.{match.group(2)}" if match else None

def ver_tuple(text):
    return tuple(int(p) for p in text.split("."))

try:
    manifest = json.loads((root / "package-manifest.json").read_text(encoding="utf-8"))
except (OSError, json.JSONDecodeError) as exc:
    fail("manifest-unreadable", str(exc))
if manifest.get("product") != "hodei-boards":
    fail("manifest-product", f"unexpected product {manifest.get('product')!r}")
files = manifest.get("files") or []
if not files:
    fail("manifest-empty", "files list is empty")
listed = set()
for entry in files:
    rel = entry.get("path", "")
    parts = Path(rel).parts
    if not rel or rel.startswith("/") or ".." in parts:
        fail("manifest-unsafe-path", rel)
    listed.add(rel)
    path = root / rel
    if not path.is_file():
        fail("file-missing", rel)
    if path.stat().st_size != entry.get("bytes"):
        fail("file-size-mismatch", rel)
    if sha256_file(path) != entry.get("sha256"):
        fail("file-hash-mismatch", rel)

on_disk = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}
extra = sorted(on_disk - listed - {"package-manifest.json"})
if extra:
    fail("unlisted-file", extra[0])

req = manifest.get("requirements") or {}
detected_target = detect_target()
if req.get("targetTriple") != detected_target:
    fail("platform-mismatch", f"package requires {req.get('targetTriple')} host is {detected_target}")
required_glibc = req.get("glibcRequired", "0.0")
host_glibc = detect_glibc()
if host_glibc is None or ver_tuple(host_glibc) < ver_tuple(required_glibc):
    fail("glibc-too-old", f"package requires glibc >={required_glibc} host is {host_glibc}")

receipt_path = root / "build-receipt.json"
if "build-receipt.json" not in listed or not receipt_path.is_file():
    fail("receipt-missing", "build-receipt.json is not part of the package")
try:
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
except (OSError, json.JSONDecodeError) as exc:
    fail("receipt-unreadable", str(exc))
binary_entry = next((e for e in files if e["path"] == "bin/hodei-boards"), None)
if binary_entry is None:
    fail("binary-missing", "bin/hodei-boards not listed in manifest")
bo = manifest.get("buildOnce") or {}
if bo.get("receiptSha256") != sha256_file(receipt_path):
    fail("receipt-hash-mismatch", "build-receipt.json hash differs from manifest buildOnce")
if receipt.get("artifact", {}).get("sha256") != binary_entry["sha256"]:
    fail("receipt-artifact-mismatch", "receipt artifact hash != packaged binary hash")
if bo.get("artifactSha256") != binary_entry["sha256"]:
    fail("manifest-artifact-mismatch", "manifest buildOnce artifact hash != binary hash")
if (
    receipt.get("version") != manifest.get("version")
    or receipt.get("source_sha", "")[:12] != manifest.get("revision")
    or receipt.get("profile") != "release"
    or receipt.get("dirty") is not False
):
    fail("receipt-identity-mismatch", "receipt version/revision/profile do not match manifest")

print(f"LABEL={manifest.get('versionLabel','')}")
print(f"VERSION={manifest.get('version','')}")
print(f"REVISION={manifest.get('revision','')}")
print(f"FILES={len(files)}")
print(f"MANIFEST_SHA256={sha256_file(root / 'package-manifest.json')}")
PYEOF
VERIFY_RC=$?
set -e
if [ "$VERIFY_RC" -ne 0 ]; then
    cat "$WORK/verify.err" >&2
    exit 1
fi
LABEL=$(sed -n 's/^LABEL=//p' "$WORK/verify.out")
VERSION=$(sed -n 's/^VERSION=//p' "$WORK/verify.out")
REVISION=$(sed -n 's/^REVISION=//p' "$WORK/verify.out")
FILES=$(sed -n 's/^FILES=//p' "$WORK/verify.out")
MANIFEST_SHA256=$(sed -n 's/^MANIFEST_SHA256=//p' "$WORK/verify.out")
case $LABEL in
    *[!A-Za-z0-9._-]*|"") echo "HDB283-FAIL reason=bad-label detail=$LABEL" >&2; exit 1 ;;
esac
EXPECTED_MANIFEST_SHA256=${HDB421_EXPECTED_MANIFEST_SHA256:-}
if [ -n "$EXPECTED_MANIFEST_SHA256" ] && [ "$MANIFEST_SHA256" != "$EXPECTED_MANIFEST_SHA256" ]; then
    echo "HDB421-FAIL reason=trusted-anchor-mismatch detail=package-manifest.json sha256=$MANIFEST_SHA256 anchor=$EXPECTED_MANIFEST_SHA256" >&2
    exit 1
fi
echo "verificado: $FILES ficheros, plataforma y recibo build-once correctos (manifest_sha256=$MANIFEST_SHA256)"

# Instalacion: directorio versionado + cambio atomico de current.
VERSIONS_DIR=$PREFIX/versions
FINAL_DIR=$VERSIONS_DIR/$LABEL
mkdir -p "$VERSIONS_DIR"
if [ -e "$FINAL_DIR" ]; then
    EXISTING_SHA=$(python3 -c "import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest())" "$FINAL_DIR/package-manifest.json" 2>/dev/null || echo none)
    if [ "$EXISTING_SHA" != "$MANIFEST_SHA256" ]; then
        echo "HDB283-FAIL reason=label-conflict detail=$FINAL_DIR exists with different content; refusing to overwrite" >&2
        exit 1
    fi
    echo "version $LABEL ya instalada; se reutiliza sin copiar"
else
    STAGE_DIR=$VERSIONS_DIR/.staging-$LABEL-$$
    mkdir -p "$STAGE_DIR"
    cp -R "$PKG_ROOT/." "$STAGE_DIR/"
    chmod 0755 "$STAGE_DIR/bin/hodei-boards" || true
    STAGED_VERSION=$("$STAGE_DIR/bin/hodei-boards" --version 2>/dev/null || true)
    case $STAGED_VERSION in
        "hodei-boards $VERSION (revision $REVISION, profile release)")
            ;;
        *)
            rm -rf "$STAGE_DIR"
            echo "HDB283-FAIL reason=version-smoke detail=unexpected --version: $STAGED_VERSION" >&2
            exit 1
            ;;
    esac
    mv "$STAGE_DIR" "$FINAL_DIR"
fi

FINAL_VERSION=$("$FINAL_DIR/bin/hodei-boards" --version 2>/dev/null || true)
case $FINAL_VERSION in
    "hodei-boards $VERSION (revision $REVISION, profile release)") ;;
    *) echo "HDB283-FAIL reason=version-smoke detail=unexpected --version: $FINAL_VERSION" >&2; exit 1 ;;
esac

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

mkdir -p "$PREFIX/bin"
python3 - "$PREFIX" <<'PYEOF'
import os, sys
prefix = sys.argv[1]
link = os.path.join(prefix, "bin", "hodei-boards")
tmp = os.path.join(prefix, "bin", f".hodei-boards.tmp.{os.getpid()}")
try:
    os.unlink(tmp)
except FileNotFoundError:
    pass
os.symlink(os.path.join("..", "current", "bin", "hodei-boards"), tmp)
os.replace(tmp, link)
PYEOF

echo "HDB283-PASS installed label=$LABEL files=$FILES manifest_sha256=$MANIFEST_SHA256"
"$PREFIX/bin/hodei-boards" --version
echo "instalado en: $FINAL_DIR (current -> versions/$LABEL)"
