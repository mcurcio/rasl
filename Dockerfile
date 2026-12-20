# rasl as a container: the `rasl` binary (the engine, its GraphQL API and web server) and the
# built web UI. Built, smoke-tested and published by .github/workflows/image.yml, and by the
# release job in ci.yml for each released version.
#
#   docker build -t rasl .
#   docker run -p 8080:8080 -p 5568:5568/udp -v ./conf:/config \
#       -e PUID=1000 -e PGID=1000 -e TZ=America/New_York rasl
#
# The entrypoint (docker/entrypoint.sh) sets PUID, PGID and UMASK, seeds the starter config
# docker/rasl.conf when /config/rasl.conf is missing, and runs rasl on RASL_PORT; the health
# check is `rasl-healthcheck`, which asks GET /health.
#
# Ubuntu 24.04, for glibc 2.39: the colour maths call the C library's, and the golden traces
# were recorded on that glibc; on another, rasl warns at start that colours may differ
# (rasl_color::maths_drift).

ARG UBUNTU_VERSION=24.04

# The web UI (web/): Vite writes it into web/dist. Node's major version is web/.nvmrc's (CI's
# Web UI job checks that they agree).
FROM node:24-slim AS web
WORKDIR /repo/web
RUN corepack enable
COPY web ./
RUN pnpm install --frozen-lockfile && pnpm build

FROM ubuntu:${UBUNTU_VERSION} AS build
# The release version `rasl --version` prints ("dev" on a local build)
ARG VERSION=dev
# python3: knobly's build script generates its parser
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gcc libc6-dev python3 \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none
WORKDIR /repo
# The toolchain rust-toolchain.toml pins, as CI and every checkout build with
COPY rust-toolchain.toml ./
RUN rustup toolchain install
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY xtask ./xtask
RUN RASL_VERSION="$VERSION" cargo build --release --locked -p rasl-app \
    && install -m 755 target/release/rasl target/release/rasl-healthcheck /usr/local/bin/

FROM ubuntu:${UBUNTU_VERSION}
# Set by the image workflow; "dev" and "unknown" on a local build
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="rasl" \
      org.opencontainers.image.description="Real-time Async Streaming for Lighting: a DMX/sACN processing engine with a web UI" \
      org.opencontainers.image.source="https://github.com/mcurcio/rasl" \
      org.opencontainers.image.url="https://github.com/mcurcio/rasl" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.licenses="MIT"
# tzdata: the Cron node reads local time from TZ, which needs the zone files. The
# entrypoint's setpriv comes with util-linux, which the base image already has.
RUN apt-get update \
    && apt-get install -y --no-install-recommends tzdata \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/rasl /usr/local/bin/rasl-healthcheck /usr/local/bin/
COPY --from=web /repo/web/dist /usr/share/rasl/ui
COPY docker/rasl.conf /usr/share/rasl/rasl.conf
COPY --chmod=755 docker/entrypoint.sh /usr/local/bin/rasl-entrypoint
# PUID and PGID default to 1000 in the entrypoint, not here
ENV RASL_UI_DIR=/usr/share/rasl/ui \
    UMASK=022 \
    RASL_PORT=8080
# Owned by the default PUID:PGID, so a new named volume is writable before the entrypoint
# changes its owner
RUN mkdir /config && chown 1000:1000 /config
# No USER: the entrypoint starts as root only to set the owner of /config, then runs rasl
# as PUID:PGID.
WORKDIR /config
VOLUME /config
# 8080: web UI and API (RASL_PORT). 5568/udp: sACN (E1.31).
EXPOSE 8080 5568/udp
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 CMD ["rasl-healthcheck"]
ENTRYPOINT ["rasl-entrypoint"]
