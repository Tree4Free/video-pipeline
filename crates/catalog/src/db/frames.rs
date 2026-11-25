//! Tabelle `vpdq_frames`: Frame-Hashes je Video (Design-Doc 5.3, 5.4, 8.3).

use rusqlite::{Connection, params};

use super::Result;

/// Länge eines PDQ-Hashes in Byte.
pub const PDQ_HASH_LEN: usize = 32;

/// Ein gehashter Frame.
#[derive(Debug, Clone, PartialEq)]
pub struct VpdqFrame {
    pub frame_number: i64,
    pub timestamp_s: f64,
    pub quality: i64,
    pub pdq_hash: [u8; PDQ_HASH_LEN],
}

/// Ersetzt alle Frames eines Videos durch `frames` (idempotent bei erneutem Hashing).
/// Sollte in einer Transaktion laufen, damit Löschen und Einfügen atomar sind und das
/// Einfügen schnell ist (siehe [`crate::db::Writer::transaction`]).
pub fn replace_for_video(conn: &Connection, video_id: i64, frames: &[VpdqFrame]) -> Result<usize> {
    conn.execute("DELETE FROM vpdq_frames WHERE video_id = ?1", [video_id])?;
    insert_many(conn, video_id, frames)
}

/// Fügt Frames hinzu; ein bereits vorhandener `(video_id, frame_number)` ist ein Fehler.
pub fn insert_many(conn: &Connection, video_id: i64, frames: &[VpdqFrame]) -> Result<usize> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO vpdq_frames (video_id, frame_number, timestamp_s, quality, pdq_hash)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for f in frames {
        stmt.execute(params![
            video_id,
            f.frame_number,
            f.timestamp_s,
            f.quality,
            &f.pdq_hash[..]
        ])?;
    }
    Ok(frames.len())
}

fn read_frame(r: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<VpdqFrame> {
    Ok(VpdqFrame {
        frame_number: r.get(offset)?,
        timestamp_s: r.get(offset + 1)?,
        quality: r.get(offset + 2)?,
        pdq_hash: r.get(offset + 3)?,
    })
}

/// Alle Frames eines Videos, nach Frame-Nummer sortiert.
pub fn for_video(conn: &Connection, video_id: i64) -> Result<Vec<VpdqFrame>> {
    let mut stmt = conn.prepare_cached(
        "SELECT frame_number, timestamp_s, quality, pdq_hash FROM vpdq_frames
         WHERE video_id = ?1 ORDER BY frame_number",
    )?;
    let rows = stmt
        .query_map([video_id], |r| read_frame(r, 0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Durchläuft alle Frames aller Videos in der Reihenfolge `(video_id, frame_number)`,
/// ohne sie gesammelt im Speicher zu halten – für den Indexaufbau im Matcher (8.1).
pub fn for_each(conn: &Connection, mut f: impl FnMut(i64, VpdqFrame)) -> Result<u64> {
    let mut stmt = conn.prepare(
        "SELECT video_id, frame_number, timestamp_s, quality, pdq_hash FROM vpdq_frames
         ORDER BY video_id, frame_number",
    )?;
    let mut rows = stmt.query([])?;
    let mut n = 0;
    while let Some(r) = rows.next()? {
        f(r.get(0)?, read_frame(r, 1)?);
        n += 1;
    }
    Ok(n)
}

pub fn count_for_video(conn: &Connection, video_id: i64) -> Result<u64> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM vpdq_frames WHERE video_id = ?1",
        [video_id],
        |r| r.get(0),
    )?;
    Ok(n as u64)
}

pub fn count_all(conn: &Connection) -> Result<u64> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM vpdq_frames", [], |r| r.get(0))?;
    Ok(n as u64)
}

pub fn delete_for_video(conn: &Connection, video_id: i64) -> Result<usize> {
    Ok(conn.execute("DELETE FROM vpdq_frames WHERE video_id = ?1", [video_id])?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::db::videos::tests::add;

    fn frame(n: i64) -> VpdqFrame {
        let mut hash = [0u8; PDQ_HASH_LEN];
        for (i, b) in hash.iter_mut().enumerate() {
            *b = (n as u8).wrapping_mul(31).wrapping_add(i as u8);
        }
        VpdqFrame {
            frame_number: n,
            timestamp_s: n as f64,
            quality: 80,
            pdq_hash: hash,
        }
    }

    #[test]
    fn insert_read_replace_delete() {
        let conn = testutil::conn();
        let v1 = add(&conn, "c1");
        let v2 = add(&conn, "c2");
        let frames: Vec<_> = (0..5).map(frame).collect();
        assert_eq!(insert_many(&conn, v1, &frames).unwrap(), 5);
        assert!(
            insert_many(&conn, v1, &frames[..1]).is_err(),
            "duplicate PK"
        );
        insert_many(&conn, v2, &frames[..2]).unwrap();

        assert_eq!(for_video(&conn, v1).unwrap(), frames);
        assert_eq!(count_for_video(&conn, v1).unwrap(), 5);
        assert_eq!(count_all(&conn).unwrap(), 7);

        let replacement: Vec<_> = (10..13).map(frame).collect();
        assert_eq!(replace_for_video(&conn, v1, &replacement).unwrap(), 3);
        assert_eq!(for_video(&conn, v1).unwrap(), replacement);

        let mut seen = Vec::new();
        assert_eq!(
            for_each(&conn, |vid, f| seen.push((vid, f.frame_number))).unwrap(),
            5
        );
        assert_eq!(seen, [(v1, 10), (v1, 11), (v1, 12), (v2, 0), (v2, 1)]);

        assert_eq!(delete_for_video(&conn, v1).unwrap(), 3);
        assert_eq!(count_all(&conn).unwrap(), 2);
    }

    #[test]
    fn frames_require_existing_video() {
        let conn = testutil::conn();
        assert!(insert_many(&conn, 42, &[frame(0)]).is_err());
    }

    #[test]
    fn frames_cascade_on_video_delete() {
        let conn = testutil::conn();
        let v = add(&conn, "c1");
        insert_many(&conn, v, &[frame(0), frame(1)]).unwrap();
        conn.execute("DELETE FROM videos WHERE id = ?1", [v])
            .unwrap();
        assert_eq!(count_all(&conn).unwrap(), 0);
    }

    #[test]
    fn wrong_hash_length_is_an_error() {
        let conn = testutil::conn();
        let v = add(&conn, "c1");
        conn.execute(
            "INSERT INTO vpdq_frames VALUES (?1, 0, 0.0, 50, x'0102')",
            [v],
        )
        .unwrap();
        assert!(for_video(&conn, v).is_err());
    }

    /// Akzeptanzkriterium: 1 Mio. Zeilen einfügen, Größe und Zeit dokumentieren.
    ///
    /// Datei-DB mit WAL wie im Betrieb: 1.000 Videos × 1.000 Frames, eine Transaktion
    /// je Video (wie bei `video.hashed`). Läuft auch in CI (Debug-Build ca. 4 s).
    /// Messwerte stehen in `crates/catalog/README.md` und Design-Doc 8.3. Mit Ausgabe:
    /// `cargo test -p vp-catalog --release --lib -- --nocapture one_million_frames`
    #[test]
    fn one_million_frames() {
        const VIDEOS: i64 = 1_000;
        const FRAMES_PER_VIDEO: i64 = 1_000;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let (writer, readers) = crate::db::open(&path, 1).unwrap();

        let frames: Vec<_> = (0..FRAMES_PER_VIDEO).map(frame).collect();
        let frames = std::sync::Arc::new(frames);
        let start = std::time::Instant::now();
        for i in 0..VIDEOS {
            let frames = frames.clone();
            writer
                .call_blocking(move |conn| {
                    let tx = conn.transaction()?;
                    let id = crate::db::videos::insert(
                        &tx,
                        &crate::db::videos::tests::new_video(&format!("corr-{i}")),
                    )?;
                    replace_for_video(&tx, id, &frames)?;
                    tx.commit()?;
                    Ok(())
                })
                .unwrap();
        }
        let insert_time = start.elapsed();

        writer
            .call_blocking(|c| {
                c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
                Ok(())
            })
            .unwrap();
        let size = std::fs::metadata(&path).unwrap().len();

        let start = std::time::Instant::now();
        let n = readers.read_blocking(|c| for_each(c, |_, _| {})).unwrap();
        let scan_time = start.elapsed();

        assert_eq!(n, (VIDEOS * FRAMES_PER_VIDEO) as u64);
        println!(
            "vpdq_frames: {n} rows, insert {:.2?} ({:.0} rows/s), db size {:.1} MiB ({:.1} B/row), full scan {:.2?}",
            insert_time,
            n as f64 / insert_time.as_secs_f64(),
            size as f64 / (1024.0 * 1024.0),
            size as f64 / n as f64,
            scan_time
        );
        writer.shutdown();
    }
}
