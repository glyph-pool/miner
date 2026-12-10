# syntax=docker/dockerfile:1.7

FROM rust:1.88-bookworm AS build

RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential curl unzip ca-certificates \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /build
COPY . .

# OpenTUI is linked statically on Linux; the native archive is pinned by the
# fetch script and never committed.
RUN sh scripts/fetch-opentui.sh --platform linux-x64 \
 && cargo build --release --locked --package glyph-miner

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --create-home --home-dir /home/glyph glyph

COPY --from=build --chown=glyph:glyph /build/target/release/glyph-miner /usr/local/bin/glyph-miner

USER glyph
WORKDIR /home/glyph
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["glyph-miner", "--version"]
ENTRYPOINT ["glyph-miner"]
