-- Migration 3: history of the configuration written through the settings API (issue #15).
-- The KV history in NATS is capped (64) and holds neither user nor comment, so the catalog
-- keeps its own log. `revision` is the KV revision (a global stream sequence, not per key).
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
