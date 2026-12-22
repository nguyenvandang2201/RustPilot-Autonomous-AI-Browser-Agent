# syntax=docker/dockerfile:1
#
# RustPilot server with Chromium, run as a non-root user with Chrome's own sandbox on.
# Build from the repository root:
#
#   docker build -f deploy/docker/Dockerfile -t rustpilot:local .
#
# See deploy/docker/README.md for running it (compose.yaml sets the seccomp profile,
# the read-only filesystem and /dev/shm).

# ---- build ----------------------------------------------------------------------------
FROM rust:1.100.1-bookworm AS build
WORKDIR /src
# The web UI is built with trunk for wasm32.
RUN rustup target add wasm32-unknown-unknown \
 && cargo install --locked trunk --version 0.22.3
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    (cd crates/rp-web && trunk build --release) \
 && cargo build --release --locked -p rustpilot \
 && install -D target/release/rustpilot /out/rustpilot \
 && cp -r crates/rp-web/dist /out/web

# ---- run ------------------------------------------------------------------------------
FROM debian:bookworm-slim
# Chromium, fonts for Vietnamese and CJK pages, CA certificates, and tini to reap
# Chrome's child processes.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      chromium ca-certificates tini fonts-noto-core fonts-noto-cjk fonts-noto-color-emoji \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --user-group --create-home --home-dir /home/rustpilot \
      --shell /usr/sbin/nologin rustpilot \
 && install -d -o rustpilot -g rustpilot -m 0700 /data
COPY --from=build /out/rustpilot /usr/local/bin/rustpilot
COPY --from=build /out/web /usr/share/rustpilot/web

ENV RP_CHROME_PATH=/usr/bin/chromium \
    HOME=/home/rustpilot \
    RUST_LOG=info
USER 10001:10001
WORKDIR /data
VOLUME ["/data"]
EXPOSE 7878
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/rustpilot"]
# Listens on all interfaces of the container: publish the port on 127.0.0.1 only, or put
# a reverse proxy with HTTPS in front (add --trust-proxy), or pass --tls-cert/--tls-key.
CMD ["serve", "--bind", "0.0.0.0:7878", "--allow-remote", "--data-dir", "/data", \
     "--web-dir", "/usr/share/rustpilot/web"]
