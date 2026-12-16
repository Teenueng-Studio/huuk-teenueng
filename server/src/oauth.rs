//! Real OAuth 2.0 authorization-code flow for social platforms.
//!
//! The flow is production-shaped but credential-optional:
//! - No client credentials in the environment → `mode: "mock"` (the wireframe simulation
//!   keeps working, and the callback marks the platform connected locally).
//! - Credentials present (`META_APP_ID`/`META_APP_SECRET`, `THREADS_APP_ID`/`THREADS_APP_SECRET`,
//!   `GOOGLE_CLIENT_ID`/`GOOGLE_CLIENT_SECRET`, `TIKTOK_CLIENT_KEY`/`TIKTOK_CLIENT_SECRET`) → `mode: "redirect"`: the frontend sends the
//!   browser to the provider's hosted login, and the callback exchanges the code for a token,
//!   resolves the account, and stores it on the connection.
//!
//! App sign-in also supports Google OpenID Connect (`GOOGLE_CLIENT_ID`/`GOOGLE_CLIENT_SECRET`)
//! and GitHub OAuth (`GITHUB_CLIENT_ID`/`GITHUB_CLIENT_SECRET`).
//!
//! Security notes:
//! - `state` is 128 bits of CSPRNG randomness, single-use, expires after
//!   [`STATE_TTL_MIN`] minutes (CSRF protection).
//! - Credentials are only ever entered on the provider's own domain — this server never sees a
//!   social password (the frontend hides its demo login form in redirect mode).
//! - Client secrets stay server-side; the frontend only receives the authorize URL.
//! - The store lock is released before any outbound HTTP call, and every
//!   provider request has connect/read timeouts, so a slow provider cannot
//!   block the whole API.
//! - Access tokens live in memory (wireframe store); a real deployment persists
//!   them in a secrets manager or encrypted at rest.
use std::collections::HashMap;
use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::error::{ApiError, AppJson, AppQuery};
use crate::store::{random_hex, stamp, uid, Store};
use crate::AppState;

/// How long a pending `state` stays valid.
pub const STATE_TTL_MIN: i64 = 10;

/// Browser-binding cookie for the platform connect flow. Without it a valid
/// `state` proves only that *some* server flow existed, which lets an attacker
/// attach a victim's provider account to the attacker's workspace.
pub(crate) const STATE_COOKIE: &str = "cp_platform_oauth_state";

fn state_cookie(state: &str) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((STATE_COOKIE, state.to_string()))
        .path("/api/oauth")
        .http_only(true)
        .secure(crate::handlers::cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::minutes(STATE_TTL_MIN))
        .build()
        .to_string()
}

pub(crate) const GRAPH: &str = "https://graph.facebook.com/v26.0";

/// Threads API base (includes the `/v1.0` version segment). Override only for
/// staging/tests; the OAuth host is derived from it.
pub(crate) fn threads_graph_base() -> String {
    std::env::var("THREADS_GRAPH_BASE")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://graph.threads.com/v1.0".to_string())
}

fn threads_oauth_base() -> String {
    let api = threads_graph_base();
    api.strip_suffix("/v1.0").unwrap_or(&api).to_string()
}

#[derive(Debug, Clone, Copy)]
pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    /// Which environment credential pair signs this provider.
    pub cred_key: &'static str,
    pub authorize_url: &'static str,
    pub token_url: &'static str,
    pub scopes: &'static [&'static str],
    pub scope_sep: &'static str,
    pub extra_auth_params: &'static [(&'static str, &'static str)],
}

pub const PROVIDERS: &[Provider] = &[
    Provider {
        // One Meta login covers the Facebook Page and its linked Instagram
        // account (the Instagram Graph API is part of the same platform), so
        // the app exposes a single "Meta" connection.
        id: "meta",
        name: "Meta",
        cred_key: "meta",
        authorize_url: "https://www.facebook.com/v26.0/dialog/oauth",
        token_url: "https://graph.facebook.com/v26.0/oauth/access_token",
        scopes: &[
            "pages_show_list",
            "pages_read_engagement",
            "pages_manage_posts",
            "read_insights",
            // Meta's `/me/accounts` omits Pages that belong to a Business
            // portfolio unless this scope is granted (documented limitation).
            "business_management",
            "instagram_basic",
            "instagram_manage_insights",
            // Meta Ads mirror + management (see `crate::ads`): reading
            // campaigns/settings/insights needs ads_read, changing them needs
            // ads_management. Both work for the owner's own ad accounts at the
            // Marketing API's default (Limited) tier — no App Review.
            "ads_read",
            "ads_management",
        ],
        scope_sep: ",",
        // `rerequest` re-shows the consent dialog on every retry so a Page
        // unticked in a previous attempt can be selected again.
        extra_auth_params: &[("auth_type", "rerequest")],
    },
    Provider {
        // Threads uses its own App ID/secret and graph host, separate from the
        // Facebook/Instagram app. Publishing is a two-step container flow.
        id: "threads",
        name: "Threads",
        cred_key: "threads",
        authorize_url: "https://threads.com/oauth/authorize",
        token_url: "https://graph.threads.com/oauth/access_token",
        scopes: &["threads_basic", "threads_content_publish"],
        scope_sep: ",",
        extra_auth_params: &[],
    },
    Provider {
        id: "youtube",
        name: "YouTube",
        cred_key: "google",
        authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
        token_url: "https://oauth2.googleapis.com/token",
        scopes: &[
            "https://www.googleapis.com/auth/youtube.readonly",
            "https://www.googleapis.com/auth/yt-analytics.readonly",
        ],
        scope_sep: " ",
        extra_auth_params: &[("access_type", "offline"), ("prompt", "consent")],
    },
    Provider {
        id: "tiktok",
        name: "TikTok",
        cred_key: "tiktok",
        authorize_url: "https://www.tiktok.com/v2/auth/authorize/",
        token_url: "https://open.tiktokapis.com/v2/oauth/token/",
        scopes: &["user.info.basic", "video.list"],
        scope_sep: ",",
        extra_auth_params: &[],
    },
    // Composio-only slots: the generic Connect Link flow fills these. Direct
    // OAuth (no COMPOSIO_API_KEY) is intentionally not configured.
    Provider {
        id: "linkedin",
        name: "LinkedIn",
        cred_key: "",
        authorize_url: "",
        token_url: "",
        scopes: &[],
        scope_sep: " ",
        extra_auth_params: &[],
    },
    Provider {
        id: "pinterest",
        name: "Pinterest",
        cred_key: "",
        authorize_url: "",
        token_url: "",
        scopes: &[],
        scope_sep: " ",
        extra_auth_params: &[],
    },
    Provider {
        id: "google_business",
        name: "Google Business",
        cred_key: "",
        authorize_url: "",
        token_url: "",
        scopes: &[],
        scope_sep: " ",
        extra_auth_params: &[],
    },
    Provider {
        id: "x",
        name: "X",
        cred_key: "",
        authorize_url: "",
        token_url: "",
        scopes: &[],
        scope_sep: " ",
        extra_auth_params: &[],
    },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Google OpenID Connect login (separate from the YouTube data connection).
pub const GOOGLE_LOGIN: Provider = Provider {
    id: "google-login",
    name: "Google",
    cred_key: "google",
    authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
    token_url: "https://oauth2.googleapis.com/token",
    scopes: &["openid", "email", "profile"],
    scope_sep: " ",
    extra_auth_params: &[("access_type", "online"), ("prompt", "select_account")],
};

/// GitHub OAuth login (separate from any repository integration).
pub const GITHUB_LOGIN: Provider = Provider {
    id: "github-login",
    name: "GitHub",
    cred_key: "github",
    authorize_url: "https://github.com/login/oauth/authorize",
    token_url: "https://github.com/login/oauth/access_token",
    scopes: &["read:user", "user:email"],
    scope_sep: " ",
    extra_auth_params: &[],
};

/// OAuth client credentials + URLs (from the environment; empty ⇒ mock mode).
#[derive(Clone)]
pub struct OauthSettings {
    pub public_url: String,
    pub frontend_url: String,
    /// Graph API base used for Meta account/live calls. Overridable with
    /// `META_GRAPH_BASE` so staging and tests can point at a fake Graph.
    pub graph_base: String,
    client_ids: HashMap<String, String>,
    client_secrets: HashMap<String, String>,
    client: reqwest::Client,
}

impl std::fmt::Debug for OauthSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print client secrets.
        let configured: Vec<&str> = self
            .client_ids
            .keys()
            .filter(|key| self.client_secrets.get(*key).is_some_and(|s| !s.is_empty()))
            .map(String::as_str)
            .collect();
        f.debug_struct("OauthSettings")
            .field("public_url", &self.public_url)
            .field("frontend_url", &self.frontend_url)
            .field("configured", &configured)
            .finish()
    }
}

impl OauthSettings {
    /// Shared HTTP client (connect/read timeouts), used by the live mirror too.
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn from_env() -> Self {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        let mut client_ids = HashMap::new();
        let mut client_secrets = HashMap::new();
        for (key, id_var, secret_var) in [
            ("meta", "META_APP_ID", "META_APP_SECRET"),
            ("google", "GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET"),
            ("github", "GITHUB_CLIENT_ID", "GITHUB_CLIENT_SECRET"),
            ("tiktok", "TIKTOK_CLIENT_KEY", "TIKTOK_CLIENT_SECRET"),
            ("threads", "THREADS_APP_ID", "THREADS_APP_SECRET"),
        ] {
            client_ids.insert(key.to_string(), env(id_var));
            client_secrets.insert(key.to_string(), env(secret_var));
        }
        Self {
            public_url: std::env::var("PUBLIC_URL")
                .unwrap_or_else(|_| "http://localhost:8787".into()),
            frontend_url: std::env::var("FRONTEND_URL")
                .unwrap_or_else(|_| "http://localhost:5173".into()),
            graph_base: std::env::var("META_GRAPH_BASE")
                .ok()
                .map(|v| v.trim().trim_end_matches('/').to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| GRAPH.to_string()),
            client_ids,
            client_secrets,
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    pub fn credentials(&self, p: &Provider) -> Option<(&str, &str)> {
        let id = self.client_ids.get(p.cred_key)?.as_str();
        let secret = self.client_secrets.get(p.cred_key)?.as_str();
        (!id.is_empty() && !secret.is_empty()).then_some((id, secret))
    }

    /// Points Meta calls at another Graph-compatible base (tests, staging).
    pub fn set_graph_base(&mut self, base: &str) {
        self.graph_base = base.trim_end_matches('/').to_string();
    }

    /// Inject or replace credentials at runtime (used by tests and future admin config).
    pub fn set_credentials(&mut self, cred_key: &str, client_id: &str, client_secret: &str) {
        self.client_ids
            .insert(cred_key.to_string(), client_id.to_string());
        self.client_secrets
            .insert(cred_key.to_string(), client_secret.to_string());
    }

    pub fn configured(&self, p: &Provider) -> bool {
        self.credentials(p).is_some()
    }

    pub fn callback_url(&self, p: &Provider) -> String {
        format!(
            "{}/api/oauth/{}/callback",
            self.public_url.trim_end_matches('/'),
            p.id
        )
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OAuthState {
    pub platform: String,
    pub created: DateTime<Utc>,
    /// Workspace the connect flow was started from; the callback connects the
    /// account into this workspace only.
    #[serde(default)]
    pub workspace_id: String,
    /// Account that started the flow. The callback requires the same browser
    /// session (when auth is on), in addition to the state cookie.
    #[serde(default)]
    pub account: String,
}

/// An unfinished OAuth connect: the provider returned several connectable
/// accounts and the user has not chosen one yet. Memory-only (never
/// persisted, never sent to clients — the user token stays server-side).
#[derive(Debug, Clone)]
pub struct PendingPick {
    pub platform: String,
    pub token: String,
    pub accounts: Vec<Account>,
    pub created: DateTime<Utc>,
    /// Workspace the connect flow was started from.
    pub workspace_id: String,
    /// Account that started the flow (empty for demo/operator).
    pub account: String,
}

/// How long a pending page pick stays valid.
pub const PICK_TTL_MIN: i64 = 10;

impl OAuthState {
    pub fn new(platform: &str, workspace_id: &str) -> Self {
        Self {
            platform: platform.to_string(),
            created: Utc::now(),
            workspace_id: workspace_id.to_string(),
            account: String::new(),
        }
    }
}

// ---- handlers ----

/// Mock OAuth is for local/demo/test setups only. A production deployment
/// (auth required and `DEMO_MODE` unset) must never advertise or accept an
/// unauthenticated mock connect flow.
fn mock_flow_allowed(store: &Store) -> bool {
    store.demo_mode || !store.setup.auth_required
}

/// `GET /api/oauth/{platform}` — tells the frontend which flow to show.
pub async fn status(
    State(s): State<AppState>,
    Path(platform): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let p = provider(&platform).ok_or_else(|| ApiError::not_found("unknown platform"))?;
    let store = s.read().await;
    if store.composio.configured() {
        let host = Url::parse(&store.composio.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string));
        return Ok(Json(json!({
            "platform": p.id,
            "mode": "redirect",
            "configured": true,
            "authorizeHost": host,
        })));
    }
    let configured = store.oauth.configured(p);
    let mode = if configured {
        "redirect"
    } else if mock_flow_allowed(&store) {
        "mock"
    } else {
        "disabled"
    };
    Ok(Json(json!({
        "platform": p.id,
        "mode": mode,
        "configured": configured,
        "authorizeHost": Url::parse(p.authorize_url).ok().and_then(|u| u.host_str().map(str::to_string)),
    })))
}

/// Scopes sent to the provider. Instagram publishing is opt-in because an
/// unapproved scope makes the whole Meta login fail; turn it on only after the
/// app has `instagram_content_publish` approved.
fn requested_scopes(p: &Provider) -> Vec<&'static str> {
    let mut scopes: Vec<&'static str> = p.scopes.to_vec();
    if p.id == "meta"
        && std::env::var("META_INSTAGRAM_PUBLISH")
            .map(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false)
    {
        scopes.push("instagram_content_publish");
    }
    scopes
}

fn oauth_scope(p: &Provider) -> String {
    requested_scopes(p).join(p.scope_sep)
}

/// `GET /api/oauth/{platform}/start` — begins the flow (creates the CSRF `state`).
/// Gated by `platforms.manage` when `authRequired` is on. The callback cannot be
/// header-gated (it is a browser redirect) — it is protected by the single-use
/// CSPRNG `state`.
pub async fn start(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(platform): Path<String>,
) -> Result<Response, ApiError> {
    let p = provider(&platform).ok_or_else(|| ApiError::not_found("unknown platform"))?;
    let mut store = s.write().await;
    crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
    // The account lands in the workspace that started the flow.
    let workspace_id = crate::handlers::active_workspace_id(&store, &headers)?;
    let account = crate::handlers::current_account(&store, &headers).unwrap_or_default();
    if store.composio.configured() {
        let settings = store.composio.clone();
        // Direct browser navigation gets a 303 straight to the Connect Link
        // (and the binding cookie); the SPA's fetch still gets JSON.
        let wants_html = headers
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/html"));
        drop(store);
        return composio_start(&s, settings, p, workspace_id, account, wants_html).await;
    }
    store.prune_ephemeral();
    let Some(client_id) = store.oauth.credentials(p).map(|(id, _)| id.to_string()) else {
        if !mock_flow_allowed(&store) {
            return Err(ApiError::bad_request(
                "OAuth is disabled: provider credentials are not configured",
            ));
        }
        return Ok(Json(json!({ "mode": "mock" })).into_response());
    };
    let state = format!("st-{}", random_hex(16));
    store.oauth_states.insert(
        state.clone(),
        OAuthState {
            platform: p.id.to_string(),
            created: Utc::now(),
            workspace_id,
            account,
        },
    );
    let redirect_uri = store.oauth.callback_url(p);
    let mut url =
        Url::parse(p.authorize_url).map_err(|_| ApiError::bad_request("invalid authorize url"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client_id);
        q.append_pair("redirect_uri", &redirect_uri);
        q.append_pair("response_type", "code");
        q.append_pair("scope", &oauth_scope(p));
        q.append_pair("state", &state);
        for (k, v) in p.extra_auth_params {
            q.append_pair(k, v);
        }
    }
    let mut response = Json(json!({ "mode": "redirect", "url": url.to_string() })).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&state_cookie(&state)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

/// `GET /api/composio/toolkits` — dynamic social connector catalog.
pub async fn composio_toolkits(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let settings = {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        if !store.composio.configured() {
            return Err(ApiError::bad_request(
                "Composio is not configured on this server",
            ));
        }
        store.composio.clone()
    };
    let toolkits = settings
        .list_social_toolkits()
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    Ok(Json(json!({ "toolkits": toolkits })))
}

/// `POST /api/composio/{toolkit}/connect` — Connect Link for any toolkit.
/// Managed toolkits work immediately; unmanaged toolkits need an Auth Config.
pub async fn composio_connect(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(toolkit): Path<String>,
) -> Result<Response, ApiError> {
    if toolkit.is_empty()
        || !toolkit
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(ApiError::bad_request("invalid Composio toolkit slug"));
    }
    let (settings, workspace_id, account) = {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        let workspace_id = crate::handlers::active_workspace_id(&store, &headers)?;
        crate::handlers::ensure_workspace_owner(&store, &headers, &workspace_id)?;
        if !store.composio.configured() {
            return Err(ApiError::bad_request(
                "Composio is not configured on this server",
            ));
        }
        store.prune_ephemeral();
        (
            store.composio.clone(),
            workspace_id,
            crate::handlers::current_account(&store, &headers).unwrap_or_default(),
        )
    };
    let platform_id = crate::composio::platform_for_toolkit(&toolkit)
        .unwrap_or(&toolkit)
        .to_string();
    let owner = crate::composio::owner_id(&workspace_id);
    let session_id = settings
        .create_session(&owner, &[toolkit.as_str()])
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    let (token, redirect_url) = composio_pending_link_generic(
        &s,
        &settings,
        &platform_id,
        &toolkit,
        &session_id,
        &workspace_id,
        &account,
    )
    .await?;
    Ok(composio_start_response(&redirect_url, &token))
}

async fn composio_pending_link_generic(
    state: &AppState,
    settings: &crate::composio::ComposioSettings,
    platform: &str,
    toolkit: &str,
    session_id: &str,
    workspace_id: &str,
    account: &str,
) -> Result<(String, String), ApiError> {
    let base = if settings.public_url.is_empty() {
        settings.frontend_url.clone()
    } else {
        settings.public_url.clone()
    };
    if base.is_empty() {
        return Err(ApiError::bad_request(
            "PUBLIC_URL or FRONTEND_URL must be set for Composio connections",
        ));
    }
    let token = format!("cc-{}", random_hex(16));
    let callback_url = format!("{base}/api/composio/complete/{token}");
    let (redirect_url, connected_account_id) = settings
        .create_link(session_id, toolkit, &callback_url)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    let pending = crate::composio::PendingConnect {
        token: token.clone(),
        platform: platform.to_string(),
        toolkit: toolkit.to_string(),
        session_id: session_id.to_string(),
        connected_account_id,
        workspace_id: workspace_id.to_string(),
        account: account.to_string(),
        created: Utc::now(),
        next_toolkit: None,
    };
    let mut store = state.write().await;
    store.prune_ephemeral();
    store.composio_pending.insert(token.clone(), pending);
    Ok((token, redirect_url))
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

// ---- Composio Connect Links ----

/// Creates the first link for a platform and a browser-bound pending token.
async fn composio_start(
    state: &AppState,
    settings: crate::composio::ComposioSettings,
    provider: &'static Provider,
    workspace_id: String,
    account: String,
    wants_html: bool,
) -> Result<Response, ApiError> {
    let mut toolkits = crate::composio::toolkits_for(provider.id);
    if toolkits.is_empty() {
        return Err(ApiError::bad_request(
            "this platform has no Composio connector yet",
        ));
    }
    // Reconnect only what is missing: a Meta re-run after Facebook succeeded
    // must go straight to Instagram.
    let active: Vec<String> = {
        let store = state.read().await;
        store
            .workspace(&workspace_id)
            .and_then(|workspace| {
                workspace
                    .connections
                    .iter()
                    .find(|connection| connection.id == provider.id)
            })
            .map(|connection| {
                connection
                    .composio_accounts
                    .iter()
                    .filter(|account| account.status.eq_ignore_ascii_case("ACTIVE"))
                    .map(|account| account.toolkit.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    toolkits.retain(|toolkit| !active.contains(&toolkit.to_string()));
    if toolkits.is_empty() {
        return Ok(redirect_to_frontend(
            &settings.frontend_url,
            &format!("oauth={}&status=ok", provider.id),
        )
        .into_response());
    }
    let owner = crate::composio::owner_id(&workspace_id);
    let session_id = settings
        .create_session(&owner, &toolkits)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    let next = toolkits.get(1).map(|toolkit| toolkit.to_string());
    let (token, redirect_url) = composio_pending_link(
        state,
        &settings,
        provider.id,
        toolkits[0],
        &session_id,
        &workspace_id,
        &account,
        next,
    )
    .await?;
    if wants_html {
        Ok(composio_redirect_response(&redirect_url, &token))
    } else {
        Ok(composio_start_response(&redirect_url, &token))
    }
}

/// `GET /api/oauth/{platform}/complete/{token}` — Composio redirect target.
/// The token is bound to the browser by an HttpOnly cookie, exactly like the
/// direct OAuth `state` flow.
pub async fn composio_complete(
    State(s): State<AppState>,
    Path((platform, token)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let p = provider(&platform).ok_or_else(|| ApiError::not_found("unknown platform"))?;
    if crate::handlers::cookie_value(&headers, STATE_COOKIE) != Some(token.as_str()) {
        return Err(ApiError::bad_request(
            "Composio connect token does not match this browser",
        ));
    }
    let (settings, pending) = load_composio_pending(&s, &token).await?;
    if pending.platform != p.id {
        return Err(ApiError::bad_request(
            "Composio connect link does not match this platform",
        ));
    }
    composio_finish(&s, settings, pending, p.id, &token).await
}

/// Generic completion for any Composio toolkit (no hard-coded Provider).
pub async fn composio_complete_generic(
    State(s): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if crate::handlers::cookie_value(&headers, STATE_COOKIE) != Some(token.as_str()) {
        return Err(ApiError::bad_request(
            "Composio connect token does not match this browser",
        ));
    }
    let (settings, pending) = load_composio_pending(&s, &token).await?;
    let platform_id = pending.platform.clone();
    composio_finish(&s, settings, pending, &platform_id, &token).await
}

async fn load_composio_pending(
    s: &AppState,
    token: &str,
) -> Result<
    (
        crate::composio::ComposioSettings,
        crate::composio::PendingConnect,
    ),
    ApiError,
> {
    let mut store = s.write().await;
    store.prune_ephemeral();
    let pending = store
        .composio_pending
        .get(token)
        .cloned()
        .ok_or_else(|| ApiError::bad_request("invalid or expired Composio connect link"))?;
    Ok((store.composio.clone(), pending))
}

async fn composio_finish(
    s: &AppState,
    settings: crate::composio::ComposioSettings,
    pending: crate::composio::PendingConnect,
    platform_id: &str,
    token: &str,
) -> Result<Response, ApiError> {
    let mut account = None;
    let mut last_error = String::new();
    for attempt in 0..10 {
        match settings.get_account(&pending.connected_account_id).await {
            Ok(found) => {
                let status = found.status.to_ascii_uppercase();
                if found.is_active() {
                    account = Some(found);
                    break;
                }
                if matches!(status.as_str(), "FAILED" | "EXPIRED" | "REVOKED") {
                    last_error = format!("connection ended: {status}");
                    break;
                }
            }
            Err(error) => {
                last_error = error;
                break;
            }
        }
        if attempt < 9 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    let Some(account) = account else {
        let mut store = s.write().await;
        store.composio_pending.remove(token);
        drop(store);
        settings.delete_session(&pending.session_id).await;
        return Ok(composio_error_redirect(
            &settings.frontend_url,
            platform_id,
            if last_error.is_empty() {
                "the provider did not finish connecting — try again"
            } else {
                &last_error
            },
        ));
    };

    let (handle, external_id) = composio_identity(
        &settings,
        &pending.workspace_id,
        &pending.toolkit,
        &account.id,
    )
    .await;

    {
        let mut store = s.write().await;
        if store.workspace(&pending.workspace_id).is_none() {
            drop(store);
            settings.delete_session(&pending.session_id).await;
            return Ok(workspace_gone_redirect(&settings.frontend_url, platform_id).into_response());
        }
        let workspace = store
            .workspace_mut(&pending.workspace_id)
            .ok_or_else(|| ApiError::not_found("workspace not found"))?;
        if !workspace.connections.iter().any(|c| c.id == platform_id) {
            workspace
                .connections
                .push(crate::model::PlatformConnection {
                    id: platform_id.into(),
                    status: "disconnected".into(),
                    handle: String::new(),
                    external_id: String::new(),
                    scopes: vec![],
                    token_type: "composio".into(),
                    expires_at: None,
                    last_sync: None,
                    media_count: 0,
                    note: String::new(),
                    provider: "composio".into(),
                    composio_accounts: vec![],
                });
        }
        if let Some(connection) = workspace
            .connections
            .iter_mut()
            .find(|c| c.id == platform_id)
        {
            connection.set_composio_account(crate::model::ComposioConnection {
                toolkit: pending.toolkit.clone(),
                connected_account_id: account.id.clone(),
                status: account.status.clone(),
                handle,
                external_id,
                connected_at: stamp(),
            });
            connection.last_sync = Some(stamp());
        }
    }

    let toolkits = crate::composio::toolkits_for(platform_id);
    let next = toolkits
        .iter()
        .position(|toolkit| *toolkit == pending.toolkit)
        .and_then(|index| toolkits.get(index + 1).copied());
    if let Some(next_toolkit) = next {
        // Keep the browser in the same flow: authorize the second toolkit
        // without sending the user back to the connections screen.
        let next_after = toolkits
            .iter()
            .position(|toolkit| *toolkit == next_toolkit)
            .and_then(|index| toolkits.get(index + 1).map(|toolkit| toolkit.to_string()));
        let (next_token, next_url) = composio_pending_link(
            s,
            &settings,
            platform_id,
            next_toolkit,
            &pending.session_id,
            &pending.workspace_id,
            &pending.account,
            next_after,
        )
        .await?;
        return Ok(composio_redirect_response(&next_url, &next_token));
    }

    settings.delete_session(&pending.session_id).await;
    {
        let mut store = s.write().await;
        store.composio_pending.remove(token);
    }
    tracing::info!(
        platform = platform_id,
        workspace = %pending.workspace_id,
        "composio connection established"
    );
    if platform_id == "meta" {
        let state = s.clone();
        let workspace_id = pending.workspace_id.clone();
        tokio::spawn(async move {
            if let Err(error) = crate::live::refresh_workspace(&state, &workspace_id).await {
                tracing::warn!(%error, "post-connect live refresh failed");
            }
        });
    }
    Ok(redirect_to_frontend(
        &settings.frontend_url,
        &format!("oauth={}&status=ok", platform_id),
    )
    .into_response())
}

#[allow(clippy::too_many_arguments)]
async fn composio_pending_link(
    state: &AppState,
    settings: &crate::composio::ComposioSettings,
    platform: &str,
    toolkit: &str,
    session_id: &str,
    workspace_id: &str,
    account: &str,
    next_toolkit: Option<String>,
) -> Result<(String, String), ApiError> {
    let base = if settings.public_url.is_empty() {
        settings.frontend_url.clone()
    } else {
        settings.public_url.clone()
    };
    if base.is_empty() {
        return Err(ApiError::bad_request(
            "PUBLIC_URL or FRONTEND_URL must be set for Composio connections",
        ));
    }
    let token = format!("cc-{}", random_hex(16));
    let callback_url = format!("{base}/api/oauth/{platform}/complete/{token}");
    let (redirect_url, connected_account_id) = settings
        .create_link(session_id, toolkit, &callback_url)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    let pending = crate::composio::PendingConnect {
        token: token.clone(),
        platform: platform.to_string(),
        toolkit: toolkit.to_string(),
        session_id: session_id.to_string(),
        connected_account_id,
        workspace_id: workspace_id.to_string(),
        account: account.to_string(),
        created: Utc::now(),
        next_toolkit,
    };
    let mut store = state.write().await;
    store.prune_ephemeral();
    store.composio_pending.insert(token.clone(), pending);
    Ok((token, redirect_url))
}

fn composio_start_response(url: &str, token: &str) -> Response {
    let mut response = Json(json!({ "mode": "redirect", "url": url })).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&state_cookie(token)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn composio_redirect_response(url: &str, token: &str) -> Response {
    let mut response = Redirect::to(url).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&state_cookie(token)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn composio_error_redirect(frontend_url: &str, platform: &str, reason: &str) -> Response {
    redirect_to_frontend(
        frontend_url,
        &format!(
            "oauth={}&status=error&reason={}",
            platform,
            url_escape(&truncate(reason, 300))
        ),
    )
    .into_response()
}

/// Best-effort display identity for a fresh connected account. Connections
/// still succeed if the provider does not answer; the UI shows the toolkit
/// name until the next sync fills it in.
async fn composio_identity(
    settings: &crate::composio::ComposioSettings,
    workspace_id: &str,
    toolkit: &str,
    account_id: &str,
) -> (String, String) {
    let owner = crate::composio::owner_id(workspace_id);
    let result = match toolkit {
        "facebook" => {
            settings
                .execute(
                    "FACEBOOK_LIST_MANAGED_PAGES",
                    &owner,
                    account_id,
                    json!({ "fields": "id,name,link,tasks", "limit": 100 }),
                )
                .await
                .map(|data| {
                    let pages = crate::composio::find_array(&data, "data", 3)
                        .or_else(|| data.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let preferred = pages
                        .iter()
                        .find(|page| {
                            page.get("tasks")
                                .and_then(Value::as_array)
                                .is_some_and(|tasks| {
                                    tasks.iter().any(|task| {
                                        matches!(
                                            task.as_str(),
                                            Some("CREATE_CONTENT") | Some("MANAGE")
                                        )
                                    })
                                })
                        })
                        .or_else(|| pages.first());
                    preferred
                        .and_then(|page| {
                            let id =
                                crate::composio::find_string(page, "id", 2)?.to_string();
                            let link = crate::composio::find_string(page, "link", 2)
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    format!("https://www.facebook.com/{id}")
                                });
                            Some((link, id))
                        })
                        .unwrap_or_default()
                })
        }
        "instagram" => settings
            .execute(
                "INSTAGRAM_GET_USER_INFO",
                &owner,
                account_id,
                json!({
                    "fields": "id,username,name,followers_count,media_count",
                    "ig_user_id": "me"
                }),
            )
            .await
            .map(|data| {
                let id = crate::composio::find_string(&data, "id", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let username = crate::composio::find_string(&data, "username", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let handle = if username.is_empty() {
                    String::new()
                } else {
                    format!("https://www.instagram.com/{username}")
                };
                (handle, id)
            }),
        "linkedin" => settings
            .execute("LINKEDIN_GET_MY_INFO", &owner, account_id, json!({}))
            .await
            .map(|data| {
                let id = crate::composio::find_string(&data, "sub", 4)
                    .or_else(|| crate::composio::find_string(&data, "id", 4))
                    .map(str::to_string)
                    .unwrap_or_default();
                let name = crate::composio::find_string(&data, "name", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                (name, id)
            }),
        "pinterest" => settings
            .execute("PINTEREST_GET_PROFILE", &owner, account_id, json!({}))
            .await
            .map(|data| {
                let id = crate::composio::find_string(&data, "id", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let username = crate::composio::find_string(&data, "username", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let handle = if username.is_empty() {
                    String::new()
                } else {
                    format!("https://www.pinterest.com/{username}")
                };
                (handle, id)
            }),
        "threads" => settings
            .execute("THREADS_GET_MY_PROFILE", &owner, account_id, json!({}))
            .await
            .map(|data| {
                let id = crate::composio::find_string(&data, "id", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let username = crate::composio::find_string(&data, "username", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let handle = if username.is_empty() {
                    String::new()
                } else {
                    format!("https://www.threads.com/@{username}")
                };
                (handle, id)
            }),
        "youtube" => settings
            .execute(
                "YOUTUBE_LIST_CHANNELS",
                &owner,
                account_id,
                json!({ "mine": true, "part": "snippet,statistics", "maxResults": 5 }),
            )
            .await
            .map(|data| {
                let items = crate::composio::find_array(&data, "items", 3)
                    .or_else(|| data.as_array())
                    .cloned()
                    .unwrap_or_default();
                let first = items.first();
                let id = first
                    .and_then(|item| crate::composio::find_string(item, "id", 2))
                    .map(str::to_string)
                    .unwrap_or_default();
                let name = first
                    .and_then(|item| {
                        crate::composio::find_string(item, "customUrl", 3)
                            .or_else(|| crate::composio::find_string(item, "title", 3))
                    })
                    .map(str::to_string)
                    .unwrap_or_default();
                let handle = if name.is_empty() {
                    String::new()
                } else {
                    format!("https://www.youtube.com/{name}")
                };
                (handle, id)
            }),
        "tiktok" => settings
            .execute(
                "TIKTOK_GET_USER_STATS",
                &owner,
                account_id,
                json!({
                    "fields": ["open_id", "username", "display_name", "follower_count", "video_count"]
                }),
            )
            .await
            .map(|data| {
                let id = crate::composio::find_string(&data, "open_id", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let username = crate::composio::find_string(&data, "username", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let display = crate::composio::find_string(&data, "display_name", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let handle = if !username.is_empty() {
                    format!("https://www.tiktok.com/@{username}")
                } else if !display.is_empty() {
                    display
                } else {
                    String::new()
                };
                (handle, id)
            }),
        "twitter" => settings
            .execute(
                "TWITTER_USER_LOOKUP_ME",
                &owner,
                account_id,
                json!({ "user_fields": ["id", "name", "username"] }),
            )
            .await
            .map(|data| {
                let id = crate::composio::find_string(&data, "id", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let username = crate::composio::find_string(&data, "username", 4)
                    .map(str::to_string)
                    .unwrap_or_default();
                let handle = if username.is_empty() {
                    // The connection still succeeds; the UI falls back to the
                    // toolkit name until the next sync fills the handle in.
                    String::new()
                } else {
                    format!("https://x.com/{username}")
                };
                (handle, id)
            }),
        _ => Ok((String::new(), String::new())),
    };
    match result {
        Ok((handle, id)) => (handle, id),
        Err(error) => {
            tracing::warn!(toolkit, %error, "composio identity lookup failed");
            (String::new(), String::new())
        }
    }
}

/// `GET /api/oauth/{platform}/callback` — provider redirect target.
pub async fn callback(
    State(s): State<AppState>,
    Path(platform): Path<String>,
    headers: HeaderMap,
    AppQuery(q): AppQuery<CallbackQuery>,
) -> Result<Redirect, ApiError> {
    let p = provider(&platform).ok_or_else(|| ApiError::not_found("unknown platform"))?;

    // Validate (and consume) the single-use state under a short lock, then
    // release it before any network I/O.
    let (oauth, workspace_id, mock_allowed, starter_account) = {
        let mut store = s.write().await;
        store.prune_ephemeral();
        let state = q
            .state
            .clone()
            .ok_or_else(|| ApiError::bad_request("missing state"))?;
        // The state must belong to this browser, not just to the server. This
        // blocks an attacker-supplied authorize URL from attaching the
        // victim's provider account to the attacker's workspace.
        if crate::handlers::cookie_value(&headers, STATE_COOKIE) != Some(state.as_str()) {
            return Err(ApiError::bad_request(
                "OAuth state does not match this browser",
            ));
        }
        let entry = store
            .oauth_states
            .get(&state)
            .cloned()
            .ok_or_else(|| ApiError::bad_request("invalid or expired state"))?;
        if entry.platform != p.id {
            return Err(ApiError::bad_request("state does not match platform"));
        }
        if Utc::now() - entry.created > ChronoDuration::minutes(STATE_TTL_MIN) {
            store.oauth_states.remove(&state);
            return Err(ApiError::bad_request("state expired"));
        }
        // Belt-and-braces: when auth is on, the callback browser must still be
        // the same signed-in account that started the flow.
        if store.setup.auth_required
            && !entry.account.is_empty()
            && crate::handlers::current_account(&store, &headers)
                .as_deref()
                .is_none_or(|email| !email.eq_ignore_ascii_case(&entry.account))
        {
            return Err(ApiError::forbidden(
                "this OAuth flow was started by a different account",
            ));
        }
        store.oauth_states.remove(&state);
        let workspace_id = entry.workspace_id.clone();
        // The workspace may have been deleted mid-flow. Never attach the
        // provider token to a different workspace: fail closed and make the
        // user reconnect from a live workspace.
        if store.workspace(&workspace_id).is_none() {
            tracing::warn!(
                platform = p.id,
                workspace = %workspace_id,
                "oauth callback for a deleted workspace — refusing to attach the token elsewhere"
            );
            let oauth = store.oauth.clone();
            return Ok(workspace_gone_redirect(&oauth.frontend_url, p.id));
        }
        (
            store.oauth.clone(),
            workspace_id,
            mock_flow_allowed(&store),
            entry.account.clone(),
        )
    };

    enum Outcome {
        Accounts(Vec<Account>, String, Option<i64>, String, Option<i64>),
        MockConnected,
        Failed(String),
    }

    let outcome = if let Some(err) = q.error.clone() {
        Outcome::Failed(q.error_description.clone().unwrap_or(err))
    } else if oauth.configured(p) {
        match exchange_code(p, &oauth, q.code.as_deref().unwrap_or_default()).await {
            Ok((access_token, expires_in, refresh_token, refresh_expires)) => {
                match fetch_accounts(p, &oauth, &access_token).await {
                    Ok(accounts) => Outcome::Accounts(
                        accounts,
                        access_token,
                        expires_in,
                        refresh_token,
                        refresh_expires,
                    ),
                    Err(e) => Outcome::Failed(e),
                }
            }
            Err(e) => Outcome::Failed(e),
        }
    } else if !mock_allowed {
        Outcome::Failed("OAuth is disabled: provider credentials are not configured".into())
    } else if q.code.is_some() {
        Outcome::MockConnected
    } else {
        Outcome::Failed("missing authorization code".into())
    };

    // Set when a connection was established and the first live mirror should be
    // pulled once the store lock is released.
    let mut refresh_after: Option<String> = None;
    match outcome {
        Outcome::Accounts(accounts, token, expires_in, refresh_token, refresh_expires) => {
            let mut store = s.write().await;
            if store.workspace(&workspace_id).is_none() {
                tracing::warn!(
                    platform = p.id,
                    workspace = %workspace_id,
                    "oauth callback for a workspace deleted mid-flow — refusing to attach the token elsewhere"
                );
                return Ok(workspace_gone_redirect(&oauth.frontend_url, p.id));
            }
            if accounts.len() == 1 {
                if let Some(mut account) = accounts.into_iter().next() {
                    if let Some(secs) = expires_in {
                        account.expires_at = Some(expires_at_from(secs));
                    }
                    apply_account(&mut store, &workspace_id, p, account);
                    // The user token first (ads and other user-level calls), then
                    // the Page token for Page content — fetched without the lock.
                    store.set_platform_token(&workspace_id, p.id, &token);
                    store.set_platform_token(&workspace_id, &format!("{}#user", p.id), &token);
                    if !refresh_token.is_empty() {
                        store.set_platform_token(
                            &workspace_id,
                            &format!("{}#refresh", p.id),
                            &refresh_token,
                        );
                        if let Some(secs) = refresh_expires {
                            store.set_platform_token(
                                &workspace_id,
                                &format!("{}#refresh_expires", p.id),
                                &secs.to_string(),
                            );
                        }
                    }
                    let page_id = store
                        .workspace(&workspace_id)
                        .and_then(|w| w.connections.iter().find(|c| c.id == p.id))
                        .map(|c| c.external_id.clone())
                        .unwrap_or_default();
                    drop(store);
                    store_page_token(&s, p, &workspace_id, &token, &page_id).await;
                    refresh_after = Some(workspace_id.clone());
                }
            } else {
                // Several connectable accounts: park the token server-side and
                // let the user pick one in the app.
                store.prune_ephemeral();
                let pick = format!("pick-{}", random_hex(16));
                store.oauth_picks.insert(
                    pick.clone(),
                    PendingPick {
                        platform: p.id.to_string(),
                        token,
                        accounts,
                        created: Utc::now(),
                        workspace_id: workspace_id.clone(),
                        account: starter_account.clone(),
                    },
                );
                return Ok(redirect_to_frontend(
                    &oauth.frontend_url,
                    &format!("oauth={}&status=pick&pick={pick}", p.id),
                ));
            }
        }
        Outcome::MockConnected => {
            let mut store = s.write().await;
            if store.workspace(&workspace_id).is_none() {
                tracing::warn!(
                    platform = p.id,
                    workspace = %workspace_id,
                    "oauth callback for a workspace deleted mid-flow — refusing to attach the token elsewhere"
                );
                return Ok(workspace_gone_redirect(&oauth.frontend_url, p.id));
            }
            if mark_connected(&mut store, &workspace_id, p.id).is_none() {
                return Err(ApiError::not_found("platform not found"));
            }
        }
        Outcome::Failed(reason) => {
            tracing::warn!(
                platform = p.id,
                reason = %redact_secrets(&reason),
                "oauth callback failed"
            );
            let message = user_facing_reason(&reason);
            return Ok(redirect_to_frontend(
                &oauth.frontend_url,
                &format!(
                    "oauth={}&status=error&reason={}",
                    p.id,
                    url_escape(&truncate(&message, 300))
                ),
            ));
        }
    }

    if let Some(workspace_id) = refresh_after {
        spawn_live_refresh(&s, p, &workspace_id);
    }
    tracing::info!(platform = p.id, "oauth connection established");
    Ok(redirect_to_frontend(
        &oauth.frontend_url,
        &format!("oauth={}&status=ok", p.id),
    ))
}

/// Pulls the first live mirror in the background so the redirect back to the
/// app is not blocked by Graph calls (they can take seconds).
fn spawn_live_refresh(state: &AppState, provider: &Provider, workspace_id: &str) {
    if provider.id != "meta" {
        return;
    }
    let state = state.clone();
    let workspace_id = workspace_id.to_string();
    tokio::spawn(async move {
        if let Err(error) = crate::live::refresh_workspace(&state, &workspace_id).await {
            tracing::warn!(
                workspace = %workspace_id,
                error = %redact_secrets(&error),
                "initial live refresh failed"
            );
        }
    });
}

#[derive(Debug, Deserialize)]
pub struct PendingQuery {
    pub pick: Option<String>,
}

/// `GET /api/oauth/{platform}/pending?pick=…` — lists the connect candidates
/// waiting for a choice. The stored user token is never exposed.
pub async fn pending_pick(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(platform): Path<String>,
    AppQuery(q): AppQuery<PendingQuery>,
) -> Result<Json<Value>, ApiError> {
    let p = provider(&platform).ok_or_else(|| ApiError::not_found("unknown platform"))?;
    let pick = q
        .pick
        .clone()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("missing pick id"))?;
    let store = s.read().await;
    if !crate::handlers::has_read_access(&store, &headers) {
        return Err(ApiError::unauthorized("authentication required"));
    }
    let Some(entry) = store.oauth_picks.get(&pick) else {
        return Err(ApiError::not_found("unknown or expired pick"));
    };
    if entry.platform != p.id {
        return Err(ApiError::bad_request("pick does not match platform"));
    }
    let account = crate::handlers::current_account(&store, &headers);
    if !entry.account.is_empty()
        && account
            .as_deref()
            .is_some_and(|email| !email.eq_ignore_ascii_case(&entry.account))
    {
        return Err(ApiError::not_found("unknown or expired pick"));
    }
    if !store
        .workspace(&entry.workspace_id)
        .is_some_and(|w| w.visible_to(account.as_deref()))
    {
        return Err(ApiError::not_found("unknown or expired pick"));
    }
    if Utc::now() - entry.created > ChronoDuration::minutes(PICK_TTL_MIN) {
        return Err(ApiError::bad_request("pick expired — reconnect"));
    }
    Ok(Json(json!({
        "platform": p.id,
        "accounts": entry
            .accounts
            .iter()
            .map(|a| json!({ "handle": a.handle, "external_id": a.external_id }))
            .collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Deserialize)]
pub struct ChooseBody {
    pub pick: String,
    pub external_id: String,
}

/// `POST /api/oauth/{platform}/choose` — finalizes a pending pick by
/// connecting the chosen account.
pub async fn choose_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(platform): Path<String>,
    AppJson(body): AppJson<ChooseBody>,
) -> Result<Json<Value>, ApiError> {
    let p = provider(&platform).ok_or_else(|| ApiError::not_found("unknown platform"))?;
    let mut store = s.write().await;
    crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
    let caller = crate::handlers::current_account(&store, &headers);
    let entry = store
        .oauth_picks
        .get(&body.pick)
        .cloned()
        .ok_or_else(|| ApiError::not_found("unknown or expired pick"))?;
    if entry.platform != p.id {
        return Err(ApiError::bad_request("pick does not match platform"));
    }
    if Utc::now() - entry.created > ChronoDuration::minutes(PICK_TTL_MIN) {
        store.oauth_picks.remove(&body.pick);
        return Err(ApiError::bad_request("pick expired — reconnect"));
    }
    // The pick belongs to the workspace that started the OAuth flow. Never
    // fall back to another workspace, and only the caller who can see that
    // workspace may finalize it.
    let Some(workspace) = store.workspace(&entry.workspace_id) else {
        store.oauth_picks.remove(&body.pick);
        return Err(ApiError::bad_request(
            "workspace no longer exists — reconnect",
        ));
    };
    if !workspace.visible_to(caller.as_deref()) {
        return Err(ApiError::not_found("unknown or expired pick"));
    }
    if !entry.account.is_empty()
        && caller
            .as_deref()
            .is_some_and(|email| !email.eq_ignore_ascii_case(&entry.account))
    {
        return Err(ApiError::not_found("unknown or expired pick"));
    }
    let workspace_id = entry.workspace_id.clone();
    let Some(account) = entry
        .accounts
        .iter()
        .find(|a| a.external_id == body.external_id)
        .cloned()
    else {
        return Err(ApiError::not_found("page is not part of this pick"));
    };
    store.oauth_picks.remove(&body.pick);
    apply_account(&mut store, &workspace_id, p, account);
    // User token under the plain key (fallback for user-level calls) and under
    // `#user`; the Page token replaces the plain key once fetched.
    store.set_platform_token(&workspace_id, p.id, &entry.token);
    store.set_platform_token(&workspace_id, &format!("{}#user", p.id), &entry.token);
    drop(store);
    store_page_token(&s, p, &workspace_id, &entry.token, &body.external_id).await;
    let store = s.read().await;
    let connection = store
        .workspace(&workspace_id)
        .and_then(|w| w.connections.iter().find(|c| c.id == p.id))
        .cloned();
    drop(store);
    spawn_live_refresh(&s, p, &workspace_id);
    tracing::info!(platform = p.id, workspace = %workspace_id, "oauth page pick finalized");
    Ok(Json(json!({ "platform": p.id, "connection": connection })))
}

/// Reads one Meta page-listing edge (`/me/accounts`, `/me/assigned_pages`).
async fn meta_pages(
    oauth: &OauthSettings,
    access_token: &str,
    edge: &str,
    fields: &str,
) -> Result<Vec<Value>, String> {
    let mut items: Vec<Value> = Vec::new();
    let mut next: Option<String> = None;
    loop {
        let response = match next.take() {
            Some(url) => oauth
                .client
                .get(url)
                .send()
                .await
                .map_err(|_| "account request failed".to_string())?,
            None => oauth
                .client
                .get(format!("{}{edge}", oauth.graph_base))
                .query(&[
                    ("fields", fields),
                    ("access_token", access_token),
                    ("limit", "100"),
                ])
                .send()
                .await
                .map_err(|_| "account request failed".to_string())?,
        };
        let status = response.status();
        let body: Value = response
            .json()
            .await
            .map_err(|_| format!("account response was not JSON (HTTP {status})"))?;
        if body.get("error").is_some() {
            return Err(format!(
                "meta error: {}",
                provider_failure(status, &body, "unknown Meta error")
            ));
        }
        let Some(rows) = body.get("data").and_then(Value::as_array) else {
            return Err("meta page response is missing its data array".into());
        };
        items.extend(rows.iter().cloned());
        if items.len() >= 200 {
            items.truncate(200);
            break;
        }
        next = body
            .get("paging")
            .and_then(|paging| paging.get("next"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if next.is_none() {
            break;
        }
    }
    Ok(items)
}

/// Best-effort diagnosis for an empty `/me/accounts` response: logs which
/// Facebook user authorized and which permissions they actually granted, so
/// the operator can tell "wrong account" apart from "unchecked permission"
/// apart from "no Page". Tokens are never logged.
async fn diagnose_meta_account(oauth: &OauthSettings, access_token: &str) {
    let me: Value = match oauth
        .client
        .get(format!("{}/me", oauth.graph_base))
        .query(&[("fields", "id,name"), ("access_token", access_token)])
        .send()
        .await
    {
        Ok(r) => r.json().await.unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let perms: Value = match oauth
        .client
        .get(format!("{}/me/permissions", oauth.graph_base))
        .query(&[("access_token", access_token)])
        .send()
        .await
    {
        Ok(r) => r.json().await.unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let granted: Vec<&str> = perms
        .get("data")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|p| p.get("status").and_then(Value::as_str) == Some("granted"))
                .filter_map(|p| p.get("permission").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let fb_user = me.get("name").and_then(|v| v.as_str()).unwrap_or("?");
    let fb_id = me.get("id").and_then(|v| v.as_str()).unwrap_or("?");
    // Also probe the business fallback so the log shows whether the account has
    // portfolio pages at all (the usual reason for an empty /me/accounts).
    let assigned = meta_pages(oauth, access_token, "/me/assigned_pages", "id,name")
        .await
        .map(|pages| pages.len())
        .unwrap_or(0);
    tracing::warn!(
        fb_user = fb_user,
        fb_id = fb_id,
        granted = ?granted,
        assigned_pages = assigned,
        "meta account returned no accessible pages"
    );
}

const MAX_ERROR_TEXT: usize = 500;
const GENERIC_OAUTH_FAILURE: &str = "connection failed — try again or check server logs";
const SECRET_FIELDS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "client_secret",
    "code",
];
const KNOWN_OAUTH_FAILURES: &[&str] = &[
    "missing authorization code",
    "OAuth is disabled: provider credentials are not configured",
    "Meta did not return a Page access token — make sure the login is an admin of the Page",
    "no YouTube channel on this account",
    "no TikTok user in response",
    "missing page id",
];

fn is_field_boundary(byte: u8) -> bool {
    !(byte.is_ascii_alphanumeric() || byte == b'_')
}

fn find_secret_field(input: &str) -> Option<(usize, usize, bool)> {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let original = input.as_bytes();
    let mut best: Option<(usize, usize, bool)> = None;
    for field in SECRET_FIELDS {
        let mut from = 0;
        while let Some(position) = lower[from..].find(field) {
            let start = from + position;
            let end = start + field.len();
            let before_ok = start == 0 || is_field_boundary(bytes[start - 1]);
            let after_ok = end == bytes.len() || is_field_boundary(bytes[end]);
            let earlier = match best {
                Some((current, _, _)) => start < current,
                None => true,
            };
            if before_ok && after_ok && earlier {
                let quoted = start > 0 && matches!(original[start - 1], b'"' | b'\'');
                best = Some((start, end, quoted));
                break;
            }
            from = end;
        }
    }
    best
}

/// Removes the values of token-bearing fields from provider error text in JSON
/// or query/form style (`"access_token":"…"`, `access_token=…`) and truncates
/// the result so an error cannot become an unbounded log/redirect payload.
pub(crate) fn redact_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_ERROR_TEXT));
    let mut rest = input;
    while let Some((start, key_end, quoted_key)) = find_secret_field(rest) {
        let bytes = rest.as_bytes();
        let mut i = key_end;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b':' | b'=') {
            out.push_str(&rest[..key_end]);
            rest = &rest[key_end..];
            continue;
        }
        let separator = bytes[i];
        let is_code = rest[start..key_end].eq_ignore_ascii_case("code");
        if is_code && !quoted_key && separator != b'=' {
            out.push_str(&rest[..key_end]);
            rest = &rest[key_end..];
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
            let quote = bytes[i];
            i += 1;
            Some(quote)
        } else {
            None
        };
        let mut value_end = bytes.len();
        let mut j = i;
        while j < bytes.len() {
            let byte = bytes[j];
            match quote {
                Some(quote) => {
                    if byte == b'\\' {
                        j += 2;
                        continue;
                    }
                    if byte == quote {
                        value_end = j;
                        break;
                    }
                }
                None => {
                    if matches!(
                        byte,
                        b'&' | b',' | b'}' | b']' | b'"' | b'\'' | b'\n' | b'\r' | b' ' | b'\t'
                    ) {
                        value_end = j;
                        break;
                    }
                }
            }
            j += 1;
        }
        out.push_str(&rest[..start]);
        out.push_str("[redacted]");
        rest = &rest[value_end..];
    }
    out.push_str(rest);
    truncate(&out, MAX_ERROR_TEXT)
}

fn provider_error_message(body: &Value) -> Option<&str> {
    if let Some(error) = body.get("error") {
        if let Some(message) = error.get("message").and_then(Value::as_str) {
            return Some(message);
        }
        if let Some(message) = error.as_str() {
            return Some(message);
        }
        if let Some(message) = error.get("error_description").and_then(Value::as_str) {
            return Some(message);
        }
    }
    ["error_description", "message", "detail"]
        .iter()
        .find_map(|key| body.get(*key).and_then(Value::as_str))
}

fn provider_failure(status: reqwest::StatusCode, body: &Value, fallback: &str) -> String {
    let detail = provider_error_message(body)
        .map(redact_secrets)
        .unwrap_or_else(|| fallback.to_string());
    format!("HTTP {status}: {detail}")
}

/// TikTok v2 always returns an `error` object — success is `code: "ok"`.
/// Treating the presence of the object as a failure rejected every successful
/// request.
fn tiktok_failure(status: reqwest::StatusCode, body: &Value) -> Option<String> {
    let code = body
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if code.is_empty() || code.eq_ignore_ascii_case("ok") {
        return None;
    }
    Some(format!(
        "account error: {}",
        provider_failure(status, body, "unknown TikTok error")
    ))
}

/// Turns internal OAuth failure reasons into actionable guidance for the app
/// banner. Provider bodies never reach the user: known internal failures pass
/// through, everything else becomes a generic retry message.
fn user_facing_reason(reason: &str) -> String {
    let clean = redact_secrets(reason);
    if clean.contains("no Facebook page found") {
        return "no Facebook Page found on this account — create one at facebook.com/pages/create (or sign in with an account that manages one), tick the Page on the Meta consent screen, then reconnect".into();
    }
    if KNOWN_OAUTH_FAILURES.iter().any(|known| clean == *known) {
        return clean;
    }
    GENERIC_OAUTH_FAILURE.into()
}

fn redirect_to_frontend(frontend_url: &str, query: &str) -> Redirect {
    Redirect::to(&format!(
        "{}/#/profile?{query}",
        frontend_url.trim_end_matches('/')
    ))
}

/// Browser-facing failure for a connect flow whose workspace disappeared.
fn workspace_gone_redirect(frontend_url: &str, platform: &str) -> Redirect {
    redirect_to_frontend(
        frontend_url,
        &format!(
            "oauth={}&status=error&reason={}",
            platform,
            url_escape(
                "this workspace no longer exists — switch to a live workspace and reconnect"
            )
        ),
    )
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

// ---- shared with the connect endpoint ----

/// Flips a connection to connected with the wireframe defaults (used by the mock flow and by
/// `POST /api/platforms/{id}/connect`).
pub fn mark_connected(
    store: &mut Store,
    workspace_id: &str,
    id: &str,
) -> Option<crate::model::PlatformConnection> {
    let ws = store.workspace_mut(workspace_id)?;
    if !ws.connections.iter().any(|c| c.id == id) {
        ws.connections.push(crate::model::PlatformConnection {
            id: id.into(),
            status: "disconnected".into(),
            handle: String::new(),
            external_id: String::new(),
            scopes: vec![],
            token_type: "—".into(),
            expires_at: None,
            last_sync: None,
            media_count: 0,
            note: String::new(),
            provider: String::new(),
            composio_accounts: vec![],
        });
    }
    let c = ws.connections.iter_mut().find(|c| c.id == id)?;
    c.status = "connected".into();
    if c.handle.is_empty() {
        c.handle = if c.id == "meta" {
            "https://www.facebook.com/profile.php?id=100000000000001".into()
        } else {
            "Studio Channel".into()
        };
    }
    if c.external_id.is_empty() {
        c.external_id = format!("ext-{}", uid("acct"));
    }
    if c.scopes.is_empty() {
        c.scopes = vec!["basic".into()];
    }
    c.token_type = if c.id == "youtube" || c.id == "tiktok" {
        "refresh".into()
    } else {
        "long-lived".into()
    };
    c.expires_at = Some(crate::store::plus_days(if c.id == "youtube" {
        0
    } else {
        60
    }));
    c.last_sync = Some(stamp());
    Some(c.clone())
}

// ---- provider calls ----

#[derive(Debug, Default, Clone)]
pub struct Account {
    pub handle: String,
    pub external_id: String,
    pub scopes: Vec<String>,
    pub token_type: String,
    pub expires_at: Option<String>,
}

/// The provider's token endpoint. For Meta this follows `META_GRAPH_BASE` so
/// the whole connect flow can be pointed at a fake Graph in tests.
fn token_endpoint(p: &Provider, oauth: &OauthSettings) -> String {
    if p.cred_key == "meta" {
        format!("{}/oauth/access_token", oauth.graph_base)
    } else {
        p.token_url.to_string()
    }
}

/// Meta: exchange a short-lived user token for a long-lived one (~60 days).
/// Without this the stored token dies in 1-2 hours and every mirror stops.
pub(crate) async fn exchange_long_lived(
    p: &Provider,
    oauth: &OauthSettings,
    short_token: &str,
) -> Result<(String, Option<i64>), String> {
    let (client_id, client_secret) = oauth.credentials(p).ok_or("provider not configured")?;
    let response = oauth
        .http()
        .get(token_endpoint(p, oauth))
        .query(&[
            ("grant_type", "fb_exchange_token"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("fb_exchange_token", short_token),
        ])
        .send()
        .await
        .map_err(|_| "long-lived exchange failed".to_string())?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("long-lived exchange failed (HTTP {status})"))?;
    if body.get("error").is_some() {
        return Err(format!(
            "long-lived exchange failed ({})",
            provider_failure(status, &body, "unknown Meta error")
        ));
    }
    let token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            format!(
                "long-lived exchange failed ({})",
                provider_failure(status, &body, "no access_token in response")
            )
        })?
        .to_string();
    Ok((token, body.get("expires_in").and_then(Value::as_i64)))
}

/// Meta requires a *Page* access token for Page content (new Pages
/// experience): `/{page-id}/posts`, insights and the linked Instagram
/// account's media all reject a user token. The user token stays stored
/// separately (as `meta#user`) for user-level calls like the ads mirror.
pub async fn fetch_page_token(
    oauth: &OauthSettings,
    user_token: &str,
    page_id: &str,
) -> Result<String, String> {
    if page_id.trim().is_empty() {
        return Err("missing page id".into());
    }
    let response = oauth
        .http()
        .get(format!("{}/{}", oauth.graph_base, page_id))
        .query(&[("fields", "access_token")])
        .query(&[("access_token", user_token)])
        .send()
        .await
        .map_err(|_| "page token request failed".to_string())?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("page token response was not JSON (HTTP {status})"))?;
    if body.get("error").is_some() {
        return Err(format!(
            "page token error: {}",
            provider_failure(status, &body, "unknown Meta error")
        ));
    }
    body.get("access_token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            "Meta did not return a Page access token — make sure the login is an admin of the Page"
                .to_string()
        })
}

async fn exchange_code(
    p: &Provider,
    oauth: &OauthSettings,
    code: &str,
) -> Result<(String, Option<i64>, String, Option<i64>), String> {
    if code.trim().is_empty() {
        return Err("missing authorization code".into());
    }
    let (client_id, client_secret) = oauth.credentials(p).ok_or("provider not configured")?;
    let redirect_uri = oauth.callback_url(p);
    let form: Vec<(&str, &str)> = match p.cred_key {
        "meta" => vec![
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
            ("code", code),
        ],
        "google" | "threads" => vec![
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
            ("code", code),
            ("grant_type", "authorization_code"),
        ],
        _ => vec![
            ("client_key", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
            ("code", code),
            ("grant_type", "authorization_code"),
        ],
    };
    let response = oauth
        .client
        .post(token_endpoint(p, oauth))
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|_| "token request failed".to_string())?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("token exchange failed (HTTP {status})"))?;
    let short = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "token exchange failed ({})",
                provider_failure(status, &body, "no access_token in response")
            )
        })?;
    let expires = body.get("expires_in").and_then(Value::as_i64);
    // Google/TikTok rotate refresh tokens; keep them so a connection can be
    // renewed instead of dying when the access token expires (~1h / ~2h).
    let refresh_token = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_expires = body
        .get("refresh_expires_in")
        .or_else(|| body.get("refresh_token_expires_in"))
        .and_then(Value::as_i64);

    // Meta: trade the short-lived token for a long-lived one. Failure is not
    // fatal (the short token still works for a while), but it must be visible.
    if p.cred_key == "meta" {
        match exchange_long_lived(p, oauth, &short).await {
            Ok((long, long_expires)) => {
                return Ok((long, long_expires.or(expires), String::new(), None))
            }
            Err(error) => {
                tracing::warn!(
                    error = %redact_secrets(&error),
                    "long-lived token exchange failed; using the short-lived token"
                );
            }
        }
    }
    if p.cred_key == "threads" {
        match exchange_threads_long_lived(oauth, &short).await {
            Ok((long, long_expires)) => {
                return Ok((long, long_expires.or(expires), String::new(), None))
            }
            Err(error) => {
                tracing::warn!(
                    error = %redact_secrets(&error),
                    "Threads long-lived token exchange failed; using the short-lived token"
                );
            }
        }
    }
    Ok((short, expires, refresh_token, refresh_expires))
}

/// Threads: swap the one-hour token for a 60-day token. Unlike Meta this is a
/// GET with `grant_type=th_exchange_token`; failure falls back to the short
/// token so a connect can still complete during provider hiccups.
async fn exchange_threads_long_lived(
    oauth: &OauthSettings,
    short_token: &str,
) -> Result<(String, Option<i64>), String> {
    let base = threads_oauth_base();
    let response = oauth
        .http()
        .get(format!("{base}/access_token"))
        .query(&[("grant_type", "th_exchange_token")])
        .query(&[(
            "client_secret",
            oauth
                .client_secrets
                .get("threads")
                .map(String::as_str)
                .unwrap_or_default(),
        )])
        .query(&[("access_token", short_token)])
        .send()
        .await
        .map_err(|_| "Threads long-lived exchange failed".to_string())?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("Threads long-lived exchange failed (HTTP {status})"))?;
    if body.get("error").is_some() {
        return Err(format!(
            "Threads long-lived exchange failed ({})",
            provider_failure(status, &body, "unknown Threads error")
        ));
    }
    let token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Threads did not return a long-lived token".to_string())?
        .to_string();
    Ok((token, body.get("expires_in").and_then(Value::as_i64)))
}

/// Real expiry date for a token with `expires_in` seconds (Meta's long-lived
/// tokens report ~60 days; the UI must not invent a date).
fn expires_at_from(seconds: i64) -> String {
    let when = Utc::now() + ChronoDuration::seconds(seconds.max(0));
    when.format("%Y-%m-%d").to_string()
}

/// A connect candidate derived from one provider account. For Meta this is one
/// Facebook Page; the Page's public link becomes the handle so the app can link
/// straight to the profile (e.g. `https://www.facebook.com/profile.php?id=…`).
fn meta_page_account(p: &Provider, page: &Value) -> Option<Account> {
    let id = page.get("id").and_then(Value::as_str)?;
    let link = page
        .get("link")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://www.facebook.com/profile.php?id={id}"));
    Some(Account {
        handle: link,
        external_id: id.to_string(),
        scopes: requested_scopes(p)
            .into_iter()
            .map(str::to_string)
            .collect(),
        token_type: "long-lived".into(),
        expires_at: Some(crate::store::plus_days(60)),
    })
}

async fn fetch_accounts(
    p: &Provider,
    oauth: &OauthSettings,
    access_token: &str,
) -> Result<Vec<Account>, String> {
    match p.id {
        "meta" => {
            let fields = "id,name,link,access_token";
            let mut pages = meta_pages(oauth, access_token, "/me/accounts", fields).await?;
            // Business-portfolio Pages are omitted from `/me/accounts`; query
            // the assigned-pages edge too and union both lists instead of only
            // falling back when the personal list is empty.
            match meta_pages(oauth, access_token, "/me/assigned_pages", fields).await {
                Ok(more) => {
                    for page in more {
                        let id = page.get("id").and_then(Value::as_str).unwrap_or_default();
                        if !id.is_empty()
                            && !pages.iter().any(|existing| {
                                existing.get("id").and_then(Value::as_str) == Some(id)
                            })
                        {
                            pages.push(page);
                        }
                    }
                }
                Err(e) => {
                    tracing::info!(
                        edge = "/me/assigned_pages",
                        error = %redact_secrets(&e),
                        "assigned_pages lookup unavailable"
                    );
                }
            }
            if pages.is_empty() {
                diagnose_meta_account(oauth, access_token).await;
                return Err("no Facebook page found for this account".into());
            }
            let accounts: Vec<Account> = pages
                .iter()
                .filter_map(|page| meta_page_account(p, page))
                .collect();
            if accounts.is_empty() {
                return Err("no Facebook page found for this account".into());
            }
            Ok(accounts)
        }
        "threads" => {
            let response = oauth
                .client
                .get(format!("{}/me", threads_graph_base()))
                .query(&[("fields", "id,username")])
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|_| "account request failed".to_string())?;
            let status = response.status();
            let body: Value = response
                .json()
                .await
                .map_err(|_| format!("account response was not JSON (HTTP {status})"))?;
            if let Some(error) = body.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown Threads error");
                return Err(format!("account error: {}", redact_secrets(message)));
            }
            let id = body
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or("no Threads user id in response")?
                .to_string();
            let username = body
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .trim_start_matches('@')
                .to_string();
            Ok(vec![Account {
                handle: if username.is_empty() {
                    id.clone()
                } else {
                    format!("@{username}")
                },
                external_id: id,
                scopes: p.scopes.iter().map(|s| s.to_string()).collect(),
                token_type: "long-lived".into(),
                expires_at: Some(crate::store::plus_days(60)),
            }])
        }
        "youtube" => {
            let response = oauth
                .client
                .get("https://www.googleapis.com/youtube/v3/channels")
                .query(&[("part", "snippet"), ("mine", "true")])
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|_| "account request failed".to_string())?;
            let status = response.status();
            let body: Value = response
                .json()
                .await
                .map_err(|_| format!("account response was not JSON (HTTP {status})"))?;
            if body.get("error").is_some() {
                return Err(format!(
                    "account error: {}",
                    provider_failure(status, &body, "unknown YouTube error")
                ));
            }
            let item = body
                .get("items")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .ok_or("no YouTube channel on this account")?;
            Ok(vec![Account {
                handle: item
                    .get("snippet")
                    .and_then(|s| s.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("YouTube Channel")
                    .to_string(),
                external_id: item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                scopes: p.scopes.iter().map(|s| s.to_string()).collect(),
                token_type: "refresh".into(),
                expires_at: None,
            }])
        }
        _ => {
            let response = oauth
                .client
                .get("https://open.tiktokapis.com/v2/user/info/")
                // `username` needs the `user.info.profile` scope; that scope is
                // not requested, so only ask for fields the grant covers.
                .query(&[("fields", "open_id,display_name")])
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|_| "account request failed".to_string())?;
            let status = response.status();
            let body: Value = response
                .json()
                .await
                .map_err(|_| format!("account response was not JSON (HTTP {status})"))?;
            if let Some(message) = tiktok_failure(status, &body) {
                return Err(message);
            }
            let user = body
                .get("data")
                .and_then(|d| d.get("user"))
                .ok_or("no TikTok user in response")?;
            let display = user
                .get("display_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            Ok(vec![Account {
                handle: if !display.is_empty() {
                    display.to_string()
                } else {
                    "TikTok account".into()
                },
                external_id: user
                    .get("open_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                scopes: p.scopes.iter().map(|s| s.to_string()).collect(),
                token_type: "refresh".into(),
                expires_at: Some(crate::store::plus_days(365)),
            }])
        }
    }
}

/// Fetches the Page access token (Meta) and stores it under the plain platform
/// key; the user token stays under `#user`. Failures are logged, not fatal:
/// the live refresh will surface the reason and the user token still covers
/// user-level calls (the ads mirror).
async fn store_page_token(
    state: &AppState,
    p: &Provider,
    workspace_id: &str,
    user_token: &str,
    page_id: &str,
) {
    if p.cred_key != "meta" {
        return;
    }
    let oauth = { state.read().await.oauth.clone() };
    match fetch_page_token(&oauth, user_token, page_id).await {
        Ok(page_token) => {
            let mut store = state.write().await;
            store.set_platform_token(workspace_id, p.id, &page_token);
            tracing::info!(workspace = %workspace_id, page = %page_id, "page access token stored");
        }
        Err(error) => {
            tracing::warn!(
                workspace = %workspace_id,
                page = %page_id,
                error = %redact_secrets(&error),
                "page access token fetch failed"
            );
        }
    }
}

fn apply_account(store: &mut Store, workspace_id: &str, p: &Provider, account: Account) {
    if let Some(workspace) = store.workspace_mut(workspace_id) {
        // Connecting a different Page/account must not inherit the previous
        // account's write permission.
        let different_account = workspace
            .connections
            .iter()
            .find(|c| c.id == p.id)
            .is_some_and(|c| !c.external_id.is_empty() && c.external_id != account.external_id);
        if different_account {
            workspace.ads_manage = false;
        }
        // Threads (and any future provider) may not have a seeded slot; add it
        // on first connect so `list_platforms` and disconnect can see it.
        if !workspace.connections.iter().any(|c| c.id == p.id) {
            workspace
                .connections
                .push(crate::model::PlatformConnection {
                    id: p.id.into(),
                    status: "disconnected".into(),
                    handle: String::new(),
                    external_id: String::new(),
                    scopes: vec![],
                    token_type: "—".into(),
                    expires_at: None,
                    last_sync: None,
                    media_count: 0,
                    note: String::new(),
                    provider: String::new(),
                    composio_accounts: vec![],
                });
        }
        if let Some(c) = workspace.connections.iter_mut().find(|c| c.id == p.id) {
            c.status = "connected".into();
            c.handle = account.handle;
            c.external_id = account.external_id;
            c.scopes = account.scopes;
            c.token_type = account.token_type;
            c.expires_at = account.expires_at;
            c.last_sync = Some(stamp());
        }
    }
}

fn url_escape(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake Graph server for the connect path: `/me/accounts` (or the
    /// assigned-pages fallback) with a Page that has a profile `link`.
    async fn fake_graph(accounts_empty: bool) -> String {
        use axum::{routing::get, Json, Router};
        let page = json!({
            "id": "61592348575800",
            "name": "Artibition",
            "link": "https://www.facebook.com/profile.php?id=61592348575800",
            "access_token": "page-token"
        });
        let accounts_page = page.clone();
        let assigned_page = page.clone();
        let app = Router::new()
            .route(
                "/me/accounts",
                get(move || {
                    let page = accounts_page.clone();
                    async move {
                        if accounts_empty {
                            Json(json!({ "data": [] }))
                        } else {
                            Json(json!({ "data": [page] }))
                        }
                    }
                }),
            )
            .route(
                "/me/assigned_pages",
                get(move || {
                    let page = assigned_page.clone();
                    async move { Json(json!({ "data": [page] })) }
                }),
            )
            .route(
                "/me",
                get(|| async { Json(json!({ "id": "1", "name": "Tester" })) }),
            )
            .route(
                "/me/permissions",
                get(|| async { Json(json!({ "data": [] })) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[test]
    fn threads_provider_uses_its_own_app_and_publish_scope() {
        let p = provider("threads").unwrap();
        assert_eq!(p.cred_key, "threads");
        assert_eq!(p.authorize_url, "https://threads.com/oauth/authorize");
        assert!(p.scopes.contains(&"threads_basic"));
        assert!(p.scopes.contains(&"threads_content_publish"));
    }

    #[tokio::test]
    async fn fetch_accounts_uses_the_page_profile_link_as_handle() {
        let mut oauth = OauthSettings::from_env();
        oauth.set_graph_base(&fake_graph(false).await);
        let p = provider("meta").unwrap();
        let accounts = fetch_accounts(p, &oauth, "user-token").await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(
            accounts[0].handle, "https://www.facebook.com/profile.php?id=61592348575800",
            "the Page profile URL is the linkable handle"
        );
        assert_eq!(accounts[0].external_id, "61592348575800");
        assert!(accounts[0]
            .scopes
            .iter()
            .any(|s| s == "business_management"));
    }

    #[tokio::test]
    async fn fetch_accounts_falls_back_to_assigned_pages() {
        // Business-portfolio Pages are missing from /me/accounts.
        let mut oauth = OauthSettings::from_env();
        oauth.set_graph_base(&fake_graph(true).await);
        let p = provider("meta").unwrap();
        let accounts = fetch_accounts(p, &oauth, "user-token").await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].external_id, "61592348575800");
    }

    #[tokio::test]
    async fn fetch_accounts_without_pages_is_actionable() {
        use axum::{routing::get, Json, Router};
        let app = Router::new()
            .route(
                "/me/accounts",
                get(|| async { Json(json!({ "data": [] })) }),
            )
            .route(
                "/me/assigned_pages",
                get(|| async { Json(json!({ "data": [] })) }),
            )
            .route(
                "/me",
                get(|| async { Json(json!({ "id": "1", "name": "Tester" })) }),
            )
            .route(
                "/me/permissions",
                get(|| async { Json(json!({ "data": [] })) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut oauth = OauthSettings::from_env();
        oauth.set_graph_base(&format!("http://{addr}"));
        let p = provider("meta").unwrap();
        let error = fetch_accounts(p, &oauth, "user-token").await.unwrap_err();
        assert!(error.contains("no Facebook page found"), "{error}");
        assert!(user_facing_reason(&error).contains("facebook.com/pages/create"));
    }

    /// Fake Graph for the token dance: POST /oauth/access_token returns a
    /// short-lived token, GET with `fb_exchange_token` returns the long-lived
    /// one, and `/{page}?fields=access_token` returns the Page token.
    async fn fake_token_graph() -> String {
        use axum::{routing::get, routing::post, Json, Router};
        let app = Router::new()
            .route(
                "/oauth/access_token",
                post(|| async {
                    Json(json!({ "access_token": "short-user-token", "expires_in": 3600 }))
                })
                .get(|query: axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    if query.get("grant_type").map(String::as_str) == Some("fb_exchange_token") {
                        Json(json!({ "access_token": "long-user-token", "expires_in": 5183944 }))
                    } else {
                        Json(json!({ "error": { "message": "unknown grant" } }))
                    }
                }),
            )
            .route(
                "/61592348575800",
                get(|| async { Json(json!({ "access_token": "page-token-xyz" })) }),
            )
            .route(
                "/999",
                get(|| async { Json(json!({ "error": { "message": "no access" } })) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn exchange_code_trades_the_short_token_for_a_long_lived_one() {
        let mut oauth = OauthSettings::from_env();
        oauth.set_graph_base(&fake_token_graph().await);
        oauth.set_credentials("meta", "app-id", "app-secret");
        let p = provider("meta").unwrap();
        let (token, expires, refresh, refresh_expires) =
            exchange_code(p, &oauth, "the-code").await.unwrap();
        assert_eq!(token, "long-user-token");
        assert_eq!(expires, Some(5_183_944), "long-lived expiry from Meta");
        assert!(refresh.is_empty(), "Meta has no refresh token");
        assert_eq!(refresh_expires, None);
    }

    #[tokio::test]
    async fn fetch_page_token_reads_the_page_access_token() {
        let mut oauth = OauthSettings::from_env();
        oauth.set_graph_base(&fake_token_graph().await);
        let token = fetch_page_token(&oauth, "user-token", "61592348575800")
            .await
            .unwrap();
        assert_eq!(token, "page-token-xyz");

        let error = fetch_page_token(&oauth, "user-token", "999")
            .await
            .unwrap_err();
        assert!(error.contains("no access"), "{error}");
    }

    #[tokio::test]
    async fn store_page_token_keeps_the_user_token_for_ads() {
        let state = crate::new_state();
        {
            let mut store = state.write().await;
            store.oauth.set_graph_base(&fake_token_graph().await);
            store.enable_token_vault("unit-test-admin-secret-0123456789");
            store.set_platform_token(
                crate::store::DEFAULT_WORKSPACE_ID,
                "meta",
                "long-user-token",
            );
            store.set_platform_token(
                crate::store::DEFAULT_WORKSPACE_ID,
                "meta#user",
                "long-user-token",
            );
        }
        let p = provider("meta").unwrap();
        store_page_token(
            &state,
            p,
            crate::store::DEFAULT_WORKSPACE_ID,
            "long-user-token",
            "61592348575800",
        )
        .await;
        let mut store = state.write().await;
        assert_eq!(
            store
                .platform_token(crate::store::DEFAULT_WORKSPACE_ID, "meta")
                .as_deref(),
            Some("page-token-xyz"),
            "Page token replaces the plain key"
        );
        assert_eq!(
            store
                .platform_token(crate::store::DEFAULT_WORKSPACE_ID, "meta#user")
                .as_deref(),
            Some("long-user-token"),
            "user token stays for the ads mirror"
        );
        // Disconnect drops both copies.
        store.clear_platform_token(crate::store::DEFAULT_WORKSPACE_ID, "meta");
        assert!(store
            .platform_token(crate::store::DEFAULT_WORKSPACE_ID, "meta")
            .is_none());
        assert!(store
            .platform_token(crate::store::DEFAULT_WORKSPACE_ID, "meta#user")
            .is_none());
    }

    #[tokio::test]
    async fn production_does_not_advertise_mock_oauth() {
        let prod = crate::new_state();
        {
            let mut store = prod.write().await;
            store.demo_mode = false;
            store.setup.auth_required = true;
        }
        let body = status(State(prod), Path("meta".into())).await.unwrap().0;
        assert_eq!(body["mode"], "disabled");
        assert_eq!(body["configured"], false);

        // Demo/test setups keep the simulation.
        let demo = crate::new_state();
        let body = status(State(demo), Path("meta".into())).await.unwrap().0;
        assert_eq!(body["mode"], "mock");
    }

    #[tokio::test]
    async fn callback_after_workspace_deletion_fails_closed() {
        let state = crate::new_state();
        {
            let mut store = state.write().await;
            store.oauth_states.insert(
                "st-gone".into(),
                OAuthState::new("tiktok", "ws-deleted-mid-flow"),
            );
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("cp_platform_oauth_state=st-gone"),
        );
        let result = callback(
            State(state.clone()),
            Path("tiktok".into()),
            headers,
            AppQuery(CallbackQuery {
                code: Some("demo".into()),
                state: Some("st-gone".into()),
                error: None,
                error_description: None,
            }),
        )
        .await
        .expect("a deleted workspace must redirect with an error, not attach elsewhere");
        let response = axum::response::IntoResponse::into_response(result);
        assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(location.contains("oauth=tiktok"), "{location}");
        assert!(location.contains("status=error"), "{location}");

        let store = state.read().await;
        assert!(
            !store.oauth_states.contains_key("st-gone"),
            "the state is consumed even when the callback fails"
        );
        let tiktok = store
            .workspace(crate::store::DEFAULT_WORKSPACE_ID)
            .unwrap()
            .connections
            .iter()
            .find(|c| c.id == "tiktok")
            .unwrap();
        assert_eq!(
            tiktok.status, "disconnected",
            "the token must not fall back to another workspace"
        );
        assert!(!store.has_platform_token(crate::store::DEFAULT_WORKSPACE_ID, "tiktok"));
    }

    fn auth_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    fn seed_workspace_pick(store: &mut Store, pick: &str, workspace_id: &str) {
        let account = |handle: &str, id: &str| Account {
            handle: handle.into(),
            external_id: id.into(),
            scopes: vec![],
            token_type: "long-lived".into(),
            expires_at: None,
        };
        store.oauth_picks.insert(
            pick.into(),
            PendingPick {
                platform: "meta".into(),
                token: "tok-owner-secret".into(),
                accounts: vec![account("Page One", "111"), account("Page Two", "222")],
                created: Utc::now(),
                workspace_id: workspace_id.into(),
                account: String::new(),
            },
        );
    }

    #[tokio::test]
    async fn choose_page_rejects_callers_from_another_workspace() {
        let state = crate::new_state();
        let editor_token;
        let owner_token;
        {
            let mut store = state.write().await;
            store.setup.auth_required = true;
            if let Some(role) = store.setup.roles.iter_mut().find(|r| r.name == "Editor") {
                role.permissions.push("platforms.manage".into());
            }
            store.workspaces.push(crate::store::blank_workspace_for(
                "ws-owner",
                "Owner Workspace",
                "owner@studio.local",
            ));
            seed_workspace_pick(&mut store, "pick-other", "ws-owner");
            editor_token = store.open_session("editor@studio.local");
            owner_token = store.open_session("owner@studio.local");
        }

        let editor = auth_headers(&editor_token);
        let pending = pending_pick(
            State(state.clone()),
            editor.clone(),
            Path("meta".into()),
            AppQuery(PendingQuery {
                pick: Some("pick-other".into()),
            }),
        )
        .await;
        assert!(
            matches!(pending, Err(ApiError::NotFound(_))),
            "pending must not expose another workspace's pick"
        );

        let chosen = choose_page(
            State(state.clone()),
            editor,
            Path("meta".into()),
            AppJson(ChooseBody {
                pick: "pick-other".into(),
                external_id: "111".into(),
            }),
        )
        .await;
        assert!(
            matches!(chosen, Err(ApiError::NotFound(_))),
            "cross-workspace choose must be rejected"
        );

        {
            let store = state.read().await;
            assert!(
                store.oauth_picks.contains_key("pick-other"),
                "a rejected caller must not consume the pick"
            );
            let meta = store
                .workspace("ws-owner")
                .unwrap()
                .connections
                .iter()
                .find(|c| c.id == "meta")
                .unwrap();
            assert_eq!(meta.status, "disconnected");
            assert!(!store.has_platform_token("ws-owner", "meta"));
        }

        // The account that owns the workspace can still see the pick.
        let listed = pending_pick(
            State(state),
            auth_headers(&owner_token),
            Path("meta".into()),
            AppQuery(PendingQuery {
                pick: Some("pick-other".into()),
            }),
        )
        .await;
        assert!(listed.is_ok(), "the workspace owner keeps access");
    }

    #[test]
    fn failure_reasons_guide_the_user() {
        let page = user_facing_reason("no Facebook page found for this account");
        assert!(page.contains("facebook.com/pages/create"), "{page}");
        assert!(page.contains("reconnect"), "{page}");

        let other = user_facing_reason("token request failed: boom");
        assert_eq!(other, GENERIC_OAUTH_FAILURE);
    }

    #[test]
    fn secret_fields_are_redacted_in_json_and_form_text() {
        let json = r#"{"error":{"message":"bad"},"access_token":"tok-live","refresh_token":"ref-live","id_token":"id-live","client_secret":"sec-live","code":"auth-code-123"}"#;
        let redacted = redact_secrets(json);
        for secret in [
            "tok-live",
            "ref-live",
            "id-live",
            "sec-live",
            "auth-code-123",
        ] {
            assert!(!redacted.contains(secret), "{redacted}");
        }
        assert!(redacted.contains("[redacted]"), "{redacted}");

        let form = "access_token=tok-live&refresh_token=ref-live&id_token=id-live&client_secret=sec-live&code=auth-code-123&state=ok";
        let redacted = redact_secrets(form);
        for secret in [
            "tok-live",
            "ref-live",
            "id-live",
            "sec-live",
            "auth-code-123",
        ] {
            assert!(!redacted.contains(secret), "{redacted}");
        }
        assert!(redacted.contains("state=ok"), "{redacted}");

        let long = "x".repeat(MAX_ERROR_TEXT + 100);
        assert_eq!(redact_secrets(&long).chars().count(), MAX_ERROR_TEXT);
    }

    #[test]
    fn prose_error_codes_survive_redaction() {
        let text = redact_secrets("provider error code: 190 (OAuthException)");
        assert!(text.contains("190"), "{text}");
    }

    #[test]
    fn unknown_errors_become_generic_user_messages() {
        let message = user_facing_reason("raw provider body: {\"nonsense\":true}");
        assert_eq!(message, GENERIC_OAUTH_FAILURE);
    }

    #[test]
    fn user_facing_reason_never_echoes_tokens() {
        let reason = r#"token exchange failed (HTTP 400): {"error":{"message":"bad"},"access_token":"super-secret","refresh_token":"refresh-secret"}"#;
        let message = user_facing_reason(reason);
        assert_eq!(message, GENERIC_OAUTH_FAILURE);
        assert!(!message.contains("super-secret"), "{message}");
        assert!(!message.contains("refresh-secret"), "{message}");
        assert!(!message.contains("access_token"), "{message}");
    }

    #[tokio::test]
    async fn exchange_code_does_not_echo_the_provider_body() {
        use axum::{routing::post, Json, Router};
        let app = Router::new().route(
            "/oauth/access_token",
            post(|| async {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "message": "invalid authorization code",
                            "access_token": "leaky-token",
                            "refresh_token": "leaky-refresh"
                        },
                        "client_secret": "leaky-secret"
                    })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut oauth = OauthSettings::from_env();
        oauth.set_graph_base(&format!("http://{addr}"));
        oauth.set_credentials("meta", "app-id", "app-secret");
        let error = exchange_code(provider("meta").unwrap(), &oauth, "the-code")
            .await
            .unwrap_err();
        assert!(error.contains("400"), "{error}");
        assert!(error.contains("invalid authorization code"), "{error}");
        for leak in ["leaky-token", "leaky-refresh", "leaky-secret"] {
            assert!(!error.contains(leak), "{error}");
        }
    }
}
