//! Service-Instanzen: `GET /services`, `GET /services/{instance}`.

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::AppState;
use super::error::ApiError;
use crate::live::services::ServiceInstance;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/services", get(list_services))
        .route("/services/{instance}", get(get_service))
}

/// `^[a-z][a-z0-9-]*@[A-Za-z0-9._-]+$`
pub fn valid_instance(s: &str) -> bool {
    let Some((service, host)) = s.split_once('@') else {
        return false;
    };
    let mut chars = service.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

async fn list_services(State(state): State<AppState>) -> Json<Value> {
    json!({ "items": state.services.list() }).into()
}

async fn get_service(
    State(state): State<AppState>,
    Path(instance): Path<String>,
) -> Result<Json<ServiceInstance>, ApiError> {
    if !valid_instance(&instance) {
        return Err(ApiError::bad_request(
            "`instance` must look like `<service>@<host>`",
        ));
    }
    state
        .services
        .get(&instance)
        .map(Json)
        .ok_or(ApiError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::valid_instance;

    #[test]
    fn instance_pattern() {
        assert!(valid_instance("encoder@macmini"));
        assert!(valid_instance("hash-worker@nas.local_1"));
        for bad in [
            "",
            "encoder",
            "@h",
            "Encoder@h",
            "1a@h",
            "a@",
            "a@h h",
            "a b@h",
            "a@h@i",
        ] {
            assert!(!valid_instance(bad), "{bad}");
        }
    }
}
