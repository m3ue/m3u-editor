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
ARG INSTALL_DEV_DEPENDENCIES=false
ARG INSTALL_CLAMAV=false

# Optional: use a local m3u-proxy directory instead of cloning from git.
# Must be a path relative to the Docker build context.
# Example (monorepo): docker build -f m3u-editor/Dockerfile .. \
#                       --build-arg M3U_PROXY_LOCAL_DIR=m3u-proxy
# Example (compose):  build: { context: .., args: { M3U_PROXY_LOCAL_DIR: m3u-proxy } }
ARG M3U_PROXY_LOCAL_DIR=""

########################################
# Stage 1: Composer builder - installs PHP dependencies
########################################
FROM composer:2 AS composer_builder
WORKDIR /app
ARG INSTALL_DEV_DEPENDENCIES=false

# Copy composer metadata first for better layer caching
COPY composer.json composer.lock ./

# Install dependencies first (cached if composer files unchanged)
# Some platform requirements (ext-intl, ext-pcntl) are provided by the runtime image
RUN if [ "${INSTALL_DEV_DEPENDENCIES}" = "true" ]; then \
        composer install --no-interaction --no-progress -o --prefer-dist --ignore-platform-reqs --no-scripts --no-autoloader; \
    else \
        composer install --no-dev --no-interaction --no-progress -o --prefer-dist --ignore-platform-reqs --no-scripts --no-autoloader; \
    fi

# Copy application code for autoload generation
COPY app/ ./app/
COPY bootstrap/ ./bootstrap/
COPY config/ ./config/
COPY database/ ./database/
COPY routes/ ./routes/
COPY artisan ./

# Generate optimized autoloader
RUN if [ "${INSTALL_DEV_DEPENDENCIES}" = "true" ]; then \
        composer dump-autoload --optimize; \
    else \
        composer dump-autoload --no-dev --optimize --classmap-authoritative; \
    fi

########################################
# Stage 2: Node builder - builds frontend assets
########################################
FROM node:22-alpine AS node_builder
WORKDIR /app

# Copy package files first for better layer caching
# Docker will automatically invalidate this layer when package*.json files change
COPY package.json package-lock.json ./

# Install all dependencies including dev deps (Vite is needed for build)
# Note: NODE_ENV must NOT be set to production here, or npm ci will skip devDependencies
# npm ci uses the lock file, which may contain only the glibc optional dep
# (@rollup/rollup-linux-x64-gnu). Running npm rebuild afterwards forces npm to
# resolve and install the correct musl variant for this Alpine environment.
RUN npm ci --silent && npm rebuild

# Copy only files needed for the build
COPY vite.config.js postcss.config.js ./
COPY resources/ ./resources/
COPY public/ ./public/

# Copy app/ so Tailwind v4 can scan @source '../../app/Filament' for used classes
COPY app/ ./app/

# Copy vendor built by composer stage for Vite to resolve vendor CSS
COPY --from=composer_builder /app/vendor ./vendor

# Run the frontend build (Vite) with production optimizations
# NODE_ENV=production enables minification and tree-shaking
RUN NODE_ENV=production npm run build && \
    # Clean up node_modules after build - not needed in final image
    rm -rf node_modules

########################################
# Stage 3: m3u-proxy builder - prepares Python proxy service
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
# Stage 3.5: Comskip builder — compiles commercial detection tool
########################################
FROM alpine:3.24.2 AS comskip_builder

WORKDIR /tmp

# Build argtable2 (not in Alpine repos) then comskip from git.
# Uses --virtual=builddeps to keep only the final binary in this layer.
# ffmpeg-dev must come from edge to match the runtime ffmpeg ABI.
# @edge tag doesn't work inside --virtual, so install ffmpeg-dev separately.
# Both are built with -std=gnu17 because GCC 15 defaults to C23, where their
# K&R-style empty-parameter declarations (e.g. getopt(), OutputFrame()) break.
RUN echo "@edge https://dl-cdn.alpinelinux.org/alpine/edge/main" >> /etc/apk/repositories && \
    echo "@edge https://dl-cdn.alpinelinux.org/alpine/edge/community" >> /etc/apk/repositories && \
    apk update && \
    apk add --no-cache ffmpeg-dev@edge spirv-tools@edge && \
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
# Stage 3.6: Rust worker builder - the Laravel for Rust worker (rust-worker/): jobs, Horizon, Reverb
########################################
FROM rust:1.100-alpine AS rust_worker_builder

RUN apk add --no-cache build-base

WORKDIR /build

COPY rust-worker/Cargo.toml rust-worker/Cargo.lock ./
COPY rust-worker/src ./src
# Embedded in the binary (laravel::embed!): the UI's root view and the mail views
COPY rust-worker/resources/views ./resources/views

# A static musl binary, so the runtime stage needs no Rust toolchain or extra libraries
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked && \
    cp target/release/m3ue-worker /usr/local/bin/m3ue-worker

########################################
# Stage 3.7: UI builder - the Rust app's Inertia, React and shadcn/ui frontend (rust-worker/resources/js)
########################################
FROM node:22-alpine AS ui_builder
WORKDIR /ui

COPY rust-worker/package.json rust-worker/package-lock.json ./
# npm rebuild picks the musl variants of the native build tools (see the node_builder stage)
RUN npm ci --silent && npm rebuild

COPY rust-worker/vite.config.ts rust-worker/tsconfig.json rust-worker/components.json ./
COPY rust-worker/resources ./resources
COPY rust-worker/public ./public

RUN NODE_ENV=production npm run build

########################################
# Stage 4: Runtime image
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

# Add Alpine edge repositories and install ALL system packages in a single layer
# This maximizes layer caching and reduces image size
RUN echo "@edge https://dl-cdn.alpinelinux.org/alpine/edge/main" >> /etc/apk/repositories && \
    echo "@edge https://dl-cdn.alpinelinux.org/alpine/edge/community" >> /etc/apk/repositories && \
    apk update && apk add --no-cache \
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
    nodejs \
    npm \
    redis \
    # FFmpeg 8.0 from Alpine edge (with matching edge deps to avoid symbol mismatches)
    # glslang-libs, spirv-tools, and vulkan-loader must also come from edge
    # to match the ABI that ffmpeg@edge was built against.
    ffmpeg@edge \
    glslang-libs@edge \
    spirv-tools@edge \
    vulkan-loader@edge \
    # >=1.30.7 for the Nov 2026 HTTP/2 + resolver CVEs (CVE-2026-123007 et al). The
    # version constraint also busts the cached apk layer in CI so it gets refetched.
    "nginx>=1.30.7" \
    # Both full server generations ship side by side so start-container can
    # opt an existing install into PostgreSQL 18 (POSTGRES_VERSION=18) and
    # pg_upgrade it in place - see docker/8.4/pg-cluster.sh. Everything always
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
    py3-pip \
    # PHP from Alpine edge until the 8.4.28 security release (phpAfterShell,
    # CVE-2026-126714 et al) is backported to 3.24. Every php84 package,
    # including the base and pecl extensions, must come from edge together so
    # they share one build. Switch back to the 3.24 packages once it lands.
    # The >=8.4.28 constraint fails the build until edge has it, and busts the
    # cached apk layer in CI so it gets refetched (same as nginx below).
    "php84@edge>=8.4.28" \
    "php84-common@edge>=8.4.28" \
    php84-cli@edge \
    php84-fpm@edge \
    php84-posix@edge \
    php84-openssl@edge \
    php84-sqlite3@edge \
    php84-gd@edge \
    php84-curl@edge \
    php84-intl@edge \
    php84-imap@edge \
    php84-mbstring@edge \
    php84-xml@edge \
    php84-zip@edge \
    php84-bcmath@edge \
    php84-soap@edge \
    php84-xmlreader@edge \
    php84-xmlwriter@edge \
    php84-iconv@edge \
    php84-ldap@edge \
    php84-tokenizer@edge \
    php84-msgpack@edge \
    php84-opcache@edge \
    php84-pdo_sqlite@edge \
    php84-pdo_pgsql@edge \
    php84-phar@edge \
    php84-fileinfo@edge \
    php84-pecl-igbinary@edge \
    php84-pecl-imagick@edge \
    php84-pecl-redis@edge \
    php84-pcntl@edge && \
    if [ "${INSTALL_CLAMAV}" = "true" ]; then \
        apk add --no-cache \
        clamav \
        clamav-libunrar \
        freshclam && \
        if [ -f /etc/clamav/freshclam.conf ]; then \
            sed -i 's/^\s*NotifyClamd/# NotifyClamd/' /etc/clamav/freshclam.conf; \
        fi; \
    fi && \
    ln -s /usr/bin/php84 /usr/bin/php && \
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

# Setup cron for Laravel scheduler. PHP_INI_SCAN_DIR adds docker/8.4/php-scheduler.ini (an
# opcache file cache) to this run and the commands it starts; start-container clears the cache on boot.
RUN echo '* * * * * cd /var/www/html && mkdir -p /tmp/opcache-cli && PHP_INI_SCAN_DIR=:/etc/php84/scheduler.d /usr/bin/php artisan schedule:run >> /dev/null 2>&1' | crontab -

# Create required directories with proper ownership
RUN mkdir -p \
    /etc/supervisor.d/conf.d \
    /var/log/supervisor \
    /var/lib/postgresql \
    /run/postgresql && \
    touch /var/run/supervisord.pid \
    /var/log/supervisor/supervisord.log && \
    chown -R ${WWWUSER}:${WWWGROUP} \
    /var/lib/nginx \
    /var/lib/postgresql \
    /run/postgresql

# Copy configuration files (these change less frequently)
COPY --chown=${WWWUSER}:${WWWGROUP} ./docker/8.4/redis.conf /etc/redis/redis.tmpl
COPY --chown=root:root ./docker/8.4/php.ini /etc/php84/conf.d/99-m3ue.ini
COPY --chown=root:root ./docker/8.4/php-scheduler.ini /etc/php84/scheduler.d/opcache.ini
COPY --chown=root:root ./docker/8.4/supervisord.conf /etc/supervisor/conf.d/supervisord.conf
COPY --chown=root:root ./docker/8.4/nginx/nginx.conf /etc/nginx/nginx.tmpl
COPY --chown=root:root ./docker/8.4/nginx/laravel.conf /etc/nginx/conf.d/laravel.tmpl
COPY --chown=root:root ./docker/8.4/nginx/xtream.conf /etc/nginx/conf.d/xtream.tmpl
COPY --chown=root:root ./docker/8.4/www.conf /etc/php84/php-fpm.d/www.tmpl

# Copy container startup script
COPY --chmod=755 start-container /usr/local/bin/start-container
COPY --chmod=755 docker/run-tests /usr/local/bin/run-tests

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

# The Rust worker (Horizon for the Rust queue, and Reverb), started by docker/8.4/rust-worker.sh
COPY --from=rust_worker_builder /usr/local/bin/m3ue-worker /usr/local/bin/m3ue-worker
# The UI's built assets, served from the worker's directory (docker/8.4/rust-worker.sh)
COPY --from=ui_builder /ui/public /opt/m3ue-worker/public

# Copy application code (changes more frequently)
COPY --chown=${WWWUSER}:${WWWGROUP} . /var/www/html

# Create git info file
RUN echo "GIT_BRANCH=${GIT_BRANCH}" > /var/www/html/.git-info && \
    echo "GIT_COMMIT=${GIT_COMMIT}" >> /var/www/html/.git-info && \
    echo "GIT_TAG=${GIT_TAG}" >> /var/www/html/.git-info && \
    echo "BUILD_DATE=$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> /var/www/html/.git-info && \
    chown ${WWWUSER}:${WWWGROUP} /var/www/html/.git-info

# Copy build artifacts from builder stages (overwrite source files)
# Vendor directory from composer builder
COPY --from=composer_builder --chown=${WWWUSER}:${WWWGROUP} /app/vendor /var/www/html/vendor

# Built frontend assets from node builder
COPY --from=node_builder --chown=${WWWUSER}:${WWWGROUP} /app/public/build /var/www/html/public/build

# Create artisan command alias
RUN echo -e '#!/bin/bash\nphp artisan app:"$@"' > /usr/bin/m3ue && \
    chmod +x /usr/bin/m3ue

# Set write permissions on storage and cache directories.
# chown is intentionally omitted here — all COPY statements above already use
# --chown=${WWWUSER}:${WWWGROUP}, so ownership is set at copy time without an
# extra layer walk. A redundant chown -R /var/www/html would re-traverse the
# entire vendor tree and is the primary cause of slow builds.
RUN chmod -R 775 /var/www/html/storage /var/www/html/bootstrap/cache 2>/dev/null || true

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
