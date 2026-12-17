# syntax=docker/dockerfile:1
# Images of the video pipeline v2:
#   target `server`: vp-server (web UI, pipeline, Hash Worker API, built-in hash worker)
#   target `worker`: vp-hash-worker for remote Linux machines
#
#   docker build -f deploy/docker/Dockerfile --target server \
#     --build-arg VP_GIT_COMMIT="$(git rev-parse HEAD)" -t vp-server .
#
# FAISS is compiled from source by the faiss crate (static), so the builder needs cmake, a C++
# compiler, BLAS and LAPACK; the runtime only needs the shared BLAS/LAPACK/OpenMP libraries.

ARG UBUNTU=24.04
ARG RUST_VERSION=1.100

# Toolchain from the official Rust image (Debian glibc 2.36 runs on Ubuntu's 2.39).
FROM rust:${RUST_VERSION}-slim AS rust

FROM ubuntu:${UBUNTU} AS builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates build-essential cmake pkg-config libopenblas-dev liblapack-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
RUN rustc --version
WORKDIR /src
COPY . .
# The image pins its own toolchain; rust-toolchain.toml would make rustup fetch "stable".
RUN rm -f rust-toolchain.toml
# No .git in the build context: the commit comes in as a build argument (crates/build-info).
ARG VP_GIT_COMMIT=unknown
ENV VP_GIT_COMMIT=${VP_GIT_COMMIT}
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p vp-server -p vp-hash-worker \
    && install -D -m 0755 target/release/vp-server /out/vp-server \
    && install -D -m 0755 target/release/vp-hash-worker /out/vp-hash-worker

FROM ubuntu:${UBUNTU} AS runtime-base
RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg ca-certificates tini curl \
    && rm -rf /var/lib/apt/lists/*
# TrueNAS SCALE runs apps as the `apps` user (568); other hosts can override with `user:`.
RUN groupadd --gid 568 apps \
    && useradd --uid 568 --gid 568 --no-create-home --shell /usr/sbin/nologin apps

FROM runtime-base AS server
RUN apt-get update \
    && apt-get install -y --no-install-recommends libopenblas0-pthread liblapack3 libgomp1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /out/vp-server /usr/local/bin/vp-server
ENV VP_STORAGE_ROOT=/data \
    VP_DATA_DIR=/config \
    VP_LISTEN=0.0.0.0:8080
RUN mkdir -p /data /config && chown apps:apps /data /config \
    && vp-server --version
USER apps
VOLUME ["/data", "/config"]
EXPOSE 8080
# Follows the port of VP_LISTEN, so a changed listen port keeps the container healthy.
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s \
    CMD ["sh", "-c", "curl -fsS -o /dev/null \"http://127.0.0.1:${VP_LISTEN##*:}/health\""]
ENTRYPOINT ["tini", "--", "vp-server"]
CMD ["serve"]

FROM runtime-base AS worker
COPY --from=builder /out/vp-hash-worker /usr/local/bin/vp-hash-worker
RUN mkdir -p /work && chown apps:apps /work && vp-hash-worker --version
ENV VP_WORK_DIR=/work
USER apps
ENTRYPOINT ["tini", "--", "vp-hash-worker"]
