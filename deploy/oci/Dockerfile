# Hodei Boards OCI image: the single image definition (HDB-285).
#
# This Dockerfile builds identically with Podman and Docker: it uses
# only portable syntax (FROM/RUN/COPY/ARG/LABEL/ENV/USER/WORKDIR/
# EXPOSE/STOPSIGNAL/HEALTHCHECK/ENTRYPOINT/CMD) and never rebuilds
# the binary. The build context is a staging directory containing
# exactly these files, all taken from this repository plus the
# release binary produced by the build-once lane (HDB-279):
#
#   hodei-boards       build-once release binary
#                      (<target>/x86_64-unknown-linux-gnu/release/hodei-boards)
#   entrypoint.sh      deploy/oci/entrypoint.sh
#   LICENSE            repository root LICENSE (MIT)
#   NOTICE-web.md      crates/hodei-boards/assets/web/NOTICE.md
#   Geist-OFL.txt      crates/hodei-boards/assets/web/Geist-OFL.txt
#
#   python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)"
#   stage=$(mktemp -d)
#   cp <target>/x86_64-unknown-linux-gnu/release/hodei-boards "$stage/hodei-boards"
#   cp deploy/oci/entrypoint.sh LICENSE "$stage/"
#   cp crates/hodei-boards/assets/web/NOTICE.md "$stage/NOTICE-web.md"
#   cp crates/hodei-boards/assets/web/Geist-OFL.txt "$stage/"
#   podman build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 "$stage"
#   # identical with Docker:
#   docker build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 "$stage"
#
# scripts/oci_image_check.py stages the context, builds and probes
# the image; pipeline.kts stage ops-image runs it. No secret is
# baked into the image: configuration arrives by volume, ConfigMap
# or operator-created Secret references at deploy time. The base
# image is pinned by digest and the apt packages by exact version;
# if a pinned package version leaves the Debian pool the build
# fails closed instead of silently drifting. Operating-system
# license references and provenance: deploy/oci/OS-LICENSES.md.
# The binary requires GLIBC >= 2.39 (see compat/evidence/hdb-279/);
# Debian 13 (trixie) ships glibc 2.41.
FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

ARG HODEI_BOARDS_VERSION=0.1.0
ARG SOURCE_REVISION=unknown

LABEL org.opencontainers.image.title="hodei-boards" \
      org.opencontainers.image.description="Hodei Boards single-process server with embedded web client" \
      org.opencontainers.image.version="${HODEI_BOARDS_VERSION}" \
      org.opencontainers.image.revision="${SOURCE_REVISION}" \
      org.opencontainers.image.licenses="MIT"

RUN groupadd --system --gid 10001 boards \
    && useradd --system --uid 10001 --gid boards --home-dir /var/lib/hodei-boards boards \
    && mkdir -p /var/lib/hodei-boards /usr/local/share/hodei-boards/legal \
    && chown boards:boards /var/lib/hodei-boards \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        busybox-static=1:1.37.0-6+b9 \
        ca-certificates=20250419+deb13u1 \
    && rm -rf /var/lib/apt/lists/* \
    && dpkg-query -W -f='${Package} ${Version} ${Architecture}\n' \
        | sort > /usr/local/share/hodei-boards/legal/os-packages.tsv \
    && chown -R boards:boards /usr/local/share/hodei-boards/legal

COPY hodei-boards /usr/local/bin/hodei-boards
COPY entrypoint.sh /usr/local/bin/hodei-boards-entrypoint
COPY LICENSE /usr/local/share/hodei-boards/legal/LICENSE
COPY NOTICE-web.md /usr/local/share/hodei-boards/legal/NOTICE-web.md
COPY Geist-OFL.txt /usr/local/share/hodei-boards/legal/Geist-OFL.txt
RUN chmod 0755 /usr/local/bin/hodei-boards /usr/local/bin/hodei-boards-entrypoint

ENV HOME=/var/lib/hodei-boards \
    HODEI_BOARDS_CACHE_DIR=/tmp/boards-cache

WORKDIR /var/lib/hodei-boards
USER boards
EXPOSE 6420
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=10s --timeout=3s --retries=3 CMD busybox wget -q -O /dev/null http://127.0.0.1:6420/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/hodei-boards-entrypoint"]
CMD ["browser", "--host", "0.0.0.0", "--port", "6420"]
