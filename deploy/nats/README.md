# NATS JetStream

Broker der Pipeline: Events, Work-Queues und Konfiguration (Design-Doc 4.1, 4.3–4.5, 11.1).

| Datei | Inhalt |
|---|---|
| `nats.conf` | Server-Konfiguration: JetStream mit Speicherlimits, ein Benutzer pro Service mit minimalen Rechten |
| `nats-tls.conf` | wie `nats.conf`, zusätzlich TLS (bindet `nats.conf` ein) |
| `jetstream/*.json` | Referenzdefinitionen der Streams und des KV-Buckets (JetStream-API-Format) |
| `gen_permissions.py` | erzeugt die Consumer- und Broadcast-Rechte in `nats.conf` aus `schemas/catalog.json` (siehe unten) |
| `tests/` | Integrationstests gegen einen echten `nats-server`, dazu serverlose Prüfungen der Rechte-Datei |
| `../dev/compose.yml` | lokaler Dev-Stack (NATS + vorbereitetes `/data`) |

## Server

- Ports: `4222` (Clients), `8222` (Monitoring, u. a. `/healthz`). Beide nur im lokalen Netz erreichbar machen; Zugriff von außen nur über VPN (Design-Doc 11.1).
- JetStream: `store_dir` `/var/lib/nats` (auf TrueNAS im Dataset `apps/vp`), `max_memory_store` 64 MB, `max_file_store` 20 GB.
- Container-Limit 256 MB RAM (Design-Doc 11.1), dazu `GOMEMLIMIT=200MiB`.
- `max_payload` 4 MB, weil `vp.video.hashed` die Frame-Hashes eines Videos trägt. Größere Datenmengen werden paginiert (Hash-Export, #12).
- Konten: `VP` (alle Services, JetStream) und `SYS` (Systemkonto für `nats server …`-Befehle).

## Benutzer und Rechte

Ein Benutzer pro Service. Die Rechte folgen dem Event-Katalog (Design-Doc 4.3, maschinenlesbar in `schemas/catalog.json`): Veröffentlichen darf ein Service nur die Subjects, deren **Erzeuger** er ist; lesen nur die, deren **Verbraucher** er ist. Die Web-UI spricht nie direkt mit NATS – ihre Commands setzt der Catalog ab.

| Benutzer | veröffentlicht | liest (JetStream-Consumer bzw. Core-Abo) |
|---|---|---|
| `analyzer` | `vp.file.available`, `vp.video.{ingested,probed,rejected,unique,duplicate_detected}`, `vp.hash.requested`, `vp.encode.requested.*`; fragt `vp.catalog.video.get` | `vp.file.available`, `vp.match.completed`, `vp.duplicate.resolve` |
| `hash-worker` | `vp.video.hashed`, `vp.video.rejected` (`HASH_FAILED`) | Work-Queue `VP_HASH` (`vp.hash.requested`) |
| `matcher` | `vp.match.completed`; fragt `vp.catalog.hashes.export` | `vp.video.hashed`, `vp.sort.{completed,unorganized}`, `vp.duplicate.resolve`; beantwortet `vp.matcher.recheck` |
| `encoder` | `vp.encode.{started,progress,completed,failed,skipped}`, `vp.verify.{completed,failed}`; fragt `vp.catalog.video.get` | Work-Queue `VP_ENCODE` (`vp.encode.requested.<profil>`) |
| `sorter` | `vp.sort.{completed,unorganized,failed,suggested}`, `vp.video.rejected` (`SORT_NO_RULE`), `vp.artist.{added,renamed,merged,prerun_completed}`, `vp.trash.{added,restored,purged}`; fragt `vp.catalog.{video.get,artists.list}` | `vp.verify.*`, `vp.artist.{added,renamed,merged,removed,alias_added,alias_removed,prerun,import}`, `vp.sort.assign`, `vp.trash.{purge,restore}`, `vp.duplicate.resolve` |
| `catalog` | `vp.encode.requested.*`, `vp.artist.{added,renamed,merged,removed,alias_added,alias_removed,prerun,import}`, `vp.sort.assign`, `vp.trash.*`, `vp.duplicate.resolve`, `vp.job.{retry,cancel}`, `vp.config.changed`, `vp.service.{pause,resume}`; fragt `vp.matcher.recheck`; schreibt KV `vp-config` | gesamter Stream `VP_EVENTS`; Core: `vp.service.heartbeat`, `vp.encode.progress`; beantwortet `vp.catalog.>` |
| `admin` | alles im Konto `VP` (nats-CLI, Backups #48, Fehlersuche) | alles |
| `sys` | Systemkonto | – |

Zusätzlich für alle Services: `vp.service.heartbeat` und das eigene `vp.log.batch.<service>` (Log-Weiterleitung, #366; der Catalog liest `vp.log.batch.>`) veröffentlichen; `vp.service.pause`/`resume` per Core-Abo lesen (Analyzer, Encoder und Sorter außerdem `vp.job.retry`, der Encoder `vp.job.cancel`, der Sorter die Künstler-Events `vp.artist.{added,renamed,merged,removed,alias_added,alias_removed}`); KV `vp-config` lesen und beobachten; fehlende Pipeline-Streams anlegen (`INFO` → `CREATE`; nicht löschen oder leeren). `STREAM.UPDATE` (Limits ändern) dürfen nur `catalog` und `admin`.

Den Download-Service (Phase 2) als Benutzer `download` erst mit dem Service aktivieren (auskommentierter Block in `nats.conf`).

### Feste Consumer-Namen (#76)

Jeder Service darf JetStream-Consumer nur unter **festen Namen** anlegen, lesen und bestätigen: `$JS.API.CONSUMER.{CREATE,INFO,MSG.NEXT}` und `$JS.ACK` gelten in `nats.conf` je Namen `<service>-<subject-slug>` (z. B. `analyzer-match-completed`). Fremde Consumer sind weder les- noch bestätigbar, und `CREATE` (create-or-update) kann keinen fremden Filter umstellen. Der Catalog hat genau einen Consumer, `catalog-all` (Filter `vp.>`).

Die Namensliste ist lang und wird deshalb **generiert**: `python3 deploy/nats/gen_permissions.py` schreibt die Blöcke zwischen `# BEGIN generated …` und `# END generated …` in `nats.conf` aus `schemas/catalog.json` plus Namensregel; `--check` meldet Abweichungen. Der Drift-Test (`tests/test_gen_permissions.py`) schlägt an, wenn jemand den Katalog ändert, ohne das Skript auszuführen. Die Namensregel steht dreifach (`consumer_name` in Rust und Python, `gen_permissions.py`); alle drei prüfen dieselben Beispiele.

**Restrisiken:**
- `VP_ENCODE`: Der Consumer-Name enthält das Profil (`encoder-encode-requested-<profil>`), Profile sind Konfiguration und zur Deploy-Zeit unbekannt. Dort bleibt der Name `*`; Rechte auf `VP_ENCODE` hat nur der Encoder.
- KV-Watch (`KV_vp-config`): Den Namen der (ephemeren) Watch-Consumer erzeugt der KV-Client selbst; die Rechte sind auf den Bucket beschränkt. Ein Service könnte so die Watch-Consumer eines anderen lesen – das ist dieselbe, ohnehin für alle lesbare Konfiguration.
- Broadcasts per Core-Abo gehen verloren, wenn sie genau während eines Reconnects eintreffen (kein JetStream, keine Nachlieferung). Pause/Resume und Job-Commands wiederholt man dann; der Sorter lädt die Künstlerliste nach jedem Reconnect neu. Muss `vp.job.cancel` den Encoder zuverlässiger erreichen, wäre die Alternative ein Durable je Host über `VP_INSTANCE_ID` (Folge-Issue, falls im Betrieb nötig).

Die Tests leiten die erwartete Rechtematrix aus `schemas/catalog.json` ab (`tests/catalog.py`, ergänzt um die Request/Reply-Abfragen `vp.catalog.*` und `vp.matcher.recheck` aus dem Katalog-Schlüssel `queries`) und prüfen sie am laufenden Server. **Wer den Katalog ändert, passt `nats.conf` an** – sonst schlägt die CI fehl.

### Vorgaben für die Client-Bibliotheken (#9, #23)

Die Rechte setzen einige Konventionen voraus:

- **Consumer immer mit Namen und genau einem `filter_subject` anlegen** (`name` = `durable_name`). Der Client nutzt dann das API-Subject `$JS.API.CONSUMER.CREATE.<stream>.<name>.<filter>`; die Rechte erlauben nur die Filter, die der Service verbrauchen darf, und der Server prüft, dass der Filter im Body dazu passt. Das alte `$JS.API.CONSUMER.DURABLE.CREATE.…` und unbenannte Consumer sind (außer beim Catalog) gesperrt. Braucht ein Service mehrere Subjects, legt er mehrere Consumer an.
  - nats-py: `js.add_consumer(stream, name=…, durable_name=…, filter_subject=…)`, danach `js.pull_subscribe_bind(name, stream=…)`.
  - async-nats: `consumer::pull::Config { name: Some(…), durable_name: Some(…), filter_subject: …, .. }`.
- **Streams idempotent anlegen = `STREAM.INFO`, fehlt der Stream dann `CREATE`.** Ein zweites `CREATE` auf einen bestehenden Stream reserviert `max_bytes` erneut und scheitert an `max_file_store`. Abweichende Limits gleicht nur der Catalog per `STREAM.UPDATE` an; die übrigen Services loggen eine Warnung (`StreamSetup::CreateOnly`).
- Antworten (JetStream-Acks, Request/Reply) kommen auf `_INBOX.>` – den Standard-Inbox-Präfix nicht ändern.
- **Consumer-Namenskonvention** (`vp_common::nats::consumer_name`, verbindlich auch für Python, #23): `<service>-<subject ohne "vp.">`, wobei `.` und `_` zu `-`, `>` zu `all` und `*` zu `any` werden, z. B. `analyzer-match-completed`, `hash-worker-hash-requested`, `sorter-job-all`. Alle Instanzen eines Dienstes teilen sich diesen Consumer (Work-Queue-Verteilung). Es gibt keine weiteren Namen: `nats.conf` erlaubt nur diese.
- **Broadcasts** (Pause/Resume, Job-Commands, Künstler-Events – jede Instanz muss sie sehen) laufen **nicht** über Consumer je Instanz (deren Namen kennt `nats.conf` nicht, und ohne `CONSUMER.DELETE` würden sie sich ansammeln), sondern über ein Core-Abo auf das Subject (`vp_common::nats::subscribe_broadcast`, Python `runtime.broadcast`): höchstens einmal, ab dem Abonnieren, Duplikate filtert ein In-Memory-Store über die Event-ID, ein fehlgeschlagener Handler wird nur geloggt. Welche Services welche Broadcast-Subjects abonnieren dürfen, steht in `BROADCAST` in `gen_permissions.py`.
- Encoder: ein Consumer je Profil auf `VP_ENCODE` mit Filter `vp.encode.requested.<profil>`, Name `encoder-encode-requested-<profil>` (Unterstriche → Bindestriche); alle Encoder-Instanzen teilen ihn, JetStream verteilt die Jobs.
- **`StreamSetup`:** Worker rufen `ensure_streams(…, StreamSetup::CreateOnly)` (fehlende Streams anlegen, Abweichungen nur loggen), der Catalog `StreamSetup::CreateOrUpdate` (gleicht per `STREAM.UPDATE` an die Referenz an). Die Sollwerte stehen in `crates/common/src/nats/streams.rs`; der Test `stream_configs_match_reference_json` hält sie mit `jetstream/*.json` synchron.

## Streams und KV

Die Services legen fehlende Streams und ihre festen Consumer beim Start idempotent selbst an (`common`, #9; Python #23). Die Definitionen unter `jetstream/` sind die Referenz dafür; die Tests prüfen sie gegen den Event-Katalog. Den KV-Bucket legt nur der Catalog an (#15).

| Name | Subjects | Aufbewahrung | Limits |
|---|---|---|---|
| `VP_EVENTS` | alle persistenten Events und Commands: `vp.file.>`, `vp.video.>`, `vp.match.>`, `vp.encode.{started,completed,failed}`, `vp.verify.>`, `vp.sort.>`, `vp.artist.>`, `vp.library.>`, `vp.reject.>`, `vp.trash.>`, `vp.duplicate.>`, `vp.job.>`, `vp.config.>`, `vp.service.{pause,resume}` | `limits`, ältestes verwerfen, Löschen einzelner Nachrichten gesperrt | 10 GiB, 4 MB je Nachricht |
| `VP_HASH` | `vp.hash.requested` | `workqueue` (Nachricht weg nach Ack) | 1 GiB |
| `VP_ENCODE` | `vp.encode.requested.*` (ein Subject je Profil) | `workqueue` | 1 GiB |
| KV `vp-config` (Stream `KV_vp-config`) | `$KV.vp-config.<service>` | 64 Versionen je Schlüssel, `allow_direct` | 64 MiB |

- Alle Streams: Dateispeicher, 1 Replikat, Duplikatfenster 2 min. Die Services setzen `Nats-Msg-Id` = Event-ID (#9), so werden doppelt gesendete Events verworfen.
- **Nicht persistent** (Core-NATS, in keinem Stream): `vp.encode.progress`, `vp.service.heartbeat`, `vp.log.batch.<service>`, Request/Reply `vp.catalog.*` und `vp.matcher.recheck`.
- `vp.service.pause`/`resume` sind persistent (Katalog, landen im Event-Log); jede Instanz liest sie per Core-Abo (siehe Broadcasts).
- KV-Schlüssel: `analyzer`, `hash-service` (Worker und Matcher), `encoder`, `sorter`, `catalog` (#2). Konfiguration ist nicht geheim: Jeder Service darf den ganzen Bucket lesen, schreiben darf nur der Catalog.

## Zugangsdaten

Passwörter stehen nie in der Konfiguration, sondern kommen aus Umgebungsvariablen: `VP_NATS_SYS_PASSWORD`, `VP_NATS_ADMIN_PASSWORD`, `VP_NATS_ANALYZER_PASSWORD`, `VP_NATS_HASH_WORKER_PASSWORD`, `VP_NATS_MATCHER_PASSWORD`, `VP_NATS_ENCODER_PASSWORD`, `VP_NATS_SORTER_PASSWORD`, `VP_NATS_CATALOG_PASSWORD`. Fehlt eine, startet der Server nicht.

- Entwicklung: Beispielwerte in `deploy/dev/.env.example`.
- Produktion: zufällige Passwörter erzeugen (z. B. `openssl rand -base64 32`). Der Service bekommt das Passwort im Klartext; dem Server gibt man besser den **bcrypt-Hash**:

  ```bash
  htpasswd -bnBC 11 "" 'GEHEIM' | tr -d ':\n'     # oder: nats server passwd
  ```

  Den Hash in der Umgebungsvariable **in doppelte Anführungszeichen** setzen, sonst liest NATS die `$` im Hash als Variablenverweis:

  ```bash
  VP_NATS_ANALYZER_PASSWORD='"$2a$11$…"'
  ```

  In einer Compose-`.env`-Datei entsprechend `VP_NATS_ANALYZER_PASSWORD='"$2a$11$…"'` (einfache Anführungszeichen außen verhindern die Ersetzung durch Compose).

## TLS

TLS ist optional und wird durch Starten mit `nats-tls.conf` statt `nats.conf` aktiviert. Dann sind nur noch TLS-Verbindungen möglich (mindestens TLS 1.2).

1. **Zertifikat bereitstellen.** Am einfachsten eine eigene kleine CA, deren Zertifikat die Clients vertrauen:

   ```bash
   # CA (einmalig, ca-key.pem sicher aufbewahren)
   openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
     -days 3650 -subj "/CN=video-pipeline CA" -keyout ca-key.pem -out ca.pem
   # Serverzertifikat für den Namen/die IP, unter der die Clients den NAS erreichen
   openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
     -subj "/CN=nas.local" -keyout server-key.pem -out server.csr
   openssl x509 -req -in server.csr -CA ca.pem -CAkey ca-key.pem -CAcreateserial -days 825 \
     -extfile <(printf "subjectAltName=DNS:nas.local,IP:192.168.1.10") -out server.pem
   ```

2. **Server umstellen.** `server.pem` und `server-key.pem` in den Container einbinden und setzen:
   - `VP_NATS_TLS_CERT` = Pfad zum Zertifikat im Container (z. B. `/etc/nats-tls/server.pem`)
   - `VP_NATS_TLS_KEY` = Pfad zum Schlüssel (z. B. `/etc/nats-tls/server-key.pem`)
   - Server mit `-c /etc/nats/nats-tls.conf` starten.

   Im Dev-Stack: Dateien nach `deploy/dev/tls/` legen und `VP_NATS_CONFIG=nats-tls.conf docker compose -f deploy/dev/compose.yml up` (oder `VP_NATS_CONFIG` in `deploy/dev/.env` setzen). Auf TrueNAS (#16) analog im Compose-Eintrag von NATS.

3. **Clients umstellen.** URL `tls://<host>:4222` und `ca.pem` als vertrauenswürdige CA (Rust: `async_nats::ConnectOptions::add_root_certificates`, Python: `ssl.create_default_context(cafile=…)`). Auf dem Mac genügt es, `ca.pem` mit dem Encoder auszuliefern.

4. Prüfen: `nats --server tls://nas.local:4222 --tlsca ca.pem --user admin --password … server check connection`.

Ohne TLS bleibt der Verkehr unverschlüsselt; das ist nur im vertrauenswürdigen lokalen Netz vertretbar.

## Dev-Stack

```bash
docker compose -f deploy/dev/compose.yml up            # NATS mit JetStream
docker compose -f deploy/dev/compose.yml down -v       # alles inkl. Daten entfernen
```

- NATS lauscht auf `127.0.0.1:4222` (Monitoring `127.0.0.1:8222`), Zugangsdaten aus `deploy/dev/.env.example`, eigene Werte in `deploy/dev/.env`.
- `storage-init` legt unter `deploy/dev/data` (änderbar mit `VP_DATA_DIR`) die Ordner aus Design-Doc 3.2 an; dieses Verzeichnis wird später als `/data` in die Services eingebunden.
- Beispiel: `nats --user admin --password dev-admin stream ls`

## Tests

```bash
pip install -r deploy/nats/tests/requirements.txt
# eigener nats-server (Binary aus PATH oder NATS_SERVER_BIN)
pytest deploy/nats/tests
# gegen einen frischen Dev-Stack
VP_NATS_URL=nats://127.0.0.1:4222 pytest deploy/nats/tests
```

Geprüft werden u. a.: Gültigkeit beider Konfigurationen (`nats-server -t`), Pflicht-Variablen, Veröffentlichen/Abonnieren/Consumer-Anlegen je Benutzer gegen den Event-Katalog, Work-Queues und Deduplizierung, KV-Rechte, TLS-Pflicht und bcrypt-Passwörter. Die CI (Job `nats`) führt beide Varianten aus.
