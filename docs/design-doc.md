# Design-Doc: Video-Ingest- und Verarbeitungspipeline

| | |
|---|---|
| **Status** | Entwurf v0.7 |
| **Autor** | _[Name]_ |
| **Stand** | 03.12.2026 |
| **Reviewer** | _[Namen]_ |

**Änderungen gegenüber v0.6:** Re-Encoding ist ein **optionaler Schritt am Ende**: Ein neues Video wird nach Hashing und Duplikatprüfung direkt einsortiert (verlustfrei nach MP4 umgepackt, wo möglich, sonst im Originalcontainer). Erst danach wird es kodiert – automatisch nach einstellbaren Regeln (Größe, Bitrate, Codec) oder manuell aus der UI; die kodierte Fassung ersetzt die Bibliotheksdatei an Ort und Stelle, die vorherige kommt in den Papierkorb. Betroffen: 1, 2, 3, 4.3, 5.6–5.8, 6.1, 6.6–6.8 (neu), 7.2–7.6 (7.5, 7.6 neu), 8.2, 9, 10, 13–15. Umsetzung: Tracking unter #53, Abschnitt „Umbau v0.7“.

**Änderungen gegenüber v0.5:** Mac-App (Menüleiste) als Ablösung der launchd-Dienste auf dem Mac Mini (Abschnitt 11.2); launchd-Dienste nur noch als veralteter Fallback (#284).

**Änderungen gegenüber v0.4:** Buchstabengruppen nach der Telefontastatur (`abc` … `pqrs`, `tuv`, `wxyz`) plus `0-9`; Ordner für nicht zuordenbare Videos heißt `_Unsortiert` und liegt neben den Gruppen; Rust bestätigt. Keine offenen Fragen mehr.

**Änderungen gegenüber v0.3:** Implementierungssprachen festgelegt: Hashing und Matching in Python, alle anderen Services in Rust (Abschnitt 3.4); der Analyzer ist dafür in einen Rust-Teil (Ingest, Probe, Entscheidung) und einen Python-Hash-Service aufgeteilt. Bibliothek mit Buchstabengruppen (`/abc/<Künstler>/<Titel>.mp4`), Künstlerliste startet leer. Import auch aus Unterordnern der Inbox. TrueNAS Scale als NAS-Plattform: Deployment als Custom App, Quick Sync im Container, ZFS-Datasets und RAM-Bedarf des ZFS-Caches.

**Änderungen gegenüber v0.2:** Konkrete Hardware (NAS mit Intel N95 und 8 GB RAM, Mac Mini M6 mit 32 GB RAM) eingearbeitet; Hash-Berechnung vom Matching getrennt, damit der Mac beim Erstbestand mithashen kann; Mengengerüst (10.000+ Videos, typisch 15 Minuten, HD) mit Index- und Durchsatzrechnung; xav als Werkzeug für parallelisiertes Encoding neu bewertet; Sortierregeln für die drei Namensschemata mit Künstlerliste und Ordner „Unorganisiert“; Originale nach erfolgreicher Verarbeitung in den Papierkorb, Löschen nur über die Web-UI; AV1 als Standard, da alle Abspielgeräte AV1 unterstützen.

**Änderungen gegenüber v0.1:** Modulare Service-Architektur mit einzelnen Containern und Verteilung auf mehrere Maschinen, eventgesteuerte Kommunikation mit lückenlosem Event-Log, Web-UI als Projektziel, skalierbarer Hash-Index für mehr als 10.000 Videos, Schwellwerte über die UI einstellbar, Duplikat-Workflow mit manuellem Ersetzen, Rejects mit Begründung in der DB, Evaluation von SVT-AV1-Essential und xav, Hardware-Optionen für Intel und Mac Mini, MP4 als Standard-Container, Dekodier-Prüfung nach dem Encoding fest eingeplant, Download-Service als spätere Erweiterung vorgesehen, Speicherzugriff des Mac Mini per SMB (Abschnitt 3.3).

---

## 1. Zusammenfassung

Wir bauen eine modulare, eventgesteuerte Pipeline, die Videos automatisch verarbeitet. Videos kommen per manueller Ablage in einen Eingangsordner oder später über einen eigenen Download-Service. Die Pipeline:

1. liest die technischen Metadaten aus und erkennt Duplikate über Wahrnehmungs-Hashes (vPDQ aus Metas ThreatExchange-/HMA-Suite),
2. sortiert neue Videos anhand des Dateinamens in eine Ordnerstruktur ein (verlustfrei nach MP4 umgepackt, wo das ohne Verlust geht),
3. kodiert **optional** danach einzelne Videos platzsparend nach AV1 oder H.265 – automatisch nach einstellbaren Regeln (z. B. nur große Dateien) oder manuell ausgewählt –, prüft das Ergebnis per Dekodier-Durchlauf und ersetzt damit die Datei in der Bibliothek.

Ein Video ist damit schon nach wenigen Minuten in der Bibliothek; das langwierige Encoding hält nichts mehr auf und lohnt sich vor allem bei großen Dateien.

Jeder Schritt ist ein eigener Service in einem eigenen Container. Die Services können auf verschiedenen Rechnern laufen, etwa der Encoder auf einem Mac Mini und alles andere auf einem Intel-NAS. Sie kommunizieren ausschließlich über Events. Eine Web-UI überwacht und konfiguriert alle Services und dient zur manuellen Entscheidung über Duplikate.

## 2. Ziele und Nicht-Ziele

### Ziele (Phase 1)
- Videos aus dem Eingangsordner ohne manuelles Zutun verarbeiten.
- Duplikate auch dann erkennen, wenn sie anders kodiert, skaliert oder leicht verändert sind; ausgelegt auf **10.000+ Videos**.
- Speicherbedarf per **optionalem** Re-Encoding nach AV1 oder H.265 senken, nachdem das Video schon einsortiert ist; Auswahl per Regeln (Größe, Bitrate, Codec) oder manuell in der UI; Codec, Encoder und Qualität konfigurierbar; **MP4 als Standard-Container** (unkodierte Videos werden verlustfrei umgepackt, wo möglich).
- Nach jedem Encoding ein vollständiger Dekodier-Durchlauf zur Fehlererkennung.
- Regelbasierte Einsortierung anhand des Dateinamens, unabhängig vom Encoding.
- Metadaten, Hashes, Duplikate und Rejects samt Begründung in SQLite.
- **Modulare Services**, jeder einzeln als Container lauffähig und auf mehrere Maschinen verteilbar.
- **Eventgesteuert:** Jede Zustandsänderung ist ein Event; der gesamte Verlauf pro Video ist lückenlos nachvollziehbar.
- **Web-UI:** Einstellungen ändern (auch die Schwellwerte der Duplikaterkennung), laufende Prozesse überwachen, Duplikate prüfen und auflösen.
- Duplikate werden nie automatisch gelöscht.

### Phase 2 (vorgesehen, nicht Teil des ersten Schritts)
- Download-Service, der sich über dieselben Events einklinkt.
- Optionales Encoder-Backend mit Zielqualität (xav), siehe 6.3.

### Nicht-Ziele
- Mediathek bzw. Abspiel-Frontend.
- Abgleich mit externen Hash-Listen (ThreatExchange-Feeds).
- Hochverfügbarkeit, also mehrere Instanzen von Broker oder Katalog.

## 3. Architekturüberblick

```
                         ┌──────────────────────────────┐
                         │            Web-UI            │
                         └──────────────┬───────────────┘
                                        │ REST + WebSocket
                         ┌──────────────▼───────────────┐
                         │      Catalog-Service         │  einziger Schreiber
                         │  (SQLite, Event-Log, API)    │  von catalog.db
                         └──────────────┬───────────────┘
                                        │
  ═══════════════════════════════ NATS JetStream (Events, Commands, Config-KV) ═══════════════════════════════
        │                     │                       │                         │                      │
 ┌──────▼─────────┐  ┌────────▼─────────┐  ┌──────────▼──────────┐  ┌───────────▼───────┐  ┌───────────▼───────┐
 │ Download       │  │ Analyzer  [Rust] │  │ Hash-Service [Py]   │  │ Encoder   [Rust]  │  │ Sorter    [Rust]  │
 │ (Phase 2)      │  │ Ingest · Probe · │  │ Hash-Worker (n×) ·  │  │ AV1 / H.265,      │  │ Regeln →          │
 │                │  │ Entscheidung     │  │ Matcher (1×, FAISS) │  │ Decode-Check      │  │ Bibliothek        │
 └────────────────┘  └──────────────────┘  └─────────────────────┘  └───────────────────┘  └───────────────────┘

           NAS (TrueNAS Scale, Intel N95, 4 Kerne, 8 GB):
               Broker, Catalog, Web-UI, Analyzer, Hash-Worker, Matcher, Sorter
               (+ optional Encoder mit QSV für das H.265-Schnellprofil)
           Mac Mini (M6, 12 Kerne, 32 GB):  Encoder (nativ), beim Erstbestand zusätzlich Hash-Worker
           Gemeinsamer Speicher: alle Videos auf dem NAS; Mac Mini greift per SMB zu
```

### 3.1 Services und Verantwortlichkeiten

| Service | Sprache | Aufgabe | Zustand | Läuft auf |
|---|---|---|---|---|
| **Analyzer** | Rust | Inbox (inkl. Unterordner) überwachen, Dateien übernehmen, `ffprobe`, SHA-256, Rejects; nach dem Matching Duplikat-Entscheidung und Verschieben der Datei; nach der Ablage Encode-Entscheidung (Regeln aus 6.8, manuelle Aufträge) | keiner | NAS (genau eine Instanz) |
| **Hash-Service: Hash-Worker** | Python | vPDQ-Hashes berechnen; zustandslos und beliebig oft startbar | keiner | NAS; beim Erstbestand zusätzlich Mac |
| **Hash-Service: Matcher** | Python | FAISS-Index halten, neue Hashes abfragen und aufnehmen, Match-Werte berechnen (gleiches Image wie der Worker, andere Rolle) | Index im Speicher plus Snapshot | NAS (genau eine Instanz) |
| **Encoder** | Rust | Optionales Encoding von Bibliotheksvideos nach Profil (ruft FFmpeg, SvtAv1EncApp oder xav als Prozess auf), Dekodier-Prüfung, Ergebnis-Probe | zustandslos (Arbeitsverzeichnis lokal) | Mac Mini (nativ); optional NAS |
| **Sorter** | Rust | Künstler und Titel aus dem Dateinamen ableiten, verlustfrei nach MP4 umpacken (7.5), ablegen, Kollisionen, kodierte Fassung einsetzen (7.6), Papierkorb | keiner | NAS |
| **Catalog** | Rust | Einziger Schreiber der SQLite-DB; baut aus Events den aktuellen Stand; speichert alle Events; REST-/WebSocket-API für die UI | `catalog.db` | NAS |
| **Web-UI** | TypeScript (SPA) | Überwachung, Konfiguration, Duplikat-Workflow; wird vom Catalog ausgeliefert | keiner | NAS |
| **NATS JetStream** | (fertiges Programm) | Event-Broker, Work-Queues, Config-Store | Streams auf Platte | NAS |
| **Download** (Phase 2) | frei wählbar | Videos herunterladen und als „verfügbar“ melden | eigener | beliebig |

**Warum ein eigener Catalog-Service?** SQLite darf nicht über eine Netzwerkfreigabe von mehreren Rechnern beschrieben werden, weil das Sperren über NFS/SMB unzuverlässig ist. Darum gibt es genau einen Prozess, der `catalog.db` auf der lokalen Platte des NAS schreibt. Alle anderen Services melden Ergebnisse als Events. Wer weniger Container möchte, kann Catalog und Analyzer zusammenlegen, verliert dann aber die saubere Trennung zwischen Fachlogik und Datenhaltung.

### 3.2 Gemeinsamer Speicher

Alle Videodateien liegen auf dem NAS. Die Container binden dieselbe Freigabe unter demselben Pfad ein (`/data`), sodass Pfade in Events überall gültig sind.

```
/data
├── inbox/            manuelle Ablage (auch in Unterordnern), später Ziel des Download-Service
├── work/<video-id>/  vom Analyzer übernommene Originale, bis der Sorter sie ablegt
├── staging/<id>/     Remux vor der Ablage (7.5) und fertige Encodes, die der Sorter einsetzt (7.6)
├── library/          finale Ordnerstruktur (siehe 7.1)
│   ├── abc/<Künstler>/<Titel>.mp4    (.mkv/.avi/…, wenn kein verlustfreier Remux möglich ist, 7.5)
│   ├── def/ … jkl/ … mno/ pqrs/ tuv/ wxyz/
│   ├── 0-9/<Künstler>/<Titel>.mp4
│   └── _Unsortiert/<Originalname>.mp4
├── duplicates/<id>/  erkannte Duplikate, warten auf Entscheidung in der UI
├── rejected/<id>/    abgewiesene Dateien
└── trash/<id>/       Originale nach Remux bzw. Re-Encoding und ersetzte Bestandsdateien;
                      endgültiges Löschen nur über die Web-UI
```

- `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected` und `trash` liegen auf **demselben Dateisystem**. Verschiebungen zwischen ihnen sind dadurch atomare `rename`-Operationen. Auf TrueNAS heißt das: **ein einziges ZFS-Dataset** für alle diese Ordner. Liegen sie in verschiedenen Datasets, wird aus jedem „Verschieben“ ein Kopieren und Löschen, was langsam und nicht atomar ist (siehe 11.1).
- Der Encoder auf dem Mac liest die Bibliotheksdatei über SMB, kodiert auf die **lokale SSD** und kopiert das Ergebnis erst am Ende nach `staging/<id>/` (zuerst als `.part`, danach umbenennen). So bremst das Netzwerk das Encoding nicht, und abgebrochene Kopien bleiben unsichtbar. Die Bibliotheksdatei selbst ändert nur der Sorter (7.6).

### 3.3 Zugriff des Mac Mini per SMB

Alle Videos liegen auf dem NAS; der Mac greift über eine SMB-Freigabe darauf zu. Daraus folgt:

- **Pfade in Events sind logisch, nicht physisch.** Events enthalten Pfade relativ zur Wurzel (`work/4711/original.mkv`). Jeder Service hat eine Einstellung `storage_root`: auf dem NAS `/data`, auf dem Mac z. B. `/Volumes/videos` (nativ) bzw. der Einhängepunkt im Container. So bleibt ein Event auf beiden Rechnern gültig.
- **Mount stabil halten:** Die Freigabe hängt der Nutzer selbst ein (empfohlen `autofs`, siehe `deploy/macos/README.md`), damit sie auch nach dem Ruhezustand verfügbar ist; die Mac-App prüft nur die Erreichbarkeit (#282) und zeigt den Zustand. Die App braucht eine angemeldete Sitzung. Der Encoder prüft vor jedem Job, ob die Freigabe erreichbar ist; wenn nicht, nimmt er keine Jobs an und meldet das per Heartbeat an die UI.
- **Der Encoder schreibt nur über `rename` innerhalb der Freigabe** (`staging/<id>/out.mp4.part` → `out.mp4`). Das ist auch über SMB atomar.
- **Keine Dateisystem-Events über SMB:** Der Mac überwacht keine Ordner; er bekommt seine Arbeit nur über die Work-Queue. Der Inbox-Watcher läuft auf dem NAS (siehe 5.1).
- **Unicode:** macOS kann Dateinamen über SMB in zerlegter Form (NFD) liefern. Der Encoder schreibt nur Namen, die er selbst erzeugt (`out.mp4`); Originalnamen kommen aus dem Event und werden im Sorter auf dem NAS nach NFC normalisiert.
- **Leistung:** Gelesen wird das Original einmal sequenziell, und geschrieben wird nur das fertige Ergebnis. Gigabit-Ethernet reicht für AV1-Software-Encoding, weil das Encoding weit langsamer ist als die Leitung. Bei SMB ist das Signieren von Paketen (SMB-Signing) auf macOS oft aktiv und bremst merklich; deaktivierbar über `/etc/nsmb.conf` (`signing_required=no`), falls das NAS es zulässt.
- **Encoder im Container auf dem Mac:** Docker Desktop reicht `/Volumes/…` über die VM-Dateifreigabe durch, was zusätzlich bremst. Besser ist es, die SMB-Freigabe direkt als Docker-Volume mit CIFS-Treiber einzubinden. Auch das spricht für den nativen Betrieb des Encoders auf dem Mac.

### 3.4 Implementierung: Sprachen und Bibliotheken

**Grundsatz:** Python nur dort, wo die Hash-Bibliotheken es verlangen (vPDQ, PDQ, FAISS). Alles andere in **Rust**.

**Warum Rust und nicht Kotlin/Java?**

| Kriterium | Rust | Kotlin/Java (JVM) |
|---|---|---|
| RAM pro Service | typischerweise 10–50 MB | typischerweise 150–400 MB pro JVM |
| Bei 4–5 Services auf einem NAS mit 8 GB | unkritisch | spürbar; konkurriert mit dem ZFS-Cache und dem Index |
| Encoder nativ auf dem Mac | eine einzelne Binärdatei für `aarch64-apple-darwin`, als Kindprozess der Mac-App gebündelt | braucht eine installierte JVM |
| Container-Images | sehr klein (statisch gelinkt, distroless) | größer |
| NATS-Client | `async-nats` (offiziell, mit JetStream und Key-Value) | `jnats` (offiziell, ausgereift) |
| Entwicklungstempo | langsamer am Anfang | schneller, wenn Kotlin vertraut ist |

Den Ausschlag geben die 8 GB RAM des NAS und der native Encoder auf dem Mac. Fällt die Wahl trotzdem auf Kotlin, ändert sich an der Architektur nichts: Die Services sprechen nur über Events miteinander. Ein späterer Wechsel einzelner Services ist ebenfalls möglich.

**Bausteine (Rust):**
- `tokio` (asynchrone Laufzeit), `async-nats` (Events, Work-Queues, Key-Value)
- `notify` (Dateisystem-Events, rekursiv) für die Inbox
- `rusqlite` oder `sqlx` (SQLite) im Catalog
- `axum` (REST und WebSocket) im Catalog; liefert auch die gebaute Web-UI aus
- `serde`/`serde_json`, `ulid`, `tracing` (strukturierte Logs)
- FFmpeg, `ffprobe`, `SvtAv1EncApp` und xav werden als **externe Prozesse** aufgerufen, nicht als Bibliotheken eingebunden. Das hält den Build einfach und erlaubt, die Werkzeuge unabhängig zu aktualisieren.

**Bausteine (Python, Hash-Service):** `vpdq`, `pdqhash`, `faiss-cpu`, `numpy`, `nats-py`, `pydantic`.

**Gemeinsame Event-Definitionen:** Alle Event- und Command-Schemas liegen als **JSON Schema** zentral im Repository. Daraus werden die Rust-Typen (z. B. mit `typify`) und die Python-Modelle (`datamodel-code-generator` für pydantic) erzeugt. Ein CI-Schritt prüft, dass beide Seiten zum Schema passen.

**Repository-Aufbau (Monorepo):**

```
/schemas            JSON-Schemas für Events, Commands, Konfiguration
/crates/common      Rust: Event-Umschlag, NATS-Anbindung, Config-Watch, Heartbeat, Pfad-Mapping
/crates/analyzer
/crates/encoder
/crates/sorter
/crates/catalog
/python/hash-service
/web                Web-UI (TypeScript)
/deploy             Compose-Datei für TrueNAS, macOS-Build-Skripte
/macos-app          Menüleisten-App (Swift)
```

## 4. Eventgesteuertes Design

### 4.1 Broker: NATS JetStream

| Option | Bewertung |
|---|---|
| **NATS JetStream** (empfohlen) | Ein einzelnes kleines Programm, läuft auf x86 und ARM. Bietet persistente Streams mit Wiederabspielen, Work-Queues zum Verteilen auf mehrere Encoder und einen Key-Value-Store für die Konfiguration samt Änderungsverlauf. |
| Redis Streams | Ebenfalls schlank, aber Persistenz und Consumer-Gruppen sind weniger komfortabel; kein eingebauter Config-Store mit Watch. |
| RabbitMQ | Ausgereift, aber schwerer im Betrieb; Wiederabspielen nur mit Streams-Plugin. |
| MQTT | Kein Wiederabspielen der Historie; ungeeignet als Event-Log. |

**Rechte und Consumer (#76):** Jeder Service darf JetStream-Consumer nur unter festen Namen `<service>-<subject>` anlegen, lesen und bestätigen (Rechte in `deploy/nats/nats.conf`, aus dem Event-Katalog generiert); `STREAM.UPDATE` darf nur der Catalog. Nachrichten, die **jede Instanz** sehen muss (`vp.service.pause/resume` – nur bei den verarbeitenden Diensten, nicht beim Catalog (#254) –, `vp.job.retry/cancel`, Künstler-Events beim Sorter; `vp.job.retry` auch beim Sorter), lesen die Services per Core-NATS-Abo statt über Consumer je Instanz: höchstens einmal, ohne Nachlieferung nach einem Reconnect (der Sorter lädt die Künstlerliste dann neu). Details: `deploy/nats/README.md`.

### 4.2 Event-Format

Ein einheitlicher Umschlag nach dem Vorbild von CloudEvents:

```json
{
  "id": "01JD7X…",               // ULID, eindeutig, zeitlich sortierbar
  "type": "video.hashed",
  "version": 1,                  // Schema-Version des Payloads
  "source": "analyzer@nas-01",
  "time": "2026-11-23T19:44:12.381Z",
  "subject": "video/4711",       // betroffenes Objekt
  "correlation_id": "01JD7W…",   // gleich für alle Events eines Videos
  "causation_id": "01JD7X…",     // Event, das dieses ausgelöst hat
  "data": { … }
}
```

`correlation_id` und `causation_id` erlauben, in der UI für jedes Video eine Zeitleiste und eine Ursache-Wirkungs-Kette anzuzeigen.

### 4.3 Event-Katalog

**Events** (Fakten, Vergangenheitsform) und **Commands** (Aufträge, meist aus der UI) werden getrennt.

| Subject | Art | Erzeuger | Verbraucher |
|---|---|---|---|
| `vp.file.available` | Event | Analyzer (Inbox-Watcher), Download | Analyzer |
| `vp.video.ingested` | Event | Analyzer | Catalog |
| `vp.video.probed` | Event | Analyzer | Catalog |
| `vp.video.rejected` | Event | Analyzer, Hash-Worker (`HASH_FAILED`), Sorter (`SORT_NO_RULE`); Encoder-Events `ENCODE_FAILED`/`VERIFY_FAILED` aus v0.6 verarbeitet der Catalog im Event-Log weiterhin (Rebuild) | Catalog |
| `vp.hash.requested` | Command (Work-Queue) | Analyzer | Hash-Worker |
| `vp.video.hashed` | Event | Hash-Worker | Matcher, Catalog |
| `vp.match.completed` | Event | Matcher | Analyzer, Catalog |
| `vp.video.unique` | Event | Analyzer | Catalog |
| `vp.video.duplicate_detected` | Event | Analyzer | Catalog, UI |
| `vp.sort.requested` | Command (v0.7) | Analyzer | Sorter, Catalog (`SORT_QUEUED`) |
| `vp.sort.completed` / `.unorganized` / `.failed` | Event | Sorter | Catalog; Analyzer (Encode-Entscheidung, 6.8); Matcher (ersetzte Videos aus dem Index entfernen) |
| `vp.library.moved` | Event | Sorter | Catalog (`videos.stored_path` und `sort_info` nachziehen) |
| `vp.library.rename` | Command | UI → Catalog | Sorter |
| `vp.encode.select` | Command (v0.7) | UI → Catalog | Analyzer (manuell kodieren, ausschließen, wieder zulassen; 6.8) |
| `vp.encode.scheduled` | Event (v0.7) | Analyzer | Catalog (`encode_status` `QUEUED`), UI |
| `vp.encode.requested.<profil>` | Command (Work-Queue) | Analyzer | Encoder |
| `vp.encode.started` / `.progress` / `.completed` / `.failed` | Event | Encoder | Catalog, UI; `.failed` zusätzlich Analyzer (Wiederholungen zählen) |
| `vp.encode.skipped` | Event (v0.7) | Encoder | Catalog, UI |
| `vp.verify.completed` / `.failed` | Event | Encoder | Catalog, Sorter |
| `vp.library.reencoded` | Event (v0.7) | Sorter | Catalog, UI |
| `vp.sort.suggested` | Event | Sorter | Catalog, UI |
| `vp.artist.added` / `.renamed` / `.merged` | Event | Sorter, Catalog | Sorter, Catalog |
| `vp.artist.removed` / `.alias_added` / `.alias_removed` | Event | Catalog | Catalog, Sorter |
| `vp.sort.assign` | Command | UI | Sorter |
| `vp.artist.prerun` / `vp.artist.import` | Command | UI | Sorter |
| `vp.artist.prerun_completed` | Event | Sorter | Catalog, UI |
| `vp.trash.added` / `.restored` / `.purged` | Event | Sorter, Catalog | Catalog, UI; `.added` zusätzlich Matcher (entfernt Hashes verworfener Duplikate, #136) |
| `vp.trash.purge` / `vp.trash.restore` | Command | UI | Sorter |
| `vp.reject.trash` | Command | UI → Catalog | Sorter |
| `vp.duplicate.resolve` | Command | UI → Catalog | Catalog, Analyzer, Sorter, Matcher (Ausnahmeliste) |
| `vp.job.retry` / `vp.job.cancel` | Command | UI; `vp.job.cancel` zusätzlich Analyzer (bei `exclude`, 6.8) | betroffener Service |
| `vp.service.pause` / `vp.service.resume` | Command | UI | betroffener Service |
| `vp.config.changed` | Event | Catalog | alle |
| `vp.service.heartbeat` | Event (nicht persistent) | alle | Catalog, UI |
| `vp.log.batch.<service>` | Event (nicht persistent) | alle Rust- und Python-Services | Catalog |

- **`vp.job.retry` mit `orphaned: true` (#269):** Das optionale Flag (Standard `false`, nur bei `stage: encode`) bedeutet, dass der Absender (Catalog-API oder Watchdog) geprüft hat, dass kein Encoder an dem Job arbeitet. Der Analyzer darf das Video dann auch mit `encode_status` `ENCODING` neu einreihen; der Catalog setzt es dabei auf `QUEUED` (bis v0.6: Status `ENCODE_QUEUED`). Ohne das Flag bleibt es beim bisherigen Verhalten (Encoder bricht lokalen Job ab, NATS stellt erneut zu). Der Watchdog des Catalog sendet dieses Command selbst mit `requested_by: watchdog`; der Catalog ist damit weiterhin kein Producer von `video.rejected`. Das Schema steht seit #268.
- Der Heartbeat enthält optional `commit` (Build-Commit, 12 Zeichen, ggf. `-dirty`, sonst `unknown`; #367). Rust-Services setzen ihn beim Bauen (`vp-build-info`, Env `VP_GIT_COMMIT`), der Hash-Service liest `hash_service/BUILD_COMMIT`; ältere Sender lassen das Feld weg.
- `*.progress` und `heartbeat` laufen über einfaches NATS ohne Persistenz, damit das Event-Log nicht überläuft. Die Work-Queues liegen in eigenen Streams (`VP_HASH` für `vp.hash.requested`, `VP_ENCODE` für `vp.encode.requested.>`), alle anderen Subjects im JetStream-Stream `VP_EVENTS`. Der Catalog liest `VP_HASH`/`VP_ENCODE` nicht (ein weiterer Consumer würde Jobs verbrauchen); Aufträge kennt er nur über die Folge-Events. Ab v0.7 meldet der Analyzer jede Encode-Entscheidung zusätzlich als `vp.encode.scheduled` in `VP_EVENTS`; daraus setzt der Catalog `encode_status` `QUEUED` (10). `vp.sort.requested` liegt in `VP_EVENTS`, damit der Catalog `SORT_QUEUED` sieht; der Sorter liest es über einen dauerhaften Consumer. Bis v0.6 leitete der Catalog `ENCODE_QUEUED` aus `vp.video.unique`, `vp.duplicate.resolve` (`replace`/`not_duplicate`) und `vp.job.retry` (`stage: encode`) ab; für den Rebuild alter Event-Folgen gilt das nur noch für `vp.job.retry`. `vp.video.unique` und `vp.duplicate.resolve` ändern den Status nicht mehr (von v0.7 nicht zu unterscheiden): Ein Video bleibt beim Rebuild einer alten Folge in `HASHED`/`DUPLICATE`, bis `vp.encode.started` es nach `ENCODING` bringt; Endstatus und `encode_status` sind danach unverändert korrekt.
- **Log-Weiterleitung (#366):** Jeder Service sendet seine Anwendungs-Logs gebündelt als `vp.log.batch.<service>` (Core-NATS, nicht persistent, Payload-Schema `log.batch`; der Catalog liest `vp.log.batch.>`, jeder Service darf nur sein eigenes Subject senden). Ein Batch enthält 1 bis 500 Einträge (`ts`, `level`, `target`, `message`, `fields`, optional `video_id`, wenn ein Feld `video_id` eine gültige ULID ist), höchstens etwa 256 KiB, und `dropped` (seit dem letzten gesendeten Batch verworfene Einträge). In `vp_common::telemetry` legt ein `tracing`-Layer die Einträge in einen Ringpuffer (10 000 Einträge; ist er voll, fällt der älteste weg und wird gezählt); ein Task sendet höchstens einmal pro Sekunde, sobald NATS verbunden ist, mit eigenem Publisher ohne Status-Pipe. Ein Sendefehler verwirft den Batch (kein Retry-Stau), erhöht `dropped` und erzeugt je Ausfall genau eine Warnung. Logging blockiert nie. Weitergeleitet wird ab `VP_LOG_FORWARD_LEVEL` (`off|error|warn|info|debug|trace`, Standard `info`), unabhängig von `RUST_LOG` für stdout; Einträge von `async_nats*` und `vp_common::telemetry*` werden nie weitergeleitet. **Maskierung:** Felder, deren Name `password`, `passwd`, `secret`, `token`, `api_key`, `apikey`, `authorization`, `credential` oder `cookie` enthält, erhalten den Wert `[redacted]`; in Nachricht und Feldwerten werden `scheme://user:pass@` zu `scheme://user:***@` und `Bearer <x>` zu `Bearer ***`. Die Regeln stehen in `crates/common/src/telemetry/redact.rs`, der gemeinsame Testvektor in `crates/common/tests/data/redact_cases.json` (Rust und Python prüfen ihn beide). Die Python-Services (Hash-Worker, Matcher) leiten über einen `logging.Handler` in `hash_service.runtime.logs` nach denselben Regeln weiter (Puffer, Batches, `VP_LOG_FORWARD_LEVEL`; ausgenommen sind die Logger `nats*` und `hash_service.runtime.logs`). Der Catalog speichert die Batches (siehe 8.2 `logs`, 8.3), die REST-Abfrage `GET /logs` steht in 9; Der WebSocket-Kanal `logs` stellt neu gespeicherte Einträge live zu (Filter wie `GET /logs` ohne Zeitraum, kein Nachholen; bei Rückstand `logs_dropped` mit der Zahl der übersprungenen Einträge statt Verbindungsabbruch), die UI zeigt sie im Bereich „Logs“ (Abschnitt 9).
- **Schemas:** Je Subject ein Payload-Schema unter `schemas/events/` bzw. `schemas/commands/`, Zuordnung und Streams in `schemas/catalog.json`, Übersicht in `schemas/README.md`. `type` im Umschlag ist das Subject ohne `vp.` und ohne Profil-Suffix (`encode.requested`).
- **Video-ID:** eine ULID, die der Analyzer beim Ingest vergibt – auch für Dateien, die schon vor dem Ingest abgewiesen werden. Sie ist `correlation_id` aller Events des Videos und Ordnername in `work/`, `staging/`, `duplicates/`, `rejected/` und `trash/`. Die INTEGER-ID der DB (8.2) erscheint nicht in Events; die Zuordnung läuft über `videos.correlation_id`.
- **Inhalte, die sich aus dem Ablauf ergeben:**
  - `vp.video.ingested` enthält den SHA-256 des Originals; `vp.hash.requested` enthält logischen Pfad und SHA-256, der Hash-Worker reicht ihn in `vp.video.hashed` an den Matcher weiter.
  - `vp.match.completed` enthält alle Kandidaten mit `match_type` (`exact` über SHA-256, `perceptual`, `partial`), beiden Prozentwerten (`query_match_pct`, `target_match_pct`) und den verwendeten Schwellwerten (5.5). Paare aus der Ausnahmeliste filtert der Matcher selbst heraus; leere Kandidatenliste = kein Duplikat.
  - `vp.sort.requested` enthält logischen Pfad in `work/<id>/`, Originalname, `inbox_relpath`, die Quell-Probe und optional `replaces_video_id` (Ersetzen-Ablauf 5.8); `vp.sort.completed` meldet es als `replaced_video_id` (bis v0.6 lief das Feld über `vp.encode.requested` und `vp.verify.completed`).
  - `vp.encode.requested.<profil>` (ab v0.7) enthält den aktuellen Bibliothekspfad und `source_sha256` der Bibliotheksdatei; der Encoder reicht `source_sha256` über `vp.verify.completed` durch, der Sorter prüft damit vor dem Einsetzen, dass die Bibliotheksdatei unverändert ist (7.6).
  - Nachsortieren (7.3): `vp.sort.suggested` je passendem Video in `_Unsortiert`; bestätigt wird mit `vp.sort.assign`.
  - Vorlauf (7.2): `vp.artist.prerun` → `vp.artist.prerun_completed` (Kandidatenliste mit Häufigkeit, Beispielen und Prognose für `_Unsortiert`) → `vp.artist.import` (bestätigte Liste) → `vp.artist.added` mit `source: import`.
  - Service-Steuerung (UI-Bereich „Services“): `vp.service.pause` / `vp.service.resume` für einen Service oder eine einzelne Instanz (nicht für den Catalog, #254).
- **Abfragen (Request/Reply):** Lesende Abfragen laufen über Core-NATS-Request/Reply ohne Umschlag und ohne Event-Log: `vp.catalog.*` beim Catalog (Hash-Export, Videozeile, Künstlerliste) und `vp.matcher.recheck` beim Matcher („Erneut prüfen“, 5.5; Anfragender ist der Catalog). Schemas unter `schemas/queries/`, Zuordnung in `schemas/catalog.json` (`queries`), Details in `schemas/README.md`.
- **Zustellung „mindestens einmal“:** Jeder Handler ist idempotent und merkt sich bereits verarbeitete Event-IDs.
- **Ablauf als Choreografie:** Jeder Service reagiert auf das vorherige Event. Ein zentraler Orchestrator entfällt. Den Gesamtzustand eines Videos hält der Catalog, indem er die Events zu einer Zustandsmaschine verdichtet (siehe 10).

### 4.4 Verteilung der Encoding-Jobs

- Jedes Encoder-Profil hat ein eigenes Work-Queue-Subject, z. B. `vp.encode.requested.av1-svt-essential` oder `vp.encode.requested.hevc-videotoolbox`.
- Jede Encoder-Instanz meldet beim Start ihre Fähigkeiten per Heartbeat: Plattform, verfügbare Encoder, Hardware-Beschleunigung, Anzahl paralleler Jobs. Sie abonniert nur die Profile, die sie beherrscht.
- Laufen mehrere Instanzen (Mac und NAS), verteilt JetStream die Jobs automatisch. Ein Job, der nicht bestätigt wird (Absturz), wird nach Timeout neu zugestellt. Lange Encodes senden dafür regelmäßig ein „in progress“-Signal.
- In der UI ist das Standardprofil wählbar, optional mit Regeln wie „über 2160p → Profil X“. **Ob** ein Video überhaupt kodiert wird, entscheiden die Encode-Regeln bzw. die manuelle Auswahl (6.8).

### 4.5 Konfiguration

- Die Konfiguration liegt im **NATS-Key-Value-Bucket `vp-config`**, je Service ein Schlüssel. Der Bucket ist versioniert, sodass ältere Stände wiederhergestellt werden können.
- Die UI schreibt über die Catalog-API; der Catalog prüft gegen ein JSON-Schema und schreibt danach in den Bucket.
- Services beobachten ihren Schlüssel und übernehmen Änderungen im laufenden Betrieb. Laufende Jobs behalten die Einstellungen, mit denen sie gestartet wurden.
- Jede Änderung erzeugt `vp.config.changed` und landet so auch im Event-Log (wer hat wann was geändert).
- **Catalog-Schlüssel `stuck_jobs.watchdog` (in Umsetzung, #269):** Einstellungen für die automatische Wiederholung verwaister Encodes (Videos mit `encode_status` `ENCODING`; Einstellungen `enabled`, `encoding_liveness_s` ≥ 300, `max_auto_retries`, `interval_s`; Standards `true`/900/2/60). Das Schema steht seit #268, die Logik folgt mit #269.
- **Catalog-Schlüssel `logs` (#366):** Aufbewahrung der weitergeleiteten Anwendungs-Logs (`retention_days`, Standard 14, mindestens 1; `max_rows`, Standard 200000, mindestens 1000): Der Catalog löscht ältere Einträge bzw. die ältesten über der Obergrenze (Umsetzung in #370: alle 10 Minuten, beim Start nach 30 s und nach einem Schub von mehr als `max_rows / 10` neuen Einträgen; Änderungen wirken ohne Neustart beim nächsten Lauf).
- **Stillgelegte Schlüssel (#340):** Entfernte Konfigurationsschlüssel (derzeit `encoder.skip_if_already_efficient` und `encoder.already_efficient`) ignorieren Services und Catalog beim Laden eines gespeicherten Stands mit einer Warnung. Der Catalog liefert und speichert sie nicht mehr; ein „Wiederherstellen“ alter Revisionen bleibt möglich. Die Schemas selbst kennen die Schlüssel nicht mehr.

## 5. Analyzer (Rust) und Hash-Service (Python): Ingest, Probe, Duplikaterkennung

### 5.1 Ingest

- Dateisystem-Events auf `/data/inbox` **rekursiv inklusive aller Unterordner**, plus ein periodischer rekursiver Vollscan als Absicherung. Neu angelegte Unterordner werden automatisch mitüberwacht. Dateisystem-Events über NFS/SMB sind unzuverlässig; der Watcher läuft deshalb auf dem NAS selbst.
- **Stabilitätsprüfung:** Größe und Änderungszeit über einen einstellbaren Zeitraum unverändert. Dateien mit `.part`/`.tmp` werden ignoriert.
- **Systemdateien ignorieren:** Beim Kopieren vom Mac per SMB entstehen Begleitdateien, die keine Videos sind: `._*` (AppleDouble), `.DS_Store`, außerdem `Thumbs.db`, `desktop.ini` und alle versteckten Dateien. Sie werden übersprungen und nicht als Reject gemeldet.
- **Unterordner:** Der relative Pfad in der Inbox (z. B. `Konzerte/2024/Lena Muster - Sommerlied.mp4`) wird als `inbox_relpath` gespeichert. Für die Sortierung zählt standardmäßig nur der Dateiname. Optional (Standard: aus) kann der direkte Elternordner als Künstler-Hinweis dienen, wenn der Dateiname keinen Künstler enthält.
- **Aufräumen:** Unterordner, die nach der Übernahme leer sind (abgesehen von ignorierten Systemdateien), werden nach einer Wartezeit entfernt. Die Inbox selbst bleibt bestehen. Mit entfernt werden dabei nur reine Systemdateien (`._*`, `.DS_Store`, `Thumbs.db`, `desktop.ini`); unfertige Kopien (`.part`/`.tmp`), sonstige versteckte Dateien und versteckte Ordner könnten Nutzerdaten sein und verhindern das Aufräumen.
- Übernahme per atomarem `rename` nach `work/<video-id>/` und Event `vp.video.ingested`.
- Der Download-Service (Phase 2) legt Dateien ebenfalls in `inbox` ab oder sendet `vp.file.available` mit Pfad und Quell-Metadaten (URL, Zeitpunkt). Der Analyzer behandelt beide Wege gleich.

### 5.2 Probe und Rejects

`ffprobe` liefert Container, Codecs, Dauer, Auflösung, Framerate, Bitrate, Farbtiefe/HDR, Audio- und Untertitelspuren.

Jede abgewiesene Datei wird nach `rejected/<id>/` verschoben **und** in der Tabelle `rejects` mit Begründung erfasst:

| Reason-Code | Bedeutung |
|---|---|
| `UNSUPPORTED_EXTENSION` | Dateiendung nicht in der Positivliste |
| `PROBE_FAILED` | `ffprobe` kann die Datei nicht lesen |
| `NO_VIDEO_STREAM` | kein Videostream enthalten |
| `TOO_SHORT` | kürzer als die eingestellte Mindestdauer |
| `HASH_FAILED` | vPDQ-Berechnung fehlgeschlagen |
| `ENCODE_FAILED` | nur bis v0.6: Encoding nach allen Wiederholungen gescheitert; ab v0.7 kein Reject, sondern `encode_status` `FAILED` (6.6) |
| `VERIFY_FAILED` | nur bis v0.6: Dekodier-Prüfung hat Fehler gefunden; ab v0.7 kein Reject, sondern `encode_status` `FAILED` (6.6) |
| `SORT_NO_RULE` | keine Sortierregel passt und kein Fallback gewünscht (`sorter.unorganized_fallback: false`, siehe 7.3) |
| `MANUAL` | in der UI manuell abgewiesen |

Zusätzlich gespeichert werden die Detailmeldung (z. B. stderr-Auszug), der Service und das auslösende Event. In der UI gibt es dafür eine eigene Ansicht mit „Erneut versuchen“ und „Endgültig löschen“.

### 5.3 Hashing

- **SHA-256** über die Originaldatei: erkennt bitgleiche Kopien sofort, ohne das Video zu dekodieren.
- **vPDQ** (Python-Paket `vpdq`, benötigt FFmpeg): ein PDQ-Hash pro Abtast-Frame (Standard 1 Frame/s, einstellbar). Im Gegensatz zu TMK+PDQF erkennt vPDQ auch Ausschnitte innerhalb längerer Videos.
- Gehasht wird **das Original vor dem Encoding**, damit Duplikate keine Encoding-Zeit kosten. vPDQ ist robust gegen Re-Encoding, darum matcht das Original später auch gegen bereits kodierte Bestandsvideos.
- **Frame-Ausdünnung:** Aufeinanderfolgende Frames, deren PDQ-Hash sich kaum vom vorherigen unterscheidet (Hamming-Distanz < einstellbarer Wert, z. B. 10), werden nicht gespeichert. Bei statischen Szenen reduziert das die Datenmenge erheblich, ohne die Erkennung zu verschlechtern.
- Hinweis: Die `vpdq`-Python-Bindings laufen laut Projekt nicht nativ unter Windows. Im Linux-Container auf dem NAS spielt das keine Rolle.

**Hash-Berechnung und Matching getrennt:** Für vPDQ muss das ganze Video dekodiert werden, auch wenn nur 1 Frame/s gehasht wird. Auf dem N95 (4 schwache Effizienzkerne) ist das beim Erstbestand von 10.000+ Videos der Engpass. Darum:

- Die Hash-Berechnung läuft in zustandslosen **Hash-Workern**, die Jobs aus der Work-Queue `vp.hash.requested` holen und `vp.video.hashed` mit den Frame-Hashes zurückmelden. Das Matching übernimmt eine einzelne **Matcher**-Instanz im Hash-Service. Sie meldet `vp.match.completed`; danach entscheidet der Analyzer (Rust) über „neu“ oder „Duplikat“ und verschiebt die Datei. So bleiben alle Dateioperationen in Rust, und Python rechnet nur.
- **Auf dem NAS** dekodiert der Hash-Worker über Quick Sync. Der N95 dekodiert H.264, HEVC, VP9 und AV1 in Hardware. Dazu erzeugt der Worker die Frames selbst mit `ffmpeg -hwaccel qsv … -vf fps=1` und hasht sie mit PDQ (`pdqhash`). Das entspricht dem vPDQ-Verfahren, entlastet aber die CPU. Ob die Ergebnisse bitgleich zu `vpdq.computeHash` sind, wird in M3 geprüft. Kleine Abweichungen sind wegen der Hamming-Toleranz unkritisch, aber alle Videos müssen mit demselben Verfahren gehasht werden.
- **Für den Erstbestand** läuft zusätzlich ein Hash-Worker auf dem Mac. Er hat deutlich mehr CPU-Leistung, liest über SMB und hasht mit Hardware-Dekodierung über VideoToolbox. Im laufenden Betrieb mit einzelnen neuen Videos reicht der NAS allein.

### 5.4 Skalierbarer Index für 10.000+ Videos

**Mengengerüst:** 10.000 Videos, 5–60 Minuten, typisch 15 Minuten, überwiegend HD.

| | 10.000 Videos | 20.000 Videos (Reserve) |
|---|---|---|
| Frame-Hashes bei 1 Hash/s, Ø 15 min | 9 Mio. | 18 Mio. |
| reine Hashdaten (32 Byte) | ≈ 290 MB | ≈ 580 MB |
| nach Frame-Ausdünnung (Annahme: −40 %) | ≈ 5,4 Mio. / 175 MB | ≈ 10,8 Mio. / 350 MB |

Ein Brute-Force-Vergleich jedes neuen Frames gegen Millionen Hashes ist auf dem N95 zu langsam; ein Index ist nötig.

**RAM-Budget auf dem NAS (8 GB):** TrueNAS und der ZFS-Cache (ARC) brauchen ihren Anteil (siehe 11.1). Die Rust-Services, NATS und die Web-UI liegen zusammen bei wenigen hundert MB. Für den Matcher werden **1,5 GB** als Obergrenze eingeplant (Docker-Memory-Limit), damit der Index auch bei 20.000 Videos Platz hat; ein Hash-Worker auf dem NAS bekommt 512 MB. Die tatsächliche Größe wird in M3 gemessen; die bisherigen Messwerte stehen in [`docs/measurements/index.md`](measurements/index.md). Mit den Standardparametern von `IndexBinaryMultiHash` (16 × 16 Bit) wird das Budget überschritten, `IndexBinaryHash` (20 Bit) bleibt darin; welcher Index Standard wird, entscheidet #29 mit den N95-Werten.

**Zweistufige Suche:**

1. **Kandidatensuche über FAISS:** Alle Frame-Hashes liegen in einem binären FAISS-Index für Hamming-Distanzen (`IndexBinaryMultiHash` oder `IndexBinaryHash`, beide für Bereichssuche mit kleinem Radius gebaut). Der Index-Typ ist austauschbar und wird über die Umgebungsvariable `VP_MATCHER_INDEX` des Matchers gewählt (`multihash:16x16`, Vorgabe, oder `hash:20`); das ist eine Deploy-Entscheidung, die am Snapshot hängt: Ein Typwechsel führt zum Neuaufbau aus `catalog.db`. Für das neue Video wird eine gleichmäßig verteilte Stichprobe von Frames abgefragt: mindestens `candidate_sample_frames` (Vorgabe 64), sonst jeder 4. Frame, höchstens 1024. Damit wird ein kurzer Bestandsausschnitt auch in einem langen neuen Video gefunden: Er braucht etwa `candidate_min_hits × n / 1024` Frames (bei 2 h Video ≈ 56 s), statt wie bei fester Stichprobe von 64 etwa 12,5 % der Länge. Jeder Treffer innerhalb `distance_tolerance` liefert eine Video-ID; Videos mit genügend Treffern werden Kandidaten.
2. **Vollständiger vPDQ-Vergleich** nur gegen diese wenigen Kandidaten. Er liefert die Prozentwerte, wie viel vom neuen Video im alten enthalten ist und umgekehrt.

**Weitere Eigenschaften:**
- Der Radius ist ein Parameter der Abfrage. Schwellwerte lassen sich darum **in der UI ändern, ohne den Index neu aufzubauen**.
- Neue Videos werden inkrementell hinzugefügt. Der Index wird periodisch und beim Herunterfahren als Snapshot gespeichert und beim Start geladen bzw. aus `catalog.db` neu aufgebaut, falls der Snapshot fehlt, veraltet ist oder zu einem anderen Index-Typ gehört. Das Snapshot-Format (v2) besteht aus einzelnen `.npy`-Dateien; beim Laden wird `codes.npy` blockweise gelesen und in den Index eingefügt, damit keine Speicherspitze durch eine zweite vollständige Kopie entsteht.
- Für die Zuordnung Index-Eintrag → Video gibt es ein Array mit fortlaufenden IDs.
- **Nebenläufigkeit:** Das Matching läuft in einem einzigen Worker der Reihe nach. Ein Video wird in den Index aufgenommen, bevor das nächste geprüft wird. So werden auch zwei gleichzeitig eingelieferte Kopien als Duplikat erkannt.
- **Speicherbedarf:** Der Index braucht ein Mehrfaches der reinen Hashdaten, bei 10.000 Videos mit `IndexBinaryMultiHash` (16 × 16) laut Messung (#28) aber ≈ 1,2 GB statt der ursprünglich angenommenen unter 1 GB; `IndexBinaryHash` (20 Bit) liegt bei ≈ 0,4 GB (Details und Vorbehalte in `docs/measurements/index.md`, Entscheidung in #29). Wird das Budget knapp, helfen eine geringere Abtastrate (z. B. 1 Hash alle 2 s) oder eine stärkere Frame-Ausdünnung. Beides lässt sich nur mit einem Neu-Hashing aller Videos ändern; darum wird es vor dem Erstbestand festgelegt.

### 5.5 Schwellwerte (über die UI einstellbar)

| Parameter | Bedeutung | Startwert |
|---|---|---|
| `distance_tolerance` | max. Hamming-Distanz zweier Frame-Hashes | 31 |
| `quality_tolerance` | Frames mit geringerer PDQ-Qualität ignorieren (z. B. Schwarzbilder) | 50 |
| `match_percent_duplicate` | Übereinstimmung in beide Richtungen ≥ Wert → Duplikat | 80 % |
| `match_percent_partial` | Übereinstimmung nur in eine Richtung ≥ Wert → Ausschnitt | 80 % |
| `candidate_min_hits` | Mindesttreffer in der Stichprobe für einen Kandidaten | 8 |
| `sample_interval_s` | Abtastintervall für vPDQ | 1,0 |
| `frame_dedupe_distance` | Ausdünnung ähnlicher Folge-Frames | 10 |

Die Startwerte sind Ausgangspunkte; die echten Werte werden mit einem Testset kalibriert (siehe 13). Die UI kann über die Funktion „Erneut prüfen“ zeigen, wie sich geänderte Werte auf bestehende Paare auswirken: Die UI ruft `POST /duplicates/recheck` auf, der Catalog fragt den Matcher per `vp.matcher.recheck` (4.3). Geändert werden können nur Werte, die kein neues Hashing erfordern; `sample_interval_s` und `frame_dedupe_distance` gehören nicht dazu (5.4).

### 5.6 Ergebnis

- **Kein Duplikat:** `vp.video.unique` und `vp.sort.requested`; der Sorter legt das Video direkt in der Bibliothek ab (7.2). Ob es später kodiert wird, entscheidet sich erst nach der Ablage (6.8).
- **Duplikat oder Ausschnitt:** Datei nach `duplicates/<id>/` verschieben und `vp.video.duplicate_detected` mit Verweis auf das Bestandsvideo, den Match-Typen (`exact`, `perceptual`, `partial`), den Prozentwerten und dem Qualitätsvergleich (5.7) senden. **Es wird nichts gelöscht, einsortiert oder kodiert**, bis in der UI entschieden ist.

### 5.7 Qualitätsvergleich bei Duplikaten

Für das neue und das bestehende Video wird ein Vergleich berechnet und in der UI nebeneinander angezeigt. Jedes Kriterium ergibt +1 (neues Video besser), −1 (schlechter) oder 0 (gleich oder unbekannt, z. B. bei fehlenden Quell-Metadaten). Die **Summe aus Vorzeichen × Gewicht** entscheidet: Bei einer Summe größer als 0 gilt das neue Video als **besser**.

Die Standardgewichte 16/8/4/2/1 ergeben die folgende Rangfolge strikt, weil jedes Gewicht größer ist als die Summe aller folgenden. Die Rangfolge wird über die **Gewichte** eingestellt; Kriterien lassen sich einzeln abschalten. Ein Gewicht von 0 lässt ein Kriterium nicht in die Summe eingehen, es wird aber weiterhin ausgewertet und angezeigt. Die Reihenfolge der Liste bestimmt nur die Anzeige.

1. höhere Auflösung (16),
2. längere Dauer, also vollständiger (bei Ausschnitten entscheidend) (8),
3. höhere Farbtiefe bzw. HDR (4),
4. höhere effektive Qualität, geschätzt über die Bitrate pro Pixel und Frame, gewichtet nach Codec-Effizienz (2),
5. mehr Audio-Kanäle bzw. höhere Audio-Bitrate (1).

Wichtig: Das Bestandsvideo kann bereits neu kodiert sein (6.8). Verglichen wird darum immer mit den **Quell-Metadaten des Bestandsvideos** aus der DB (`src_*`-Felder, darunter `src_audio_channels`, `src_audio_bitrate` und `src_video_bitrate`, siehe 8.2), nicht mit der kodierten Datei. Die effektive Qualität (Punkt 4) rechnet mit der Video-Bitrate, wenn sie für beide Videos bekannt ist, sonst mit der Gesamtbitrate. Das Audio-Kriterium (Punkt 5) ist nur dann 0 (unbekannt), wenn die Audiowerte eines der beiden Videos fehlen. Umsetzung: #234 (Catalog) und #235 (Analyzer).

### 5.8 Duplikat-Workflow in der UI

| Aktion | Wirkung |
|---|---|
| **Neue Datei übernehmen** | Die neue Datei wird einsortiert (`vp.sort.requested` mit `replaces_video_id`); danach gelten für sie die Encode-Regeln wie für jedes neue Video. Erst wenn sie erfolgreich abgelegt ist, wird die alte Datei nach `trash/` verschoben und kann dort endgültig gelöscht werden. Der alte DB-Eintrag wird als `REPLACED` markiert und verweist auf den neuen. Alte Hashes werden aus dem Index entfernt. |
| **Neue Datei verwerfen** | Die Datei in `duplicates/` wird nach `trash/` verschoben; der Eintrag bleibt als `DISCARDED` erhalten. |
| **Kein Duplikat** | Fehlalarm: Die Datei läuft normal weiter (Sortierung, danach Encode-Regeln). Das Paar kommt auf eine Ausnahmeliste und wird nicht erneut gemeldet. |
| **Später entscheiden** | Keine Änderung. |

Jede Aktion ist ein Command `vp.duplicate.resolve` mit Benutzer und Zeitstempel und erscheint im Event-Log. Kann der Analyzer „Neue Datei übernehmen“ bzw. „Kein Duplikat“ nicht ausführen, meldet er `vp.video.rejected` (siehe 10). Die Pipeline löscht nie selbst Dateien; sie verschiebt höchstens nach `trash/` (siehe 7.4).

## 6. Encoder-Service

### 6.1 Ablauf eines Jobs

Ab v0.7 kodiert der Encoder nur Videos, die **bereits in der Bibliothek liegen** und nach 6.8 ausgewählt wurden. Bis zum Abschluss bleibt die Bibliotheksdatei unverändert und abspielbar.

1. Job aus der Work-Queue holen, `vp.encode.started` senden.
2. Bibliotheksdatei (Pfad aus `vp.encode.requested`, bei Abweichung aktueller `stored_path` per `vp.catalog.video.get`) lesen und in das lokale Arbeitsverzeichnis kodieren; Fortschritt als `vp.encode.progress`.
3. **Dekodier-Durchlauf** über das Ergebnis (6.6).
4. Ergebnis per `ffprobe` prüfen und Metadaten erfassen. Ist es nicht kleiner als die Bibliotheksdatei (bzw. um weniger als `min_saving_percent`, 6.8), wird es verworfen: `vp.encode.skipped` (`NOT_SMALLER`), die Bibliotheksdatei bleibt.
5. Ergebnis als `.part` nach `/data/staging/<id>/` kopieren und umbenennen.
6. `vp.verify.completed` mit allen Metadaten des Ergebnisses und `source_sha256` senden, oder `failed` mit Grund. Das Einsetzen in die Bibliothek übernimmt der Sorter (7.6).

**Lebenszeichen (#274):** Von `vp.encode.started` bis zum Ende des Jobs sendet der Encoder mindestens
alle 30 s ein `vp.encode.progress` – auch während Dekodier-Durchlauf, Verifikation und Staging-Kopie
(dort mit `percent: 100`, ohne `fps`/`eta`). So hält der Watchdog für verwaiste Encodes (#269) einen
gesunden Job nie für verwaist. Ein Abbruch (Cancel) unterbricht auch Verifikation und Staging
(die Kopie nach spätestens einem 1-MiB-Block, `.part` wird entfernt).

**Kein Hängenbleiben in `ENCODING` (#267):** Endet die *letzte* JetStream-Zustellung eines Jobs
(`max_deliver`) ohne Ergebnis – Infrastrukturfehler, Shutdown-Abbruch oder nicht erreichbarer
Speicher –, sendet der Encoder `vp.encode.failed` (`will_retry: false`) und bestätigt die Nachricht, statt sie
still zu verwerfen (bis v0.6 zusätzlich `vp.video.rejected` mit `ENCODE_FAILED`). Die
Bibliotheksdatei bleibt unverändert, das Video bleibt `STORED`/`UNORGANIZED` mit `encode_status`
`FAILED` (10) und kann per `vp.job.retry` (`stage: encode`) neu eingereiht werden. Für Abstürze während der letzten Zustellung
legt der Encoder je laufendem Job eine lokale Lease-Datei unter `<VP_WORKDIR>/.leases/<video_id>.json`
an. Beim Start (vor den Consumern) räumt er die Leases der eigenen Instanz auf: lokales
Arbeitsverzeichnis entfernen und nur dann die Abschlussereignisse senden, wenn keine Zustellung mehr
übrig ist. Leases anderer Instanzen bleiben unberührt; unter `/data` wird nichts verändert.

### 6.2 Hardware: was wo möglich ist

| | NAS: Intel N95 (Alder Lake-N, 4 E-Kerne, 8 GB) | Mac Mini: Apple M6 (12 CPU-Kerne, 32 GB) |
|---|---|---|
| **AV1 Software** (SVT-AV1 / -Essential) | technisch ja, aber viel zu langsam für 10.000 Videos | ✔ **Haupt-Encoder** |
| **AV1 Hardware-Encoding** | ✘ (erst ab Arc bzw. Meteor Lake) | ✘ M6 dekodiert AV1 in Hardware, kodiert es aber nicht |
| **AV1 Hardware-Decoding** | ✔ Quick Sync | ✔ VideoToolbox |
| **H.265 Software** (x265) | zu langsam | ✔ technisch; nicht im App-Bundle (LGPL-FFmpeg ohne libx265, 11.2) |
| **H.265 Hardware** | ✔ Quick Sync (`hevc_qsv`) | ✔ VideoToolbox (`hevc_videotoolbox`) |
| **Container-Hinweis** | QSV im Container braucht `/dev/dri` | Docker auf macOS läuft in einer Linux-VM ohne Zugriff auf VideoToolbox → Encoder **nativ** betreiben (Kindprozess der Mac-App, 11.2) |

**Folgerungen:**
- Da alle Abspielgeräte AV1 unterstützen, ist **AV1 der Standard**. Kodiert wird es in Software auf dem **Mac Mini**; er ist der einzige sinnvolle AV1-Encoder in diesem Setup.
- Der **NAS kodiert nicht** im Normalbetrieb. Seine Quick-Sync-Einheit wird für die Hardware-Dekodierung beim Hashing genutzt (5.3). Ein H.265-QSV-Encoder auf dem NAS bleibt als optionales Profil, etwa wenn der Mac längere Zeit nicht verfügbar ist.
- Hardware-H.265 erzeugt bei gleicher Qualität deutlich größere Dateien als AV1 in Software. Es bleibt nur als „Schnell“-Profil erhalten.

**Mac Mini als Encoder:** Zwei Betriebsarten, gleicher Code:
- **Nativ** (empfohlen): Mac-App mit gebündeltem `vp-encoder`, `SvtAv1EncApp`, LGPL-FFmpeg und eingebettetem Python (11.2). Volle CPU-Leistung, VideoToolbox verfügbar.
- **Container** (ARM64-Linux-Image): erfüllt die Anforderung „läuft als Container“, aber nur Software-Encoding und etwas Overhead durch die VM.

### 6.3 Evaluation: SVT-AV1-Essential und xav

**SVT-AV1-Essential**
- Fork von SVT-AV1 mit sinnvollen Standardwerten und Komfortfunktionen, gedacht für gute Ergebnisse ohne Parameter-Tuning.
- Einfache Voreinstellungen `--speed` (slower … faster) und `--quality` (higher … lower), die sich automatisch an die Auflösung anpassen. Preset und CRF lassen sich weiterhin direkt setzen.
- Erzwingt 10-Bit-Kodierung und übernimmt psychovisuelle Optimierungen aus SVT-AV1-PSY/-HDR. Diese Standardwerte sind langsamer als bei Mainline; das lässt sich über ein schnelleres `--speed` ausgleichen.
- Eingebaute Szenenwechsel-Erkennung (`--scd`) für Keyframes an Schnitten, also besseres Springen im Video.
- Unterstützt HDR10+ und Dolby Vision.
- Gleiche Lizenz wie Mainline (BSD-3-Clause-Clear plus AOM-Patentlizenz); Build-Skript für Linux und macOS.
- Einschränkung: Die FFmpeg-Einbindung ist nicht dokumentiert, und es ist offen, ob `--speed`/`--quality` über FFmpeg wirken.

**→ Bewertung: sinnvoll und empfohlen als Standard-AV1-Encoder.** Einsatz über das eigenständige Programm `SvtAv1EncApp` in einer Pipe:

```
ffmpeg -i original -map 0:v:0 -pix_fmt yuv420p10le -f yuv4mpegpipe -strict -1 - \
  | SvtAv1EncApp -i stdin --speed slow --quality medium --scd 1 -b video.ivf
ffmpeg -i video.ivf -i original -map 0:v -map 1:a? -c copy -movflags +faststart out.mp4
```

Farb- und HDR10-Metadaten (`--color-primaries`, `--transfer-characteristics`, `--matrix-coefficients`, `--color-range`, `--mastering-display`, `--content-light`) werden aus der Probe als Argumente an `SvtAv1EncApp` übergeben, weil y4m sie nicht transportiert. Quellen mit variabler Bildrate werden im Dekodier-`ffmpeg` per `-fps_mode cfr -r <avg>` auf konstante Bildrate gebracht (Dauer und Tonsynchronität bleiben, Warnung `VFR_CONVERTED_TO_CFR`). Dynamische HDR-Metadaten (HDR10+, Dolby Vision) entfallen mit der Warnung `HDR_DYNAMIC_METADATA_DROPPED`; fehlen bei HDR10 Mastering-Display oder Content-Light-Level, meldet der Plan `HDR_METADATA_INCOMPLETE`.

Audio und, soweit MP4-tauglich, Untertitel kommen beim Zusammenführen aus dem Original (6.5). Mainline-`libsvtav1` direkt in FFmpeg bleibt als Ausweichprofil erhalten.

**xav**

xav ist in erster Linie ein Werkzeug zum **Parallelisieren** des AV1-Encodings:

- Es zerlegt ein Video an Szenenwechseln in Stücke (Chunks), kodiert mehrere Chunks **gleichzeitig** mit je einer eigenen Encoder-Instanz und fügt sie danach wieder zusammen. Szenenerkennung, Zuschneiden, Dekodieren, Encoding und Zusammenfügen erledigt es in einem Programm, sparsam mit RAM. Intern nutzt es FFMS2 statt FFmpeg-Aufrufen.
- **Optional** kann es auf eine Zielqualität kodieren (CVVDP, Butteraugli, SSIMULACRA2). Das läuft über vship auf der GPU und ist ein Zusatz, nicht der Kern.
- Optional Opus-Audio mit Lautheitsnormalisierung.

**Was bringt die Parallelisierung hier?** Es gibt zwei Wege, die 12 Kerne des M6 auszulasten:

| | Parallel *innerhalb* eines Videos (xav) | Mehrere Videos gleichzeitig (`parallel_jobs`) |
|---|---|---|
| Auslastung | sehr gut, auch bei einem einzelnen langen Video | sehr gut, solange genug Videos in der Warteschlange stehen |
| Zeit bis ein *einzelnes* Video fertig ist | kurz | lang (jedes Video läuft mit weniger Kernen) |
| Gesamtdurchsatz beim Erstbestand | ähnlich | ähnlich |
| Aufwand | zusätzliches Werkzeug, Build mit Rust Nightly, NASM, Clang; macOS-Unterstützung nicht dokumentiert; Ausgabe-Container nicht dokumentiert (Remux nach MP4 nötig) | nur eine Einstellung im Encoder-Service |
| Fehlerfall | Chunk-Grenzen und Zusammenfügen als zusätzliche Fehlerquelle (durch Dekodier-Prüfung abgedeckt) | ein Job = eine Datei |

Beim Erstbestand von 10.000 Videos steht die Warteschlange über Wochen voll. Dann bringt das Aufteilen innerhalb eines Videos kaum mehr Durchsatz als mehrere Videos gleichzeitig. Im laufenden Betrieb, wenn einzelne Videos schnell fertig werden sollen, ist xav klar im Vorteil.

**→ Bewertung:** Für Phase 1 reicht `parallel_jobs` (Startwert 3 auf dem M6, per Benchmark bestimmt). xav wird im Benchmark M4 als **eigenes Profil `av1-xav`** auf dem Mac getestet. Zu klären sind dort: Lässt es sich auf macOS/ARM bauen? (Stand der Prüfung und Build-Skripte: [`docs/encoder/xav.md`](encoder/xav.md); am Quelltext erwartbar problematisch, am Gerät noch offen.) Welche SVT-AV1-Variante nutzt es intern? Bringt es mehr Durchsatz oder bessere Dateigrößen als SvtAv1EncApp mit `parallel_jobs`? Wenn ja, wird es Standard. Das Encoder-Interface ist von Anfang an darauf ausgelegt, sodass außer der Profilwahl nichts geändert werden muss.

### 6.4 Encoder-Profile

```yaml
encoder:
  default_profile: av1-svt-essential
  container: mp4                  # Standard; mkv optional
  parallel_jobs: 3                # M6: Startwert, per Benchmark festlegen
  workdir: /var/lib/vp/encoder    # lokale SSD
  keep_original_if_larger: true
  min_saving_percent: 10          # kodierte Fassung nur einsetzen, wenn mindestens so viel kleiner (6.8)

profiles:
  av1-svt-essential:              # Standard, Mac (Software)
    tool: svtav1-essential
    speed: slow
    quality: medium
    scd: true
  av1-xav:                        # Kandidat aus Benchmark M4, Mac
    tool: xav
    parallel_jobs: 1              # xav parallelisiert selbst über Chunks
    workers: auto
    target_quality: null          # optional, nur mit unterstützter GPU
  av1-svt-mainline:               # Ausweichprofil über ffmpeg/libsvtav1
    tool: ffmpeg
    vcodec: libsvtav1
    crf: 32
    preset: 6
    pix_fmt: yuv420p10le
  hevc-x265:                      # CPU (Container/Intel; nicht im Mac-App-Bundle)
    tool: ffmpeg
    vcodec: libx265
    crf: 24
    preset: medium
    tag: hvc1                     # nötig für Apple-Abspielgeräte in MP4
  hevc-videotoolbox:              # schnell, nur Mac nativ
    tool: ffmpeg
    vcodec: hevc_videotoolbox
    quality: 60
    tag: hvc1
  hevc-qsv:                       # schnell, Intel mit /dev/dri
    tool: ffmpeg
    vcodec: hevc_qsv
    global_quality: 24
    tag: hvc1
```

Alle Zahlenwerte sind Startwerte für den Benchmark in Meilenstein M4. Ein AV1-QSV-Profil entfällt, weil der N95 AV1 nicht in Hardware kodieren kann.

### 6.5 MP4 als Standard-Container

- **Geltungsbereich:** Diese Regeln gelten für die Ausgabe des Encoders. Nicht kodierte Videos packt der Sorter vor der Ablage verlustfrei nach MP4 um (7.5); ist das nicht möglich, bleibt der Originalcontainer, und das Video bekommt die Warnung `REMUX_SKIPPED` bzw. `REMUX_FAILED`.
- Immer mit `-movflags +faststart` (Metadaten am Dateianfang, schnelles Abspielen).
- H.265 mit `-tag:v hvc1`, sonst spielen Apple-Geräte die Datei nicht ab.
- **Audio:** AAC und Opus werden kopiert; andere Formate (z. B. DTS, TrueHD, PCM) werden nach AAC oder Opus umgewandelt (einstellbar).
- **Untertitel:** Text-Untertitel werden nach `mov_text` umgewandelt. Bild-Untertitel (PGS, VobSub) passen nicht in MP4; sie werden je nach Einstellung verworfen oder als Begleitdatei abgelegt. In beiden Fällen wird eine Warnung in der DB vermerkt.
- **Cover, Zusatzvideo, Anhänge:** Die Probe (`probe-info`) meldet optional `cover_art`, `extra_video_streams` und `attachment_count`. Gemappt wird nur das Hauptvideo (`0:V:0`); in MP4 erzeugen Coverbild und Anhänge (z. B. Schriften), in jedem Container zusätzliche Videostreams eine Warnung. Fehlen die Felder (ältere Events), entfällt die Warnung.
- **Farb- und HDR-Metadaten, VFR:** Die Probe meldet optional `color` (`primaries`, `transfer`, `matrix`, `range`; `unknown` entfällt), `mastering_display` (nur vollständig), `content_light` und `vfr` (`r_frame_rate` und `avg_frame_rate` weichen um mehr als 1 % ab). Der Encoder gibt sie an Encoder-Werkzeuge weiter, die sie nicht über das Pipe-Format erhalten (y4m kennt weder Farbraum noch HDR-Daten; IVF nur eine feste Bildrate). Fehlen die Felder (ältere Events), gilt „unbekannt“.
- Ist ein Video nur mit MKV verlustfrei abbildbar, kann eine Encoder-Regel automatisch auf MKV ausweichen (einstellbar, Standard: aus). Das betrifft nur das Re-Encoding; beim Umpacken durch den Sorter bleibt stattdessen der Originalcontainer (`REMUX_SKIPPED`, 7.5).

### 6.6 Verifikation nach dem Encoding

Pflichtschritt nach jedem Encoding:

1. **Vollständiger Dekodier-Durchlauf:** `ffmpeg -v error -xerror -i out.mp4 -map 0 -f null -`. Jede Fehlermeldung und jeder Exit-Code ungleich 0 führen zu `VERIFY_FAILED`.
2. **Strukturprüfung per `ffprobe`:** Zielcodec korrekt, Videostream vorhanden, Dauer weicht ≤ 1 s vom Original ab, Anzahl der Audiospuren wie erwartet.
3. **Größenprüfung:** Ist das Ergebnis nicht kleiner als die Bibliotheksdatei und `keep_original_if_larger` gesetzt, bleibt die Bibliotheksdatei unverändert (`vp.encode.skipped`, `NOT_SMALLER`). Das Umpacken nach MP4 ist ab v0.7 Sache des Sorters vor der Ablage (7.5).
4. **Optional:** Stichproben-Qualitätsmessung (z. B. VMAF an einigen Ausschnitten) zur Kontrolle der Profile.

Fehlschläge werden bis zu N-mal wiederholt (einstellbar), danach endgültig `vp.encode.failed` bzw. `vp.verify.failed` (`will_retry: false`, Grund `ENCODE_FAILED`/`VERIFY_FAILED` in `detail`). Ab v0.7 ist das **kein Reject** mehr: Das Video liegt bereits in der Bibliothek, die Datei bleibt unverändert, nur `encode_status` wird `FAILED` (10). Die UI zeigt fehlgeschlagene Encodes in der Videoliste (Filter) mit „Erneut versuchen“.

### 6.7 Durchsatz und Dauer des Erstbestands

Ab v0.7 kodiert der Erstbestand nur, was die Encode-Regeln auswählen (6.8); die Bibliothek ist schon nach Hashing und Sortierung vollständig nutzbar, das Encoding läuft danach im Hintergrund und kann jederzeit pausiert werden. Die folgende Rechnung ist die Obergrenze, wenn alles kodiert wird.

10.000 Videos × Ø 15 Minuten = **2.500 Stunden Videomaterial**. Die Gesamtdauer hängt allein davon ab, wie viel schneller als Echtzeit der Mac insgesamt kodiert (alle parallelen Jobs zusammen):

| Gesamt-Geschwindigkeit des Mac (alle Jobs) | Dauer für 2.500 h Material (Dauerbetrieb) |
|---|---|
| 1× Echtzeit (≈ 25–30 fps bei HD) | ≈ 104 Tage |
| 2× Echtzeit | ≈ 52 Tage |
| 4× Echtzeit | ≈ 26 Tage |
| 8× Echtzeit | ≈ 13 Tage |

Die echte Geschwindigkeit des M6 mit SVT-AV1-Essential ist noch nicht gemessen; der Benchmark in M4 legt sie fest. Die Tabelle zeigt, worauf es ankommt: Die Wahl zwischen `--speed slow` und `--speed medium` bzw. `fast` kann den Erstbestand um Wochen verkürzen, bei etwas größeren Dateien. Darum misst M4 für jede Stufe **Geschwindigkeit und Dateigröße** an 10–20 typischen Videos, und die Entscheidung fällt auf Basis dieser Zahlen. Denkbar ist auch, den Erstbestand mit einer schnelleren Stufe zu kodieren und für neue Videos die langsamere zu verwenden.

### 6.8 Auswahl: welche Videos kodiert werden (ab v0.7)

Encoding ist optional und läuft erst, wenn ein Video in der Bibliothek liegt. Bei kleinen Dateien spart es wenig Platz, kostet aber viel Rechenzeit; darum wird gezielt ausgewählt.

**Automatisch per Regeln (Analyzer):** Nach `vp.sort.completed` bzw. `vp.sort.unorganized` prüft der Analyzer die Encode-Regeln gegen die Quell-Probe des Videos. Sind **alle** Regeln erfüllt, wählt er das Profil wie bisher (4.4), sendet `vp.encode.scheduled` (`reason: rule`) und `vp.encode.requested.<profil>`. Sonst bleibt das Video unkodiert (`encode_status` `NONE`). Spätere Verschiebungen (`vp.library.moved`, Nachsortieren) lösen keine neue Prüfung aus. Die Entscheidung hält der Analyzer im Marker `work/<id>/ingest.json` fest (das Verzeichnis bleibt mit dem Marker bestehen), damit eine erneute Zustellung von `sort.completed` keinen zweiten Job erzeugt.

```yaml
analyzer:
  encode_policy:
    mode: rules              # off = nur manuell; rules = Regeln plus manuell
    min_size_mb: 1024        # kleinere Dateien nicht automatisch kodieren
    min_bits_per_pixel: 0.05 # Videobitrate / (Breite × Höhe × fps); darunter gilt die Datei als schon effizient
    skip_codecs: [av1]       # Codecs, die nie automatisch kodiert werden (z. B. auch hevc)
encoder:
  min_saving_percent: 10     # kodierte Fassung nur einsetzen, wenn sie mindestens so viel kleiner ist (6.1)
```

Alle Zahlen sind Startwerte; die Messung in #167 (Dateigröße je Profil) legt sie fest. `encode_policy` ersetzt die Encoder-Option `skip_if_already_efficient` (6.4), die mit der Umstellung entfällt. `skip_if_already_efficient` (bis v0.6) und `already_efficient` sind seit #340 entfernt (4.5).

**Manuell (UI):** In der Videoliste lassen sich einzelne oder per Filter ausgewählte Videos (z. B. „größer als 500 MB, Codec H.264“) kodieren oder ausschließen. Die UI ruft dafür die Catalog-API auf; der Catalog sendet **je Video** ein Command `vp.encode.select` an den Analyzer:

| `action` | Wirkung |
|---|---|
| `queue` | Kodieren, unabhängig von den Regeln und einem Ausschluss; optional mit `profile`. Bereits kodierte Videos nur nach Bestätigung in der UI (erneutes verlustbehaftetes Kodieren). |
| `exclude` | Nie automatisch kodieren; ein noch nicht gestarteter Job wird abgebrochen (`vp.job.cancel`). |
| `include` | Ausschluss aufheben; die Regeln werden sofort neu geprüft. |

- **Regeln auf den Bestand anwenden:** Geänderte Regeln gelten nur für neu abgelegte Videos. Für den Bestand zeigt die UI eine Vorschau (Anzahl, Gesamtgröße der Treffer unter `encode_status` `NONE`) und reiht die Treffer auf Bestätigung als `queue` ein.
- **Was mit dem Ergebnis passiert:** Der Sorter setzt die kodierte Fassung an Ort und Stelle ein (7.6); die vorherige Bibliotheksdatei kommt in den Papierkorb.
- **Status:** `encode_status` je Video (`NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`) läuft neben dem Video-Status (10).

## 7. Sorter-Service

### 7.1 Ordnerstruktur und Namensschemata

Die Bibliothek hat drei Ebenen: **Buchstabengruppe → Künstler → Video**.

```
library/
├── abc/
│   └── Anna Beispiel/
│       └── Erstes Video.mp4
├── def/
├── ghi/
├── jkl/
│   └── Lena Muster/
│       ├── Sommerlied.mp4
│       └── Winterlied.mp4
├── mno/  pqrs/  tuv/  wxyz/
├── 0-9/
└── _Unsortiert/
```

**Buchstabengruppe:** Sie ergibt sich aus dem ersten Buchstaben des Künstlernamens:
- Umlaute und Akzente zählen als Grundbuchstabe (Ä → a, Ö → o, Ü → u, É → e), ß als s.
- Die Gruppen folgen der **Telefontastatur**: `abc`, `def`, `ghi`, `jkl`, `mno`, `pqrs`, `tuv`, `wxyz`. Sie sind konfigurierbar.
- Künstler, die mit einer Ziffer oder einem Sonderzeichen beginnen, kommen in die eigene Gruppe `0-9`. Ebenso Buchstaben ohne lateinischen Grundbuchstaben (z. B. Ø, Æ, Kyrillisch) und Buchstaben, die in keiner konfigurierten Gruppe vorkommen. Gruppennamen werden ohne Unterscheidung von Groß- und Kleinschreibung verglichen.
- Der Ordner `_Unsortiert` liegt neben den Gruppen. Der Unterstrich sorgt dafür, dass er in der Sortierung vor den Buchstabengruppen erscheint. Im Finder und im Windows-Explorer steht er meist ganz oben; Programme, die streng nach Zeichencode sortieren, zeigen ihn zwischen `0-9` und `abc`.
- Optional (Standard: aus) wird ein führender Artikel ignoriert („The Beispiels“ → Gruppe `abc` statt `tuv`). `ignore_leading_articles: true` nutzt die Standardliste `The`, `Die`, `Der`, `Das`; alternativ kann eine eigene Liste angegeben werden. Der Artikel muss als ganzes Wort vor einem weiteren Wort stehen; der Künstlername selbst bleibt unverändert.

Die Ordner für Gruppen und Künstler legt der Sorter bei Bedarf an; die Künstlerliste **startet leer**.

**Namensschemata:** Die Dateinamen kommen in drei Formen vor:

| Form | Beispiel | Ergebnis |
|---|---|---|
| `Künstler - Titel` | `Lena Muster - Sommerlied.mp4` | `jkl/Lena Muster/Sommerlied.mp4` |
| `Künstler Titel` | `Lena Muster Sommerlied.mp4` | `jkl/Lena Muster/Sommerlied.mp4`, **nur wenn der Künstler bekannt ist** |
| `Titel` | `Sommerlied.mp4` | `_Unsortiert/Sommerlied.mp4` |

**Das Kernproblem ist die zweite Form:** Ohne Trennzeichen ist nicht erkennbar, wo der Künstler endet und der Titel beginnt („Lena Muster Sommerlied“ könnte auch Künstler „Lena“ mit Titel „Muster Sommerlied“ sein). Eine Regel allein kann das nicht lösen. Darum arbeitet der Sorter mit einer **Künstlerliste**.

### 7.2 Ablauf

1. **Normalisieren:** Endung entfernen, Unterstriche und Mehrfach-Leerzeichen bereinigen, Unicode nach NFC.
2. **Trennzeichen-Regel:** Enthält der Name ` - ` (auch ` – ` oder ` — `), wird am **ersten** Vorkommen getrennt: links Künstler, rechts Titel. Weitere Bindestriche gehören zum Titel („Künstler - Titel - Live“ → Titel „Titel - Live“). Ist der Künstler ein bekannter Alias, wird er auf den Hauptnamen abgebildet. Ein über diese Regel gefundener **neuer Künstler wird automatisch in die Künstlerliste aufgenommen**.
3. **Künstlerlisten-Regel:** Kein Trennzeichen → der Name wird mit allen bekannten Künstlern (inklusive Aliassen) verglichen, ohne Unterscheidung von Groß- und Kleinschreibung und Akzenten. Gesucht wird der **längste** Künstlername, mit dem der Dateiname an einer Wortgrenze beginnt. Der Rest ist der Titel; Satzzeichen und Leerraum zwischen Künstler und Titel (`, ; : . - – —`) werden abgeschnitten („Lena Muster, Sommerlied“ → Titel „Sommerlied“). So gewinnt „Lena Muster Band“ gegen „Lena Muster“, wenn beide bekannt sind. Der längste Treffer entscheidet allein: Bleibt nach ihm kein Titel übrig (Name ist nur „Lena Muster“), wird nicht auf einen kürzeren Künstler („Lena“ mit Titel „Muster“) ausgewichen, sondern Schritt 4 greift.
   - **Elternordner-Hinweis** (optional, `inbox_parent_folder_as_artist_hint`, Standard: aus): Greifen Schritt 2 und 3 nicht und lag die Datei in der Inbox in einem Unterordner, dessen Name ein bekannter Künstler oder Alias ist (gleicher Vergleich wie in Schritt 3, Unterstriche als Leerzeichen), wird dieser Künstler verwendet; der ganze normalisierte Dateiname wird zum Titel. Unbekannte Ordnernamen werden ignoriert. Angewandte Regel: `parent_folder`.
4. **Kein Treffer** (unbekannter Künstler ohne Trennzeichen, oder nur ein Titel): `_Unsortiert/<Originalname>.mp4`, Status `UNORGANIZED`.
5. **Zielpfad bilden:** `<Gruppe>/<Künstler>/<Titel>.mp4` (bzw. mit der Originalendung, wenn kein verlustfreier Remux möglich ist, 7.5). Zeichen, die in Datei- oder Ordnernamen unzulässig sind (`/ \ : * ? " < > |`), werden ersetzt; Namen werden auf eine sichere Länge gekürzt: höchstens **200 Bytes (UTF-8) je Pfadbestandteil**, bei Dateien inklusive Endung, gekürzt an einer Zeichengrenze; die Reserve zu 255 Bytes deckt Kollisions-Suffix und `.part` ab. Für den Mac und SMB werden außerdem führende und abschließende Punkte und Leerzeichen entfernt, Steuerzeichen ersetzt und reservierte Windows-Gerätenamen (`CON`, `NUL`, `COM1` …) mit `_` präfixiert. Bleibt nichts übrig, wird `_` verwendet.
6. **Kollision** am Ziel: Suffix ` (2)`, ` (3)` …; nie überschreiben. Ausnahme: Bei `vp.sort.assign` mit `strict_name` und bei `vp.library.rename` (7.3) gibt es weder Bereinigung noch Suffix, sondern eine Ablehnung.
7. Ablage (ab v0.7, ausgelöst durch `vp.sort.requested`): verlustfreier Remux nach MP4 in `staging/<id>/` (7.5) und `rename` in die Bibliothek, das Original aus `work/<id>/` kommt in den Papierkorb; ist kein Remux möglich, `rename` des Originals direkt aus `work/<id>/`. Danach `vp.sort.completed` mit Künstler, Titel, angewandter Regel und finalem Pfad. (Bis v0.6 löste `vp.verify.completed` die Ablage der kodierten Datei aus `staging/<id>/` aus.)

**Reihenfolge beim Erstbestand:** Da die Künstlerliste leer startet, kann ein Video der Form „Künstler Titel“ in `_Unsortiert` landen, obwohl derselbe Künstler wenig später über ein Video mit Trennzeichen bekannt wird. Das fängt das Nachsortieren (7.3) auf. Zusätzlich gibt es einen **Vorlauf**: Vor dem Erstbestand liest der Sorter alle Dateinamen in der Inbox, sammelt die Künstler aus Namen mit Trennzeichen und zeigt die Liste in der UI zur Prüfung. Erst danach startet die Verarbeitung. So landen von Anfang an weniger Videos in `_Unsortiert`.

### 7.3 Künstlerliste und _Unsortiert-Ordner

- Die Künstlerliste lebt in der DB (Tabelle `artists` mit Aliassen) und füllt sich automatisch aus Schritt 2. Sie kann in der UI gepflegt werden: anlegen, umbenennen, Aliasse zuordnen, Künstler zusammenführen.
- Sie startet leer und wird vor dem Erstbestand über den Vorlauf (7.2) befüllt.
- **Nachsortieren:** Kommt ein neuer Künstler dazu (`vp.artist.added`), prüft der Sorter alle Videos in `_Unsortiert` erneut. Passende Videos werden **nicht automatisch verschoben**, sondern in der UI als Vorschlag angezeigt („3 Videos passen zu Lena Muster“) und mit einem Klick bestätigt.
- Option `unorganized_fallback` (Standard `true`): Bei `false` landen Videos ohne erkannten Künstler nicht in `_Unsortiert`, sondern der Sorter weist sie mit `vp.video.rejected` (`SORT_NO_RULE`, 5.2) ab. Der Standard bleibt `_Unsortiert`. Bei `false` verschiebt der Sorter das Original per atomarem `rename` von `work/<id>/` nach `rejected/<id>/` (ohne vorherigen Remux) und sendet nur `vp.video.rejected` (`service: sorter`), weder `vp.sort.unorganized` noch `vp.trash.added`; eine zu ersetzende Bibliotheksdatei bleibt unberührt, nichts geht in den Papierkorb. Die Entscheidung wird im Sort-Marker festgehalten und ändert sich bei einem späteren Wechsel der Option nicht mehr. Der Reject erscheint in der Reject-Liste; **Wiederholen (#212):** `vp.job.retry` mit `stage: sort` beantwortet der Sorter: Er verschiebt die Datei per `rename` zurück nach `work/<id>/`, archiviert den Marker als `sort.<command_id>.rejected.json` und legt das Video mit der Command-ID als Idempotenzschlüssel neu ab (aktuelle Konfiguration und Künstlerliste); der Sort-Marker hält dafür die `vp.sort.requested`-Payload fest. Das Ergebnis ist `sort.completed`, `sort.unorganized` oder erneut `vp.video.rejected`; der Catalog setzt dabei die offenen Rejects auf `RETRIED`. „In den Papierkorb“ verschiebt die Datei aus `rejected/<id>/` (Art `reject`). Bis v0.6 lag in `rejected/<id>/` die kodierte Datei und das Original zusätzlich in `work/<id>/` (eigener Papierkorb-Eintrag, Art `original`); solche Altfälle behandelt der Sorter weiter so.
- In der UI kann jedes Video in `_Unsortiert` manuell einem Künstler zugeordnet und der Titel korrigiert werden. Ist der Künstler neu, wird er dabei angelegt. Mit `strict_name: true` in `vp.sort.assign` wird der eingegebene Titel exakt als Dateiname verwendet: Ein unzulässiger Name (Prüfung `vp_common::naming::check_file_stem`, Regeln 7.2 Schritt 5) wird mit `vp.sort.failed` `invalid_name` abgelehnt, ein durch eine andere Datei belegtes Ziel mit `target_exists`; Vorschläge bestätigen behält das bisherige Verhalten.
- **Umbenennen:** `vp.library.rename` (UI → Catalog → Sorter) benennt ein einsortiertes Video (nicht in `_Unsortiert`) um: gleicher Ordner, Künstler und Endung bleiben, der neue Titel wird nach NFC gebracht und streng geprüft (keine Bereinigung, kein Suffix). Belegt eine **andere** Datei den Zielnamen, wird mit `vp.sort.failed` `target_exists` abgelehnt; eine reine Änderung der Groß-/Kleinschreibung ist erlaubt. Es wird nie überschrieben, verschoben wird per atomarem `rename`. Das Ergebnis meldet der Sorter als `vp.library.moved` (`reason: rename`, `title` neu); Ablehnungen als `vp.sort.failed` mit `not_in_library`, `invalid_name` oder `target_exists`.
- Umbenennungen und Zusammenführungen von Künstlern verschieben die betroffenen Ordner; jede Verschiebung einer Datei meldet der Sorter als `vp.library.moved` (`video_id`, `from`, `to`, `reason`, optional `artist`/`title`); der Catalog zieht damit `stored_path` und `sort_info` nach. `moves` in `vp.artist.renamed`/`vp.artist.merged` bleibt leer, wenn der Catalog das Event veröffentlicht.

```yaml
sorter:
  library_root: library
  letter_groups: [abc, def, ghi, jkl, mno, pqrs, tuv, wxyz]   # Telefontastatur
  other_group: "0-9"
  ignore_leading_articles: false      # true = ["The", "Die", "Der", "Das"] oder eigene Liste
  separators: [" - ", " – ", " — "]
  unorganized_dir: _Unsortiert
  remux_to_mp4: true                  # false = immer Originalcontainer (7.5)
  unorganized_fallback: true          # false = ohne erkannten Künstler mit SORT_NO_RULE abweisen (vp.video.rejected) statt nach unorganized_dir
  inbox_parent_folder_as_artist_hint: false
  match: { case_insensitive: true, ignore_accents: true, word_boundary: true }
  auto_add_artists_from_separator: true
  suggest_on_new_artist: true
  collision: suffix
```

### 7.4 Originale und Papierkorb

- Wurde das Video vor der Ablage umgepackt (7.5), verschiebt der Sorter nach `vp.sort.completed` das Original aus `work/<id>/` nach `trash/<id>/` und meldet `vp.trash.added` (Art `original`). Ohne Remux **ist** das Original die Bibliotheksdatei; dann kommt nichts in den Papierkorb.
- Nach dem Einsetzen einer kodierten Fassung (7.6) kommt die vorherige Bibliotheksdatei in den Papierkorb (Art `original`).
- Ebenfalls in den Papierkorb kommen: ersetzte Bestandsdateien und verworfene Duplikate (5.8) sowie Rejects, die in der UI zum Löschen markiert werden.
- **Endgültig gelöscht wird nur über die Web-UI** (Command `vp.trash.purge` für einzelne Einträge oder alle). Wiederherstellen ist möglich, solange die Datei im Papierkorb liegt. Ein `vp.trash.purge` für einen schon gelöschten Eintrag löscht nichts, sendet aber `vp.trash.purged` mit der ursprünglichen Event-ID erneut (holt eine verpasste Bestätigung im Catalog nach; bei `all` nur für noch nicht gelöschte Einträge). Ein wiederhergestellter oder unbekannter Eintrag wird mit `warn` übersprungen; schlägt der Sorter-Consumer fehl, meldet sich der Sorter sofort als `degraded`. Die UI zeigt „Löschen angefordert“, bis `vp.trash.purged` eintrifft, und nach 30 s ohne Bestätigung einen Hinweis auf Dienste und Logs.
- Ein automatisches Leeren nach N Tagen ist vorgesehen, aber standardmäßig **aus**.
- Bei „Neue Datei übernehmen“ (5.8) verschiebt der Sorter nach erfolgreichem Ablegen der neuen Datei die alte nach `trash/`.

### 7.5 Verlustfreier Remux nach MP4 vor der Ablage (ab v0.7)

Videos, die nie kodiert werden, sollen trotzdem möglichst als MP4 in der Bibliothek liegen (6.5). Der Sorter packt sie darum vor der Ablage **ohne Neukodierung** um – aber nur, wenn dabei nichts verloren geht:

- **Kein Remux nötig:** Die Quelle ist schon MP4 (Container `mov,mp4,…`, Endung `.mp4`/`.m4v`) → das Original wird direkt per `rename` abgelegt (Endung `.mp4`).
- **Remux möglich**, wenn laut Quell-Probe alle Streams ohne Neukodierung in MP4 passen: Video H.264, HEVC (mit `-tag:v hvc1`), AV1, VP9; Audio AAC, MP3, AC-3, E-AC-3, Opus, ALAC; Text-Untertitel nur SubRip/`mov_text` (→ `mov_text`).
- **Originalcontainer behalten**, sobald etwas verloren ginge oder umgewandelt werden müsste: andere Codecs (z. B. VC-1/WMV, MPEG-2, DTS, TrueHD, PCM), ASS/SSA- oder Bild-Untertitel (PGS, VobSub), Cover, Anhänge, zusätzliche Videostreams. Das Video wird dann mit Originalendung abgelegt und bekommt eine Warnung (`REMUX_SKIPPED` mit Grund). Ein späteres Re-Encoding (6.8) erzeugt ohnehin MP4.
- **Ablauf:** `ffmpeg -nostdin -v error -y -i <work> -map 0 -c copy [-c:s mov_text] [-tag:v hvc1] -movflags +faststart -f mp4 staging/<id>/remux.mp4.part`, danach Strukturprüfung per `ffprobe` (MP4-Container, gleicher Videocodec, gleiche Audiocodecs in gleicher Reihenfolge, gleiche Zahl an Untertiteln, Dauer weicht ≤ 1 s ab; Zusatzvideo, Anhänge und Cover gleich, soweit die Quell-Probe sie kennt) und ein Paket-Durchlauf ohne Dekodieren (`ffmpeg -v error -i remux.mp4.part -map 0 -c copy -f null -`; jede Ausgabe auf stderr gilt als Fehler). Erst dann wird die Datei aus `staging/<id>/remux.mp4.part` **direkt** per `rename` in die Bibliothek gelegt (Endung `.mp4`, Kollisionsregel 7.2 Schritt 6); das Original kommt danach in den Papierkorb (7.4). Eine `.part`-Datei erreicht die Bibliothek nie. Der Sort-Marker hält fest, ob der Remux erledigt ist; nach einem Absturz währenddessen wiederholt sich der Remux und ersetzt die eigene `.part` (die einzige Datei, die der Sorter löscht). Schlägt Remux oder Prüfung fehl, wird das Original unverändert abgelegt (Warnung `REMUX_FAILED`, Ursache in `message`), **kein** Reject. Lassen sich `ffmpeg`/`ffprobe` gar nicht starten (nicht installiert, keine Rechte), ist das kein Befund über das Video: Die Ablage wird erneut zugestellt, bis die Werkzeuge verfügbar sind.
- **Begründung der `.part`-Abweichung:** Ein vorheriges `rename` nach `out.mp4` entfällt bewusst. Bricht die Ablage nach einem fertigen `out.mp4` ab, dürfte die Wiederholung die Datei nach „die Pipeline löscht nie Dateien“ nicht ersetzen; eine eigene `.part` darf sie entfernen. Außerdem kollidiert `remux.mp4.part` nicht mit `staging/<id>/out.*` des Encoders und den Begleitdateien, die der Sorter beim Einsetzen kodierter Fassungen (7.6) einsammelt.
- **Unbekannte Felder:** Fehlen optionale Felder der Quell-Probe (`cover_art`, `extra_video_streams`, `attachment_count`, ältere Events), gelten sie als unbekannt und verhindern den Remux nicht; ein Problem zeigt dann die Strukturprüfung oder `ffmpeg` selbst an (`REMUX_FAILED`).
- **Warnungen:** `REMUX_SKIPPED` nennt in `message` alle Gründe (z. B. „Audio dts; Untertitel ass“), `REMUX_FAILED` die Ursache. Die Sort-Events tragen sie in `warnings`; `remuxed` ist nur bei einem erfolgreichen Remux `true`. Ein Sort-Reject (`unorganized_fallback: false`, 7.3) wird nicht umgepackt.
- Der Remux ist reine Ein-/Ausgabe und läuft auf dem NAS (der Sorter läuft dafür im Image `runtime-ffmpeg`, Pfade per `VP_FFMPEG`/`VP_FFPROBE`); `ffmpeg`/`ffprobe` werden als Prozess hinter einem Trait aufgerufen. Der Sorter hält die Serialisierungssperre während des Remux; die Zeitgrenze beträgt 60 s plus Dateigröße bei 20 MB/s. `vp.sort.completed` meldet zusätzlich `remuxed` und den SHA-256 der abgelegten Datei (→ `videos.sha256_stored`).
- Konfiguration: `sorter.remux_to_mp4: true` (Block in 7.3; bei `false` immer Originalcontainer).

### 7.6 Kodierte Fassung einsetzen (ab v0.7)

Der Sorter ist der einzige Service, der Bibliotheksdateien verschiebt; darum setzt er auch das Ergebnis eines Re-Encodings ein. Auslöser ist `vp.verify.completed` (Datei in `staging/<id>/`, `source_sha256`, Bibliothekspfad bei Auftrag). Die Schritte laufen je Video unter derselben Sperre wie Ablage und Nachsortieren:

1. **Aktuellen Stand prüfen:** aktueller Bibliothekspfad laut Sort-Marker (berücksichtigt `vp.library.moved`). Ist das Video inzwischen ersetzt, im Papierkorb oder weicht die Datei von `source_sha256` ab (Prüfung über den im Marker gespeicherten SHA-256 plus Größe und Änderungszeit), wird nicht eingesetzt: Das Ergebnis kommt in den Papierkorb (Art `reject`) und `vp.library.reencoded` meldet `outcome: discarded` mit Grund.
2. **Zielname:** gleicher Ordner, gleicher Dateiname mit Endung `.mp4`. Belegt eine **andere** Datei diesen Namen (vorher `.mkv`), gilt die Kollisionsregel aus 7.2 Schritt 6.
3. **Tauschen:** zuerst die bisherige Bibliotheksdatei per `rename` nach `trash/<id>/`, dann die kodierte Fassung per `rename` aus `staging/<id>/` an den Zielpfad. Jeder Schritt steht vorher im Marker, sodass eine erneute Zustellung nach einem Absturz dort weitermacht. Begleitdateien (z. B. ausgelagerte Untertitel, 6.5) werden neben die Datei gelegt.
4. **Melden:** `vp.trash.added` (Art `original`) und `vp.library.reencoded` (`outcome: applied`, neuer und bisheriger Pfad, Größe vorher/nachher, SHA-256, Profil). Der Catalog zieht damit `stored_path`, `sha256_stored`, die Ergebnis-Spalten und `encode_status` `DONE` nach.

## 8. Catalog-Service und Datenmodell (SQLite)

### 8.1 Rolle

- Einziger Schreiber von `catalog.db`; WAL-Modus; lokale Platte des NAS.
- Abonniert alle persistenten Events, schreibt sie **unverändert in `events`** und aktualisiert daraus die Fachtabellen (Projektion).
- Weil die Events im JetStream-Stream erhalten bleiben, lässt sich die Datenbank bei Bedarf komplett aus den Events neu aufbauen (Aufbewahrung im Stream einstellbar; die Tabelle `events` ist das Langzeitarchiv).
- Stellt mit `axum` eine REST-API (Lesen, Commands auslösen; Spezifikation in [`docs/api/openapi.yaml`](api/openapi.yaml)) und einen WebSocket (Live-Events) für die UI bereit und liefert die Web-UI aus.
- Liefert dem Analyzer beim Start die Hashes zum Indexaufbau.

### 8.2 Schema

```sql
-- Vollständiges Event-Log: Grundlage der Nachvollziehbarkeit
CREATE TABLE events (
    id              TEXT PRIMARY KEY,        -- ULID
    type            TEXT NOT NULL,
    version         INTEGER NOT NULL,
    source          TEXT NOT NULL,
    time            TEXT NOT NULL,
    subject         TEXT,
    correlation_id  TEXT,
    causation_id    TEXT,
    data            TEXT NOT NULL            -- JSON
);
CREATE INDEX idx_events_corr ON events(correlation_id, time);
CREATE INDEX idx_events_type ON events(type, time);

CREATE TABLE videos (
    id                INTEGER PRIMARY KEY,
    correlation_id    TEXT UNIQUE NOT NULL,
    original_name     TEXT NOT NULL,
    origin            TEXT NOT NULL,         -- manual | download
    origin_ref        TEXT,                  -- z. B. URL (Phase 2)
    status            TEXT NOT NULL,         -- siehe Abschnitt 10
    status_event_id   TEXT,                  -- ID des Events/Commands, das status zuletzt geändert hat (NULL bei Altbeständen bis Rebuild)
    stored_path       TEXT UNIQUE,
    replaced_by       INTEGER REFERENCES videos(id),
    sha256_original   TEXT NOT NULL,
    sha256_stored     TEXT,
    -- Quelle
    src_container TEXT, src_video_codec TEXT, src_audio_codecs TEXT,
    src_size_bytes INTEGER, src_bitrate INTEGER,  -- src_bitrate = Gesamtbitrate
    src_video_bitrate INTEGER,               -- Gesamtbitrate minus bekannte Audiobitraten; NULL, wenn unbekannt oder <= 0
    src_audio_channels INTEGER,              -- beste Audiospur: meiste Kanäle, dann höchste Bitrate
    src_audio_bitrate INTEGER,               -- Bitrate derselben Audiospur
    src_width INTEGER, src_height INTEGER, src_fps REAL,
    src_bit_depth INTEGER, src_hdr TEXT,
    -- Ergebnis
    container TEXT, video_codec TEXT, audio_codecs TEXT,
    size_bytes INTEGER, bitrate INTEGER,
    width INTEGER, height INTEGER, fps REAL, bit_depth INTEGER,
    duration_s        REAL,
    encode_profile    TEXT,
    encode_settings   TEXT,                  -- JSON inkl. Encoder-Version und Host
    encoded_on        TEXT,                  -- z. B. encoder@macmini
    encode_seconds    REAL,
    encode_status     TEXT NOT NULL DEFAULT 'NONE', -- NONE | QUEUED | ENCODING | DONE | SKIPPED | FAILED | EXCLUDED (Abschnitt 10)
    encode_status_event_id TEXT,             -- ID des Events/Commands, das encode_status zuletzt geändert hat
    encode_detail     TEXT,                  -- Grund bei SKIPPED/FAILED
    warnings          TEXT,                  -- JSON, z. B. verworfene Untertitel
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);
CREATE INDEX idx_videos_sha256 ON videos(sha256_original);
CREATE INDEX idx_videos_status ON videos(status);
CREATE INDEX idx_videos_encode_status ON videos(encode_status);

CREATE TABLE vpdq_frames (
    video_id      INTEGER NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    frame_number  INTEGER NOT NULL,
    timestamp_s   REAL    NOT NULL,
    quality       INTEGER NOT NULL,
    pdq_hash      BLOB    NOT NULL,          -- 32 Byte
    PRIMARY KEY (video_id, frame_number)
) WITHOUT ROWID;

CREATE TABLE duplicates (
    id                INTEGER PRIMARY KEY,
    video_id          INTEGER NOT NULL REFERENCES videos(id),  -- neue Datei
    existing_id       INTEGER NOT NULL REFERENCES videos(id),  -- Bestand
    match_type        TEXT NOT NULL,         -- exact | perceptual | partial
    query_match_pct   REAL,
    target_match_pct  REAL,
    new_is_better     INTEGER,               -- 0/1 laut Qualitätsvergleich
    comparison        TEXT,                  -- JSON mit Einzelkriterien
    thresholds        TEXT,                  -- JSON: verwendete Schwellwerte
    status            TEXT NOT NULL,         -- OPEN | REPLACED | DISCARDED | NOT_DUPLICATE
    resolved_by       TEXT,
    resolved_at       TEXT
);

CREATE TABLE duplicate_exceptions (          -- als „kein Duplikat“ markierte Paare
    video_a  INTEGER NOT NULL REFERENCES videos(id),
    video_b  INTEGER NOT NULL REFERENCES videos(id),
    PRIMARY KEY (video_a, video_b)
);

CREATE TABLE rejects (
    id            INTEGER PRIMARY KEY,
    video_id      INTEGER REFERENCES videos(id),  -- NULL, wenn nie ingestiert
    file_path     TEXT NOT NULL,
    reason_code   TEXT NOT NULL,
    reason_detail TEXT,
    service       TEXT NOT NULL,
    event_id      TEXT REFERENCES events(id),
    created_at    TEXT NOT NULL,
    resolved      TEXT                       -- NULL | RETRIED | DELETED
);

CREATE TABLE artists (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,        -- Anzeige- und Ordnername
    match_key   TEXT NOT NULL UNIQUE,        -- normalisiert: klein, ohne Akzente, NFC
    source      TEXT NOT NULL,               -- separator | import | manual
    created_at  TEXT NOT NULL
);

CREATE TABLE artist_aliases (
    alias_key   TEXT PRIMARY KEY,            -- normalisiert wie match_key
    artist_id   INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE
);

CREATE TABLE sort_info (
    video_id    INTEGER PRIMARY KEY REFERENCES videos(id) ON DELETE CASCADE,
    artist_id   INTEGER REFERENCES artists(id),   -- NULL bei _Unsortiert
    title       TEXT NOT NULL,
    rule        TEXT NOT NULL,               -- separator | artist_list | parent_folder | manual | unorganized
    suggested_artist_id INTEGER REFERENCES artists(id)  -- Vorschlag beim Nachsortieren
);

CREATE TABLE trash (
    id            INTEGER PRIMARY KEY,
    video_id      INTEGER REFERENCES videos(id),
    path          TEXT NOT NULL,             -- relativ zu storage_root
    kind          TEXT NOT NULL,             -- original | replaced | discarded_duplicate | reject
    size_bytes    INTEGER NOT NULL,
    added_at      TEXT NOT NULL,
    purged_at     TEXT,                      -- NULL = noch im Papierkorb
    restored_at   TEXT,
    trash_ulid    TEXT                       -- ULID des Sorters; Commands vp.trash.restore/purge adressieren Einträge darüber (Migration 2)
);
CREATE UNIQUE INDEX idx_trash_ulid ON trash(trash_ulid);

-- Verlauf der Konfiguration über die Settings-API (#15); NATS-KV hält nur 64 Revisionen
-- ohne Benutzer und Kommentar. `revision` ist die KV-Revision (globale Stream-Sequenz).
CREATE TABLE config_revisions (
    key           TEXT    NOT NULL,
    revision      INTEGER NOT NULL CHECK (revision >= 1),
    value         TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL,
    updated_by    TEXT,
    comment       TEXT,
    operation     TEXT    NOT NULL CHECK (operation IN ('put', 'restore')),
    restored_from INTEGER,
    PRIMARY KEY (key, revision)
);

-- Weitergeleitete Anwendungs-Logs (v0.8, Migration 7); keine Projektion, `rebuild` lässt sie unberührt
CREATE TABLE logs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         TEXT    NOT NULL,         -- Zeit des Senders, RFC 3339 UTC, Millisekunden
    received   TEXT    NOT NULL,         -- Zeit der Speicherung im Catalog
    service    TEXT    NOT NULL,
    instance   TEXT    NOT NULL,         -- '<service>@<host>'
    level      INTEGER NOT NULL,         -- 1=ERROR 2=WARN 3=INFO 4=DEBUG 5=TRACE
    target     TEXT    NOT NULL,
    message    TEXT    NOT NULL,
    fields     TEXT    NOT NULL,         -- JSON-Objekt mit skalaren Werten
    video_ulid TEXT                      -- Video-ULID (= videos.correlation_id), sonst NULL
);
CREATE INDEX idx_logs_ts ON logs(ts);
CREATE INDEX idx_logs_service ON logs(service, ts);
CREATE INDEX idx_logs_instance ON logs(instance, ts);
CREATE INDEX idx_logs_video ON logs(video_ulid, ts) WHERE video_ulid IS NOT NULL;
```

Der Block beschreibt das Endschema nach allen Migrationen; die einzelnen Schritte liegen in `crates/catalog/src/db/migrations/`, und der Test `schema_matches_design_doc` gleicht beides ab.

**Optionales Encoding (v0.7, 6.8):** Die Migration 6 hat folgende Spalten ergänzt (im Block oben enthalten).

- `videos.encode_status TEXT NOT NULL DEFAULT 'NONE'` – `NONE | QUEUED | ENCODING | DONE | SKIPPED | FAILED | EXCLUDED` (10); der Index `idx_videos_encode_status` dient den Filtern der UI.
- `videos.encode_status_event_id TEXT` – Event/Command, das `encode_status` zuletzt geändert hat (Gegenstück zu `status_event_id`, für Retry und Watchdog).
- `videos.encode_detail TEXT` – Grund bei `SKIPPED`/`FAILED`.
- Die Spalten `container` … `bit_depth` und `size_bytes` beschreiben ab v0.7 immer die **aktuelle Bibliotheksdatei** (nach Remux bzw. nach dem Einsetzen der kodierten Fassung); `encode_*` bleiben `NULL`, solange das Video nicht kodiert ist. Die eingesparte Größe ergibt sich aus `src_size_bytes − size_bytes`.
- Migration: Bestehende Zeilen mit `encode_profile` bekommen `DONE`, alle anderen `NONE`.

Die `src_*`-Werte der Tabelle `videos` stammen aus `vp.video.probed`. Die Berechnungsregeln für beste Audiospur und Video-Bitrate liegen gemeinsam in `vp_common::probe` (siehe #234), damit Analyzer, Encoder und Catalog gleich rechnen. Ältere Zeilen bleiben `NULL`, bis ein Rebuild läuft (`vp-catalog rebuild`). Eine eigene JSON-Spalte mit der vollständigen Probe wurde bewusst nicht gewählt: Einzelspalten passen zu den übrigen `src_*`-Feldern und sind filterbar, die vollständige Probe liegt ohnehin im Event-Log.

### 8.3 Datenmenge

`vpdq_frames` ist die größte Tabelle (5–9 Mio. Zeilen bei 10.000 Videos, je nach Frame-Ausdünnung). Mit 32-Byte-BLOBs und `WITHOUT ROWID` bleibt die Datei im Bereich weniger GB und ist für SQLite unproblematisch. `events` wächst mit etwa 10–15 Einträgen pro Video (ohne Fortschritts-Events), also rund 150.000 Zeilen bei 10.000 Videos.

**Messung (Issue #5):** 1 Mio. `vpdq_frames`-Zeilen belegen 59 MiB (≈ 62 Byte pro Zeile inkl. B-Baum), eingefügt in ≈ 1,2 s (Release-Build, 4 vCPUs, eine Transaktion je Video). Hochgerechnet ergeben 9 Mio. Zeilen ≈ 530 MiB, 18 Mio. ≈ 1,1 GiB. Details in `crates/catalog/README.md`.

**Logs (#370):** `logs` hält höchstens `logs.max_rows` Einträge (Standard 200.000) der letzten `logs.retention_days` Tage (Standard 14). Ein Eintrag belegt mit Indizes grob 0,5 KB, die Tabelle also bei den Standardwerten etwa 100 MB; sie liegt in `catalog.db` und damit auch in der täglichen Sicherung. Der Catalog schreibt die empfangenen Batches gebündelt (höchstens alle 500 ms eine Transaktion, spätestens bei 2.000 Einträgen) über den einzigen Writer. Seine eigenen Logs laufen wie die aller Services über `vp.log.batch.catalog` zu ihm zurück; damit daraus keine Rückkopplung entsteht, loggt der Pfad je Batch nichts unterhalb von `warn`, und Warnungen sind auf eine je Fehlerart und Minute gedrosselt. Logs sind keine Projektion: `vp-catalog rebuild` und `replay` lassen die Tabelle unberührt."

## 9. Web-UI

| Bereich | Inhalt |
|---|---|
| **Dashboard** | Warteschlangen je Stufe (Sortierung und Encoding getrennt), laufende Encodes mit Fortschritt und Restzeit, Durchsatz, eingesparter Speicher, mögliche Einsparung (unkodierte Videos, die die Regeln treffen), Fehlerquote |
| **Services** | alle Instanzen mit Heartbeat, Host, Version, Build-Commit (Link auf GitHub; Abweichungen vom Commit des Catalog sind markiert, #367), Fähigkeiten, Auslastung; Pausieren und Fortsetzen je Service |
| **Videos** | Suche und Filter über alle Metadaten (auch Größe, Codec, Bitrate, `encode_status`); die Standardansicht blendet verworfene, abgewiesene und ersetzte Videos (`DISCARDED`, `REJECTED`, `REPLACED`; ihre Dateien liegen im Papierkorb oder sind gelöscht) aus, ein Schalter und der Statusfilter blenden sie wieder ein, die Zeilen bleiben im Katalog; Detailseite mit **Zeitleiste aller Events** dieses Videos; einzeln oder für die Auswahl „Kodieren“, „Nicht kodieren“, „Wieder zulassen“, „Erneut versuchen“ (6.8) |
| **Duplikate** | offene Fälle, Vorschaubilder beider Videos (Thumbnails an den übereinstimmenden Stellen), Qualitätsvergleich, Match-Werte, Aktionen aus 5.8 |
| **Rejects** | Liste mit Grund und Detail, „Erneut versuchen“, „In den Papierkorb“ |
| **Unsortiert** | Videos ohne erkannten Künstler; manuell zuordnen, Titel korrigieren, Vorschläge aus dem Nachsortieren bestätigen |
| **Künstler** | Künstlerliste mit Aliassen und Buchstabengruppe; anlegen, umbenennen, zusammenführen; Vorlauf vor dem Erstbestand prüfen (7.2) |
| **Papierkorb** | alle Einträge mit Art, Größe und Datum; Gesamtgröße; Wiederherstellen; einzeln oder alle endgültig löschen (mit Bestätigung) |
| **Einstellungen** | Schwellwerte der Duplikaterkennung, Encode-Regeln mit Vorschau auf den Bestand (6.8), Encoder-Profile, Sortierregeln mit Live-Test an Beispielnamen, Remux, Ordner; Versionsverlauf mit Wiederherstellen |
| **Event-Log** | durchsuchbar nach Typ, Service, Zeitraum, Video |
| **Logs** | Anwendungs-Logs aller Services; Filter Service, Instanz, Level ab, Zeitraum, Text, Video; Live-Modus pausierbar, höchstens 1000 Zeilen im Browser; Video-IDs verlinkt; aus Services und Video-Detail erreichbar |

- Technik: SPA in TypeScript (z. B. SvelteKit oder React) gegen die Catalog-API; Live-Updates per WebSocket. Die gebaute UI sind statische Dateien, die der Catalog (Rust/axum) mit ausliefert; ein eigener Container ist nicht nötig.
- **Logs (#370):** `GET /logs` liefert die weitergeleiteten Anwendungs-Logs (4.3), neueste zuerst, mit den Filtern `service` (mehrfach), `instance`, `level` (Mindestschwere), `from`/`to`, `q` (Text in Nachricht und Feldern), `video_id`, `correlation_id`. Der Cursor ist ein Keyset über Zeit und ID statt eines Offsets, weil laufend Einträge hinzukommen und aufgeräumt werden; es gibt deshalb kein `total`. Jeder Eintrag trägt neben der Video-ULID (`correlation_id`) die INTEGER-ID `video_id` des Videos (für den Link `/videos/{id}`), falls es bekannt ist. Der WebSocket-Kanal `logs` (#376) stellt neue Einträge live zu: dieselben Filter ohne `from`/`to`, kein Nachholen (dafür `GET /logs`), bei Rückstand eine Nachricht `logs_dropped` mit der Zahl der übersprungenen Einträge. Die UI zeigt sie im Bereich „Logs“ (#371).
- **API-Vertrag:** REST-Endpunkte in [`docs/api/openapi.yaml`](api/openapi.yaml), Live-Stream in [`docs/api/websocket.md`](api/websocket.md); die Zuordnung UI-Bereich → Endpunkte steht in [`docs/api/README.md`](api/README.md).
- **Ein Benutzer:** ein lokaler Account mit Passwort; die UI kann Dateien endgültig löschen, darum ist eine Anmeldung trotzdem Pflicht. Aktionen werden mit diesem Benutzer im Event-Log vermerkt.
- **Zugriff:** Die Anwendung lauscht nur im lokalen Netz. Ein späterer Zugriff von außen läuft über ein VPN auf Netzwerkebene; die Anwendung braucht dafür nichts Eigenes und wird nie direkt ins Internet freigegeben.

## 10. Zustandsmaschine eines Videos

Ab v0.7 hat jedes Video zwei Zustände: den **Video-Status** (wo steht das Video in der Pipeline) und den **Encode-Status** (optionales Encoding, erst ab `STORED`/`UNORGANIZED`).

```
Video-Status:
DISCOVERED → INGESTED → PROBED → HASH_QUEUED → HASHED ─┬─→ SORT_QUEUED ─┬─→ STORED
                                                       │                └─→ UNORGANIZED
                                                       └─→ DUPLICATE ─┬─ (übernehmen) → SORT_QUEUED
                                                                      ├─ (verwerfen)  → DISCARDED
                                                                      └─ (kein Dup.)  → SORT_QUEUED
         jede Stufe bis zur Ablage ──Fehler──→ REJECTED     UNORGANIZED ──(zugeordnet)──→ STORED     STORED → REPLACED

Encode-Status (nur bei STORED/UNORGANIZED):
NONE ──(Regel oder „Kodieren“: encode.scheduled)──→ QUEUED → ENCODING ─┬─→ DONE      (library.reencoded applied)
  │                                                                     ├─→ SKIPPED   (encode.skipped, library.reencoded discarded)
  └──(„Nicht kodieren“)──→ EXCLUDED ──(„Wieder zulassen“)──→ NONE       └─→ FAILED    (encode/verify.failed, will_retry: false)
                                                       FAILED, SKIPPED, DONE ──(„Kodieren“/Retry)──→ QUEUED
```

- **Alte Event-Folgen (bis v0.6):** `HASHED → ENCODE_QUEUED → ENCODING → VERIFIED → STORED/UNORGANIZED` bleibt im Catalog für den Rebuild gültig; Videos, die so abgelegt wurden, bekommen `encode_status` `DONE`. Neue Videos durchlaufen `ENCODE_QUEUED`/`ENCODING`/`VERIFIED` nicht mehr. Vor dem Umstieg wird die Pipeline leergefahren (14, Umbau v0.7).
- **`SORT_QUEUED`:** gesetzt durch `vp.sort.requested` (liegt in `VP_EVENTS`). Hängt ein Video dort, gilt die Hängend-Erkennung wie für andere Zwischenzustände.
- **Fehler beim Encoding** machen ein Video ab v0.7 **nicht** mehr `REJECTED`; die Bibliotheksdatei bleibt gültig, nur `encode_status` wird `FAILED`. Die folgenden Absätze beschreiben den Ablauf ab v0.7; der Ablauf bis v0.6 steht jeweils als kurzer Hinweis für den Rebuild dabei.

- Der Catalog leitet den Status ausschließlich aus Events ab.
- **`HASH_QUEUED` im Betrieb:** `vp.hash.requested` liegt in `VP_HASH` und erreicht den Catalog nicht. `HASH_QUEUED` wird daher nicht erreicht; `vp.video.hashed` führt aus `PROBED` (bzw. `HASH_QUEUED`) nach `HASHED`. Der Analyzer sendet `hash.requested` unmittelbar nach `video.probed`, deshalb bedeutet `PROBED` im Betrieb „in der Hash-Queue“; für die Hängend-Erkennung übernimmt `PROBED` die Einstellungen von `HASH_QUEUED`. 
- **Encode-Status im Betrieb:** `vp.encode.requested.<profil>` liegt in `VP_ENCODE` und erreicht den Catalog nicht. `encode_status` `QUEUED` setzt der Catalog stattdessen bei `vp.encode.scheduled` (Auslöser siehe 6.8) und bei `vp.job.retry` mit `stage: encode` (aus `FAILED`, oder mit `orphaned: true` auch aus `ENCODING`/`QUEUED`); der Analyzer sendet `encode.requested` jeweils unmittelbar danach. `vp.encode.started` ist nur aus `QUEUED`/`ENCODING` gültig, echte Fehlübergänge warnen weiter. Andere `vp.job.retry`-Fälle ändern den Status nicht und warnen nicht. Bis v0.6 setzte der Catalog `ENCODE_QUEUED` bei `vp.video.unique`, `vp.duplicate.resolve` (`replace`/`not_duplicate`) und `vp.job.retry` (aus `REJECTED`); für den Rebuild (`vp-catalog rebuild`) gilt davon nur noch `vp.job.retry` (siehe 4.3).
- **Hängende Jobs:** Steht ein Video länger als eine einstellbare Zeit ohne Event in einem Zwischenzustand (`PROBED`, `HASH_QUEUED`, `SORT_QUEUED` usw.), markiert die UI es; ein Klick löst `vp.job.retry` aus. Verwaiste Encodes (`encode_status` `ENCODING`) wiederholt ein Watchdog im Catalog automatisch (#269), Einstellungen unter `stuck_jobs.watchdog` (`enabled`, `encoding_liveness_s`, `max_auto_retries`, `interval_s`; Details siehe „Verwaiste Encodes“ unten).
- **Verwaiste Encodes (#269):** Ursache ist ein Encoder, der zwischen `encode.started` und dem Abschluss-Event wegfällt (Absturz, abgelaufene Lease, abgeschalteter Host): `encode_status` bleibt `ENCODING`, kein Event löst das je auf. Der Watchdog im Catalog prüft alle `interval_s` Sekunden nur `encode_status` `ENCODING` (nicht `QUEUED`: Warteschlangen, pausierte oder abgeschaltete Encoder sind dort normal). Ein Video gilt als verwaist, wenn (1) sein letztes Event älter als `encoding_liveness_s` ist, (2) seit `encoding_liveness_s` kein `vp.encode.progress` dafür eingegangen ist und (3) der Catalog selbst mindestens so lange läuft (Fortschritt liegt nur im Speicher). Dann sendet er `vp.job.retry` (`stage: encode`, `orphaned: true`, `requested_by: watchdog`) und wiederholt das frühestens nach `encoding_liveness_s`. Dasselbe Kriterium setzt `orphaned` beim manuellen Wiederholen über `POST /videos/{id}/jobs/retry`. Der Analyzer führt die Wiederholung aus (Plan im Marker, idempotent je Command-ID) und zählt die automatischen Wiederholungen seit dem letzten manuellen Retry; nach `max_auto_retries` meldet er `vp.encode.failed` (`will_retry: false`, `service: analyzer`, Ursache in `detail`; bis v0.6 `vp.video.rejected` mit `ENCODE_FAILED`), `encode_status` wird `FAILED`, das Video ist dann per UI wiederholbar und bekommt ein neues Kontingent. **Schutz vor Doppel-Encodes:** Der Encoder prüft vor dem Start `last_event_id` im Marker `work/<id>/ingest.json` (bleibt laut 6.8 bestehen); ist sie größer als die ID der Anfrage (ULID), ersetzt eine neuere Anfrage diese, und er bestätigt sie ohne Events. Fehlender oder unlesbarer Marker heißt „weitermachen“. Läuft der Job doch lokal (Fehlalarm), beendet ein `orphaned`-Retry ihn wie einen Nutzer-Abbruch (`encode.failed` `CANCELLED`, keine Neuzustellung), damit nur die neue Anfrage läuft. `encoding_liveness_s` (Standard 900) muss größer sein als die längste Phase des Encoders ohne Fortschrittsmeldung.
- **Fehlgeschlagene Encodes wiederholen:** `vp.job.retry` mit `stage: encode` für ein Video mit `encode_status` `FAILED` beantwortet der Analyzer: Er sendet `vp.encode.scheduled` (`reason: retry`) und `vp.encode.requested.<profil>` (optional mit `profile` aus dem Command) mit dem aktuellen Bibliothekspfad und `source_sha256`; der Catalog setzt beim `vp.job.retry` `encode_status` auf `QUEUED`. Der Analyzer akzeptiert dafür `FAILED` oder `QUEUED` mit `encode_status_event_id` = ID des Retry-Commands (Feld aus `vp.catalog.video.get`, egal ob Catalog-Projektion oder Statusabfrage zuerst lief); ohne dieses Command wartende Videos (`QUEUED`/`ENCODING`) bleiben Sache des Encoders. Der Encoder bleibt zustandslos; laufende Jobs bricht er wie bisher ab (Neuzustellung). Lehnt der Analyzer den Retry dauerhaft ab (kein Bibliothekspfad, Original fehlt, unbekanntes Profil), meldet er `vp.encode.failed` (`will_retry: false`, `service: analyzer`, Ursache in `detail`); `encode_status` bleibt bzw. wird `FAILED` statt `QUEUED` ohne Job. Kann der Analyzer ein `replace`/`not_duplicate` nicht ausführen, meldet er weiterhin `vp.video.rejected` (das Video ist noch nicht abgelegt). Ein zweites `duplicate.resolve` (`AlreadyResolved`) sowie `discard`/`defer` bleiben ohne Event. Bis v0.6 antwortete der Analyzer so auf `REJECTED`-Videos (Reject des Encoders) und setzte sie auf `ENCODE_QUEUED`; die offenen Rejects wurden `RETRIED`.
- **Neustart:** Services setzen über ihre dauerhaften JetStream-Consumer dort fort, wo sie aufgehört haben. Jeder Schritt ist idempotent; Arbeitsdateien werden bei Wiederholung verworfen und neu erzeugt.

## 11. Deployment

- **Build-Commit (#365, #367):** Alle Images (und `macos-app/scripts/build-app.sh` für die Mac-App) bekommen den Commit über das Build-Arg bzw. die Umgebungsvariable `VP_GIT_COMMIT`; er steht im Heartbeat (`commit`), im Image-Label `org.opencontainers.image.revision` und beim Catalog zusätzlich in `GET /health`.
- Ein Container-Image pro Service, Multi-Arch (`linux/amd64`, `linux/arm64`). Rust-Services als statisch gelinkte Binärdatei in einem minimalen Image plus FFmpeg, wo nötig.
- **Images-CI (#413, #416):** Standard ist der self-hosted Runner (amd64); beim manuellen Start wählbar (`self-hosted`/`github`), für Push/Tags per Variable `IMAGES_RUNNER` umstellbar; Details in `deploy/README.md`.
- **Mac Mini:** Encoder und Hash-Worker (Python, eingebettete Laufzeit) laufen nativ als Kindprozesse der Menüleisten-App (11.2); Verbindung zu NATS auf dem NAS; NAS-Freigabe per SMB vom Nutzer eingehängt (siehe 3.3). Die launchd-Dienste bleiben nur als veralteter Fallback unter `deploy/macos/legacy/` (11.2).

### 11.1 NAS mit TrueNAS Scale

**Container:** TrueNAS Scale betreibt Apps mit Docker. Die Pipeline wird als **Custom App per YAML** (Docker Compose) installiert. Ein Stack enthält NATS, Catalog (mit Web-UI), Analyzer, Hash-Worker, Matcher, Sorter und optional einen QSV-Encoder. Die Compose-Datei liegt im Repository unter `/deploy`.

```yaml
services:
  hash-worker:
    image: ghcr.io/<projekt>/hash-service:latest
    command: ["worker"]
    devices:
      - /dev/dri/renderD128:/dev/dri/renderD128   # Quick Sync für die Dekodierung
    group_add: ["<GID der render-Gruppe>"]
    volumes:
      - /mnt/<pool>/videos:/data
    deploy:
      resources:
        limits: { memory: 512M, cpus: "3" }
  matcher:
    image: ghcr.io/<projekt>/hash-service:latest
    command: ["matcher"]
    volumes:
      - /mnt/<pool>/apps/vp/matcher:/state          # Index-Snapshot
    deploy:
      resources:
        limits: { memory: 1536M }
  # analyzer, sorter, catalog, nats … analog
```

- **Quick Sync im Container:** `/dev/dri` muss auf dem Host vorhanden sein (in der Shell `ls /dev/dri` prüfen). Im Container braucht der Prozess Zugriff auf `renderD128`, also die passende Gruppe per `group_add`. Danach mit `vainfo` im Container prüfen, ob HEVC- und AV1-Dekodierung gemeldet werden. Das ist der erste Test in M2. Klappt es nicht, dekodiert der Hash-Worker in Software; der Mac-Worker gleicht das beim Erstbestand aus.
- **Datasets:**
  - `videos`: **ein einziges Dataset** für `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected`, `trash` (atomare Verschiebungen, 3.2). Per SMB für den Mac freigegeben. Große `recordsize` (z. B. 1M) passt zu großen Videodateien.
  - `apps/vp`: `catalog.db`, NATS-Daten, Index-Snapshot. Am besten auf SSD, falls vorhanden. Für SQLite eine kleine `recordsize` (z. B. 16K).
  - ZFS-Snapshots von `apps/vp` ergänzen das tägliche SQLite-Backup.
- **Berechtigungen:** Die Container laufen mit einer festen UID/GID, die auf beiden Datasets Schreibrechte hat. Der SMB-Benutzer des Mac bekommt dieselben Rechte auf `videos`, damit Dateien, die der Mac schreibt, für die Container lesbar bleiben.
- **RAM und ZFS-Cache:** ZFS nutzt freien RAM als Lesecache (ARC) und gibt ihn bei Bedarf wieder frei. Bei nur 8 GB kann das unter Last trotzdem knapp werden. Darum:
  - feste Memory-Limits für alle Container (Matcher 1,5 GB – ob der Index damit auskommt, hängt vom Index-Typ ab, siehe 5.4 und #29 –, Hash-Worker 512 MB, Rust-Services je 128–256 MB, NATS 256 MB),
  - Speicherverbrauch in M7 unter Volllast beobachten,
  - nur wenn Container durch Speichermangel beendet werden: den ARC über ein Init-Skript begrenzen (`zfs_arc_max`, z. B. auf 3 GB).
- **Updates:** TrueNAS-Updates können den Kernel und damit die GPU-Treiber ändern. Nach jedem Update den Quick-Sync-Test (`vainfo`) wiederholen.
- **Netzwerk:** NATS mit Benutzer/Token und TLS; NATS und Web-UI nur im lokalen Netz erreichbar; Zugriff von außen ausschließlich über VPN.
- **Versionierung:** Event-Schemas versioniert (`version`-Feld); Services akzeptieren mindestens die aktuelle und die vorherige Version.
- **Backups:** `catalog.db` per SQLite-Online-Backup täglich, NATS-Datenverzeichnis, Konfigurations-Bucket.

### 11.2 Mac-App (Menüleiste)

Eine native Menüleisten-App ersetzt die launchd-Dienste auf dem Mac Mini. Sie macht sichtbar, ob und was im Hintergrund läuft, und bündelt alle Einstellungen in einer UI. Code: `macos-app/`.

**Leitlinien:**
- Native **SwiftUI**-App in der **Menüleiste** (`MenuBarExtra`, Stil `.window`, kein Dock-Icon, `LSUIElement = YES`). Zielplattform macOS 14+, Apple Silicon.
- Encoder (`vp-encoder`) und Hash-Worker (`vp-hash-service worker`) laufen **nur als Kindprozesse der App** und nur, solange sie läuft. Kein launchd-Dienst, nichts unsichtbar im Hintergrund.
- Der gesamte Code liegt in `macos-app/` und vermischt sich nicht mit `crates/`, `python/`, `web/`.
- **Vollständig gebündelt:** `vp-encoder`, `SvtAv1EncApp`, `ffmpeg`/`ffprobe` und eine eingebettete Python-Laufzeit mit `hash-service` liegen im `.app`-Bundle.
- Die **SMB-Freigabe hängt der Nutzer selbst ein**; die App prüft nur, ob `storage_root` erreichbar ist, und zeigt den Zustand.
- Verbindung zur Pipeline wie bisher ausschließlich über NATS auf dem NAS (TLS, Benutzer `encoder` bzw. `hash-worker`). Die Instanzen erscheinen über `vp.service.heartbeat` in der Service-Registry des Catalog (`crates/catalog/src/live/services.rs`) und in der Web-UI; es gibt keine neuen Subjects.

**Architektur:** Die App ist Supervisor für zwei Kindprozesse. Einstellungen werden als `VP_*`-Umgebungsvariablen an die Kindprozesse übergeben (die Abbildung ist eine reine Funktion im Core-Modul, #278). Passwörter liegen nur im Schlüsselbund und gelangen ausschließlich über die Umgebung des Kindprozesses an diesen. Das Swift-Package trennt ein UI-freies Core-Modul (`VideoPipelineCore`, testbar auch unter Linux), das App-Target (`VideoPipeline`) und die Tests. Ein Swift Package statt Xcode-Projekt, weil es ohne GUI mit `swift build`/`swift test` baut und reviewbar bleibt; das `.app`-Bundle setzt `macos-app/scripts/build-app.sh` zusammen.

**Einstellungen und Umgebung (#278):** Die Einstellungen (`AppSettings`) liegen als JSON in `UserDefaults` (Schlüssel `settings.v1`); der Typ hat kein Passwortfeld. Passwörter liegen nur im Schlüsselbund (Login-Schlüsselbund, Dienst `com.tree4free.videopipeline.nats`, Konto = Dienstrolle `encoder`/`hash-worker`), werden nur beim Start eines Kindprozesses gelesen, ausschließlich über dessen Umgebung (`VP_NATS_PASSWORD`) übergeben und nie geloggt oder in Dateien geschrieben (bei `kill -9` der App bleiben sie nur in der Umgebung des Kindprozesses, für denselben Nutzer per `ps eww` sichtbar – wie zuvor bei `vp.env`). Die Abbildung Einstellungen → Umgebung ist die reine Funktion `ChildEnvironment.make` im Core-Modul; von der App-Umgebung werden nur `HOME`, `USER`, `LOGNAME`, `TMPDIR`, `LANG` übernommen, `PATH` enthält das gebündelte `bin/` und die System-Pfade (kein Homebrew).

| Variable | Encoder | Hash-Worker | Quelle |
|---|---|---|---|
| `VP_NATS_URL`, `VP_INSTANCE`, `VP_LOG_FORMAT=json` | ja | ja | Einstellungen |
| `VP_NATS_CA_FILE`, `VP_STORAGE_ROOT` | wenn gesetzt | wenn gesetzt | Einstellungen |
| `VP_NATS_USER`, `VP_NATS_PASSWORD` | ja (nur zusammen) | ja (nur zusammen) | Einstellungen, Schlüsselbund |
| `RUST_LOG`, `VP_WORKDIR`, `VP_FFMPEG`, `VP_FFPROBE`, `VP_SVTAV1` | ja | – | Log-Level, Einstellungen, Bundle bzw. Override |
| `VP_LOG_FORWARD_LEVEL` | nein (Standard `info`) | nein (Standard `info`, #369) | Mindestlevel der über NATS weitergeleiteten Logs (4.3); die App setzt die Variable nicht |
| `VP_XAV` | nur mit Override | – | Override |
| `VP_LOG_LEVEL` | – | ja | Log-Level |

Bewusst nicht gesetzt: `VP_HEARTBEAT_INTERVAL_S`, `VP_NATS_CONNECT_TIMEOUT_S` (Defaults), `VP_DEV_FAULTS`, `VP_STATE_DIR`, `VP_MATCHER_*` (nur NAS), `VP_LOG_FORWARD_LEVEL` (Standard `info`), `VP_GIT_COMMIT` (nur Build-Zeit, von `build-app.sh` exportiert, #367). `VP_EXIT_WITH_PARENT` setzt der Supervisor (#279). Ein Test gleicht die im Code gelesenen `VP_*`-Variablen mit der Liste in `ChildEnvironment` ab.

**Einstellungsfenster (#287):** Ein SwiftUI-`Settings`-Fenster, geöffnet über „Settings…“ im Menüleistenfenster (die App wird vorher aktiviert, sonst öffnet es sich bei `LSUIElement` hinter anderen Fenstern). Es bearbeitet einen Entwurf der `AppSettings`; erst „Save“ schreibt in `UserDefaults`, „Revert“ verwirft. Validierungsfehler des Core-Validators stehen als rote Zeile direkt unter dem jeweiligen Feld; Speichern bleibt auch bei Fehlern möglich, der Start eines Dienstes wird dagegen blockiert (#279, `SettingsModel.startBlockers(for:)`). Passwortfelder zeigen nie einen gespeicherten Wert: leer = gespeichertes Passwort behalten, nicht leer = beim Speichern im Schlüsselbund ersetzen; „Remove“ löscht es. Neue Passwörter liegen nur im Speicher des Fensters bis zum Speichern. Die Prüfknöpfe laufen außerhalb des Main-Actors mit Zeitlimit: „Check NATS“ öffnet nur eine TCP-Verbindung, liest die `INFO`-Zeile (Servername, Version, `tls_required`) und prüft, ob die CA-Datei mindestens ein gültiges X.509-Zertifikat enthält; es gibt weder TLS-Handshake noch Login. „Check storage“ prüft, ob `storage_root` ein lesbares Verzeichnis ist, ohne bei einem hängenden SMB-Mount die Oberfläche zu blockieren.

**Live-Status (#283):** Das Fenster zeigt je Dienst die Heartbeat-Aktualität („last heartbeat 5 s ago“), den Status samt `status_detail` (`running`, `paused` = „Paused via web UI“, `degraded`), beim Encoder die laufenden Jobs mit Fortschritt und ETA und beim Hasher aktive Jobs und die Zahl der gehashten Videos seit dem Start. Quelle ist die Status-Pipe der Kindprozesse (`VP_STATUS_PIPE`, #303): Die App legt je Start eine FIFO (Modus 0600, im temporären Verzeichnis) an, öffnet das Leseende **vor** dem Spawn und übergibt den Pfad; die Dienste schreiben jedes erfolgreich veröffentlichte Event als eine JSON-Zeile `{"subject", "event"}` (höchstens 16 KiB, bei Überlänge mit `data: null` und `data_omitted`). Der Kern parst die Zeilen (`StatusLine`) und führt sie in einem reinen Reducer (`LiveStatus`) zusammen; der Kanal ist verlustbehaftet, der Reducer toleriert Lücken (der Heartbeat repariert den Zustand, Jobs ohne Update verfallen nach 10 Heartbeat-Intervallen, ein Heartbeat älter als 3 Intervalle gilt als veraltet). Verworfen: ein NATS-Abonnement der App (die Benutzer `encoder`/`hash-worker` dürfen `vp.service.heartbeat` und `vp.encode.progress` nicht abonnieren; ein dritter Benutzer samt Passwort und Swift-NATS-Client mit eigener CA wäre nötig) und die Catalog-REST-API (Catalog-URL und Login, nichts sichtbar bei ausgefallenem Catalog). Einschränkung: „registriert“ heißt „der Dienst hat seinen Heartbeat erfolgreich veröffentlicht“, nicht „der Catalog hat ihn empfangen“; maßgeblich dafür bleibt die Service-Ansicht der Web-UI. Pause und Resume bleiben in der Web-UI; die App zeigt nur „Paused via web UI“.

**Lebenszyklus:**
- Start/Stopp pro Dienst in der UI: Start = Prozess starten, Stopp = SIGTERM, nach einer Frist SIGKILL.
- Rust-Dienste beenden sich nach SIGTERM spätestens nach 20 s, auch ohne NATS; ein zweites SIGTERM beendet sofort (#299). Die SIGKILL-Frist des Supervisors sollte daher ≥ 20 s sein.
- Beenden der App stoppt beide Dienste geordnet.
- Stürzt die App ab (auch `kill -9`), beenden sich die Kindprozesse selbst über `VP_EXIT_WITH_PARENT=1` (#277); JetStream stellt nicht bestätigte Jobs neu zu.
- **Supervisor (#279, `VideoPipelineCore/Supervisor`):** ein reiner Zustandsautomat (`SupervisorMachine`) pro Dienst mit den Zuständen gestoppt, startet, läuft, stoppt, Fehler (mit Neustart nach Backoff) und Fehler (manuell starten). Ein Prozess zählt nach 3 s als „läuft“. **Absturz:** automatischer Neustart mit Backoff 2/4/8/16/32 s, höchstens 5 Neustarts in Folge, danach „Fehler – manuell starten“; ein Lauf von mindestens 60 s setzt den Zähler zurück, ein manueller Start ebenfalls. Die Fehlermeldung enthält den Exit-Status und die letzte Ausgabezeile. **Stopp:** SIGTERM an den Dienst, nach der Frist (Encoder 60 s, Hasher 30 s, konfigurierbar) SIGKILL an die ganze Prozessgruppe; die Eskalation ist zwingend, weil ein Dienst bei unerreichbarem NATS beim Beenden hängen kann (#299). Nach jedem Prozessende wird die Gruppe per SIGKILL aufgeräumt (verwaiste `ffmpeg`/`SvtAv1EncApp`). `SupervisorGroup.stopAll` stoppt beide Dienste parallel und kehrt spätestens nach der längsten Frist plus 10 s zurück.
- **Start der Kindprozesse:** direkt per `posix_spawn` (kein Shell- oder Wrapper-Prozess, denn `VP_EXIT_WITH_PARENT` beobachtet die Eltern-PID und diese muss die App sein), in eigener Prozessgruppe, stdin = `/dev/null`, stdout und stderr in einer Pipe, keine weiteren Dateideskriptoren (`POSIX_SPAWN_CLOEXEC_DEFAULT`). Die Umgebung ist die der Einstellungen plus `VP_EXIT_WITH_PARENT=1`; sie wird nie geloggt.
- **Logs:** je Dienst `~/Library/Logs/VideoPipeline/encoder.log` bzw. `hash-worker.log` (Rotation bei 10 MB, 3 alte Dateien) und ein Ringpuffer der letzten 500 Zeilen im Speicher. Zeilen des Dienstes werden unverändert geschrieben (JSON), eigene Zeilen des Supervisors tragen Zeitstempel und `[supervisor]`. Die Oberfläche dazu beschreibt der nächste Punkt.
- **Menüleistenfenster (#300):** je Dienst ein Schalter mit Zustandstext („Stopped“, „Starting…“, „Running“, „Stopping…“, „Error – retrying in N s“, „Error – start manually“) und der letzten Fehlermeldung. Der Schalter ist gesperrt, solange der Dienst stoppt, die App beendet wird oder `startBlockers(for:)` nicht leer ist (dann Hinweis „Settings incomplete“ mit Link zu den Einstellungen; `prepare` wirft zusätzlich als zweite Sperre). Haben sich die Einstellungen seit dem Start geändert, bietet die Zeile „Restart“ an. Das Menüleisten-Symbol zeigt den Gesamtzustand (aus, aktiv, Fehler). „Show Logs…“ öffnet ein Logfenster (Ringpuffer, eine Aktualisierung je Sekunde, „Open in Console“, „Show in Finder“). **Beenden:** Der Quit-Knopf fragt nach, wenn ein Dienst läuft oder einen Neustart erwartet (ein laufender Encode wird abgebrochen und neu zugestellt); Abmelden, Herunterfahren und Neustart des Macs fragen nicht. Danach stoppt `SupervisorGroup.stopAll` beide Dienste (SIGTERM, begrenzte Wartezeit, SIGKILL) und die App beendet sich erst dann (`applicationShouldTerminate` mit `.terminateLater`). **Schalterzustand:** Der gewünschte Zustand je Dienst liegt in `UserDefaults` (`supervisor.desired.<dienst>`), wird nur durch den Schalter geändert (nicht durch Abstürze oder Beenden) und beim Start der App wiederhergestellt, außer `startBlockers(for:)` ist nicht leer.
- **Threading-Regel:** `prepare` läuft auf der Queue des Supervisors und berührt keine `@MainActor`-Objekte; es liest nur eine sperrengeschützte Kopie der Einstellungen und Start-Blocker (`LaunchInputs`) und den Schlüsselbund. Der Main-Thread ruft `ServiceSupervisor.state` und `recentLines()` nie synchron auf (Zustand kommt aus `onChange`, Logzeilen werden im Hintergrund gelesen), sonst droht ein Deadlock zwischen `queue.sync` und `main.sync`. Befehl und Umgebung eines Kindprozesses entstehen nur in der reinen Funktion `launchSpec` (inklusive `VP_EXIT_WITH_PARENT=1`).
- Kein automatischer Start eines versteckten Dienstes; optional „Beim Anmelden starten“ nur für die sichtbare App (siehe unten, #282).
- **Speicher-Check (#282, `StorageMonitor` im Core):** prüft `storage_root` alle 30 s und sofort nach dem Aufwachen (`NSWorkspace.didWakeNotification`, erneut nach 10 s, weil SMB verzögert wieder verbindet) sowie bei geändertem Pfad. Jede Prüfung läuft auf einer Hintergrund-Queue, nie auf Main; nach 5 s ohne Ergebnis gilt „Not responding“ (`timedOut`). Eine hängende Prüfung (ein `stat` auf einem toten SMB-Mount) lässt sich nicht abbrechen; deshalb startet pro Pfad höchstens eine Prüfung gleichzeitig, solange sie nicht zurückgekehrt ist (höchstens ein blockierter Thread je Pfad). Ihr spätes Ergebnis wird danach normal veröffentlicht. Die App hängt nichts ein.
- **Fehlende Freigabe:** blockiert keinen Start. Beide Dienste vertragen eine fehlende Freigabe zur Laufzeit (der Encoder meldet sich `degraded`, #107; der Hash-Worker lässt Aufträge für fehlende Dateien fehlschlagen und bleibt registriert). Die App zeigt die Warnung dauerhaft: eine Zeile im Menüleistenfenster („Storage not reachable – mount the share in Finder“), einen Hinweis an jedem laufenden Dienst und das Warnsymbol im Menüleisten-Icon, solange ein Dienst aktiv ist und der Speicher nicht `ok` ist (Priorität: Fehler, Warnung, aktiv, aus). Es gibt keinen Bestätigungsdialog.
- **Ruhezustand verhindern (#282):** solange mindestens ein Dienst aktiv ist (startet, läuft, stoppt oder wartet nach einem Absturz auf den automatischen Neustart), hält die App eine IOKit-Assertion `PreventUserIdleSystemSleep` mit dem Grund „Video Pipeline: encoder/hasher running“ (sichtbar in `pmset -g assertions`). Der Bildschirm darf weiter schlafen; Deckel schließen oder „Ruhezustand“ im Apple-Menü verhindert die Assertion nicht. Einstellung „Prevent sleep while a service runs“, Standard an, wirkt sofort und liegt als App-Präferenz (`app.preventSleep`) außerhalb von `AppSettings`, damit sie keinen „Restart to apply“-Hinweis auslöst. Beim Beenden wird die Assertion freigegeben.
- **Beim Anmelden starten (#282):** Einstellung „Open at login“ über `SMAppService.mainApp`, Standard aus (nichts ist registriert). Das System ist die Quelle der Wahrheit (kein eigener Speicher); bei `requiresApproval` zeigt die App den Hinweis „Approve in System Settings → General → Login Items“ mit Schaltfläche. Registriert wird nur die sichtbare App, nie ein Hilfsprozess oder `LaunchAgent`. Bei ad hoc signierten Builds kann die Registrierung die App unter `/Applications` und eine erneute Freigabe nach einem Update verlangen.
- **Status-Kanal (#303, `VP_STATUS_PIPE`):** Die Dienste dürfen `vp.service.heartbeat` und `vp.encode.progress` mit ihren NATS-Rechten nicht abonnieren; ein zusätzlicher Lese-Benutzer samt NATS-Client in Swift oder Catalog-Zugangsdaten in der App kämen als neue Zugangsdaten und Abhängigkeiten dazu. Stattdessen legt die App eine FIFO an (0600, privates Temp-Verzeichnis, Leseende vor dem Start geöffnet) und übergibt den absoluten Pfad in `VP_STATUS_PIPE` (`vp-common` und Python-Runtime, ohne die Variable unverändertes Verhalten; ein relativer Pfad ist ein Konfigurationsfehler). Jedes **erfolgreich veröffentlichte** Event (JetStream nach dem PubAck, Core-NATS nach dem Flush, Heartbeats eingeschlossen) wird als eine JSON-Zeile `{"subject": "<NATS-Subject>", "event": <Umschlag wie veröffentlicht>}` hineingeschrieben. Eine Zeile hat höchstens **16 KiB** inklusive `\n` (entspricht dem Standard des `LineSplitter` in der App; beide ändern sich nur gemeinsam); passt der Umschlag nicht, wird `data` durch `null` ersetzt und `"data_omitted": true` ergänzt, passt auch das nicht, entfällt die Zeile. Der Kanal ist **nicht blockierend und verlustbehaftet**: `publish` reiht die Zeile nur in eine begrenzte Warteschlange (256) ein, ein eigener Thread schreibt; ist sie voll, entfällt die Zeile, beim regulären Stop werden noch eingereihte Zeilen bis zu 1 s nachgeschrieben (Rust und Python), danach oder bei hartem Exit können Zeilen verloren gehen, ein Schreibfehler (`EPIPE`, `EBADF`) schaltet den Spiegel mit einer Warnung ab, und fehlt der Leser beim Start (`ENXIO`), läuft der Dienst mit einer Warnung ohne Spiegel. Der Leser der App muss Lücken tolerieren (#283). **FIFO-Pfad statt vererbtem Dateideskriptor:** der Workspace verbietet `unsafe_code`, Rust könnte einen geerbten Deskriptor weder übernehmen noch auf `FD_CLOEXEC` setzen, und ein geerbter Deskriptor gelangte in `ffmpeg`/`SvtAv1EncApp`; eine vom Dienst selbst geöffnete FIFO ist close-on-exec. Gemeinsame Testvektoren: `crates/common/tests/fixtures/status_pipe/vectors.json`.

**Bundle-Layout** (`Resources/bin`, `Resources/licenses` und `Resources/python` sind festgelegt, #280/#281):

```
VideoPipeline.app/Contents/
  Info.plist
  MacOS/VideoPipeline
  Resources/bin/{vp-encoder,SvtAv1EncApp,ffmpeg,ffprobe}
  Resources/python/          # eingebettete Laufzeit (bin/python3, lib/…) mit hash-service
  Resources/licenses/
```

Logs unter `~/Library/Logs/VideoPipeline/`, Arbeitsverzeichnis des Encoders unter `~/Library/Application Support/VideoPipeline/` (lokale Platte).

**Werkzeuge und Lizenzen:** `build-app.sh` baut `vp-encoder` (`cargo build --release -p vp-encoder --target aarch64-apple-darwin`) und ruft `macos-app/scripts/build-tools.sh` auf. Dieses baut `ffmpeg`/`ffprobe` **aus dem Quelltext** als LGPL-2.1+-Build (ohne `--enable-gpl`/`--enable-nonfree`) mit VideoToolbox/AudioToolbox, statisch gelinktem dav1d (AV1-Dekodierung) und libopus sowie `SvtAv1EncApp` über `deploy/macos/build-svtav1-essential.sh` (gleiche Version wie das Docker-Image, `check-versions.sh` prüft das). Gepinnte Quellen samt SHA-256 stehen in `macos-app/scripts/versions.env`; `--disable-autodetect` und ein auf private Abhängigkeiten beschränktes `PKG_CONFIG_LIBDIR` halten Homebrew-Bibliotheken fern, `check-linkage.sh` (`otool -L`) erzwingt, dass nur `/usr/lib` und `/System/Library` gelinkt sind. **Auf dem Mac gibt es kein `libx265`:** das Profil `hevc-x265` steht dort nicht zur Verfügung (der Encoder protokolliert das beim Capability-Check); HEVC läuft über `hevc-videotoolbox`, AV1 über `av1-svt-essential` (Standard). Nicht gebündelt sind außerdem `libsvtav1` in ffmpeg (`av1-svt-mainline`) und `xav`. Alle eingebetteten Binärdateien werden ad hoc signiert, ihre Lizenztexte und `SOURCES.txt` (Quellen, Versionen, ffmpeg-Konfiguration) liegen in `Resources/licenses/`. Wer x265 auf dem Mac will, ändert nur die Configure-Flags (`--enable-gpl --enable-libx265`) und die Lizenztexte; das Bundle wäre dann GPL.

**Eingebettetes Python (#281):** `macos-app/scripts/build-python.sh` entpackt eine relocatable CPython-3.13-Laufzeit (python-build-standalone, `aarch64-apple-darwin`, Version und SHA-256 in `versions.env`) nach `Resources/python/` und installiert `vp-hash-service` samt `pdqhash`; die Umgebung ist bereinigt (`env -i`, nur Systempfade), pdqhash wird ohne Wheel mit Apple clang gebaut, Homebrew wird nie benötigt. Gestartet wird der Worker als `python3 -I -B -u -m hash_service worker` (`LaunchCommand.hasher`): `-I` ignoriert `PYTHON*` und das Nutzer-Site-Verzeichnis, `-B` verhindert `.pyc`-Schreiben ins signierte Bundle (sie entstehen beim Build), das Konsolenskript `vp-hash-service` wird nicht genutzt, weil sein Shebang auf den absoluten Build-Pfad zeigt. **Abweichung vom Extra `hashing`:** `vpdq` und `faiss-cpu` sind nicht im Bundle. Der Worker braucht nur ffmpeg, `pdqhash` und `numpy`; `vpdq` dient nur dem Referenzwerkzeug (`hash_service.reference`) und linkt gegen gemeinsam genutzte libav-Bibliotheken, `faiss-cpu` nur dem Matcher, der auf dem NAS läuft. `hasher-requirements.py` leitet die Liste aus dem Extra ab und schlägt fehl, wenn ein Ausschluss veraltet. Der Worker findet `ffmpeg`/`ffprobe` über `PATH` (`ChildEnvironment` stellt das gebündelte `bin/` voran). Alle `.so`/`.dylib` werden ad hoc signiert; `check-linkage.sh --bundle-root` lässt neben `/usr/lib` und `/System/Library` nur Abhängigkeiten zu, die innerhalb der App liegen, und der CI-Smoke-Test prüft zur Laufzeit per `DYLD_PRINT_LIBRARIES`, dass kein Image von außerhalb geladen wird, und hasht einen Testclip ohne NATS.

**Build und Verteilung:** CI-Job `macos-app` (`.github/workflows/macos-app.yml`, `macos-14`/arm64) führt Lint, Tests und `build-app.sh` aus und lädt die ad-hoc signierte `.app` (`codesign -s -`) als Zip-Artefakt hoch. Kein Apple-Developer-Konto, keine Notarisierung: Gatekeeper setzt die Quarantäne, daher beim ersten Start Rechtsklick → Öffnen oder `xattr -dr com.apple.quarantine VideoPipeline.app`.

**Ablösung von launchd (#284):** Die App löst die launchd-Dienste ab. Die alten Dateien bleiben bis zur Prüfung der App auf einem echten Mac (#286) als veralteter Fallback unter `deploy/macos/legacy/` und werden danach entfernt (#308). Die Migration läuft über `deploy/macos/uninstall-launchd.sh` und die Anleitung in `deploy/macos/README.md`; die App warnt, solange alte Plists existieren. Betrieb ohne Aufsicht heißt: automatische Anmeldung plus „Open at login“; einen Start ohne Anmeldung gibt es nicht.

## 12. Alternativen

| Alternative | Warum (vorerst) nicht |
|---|---|
| HMA als Dienst betreiben | Eigener Dienst und eigene Datenbank parallel zu SQLite; Mehrwert liegt vor allem im Austausch externer Hash-Listen, der hier kein Ziel ist. Die verwendeten Algorithmen stammen trotzdem aus derselben Suite. |
| TMK+PDQF statt vPDQ | Erkennt keine Ausschnitte; Python-Anbindung nur über Drittprojekte |
| Zentraler Orchestrator statt Choreografie | Einfacher zu durchschauen, aber ein zusätzlicher Engpass; der Catalog bietet die Gesamtsicht ohnehin |
| SQLite auf der Netzwerkfreigabe für alle Services | Unzuverlässiges Sperren über NFS/SMB, Gefahr beschädigter Datenbanken |
| Postgres statt SQLite | Wäre für mehrere Schreiber die robustere Wahl; mit einem einzigen Schreiber (Catalog) reicht SQLite. Ein späterer Wechsel betrifft nur den Catalog. |
| Hardware-Encoding als Standard | Deutlich größere Dateien bei gleicher Qualität; widerspricht dem Ziel minimaler Dateigröße |

## 13. Risiken

- **Falsch-positive Duplikate** (Intros, Abspann, Standbilder, ähnliche Serienfolgen) → Qualitätsfilter, Schwellwerte am Testset kalibrieren, Ausnahmeliste, nie automatisch löschen.
- **Encoding-Dauer des Erstbestands** (2.500 h Material, nur der Mac kodiert AV1) → ab v0.7 blockiert sie die Bibliothek nicht mehr, und die Encode-Regeln (6.8) kodieren nur große bzw. ineffiziente Dateien; Benchmark in M4; schnellere Speed-Stufe für den Erstbestand; xav prüfen; die Pipeline läuft über Wochen, darum müssen Neustarts, Updates und Ruhezustand des Mac ohne Datenverlust überstanden werden.
- **Hashing auf dem schwachen NAS** → QSV-Dekodierung; zusätzlicher Hash-Worker auf dem Mac für den Erstbestand.
- **Mehrdeutige Dateinamen** („Künstler Titel“ ohne Trennzeichen) → Künstlerliste, längster Treffer, sonst _Unsortiert; nie raten.
- **SMB-Verbindung** zwischen Mac und NAS (Abbrüche, Ruhezustand, SMB-Signing) → lokale Arbeitskopie, Prüfung der Freigabe vor jedem Job, Durchsatz im Benchmark mitmessen.
- **Unicode in Dateinamen** zwischen macOS und Linux/SMB → NFC-Normalisierung im Sorter.
- **Bibliotheksdatei ändert sich während des Encodings** (Nachsortieren, Künstler umbenannt, Duplikat ersetzt) → Encoder liest über den aktuellen Pfad, der Sorter prüft vor dem Einsetzen `source_sha256` und den aktuellen Pfad (7.6); im Zweifel wird das Ergebnis verworfen, nie die Bibliotheksdatei.
- **Encoder liest über SMB aus der Bibliothek**, während Nutzer dieselben Dateien abspielen → nur lesender Zugriff; das Tauschen per `rename` auf dem NAS stört offene Lese-Handles nicht.
- **Remux ändert die Datei** (neuer SHA-256, `.mp4` statt Originalendung) → nur verlustfreie Fälle (7.5), Prüfung vor der Ablage, Original im Papierkorb; Duplikaterkennung nutzt weiter den SHA-256 und die Hashes des Originals.
- **Event-Schemas** ändern sich mit der Zeit → Versionierung ab Tag eins.
- **RAM des NAS** (8 GB für TrueNAS, ZFS-Cache, FAISS-Index und Services) → Rust statt JVM, feste Memory-Limits, Index-Größe in M3 messen; bei Bedarf Abtastrate senken oder ARC begrenzen.
- **Quick Sync unter TrueNAS** funktioniert nicht immer auf Anhieb im Container (Gerät, Gruppenrechte, Treiber nach Updates) → früher Test in M2; Software-Dekodierung als Rückfallebene.
- **Zwei Sprachen** (Rust und Python) bedeuten zwei Toolchains → gemeinsame JSON-Schemas mit Code-Erzeugung; Python bleibt auf den Hash-Service beschränkt.
- **Mac-App braucht eine angemeldete Sitzung** (nach Stromausfall: automatische Anmeldung, nicht mit FileVault) → in `deploy/macos/README.md` dokumentiert.
- **macOS-Build bisher ungeprüft** (App, Bundle, Anleitung) → Prüfung auf dem Mac Mini in #286.
- **Lizenzen:** PDQ/vPDQ unter eigener Lizenz im ThreatExchange-Repo; x265 ist GPL → vor Weitergabe der Images prüfen. Das Mac-Bundle enthält deshalb nur LGPL-ffmpeg (ohne x265) mit dav1d/opus (BSD) und SVT-AV1-Essential (BSD-3-Clause-Clear + Patentlizenz); Lizenztexte liegen im Bundle (11.2).

## 14. Umsetzungsplan

| Meilenstein | Inhalt |
|---|---|
| **M1 Fundament** | Monorepo, JSON-Schemas mit Code-Erzeugung für Rust und Python, `crates/common`, NATS-Setup, Catalog-Service mit Event-Log und Schema, Custom App auf TrueNAS, Datasets und SMB-Freigabe |
| **M2 Analyzer** | Analyzer (Rust): rekursiver Watcher, Ingest, Probe, Rejects, SHA-256; Hash-Service (Python): Worker mit QSV-Dekodierung (zuerst `vainfo`-Test), Matcher mit FAISS-Index und Snapshot |
| **M3 Kalibrierung** | Testset aufbauen, Schwellwerte messen, Indexgröße und Abfragezeit bei simulierten 10.000–20.000 Videos auf dem N95 messen; Abtastrate und Ausdünnung endgültig festlegen |
| **M4 Encoder** | Profile SVT-AV1-Essential, x265, VideoToolbox; Dekodier-Prüfung; Benchmark auf dem M6: Speed-Stufen, `parallel_jobs`, xav im Vergleich (Geschwindigkeit, Dateigröße, VMAF) |
| **M5 Sorter** | Buchstabengruppen, Namensregeln, Künstlerliste mit Vorlauf, _Unsortiert, Nachsortieren, Kollisionen, Unicode, Papierkorb, Ersetzen-Ablauf |
| **M6 Web-UI** | Dashboard, Services, Videos mit Zeitleiste, Duplikate, Rejects, _Unsortiert, Künstler, Papierkorb, Einstellungen, Anmeldung |
| **M7 Betrieb** | Backups, Fehlertests (Abstürze, Netzunterbrechung, Ruhezustand des Mac), Dokumentation; Start des Erstbestands |
| **Umbau v0.7** | Encoding optional am Ende (6.8, 7.5, 7.6, 10): Schemas zuerst, dann Analyzer, Sorter, Encoder, Catalog, Web-UI, Ende-zu-Ende-Test und Umstiegsanleitung (Pipeline leerfahren, Deploy, `vp-catalog rebuild`). Issues unter #53. Umstiegsanleitung: [`deploy/upgrade-v0.7/README.md`](../deploy/upgrade-v0.7/README.md). |
| **Phase 2** | Download-Service; xav mit Zielqualität, falls eine unterstützte GPU verfügbar wird |

## 15. Testplan

- **Duplikate:** Testset aus eigenen Videos plus Varianten (neu kodiert, skaliert, beschnitten, mit Logo, gekürzt, gespiegelt, andere Framerate). Precision und Recall je Schwellwert messen; Ergebnis legt die Standardwerte fest.
- **Skalierung:** Index mit synthetischen Hashes auf 20 Mio. Frames füllen; Abfragezeit pro Video und RAM messen.
- **Encoding:** je Profil und Maschine Geschwindigkeit, Dateigröße und VMAF an 10–20 repräsentativen Videos.
- **Robustheit:** Jeden Service in jeder Phase beenden; Netzwerk zum Mac trennen; NATS neu starten. Erwartung: kein Datenverlust, keine doppelten Einträge, Wiederaufnahme ohne Eingriff.
- **Inbox:** Dateien in mehreren Unterordner-Ebenen; Ordner, die während des Kopierens entstehen; macOS-Begleitdateien (`._*`, `.DS_Store`) werden ignoriert; leere Unterordner werden aufgeräumt.
- **Dateinamen:** alle drei Namensformen; Titel mit weiteren Bindestrichen; Künstler, deren Name Präfix eines anderen ist („Lena“ / „Lena Muster“); Künstler mit Umlaut, Ziffer oder Sonderzeichen am Anfang (Buchstabengruppe); Sonderzeichen, Umlaute (NFC/NFD), sehr lange Namen, Kollisionen. Vorab mit einer Liste echter Dateinamen aus dem Bestand prüfen, wie viele in _Unsortiert landen würden.
- **Remux (7.5):** je eine Quelle pro Fall (MP4, MKV mit H.264/AAC, MKV mit HEVC, MKV mit ASS-Untertitel, AVI/WMV, MKV mit DTS) → richtige Entscheidung zwischen Remux und Originalcontainer, Dauer und Streams unverändert.
- **Optionales Encoding (6.8, 7.6):** Regeln greifen nur bei den erwarteten Videos; manuelles Kodieren/Ausschließen; Ergebnis größer als Original → Datei bleibt; Video wird während des Encodings umsortiert bzw. ersetzt → Ergebnis wird an den neuen Pfad gesetzt bzw. verworfen; Absturz zwischen den beiden `rename` in 7.6 → Wiederaufnahme ohne Datenverlust.
- **Ende-zu-Ende:** Video ablegen → Zeitleiste in der UI zeigt alle Schritte mit Zeitstempeln und Host; das Video ist nach Sortierung abspielbar, bevor ein Encode beginnt.

## 16. Offene Fragen

Derzeit keine. Weitere Entscheidungen fallen auf Basis der Messungen in M3 (Schwellwerte, Abtastrate) und M4 (Speed-Stufe, `parallel_jobs`, xav).

Geklärt in v0.5: Buchstabengruppen (Telefontastatur plus `0-9`), Ordner `_Unsortiert` neben den Gruppen, Rust als Sprache.
Geklärt in v0.4: Sprachen (Python nur für Hashing), Ordnerstruktur `Gruppe/Künstler/Video.mp4`, Künstlerliste startet leer, Import aus Unterordnern, NAS-Betriebssystem (TrueNAS Scale).
Geklärt in v0.3: Namensschema, Mengengerüst, Originale (Papierkorb), Hardware, Abspielgeräte (AV1), UI-Zugriff (ein Benutzer, VPN außerhalb der Anwendung).

## Quellen

- ThreatExchange-Repository (PDQ, vPDQ, TMK+PDQF, HMA): https://github.com/facebook/ThreatExchange
- vPDQ Python-Paket: https://pypi.org/project/vpdq/
- SVT-AV1-Essential: https://github.com/nekotrix/SVT-AV1-Essential
- xav: https://github.com/emrakyz/xav
- Jellyfin, Hardware-Beschleunigung auf Apple: https://jellyfin.org/docs/general/post-install/transcoding/hardware-acceleration/apple
- Intel, Media Engine Hardware (AV1-Encoding ab Arc): https://www.intel.com/content/www/us/en/docs/oneapi/optimization-guide-gpu/2025-2/media-engine-hardware.html
- HomeTechOps, Mac mini und VideoToolbox im Container: https://hometechops.com/mac/mac-mini-plex-jellyfin-transcoding
- Apple, Vorstellung M6 (Media Engine: AV1 nur Dekodierung): https://www.apple.com/newsroom/2026/08/apple-introduces-m6-and-m5-ultra-for-a-big-leap-in-performance-and-ai-compute/
- Notebookcheck, Intel N95 (Quick Sync, AV1-Dekodierung): https://www.notebookcheck.net/Intel-Processor-N95-CPU-Benchmarks-and-Specs.690317.0.html
- TrueNAS, Custom Apps per YAML: https://www.truenas.com/docs/scale/apps/installcustomappscreens
- Jellyfin auf TrueNAS Scale (Compose-Beispiel mit `/dev/dri`): https://jellyfin.org/docs/general/installation/advanced/truenas
