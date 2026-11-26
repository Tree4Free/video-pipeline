-- Migration 2: ULID des Sorters für Papierkorb-Einträge (Commands vp.trash.restore/purge
-- adressieren Einträge darüber). Befüllt von der Projektion aus `vp.trash.added`.
ALTER TABLE trash ADD COLUMN trash_ulid TEXT;
CREATE UNIQUE INDEX idx_trash_ulid ON trash(trash_ulid);
