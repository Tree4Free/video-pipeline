# syntax=docker/dockerfile:1.7
#
# Images der Rust-Services (Design-Doc 11, 11.1).
#
# Ein Dockerfile für alle vier Crates; Crate und Image-Variante werden beim Build gewählt:
#
#   docker buildx build -f deploy/docker/rust.Dockerfile \
#     --build-arg CRATE=sorter --target runtime-ffmpeg .
#
# Build-Arg `VP_GIT_COMMIT` (optional, Standard `unknown`): Commit des Builds. Im Image gibt es
# kein `.git`, deshalb muss er übergeben werden, z. B. `--build-arg VP_GIT_COMMIT=$(git rev-parse HEAD)`.
# Er landet in jedem Service (Heartbeat `commit`, Catalog zusätzlich `GET /health`), im Web-Bundle
# und im Label org.opencontainers.image.revision.
#
# Ziele (`--target`):
#   runtime-static   statisch gelinkte Binärdatei auf distroless/static (Basis von runtime-catalog)
#   runtime-catalog  wie runtime-static, zusätzlich die gebaute Web-UI unter /usr/share/vp/web (catalog)
#   runtime-ffmpeg   Alpine mit FFmpeg/ffprobe (analyzer, sorter)
#   runtime-encoder  zusätzlich SvtAv1EncApp (SVT-AV1-Essential) und auf amd64 der
#                    Intel-Media-Treiber für das optionale QSV-Profil (encoder)
#
# Alle Varianten laufen mit fester UID/GID (Standard 568 = TrueNAS-Benutzer `apps`).

ARG RUST_IMAGE=rust:1.100-alpine3.24
ARG ALPINE_IMAGE=alpine:3.24
ARG STATIC_IMAGE=gcr.io/distroless/static-debian13
ARG NODE_IMAGE=node:22-alpine

# ---------------------------------------------------------------------------
# Build of the service binary (musl, statically linked)
#
# Dependencies are compiled in their own layer with cargo-chef: the layer depends only on
# Cargo.toml/Cargo.lock (the recipe), not on CRATE or the sources. All four crates therefore
# share it (one dependency build per bake instead of four competing for the same target dir),
# and the CI layer cache (type=gha) can restore it, so a source change only recompiles
# the workspace crates.
# ---------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS chef
ARG CARGO_CHEF_VERSION=0.1.78
RUN cargo install cargo-chef --locked --version "${CARGO_CHEF_VERSION}" \
    && rm -rf /usr/local/cargo/registry
WORKDIR /src
# Build arg `FAST_RELEASE=1` (only deploy/dev/compose.yml): release build without LTO and with
# parallel codegen units. Much faster to compile, slightly larger and slower binaries; fine for
# the test stack, never used for release images. Applies to `cook` and `build` alike, so the
# dependency layer stays valid.
ARG FAST_RELEASE=""
ENV FAST_RELEASE=${FAST_RELEASE}

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY schemas/ schemas/
COPY tools/ tools/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS deps
COPY --from=planner /src/recipe.json recipe.json
# Dependencies of all service crates (not of tools/codegen). rust-toolchain.toml is excluded
# by .dockerignore: the toolchain of the base image is used, without rustup downloads.
RUN if [ -n "${FAST_RELEASE}" ]; then \
        export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16; \
    fi \
    && cargo chef cook --release --locked --recipe-path recipe.json \
        -p vp-analyzer -p vp-encoder -p vp-sorter -p vp-catalog

# All four binaries in one cargo invocation: the same package set as `cook` keeps the feature
# resolution identical (building a single package would re-resolve features and recompile
# shared dependencies), and the stage does not depend on CRATE, so a bake of all services
# builds it once.
FROM deps AS build
# Optional Cargo features; empty in release images. Only deploy/dev/compose.yml sets it
# (dev-only test hook of the encoder, Issue #181).
ARG CARGO_FEATURES=""
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY schemas/ schemas/
COPY tools/ tools/
# Declared late so a new commit does not invalidate the layers above; read by the build.rs of all service crates (vp-build-info).
ARG VP_GIT_COMMIT=unknown
ENV VP_GIT_COMMIT=${VP_GIT_COMMIT}
RUN if [ -n "${FAST_RELEASE}" ]; then \
        export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16; \
    fi \
    && cargo build --release --locked -p vp-analyzer -p vp-encoder -p vp-sorter -p vp-catalog \
        ${CARGO_FEATURES:+--features "${CARGO_FEATURES}"} \
    && for crate in analyzer encoder sorter catalog; do \
         install -D -m 0755 "target/release/vp-${crate}" "/out/vp-${crate}" \
         && readelf -l -d "/out/vp-${crate}" > /tmp/elf.txt \
         && if grep -q -e 'interpreter' -e 'NEEDED' /tmp/elf.txt; then \
              echo "vp-${crate} ist nicht statisch gelinkt" >&2; exit 1; \
            fi; \
       done

# Selects the binary of one service.
FROM ${ALPINE_IMAGE} AS builder
ARG CRATE
COPY --from=build /out/ /build/
RUN test -n "${CRATE}" || { echo "Build-Arg CRATE fehlt (analyzer|encoder|sorter|catalog)" >&2; exit 1; } \
    && install -D -m 0755 "/build/vp-${CRATE}" /out/vp-service

# ---------------------------------------------------------------------------
# Web-UI (SvelteKit, adapter-static): Ausgabe web/dist. Das Ergebnis ist plattformunabhängig,
# deshalb läuft der Build immer auf der Build-Plattform (kein QEMU für arm64).
# `web/src/lib/settings/schemas.ts` importiert die Config-Schemas aus ../../schemas.
# ---------------------------------------------------------------------------
FROM --platform=$BUILDPLATFORM ${NODE_IMAGE} AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,id=npm-cache,target=/root/.npm \
    npm ci --no-audit --no-fund
COPY schemas/ /src/schemas/
# Declared after `npm ci` so the dependency layer stays cached; read by web/vite.config.ts.
ARG VP_GIT_COMMIT=unknown
ENV VP_GIT_COMMIT=${VP_GIT_COMMIT}
COPY web/ ./
RUN npm run build

# ---------------------------------------------------------------------------
# SvtAv1EncApp aus SVT-AV1-Essential (Design-Doc 6.3), statisch gelinkt
# ---------------------------------------------------------------------------
FROM ${ALPINE_IMAGE} AS svtav1
ARG SVT_AV1_ESSENTIAL_REPO=https://github.com/nekotrix/SVT-AV1-Essential.git
ARG SVT_AV1_ESSENTIAL_VERSION=v4.3.1-Essential
ARG SVT_AV1_ESSENTIAL_COMMIT=9f7ebdc5ffbe3c135b223dd618d5155b43427703
# hadolint ignore=DL3018
RUN apk add --no-cache build-base cmake git nasm samurai
WORKDIR /build
RUN git clone --depth 1 --branch "${SVT_AV1_ESSENTIAL_VERSION}" "${SVT_AV1_ESSENTIAL_REPO}" svt \
    && actual="$(git -C svt rev-parse 'HEAD^{commit}')" \
    && if [ "$actual" != "${SVT_AV1_ESSENTIAL_COMMIT}" ]; then echo "error: ${SVT_AV1_ESSENTIAL_VERSION} resolves to $actual, expected pinned commit ${SVT_AV1_ESSENTIAL_COMMIT}" >&2; exit 1; fi
RUN cmake -S svt -B out -G Ninja \
        -DCMAKE_BUILD_TYPE=Release \
        -DBUILD_SHARED_LIBS=OFF \
        -DBUILD_TESTING=OFF \
        -DBUILD_TOOLS=OFF \
        -DREPRODUCIBLE_BUILDS=ON \
        -DCMAKE_EXE_LINKER_FLAGS="-static" \
    && cmake --build out --target SvtAv1EncApp \
    && install -D -m 0755 svt/Bin/Release/SvtAv1EncApp /out/SvtAv1EncApp \
    && /out/SvtAv1EncApp --version

# ---------------------------------------------------------------------------
# Laufzeit ohne FFmpeg: Basis des catalog
# ---------------------------------------------------------------------------
FROM ${STATIC_IMAGE} AS runtime-static
ARG CRATE
ARG VP_UID=568
ARG VP_GID=568
ARG VP_GIT_COMMIT=unknown
LABEL org.opencontainers.image.title="vp-${CRATE}" \
      org.opencontainers.image.revision="${VP_GIT_COMMIT}" \
      org.opencontainers.image.source="https://github.com/Tree4Free/video-pipeline" \
      org.opencontainers.image.licenses="MIT"
COPY --from=builder /out/vp-service /usr/local/bin/vp-service
USER ${VP_UID}:${VP_GID}
ENTRYPOINT ["/usr/local/bin/vp-service"]

# ---------------------------------------------------------------------------
# Laufzeit Catalog: wie runtime-static, zusätzlich die Web-UI (wird vom Catalog ausgeliefert)
# ---------------------------------------------------------------------------
FROM runtime-static AS runtime-catalog
COPY --from=web /src/web/dist /usr/share/vp/web
ENV VP_CATALOG_WEB_DIR=/usr/share/vp/web

# ---------------------------------------------------------------------------
# Laufzeit mit FFmpeg/ffprobe: analyzer, sorter
# ---------------------------------------------------------------------------
FROM ${ALPINE_IMAGE} AS runtime-ffmpeg
ARG CRATE
ARG VP_UID=568
ARG VP_GID=568
ARG VP_GIT_COMMIT=unknown
LABEL org.opencontainers.image.title="vp-${CRATE}" \
      org.opencontainers.image.revision="${VP_GIT_COMMIT}" \
      org.opencontainers.image.source="https://github.com/Tree4Free/video-pipeline" \
      org.opencontainers.image.licenses="MIT AND GPL-2.0-or-later"
# hadolint ignore=DL3018
RUN apk add --no-cache ca-certificates ffmpeg tzdata \
    && addgroup -S -g "${VP_GID}" vp \
    && adduser -S -D -H -u "${VP_UID}" -G vp -h /nonexistent -s /sbin/nologin vp
COPY --from=builder /out/vp-service /usr/local/bin/vp-service
USER ${VP_UID}:${VP_GID}
ENTRYPOINT ["/usr/local/bin/vp-service"]

# ---------------------------------------------------------------------------
# Laufzeit Encoder: FFmpeg + SvtAv1EncApp (+ Intel-Media-Treiber auf amd64)
# ---------------------------------------------------------------------------
FROM runtime-ffmpeg AS runtime-encoder
ARG TARGETARCH
USER root
# hadolint ignore=DL3018
RUN if [ "${TARGETARCH}" = "amd64" ]; then \
        apk add --no-cache intel-media-driver libva-utils; \
    fi
COPY --from=svtav1 /out/SvtAv1EncApp /usr/local/bin/SvtAv1EncApp
ARG VP_UID=568
ARG VP_GID=568
USER ${VP_UID}:${VP_GID}
