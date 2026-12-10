# Deployment

Starting point for installation, initial backlog, updates and troubleshooting: [`docs/operations.md`](../docs/operations.md).

- `docker/`   Dockerfiles (multi-arch `linux/amd64`, `linux/arm64`)
- `truenas/`  Compose file for the TrueNAS Scale Custom App (design doc 11.1), guide: [`truenas/README.md`](truenas/README.md)
- `macos/`    Mac app guide, migration from launchd, build scripts for SVT-AV1/xav; guide: [`macos/README.md`](macos/README.md)
- `nats/`     NATS server configuration (JetStream, auth, TLS), stream and KV definitions
- `upgrade-v0.7/` Upgrade guide for v0.7 (optional encoding): drain the pipeline, roll out, `vp-catalog rebuild`; guide: [`upgrade-v0.7/README.md`](upgrade-v0.7/README.md)
- `dev/`      local dev stack for development and integration tests (`docker compose -f deploy/dev/compose.yml up`; with `--profile pipeline` additionally all services, see `tests/e2e/README.md`)

## Container images

One image per service, multi-arch (`linux/amd64`, `linux/arm64`), built by
[`.github/workflows/images.yml`](../.github/workflows/images.yml). On push to `main` and on tags
`v*` they are pushed to `ghcr.io/tree4free/video-pipeline/<service>` (`latest`, `main`,
`sha-<commit>`, for tags `<version>` and `<major>.<minor>`); the workflow does not run on pull requests (only push to `main`, tags `v*` and `workflow_dispatch`).

| Image | Dockerfile | `--target` | Contents |
|---|---|---|---|
| `analyzer` | `docker/rust.Dockerfile` (`CRATE=analyzer`) | `runtime-ffmpeg` | Alpine, FFmpeg/ffprobe |
| `encoder` | `docker/rust.Dockerfile` (`CRATE=encoder`) | `runtime-encoder` | like analyzer, plus `SvtAv1EncApp` (SVT-AV1-Essential), on amd64 Intel media driver for QSV |
| `sorter` | `docker/rust.Dockerfile` (`CRATE=sorter`) | `runtime-ffmpeg` | like analyzer: Alpine, FFmpeg/ffprobe for the lossless remux to MP4 (design doc 7.5) |
| `catalog` | `docker/rust.Dockerfile` (`CRATE=catalog`) | `runtime-catalog` | distroless/static, the binary plus the built web UI under `/usr/share/vp/web` (`VP_CATALOG_WEB_DIR`) |
| `hash-service` | `docker/hash-service.Dockerfile` | `runtime` | Python 3.13, FFmpeg (VAAPI/QSV), `vpdq`, `pdqhash`, `faiss-cpu` |

The Rust binaries are statically linked against musl (otherwise the build fails).
Build and test locally (the build context is the repo root):

```bash
docker buildx build -f deploy/docker/rust.Dockerfile --build-arg CRATE=sorter \
  --target runtime-ffmpeg -t vp-sorter:test .
deploy/docker/test-image.sh sorter vp-sorter:test
```

The build's commit (web UI footer, `GET /health`, heartbeat field `commit` of all services,
image label) comes from the build arg `VP_GIT_COMMIT` (there is no `.git` in the image; default
`unknown`), for **all** images including the hash service (file `hash_service/BUILD_COMMIT`).
The web UI's services page marks instances whose commit differs from the catalog's. Locally:

```bash
sha="$(git rev-parse HEAD)"
docker buildx build -f deploy/docker/rust.Dockerfile --build-arg CRATE=catalog \
  --build-arg VP_GIT_COMMIT="$sha" --target runtime-catalog -t vp-catalog:test .
deploy/docker/test-image.sh catalog vp-catalog:test "$sha"   # third parameter optional
# Dev compose: VP_GIT_COMMIT="$sha" docker compose -f deploy/dev/compose.yml build catalog
```

```bash
docker buildx build -f deploy/docker/hash-service.Dockerfile --build-arg VP_GIT_COMMIT="$sha" \
  -t vp-hash-service:test .
docker run --rm vp-hash-service:test worker      # or matcher
deploy/docker/test-image.sh hash-service vp-hash-service:test "$sha"
```

**Permissions (design doc 11.1):** All images run with the fixed UID/GID `568:568`
(TrueNAS user `apps`). Override via build arg `VP_UID`/`VP_GID` or at runtime via
`user:` in the compose file. For Quick Sync, additionally pass the GID of the `render` group via
`group_add`.

**Versions:** Base images and SVT-AV1-Essential are pinned via build args
(`RUST_IMAGE`, `ALPINE_IMAGE`, `STATIC_IMAGE`, `PYTHON_IMAGE`, `SVT_AV1_ESSENTIAL_VERSION`).

### Runner selection (#413, #416)

`images.yml` runs `lint`, `build` and `merge` on the self-hosted runner by default (amd64, labels
`self-hosted`, `Linux`, `X64`). There is no preliminary job and no token.

- **Manual start** (*Actions → Images → Run workflow*): input `runner` = `self-hosted` (default)
  or `github` (GitHub-hosted); applies to all three jobs.
- **Push to `main` / tags `v*`:** default `self-hosted`. The repository variable `IMAGES_RUNNER=github`
  switches to GitHub runners without a code change, as soon as cloud runs are possible again. Any other
  value (including a typo) results in self-hosted. On a manual start the input takes precedence.

| Name | Kind | Default | Meaning |
|---|---|---|---|
| `IMAGES_RUNNER` | variable, optional | `self-hosted` | `github` = GitHub-hosted for push/tags |
| `ARM64_RUNNER` | variable, optional | `ubuntu-24.04-arm` | runner for arm64, only with an active arm64 matrix; always GitHub-hosted (the self-hosted runner is amd64 only) |

**Limits:** If the self-hosted runner is offline, the jobs wait in the queue for up to 24 hours: cancel the
run and restart it with `runner=github` (or set `IMAGES_RUNNER=github`). One runner
processes the matrix sequentially.

**Requirements for the self-hosted runner:** registered as a **repository runner**, labels as above,
Docker with Buildx, plus `jq`, `git`, `curl`, `tar`. The runner is persistent: at the end the workflow
removes only the test image `vp-<service>:test`, never via `docker system prune`, `-a` or
`--volumes`, because the Docker daemon may be shared with the host. QEMU (only for arm64 emulation)
registers binfmt permanently in the host kernel.

**Security:** The workflow has no `pull_request` trigger; keep fork pull request workflows disabled for the
private repository. The input `runner` is evaluated only in `runs-on`, never
in `run:` blocks. No secret other than `GITHUB_TOKEN` is used.

### License notice (design doc 13)

The project's code is under MIT. However, the images `analyzer`, `encoder` and `hash-service`
contain FFmpeg from the Alpine or Debian package repositories. These builds are configured with
GPL components (including **x265** and x264, `--enable-gpl`); FFmpeg as a whole is therefore
under the **GPL v2 or later**, x265 itself under GPL v2. The label
`org.opencontainers.image.licenses` of these images is therefore `MIT AND GPL-2.0-or-later`.

- **Running them yourself** (TrueNAS, Mac) is uncritical.
- **Distributing the images** (e.g. a public GHCR package) is a distribution of
  GPL software: the license texts must then be included (Debian: `/usr/share/doc/*/copyright`;
  the Alpine image lacks them and they would have to be installed) and the source code of the included
  GPL components in the version used must be offered (source packages from Alpine/Debian).
  Check before publishing; the packages are currently private.
- SVT-AV1-Essential is under BSD-3-Clause-Clear with the AOMedia patent license, the
  Intel media driver under MIT/BSD, `vpdq`/`pdqhash` under the BSD license of the
  ThreatExchange repo, `faiss-cpu` under MIT.
- `sorter` and `catalog` contain no GPL components.
