# syntax=docker/dockerfile:1.7

FROM rust:1-bookworm AS server
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY server/ server/
COPY apps/desktop/Cargo.toml apps/desktop/Cargo.toml
COPY apps/desktop/assets/ apps/desktop/assets/
COPY apps/desktop/icons/ apps/desktop/icons/
COPY apps/desktop/locales/ apps/desktop/locales/
COPY apps/desktop/src/ apps/desktop/src/
COPY protocols/cursor/ protocols/cursor/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --package cursor-server --bin cursor-server && \
    cp target/release/cursor-server /tmp/cursor-server

FROM debian:bookworm-slim
RUN apt-get update && \
    apt-get install --yes --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/* && \
    useradd --system --uid 10001 --home-dir /nonexistent --shell /usr/sbin/nologin cursor-byok && \
    mkdir -p /data && \
    chown cursor-byok:cursor-byok /data

COPY LICENSE THIRD-PARTY-LICENSES.md /usr/share/licenses/cursor-byok/
COPY --from=server /tmp/cursor-server /usr/local/bin/cursor-server

ENV CURSOR_LISTEN_ADDR=0.0.0.0:3000 \
    CURSOR_DATABASE_URL=sqlite:///data/cursor-server.db \
    RUST_LOG=cursor_server=info

USER cursor-byok
EXPOSE 3000
VOLUME ["/data"]
HEALTHCHECK --interval=10s --timeout=3s --retries=5 \
    CMD curl --fail --silent http://127.0.0.1:3000/__byok-api__/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/cursor-server"]
