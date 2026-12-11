# Build FluctlightDB server binary.
# Rust 1.89 is the MSRV of the locked crates (rusqlite 0.41.1 needs 1.89; time 0.3.55 and home 0.5.12 need 1.88).
FROM rust:1.89-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release -p fluctlight-cli

FROM debian:bookworm-slim AS runtime
LABEL org.opencontainers.image.title="FluctlightDB" \
      org.opencontainers.image.description="Embedded memory engine for AI agents — experience/activate, provenance, benchmarks" \
      org.opencontainers.image.url="https://github.com/voxmastery/FluctlightDB" \
      org.opencontainers.image.documentation="https://github.com/voxmastery/FluctlightDB/blob/main/docs/GETTING_STARTED.md" \
      org.opencontainers.image.source="https://github.com/voxmastery/FluctlightDB"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tini \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/fluctlight /usr/local/bin/fluctlight
COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

ENV FLUCTLIGHT_STORAGE=v4 \
    FLUCTLIGHT_HOME=/data \
    FLUCTLIGHT_SERVE_ADDR=0.0.0.0:8792

VOLUME ["/data"]
EXPOSE 8792

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/entrypoint.sh"]
