//! What an extension declares in its `meta()` function.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use croner::Cron;
use serde::Deserialize;
use serde_json::{Value, json};
use vp_catalog::external_data::EntityKind;
use vp_core::events::HOOK_EVENTS;

use crate::schema;

/// Shortest interval of a timer.
const MIN_INTERVAL: Duration = Duration::from_secs(10);
/// How long a run may take unless `timeout` says otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

/// What an action works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Nothing in particular; the button is on the extension's page.
    #[default]
    Global,
    /// One video; the button is on the video's page.
    Video,
    /// One artist; the button is on the artist's page.
    Artist,
}

/// A button in the web UI.
#[derive(Debug, Clone)]
pub struct Action {
    pub id: String,
    pub title: String,
    pub description: String,
    pub target: Target,
    /// JSON schema of the parameters.
    pub params: Value,
    /// Question that the user has to confirm first.
    pub confirm: Option<String>,
    pub handler: String,
}

/// When a timer runs.
#[derive(Debug, Clone)]
pub enum Schedule {
    Every {
        text: String,
        interval: Duration,
    },
    /// Evaluated in UTC.
    Cron(Box<Cron>),
}

impl Schedule {
    /// The first time after `last` at which the timer is due.
    pub fn next(&self, last: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            Schedule::Every { interval, .. } => {
                last.checked_add_signed(chrono::Duration::from_std(*interval).ok()?)
            }
            Schedule::Cron(cron) => cron.find_next_occurrence(&last, false).ok(),
        }
    }
}

impl std::fmt::Display for Schedule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Schedule::Every { text, .. } => write!(f, "every {text}"),
            Schedule::Cron(cron) => write!(f, "cron {} (UTC)", cron.as_str()),
        }
    }
}

/// A function that runs on a schedule.
#[derive(Debug, Clone)]
pub struct Timer {
    pub id: String,
    pub title: String,
    pub schedule: Schedule,
    pub handler: String,
}

/// Everything an extension declares.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub name: String,
    pub description: String,
    pub version: String,
    pub author: String,
    pub homepage: String,
    pub user_agent: Option<String>,
    /// Longest duration of one run.
    pub timeout: Duration,
    pub config_schema: Value,
    pub video_schema: Option<Value>,
    pub artist_schema: Option<Value>,
    pub actions: Vec<Action>,
    pub timers: Vec<Timer>,
    /// Event type → script function.
    pub hooks: BTreeMap<String, String>,
}

/// `meta()` as the script returns it. Unknown keys are refused, so typos do not go unnoticed.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawManifest {
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    author: Option<String>,
    homepage: Option<String>,
    user_agent: Option<String>,
    timeout: Option<String>,
    config_schema: Value,
    video_schema: Value,
    artist_schema: Value,
    actions: Vec<RawAction>,
    timers: Vec<RawTimer>,
    hooks: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    id: String,
    title: Option<String>,
    description: Option<String>,
    #[serde(default)]
    target: Target,
    #[serde(default)]
    params: Value,
    confirm: Option<String>,
    handler: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTimer {
    id: String,
    title: Option<String>,
    every: Option<String>,
    cron: Option<String>,
    handler: Option<String>,
}

/// Extension, action and timer ids: they appear in URLs and in the database.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Parses `30s`, `15m`, `6h`, `1d` or a combination such as `1h30m`.
pub fn parse_interval(text: &str) -> Option<Duration> {
    let mut seconds: u64 = 0;
    let mut digits = String::new();
    for c in text.trim().chars().filter(|c| !c.is_whitespace()) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return None,
        };
        seconds = seconds.checked_add(digits.parse::<u64>().ok()?.checked_mul(unit)?)?;
        digits.clear();
    }
    (digits.is_empty() && seconds > 0).then(|| Duration::from_secs(seconds))
}

/// Reads a file of the extension folder.
pub fn read_asset(dir: &Path, name: &str) -> Result<String, String> {
    use std::path::Component;
    let inside = !name.is_empty()
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Err(format!("invalid asset path {name:?}"));
    }
    std::fs::read_to_string(dir.join(name)).map_err(|e| format!("cannot read {name}: {e}"))
}

/// A schema is an object, the name of a JSON file, or left out. Without a value, `default_file`
/// is used if it exists.
fn load_schema(
    dir: &Path,
    value: Value,
    default_file: Option<&str>,
    what: &str,
) -> Result<Option<Value>, String> {
    let file = match &value {
        Value::Null => match default_file {
            Some(f) if dir.join(f).is_file() => f.to_owned(),
            _ => return Ok(None),
        },
        Value::String(f) => f.clone(),
        _ => {
            schema::check(&value).map_err(|e| format!("{what}: {e}"))?;
            return Ok(Some(value));
        }
    };
    let text = read_asset(dir, &file).map_err(|e| format!("{what}: {e}"))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
    schema::check(&value).map_err(|e| format!("{file}: {e}"))?;
    Ok(Some(value))
}

fn empty_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

fn check_ids<'a>(ids: impl Iterator<Item = &'a str>, what: &str) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !valid_id(id) {
            return Err(format!(
                "{what} id {id:?}: use lowercase letters, digits, - and _"
            ));
        }
        if !seen.insert(id) {
            return Err(format!("{what} id {id:?} is used twice"));
        }
    }
    Ok(())
}

impl Manifest {
    /// Checks the result of `meta()`. `has_function` tells whether the script exports a function.
    pub fn parse(
        id: &str,
        dir: &Path,
        meta: Value,
        has_function: impl Fn(&str) -> bool,
    ) -> Result<Self, String> {
        let raw: RawManifest =
            serde_json::from_value(meta).map_err(|e| format!("invalid `meta()`: {e}"))?;
        check_ids(raw.actions.iter().map(|a| a.id.as_str()), "action")?;
        check_ids(raw.timers.iter().map(|t| t.id.as_str()), "timer")?;
        let handler = |name: String, what: String| {
            if has_function(&name) {
                Ok(name)
            } else {
                Err(format!("{what}: the script has no `pub fn {name}(ctx)`"))
            }
        };

        let mut actions = Vec::new();
        for a in raw.actions {
            let what = format!("action {}", a.id);
            actions.push(Action {
                title: a.title.unwrap_or_else(|| a.id.clone()),
                description: a.description.unwrap_or_default(),
                target: a.target,
                params: load_schema(dir, a.params, None, &format!("{what}, params"))?
                    .unwrap_or_else(empty_schema),
                confirm: a.confirm,
                handler: handler(a.handler.unwrap_or_else(|| a.id.clone()), what)?,
                id: a.id,
            });
        }

        let mut timers = Vec::new();
        for t in raw.timers {
            let what = format!("timer {}", t.id);
            let schedule = match (t.every, t.cron) {
                (Some(text), None) => {
                    let interval = parse_interval(&text)
                        .filter(|i| *i >= MIN_INTERVAL)
                        .ok_or_else(|| {
                            format!("{what}: every must be at least 10s, e.g. \"15m\" or \"6h\"")
                        })?;
                    Schedule::Every { text, interval }
                }
                (None, Some(text)) => Schedule::Cron(Box::new(
                    Cron::from_str(&text).map_err(|e| format!("{what}: cron {text:?}: {e}"))?,
                )),
                _ => return Err(format!("{what}: needs either every or cron")),
            };
            timers.push(Timer {
                title: t.title.unwrap_or_else(|| t.id.clone()),
                schedule,
                handler: handler(t.handler.unwrap_or_else(|| t.id.clone()), what)?,
                id: t.id,
            });
        }

        let mut hooks = BTreeMap::new();
        for (event, function) in raw.hooks {
            if !HOOK_EVENTS.contains(&event.as_str()) {
                return Err(format!(
                    "hook {event:?}: unknown event; known events: {}",
                    HOOK_EVENTS.join(", ")
                ));
            }
            let function = handler(function, format!("hook {event}"))?;
            hooks.insert(event, function);
        }

        let timeout = match raw.timeout {
            Some(t) => parse_interval(&t)
                .ok_or_else(|| format!("timeout {t:?}: use a duration such as \"30m\""))?,
            None => DEFAULT_TIMEOUT,
        };
        Ok(Self {
            name: raw.name.unwrap_or_else(|| id.to_owned()),
            description: raw.description.unwrap_or_default(),
            version: raw.version.unwrap_or_default(),
            author: raw.author.unwrap_or_default(),
            homepage: raw
                .homepage
                .filter(|h| h.starts_with("https://") || h.starts_with("http://"))
                .unwrap_or_default(),
            user_agent: raw.user_agent,
            timeout,
            config_schema: load_schema(
                dir,
                raw.config_schema,
                Some("config.schema.json"),
                "config_schema",
            )?
            .unwrap_or_else(empty_schema),
            video_schema: load_schema(
                dir,
                raw.video_schema,
                Some("video.schema.json"),
                "video_schema",
            )?,
            artist_schema: load_schema(
                dir,
                raw.artist_schema,
                Some("artist.schema.json"),
                "artist_schema",
            )?,
            actions,
            timers,
            hooks,
        })
    }

    /// Schema of the data this extension attaches to videos or artists.
    pub fn data_schema(&self, kind: EntityKind) -> Option<&Value> {
        match kind {
            EntityKind::Video => self.video_schema.as_ref(),
            EntityKind::Artist => self.artist_schema.as_ref(),
        }
    }

    pub fn action(&self, id: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.id == id)
    }

    pub fn timer(&self, id: &str) -> Option<&Timer> {
        self.timers.iter().find(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(meta: Value) -> Result<Manifest, String> {
        Manifest::parse("x", Path::new("/nonexistent"), meta, |f| f != "missing")
    }

    #[test]
    fn intervals() {
        assert_eq!(parse_interval("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_interval("2 d"), Some(Duration::from_secs(172_800)));
        for bad in ["", "5", "0s", "m", "1w", "-5m"] {
            assert_eq!(parse_interval(bad), None, "{bad}");
        }
    }

    #[test]
    fn mistakes_are_reported() {
        for (meta, expected) in [
            (json!({"nmae": "x"}), "nmae"),
            (json!({"hooks": {"video_storred": "f"}}), "unknown event"),
            (
                json!({"hooks": {"video_stored": "missing"}}),
                "pub fn missing",
            ),
            (json!({"actions": [{"id": "Bad Id"}]}), "lowercase"),
            (json!({"actions": [{"id": "a"}, {"id": "a"}]}), "twice"),
            (json!({"timers": [{"id": "t"}]}), "either every or cron"),
            (
                json!({"timers": [{"id": "t", "every": "1s"}]}),
                "at least 10s",
            ),
            (json!({"timers": [{"id": "t", "cron": "nope"}]}), "cron"),
            (
                json!({"config_schema": "../secret.json"}),
                "invalid asset path",
            ),
        ] {
            let error = parse(meta).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn schedules_find_their_next_run() {
        let m = parse(json!({"timers": [
            {"id": "a", "every": "6h"},
            {"id": "b", "cron": "30 3 * * *"},
        ]}))
        .unwrap();
        let last = "2026-01-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let next: Vec<String> = m
            .timers
            .iter()
            .map(|t| t.schedule.next(last).unwrap().to_rfc3339())
            .collect();
        assert_eq!(
            next,
            ["2026-01-01T18:00:00+00:00", "2026-01-02T03:30:00+00:00"]
        );
        assert_eq!(m.timers[1].schedule.to_string(), "cron 30 3 * * * (UTC)");
    }
}
