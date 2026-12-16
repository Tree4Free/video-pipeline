//! Tabelle `sort_info`: Einsortierung je Video (Design-Doc 7, 8.2).

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::query::{Where, fetch_page};
use super::{Page, PageRequest, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortInfo {
    pub video_id: i64,
    /// `None` bei `_Unsortiert`.
    pub artist_id: Option<i64>,
    pub title: String,
    /// `separator` | `artist_list` | `parent_folder` | `manual` | `unorganized`
    pub rule: String,
    /// Vorschlag beim Nachsortieren.
    pub suggested_artist_id: Option<i64>,
}

const COLUMNS: &str = "video_id, artist_id, title, rule, suggested_artist_id";

fn map_row(r: &Row<'_>) -> rusqlite::Result<SortInfo> {
    Ok(SortInfo {
        video_id: r.get(0)?,
        artist_id: r.get(1)?,
        title: r.get(2)?,
        rule: r.get(3)?,
        suggested_artist_id: r.get(4)?,
    })
}

/// Legt die Einsortierung an oder überschreibt sie.
pub fn upsert(conn: &Connection, s: &SortInfo) -> Result<()> {
    conn.execute(
        "INSERT INTO sort_info (video_id, artist_id, title, rule, suggested_artist_id)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(video_id) DO UPDATE SET
            artist_id = excluded.artist_id,
            title = excluded.title,
            rule = excluded.rule,
            suggested_artist_id = excluded.suggested_artist_id",
        params![
            s.video_id,
            s.artist_id,
            s.title,
            s.rule,
            s.suggested_artist_id
        ],
    )?;
    Ok(())
}

pub fn get(conn: &Connection, video_id: i64) -> Result<Option<SortInfo>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM sort_info WHERE video_id = ?1"),
            [video_id],
            map_row,
        )
        .optional()?)
}

/// Setzt oder entfernt den Vorschlag beim Nachsortieren.
pub fn set_suggestion(conn: &Connection, video_id: i64, suggested: Option<i64>) -> Result<bool> {
    let n = conn.execute(
        "UPDATE sort_info SET suggested_artist_id = ?2 WHERE video_id = ?1",
        params![video_id, suggested],
    )?;
    Ok(n == 1)
}

/// Videos, für die dieser Künstler vorgeschlagen ist (aufsteigend).
pub fn video_ids_suggesting(conn: &Connection, artist_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT video_id FROM sort_info WHERE suggested_artist_id = ?1 ORDER BY video_id",
    )?;
    let ids = stmt
        .query_map([artist_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

pub fn delete(conn: &Connection, video_id: i64) -> Result<bool> {
    Ok(conn.execute("DELETE FROM sort_info WHERE video_id = ?1", [video_id])? == 1)
}

/// `rule` of videos filed manually without an artist (`no_artist_dir`). They have no
/// `artist_id` but are not unsorted.
pub const NO_ARTIST_RULE: &str = "no_artist";

#[derive(Debug, Clone, Default)]
pub struct SortInfoFilter {
    /// Nur Videos ohne Künstler (`_Unsortiert`), ohne die bewusst ohne Künstler abgelegten.
    pub unorganized_only: bool,
    /// Nur Einträge mit Vorschlag.
    pub with_suggestion_only: bool,
    /// Nur Einträge ohne Vorschlag.
    pub without_suggestion_only: bool,
    /// Nur Einträge, für die dieser Künstler vorgeschlagen ist.
    pub suggested_artist_id: Option<i64>,
    pub artist_id: Option<i64>,
    /// Teilstring im Titel (ohne Beachtung der Groß-/Kleinschreibung, ASCII).
    pub title_like: Option<String>,
}

/// Seitenweise Liste, nach Video-ID.
pub fn list(
    conn: &Connection,
    filter: &SortInfoFilter,
    page: PageRequest,
) -> Result<Page<SortInfo>> {
    let mut w = Where::default();
    if filter.unorganized_only {
        w.raw("artist_id IS NULL AND rule <> 'no_artist'", []);
    }
    if filter.with_suggestion_only {
        w.raw("suggested_artist_id IS NOT NULL", []);
    }
    if filter.without_suggestion_only {
        w.raw("suggested_artist_id IS NULL", []);
    }
    if let Some(a) = filter.suggested_artist_id {
        w.eq("suggested_artist_id", a);
    }
    if let Some(a) = filter.artist_id {
        w.eq("artist_id", a);
    }
    if let Some(q) = &filter.title_like {
        w.contains_any(&["title"], q);
    }
    fetch_page(
        conn,
        "sort_info",
        COLUMNS,
        &w,
        "video_id ASC",
        page,
        map_row,
    )
}

/// Offene Vorschläge, gruppiert nach Künstler (nach Künstlername, Video-IDs aufsteigend).
/// Nur Videos ohne Künstler zählen (`_Unsortiert`).
pub fn suggestion_groups(conn: &Connection) -> Result<Vec<(i64, Vec<i64>)>> {
    let mut stmt = conn.prepare(
        "SELECT s.suggested_artist_id, s.video_id
           FROM sort_info s JOIN artists a ON a.id = s.suggested_artist_id
          WHERE s.artist_id IS NULL AND s.rule <> 'no_artist'
          ORDER BY a.name, a.id, s.video_id",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut groups: Vec<(i64, Vec<i64>)> = Vec::new();
    for (artist, video) in rows {
        match groups.last_mut() {
            Some((a, ids)) if *a == artist => ids.push(video),
            _ => groups.push((artist, vec![video])),
        }
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::artists::{self, tests::new_artist};
    use crate::db::testutil;
    use crate::db::videos::{self, VideoFilter, tests::add};

    #[test]
    fn upsert_get_suggest_delete_list() {
        let conn = testutil::conn();
        let a = artists::insert(&conn, &new_artist("Alpha")).unwrap();
        let v1 = add(&conn, "v1");
        let v2 = add(&conn, "v2");

        let mut s1 = SortInfo {
            video_id: v1,
            artist_id: None,
            title: "Song".into(),
            rule: "unorganized".into(),
            suggested_artist_id: None,
        };
        upsert(&conn, &s1).unwrap();
        upsert(
            &conn,
            &SortInfo {
                video_id: v2,
                artist_id: Some(a),
                title: "Other".into(),
                rule: "separator".into(),
                suggested_artist_id: None,
            },
        )
        .unwrap();
        assert_eq!(get(&conn, v1).unwrap().unwrap(), s1);

        assert!(set_suggestion(&conn, v1, Some(a)).unwrap());
        assert!(!set_suggestion(&conn, 999, Some(a)).unwrap());

        let ids = |f: SortInfoFilter| -> Vec<i64> {
            list(&conn, &f, PageRequest::default())
                .unwrap()
                .items
                .into_iter()
                .map(|s| s.video_id)
                .collect()
        };
        assert_eq!(ids(SortInfoFilter::default()), [v1, v2]);
        assert_eq!(
            ids(SortInfoFilter {
                unorganized_only: true,
                ..Default::default()
            }),
            [v1]
        );
        assert_eq!(
            ids(SortInfoFilter {
                with_suggestion_only: true,
                ..Default::default()
            }),
            [v1]
        );
        assert_eq!(
            ids(SortInfoFilter {
                artist_id: Some(a),
                ..Default::default()
            }),
            [v2]
        );

        assert_eq!(
            ids(SortInfoFilter {
                without_suggestion_only: true,
                ..Default::default()
            }),
            [v2]
        );
        assert_eq!(
            ids(SortInfoFilter {
                suggested_artist_id: Some(a),
                ..Default::default()
            }),
            [v1]
        );
        assert_eq!(
            ids(SortInfoFilter {
                title_like: Some("SON".into()),
                ..Default::default()
            }),
            [v1]
        );
        assert_eq!(
            ids(SortInfoFilter {
                title_like: Some("%".into()),
                ..Default::default()
            }),
            Vec::<i64>::new()
        );
        assert_eq!(suggestion_groups(&conn).unwrap(), [(a, vec![v1])]);

        // Videofilter nach Künstler nutzt sort_info.
        let by_artist = videos::list(
            &conn,
            &VideoFilter {
                artist_id: Some(a),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .unwrap();
        assert_eq!(by_artist.items.len(), 1);
        assert_eq!(by_artist.items[0].id, v2);

        // Manuelle Zuordnung überschreibt.
        s1.artist_id = Some(a);
        s1.rule = "manual".into();
        s1.suggested_artist_id = None;
        upsert(&conn, &s1).unwrap();
        assert_eq!(get(&conn, v1).unwrap().unwrap(), s1);

        assert!(delete(&conn, v1).unwrap());
        assert!(!delete(&conn, v1).unwrap());
        assert!(get(&conn, v1).unwrap().is_none());
    }

    #[test]
    fn foreign_keys_and_cascade() {
        let conn = testutil::conn();
        let v = add(&conn, "v1");
        let bad = SortInfo {
            video_id: v,
            artist_id: Some(999),
            title: "x".into(),
            rule: "manual".into(),
            suggested_artist_id: None,
        };
        assert!(upsert(&conn, &bad).is_err());
        let ok = SortInfo {
            artist_id: None,
            ..bad
        };
        upsert(&conn, &ok).unwrap();
        conn.execute("DELETE FROM videos WHERE id = ?1", [v])
            .unwrap();
        assert!(get(&conn, v).unwrap().is_none());
    }
}
