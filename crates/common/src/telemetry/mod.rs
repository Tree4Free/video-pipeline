//! Initialisierung von `tracing` für alle Services.
//!
//! - Filter aus `RUST_LOG` (Default `info`)
//! - Format aus `VP_LOG_FORMAT`: `json` (Default) oder `pretty`
//! - Jeder Eintrag trägt das Feld `service`.
//! - Weiterleitung über NATS (`vp.log.batch.<service>`, #366): ab Level `VP_LOG_FORWARD_LEVEL`
//!   (`off|error|warn|info|debug|trace`, Default `info`), unabhängig von `RUST_LOG`. Die Einträge
//!   landen in einem Puffer ([`forward::LogBuffer`]); [`forward::spawn_forwarder`] (von
//!   `Runtime::start` aufgerufen) sendet sie, sobald NATS verbunden ist. Zugangsdaten werden
//!   vorher maskiert ([`redact`]); Logging blockiert nie.

pub mod forward;
pub mod redact;

use std::sync::Arc;

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Filtered;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt};

use forward::{BUFFER_CAPACITY, ForwardLayer, LogBuffer};

/// Name der Umgebungsvariable für das Level der Weiterleitung.
pub const FORWARD_LEVEL_ENV: &str = "VP_LOG_FORWARD_LEVEL";

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("telemetry is already initialized")]
    AlreadyInitialized,
}

/// Schreibt JSON-Zeilen nach stdout und setzt das Feld `service` an den Anfang jedes Objekts.
#[derive(Clone)]
struct ServiceWriter {
    prefix: std::sync::Arc<str>,
}

struct ServiceLine {
    prefix: std::sync::Arc<str>,
}

impl std::io::Write for ServiceLine {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // tracing-subscriber schreibt pro Ereignis genau eine vollständige Zeile `{...}\n`.
        let mut out = std::io::stdout().lock();
        if buf.first() == Some(&b'{') {
            out.write_all(self.prefix.as_bytes())?;
            out.write_all(&buf[1..])?;
        } else {
            out.write_all(buf)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ServiceWriter {
    type Writer = ServiceLine;

    fn make_writer(&'a self) -> Self::Writer {
        ServiceLine {
            prefix: self.prefix.clone(),
        }
    }
}

fn json_prefix(service: &str) -> String {
    // `{"service":"<name>",` – danach folgt der Rest des Objekts; bei leerem Objekt `}` ohne Komma.
    format!("{{\"service\":{},", serde_json::Value::from(service))
}

/// The forwarding layer with its own level filter (independent of the `EnvFilter` of stdout).
fn forward_layer<S>(
    buffer: Option<&Arc<LogBuffer>>,
    level: LevelFilter,
) -> Option<Filtered<ForwardLayer, LevelFilter, S>>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    buffer.map(|b| ForwardLayer::new(b.clone()).with_filter(level))
}

/// Parst `VP_LOG_FORWARD_LEVEL`. Fehlt der Wert, gilt `info`; ein ungültiger Wert ergibt
/// `info` und die Meldung, die nach dem Einrichten des Subscribers als Warnung ausgegeben wird.
pub fn parse_forward_level(value: Option<&str>) -> (LevelFilter, Option<String>) {
    let default = LevelFilter::INFO;
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return (default, None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "off" => (LevelFilter::OFF, None),
        "error" => (LevelFilter::ERROR, None),
        "warn" => (LevelFilter::WARN, None),
        "info" => (LevelFilter::INFO, None),
        "debug" => (LevelFilter::DEBUG, None),
        "trace" => (LevelFilter::TRACE, None),
        _ => (
            default,
            Some(format!(
                "invalid {FORWARD_LEVEL_ENV} {raw:?} (expected off|error|warn|info|debug|trace), using info"
            )),
        ),
    }
}

/// Richtet den globalen Subscriber ein. Ein zweiter Aufruf liefert einen Fehler (kein Panic).
///
/// Das Level der Weiterleitung kommt aus `VP_LOG_FORWARD_LEVEL`.
pub fn init(service: &str) -> Result<(), TelemetryError> {
    let value = std::env::var(FORWARD_LEVEL_ENV).ok();
    let (level, invalid) = parse_forward_level(value.as_deref());
    init_with_forward_level(service, level)?;
    if let Some(msg) = invalid {
        tracing::warn!("{msg}");
    }
    Ok(())
}

/// Wie [`init`] mit explizitem Level der Weiterleitung (`LevelFilter::OFF` schaltet sie ab).
pub fn init_with_forward_level(service: &str, level: LevelFilter) -> Result<(), TelemetryError> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let pretty = std::env::var("VP_LOG_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("pretty"));
    let buffer = (level != LevelFilter::OFF).then(|| Arc::new(LogBuffer::new(BUFFER_CAPACITY)));
    let registry = tracing_subscriber::registry();
    let res = if pretty {
        registry
            .with(
                tracing_subscriber::fmt::layer()
                    .pretty()
                    .with_filter(filter),
            )
            .with(forward_layer(buffer.as_ref(), level))
            .try_init()
    } else {
        registry
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .flatten_event(true)
                    .with_current_span(false)
                    .with_writer(ServiceWriter {
                        prefix: json_prefix(service).into(),
                    })
                    .with_filter(filter),
            )
            .with(forward_layer(buffer.as_ref(), level))
            .try_init()
    };
    res.map_err(|_| TelemetryError::AlreadyInitialized)?;
    if let Some(buffer) = buffer {
        forward::install_global_buffer(buffer);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn json_prefix_is_valid_json_start() {
        let line = format!("{}\"level\":\"INFO\"}}", super::json_prefix("analyzer"));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["service"], "analyzer");
        assert_eq!(v["level"], "INFO");
    }

    #[test]
    fn forward_level_parsing() {
        use super::{LevelFilter, parse_forward_level};
        assert_eq!(parse_forward_level(None), (LevelFilter::INFO, None));
        assert_eq!(parse_forward_level(Some("")), (LevelFilter::INFO, None));
        assert_eq!(parse_forward_level(Some("WARN")).0, LevelFilter::WARN);
        assert_eq!(parse_forward_level(Some(" off ")).0, LevelFilter::OFF);
        assert_eq!(parse_forward_level(Some("trace")).0, LevelFilter::TRACE);
        let (level, warning) = parse_forward_level(Some("loud"));
        assert_eq!(level, LevelFilter::INFO);
        assert!(warning.unwrap().contains("VP_LOG_FORWARD_LEVEL"));
    }

    #[test]
    fn second_init_is_error() {
        let first = super::init("test");
        let second = super::init("test");
        assert!(first.is_ok() || matches!(first, Err(super::TelemetryError::AlreadyInitialized)));
        assert!(matches!(
            second,
            Err(super::TelemetryError::AlreadyInitialized)
        ));
    }
}
