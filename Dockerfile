# syntax=docker/dockerfile:1.7

ARG BUN_VERSION=1.4.5
FROM oven/bun:${BUN_VERSION} AS deps

WORKDIR /build
COPY package.json bun.lock ./
RUN bun install --frozen-lockfile

FROM deps AS build

COPY tsconfig.json ./
COPY src ./src

ARG TARGET=bun-linux-x64
ENV SOURCE_DATE_EPOCH=0
RUN bun build src/cli.tsx \
      --compile \
      --minify \
      --target="${TARGET}" \
      --define 'process.env.OPENTUI_LIBC="glibc"' \
      --outfile /out/glyph-miner

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --create-home --home-dir /home/glyph glyph

COPY --from=build --chown=glyph:glyph /out/glyph-miner /usr/local/bin/glyph-miner

USER glyph
WORKDIR /home/glyph
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["glyph-miner", "--version"]
ENTRYPOINT ["glyph-miner"]
