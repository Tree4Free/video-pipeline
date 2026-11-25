//! Pause/Resume per Command `vp.service.pause` / `vp.service.resume` (Design-Doc 4.4).
//!
//! Ein Command gilt für eine Instanz, wenn `service` zum eigenen Service passt und `instance`
//! fehlt oder der eigenen Instanz (`<service>@<host>`) entspricht. Andere Commands werden ohne
//! Wirkung bestätigt.
//!
//! **Die Pause gilt nur zur Laufzeit:** Nach einem Neustart läuft die Instanz wieder
//! (`running`). Eine über Neustarts persistente Pause ist nicht Teil dieser Laufzeit.

use std::sync::Arc;

use tokio::sync::watch;

use crate::generated::ServiceName;
use crate::generated::{ServicePauseV1, ServiceResumeV1};
use crate::heartbeat::ServiceState;
use crate::nats::{HandlerError, Incoming};

/// Lesender Zugriff auf den Pausenzustand. Beliebig klonbar.
#[derive(Debug, Clone)]
pub struct PauseGate {
    rx: watch::Receiver<bool>,
}

impl PauseGate {
    pub(crate) fn new(rx: watch::Receiver<bool>) -> Self {
        Self { rx }
    }

    /// Ein Gate, das nie pausiert (Tests, Dienste ohne Laufzeit).
    pub fn never_paused() -> Self {
        let (tx, rx) = watch::channel(false);
        // Sender wird bewusst nicht gehalten: `borrow` bleibt gültig, `changed` endet mit Fehler.
        drop(tx);
        Self { rx }
    }

    pub fn is_paused(&self) -> bool {
        *self.rx.borrow()
    }

    /// Kehrt zurück, sobald nicht (mehr) pausiert ist.
    pub async fn wait_until_running(&mut self) {
        // `wait_for` liefert Err, wenn der Sender weg ist (Laufzeit beendet) – dann nicht blockieren.
        let _ = self.rx.wait_for(|paused| !*paused).await;
    }

    /// Kehrt zurück, sobald pausiert wird. Bei beendeter Laufzeit wartet es endlos.
    pub async fn wait_until_paused(&mut self) {
        if self.rx.wait_for(|paused| *paused).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Wartet auf die nächste Änderung; `false`, wenn die Laufzeit beendet ist.
    pub async fn changed(&mut self) -> bool {
        self.rx.changed().await.is_ok()
    }
}

/// Gilt ein Command mit `target_service`/`target_instance` für diese Instanz?
pub(crate) fn applies(
    service: ServiceName,
    instance: &str,
    target_service: ServiceName,
    target_instance: Option<&str>,
) -> bool {
    target_service == service && target_instance.is_none_or(|i| i == instance)
}

#[derive(Clone)]
pub(crate) struct Target {
    pub service: ServiceName,
    pub instance: Arc<str>,
    pub state: Arc<ServiceState>,
}

impl Target {
    pub(crate) async fn on_pause(&self, msg: Incoming<ServicePauseV1>) -> Result<(), HandlerError> {
        let p = &msg.payload;
        if applies(
            self.service,
            &self.instance,
            p.service,
            p.instance.as_deref().map(String::as_str),
        ) {
            self.state.set_paused(true);
            tracing::info!(reason = ?p.reason, requested_by = %*p.requested_by, "service paused");
        }
        Ok(())
    }

    pub(crate) async fn on_resume(
        &self,
        msg: Incoming<ServiceResumeV1>,
    ) -> Result<(), HandlerError> {
        let p = &msg.payload;
        if applies(
            self.service,
            &self.instance,
            p.service,
            p.instance.as_deref().map(String::as_str),
        ) {
            self.state.set_paused(false);
            tracing::info!(reason = ?p.reason, requested_by = %*p.requested_by, "service resumed");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "encoder@macmini";

    #[test]
    fn command_matches_service_without_instance() {
        assert!(applies(
            ServiceName::Encoder,
            ME,
            ServiceName::Encoder,
            None
        ));
        assert!(applies(
            ServiceName::Encoder,
            ME,
            ServiceName::Encoder,
            Some(ME)
        ));
    }

    #[test]
    fn command_for_other_instance_ignored() {
        assert!(!applies(
            ServiceName::Encoder,
            ME,
            ServiceName::Encoder,
            Some("encoder@nas")
        ));
    }

    #[test]
    fn command_for_other_service_ignored() {
        assert!(!applies(
            ServiceName::Encoder,
            ME,
            ServiceName::Sorter,
            None
        ));
    }

    #[tokio::test]
    async fn gate_follows_state() {
        let state = ServiceState::default();
        let mut gate = PauseGate::new(state.subscribe_paused());
        assert!(!gate.is_paused());
        state.set_paused(true);
        assert!(gate.is_paused());
        let waiter = tokio::spawn(async move {
            gate.wait_until_running().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        state.set_paused(false);
        waiter.await.unwrap();
    }
}
