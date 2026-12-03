-- Migration 7: forwarded application logs (issue #370, design doc 8.2).
-- Not a projection: `vp-catalog rebuild` leaves the table alone. Retention by age and row
-- count is done by `crate::logs` (CatalogConfig.logs).
CREATE TABLE logs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         TEXT    NOT NULL,   -- sender time, RFC 3339 UTC, milliseconds, 'Z'
    received   TEXT    NOT NULL,   -- catalog time of storing
    service    TEXT    NOT NULL,
    instance   TEXT    NOT NULL,   -- '<service>@<host>'
    level      INTEGER NOT NULL,   -- 1=ERROR 2=WARN 3=INFO 4=DEBUG 5=TRACE
    target     TEXT    NOT NULL,
    message    TEXT    NOT NULL,
    fields     TEXT    NOT NULL,   -- JSON object with scalar values
    video_ulid TEXT                -- video ULID (= videos.correlation_id), else NULL
);
CREATE INDEX idx_logs_ts ON logs(ts);
CREATE INDEX idx_logs_service ON logs(service, ts);
CREATE INDEX idx_logs_instance ON logs(instance, ts);
CREATE INDEX idx_logs_video ON logs(video_ulid, ts) WHERE video_ulid IS NOT NULL;
