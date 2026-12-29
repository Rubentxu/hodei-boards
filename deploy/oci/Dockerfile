# Hodei Boards OCI image: full source build (builder + runtime).
#
# Build from the repository root:
#   podman build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 .
# The builder stage compiles the release binary from source (it needs
# network access to crates.io unless the registry cache is pre-seeded);
# the runtime stage copies only the binary into a slim base. No secret
# is baked into the image: configuration arrives by volume, ConfigMap
# or operator-created Secret references at deploy time. On an empty
# data directory the entrypoint bootstraps a fresh local project
# (`hodei-boards init --defaults --no-git`) before serving, so a clean
# install boots without manual steps; an existing project is served
# as-is.
FROM docker.io/library/rust:1-trixie AS builder
WORKDIR /src
COPY . .
RUN cargo build --release -p hodei-boards

FROM docker.io/library/debian:trixie-slim AS runtime
RUN groupadd --system --gid 10001 boards \
    && useradd --system --uid 10001 --gid boards --home-dir /var/lib/hodei-boards boards \
    && mkdir -p /var/lib/hodei-boards \
    && chown boards:boards /var/lib/hodei-boards \
    && apt-get update \
    && apt-get install -y --no-install-recommends busybox-static ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && printf '%s\n' '#!/bin/sh' 'set -eu' \
        'if [ ! -f backlog/config.yml ]; then hodei-boards init "Hodei Boards" --defaults --no-git >/dev/null 2>&1 || true; fi' \
        'exec hodei-boards browser --host 0.0.0.0 --port 6420' \
        > /usr/local/bin/hodei-boards-entrypoint \
    && chmod 0755 /usr/local/bin/hodei-boards-entrypoint
COPY --from=builder /src/target/release/hodei-boards /usr/local/bin/hodei-boards
COPY --from=builder /src/LICENSE /usr/local/share/hodei-boards/legal/LICENSE
COPY --from=builder /src/crates/hodei-boards/assets/web/NOTICE.md /usr/local/share/hodei-boards/legal/NOTICE-web.md
COPY --from=builder /src/crates/hodei-boards/assets/web/Geist-OFL.txt /usr/local/share/hodei-boards/legal/Geist-OFL.txt
WORKDIR /var/lib/hodei-boards
USER boards
EXPOSE 6420
HEALTHCHECK --interval=10s --timeout=3s --retries=3 CMD busybox wget -q -O /dev/null http://127.0.0.1:6420/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/hodei-boards-entrypoint"]
