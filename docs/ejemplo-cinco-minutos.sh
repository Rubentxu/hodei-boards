#!/bin/sh
# Ejemplo reproducible de cinco minutos (HDB-302): instala Hodei Boards
# desde el paquete local, crea el primer proyecto, crea la primera tarea,
# genera la configuración MCP stdio para un agente, la prueba con un
# handshake JSON-RPC real y verifica con `doctor --support`.
#
# Uso:
#   sh docs/ejemplo-cinco-minutos.sh [paquete.tar.gz|paquete-dir] [dir-trabajo]
#
# Sin paquete, lo construye desde este checkout (build-once + make_package);
# ese setup se cronometra aparte y NO cuenta en los cinco minutos del
# tercero, que empieza con el paquete en la mano. Todo el trabajo ocurre
# bajo dir-trabajo (por defecto, un temporal nuevo): el prefijo de
# instalación y el proyecto de ejemplo no tocan $HOME ni ningún proyecto
# real. El script imprime el tiempo de cada paso del tercero.
set -eu

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
PKG=${1:-}
WORK=${2:-$(mktemp -d)}
case $WORK in
    /*) ;;
    *) WORK=$(pwd)/$WORK ;;
esac
mkdir -p "$WORK"
PREFIX="$WORK/prefix"
DEMO="$WORK/demo"
MCP_CONFIG="$WORK/mcp.json"

step_start() { STEP_T0=$(date +%s); }
step_end() {
    STEP_NOW=$(date +%s)
    echo "paso $1 ($2): $((STEP_NOW - STEP_T0))s"
}

if [ -z "$PKG" ]; then
    echo "setup (no cronometrado como paso del tercero): construir el paquete desde el checkout"
    SETUP_T0=$(date +%s)
    export CARGO_TARGET_DIR="$WORK/cargo-target"
    export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
    python3 "$REPO/scripts/build_once.py" \
        --expect-sha "$(git -C "$REPO" rev-parse HEAD)" \
        --receipt "$WORK/hdb279-receipt.json"
    PKG="$WORK/hodei-boards-paquete.tar.gz"
    python3 "$REPO/packaging/make_package.py" \
        --binary "$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release/hodei-boards" \
        --receipt "$WORK/hdb279-receipt.json" \
        --out "$WORK/hodei-boards-paquete" \
        --tarball "$PKG"
    echo "setup: $(( $(date +%s) - SETUP_T0 ))s (build_once + make_package)"
fi

TOTAL_T0=$(date +%s)

step_start
sh "$REPO/packaging/install.sh" "$PKG" "$PREFIX"
step_end 1 "instalar paquete en prefijo limpio"

step_start
export PATH="$PREFIX/bin:$PATH"
hodei-boards --version
step_end 2 "comprobar versión instalada"

step_start
mkdir -p "$DEMO"
( cd "$DEMO" && hodei-boards init "Demo cinco minutos" --defaults --no-git )
step_end 3 "crear el primer proyecto"

step_start
( cd "$DEMO" && hodei-boards task create "Primera tarea de ejemplo" \
    --ac "La tarea aparece en task list" )
step_end 4 "crear la primera tarea"

step_start
( cd "$DEMO" && hodei-boards mcp config --client generic --cwd "$DEMO" \
    --output "$MCP_CONFIG" )
python3 - "$PREFIX/bin/hodei-boards" "$DEMO" "$MCP_CONFIG" <<'PYEOF'
import json, select, subprocess, sys, time
from pathlib import Path

binary, demo, config_path = sys.argv[1], sys.argv[2], Path(sys.argv[3])
config = json.loads(config_path.read_text(encoding="utf-8"))
entry = next(iter(config["mcpServers"].values()))
# mcp config canonicalizes the invoked symlink (prefix/bin/...) to the
# real versions/<label>/bin/... path. It is the same installed binary;
# spawn exactly what a real client would spawn: the generated entry.
from pathlib import Path as _P
assert _P(entry["command"]).resolve() == _P(binary).resolve(), entry
assert "--cwd" in entry["args"] and demo in entry["args"], entry

import os as _os
# Clean probe environment: only PATH/HOME/LANG from the caller plus
# the entry's own env; never the caller's full environment.
probe_env = {
    "PATH": _os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
    "HOME": _os.environ.get("HOME", "/tmp"),
    "LANG": _os.environ.get("LANG", "C.UTF-8"),
}
probe_env.update(entry.get("env", {}))
proc = subprocess.Popen(
    [entry["command"], *entry["args"]],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    cwd=entry.get("cwd") or demo,
    env=probe_env,
)
def send(payload):
    proc.stdin.write(json.dumps(payload) + "\n")
    proc.stdin.flush()
send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
    "protocolVersion": "2025-06-18", "capabilities": {},
    "clientInfo": {"name": "ejemplo-cinco-minutos", "version": "1.0"}}})
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
send({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})

frames = {}
deadline = time.time() + 20
buffer = ""
while time.time() < deadline and len(frames) < 2:
    ready, _, _ = select.select([proc.stdout], [], [], 1.0)
    if not ready:
        continue
    chunk = proc.stdout.readline()
    if not chunk:
        break
    buffer += chunk
    while "\n" in buffer:
        line, buffer = buffer.split("\n", 1)
        if line.strip():
            frame = json.loads(line)
            if "id" in frame:
                frames[frame["id"]] = frame
proc.terminate()
try:
    proc.wait(timeout=5)
except subprocess.TimeoutExpired:
    proc.kill()

init = frames.get(1, {}).get("result", {})
tools = frames.get(2, {}).get("result", {}).get("tools", [])
assert init.get("protocolVersion") == "2025-06-18", frames
assert tools, frames
print(f"MCP OK: protocolVersion={init['protocolVersion']} serverInfo={init.get('serverInfo')} tools={len(tools)}")
PYEOF
step_end 5 "conectar agente MCP stdio (config + handshake)"

step_start
( cd "$DEMO" && hodei-boards task list )
( cd "$DEMO" && hodei-boards doctor --support )
step_end 6 "verificar (task list + doctor --support)"

echo "total tercero: $(( $(date +%s) - TOTAL_T0 ))s"
echo "EJEMPLO-PASS work=$WORK"
