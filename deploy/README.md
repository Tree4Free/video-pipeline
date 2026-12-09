# Deployment

Einstieg für Installation, Erstbestand, Updates und Fehlerbehebung: [`docs/operations.md`](../docs/operations.md).

- `docker/`   Dockerfiles (Multi-Arch `linux/amd64`, `linux/arm64`)
- `truenas/`  Compose-Datei für die TrueNAS-Scale Custom App (Design-Doc 11.1), Anleitung: [`truenas/README.md`](truenas/README.md)
- `macos/`    Mac-App-Anleitung, Migration von launchd, Build-Skripte für SVT-AV1/xav; Anleitung: [`macos/README.md`](macos/README.md)
- `nats/`     NATS-Server-Konfiguration (JetStream, Auth, TLS), Stream- und KV-Definitionen
- `upgrade-v0.7/` Umstiegsanleitung auf v0.7 (optionales Encoding): Pipeline leerfahren, ausrollen, `vp-catalog rebuild`; Anleitung: [`upgrade-v0.7/README.md`](upgrade-v0.7/README.md)
- `dev/`      lokaler Dev-Stack für Entwicklung und Integrationstests (`docker compose -f deploy/dev/compose.yml up`; mit `--profile pipeline` zusätzlich alle Services, siehe `tests/e2e/README.md`)

## Container-Images

Ein Image pro Service, Multi-Arch (`linux/amd64`, `linux/arm64`), gebaut von
[`.github/workflows/images.yml`](../.github/workflows/images.yml). Bei Push auf `main` und bei Tags
`v*` werden sie nach `ghcr.io/tree4free/video-pipeline/<service>` gepusht (`latest`, `main`,
`sha-<commit>`, bei Tags `<version>` und `<major>.<minor>`); der Workflow läuft nicht bei Pull Requests (nur Push auf `main`, Tags `v*` und `workflow_dispatch`).

| Image | Dockerfile | `--target` | Inhalt |
|---|---|---|---|
| `analyzer` | `docker/rust.Dockerfile` (`CRATE=analyzer`) | `runtime-ffmpeg` | Alpine, FFmpeg/ffprobe |
| `encoder` | `docker/rust.Dockerfile` (`CRATE=encoder`) | `runtime-encoder` | wie analyzer, plus `SvtAv1EncApp` (SVT-AV1-Essential), auf amd64 Intel-Media-Treiber für QSV |
| `sorter` | `docker/rust.Dockerfile` (`CRATE=sorter`) | `runtime-ffmpeg` | wie analyzer: Alpine, FFmpeg/ffprobe für den verlustfreien Remux nach MP4 (Design-Doc 7.5) |
| `catalog` | `docker/rust.Dockerfile` (`CRATE=catalog`) | `runtime-catalog` | distroless/static, die Binärdatei plus gebaute Web-UI unter `/usr/share/vp/web` (`VP_CATALOG_WEB_DIR`) |
| `hash-service` | `docker/hash-service.Dockerfile` | `runtime` | Python 3.13, FFmpeg (VAAPI/QSV), `vpdq`, `pdqhash`, `faiss-cpu` |

Die Rust-Binärdateien sind statisch gegen musl gelinkt (der Build bricht sonst ab).
Lokal bauen und testen (Build-Kontext ist die Repo-Wurzel):

```bash
docker buildx build -f deploy/docker/rust.Dockerfile --build-arg CRATE=sorter \
  --target runtime-ffmpeg -t vp-sorter:test .
deploy/docker/test-image.sh sorter vp-sorter:test
```

Der Commit des Builds (Web-UI-Fußzeile, `GET /health`, Heartbeat-Feld `commit` aller Services,
Image-Label) kommt aus dem Build-Arg `VP_GIT_COMMIT` (im Image gibt es kein `.git`; Standard
`unknown`), bei **allen** Images einschließlich Hash-Service (Datei `hash_service/BUILD_COMMIT`).
Die Services-Seite der Web-UI markiert Instanzen, deren Commit vom Catalog abweicht. Lokal:

```bash
sha="$(git rev-parse HEAD)"
docker buildx build -f deploy/docker/rust.Dockerfile --build-arg CRATE=catalog \
  --build-arg VP_GIT_COMMIT="$sha" --target runtime-catalog -t vp-catalog:test .
deploy/docker/test-image.sh catalog vp-catalog:test "$sha"   # dritter Parameter optional
# Dev-Compose: VP_GIT_COMMIT="$sha" docker compose -f deploy/dev/compose.yml build catalog
```

```bash
docker buildx build -f deploy/docker/hash-service.Dockerfile --build-arg VP_GIT_COMMIT="$sha" \
  -t vp-hash-service:test .
docker run --rm vp-hash-service:test worker      # bzw. matcher
deploy/docker/test-image.sh hash-service vp-hash-service:test "$sha"
```

**Berechtigungen (Design-Doc 11.1):** Alle Images laufen mit fester UID/GID `568:568`
(TrueNAS-Benutzer `apps`). Abweichend per Build-Arg `VP_UID`/`VP_GID` oder zur Laufzeit per
`user:` in der Compose-Datei. Für Quick Sync zusätzlich die GID der `render`-Gruppe per
`group_add` geben.

**Versionen:** Basis-Images und SVT-AV1-Essential sind per Build-Arg festgelegt
(`RUST_IMAGE`, `ALPINE_IMAGE`, `STATIC_IMAGE`, `PYTHON_IMAGE`, `SVT_AV1_ESSENTIAL_VERSION`).

### Lizenzhinweis (Design-Doc 13)

Der Code des Projekts steht unter MIT. Die Images `analyzer`, `encoder` und `hash-service`
enthalten jedoch FFmpeg aus den Paketquellen von Alpine bzw. Debian. Diese Builds sind mit
GPL-Komponenten konfiguriert (u. a. **x265** und x264, `--enable-gpl`); FFmpeg steht damit als
Ganzes unter der **GPL v2 oder später**, x265 selbst unter GPL v2. Das Label
`org.opencontainers.image.licenses` dieser Images lautet deshalb `MIT AND GPL-2.0-or-later`.

- **Eigener Betrieb** (TrueNAS, Mac) ist unkritisch.
- **Weitergabe der Images** (z. B. öffentliches GHCR-Paket) ist eine Verbreitung von
  GPL-Software: Dann müssen die Lizenztexte beiliegen (Debian: `/usr/share/doc/*/copyright`;
  im Alpine-Image fehlen sie und wären nachzuinstallieren) und der Quellcode der enthaltenen
  GPL-Komponenten in der verwendeten Version angeboten werden (Quellpakete von Alpine/Debian).
  Vor einer Veröffentlichung prüfen; die Pakete sind derzeit privat.
- SVT-AV1-Essential steht unter BSD-3-Clause-Clear mit AOMedia-Patentlizenz, der
  Intel-Media-Treiber unter MIT/BSD, `vpdq`/`pdqhash` unter der BSD-Lizenz des
  ThreatExchange-Repos, `faiss-cpu` unter MIT.
- `sorter` und `catalog` enthalten keine GPL-Komponenten.
