# syntax=docker/dockerfile:1.7
#
# Image des Hash-Service (Design-Doc 5.3, 11.1): ein Image, zwei Rollen.
#
#   docker buildx build -f deploy/docker/hash-service.Dockerfile -t hash-service .
#   docker run --rm hash-service worker     # vPDQ-Hash-Worker (n-fach)
#   docker run --rm hash-service matcher    # FAISS-Matcher (genau einmal)
#
# FFmpeg aus Debian mit VAAPI/QSV; auf amd64 zusätzlich Intel-Media-Treiber und
# oneVPL-Runtime für Quick Sync (Hardware-Dekodierung auf dem NAS, Test mit `vainfo`).
# Läuft mit fester UID/GID (Standard 568 = TrueNAS-Benutzer `apps`).

ARG PYTHON_IMAGE=python:3.13-slim-trixie

# ---------------------------------------------------------------------------
# Build: virtuelle Umgebung mit vpdq/pdqhash (C++-Erweiterungen) und faiss-cpu
# ---------------------------------------------------------------------------
FROM ${PYTHON_IMAGE} AS builder
ENV PIP_DISABLE_PIP_VERSION_CHECK=1 \
    PIP_NO_CACHE_DIR=1
# vpdq kompiliert gegen libav* (FFmpeg-Bibliotheken desselben Debian-Release wie die Laufzeit).
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential pkg-config \
        libavcodec-dev libavdevice-dev libavfilter-dev libavformat-dev libavutil-dev \
        libswresample-dev libswscale-dev \
    && rm -rf /var/lib/apt/lists/*
RUN python -m venv /opt/venv
ENV PATH=/opt/venv/bin:$PATH
WORKDIR /src
COPY python/hash-service/ ./
# Installiert das lokale Paket; Versionen der Abhängigkeiten legt pyproject.toml fest.
# hadolint ignore=DL3013
RUN pip install --no-compile ".[hashing]"

# ---------------------------------------------------------------------------
# Laufzeit
# ---------------------------------------------------------------------------
FROM ${PYTHON_IMAGE} AS runtime
ARG TARGETARCH
ARG VP_UID=568
ARG VP_GID=568
LABEL org.opencontainers.image.title="vp-hash-service" \
      org.opencontainers.image.source="https://github.com/Tree4Free/video-pipeline" \
      org.opencontainers.image.licenses="MIT AND GPL-2.0-or-later"
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg vainfo \
    && if [ "${TARGETARCH}" = "amd64" ]; then \
         apt-get install -y --no-install-recommends intel-media-va-driver libmfx-gen1.2; \
       fi \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid "${VP_GID}" vp \
    && useradd --system --uid "${VP_UID}" --gid vp --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin vp
COPY --from=builder /opt/venv /opt/venv
ENV PATH=/opt/venv/bin:$PATH \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1
USER ${VP_UID}:${VP_GID}
ENTRYPOINT ["vp-hash-service"]
CMD ["worker"]
