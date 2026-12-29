#!/bin/sh
# Hodei Boards OCI entrypoint: explicit startup, no silent init.
#
# Semantics mirror the Helm helper `hodei-boards.startupScript`
# (deploy/helm/hodei-boards/templates/_helpers.tpl) so chart and image
# cannot drift apart:
#   * existing project (backlog/config.yml present): serve as-is;
#   * empty data directory: initialize ONLY when the operator sets
#     HODEI_BOARDS_BOOTSTRAP=1 for this run (first install);
#   * partial data (backlog/ or .hodei-boards/ present without
#     backlog/config.yml): always refuse, never write;
#   * missing project without bootstrap: refuse to start.
# An init failure aborts the entrypoint: its output is never
# discarded and the server is never started over a failed init.
# The last line is `exec`, so the hodei-boards binary is PID 1 and
# receives SIGTERM/SIGINT directly; there is no init shim.
#
# Arguments starting with `-` (for example --version or --help) are
# passed straight to the binary without the startup gates.
# HODEI_BOARDS_DATA_DIR overrides the data directory (default
# /var/lib/hodei-boards); it exists for tests and operator mounts.
set -eu
umask 077
cd "${HODEI_BOARDS_DATA_DIR:-/var/lib/hodei-boards}"

case "${1:-}" in
  -*) exec hodei-boards "$@" ;;
esac

if [ ! -f backlog/config.yml ]; then
  if [ "${HODEI_BOARDS_BOOTSTRAP:-}" != "1" ]; then
    echo "hodei-boards-entrypoint: missing project in this data directory;" >&2
    echo "set HODEI_BOARDS_BOOTSTRAP=1 for a first install on an empty volume, or restore the volume first" >&2
    exit 1
  fi
  if [ -e backlog ] || [ -e .hodei-boards ]; then
    echo "hodei-boards-entrypoint: existing data requires recovery (partial state without backlog/config.yml); refusing to initialize" >&2
    exit 1
  fi
  hodei-boards init "Hodei Boards" --defaults --no-git --agent-instructions none
  if [ ! -s backlog/config.yml ]; then
    echo "hodei-boards-entrypoint: init finished without producing backlog/config.yml; refusing to start" >&2
    exit 1
  fi
fi

if [ "$#" -eq 0 ]; then
  set -- browser --host 0.0.0.0 --port 6420
fi
exec hodei-boards "$@"
