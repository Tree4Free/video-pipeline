//! Hilfen für Paging und dynamische Filter.

use rusqlite::types::Value;

/// Seitenanfrage (Offset-Paging).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRequest {
    pub limit: u32,
    pub offset: u64,
}

impl PageRequest {
    /// Obergrenze für `limit`, damit die UI nicht versehentlich alles lädt.
    pub const MAX_LIMIT: u32 = 1000;

    pub fn new(limit: u32, offset: u64) -> Self {
        Self { limit, offset }
    }

    pub(crate) fn effective_limit(&self) -> i64 {
        i64::from(self.limit.clamp(1, Self::MAX_LIMIT))
    }

    pub(crate) fn effective_offset(&self) -> i64 {
        i64::try_from(self.offset).unwrap_or(i64::MAX)
    }
}

impl Default for PageRequest {
    fn default() -> Self {
        Self {
            limit: 50,
            offset: 0,
        }
    }
}

/// Eine Seite Ergebnisse mit der Gesamtzahl der Treffer des Filters.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: u64,
    pub limit: u32,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    Asc,
    #[default]
    Desc,
}

impl SortDirection {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        }
    }
}

/// Baut eine `WHERE`-Klausel aus optionalen Bedingungen mit gebundenen Parametern.
#[derive(Default)]
pub(crate) struct Where {
    clauses: Vec<String>,
    pub(crate) params: Vec<Value>,
}

impl Where {
    /// Fügt eine Bedingung mit genau einem `?` hinzu.
    pub(crate) fn eq(&mut self, column: &str, value: impl Into<Value>) {
        self.clauses.push(format!("{column} = ?"));
        self.params.push(value.into());
    }

    pub(crate) fn raw(&mut self, clause: &str, params: impl IntoIterator<Item = Value>) {
        self.clauses.push(clause.to_owned());
        self.params.extend(params);
    }

    /// `column IN (?, ?, …)`; eine leere Liste filtert nicht.
    pub(crate) fn any_of(&mut self, column: &str, values: impl IntoIterator<Item = Value>) {
        let values: Vec<Value> = values.into_iter().collect();
        if values.is_empty() {
            return;
        }
        let marks = vec!["?"; values.len()].join(", ");
        self.clauses.push(format!("{column} IN ({marks})"));
        self.params.extend(values);
    }

    /// Teilstring-Suche ohne Beachtung der Groß-/Kleinschreibung (ASCII) über mehrere Spalten.
    pub(crate) fn contains_any(&mut self, columns: &[&str], needle: &str) {
        let pattern = format!("%{}%", escape_like(needle));
        let parts: Vec<String> = columns
            .iter()
            .map(|c| format!("{c} LIKE ? ESCAPE '\\'"))
            .collect();
        self.clauses.push(format!("({})", parts.join(" OR ")));
        self.params
            .extend(columns.iter().map(|_| Value::Text(pattern.clone())));
    }

    /// Präfix-Suche.
    pub(crate) fn starts_with(&mut self, column: &str, prefix: &str) {
        self.clauses.push(format!("{column} LIKE ? ESCAPE '\\'"));
        self.params
            .push(Value::Text(format!("{}%", escape_like(prefix))));
    }

    pub(crate) fn sql(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", self.clauses.join(" AND "))
        }
    }
}

pub(crate) fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Führt `SELECT COUNT(*)` und die Seitenabfrage für denselben Filter aus.
pub(crate) fn fetch_page<T>(
    conn: &rusqlite::Connection,
    table: &str,
    columns: &str,
    filter: &Where,
    order_by: &str,
    page: PageRequest,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> super::Result<Page<T>> {
    let where_sql = filter.sql();
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM {table}{where_sql}"),
        rusqlite::params_from_iter(filter.params.iter()),
        |r| r.get(0),
    )?;
    let mut params = filter.params.clone();
    params.push(Value::Integer(page.effective_limit()));
    params.push(Value::Integer(page.effective_offset()));
    let mut stmt = conn.prepare(&format!(
        "SELECT {columns} FROM {table}{where_sql} ORDER BY {order_by} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(params.iter()), map)?
        .collect::<rusqlite::Result<Vec<T>>>()?;
    Ok(Page {
        items,
        total: total as u64,
        limit: page.effective_limit() as u32,
        offset: page.offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_wildcards() {
        assert_eq!(escape_like("50%_a\\b"), "50\\%\\_a\\\\b");
    }

    #[test]
    fn empty_filter_has_no_where() {
        let w = Where::default();
        assert_eq!(w.sql(), "");
    }

    #[test]
    fn limit_is_clamped() {
        assert_eq!(PageRequest::new(0, 0).effective_limit(), 1);
        assert_eq!(PageRequest::new(5000, 0).effective_limit(), 1000);
    }
}
