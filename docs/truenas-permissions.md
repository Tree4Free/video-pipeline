# Dateiberechtigungen auf TrueNAS Scale

Diese Anleitung fasst zusammen, welche Rechte die Video-Pipeline auf TrueNAS Scale braucht, warum, und wie Sie sie einrichten und prüfen. Sie ergänzt die Installationsschritte in [`deploy/truenas/README.md`](../deploy/truenas/README.md) (Abschnitte 2–4) und im [Betriebshandbuch, Abschnitt 2](operations.md#2-installation-nas-truenas-scale). Grundlage ist Design-Doc [3.2](design-doc.md#32-gemeinsamer-speicher), [3.3](design-doc.md#33-zugriff-des-mac-mini-per-smb) und 11.1.

> **Stand:** Die hier beschriebenen Einstellungen sind noch nicht vollständig auf echter TrueNAS-Hardware geprüft (#96).

## Inhalt

1. [Überblick: Wer greift worauf zu?](#1-überblick-wer-greift-worauf-zu)
2. [Grundregeln](#2-grundregeln)
3. [Datasets anlegen](#3-datasets-anlegen)
4. [Benutzer und Gruppen](#4-benutzer-und-gruppen)
5. [Rechte auf dem Dataset `videos`](#5-rechte-auf-dem-dataset-videos)
6. [SMB-Freigabe für den Mac](#6-smb-freigabe-für-den-mac)
7. [Rechte auf dem Dataset `apps/vp`](#7-rechte-auf-dem-dataset-appsvp)
8. [GPU-Zugriff (`/dev/dri`)](#8-gpu-zugriff-devdri)
9. [Was `storage-init` automatisch erledigt](#9-was-storage-init-automatisch-erledigt)
10. [Prüfen](#10-prüfen)
11. [Fehlerbehebung](#11-fehlerbehebung)
12. [Checkliste](#12-checkliste)

## 1. Überblick: Wer greift worauf zu?

Alle Container laufen als **UID/GID 568:568**, das ist der eingebaute TrueNAS-Benutzer bzw. die Gruppe `apps`. Nur der Einmal-Dienst `storage-init` läuft als root.

| Wer | Identität | Pfad (Host) | Zugriff | Wozu |
|---|---|---|---|---|
| `storage-init` | `0:0` (root) | `videos`, `apps/vp` | lesen/schreiben, `chown`/`chmod` | Ordner anlegen, Besitz setzen, Inbox reparieren |
| `analyzer` | `568:568` | `videos` (`/data`) | lesen/schreiben | `inbox/` → `work/`, `duplicates/`, `rejected/` verschieben |
| `sorter` | `568:568` | `videos` (`/data`) | lesen/schreiben | `work/`/`staging/` → `library/`, `trash/` |
| `catalog` | `568:568` | `videos` (`/data`), `apps/vp/catalog` | lesen/schreiben | Papierkorb leeren (`vp.trash.purge`), `catalog.db`, Backups |
| `hash-worker` | `568:568` + Gruppe `render` | `videos` (`/data`, **nur lesen**), `/dev/dri/renderD128` | lesen | Videos dekodieren (Quick Sync) |
| `matcher` | `568:568` | `apps/vp/matcher` | lesen/schreiben | FAISS-Index-Snapshot, Lock-Datei |
| `nats` | `568:568` | `apps/vp/nats`, `apps/vp/tls` | lesen/schreiben bzw. lesen | JetStream-Daten, TLS-Schlüssel |
| `encoder-qsv` (optional) | `568:568` + Gruppe `render` | `videos` (`/data`), `/dev/dri/renderD128` | lesen/schreiben | Encoding auf dem NAS |
| Mac Mini (Encoder, Hash-Worker, Finder) | SMB-Benutzer, Mitglied von `apps` | `videos` per SMB | lesen/schreiben | Dateien in `inbox/` ablegen, Bibliotheksdateien lesen, Encodes nach `staging/<id>/` schreiben |

Daraus folgt das zentrale Problem: **Dateien und Ordner, die der Mac per SMB anlegt, gehören dem SMB-Benutzer**, müssen aber von den Containern (UID 568) verschoben werden können. Das betrifft vor allem `inbox/` (Ablage über den Finder) und `staging/<id>/` (der Encoder legt den Ordner an). Die gemeinsame Gruppe `apps` mit Schreibrecht löst das.

## 2. Grundregeln

- **Ein Dataset für alle Videoordner.** `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected` und `trash` liegen in **einem** ZFS-Dataset ohne Unter-Datasets. Nur so ist jedes Verschieben ein atomares `rename`. `storage-init` bricht ab, wenn ein Ordner auf einem anderen Dateisystem liegt.
- **Schreiben ins Elternverzeichnis zählt.** Für `rename` (Verschieben) braucht ein Prozess Schreib- und Suchrecht (`w`+`x`) auf dem **Quell- und dem Zielordner**, nicht auf der Datei selbst. Ein Unterordner mit Modus `0755`, der dem SMB-Benutzer gehört, blockiert deshalb den Analyzer, auch wenn die Datei darin lesbar ist.
- **Kein Sticky-Bit** (`chmod +t`) auf den Videoordnern: Mit Sticky-Bit darf nur der Besitzer einer Datei sie verschieben.
- **Gruppe `apps` mit Schreibrecht, vererbt.** Neue Dateien und Ordner müssen automatisch zur Gruppe `apps` gehören und gruppenbeschreibbar sein: über setgid-Ordner (`2775`) plus SMB-Masken (POSIX) oder über eine vererbte ACL (NFSv4).
- **Nie `chmod -R 777`** und keine weltlesbaren Schlüssel. Die Gruppe `apps` reicht.

## 3. Datasets anlegen

*Datasets → Add Dataset*:

| Dataset | Zweck | Empfehlung |
|---|---|---|
| `<pool>/videos` | alle Videos (`/data` in den Containern), SMB-Freigabe für den Mac | `recordsize` 1M; Preset **SMB** (ACL-Typ NFSv4) oder **Generic** (POSIX), siehe Abschnitt 5; **keine Unter-Datasets** |
| `<pool>/apps/vp` | `catalog.db`, NATS-Daten, Matcher-Index, TLS | `recordsize` 16K, bevorzugt auf SSD; Preset **Generic**, nicht per SMB freigeben |

Welcher ACL-Typ ein Dataset hat, zeigt die Shell:

```sh
zfs get acltype,aclmode,aclinherit <pool>/videos
```

`acltype=nfsv4` bedeutet NFSv4-ACL (TrueNAS-Standard beim Preset „SMB“), `posix`/`posixacl` bedeutet POSIX-ACL.

## 4. Benutzer und Gruppen

1. **Benutzer `apps` (568) und Gruppe `apps` (568)** sind auf TrueNAS Scale vorhanden; nichts anlegen. Prüfen:

   ```sh
   getent passwd apps   # apps:x:568:568:...
   getent group apps    # apps:x:568:
   ```

2. **SMB-Benutzer für den Mac** anlegen: *Credentials → Local Users → Add*, z. B. `vpmac`, mit Passwort und *Samba Authentication* aktiv. Unter *Auxiliary Groups* die Gruppe **`apps`** eintragen. Ein eigener Benutzer statt `apps` selbst hat den Vorteil, dass das SMB-Passwort nichts mit den Containern zu tun hat.

3. Die UID/GID 568 ist in `custom-app.yml` fest eingetragen und in `compose.yml` über `VP_UID`/`VP_GID` einstellbar. Eine andere ID ist möglich, dann muss sie überall in dieser Anleitung statt 568 bzw. `apps` stehen. Empfehlung: bei 568 bleiben.

## 5. Rechte auf dem Dataset `videos`

Ziel: `apps:apps` ist Besitzer der Ordner aus Design-Doc 3.2, Modus `2775`, und alles, was neu entsteht (auch per SMB), ist für die Gruppe `apps` beschreibbar. Die Ordner selbst legt `storage-init` an (Abschnitt 9). Je nach ACL-Typ wird die Vererbung unterschiedlich eingerichtet; nur **eine** der beiden Varianten verwenden.

### 5.1 NFSv4-ACL (Preset „SMB“, TrueNAS-Standard)

1. *Datasets → `videos` → Permissions → Edit*.
2. **Owner** `apps`, **Owner Group** `apps` (jeweils *Apply User/Group*).
3. ACL-Einträge (Typ *Allow*, Flags *Inherit*, also Dateien und Ordner erben):

   | Wer | Rechte |
   |---|---|
   | `owner@` | Full Control |
   | `group@` | Modify |
   | Group `apps` | Modify |
   | `everyone@` | keine (Eintrag entfernen) oder Read |

4. **Apply permissions recursively** und *Apply permissions to child datasets* (sollte es keine geben) anhaken, speichern.
5. Bei NFSv4 ändert `storage-init` die Modusbits bewusst nicht, sondern setzt nur die Gruppe; die ACL ist maßgeblich. `chmod` kann bei `aclmode=restricted` scheitern, das ist hier erwartet.

### 5.2 POSIX-ACL (Preset „Generic“)

1. Besitz und Modus setzt `storage-init`. Wer vorab selbst setzen will:

   ```sh
   chown -R apps:apps /mnt/<pool>/videos
   find /mnt/<pool>/videos -type d -exec chmod 2775 {} +
   find /mnt/<pool>/videos -type f -exec chmod 0664 {} +
   ```

2. Standard-ACL, damit neue Ordner und Dateien gruppenbeschreibbar angelegt werden:

   ```sh
   setfacl -R -m g:apps:rwX /mnt/<pool>/videos
   setfacl -R -d -m g:apps:rwx /mnt/<pool>/videos
   ```

   Das Image von `storage-init` (`alpine:3.22`) enthält `setfacl` nicht; der Befehl muss deshalb einmalig in der TrueNAS-Shell laufen.

3. Zusätzlich die SMB-Masken aus Abschnitt 6 setzen.

### 5.3 Kein Sticky-Bit

```sh
find /mnt/<pool>/videos -maxdepth 2 -type d -perm -1000 -exec chmod -t {} +
```

## 6. SMB-Freigabe für den Mac

*Shares → SMB → Add*:

- **Path:** `/mnt/<pool>/videos` (die ganze Wurzel, nicht nur `inbox/`: der Encoder liest `library/` und schreibt nach `staging/`).
- **Purpose:** „Default share“.
- **Zugriff:** nur der SMB-Benutzer aus Abschnitt 4 (bzw. die Gruppe `apps`); kein Gastzugang.

Je nach ACL-Typ:

| ACL-Typ | Auxiliary Parameters der Freigabe |
|---|---|
| NFSv4 | keine zusätzlichen Masken; die vererbte ACL aus 5.1 regelt alles |
| POSIX | `force group = apps`<br>`create mask = 0664`<br>`directory mask = 2775` |

Einfachste Alternative für beide Typen: `force user = apps` (und `force group = apps`). Dann gehört alles, was der Mac schreibt, direkt UID 568. Nachteil: Wer per SMB geschrieben hat, ist auf dem NAS nicht mehr erkennbar.

Weitere SMB-Hinweise (Signing, Apple-Erweiterungen, Unicode) stehen in [`deploy/truenas/README.md`, Abschnitt 4](../deploy/truenas/README.md#4-smb-freigabe-für-den-mac).

## 7. Rechte auf dem Dataset `apps/vp`

Unterordner und Besitz:

| Ordner | Besitzer | Modus | Verwendet von |
|---|---|---|---|
| `nats/` | `568:568` | `0750` oder `0755` | NATS (JetStream-Daten) |
| `catalog/`, `catalog/backups/` | `568:568` | `0750` oder `0755` | Catalog (`catalog.db`, tägliches Backup) |
| `matcher/` | `568:568` | `0750` oder `0755` | Matcher (Index-Snapshot, `matcher.lock`) |
| `nats-config/` (nur klassische Variante) | root | `0755` | NATS-Konfiguration, nur gelesen |
| `tls/` (nur klassische Variante) | root, Gruppe `568` | `0750` | Zertifikate, nur gelesen |

- **Schnellstart (`custom-app.yml`):** `storage-init` legt `nats`, `catalog`, `catalog/backups` und `matcher` an und setzt `568:568`. Nichts weiter zu tun.
- **Klassische Variante (`compose.yml`):**

  ```sh
  mkdir -p /mnt/<pool>/apps/vp/{nats,nats-config,catalog,catalog/backups,matcher,tls}
  chown -R 568:568 /mnt/<pool>/apps/vp/{nats,catalog,matcher}
  ```

- **TLS-Schlüssel:** `server-key.pem` muss für NATS (568) lesbar sein, aber **nie weltlesbar**:

  ```sh
  chown root:568 /mnt/<pool>/apps/vp/tls/server-key.pem
  chmod 0640 /mnt/<pool>/apps/vp/tls/server-key.pem
  chmod 0644 /mnt/<pool>/apps/vp/tls/{ca.pem,server.pem}
  ```

- `apps/vp` **nicht** per SMB freigeben. Nach einem Restore aus einem Snapshot oder Backup den Besitz wieder auf `568:568` setzen ([`backup.md`](backup.md)).

## 8. GPU-Zugriff (`/dev/dri`)

`hash-worker` (und optional `encoder-qsv`) bekommen `/dev/dri/renderD128` durchgereicht und treten zusätzlich der Gruppe `render` bei (`group_add`). Deren GID unterscheidet sich je nach System:

```sh
ls -l /dev/dri                    # renderD128 muss existieren, Gruppe render, Modus crw-rw----
stat -c %g /dev/dri/renderD128    # GID -> render-gid (custom-app.yml) bzw. VP_RENDER_GID (vp.env)
```

Nach TrueNAS-Updates kann sich die GID ändern; dann den Wert anpassen ([`deploy/truenas/README.md`, Abschnitt 10](../deploy/truenas/README.md#10-nach-truenas-updates)). Ohne passende GID fällt der Hash-Worker auf Software-Dekodierung zurück.

## 9. Was `storage-init` automatisch erledigt

Der Dienst `storage-init` ([`init-storage.sh`](../deploy/truenas/init-storage.sh)) läuft bei jedem Start der App einmal als root, bevor die anderen Dienste starten:

1. Legt die Ordner aus Design-Doc 3.2 unter `/data` an (`inbox`, `work`, `staging`, `duplicates`, `rejected`, `trash`, `library` mit `abc` … `0-9` und `_Unsortiert`).
2. Prüft, dass alle auf demselben Dateisystem liegen; sonst Abbruch.
3. Setzt Besitz `568:568` und Modus `2775` auf genau diese Ordner (nicht rekursiv).
4. **Repariert `inbox/`:** Vorhandene Einträge, denen Gruppe `apps` oder Gruppenschreibrecht fehlt, bekommen Gruppe 568 sowie `g+rwx`+setgid (Ordner) bzw. `g+rw` (Dateien). Auf NFSv4-Datasets nur die Gruppe, keine Modusbits. Begrenzt auf 120 s (`VP_INBOX_REPAIR_TIMEOUT`), abschaltbar mit `VP_INBOX_REPAIR=off`. Der Besitzer bleibt, nichts wird gelöscht oder verschoben.
5. Versucht auf POSIX-Datasets eine Standard-ACL auf `inbox/` (nur wenn `setfacl` vorhanden ist, im ausgelieferten Image nicht).
6. Nur `custom-app.yml`: legt `apps/vp/{nats,catalog,catalog/backups,matcher}` an und setzt `568:568`.

**Grenzen:** Die Reparatur wirkt nur beim Start und nur unter `inbox/`. Was danach per SMB entsteht – auch Ordner unter `staging/` –, ist nur dann für die Container verschiebbar, wenn ACL bzw. SMB-Masken aus den Abschnitten 5 und 6 stimmen. Details: [`deploy/truenas/README.md`, „Inbox-Reparatur beim Start“](../deploy/truenas/README.md#inbox-reparatur-beim-start-storage-init).

## 10. Prüfen

In der TrueNAS-Shell (*System → Shell*):

```sh
# Besitz und Modus der Wurzelordner: apps apps, drwxrwsr-x
ls -ld /mnt/<pool>/videos /mnt/<pool>/videos/*
ls -ln /mnt/<pool>/apps/vp

# ACL anzeigen
nfs4xdr_getfacl /mnt/<pool>/videos/inbox   # NFSv4
getfacl /mnt/<pool>/videos/inbox           # POSIX

# Schreibtest als Container-Benutzer
sudo -u apps sh -c 'd=/mnt/<pool>/videos/inbox/.permtest && mkdir "$d" && touch "$d/f" && mv "$d/f" /mnt/<pool>/videos/work/.permtest-f && rm /mnt/<pool>/videos/work/.permtest-f && rmdir "$d"' && echo ok
```

Vom Mac aus (nach dem Einhängen, siehe [`deploy/macos/README.md`](../deploy/macos/README.md)):

```sh
mkdir "$VP_STORAGE_ROOT/inbox/permtest" && touch "$VP_STORAGE_ROOT/inbox/permtest/a.txt"
```

Danach auf dem NAS:

```sh
ls -ln /mnt/<pool>/videos/inbox/permtest
```

Erwartet: Gruppe `568`, Ordner `drwxrwsr-x` (POSIX) bzw. ACL mit `apps` *Modify* (NFSv4). Steht dort `drwxr-xr-x` mit fremder Gruppe, greift die Vererbung nicht (Abschnitte 5 und 6). Den Testordner anschließend am Mac wieder entfernen.

Im laufenden Betrieb meldet der Analyzer Rechteprobleme selbst: Log `inbox ingest blocked by file permissions` (Feld `hint` nennt die wahrscheinliche Ursache) und Status `degraded` mit Grund `inbox_permission` in der Dienstliste der Web-UI.

## 11. Fehlerbehebung

| Symptom | Ursache | Abhilfe |
|---|---|---|
| `storage-init` bricht ab: „anderen Dateisystem“ | Unter-Dataset oder fremder Mount in `videos` | Ein Dataset ohne Unter-Datasets verwenden (Abschnitt 3) |
| `permission denied` unter `/data` | Besitz, Modus oder ACL falsch | `apps:apps`, `2775`, Gruppe `apps` mit Schreibrecht (Abschnitt 5) |
| `Operation not permitted (os error 1)`, `degraded: inbox_permission` | vom Mac angelegter Unterordner gehört dem SMB-Benutzer, Modus `0755` | ACL-Vererbung bzw. SMB-Masken einrichten (5, 6); bestehende Ordner: `chgrp -R apps` + `chmod -R g+rwX` auf `inbox/` (POSIX) bzw. ACL rekursiv anwenden (NFSv4); oder App neu starten (Reparatur). Kein Neustart der Dienste nötig, der Analyzer versucht es nach spätestens 10 Minuten erneut |
| Dateien direkt in `inbox/` gehen durch, in Unterordnern nicht | wie oben | wie oben |
| Sorter kann Encode aus `staging/<id>/` nicht übernehmen | Ordner vom Mac-Encoder ohne Gruppenschreibrecht angelegt | Vererbung/SMB-Masken prüfen (5, 6); bestehende Ordner: `chgrp -R apps` + `chmod -R g+rwX` auf `staging/` |
| `init-storage: inbox: Reparatur unvollständig` | NFSv4 mit `aclmode=restricted`, sehr große Inbox, fremder Mount | ACL in der UI setzen (5.1), `VP_INBOX_REPAIR_TIMEOUT` erhöhen |
| Mac kann nicht schreiben | SMB-Benutzer nicht in `apps`, ACL ohne `apps` | Abschnitt 4 und 5 |
| Catalog/NATS/Matcher starten nicht, „permission denied“ auf `/var/lib/…` oder `/state` | `apps/vp`-Unterordner gehören nicht 568 (z. B. nach Restore) | `chown -R 568:568 /mnt/<pool>/apps/vp/{nats,catalog,matcher}` |
| NATS startet nicht, TLS-Schlüssel nicht lesbar | `server-key.pem` nicht für 568 lesbar | `chown root:568`, `chmod 0640` (Abschnitt 7) |
| `vainfo` ohne Profile, Hash-Worker langsam | falsche `render`-GID | Abschnitt 8 |

Weitere Fehlerbilder: [`deploy/truenas/README.md`, Abschnitt 13](../deploy/truenas/README.md#13-fehlerbehebung) und [Betriebshandbuch, Abschnitt 8](operations.md#8-fehlerbehebung).

## 12. Checkliste

- [ ] `<pool>/videos` ist **ein** Dataset ohne Unter-Datasets; `<pool>/apps/vp` angelegt
- [ ] ACL-Typ von `videos` bekannt (`zfs get acltype`)
- [ ] SMB-Benutzer für den Mac angelegt, Mitglied der Gruppe `apps`
- [ ] `videos`: Besitzer `apps:apps`; NFSv4: `apps` *Modify* mit Vererbung, rekursiv angewendet – oder POSIX: Standard-ACL `g:apps:rwx`
- [ ] SMB-Freigabe auf `/mnt/<pool>/videos`; bei POSIX `force group = apps`, `create mask = 0664`, `directory mask = 2775`
- [ ] kein Sticky-Bit auf den Videoordnern
- [ ] `apps/vp/{nats,catalog,matcher}` gehören `568:568`; `tls/server-key.pem` `root:568` `0640`
- [ ] `render-gid` bzw. `VP_RENDER_GID` = `stat -c %g /dev/dri/renderD128`
- [ ] `storage-init` mit Exit-Code 0 beendet, Log ohne Warnungen
- [ ] Schreibtest vom Mac und als `apps` erfolgreich (Abschnitt 10)
