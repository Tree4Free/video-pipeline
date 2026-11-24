# Deployment

- `docker/`   Dockerfiles (Multi-Arch `linux/amd64`, `linux/arm64`)
- `truenas/`  Compose-Datei für die TrueNAS-Scale Custom App (Design-Doc 11.1)
- `macos/`    launchd-Plist und Installationsanleitung für den nativen Encoder und den Erstbestand-Hash-Worker
- `nats/`     NATS-Server-Konfiguration (JetStream, Auth, TLS), Stream- und KV-Definitionen
- `dev/`      lokaler Dev-Stack für Entwicklung und Integrationstests (`docker compose -f deploy/dev/compose.yml up`)
