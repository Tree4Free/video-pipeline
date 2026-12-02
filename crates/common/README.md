# vp-common

Gemeinsame Bausteine aller Rust-Services (Design-Doc 3.4): Event-Umschlag, NATS/JetStream-Anbindung, Config-Watch auf `vp-config`, Heartbeat, Pfad-Mapping (`storage_root`), Logging.

## Service-Laufzeit (`runtime`, `heartbeat`, `pause`)

Alle Rust-Services starten über `Runtime::start(ServiceInfo, RuntimeArgs)` und enden mit
`run_until_shutdown()`. Ablauf: NATS verbinden → Streams sicherstellen (`CreateOnly`, Catalog:
`CreateOrUpdate`) → `storage_root` prüfen → SIGTERM/SIGINT auf `shutdown` abbilden →
Heartbeat und Pause/Resume-Consumer starten. Beim Beenden geht ein letzter Heartbeat mit
`stopping` raus, danach wird die Verbindung geleert.

**Shutdown (#299):** Jeder NATS-abhängige Schritt ist zeitlich begrenzt, damit der Prozess auch
ohne erreichbaren Server endet: letzter Heartbeat 2 s, Task-Joins je 5 s, finaler Flush 2 s,
Flush nach Core-Publish 5 s (`Publisher::with_flush_timeout`). Übersprungene Schritte werden als
Warnung geloggt. Als letzte Instanz beendet eine harte Frist von 20 s nach dem ersten
SIGTERM/SIGINT (oder Wegfall des Elternprozesses) den Prozess mit Exit-Code 1; ein zweites
Signal beendet sofort. Ein sauberer Shutdown endet mit Exit-Code 0.

| Variable | Bedeutung | Default |
|---|---|---|
| `VP_NATS_URL` | NATS-Server | `nats://127.0.0.1:4222` |
| `VP_NATS_USER`, `VP_NATS_PASSWORD` | Zugangsdaten (nur zusammen) | – |
| `VP_NATS_CA_FILE` | CA-Zertifikat für `tls://` | – |
| `VP_STORAGE_ROOT` | Wurzel der Medienablage | – |
| `VP_INSTANCE` | Host-Teil des Instanznamens `<service>@<host>` | `HOSTNAME`, `/etc/hostname` |
| `VP_HEARTBEAT_INTERVAL_S` | Heartbeat-Abstand | `10` |
| `VP_EXIT_WITH_PARENT` | Bei `1`/`true`: geordneter Shutdown (wie SIGTERM), sobald der Elternprozess endet (Mac-App, Design-Doc 11.2). Prüfung der Eltern-PID jede Sekunde; der Elternprozess muss den Dienst direkt (oder per `exec`) starten. Start mit PPID 1 → sofortiger Shutdown. Ungültige Werte brechen den Start ab | aus |

**Heartbeat:** Status-Priorität `stopping` > `starting` > `paused` > `degraded` > `running`.
`status_detail` nur bei `degraded` (`Runtime::health().set_degraded(Some(grund))`),
`load.active_jobs` zählt `Runtime::job_guard()`.

**Pause/Resume:** `vp.service.pause`/`vp.service.resume` gelten für die Instanz, wenn `service`
passt und `instance` fehlt oder `<service>@<host>` entspricht. Das Command setzt den Status und
löst sofort einen Heartbeat aus. Consumer, die `run_consumer_gated` mit `Runtime::pause_gate()`
nutzen, beginnen während der Pause keine neuen Nachrichten; laufende Handler werden beendet.
**Die Pause gilt nur zur Laufzeit** – nach einem Neustart läuft die Instanz wieder.
