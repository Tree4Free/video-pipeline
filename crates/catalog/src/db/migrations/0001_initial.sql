-- Migration 1: Ausgangsschema, wörtlich aus docs/design-doc.md Abschnitt 8.2.
-- Ein Test (db::migrations::tests::schema_matches_design_doc) prüft, dass beide übereinstimmen.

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
    stored_path       TEXT UNIQUE,
    replaced_by       INTEGER REFERENCES videos(id),
    sha256_original   TEXT NOT NULL,
    sha256_stored     TEXT,
    -- Quelle
    src_container TEXT, src_video_codec TEXT, src_audio_codecs TEXT,
    src_size_bytes INTEGER, src_bitrate INTEGER,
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
    warnings          TEXT,                  -- JSON, z. B. verworfene Untertitel
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);
CREATE INDEX idx_videos_sha256 ON videos(sha256_original);
CREATE INDEX idx_videos_status ON videos(status);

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
    rule        TEXT NOT NULL,               -- separator | artist_list | manual | unorganized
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
    restored_at   TEXT
);
