//! Composio client for social platform connections and tool execution.
//!
//! Huuk never stores social OAuth tokens. A workspace-owned Composio user
//! (`huuk:{workspace_id}`) holds the connected accounts; this module creates
//! Connect Links, reads connection status, and executes provider tools through
//! the Composio REST API.
//!
//! Security rules:
//! - `COMPOSIO_API_KEY` stays server-side. No method returns it.
//! - Provider payloads are redacted from error strings before they reach the
//!   app or the logs.
//! - Network I/O never happens while the store lock is held.
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

/// Default REST base; override with `COMPOSIO_BASE_URL` for staging/tests.
pub const DEFAULT_BASE_URL: &str = "https://backend.composio.dev/api/v3.1";

/// Workspace owner id used for every Composio connected account.
pub fn owner_id(workspace_id: &str) -> String {
    format!("huuk:{workspace_id}")
}

/// A Composio toolkit a Huuk platform needs.
#[derive(Debug, Clone, Copy)]
pub struct ToolkitSpec {
    pub toolkit: &'static str,
    /// Which Huuk platform slot owns the connection.
    pub platform: &'static str,
}

/// The social connectors Huuk supports today. Adding a platform later means
/// adding its entries here plus the matching publish/read calls.
pub const TOOLKITS: &[ToolkitSpec] = &[
    ToolkitSpec {
        toolkit: "facebook",
        platform: "meta",
    },
    ToolkitSpec {
        toolkit: "instagram",
        platform: "meta",
    },
    ToolkitSpec {
        toolkit: "threads",
        platform: "threads",
    },
    ToolkitSpec {
        toolkit: "youtube",
        platform: "youtube",
    },
    ToolkitSpec {
        toolkit: "linkedin",
        platform: "linkedin",
    },
    ToolkitSpec {
        toolkit: "pinterest",
        platform: "pinterest",
    },
    ToolkitSpec {
        toolkit: "reddit",
        platform: "reddit",
    },
    ToolkitSpec {
        toolkit: "google_business_profile",
        platform: "google_business",
    },
    ToolkitSpec {
        toolkit: "tiktok",
        platform: "tiktok",
    },
    ToolkitSpec {
        // Composio's X toolkit slug is "twitter" (OAUTH2, no managed app:
        // every customer connects with their own X developer app).
        toolkit: "twitter",
        platform: "x",
    },
];

/// Toolkit slugs for a Huuk platform, in connect order.
pub fn toolkits_for(platform: &str) -> Vec<&'static str> {
    TOOLKITS
        .iter()
        .filter(|spec| spec.platform == platform)
        .map(|spec| spec.toolkit)
        .collect()
}

/// The Huuk platform that owns a toolkit, when it is supported.
pub fn platform_for_toolkit(toolkit: &str) -> Option<&'static str> {
    TOOLKITS
        .iter()
        .find(|spec| spec.toolkit == toolkit)
        .map(|spec| spec.platform)
}

/// Rewrites a raw Composio "missing Auth Config" failure into an actionable
/// message naming the toolkit and where to create the one-time Auth Config.
///
/// Returns `None` when `raw` is some other failure so unrelated errors pass
/// through untouched. The same helper serves every toolkit, so Threads (#16)
/// and X (#17) can copy the TikTok pattern without new error plumbing.
pub fn missing_auth_config_message(toolkit: &str, raw: &str) -> Option<String> {
    let normalized = raw.to_lowercase().replace(['_', '-'], " ");
    if !normalized.contains("auth config") {
        return None;
    }
    let docs = if toolkit == "tiktok" {
        "docs/COMPOSIO.md#tiktok-auth-config"
    } else {
        "docs/COMPOSIO.md#2-auth-configs"
    };
    Some(format!(
        "{toolkit} is not connected yet: this Composio project has no {toolkit} \
         Auth Config. Create the one-time Auth Config, then reconnect — no owner \
         or personal account is used. See {docs}. (Composio: {raw})"
    ))
}

/// Display label for a toolkit (used on the connections screen).
pub fn toolkit_label(toolkit: &str) -> &str {
    match toolkit {
        "facebook" => "Facebook Page",
        "instagram" => "Instagram",
        "threads" => "Threads",
        "youtube" => "YouTube",
        "tiktok" => "TikTok",
        "twitter" => "X",
        other => other,
    }
}

/// Tool allowlist for the session MCP endpoint. Kept to publishing/reading so
/// an MCP agent cannot touch DMs, ad spend, or destructive account settings.
pub fn mcp_tools_for(toolkit: &str) -> &'static [&'static str] {
    match toolkit {
        "facebook" => &[
            "FACEBOOK_CREATE_POST",
            "FACEBOOK_CREATE_PHOTO_POST",
            "FACEBOOK_GET_PAGE_POSTS",
            "FACEBOOK_GET_PAGE_INSIGHTS",
            "FACEBOOK_LIST_MANAGED_PAGES",
        ],
        "instagram" => &[
            "INSTAGRAM_CREATE_MEDIA_CONTAINER",
            "INSTAGRAM_POST_IG_USER_MEDIA_PUBLISH",
            "INSTAGRAM_GET_IG_USER_MEDIA",
            "INSTAGRAM_GET_IG_MEDIA_INSIGHTS",
            "INSTAGRAM_GET_USER_INFO",
        ],
        "threads" => &[
            "THREADS_CREATE_AND_SHARE_POST",
            "THREADS_LIST_MY_POSTS",
            "THREADS_GET_MY_PROFILE",
        ],
        "youtube" => &[
            "YOUTUBE_LIST_CHANNEL_VIDEOS",
            "YOUTUBE_GET_CHANNEL_STATISTICS",
            "YOUTUBE_UPLOAD_VIDEO",
        ],
        "tiktok" => &[
            "TIKTOK_LIST_VIDEOS",
            "TIKTOK_GET_USER_STATS",
            "TIKTOK_QUERY_CREATOR_INFO",
            "TIKTOK_PUBLISH_VIDEO",
            "TIKTOK_FETCH_PUBLISH_STATUS",
            "TIKTOK_UPLOAD_VIDEO",
        ],
        // Read + publish only. DMs, follows, lists and app-only
        // search/counts (which need the auth-config bearer token) stay out,
        // exactly like DMs/ad spend are excluded for the other toolkits.
        "twitter" => &[
            "TWITTER_USER_LOOKUP_ME",
            "TWITTER_CREATION_OF_A_POST",
            "TWITTER_POST_LOOKUP_BY_POST_ID",
        ],
        _ => &[],
    }
}

/// Request/response DTOs kept private to the client; the app only sees the
/// connection reference stored on `PlatformConnection`.
#[derive(Debug, Clone, Deserialize)]
struct SessionResponse {
    session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct McpSessionResponse {
    session_id: String,
    mcp: McpEndpoint,
}

#[derive(Debug, Clone, Deserialize)]
struct McpEndpoint {
    url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct LinkResponse {
    redirect_url: String,
    connected_account_id: String,
}

/// One row in the dynamic connector catalog shown to workspace owners.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolkitInfo {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub tools_count: u64,
    pub auth_schemes: Vec<String>,
    pub managed: bool,
    pub has_auth_config: bool,
}

impl ComposioSettings {
    /// Social toolkits from the Composio catalog plus whether this project has
    /// an Auth Config for each. Managed-OAuth rows are connectable immediately;
    /// the rest need a one-time Auth Config.
    pub async fn list_social_toolkits(&self) -> Result<Vec<ToolkitInfo>, String> {
        use std::collections::BTreeMap;
        let mut rows: BTreeMap<String, ToolkitInfo> = BTreeMap::new();
        for category in ["social-media-accounts", "social-media-marketing"] {
            let value = self
                .request(
                    reqwest::Method::GET,
                    &format!("/toolkits?category={category}&limit=100"),
                    None,
                )
                .await?;
            for item in value
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let slug = item
                    .get("slug")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if slug.is_empty() {
                    continue;
                }
                let meta = item.get("meta").cloned().unwrap_or(Value::Null);
                let managed = item
                    .get("composio_managed_auth_schemes")
                    .and_then(Value::as_array)
                    .is_some_and(|schemes| !schemes.is_empty());
                rows.entry(slug.clone()).or_insert(ToolkitInfo {
                    slug,
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    description: meta
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    tools_count: meta.get("tools_count").and_then(Value::as_u64).unwrap_or(0),
                    auth_schemes: item
                        .get("auth_schemes")
                        .and_then(Value::as_array)
                        .map(|schemes| {
                            schemes
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    managed,
                    has_auth_config: false,
                });
            }
        }
        // Google Business is categorized outside "social media" but is a
        // first-class Huuk destination; include it explicitly.
        if let Ok(value) = self
            .request(
                reqwest::Method::GET,
                "/toolkits/google_business_profile",
                None,
            )
            .await
        {
            if let Some(item) = value.get("toolkit").or(Some(&value)) {
                let slug = item
                    .get("slug")
                    .and_then(Value::as_str)
                    .unwrap_or("google_business_profile")
                    .to_string();
                let meta = item.get("meta").cloned().unwrap_or(Value::Null);
                rows.entry(slug.clone()).or_insert(ToolkitInfo {
                    slug,
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Google Business Profile")
                        .to_string(),
                    description: meta
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    tools_count: meta.get("tools_count").and_then(Value::as_u64).unwrap_or(0),
                    auth_schemes: item
                        .get("auth_schemes")
                        .and_then(Value::as_array)
                        .map(|schemes| {
                            schemes
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    managed: true,
                    has_auth_config: false,
                });
            }
        }
        let configs = self
            .request(reqwest::Method::GET, "/auth_configs?limit=1000", None)
            .await
            .unwrap_or(Value::Null);
        for config in configs
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let slug = config
                .get("toolkit")
                .and_then(|toolkit| toolkit.get("slug"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(row) = rows.get_mut(slug) {
                row.has_auth_config = true;
            }
        }
        Ok(rows.into_values().collect())
    }
}

/// A Composio connected account (the non-secret reference Huuk keeps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedAccount {
    pub id: String,
    pub toolkit: String,
    pub status: String,
}

impl ConnectedAccount {
    pub fn is_active(&self) -> bool {
        self.status.eq_ignore_ascii_case("ACTIVE")
    }
}

/// A connect attempt waiting for the provider callback. Stored in memory only:
/// a restart mid-flow simply asks the user to press Connect again.
#[derive(Debug, Clone)]
pub struct PendingConnect {
    pub token: String,
    pub platform: String,
    pub toolkit: String,
    pub session_id: String,
    pub connected_account_id: String,
    pub workspace_id: String,
    pub account: String,
    pub created: chrono::DateTime<chrono::Utc>,
    /// Remaining toolkit to authorize in the same flow (Meta = instagram
    /// after facebook). The callback starts it automatically.
    pub next_toolkit: Option<String>,
}

/// How long a Connect Link remains usable before the pending entry is pruned.
pub const PENDING_TTL_MIN: i64 = 15;

/// Composio runtime settings, built from the environment at boot.
///
/// Keys come only from the process environment (populated from the platform
/// secret store in production). Nothing here reads key files, and [`Debug`]
/// never prints key material — only whether each key is present.
#[derive(Clone)]
pub struct ComposioSettings {
    api_key: Option<String>,
    /// Dedicated scoped key exported to MCP clients (Session management +
    /// Session tool execution only). MCP session creation fails closed when
    /// this is unset: the project key is never handed to MCP clients.
    mcp_api_key: Option<String>,
    pub base_url: String,
    pub public_url: String,
    pub frontend_url: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for ComposioSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComposioSettings")
            .field("configured", &self.api_key.is_some())
            .field("mcp_key", &self.mcp_api_key.is_some())
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Default for ComposioSettings {
    fn default() -> Self {
        Self::from_env()
    }
}

impl ComposioSettings {
    pub fn from_env() -> Self {
        let env = |key: &str| std::env::var(key).unwrap_or_default();
        let base_url = {
            let value = env("COMPOSIO_BASE_URL")
                .trim()
                .trim_end_matches('/')
                .to_string();
            if value.is_empty() {
                DEFAULT_BASE_URL.to_string()
            } else {
                value
            }
        };
        let timeout = env("COMPOSIO_TIMEOUT_SECS")
            .trim()
            .parse::<u64>()
            .unwrap_or(30)
            .clamp(5, 120);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let api_key = {
            let project = env("COMPOSIO_API_KEY").trim().to_string();
            if project.is_empty() {
                env("COMPOSIO_USER_API_KEY").trim().to_string()
            } else {
                project
            }
        };
        let mcp_key = {
            let dedicated = env("COMPOSIO_MCP_API_KEY").trim().to_string();
            if dedicated.is_empty() {
                env("COMPOSIO_MCP_USER_API_KEY").trim().to_string()
            } else {
                dedicated
            }
        };
        Self {
            api_key: (!api_key.is_empty()).then_some(api_key),
            mcp_api_key: (!mcp_key.is_empty()).then_some(mcp_key),
            base_url,
            public_url: env("PUBLIC_URL").trim().trim_end_matches('/').to_string(),
            frontend_url: env("FRONTEND_URL").trim().trim_end_matches('/').to_string(),
            http,
        }
    }

    pub fn configured(&self) -> bool {
        self.api_key.is_some()
    }

    fn api_key(&self) -> Result<&str, String> {
        self.api_key
            .as_deref()
            .ok_or_else(|| "Composio is not configured (set COMPOSIO_API_KEY)".to_string())
    }

    fn header_for(key: &str) -> &'static str {
        if key.starts_with("uak_") {
            "x-user-api-key"
        } else {
            "x-api-key"
        }
    }

    /// Whether the REST key is a user-level (`uak_`) key. User keys reach
    /// every project the user can access; production should use a project
    /// (`ak_`) key scoped to the Huuk project.
    pub fn uses_user_key(&self) -> bool {
        self.api_key
            .as_deref()
            .is_some_and(|key| key.starts_with("uak_"))
    }

    /// Whether a dedicated scoped MCP key is configured.
    pub fn has_mcp_key(&self) -> bool {
        self.mcp_api_key.is_some()
    }

    /// Whether the MCP key reuses the REST project/user secret. The two must
    /// differ so revoking the MCP key never breaks REST and vice versa.
    pub fn mcp_key_reuses_project_key(&self) -> bool {
        match (&self.api_key, &self.mcp_api_key) {
            (Some(rest), Some(mcp)) => rest == mcp,
            _ => false,
        }
    }

    /// Key exported to MCP clients. Fails closed: a dedicated scoped
    /// `COMPOSIO_MCP_API_KEY` is required, and it must differ from the REST
    /// project/user key so the full project key never reaches MCP clients.
    pub fn mcp_key(&self) -> Result<&str, String> {
        let mcp = self.mcp_api_key.as_deref().ok_or_else(|| {
            "COMPOSIO_MCP_API_KEY is not configured — MCP sessions are disabled \
             until a scoped key (Session management + Session tool execution only) is set"
                .to_string()
        })?;
        if Some(mcp) == self.api_key.as_deref() {
            return Err("COMPOSIO_MCP_API_KEY must differ from COMPOSIO_API_KEY — \
                use a scoped key so MCP clients never receive the full project key"
                .to_string());
        }
        Ok(mcp)
    }

    /// Header name and value an MCP client must send with `mcp.url`.
    pub fn mcp_header(&self) -> Result<(&'static str, String), String> {
        let key = self.mcp_key()?;
        Ok((Self::header_for(key), key.to_string()))
    }

    fn redact(&self, text: &str) -> String {
        let mut redacted = text.to_string();
        for key in [self.api_key.as_deref(), self.mcp_api_key.as_deref()]
            .into_iter()
            .flatten()
        {
            if !key.is_empty() {
                redacted = redacted.replace(key, "[redacted]");
            }
        }
        redacted
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let key = self.api_key()?.to_string();
        self.request_with_key(method, path, body, &key).await
    }

    async fn request_with_key(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        key: &str,
    ) -> Result<Value, String> {
        let url = format!("{}/{}", self.base_url, path.trim_start_matches('/'));
        let mut request = self
            .http
            .request(method, &url)
            .header(Self::header_for(key), key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| self.redact(&format!("composio request failed: {}", e.without_url())))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| self.redact(&format!("composio response read failed: {e}")))?;
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if !status.is_success() {
            let message = body
                .get("error")
                .and_then(|error| {
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| error.as_str())
                })
                .or_else(|| body.get("message").and_then(Value::as_str))
                .unwrap_or("Composio request failed");
            return Err(self.redact(&format!(
                "composio {} {}: {}",
                status.as_u16(),
                path,
                message
            )));
        }
        Ok(body)
    }

    /// Creates a session used only to mint Connect Links for one flow.
    /// `user_id` is always `owner_id(workspace_id)`, so the session — and every
    /// account connected through it — is scoped to one workspace.
    pub async fn create_session(&self, user_id: &str, toolkits: &[&str]) -> Result<String, String> {
        let body = json!({
            "user_id": user_id,
            "toolkits": { "enable": toolkits },
            // Huuk owns the connection flow; the agent's session must not
            // create or remove accounts behind the workspace's back.
            "manage_connections": { "enable": false }
        });
        let value = self
            .request(reqwest::Method::POST, "/tool_router/session", Some(body))
            .await
            .map_err(|error| {
                let label = toolkits.first().copied().unwrap_or("toolkit");
                missing_auth_config_message(label, &error).unwrap_or(error)
            })?;
        let parsed: SessionResponse = serde_json::from_value(value)
            .map_err(|_| "composio session response was missing session_id".to_string())?;
        Ok(parsed.session_id)
    }

    /// Starts a Connect Link for one toolkit inside a session. The OAuth
    /// callback is bound to the workspace (and browser) through the pending
    /// token in `oauth.rs`; only that workspace stores the account reference,
    /// and Huuk never stores the provider token itself.
    pub async fn create_link(
        &self,
        session_id: &str,
        toolkit: &str,
        callback_url: &str,
    ) -> Result<(String, String), String> {
        let body = json!({
            "toolkit": toolkit,
            "callback_url": callback_url,
        });
        let value = self
            .request(
                reqwest::Method::POST,
                &format!("/tool_router/session/{session_id}/link"),
                Some(body),
            )
            .await
            .map_err(|error| missing_auth_config_message(toolkit, &error).unwrap_or(error))?;
        let parsed: LinkResponse = serde_json::from_value(value)
            .map_err(|_| "composio link response was missing its URL".to_string())?;
        Ok((parsed.redirect_url, parsed.connected_account_id))
    }

    /// Reads a connected account's status (the response no longer includes the
    /// owning user id, so Huuk binds ownership when it creates the link).
    pub async fn get_account(&self, id: &str) -> Result<ConnectedAccount, String> {
        let value = self
            .request(
                reqwest::Method::GET,
                &format!("/connected_accounts/{id}"),
                None,
            )
            .await?;
        let toolkit = value
            .get("toolkit")
            .and_then(|toolkit| toolkit.get("slug"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let status = value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(ConnectedAccount {
            id: id.to_string(),
            toolkit,
            status,
        })
    }

    /// Revokes the provider grant, then removes the account reference.
    pub async fn remove_account(&self, id: &str) -> Result<(), String> {
        let revoke = self
            .request(
                reqwest::Method::POST,
                &format!("/connected_accounts/{id}/revoke"),
                Some(json!({})),
            )
            .await;
        if let Err(error) = revoke {
            // A disconnected/expired account cannot be revoked; deletion still
            // removes the local permission.
            tracing::warn!(%error, "composio revoke failed; deleting the account anyway");
        }
        self.request(
            reqwest::Method::DELETE,
            &format!("/connected_accounts/{id}"),
            None,
        )
        .await
        .map(|_| ())
    }

    /// Creates a session MCP endpoint scoped to the connected toolkits. The
    /// caller returns `mcp.url` plus `self.mcp_key()` to the workspace owner.
    pub async fn create_mcp_session(
        &self,
        user_id: &str,
        toolkits: &[&str],
        connected_accounts: &[(&str, &str)],
    ) -> Result<(String, String), String> {
        let key = self.mcp_key()?.to_string();
        let mut tools = serde_json::Map::new();
        for toolkit in toolkits {
            let allow = mcp_tools_for(toolkit);
            if !allow.is_empty() {
                tools.insert((*toolkit).to_string(), json!({ "enable": allow }));
            }
        }
        let mut accounts = serde_json::Map::new();
        for (toolkit, account_id) in connected_accounts {
            accounts.insert((*toolkit).to_string(), json!([account_id]));
        }
        let body = json!({
            "user_id": user_id,
            "toolkits": { "enable": toolkits },
            "tools": tools,
            "connected_accounts": accounts,
            "manage_connections": { "enable": false },
            "proxy_execute": { "enable": false },
            "experimental": {
                "no_elicitation_support_fallback": "deny",
                "permissions": { "default": "ask_every_call" }
            }
        });
        let value = self
            .request_with_key(
                reqwest::Method::POST,
                "/tool_router/session",
                Some(body),
                &key,
            )
            .await?;
        let parsed: McpSessionResponse = serde_json::from_value(value)
            .map_err(|_| "composio MCP session response was missing its URL".to_string())?;
        Ok((parsed.session_id, parsed.mcp.url))
    }

    /// Best-effort cleanup of a link-minting session.
    pub async fn delete_session(&self, id: &str) {
        if let Err(error) = self
            .request(
                reqwest::Method::DELETE,
                &format!("/tool_router/session/{id}"),
                None,
            )
            .await
        {
            tracing::warn!(%error, "composio session cleanup failed");
        }
    }

    /// Executes a Composio tool and returns its `data` payload.
    pub async fn execute(
        &self,
        tool: &str,
        user_id: &str,
        connected_account_id: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let body = json!({
            "user_id": user_id,
            "connected_account_id": connected_account_id,
            "arguments": arguments,
        });
        let value = self
            .request(
                reqwest::Method::POST,
                &format!("/tools/execute/{tool}"),
                Some(body),
            )
            .await?;
        self.response_data(&value)
    }

    /// Calls a provider endpoint with the connected account's credentials.
    pub async fn proxy(
        &self,
        user_id: &str,
        connected_account_id: &str,
        endpoint: &str,
        method: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut payload = json!({
            "user_id": user_id,
            "connected_account_id": connected_account_id,
            "endpoint": endpoint,
            "method": method,
        });
        if let Some(body) = body {
            payload["body"] = body;
        }
        let value = self
            .request(reqwest::Method::POST, "/tools/execute/proxy", Some(payload))
            .await?;
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        let status = value.get("status").and_then(Value::as_u64).unwrap_or(200);
        if !(200..300).contains(&status) {
            let message = data
                .get("error")
                .and_then(|error| {
                    error
                        .get("error_user_msg")
                        .and_then(Value::as_str)
                        .or_else(|| error.get("message").and_then(Value::as_str))
                })
                .or_else(|| data.get("message").and_then(Value::as_str))
                .unwrap_or("provider request failed");
            return Err(self.redact(&format!(
                "composio proxy request failed (HTTP {status}): {message}"
            )));
        }
        Ok(parse_data(data))
    }

    fn response_data(&self, value: &Value) -> Result<Value, String> {
        let successful = value
            .get("successful")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !successful {
            let message = value
                .get("error")
                .and_then(|error| {
                    error
                        .as_str()
                        .or_else(|| error.get("message").and_then(Value::as_str))
                })
                .unwrap_or("Composio tool execution failed");
            return Err(self.redact(message));
        }
        Ok(parse_data(
            value.get("data").cloned().unwrap_or(Value::Null),
        ))
    }
}

/// Composio tool `data` may be a JSON object or a JSON-encoded string.
pub fn parse_data(data: Value) -> Value {
    match data {
        Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
        other => other,
    }
}

/// Reads a non-empty string at any of `keys` from a tool payload.
pub fn string_at<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(found) = value.get(*key).and_then(Value::as_str) {
            if !found.trim().is_empty() {
                return Some(found.trim());
            }
        }
    }
    None
}

/// Nested lookup: each path segment walks one object level.
pub fn path_string<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for segment in path {
        current = current.get(*segment)?;
    }
    current.as_str().filter(|text| !text.trim().is_empty())
}

/// Depth-limited recursive string lookup. Composio tool payloads sometimes
/// wrap the provider object (`data.data`) and sometimes not; this reads either
/// shape without hard-coding every wrapper.
pub fn find_string<'a>(value: &'a Value, key: &str, depth: usize) -> Option<&'a str> {
    if depth == 0 {
        return None;
    }
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(key).and_then(Value::as_str) {
                if !found.trim().is_empty() {
                    return Some(found.trim());
                }
            }
            map.values()
                .find_map(|inner| find_string(inner, key, depth - 1))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|inner| find_string(inner, key, depth - 1)),
        _ => None,
    }
}

/// Depth-limited recursive array lookup (first matching key wins).
pub fn find_array<'a>(value: &'a Value, key: &str, depth: usize) -> Option<&'a Vec<Value>> {
    if depth == 0 {
        return None;
    }
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(key).and_then(Value::as_array) {
                return Some(found);
            }
            map.values()
                .find_map(|inner| find_array(inner, key, depth - 1))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|inner| find_array(inner, key, depth - 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_and_toolkit_mapping_is_stable() {
        assert_eq!(toolkits_for("meta"), vec!["facebook", "instagram"]);
        assert_eq!(toolkits_for("threads"), vec!["threads"]);
        assert_eq!(toolkits_for("x"), vec!["twitter"]);
        assert_eq!(platform_for_toolkit("instagram"), Some("meta"));
        assert_eq!(platform_for_toolkit("tiktok"), Some("tiktok"));
        assert_eq!(platform_for_toolkit("twitter"), Some("x"));
        assert_eq!(platform_for_toolkit("unknown"), None);
        assert_eq!(toolkit_label("twitter"), "X");
        assert_eq!(owner_id("ws-1"), "huuk:ws-1");
    }

    #[test]
    fn tool_data_parses_encoded_json() {
        let parsed = parse_data(Value::String(r#"{"id":"123"}"#.into()));
        assert_eq!(string_at(&parsed, &["id"]), Some("123"));
        let plain = parse_data(Value::String("hello".into()));
        assert_eq!(plain, Value::String("hello".into()));
    }

    #[test]
    fn settings_default_to_the_current_rest_version() {
        let settings = ComposioSettings::default();
        assert!(settings
            .base_url
            .starts_with("https://backend.composio.dev/api/v3"));
    }

    #[test]
    fn missing_auth_config_errors_name_the_toolkit_and_docs() {
        let raw = "composio 400 /tool_router/session: The following toolkits require \
                   auth configs but none exist and cannot be auto-created";
        let message = missing_auth_config_message("tiktok", raw).expect("mapped");
        assert!(message.contains("tiktok"), "names the toolkit: {message}");
        assert!(
            message.contains("Auth Config"),
            "explains the fix: {message}"
        );
        assert!(
            message.contains("docs/COMPOSIO.md#tiktok-auth-config"),
            "points at the TikTok setup: {message}"
        );
        let generic = missing_auth_config_message("threads", raw).expect("mapped");
        assert!(generic.contains("docs/COMPOSIO.md#2-auth-configs"));
        let x = missing_auth_config_message("twitter", raw).expect("mapped");
        assert!(x.contains("twitter"), "names the toolkit: {x}");
        assert!(x.contains("docs/COMPOSIO.md#2-auth-configs"));
    }

    #[test]
    fn unrelated_errors_pass_through_untouched() {
        assert!(missing_auth_config_message("tiktok", "composio 500 /tools: boom").is_none());
        assert!(missing_auth_config_message("tiktok", "").is_none());
    }

    fn settings_with_keys(rest: Option<&str>, mcp: Option<&str>) -> ComposioSettings {
        ComposioSettings {
            api_key: rest.map(str::to_string),
            mcp_api_key: mcp.map(str::to_string),
            base_url: DEFAULT_BASE_URL.to_string(),
            public_url: String::new(),
            frontend_url: String::new(),
            http: reqwest::Client::new(),
        }
    }

    #[test]
    fn mcp_key_fails_closed_without_a_scoped_key() {
        let settings = settings_with_keys(Some("ak_test_project_key"), None);
        let error = settings.mcp_key().expect_err("MCP must fail closed");
        assert!(
            error.contains("COMPOSIO_MCP_API_KEY"),
            "missing-key error must name the env var, got: {error}"
        );
        assert!(!settings.has_mcp_key());
    }

    #[test]
    fn mcp_key_rejects_reusing_the_project_key() {
        let settings = settings_with_keys(Some("ak_test_project_key"), Some("ak_test_project_key"));
        assert!(settings.mcp_key_reuses_project_key());
        let error = settings.mcp_key().expect_err("reused key must be rejected");
        assert!(
            error.contains("must differ"),
            "reuse error must explain the split, got: {error}"
        );
    }

    #[test]
    fn mcp_key_returns_only_the_scoped_key() {
        let settings =
            settings_with_keys(Some("ak_test_project_key"), Some("ak_test_scoped_mcp_key"));
        assert!(!settings.mcp_key_reuses_project_key());
        assert_eq!(settings.mcp_key().unwrap(), "ak_test_scoped_mcp_key");
        let (name, value) = settings.mcp_header().unwrap();
        assert_eq!(name, "x-api-key");
        assert_eq!(value, "ak_test_scoped_mcp_key");
        // The project key is never the value handed to MCP clients.
        assert_ne!(value, "ak_test_project_key");
    }

    #[test]
    fn rest_key_reports_user_level_keys_for_startup_warnings() {
        let user = settings_with_keys(Some("uak_test_user_key"), Some("ak_test_scoped_mcp_key"));
        assert!(user.uses_user_key());
        let project =
            settings_with_keys(Some("ak_test_project_key"), Some("ak_test_scoped_mcp_key"));
        assert!(!project.uses_user_key());
        let missing = settings_with_keys(None, None);
        assert!(!missing.uses_user_key());
        assert!(!missing.configured());
    }

    #[test]
    fn debug_never_prints_key_material() {
        let settings =
            settings_with_keys(Some("ak_test_project_key"), Some("ak_test_scoped_mcp_key"));
        let rendered = format!("{settings:?}");
        assert!(!rendered.contains("ak_test_project_key"));
        assert!(!rendered.contains("ak_test_scoped_mcp_key"));
    }
}
