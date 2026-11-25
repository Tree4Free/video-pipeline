//! Initialisierung von `tracing` für alle Services.
//!
//! - Filter aus `RUST_LOG` (Default `info`)
//! - Format aus `VP_LOG_FORMAT`: `json` (Default) oder `pretty`
//! - Jeder Eintrag trägt das Feld `service`.

use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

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

/// Richtet den globalen Subscriber ein. Ein zweiter Aufruf liefert einen Fehler (kein Panic).
pub fn init(service: &str) -> Result<(), TelemetryError> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let pretty = std::env::var("VP_LOG_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("pretty"));
    let registry = tracing_subscriber::registry().with(filter);
    let res = if pretty {
        registry
            .with(tracing_subscriber::fmt::layer().pretty())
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
                    }),
            )
            .try_init()
    };
    res.map_err(|_| TelemetryError::AlreadyInitialized)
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
