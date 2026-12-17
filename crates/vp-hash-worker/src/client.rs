//! Typed HTTP client for the Hash Worker API.

use std::path::Path;
use std::time::Duration;

use futures::StreamExt;
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use vp_hash_api::{
    BASE_PATH, ErrorBody, ErrorCode, FailRequest, HandshakeRequest, HandshakeResponse,
    HeartbeatRequest, HeartbeatResponse, JobLease, LeaseRequest, LeaseResponse, ResultRequest,
    ResultResponse, SESSION_HEADER, paths,
};

/// Errors of API calls.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The server answered with a protocol error.
    #[error("{code:?}: {message}")]
    Api {
        code: ErrorCode,
        message: String,
        details: Option<serde_json::Value>,
    },
    /// Network problem or unexpected response; worth retrying.
    #[error("{0}")]
    Transport(String),
    /// A downloaded file does not match the expected size or SHA-256.
    #[error("download check failed: {0}")]
    Download(String),
}

impl ClientError {
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            ClientError::Api { code, .. } => Some(*code),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        ClientError::Transport(e.to_string())
    }
}

/// Client bound to one server and token.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    origin: String,
    token: String,
    session: Option<String>,
}

impl Client {
    /// `server` is the origin, e.g. `https://nas.local:8080`.
    pub fn new(server: &str, token: &str) -> Result<Self, ClientError> {
        let origin = server.trim_end_matches('/').to_owned();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("vp-hash-worker/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            base: format!("{origin}{BASE_PATH}"),
            origin,
            token: token.trim().to_owned(),
            session: None,
        })
    }

    pub fn set_session(&mut self, session: Option<String>) {
        self.session = session;
    }

    fn request(&self, method: Method, url: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.request(method, url).bearer_auth(&self.token);
        if let Some(s) = &self.session {
            req = req.header(SESSION_HEADER, s);
        }
        req
    }

    async fn check(resp: reqwest::Response) -> Result<reqwest::Response, ClientError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let text = resp.text().await.unwrap_or_default();
        match serde_json::from_str::<ErrorBody>(&text) {
            Ok(body) => Err(ClientError::Api {
                code: body.error,
                message: body.message,
                details: body.details,
            }),
            Err(_) => Err(ClientError::Transport(format!(
                "HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            ))),
        }
    }

    async fn post<B: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<R, ClientError> {
        let resp = self
            .request(Method::POST, &format!("{}{path}", self.base))
            .json(body)
            .timeout(timeout)
            .send()
            .await?;
        let resp = Self::check(resp).await?;
        if resp.status() == StatusCode::NO_CONTENT {
            return serde_json::from_str("null").map_err(|e| ClientError::Transport(e.to_string()));
        }
        resp.json().await.map_err(Into::into)
    }

    pub async fn handshake(
        &self,
        req: &HandshakeRequest,
    ) -> Result<HandshakeResponse, ClientError> {
        self.post(paths::HANDSHAKE, req, Duration::from_secs(30))
            .await
    }

    pub async fn close(&self) -> Result<(), ClientError> {
        let resp = self
            .request(
                Method::POST,
                &format!("{}{}", self.base, paths::SESSION_CLOSE),
            )
            .timeout(Duration::from_secs(10))
            .send()
            .await?;
        Self::check(resp).await.map(|_| ())
    }

    pub async fn lease(
        &self,
        max_jobs: u32,
        wait_seconds: u32,
    ) -> Result<Vec<JobLease>, ClientError> {
        let resp: LeaseResponse = self
            .post(
                paths::LEASE,
                &LeaseRequest {
                    max_jobs,
                    wait_seconds,
                },
                Duration::from_secs(u64::from(wait_seconds) + 30),
            )
            .await?;
        Ok(resp.jobs)
    }

    pub async fn heartbeat(
        &self,
        job_id: i64,
        req: &HeartbeatRequest,
    ) -> Result<HeartbeatResponse, ClientError> {
        self.post(
            &paths::job(paths::HEARTBEAT, job_id),
            req,
            Duration::from_secs(30),
        )
        .await
    }

    pub async fn result(
        &self,
        job_id: i64,
        req: &ResultRequest,
    ) -> Result<ResultResponse, ClientError> {
        self.post(
            &paths::job(paths::RESULT, job_id),
            req,
            Duration::from_secs(120),
        )
        .await
    }

    pub async fn fail(&self, job_id: i64, req: &FailRequest) -> Result<(), ClientError> {
        let _: Option<serde_json::Value> = self
            .post(
                &paths::job(paths::FAIL, job_id),
                req,
                Duration::from_secs(30),
            )
            .await?;
        Ok(())
    }

    /// Downloads the job's file to `target` and checks size and SHA-256 when known.
    pub async fn download(&self, job: &JobLease, target: &Path) -> Result<u64, ClientError> {
        let url = format!("{}{}", self.origin, job.source.download_url);
        let resp = self.request(Method::GET, &url).send().await?;
        let resp = Self::check(resp).await?;
        let mut file = tokio::fs::File::create(target)
            .await
            .map_err(|e| ClientError::Download(format!("{}: {e}", target.display())))?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            hasher.update(&chunk);
            written += chunk.len() as u64;
            file.write_all(&chunk)
                .await
                .map_err(|e| ClientError::Download(e.to_string()))?;
        }
        file.flush()
            .await
            .map_err(|e| ClientError::Download(e.to_string()))?;
        if let Some(size) = job.source.size_bytes
            && size != written
        {
            return Err(ClientError::Download(format!(
                "expected {size} bytes, got {written}"
            )));
        }
        if let Some(expected) = &job.source.sha256 {
            let actual = hex::encode(hasher.finalize());
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(ClientError::Download("SHA-256 mismatch".into()));
            }
        }
        Ok(written)
    }
}
