# syntax=docker/dockerfile:1
########################################
# Build Arguments - Configurable at build time
########################################
# Allow customization of m3u-proxy repository and branch
# NOTE: GitHub Actions workflow automatically overrides these with dynamic values
# based on the repository owner (e.g., m3ue/m3u-proxy for m3ue/m3u-editor)
# Default: upstream m3ue/m3u-proxy (main branch) - used for manual builds
# Override: --build-arg M3U_PROXY_REPO=https://github.com/yourusername/m3u-proxy.git
#           --build-arg M3U_PROXY_BRANCH=dev
ARG M3U_PROXY_REPO=https://github.com/m3ue/m3u-proxy.git
ARG M3U_PROXY_BRANCH=master
ARG INSTALL_CLAMAV=false

# Optional: use a local m3u-proxy directory instead of cloning from git.
# Must be a path relative to the Docker build context.
# Example (monorepo): docker build -f m3u-editor/Dockerfile .. \
#                       --build-arg M3U_PROXY_LOCAL_DIR=m3u-proxy
# Example (compose):  build: { context: .., args: { M3U_PROXY_LOCAL_DIR: m3u-proxy } }
ARG M3U_PROXY_LOCAL_DIR=""

########################################
# Stage 1: m3u-proxy builder - prepares Python proxy service
########################################
FROM alpine:3.24.2 AS proxy_builder

# Optional pinned m3u-proxy commit (full 40-char SHA). When set, the clone is
# checked out at exactly this commit and the build fails if it is invalid or
# unavailable. When empty, the tip of M3U_PROXY_BRANCH is used (manual builds).
# Also busts the layer cache whenever it changes.
ARG M3U_PROXY_COMMIT=""

# Re-declare ARGs for this stage
ARG M3U_PROXY_REPO=https://github.com/m3ue/m3u-proxy.git
ARG M3U_PROXY_BRANCH=master
ARG M3U_PROXY_LOCAL_DIR=""

WORKDIR /opt/m3u-proxy

# Install git for cloning (only needed when M3U_PROXY_LOCAL_DIR is not set)
RUN apk add --no-cache git

# Use a local directory from the build context if M3U_PROXY_LOCAL_DIR is set,
# otherwise clone from git. The --mount=type=bind makes the entire build context
# available at /build-context without copying files into the image layer.
RUN --mount=type=bind,target=/build-context \
    if [ -n "${M3U_PROXY_LOCAL_DIR}" ]; then \
        echo "Using local m3u-proxy source from build context: ${M3U_PROXY_LOCAL_DIR}" && \
        cp -r "/build-context/${M3U_PROXY_LOCAL_DIR}/." . ; \
    else \
        echo "Cloning m3u-proxy from: ${M3U_PROXY_REPO} (branch: ${M3U_PROXY_BRANCH}, commit: ${M3U_PROXY_COMMIT})" && \
        git clone -b ${M3U_PROXY_BRANCH} ${M3U_PROXY_REPO} . && \
        if [ -n "${M3U_PROXY_COMMIT}" ]; then \
            if ! echo "${M3U_PROXY_COMMIT}" | grep -Eq '^[0-9a-f]{40}$'; then \
                echo "ERROR: M3U_PROXY_COMMIT must be a full 40-character commit SHA, got: ${M3U_PROXY_COMMIT}" >&2 && exit 1; \
            fi && \
            git -c advice.detachedHead=false checkout --quiet "${M3U_PROXY_COMMIT}" && \
            if [ "$(git rev-parse HEAD)" != "${M3U_PROXY_COMMIT}" ]; then \
                echo "ERROR: m3u-proxy HEAD does not match M3U_PROXY_COMMIT" >&2 && exit 1; \
            fi && \
            echo "Checked out pinned m3u-proxy commit: ${M3U_PROXY_COMMIT}" ; \
        fi ; \
    fi && \
    rm -rf .git

########################################
# Stage 2: Comskip builder - compiles commercial detection tool
########################################
FROM alpine:3.24.2 AS comskip_builder

WORKDIR /tmp

# Build argtable2 (not in Alpine repos) then comskip from git.
# Uses --virtual=builddeps to keep only the final binary in this layer.
# ffmpeg-dev comes from the same Alpine release as the runtime's ffmpeg, so the ABI matches.
# Both are built with -std=gnu17 because GCC 15 defaults to C23, where their
# K&R-style empty-parameter declarations (e.g. getopt(), OutputFrame()) break.
RUN apk add --no-cache ffmpeg-dev && \
    apk add --no-cache --virtual=builddeps \
    autoconf automake libtool git wget tar build-base && \
    wget -q https://sourceforge.net/projects/argtable/files/argtable/argtable-2.13/argtable2-13.tar.gz && \
    tar xzf argtable2-13.tar.gz && \
    cd argtable2-13/ && \
    cp $(automake --print-libdir)/config.guess . && \
    cp $(automake --print-libdir)/config.sub . && \
    ./configure CFLAGS="-std=gnu17 -Wno-implicit-function-declaration" && make && make install && \
    cd /tmp && \
    git clone --depth 1 --branch V0.83 https://github.com/erikkaashoek/Comskip && \
    cd Comskip && ./autogen.sh && ./configure CFLAGS="-std=gnu17" && \
    sed -i '/is->dec_ctx->ticks_per_frame = /d; s/is->dec_ctx->ticks_per_frame/1/g' mpeg2dec.c && \
    make && \
    mkdir -p /opt/comskip && cp comskip /opt/comskip/ && \
    apk del builddeps ffmpeg-dev && rm -rf /var/cache/apk/* /tmp/*

########################################
# Stage 3: App builder - the app's binary (app/): the HTTP server, jobs, Horizon,
# Reverb and the schedule
########################################
# Built on Debian, not Alpine: the compiler itself on musl (rust:alpine) runs on musl's
# allocator, which makes a crate this size far slower and more memory hungry to compile. It
# still targets musl, so the binary is static and runs on the Alpine runtime below.
FROM rust:1.100-slim AS rust_worker_builder

RUN apt-get update && \
    apt-get install -y --no-install-recommends musl-tools && \
    rm -rf /var/lib/apt/lists/* && \
    rustup target add "$(uname -m)-unknown-linux-musl"

# The C the dependencies build (ring, SQLite, PCRE2, QuickJS, mimalloc) against musl too
ENV CC_x86_64_unknown_linux_musl=musl-gcc \
    CC_aarch64_unknown_linux_musl=musl-gcc

WORKDIR /build

# The release profile's single codegen unit compiles the app as one LLVM job, which needs more
# memory than a typical Docker host gives a build. Sixteen units build in parallel instead, much
# faster, at a small cost in run-time speed. BUILD_JOBS caps how many compile at once (one
# per CPU by default; each holds its share of the app in memory), for a host short of memory.
ARG CARGO_CODEGEN_UNITS=16
# (Not named CARGO_BUILD_JOBS: a build arg is in the environment, which cargo reads too.)
ARG BUILD_JOBS=
ENV CARGO_PROFILE_RELEASE_CODEGEN_UNITS=${CARGO_CODEGEN_UNITS}

# The dependencies first, in a layer of their own: it's rebuilt only when Cargo.toml, Cargo.lock
# or the patched framework crates change, so the CI layer cache keeps it between releases and a
# release compiles just the app. (A cache mount wouldn't do: CI's runners start with it empty.)
# Placeholder sources stand in for the app's; their build is deleted, so the app always rebuilds.
COPY app/Cargo.toml app/Cargo.lock app/build.rs ./
# The framework fixes Cargo.toml patches in (app/patches/README.md)
COPY app/patches ./patches
RUN target="$(uname -m)-unknown-linux-musl" && \
    mkdir -p src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs && \
    cargo build --release --locked --target "${target}" ${BUILD_JOBS:+--jobs "${BUILD_JOBS}"} && \
    rm -rf src "target/${target}/release/m3ue-worker"* \
        "target/${target}/release/.fingerprint/m3ue-worker-"* \
        "target/${target}/release/build/m3ue-worker-"* \
        "target/${target}/release/deps/app-"* "target/${target}/release/deps/libapp-"* \
        "target/${target}/release/deps/m3ue_worker-"*

COPY app/src ./src
# Embedded in the binary: the UI's root view and the mail and error views (laravel::embed!,
# include_str!), the schema (laravel::db::schema!), the version and links (config/editor.json)
# and make:resource's stubs
COPY app/resources/views ./resources/views
COPY app/database ./database
COPY app/config ./config
COPY app/stubs ./stubs

# COPY keeps the sources' original timestamps, which are older than the
# placeholder build above, so Cargo would think the app is up to date.
# Touching them makes it compile the real app.
RUN target="$(uname -m)-unknown-linux-musl" && \
    find src -name '*.rs' -exec touch {} + && \
    cargo build --release --locked --target "${target}" ${BUILD_JOBS:+--jobs "${BUILD_JOBS}"} && \
    cp "target/${target}/release/m3ue-worker" /usr/local/bin/m3ue-worker && \
    rm -rf target

########################################
# Stage 4: UI builder - the app's Inertia, React and shadcn/ui frontend (app/resources/js)
########################################
FROM node:22-alpine AS ui_builder
WORKDIR /ui

COPY app/package.json app/package-lock.json ./
# npm ci uses the lock file, which may hold only the glibc variants of the native build tools
# (@rollup/rollup-linux-x64-gnu); npm rebuild installs the musl ones for this Alpine image
RUN npm ci --silent && npm rebuild

COPY app/vite.config.ts app/tsconfig.json app/components.json ./
COPY app/resources ./resources
COPY app/public ./public

RUN NODE_ENV=production npm run build

########################################
# Stage 5: Runtime image
########################################
FROM alpine:3.24.2 AS runtime

# Labels for image metadata
LABEL org.opencontainers.image.title="m3u-editor" \
      org.opencontainers.image.description="M3U Editor - IPTV playlist management" \
      org.opencontainers.image.vendor="sparkison" \
      org.opencontainers.image.licenses="MIT"

WORKDIR /var/www/html

# Re-declare ARGs in this stage so they're available
ARG GIT_BRANCH
ARG GIT_COMMIT
ARG GIT_TAG
ARG INSTALL_CLAMAV=false

# Set environment variables
ENV GIT_BRANCH=${GIT_BRANCH} \
    GIT_COMMIT=${GIT_COMMIT} \
    GIT_TAG=${GIT_TAG} \
    WWWGROUP="m3ue" \
    WWWUSER="m3ue"

# Install ALL system packages in a single layer
# This maximizes layer caching and reduces image size
RUN apk add --no-cache \
    coreutils \
    openssl \
    supervisor \
    envsubst \
    su-exec \
    nano \
    wget \
    curl \
    curl-dev \
    sqlite \
    ca-certificates \
    bash \
    tzdata \
    redis \
    # FFmpeg 8.1 from the image's own Alpine release. Never mix in edge's: it moves
    # ahead (FFmpeg 9 needs edge's libxml2.so.16, which PostgreSQL here can't use).
    ffmpeg \
    # The web server in front of the app (docker/Caddyfile)
    caddy \
    # Both full server generations ship side by side so start-container can
    # opt an existing install into PostgreSQL 18 (POSTGRES_VERSION=18) and
    # pg_upgrade it in place - see docker/pg-cluster.sh. Everything always
    # runs from the explicit /usr/libexec/postgresql<N>/ binaries, never the
    # unversioned /usr/bin ones, so the apk-chosen PATH default below only
    # matters for anything that still shells out to a bare `psql`/`pg_dump`.
    postgresql17 \
    postgresql17-client \
    postgresql17-contrib \
    postgresql18 \
    postgresql18-client \
    postgresql18-contrib \
    python3 \
    py3-pip && \
    if [ "${INSTALL_CLAMAV}" = "true" ]; then \
        apk add --no-cache \
        clamav \
        clamav-libunrar \
        freshclam && \
        if [ -f /etc/clamav/freshclam.conf ]; then \
            sed -i 's/^\s*NotifyClamd/# NotifyClamd/' /etc/clamav/freshclam.conf; \
        fi; \
    fi && \
    # Installing both server generations flips Alpine's unversioned /usr/bin
    # default (postgres, initdb, pg_dump, ...) to the newest one (18). Pin it
    # back to 17 so anything that still shells out to a bare `psql`/`pg_dump`
    # (and a fresh install's first initdb) keeps matching the data directory
    # an existing install already has on disk. pg-cluster.sh always uses the
    # explicit /usr/libexec/postgresql<N>/ binaries regardless of this default.
    pg_versions set-default 17 && \
    rm -rf /var/cache/apk/*

# Create user and group early for proper file ownership
RUN addgroup ${WWWGROUP} && \
    adduser -h /var/www/html -s /bin/bash -G ${WWWGROUP} -D ${WWWUSER}

# Create required directories with proper ownership
RUN mkdir -p \
    /etc/supervisor.d/conf.d \
    /etc/caddy \
    /var/log/supervisor \
    /var/lib/postgresql \
    /run/postgresql && \
    touch /var/run/supervisord.pid \
    /var/log/supervisor/supervisord.log && \
    chown -R ${WWWUSER}:${WWWGROUP} \
    /var/lib/postgresql \
    /run/postgresql

# Copy configuration files (these change less frequently)
COPY --chown=${WWWUSER}:${WWWGROUP} ./docker/redis.conf /etc/redis/redis.tmpl
COPY --chown=root:root ./docker/supervisord.conf /etc/supervisor/conf.d/supervisord.conf
COPY --chown=root:root ./docker/Caddyfile /etc/caddy/Caddyfile

# Copy container startup script
COPY --chmod=755 start-container /usr/local/bin/start-container

# Copy m3u-proxy from builder stage
COPY --from=proxy_builder --chown=${WWWUSER}:${WWWGROUP} /opt/m3u-proxy /opt/m3u-proxy

# Install m3u-proxy Python dependencies
# Using --break-system-packages since we control the container and don't need isolation
RUN if [ -f /opt/m3u-proxy/requirements.txt ]; then \
        pip3 install --no-cache-dir --break-system-packages -r /opt/m3u-proxy/requirements.txt; \
    fi

# Copy Comskip binary from builder stage
COPY --from=comskip_builder /opt/comskip/comskip /usr/local/bin/comskip
# Copy libargtable2.so* that comskip depends on at runtime (Alpine musl loader)
COPY --from=comskip_builder /usr/local/lib/libargtable2.so.* /usr/lib/

# The app's binary, started by docker/app.sh
COPY --from=rust_worker_builder /usr/local/bin/m3ue-worker /usr/local/bin/m3ue-worker
# The UI's built assets, served from the worker's directory (docker/app.sh)
COPY --from=ui_builder /ui/public /opt/m3ue-worker/public

# Copy application code (changes more frequently)
COPY --chown=${WWWUSER}:${WWWGROUP} . /var/www/html

# Create git info file
RUN echo "GIT_BRANCH=${GIT_BRANCH}" > /var/www/html/.git-info && \
    echo "GIT_COMMIT=${GIT_COMMIT}" >> /var/www/html/.git-info && \
    echo "GIT_TAG=${GIT_TAG}" >> /var/www/html/.git-info && \
    echo "BUILD_DATE=$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> /var/www/html/.git-info && \
    chown ${WWWUSER}:${WWWGROUP} /var/www/html/.git-info

# The app's `app:` commands with the container's settings (`m3ue configure-pg-trgm` runs
# `app:configure-pg-trgm`)
RUN printf '#!/bin/sh\nexec /bin/sh /var/www/html/docker/app.sh "app:$@"\n' > /usr/bin/m3ue && \
    chmod +x /usr/bin/m3ue

# Set write permissions on the storage directory (the COPY above already set its owner)
RUN chmod -R 775 /var/www/html/storage 2>/dev/null || true

# Note: Ports are configured via environment variables (APP_PORT, REVERB_PORT, etc.)
# and should be exposed in docker-compose.yml or via -p flags as needed.
# Default ports: APP_PORT=36400, REVERB_PORT=36800, M3U_PROXY_PORT=8085, XTREAM_PORT=36401

# Health check for the application
# APP_PORT is set at runtime (default 36400); use the same default here so the
# Dockerfile HEALTHCHECK works even when docker-compose is not in use.
HEALTHCHECK --interval=30s --timeout=10s --start-period=60s --retries=3 \
    CMD curl -f http://localhost:${APP_PORT:-36400}/up || exit 1

# Final entrypoint
ENTRYPOINT ["start-container"]
