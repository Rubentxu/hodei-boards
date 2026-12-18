# Hodei Boards OCI image: full source build (builder + runtime).
#
# Build from the repository root:
#   podman build -f deploy/oci/Dockerfile -t hodei-boards:0.1.0 .
# The builder stage compiles the release binary from source (it needs
# network access to crates.io unless the registry cache is pre-seeded);
# the runtime stage copies only the binary into a slim base. No secret
# is baked into the image: configuration arrives by volume, ConfigMap
# or operator-created Secret references at deploy time.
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
    && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/hodei-boards /usr/local/bin/hodei-boards
WORKDIR /var/lib/hodei-boards
USER boards
EXPOSE 6420
HEALTHCHECK --interval=10s --timeout=3s --retries=3 CMD curl -fsS http://127.0.0.1:6420/healthz || exit 1
ENTRYPOINT ["hodei-boards", "browser", "--host", "0.0.0.0", "--port", "6420"]
