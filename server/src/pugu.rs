//! Server-to-server client for the Pugu integration API.
//!
//! Pugu is cookie-only and same-origin, so the browser can never call it from
//! `huuk.teenueng.com`. This module is the ONLY place in Huuk that talks to
//! Pugu: a thin `reqwest` client with connect/request timeouts, bearer-token
//! auth from the environment, redacted errors, and retries limited to
//! idempotent GETs on 429/5xx with jitter.
//!
//! The token itself never appears in logs, errors, snapshots or frontend
//! payloads: [`Debug`] prints presence only, and every error string is
//! redacted before it leaves this module.
//!
//! Contract (Pugu issues #32–#38; see `docs/PUGU_INTEGRATION.md`):
//! - Data namespace `/api/integrations/v1/*`
//! - Workspace-scoped `pgi_` bearer tokens; Pugu resolves the workspace from
//!   the token and ignores any client-supplied workspace id
//! - Owner handoff at `GET /integrations/huuk/authorize`
//! - Token exchange `POST /api/integrations/v1/token`
//! - Errors `{ code, message }`
use std::time::Duration;

use serde_json::Value;

/// Default Pugu base URL; override with `PUGU_API_URL` for staging/tests.
pub const DEFAULT_BASE_URL: &str = "https://pugu.teenueng.com";

/// How long a pending OAuth `state`/`code` stays valid (single-use CSRF).
pub const LINK_TTL_MIN: i64 = 10;

/// Scopes Huuk requests during the owner handoff (Pugu #32).
pub const LINK_SCOPES: &str = "brand:read,calendar:read,calendar:write";

pub const PATH_HEALTH: &str = "/api/integrations/v1/health";
pub const PATH_TOKEN: &str = "/api/integrations/v1/token";
pub const PATH_REVOKE: &str = "/api/integrations/v1/token/revoke";
pub const PATH_BRAND_BRAIN: &str = "/api/integrations/v1/brand-brain";
pub const PATH_CALENDAR: &str = "/api/integrations/v1/content-calendar";
pub const PATH_CALENDAR_UPSERT: &str = "/api/integrations/v1/content-calendar/upsert";
pub const PATH_CALENDAR_BATCH: &str = "/api/integrations/v1/content-calendar/batch";

/// Runtime settings, built from the environment at boot. Mirrors the optional
/// [`crate::composio::ComposioSettings`] client: unconfigured means no calls
/// are made and the UI shows "Pugu not configured".
#[derive(Clone)]
pub struct PuguSettings {
    service_token: Option<String>,
    pub base_url: String,
    timeout: Duration,
    http: reqwest::Client,
}

impl std::fmt::Debug for PuguSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PuguSettings")
            .field("configured", &self.service_token.is_some())
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Default for PuguSettings {
    fn default() -> Self {
        Self::from_env()
    }
}

impl PuguSettings {
    pub fn from_env() -> Self {
        let env = |key: &str| std::env::var(key).unwrap_or_default();
        let base_url = {
            let value = env("PUGU_API_URL").trim().trim_end_matches('/').to_string();
            if value.is_empty() {
                DEFAULT_BASE_URL.to_string()
            } else {
                value
            }
        };
        let timeout_secs = env("PUGU_TIMEOUT_SECS")
            .trim()
            .parse::<u64>()
            .unwrap_or(15)
            .clamp(5, 60);
        let timeout = Duration::from_secs(timeout_secs);
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let token = env("PUGU_SERVICE_TOKEN").trim().to_string();
        Self {
            service_token: (!token.is_empty()).then_some(token),
            base_url,
            timeout,
            http,
        }
    }

    pub fn configured(&self) -> bool {
        self.service_token.is_some()
    }

    /// Test-only constructor: explicit base URL instead of process env, so
    /// parallel tests never race on `PUGU_*` variables.
    #[cfg(test)]
    pub(crate) fn for_tests(base: &str, token: Option<&str>, timeout: Duration) -> Self {
        Self {
            service_token: token.map(str::to_string),
            base_url: base.trim_end_matches('/').to_string(),
            timeout,
            http: reqwest::Client::builder()
                .timeout(timeout)
                .connect_timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn token(&self) -> Result<&str, String> {
        self.service_token.as_deref().ok_or_else(|| {
            "Pugu is not configured (set PUGU_API_URL and PUGU_SERVICE_TOKEN)".to_string()
        })
    }

    fn redact(&self, text: &str) -> String {
        let mut redacted = text.to_string();
        if let Some(token) = self.service_token.as_deref() {
            if !token.is_empty() {
                redacted = redacted.replace(token, "[redacted]");
            }
        }
        redacted
    }

    /// Sends one request with the service bearer token. Idempotent GETs are
    /// retried on 429/5xx (up to 3 attempts with jitter); everything else
    /// fails fast so publishes are never duplicated by a retry.
    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let token = self.token()?.to_string();
        self.request_as(method, path, body, &token).await
    }

    /// Same as [`request`], but with an explicit workspace-scoped credential
    /// (sealed per workspace at link time, #44). Handlers resolve it from the
    /// vault and pass it here; the service token stays the default.
    pub async fn request_as(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        credential: &str,
    ) -> Result<Value, String> {
        let token = credential.to_string();
        let url = format!("{}/{}", self.base_url, path.trim_start_matches('/'));
        let attempts = if method == reqwest::Method::GET { 3 } else { 1 };
        let mut last_error = String::new();
        for attempt in 0..attempts {
            let mut request = self.http.request(method.clone(), &url).bearer_auth(&token);
            if let Some(body) = body.clone() {
                request = request.json(&body);
            }
            let response = request
                .send()
                .await
                .map_err(|e| self.redact(&format!("pugu request failed: {}", e.without_url())));
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    last_error = error;
                    if attempt + 1 < attempts {
                        tokio::time::sleep(backoff(attempt)).await;
                        continue;
                    }
                    return Err(last_error);
                }
            };
            let status = response.status();
            let text = response
                .text()
                .await
                .map_err(|e| self.redact(&format!("pugu response read failed: {e}")))?;
            if status.is_success() {
                let body: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
                return Ok(body);
            }
            if status.as_u16() == 401 {
                return Err(
                    "pugu rejected the service credential (401) — relink the Pugu workspace to mint a fresh one"
                        .to_string(),
                );
            }
            if status.as_u16() == 403 {
                let detail = pugu_error_message(&text);
                return Err(self.redact(&format!(
                    "pugu denied this call (403 missing scope): {detail}"
                )));
            }
            if (status.as_u16() == 429 || status.is_server_error()) && attempt + 1 < attempts {
                last_error = self.redact(&format!(
                    "pugu {} {}: HTTP {}",
                    status.as_u16(),
                    path,
                    text.chars().take(200).collect::<String>()
                ));
                tokio::time::sleep(backoff(attempt)).await;
                continue;
            }
            let message = pugu_error_message(&text);
            let code = pugu_error_code(&text);
            let prefix = match status.as_u16() {
                409 => "pugu conflict (409)",
                422 => "pugu rejected the row (422)",
                other => return Err(self.redact(&format!("pugu {other} {path}: {message}"))),
            };
            let coded = if code.is_empty() {
                message
            } else {
                format!("{code}: {message}")
            };
            return Err(self.redact(&format!("{prefix} {path}: {coded}")));
        }
        Err(last_error)
    }

    /// Liveness check for the integration API (no auth needed server-side;
    /// still requires the client to be configured so unconfigured Huuk never
    /// phones home).
    pub async fn health(&self) -> Result<Value, String> {
        self.request(reqwest::Method::GET, PATH_HEALTH, None).await
    }

    /// Exchanges a one-time link `code` for a workspace-scoped credential.
    /// Huuk seals the returned secret with `crate::secrets` (see #44) — the
    /// raw value never leaves this call.
    pub async fn link_exchange(&self, code: &str, redirect_uri: &str) -> Result<Value, String> {
        self.request(
            reqwest::Method::POST,
            PATH_TOKEN,
            Some(serde_json::json!({
                "code": code,
                "redirect_uri": redirect_uri,
            })),
        )
        .await
    }

    /// Revokes the workspace-scoped credential at Pugu. Best-effort: unlink
    /// still clears the local sealed copy if Pugu is unreachable.
    pub async fn revoke_token(&self, credential: &str) -> Result<Value, String> {
        self.request_as(
            reqwest::Method::POST,
            PATH_REVOKE,
            Some(serde_json::json!({})),
            credential,
        )
        .await
    }

    /// Reads the Brand Brain read model for a linked Pugu workspace (#45).
    /// The workspace is resolved from the bearer token; the id is kept for
    /// call-site compatibility and is never sent as an authoritative query.
    pub async fn brand_brain(&self, pugu_workspace_id: &str) -> Result<Value, String> {
        let token = self.token()?.to_string();
        self.brand_brain_as(pugu_workspace_id, &token).await
    }

    /// Same, with an explicit workspace-scoped credential (#44 handoff).
    pub async fn brand_brain_as(
        &self,
        _pugu_workspace_id: &str,
        credential: &str,
    ) -> Result<Value, String> {
        self.request_as(reqwest::Method::GET, PATH_BRAND_BRAIN, None, credential)
            .await
    }

    /// Lists content-calendar rows changed since `updated_since` (#46).
    pub async fn list_calendar_rows(&self, updated_since: Option<&str>) -> Result<Value, String> {
        let token = self.token()?.to_string();
        self.list_calendar_rows_as(updated_since, &token).await
    }

    /// Same, with an explicit workspace-scoped credential.
    pub async fn list_calendar_rows_as(
        &self,
        updated_since: Option<&str>,
        credential: &str,
    ) -> Result<Value, String> {
        let path = match updated_since {
            Some(since) => format!(
                "{PATH_CALENDAR}?updatedSince={}",
                url::form_urlencoded::byte_serialize(since.as_bytes()).collect::<String>()
            ),
            None => PATH_CALENDAR.to_string(),
        };
        self.request_as(reqwest::Method::GET, &path, None, credential)
            .await
    }

    /// Idempotent upserts keyed by each row's `huukId` (#46/#47).
    pub async fn upsert_calendar_rows(&self, rows: Value) -> Result<Value, String> {
        let token = self.token()?.to_string();
        self.upsert_calendar_rows_as(rows, &token).await
    }

    /// Same, with an explicit workspace-scoped credential.
    pub async fn upsert_calendar_rows_as(
        &self,
        rows: Value,
        credential: &str,
    ) -> Result<Value, String> {
        let count = rows.as_array().map(Vec::len).unwrap_or(1);
        let path = if count > 1 {
            PATH_CALENDAR_BATCH
        } else {
            PATH_CALENDAR_UPSERT
        };
        self.request_as(
            reqwest::Method::POST,
            path,
            Some(serde_json::json!({ "rows": rows })),
            credential,
        )
        .await
    }
}

fn pugu_error_message(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|body| {
            body.get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    body.get("error").and_then(|error| {
                        error
                            .get("message")
                            .and_then(Value::as_str)
                            .or_else(|| error.as_str())
                            .map(str::to_string)
                    })
                })
        })
        .unwrap_or_else(|| {
            if text.trim().is_empty() {
                "request failed".to_string()
            } else {
                text.chars().take(200).collect()
            }
        })
}

fn pugu_error_code(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|body| {
            body.get("code")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    body.get("error")
                        .and_then(|error| error.get("code"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
        })
        .unwrap_or_default()
}

/// Capped exponential backoff with jitter: 200ms, 400ms, 800ms.
fn backoff(attempt: u32) -> Duration {
    let base_ms = 200u64.saturating_mul(1 << attempt.min(4));
    let jitter = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
        % 100) as u64;
    Duration::from_millis(base_ms + jitter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };

    fn settings_for(base: &str, token: Option<&str>) -> PuguSettings {
        settings_with_timeout(base, token, Duration::from_secs(5))
    }

    fn settings_with_timeout(base: &str, token: Option<&str>, timeout: Duration) -> PuguSettings {
        PuguSettings {
            service_token: token.map(str::to_string),
            base_url: base.trim_end_matches('/').to_string(),
            timeout,
            http: reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    #[tokio::test]
    async fn unconfigured_client_fails_fast_without_network_io() {
        let settings = settings_for("http://127.0.0.1:1", None);
        assert!(!settings.configured());
        let error = settings.health().await.expect_err("unconfigured must fail");
        assert!(
            error.contains("PUGU_SERVICE_TOKEN"),
            "missing-key error names the var: {error}"
        );
    }

    #[test]
    fn debug_never_prints_the_token() {
        let settings = settings_for("https://pugu.test", Some("sekrit-token-value"));
        let rendered = format!("{settings:?}");
        assert!(!rendered.contains("sekrit-token-value"));
    }

    /// Fake Pugu: counts hits, fails the first calendar GET with 429, rejects
    /// bad bearer tokens with 401.
    async fn fake_pugu(hits: std::sync::Arc<std::sync::atomic::AtomicU32>) -> String {
        let app = Router::new()
            .route(PATH_HEALTH, get(|| async { Json(json_health()) }))
            .route(
                PATH_CALENDAR,
                get({
                    let hits = hits.clone();
                    move |headers: axum::http::HeaderMap| async move {
                        let n = hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if headers.get("authorization").and_then(|v| v.to_str().ok())
                            != Some("Bearer test-token")
                        {
                            return Err(StatusCode::UNAUTHORIZED);
                        }
                        if n == 0 {
                            return Err(StatusCode::TOO_MANY_REQUESTS);
                        }
                        Ok(Json(serde_json::json!({ "rows": [] })))
                    }
                }),
            )
            .route(
                PATH_CALENDAR_UPSERT,
                post(|Json(body): Json<Value>| async move {
                    let rows = body.get("rows").cloned().unwrap_or(Value::Null);
                    Json(serde_json::json!({ "ok": true, "rows": rows }))
                }),
            )
            .route(
                PATH_CALENDAR_BATCH,
                post(|Json(body): Json<Value>| async move {
                    let rows = body.get("rows").cloned().unwrap_or(Value::Null);
                    Json(serde_json::json!({ "ok": true, "rows": rows }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{address}")
    }

    fn json_health() -> Value {
        serde_json::json!({ "ok": true })
    }

    #[tokio::test]
    async fn configured_client_sends_bearer_and_retries_idempotent_gets() {
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let base = fake_pugu(hits.clone()).await;
        let settings = settings_for(&base, Some("test-token"));
        assert!(settings.configured());
        // First GET hits 429, the retry succeeds.
        let rows = settings
            .list_calendar_rows(None)
            .await
            .expect("calendar list");
        assert_eq!(rows.get("rows"), Some(&serde_json::json!([])));
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "exactly one retry"
        );
        // POSTs echo; upserts stay idempotent by huukId on Pugu's side.
        let echoed = settings
            .upsert_calendar_rows(serde_json::json!([{ "huukId": "post:1" }]))
            .await
            .expect("upsert");
        assert_eq!(echoed.get("ok"), Some(&serde_json::json!(true)));
    }

    #[tokio::test]
    async fn slow_pugu_times_out_instead_of_hanging() {
        let app = Router::new().route(
            PATH_HEALTH,
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Json(json_health())
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let settings = settings_with_timeout(
            &format!("http://{address}"),
            Some("test-token"),
            Duration::from_millis(200),
        );
        let error = settings
            .health()
            .await
            .expect_err("slow pugu must time out");
        assert!(
            error.contains("pugu request failed"),
            "timeout surfaces as a request failure, got: {error}"
        );
        assert!(!error.contains("test-token"), "token must be redacted");
    }

    #[tokio::test]
    async fn expired_credential_maps_to_an_actionable_error() {
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let base = fake_pugu(hits).await;
        let settings = settings_for(&base, Some("stale-token"));
        let error = settings
            .list_calendar_rows(None)
            .await
            .expect_err("stale token must fail");
        assert!(
            error.contains("relink"),
            "401 must explain the fix, got: {error}"
        );
        assert!(!error.contains("stale-token"), "token must be redacted");
    }

    #[tokio::test]
    async fn stable_error_contract_is_parsed() {
        let app = Router::new().route(
            PATH_BRAND_BRAIN,
            get(|| async {
                (
                    axum::http::StatusCode::FORBIDDEN,
                    axum::Json(serde_json::json!({
                        "code": "missing_scope",
                        "message": "brand:read is required"
                    })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let settings = settings_for(&format!("http://{address}"), Some("test-token"));
        let error = settings
            .brand_brain_as("7", "pgi_workspace")
            .await
            .expect_err("403 must fail");
        assert!(error.contains("missing scope"), "{error}");
        assert!(error.contains("brand:read"), "{error}");
        assert!(!error.contains("pgi_workspace"), "token must be redacted");
    }
}
