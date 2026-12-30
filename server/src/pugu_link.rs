//! Owner handoff linking one Huuk workspace to one Pugu workspace (#44).
//!
//! The browser never talks to Pugu directly. The owner clicks **Connect Pugu**,
//! Huuk redirects them to Pugu's authorize page with a single-use `state`,
//! Pugu returns a one-time `code` to Huuk's callback, and Huuk exchanges the
//! code server-to-server, then seals the workspace-scoped credential with the
//! same vault as provider tokens (`server/src/secrets.rs`, AAD-bound to
//! `pugu:{workspace_id}`). No cookie or token is stored in the browser; Huuk
//! keeps only a sealed credential reference plus the linked workspace id/name.
//!
//! Endpoints (all owner-gated except status, which any workspace member may read):
//! - `POST /api/integrations/pugu/link` → `{ url }` + binding cookie
//! - `GET /api/integrations/pugu/callback?code&state` → redirect to frontend
//! - `GET /api/integrations/pugu/status` → `{ linked, ... }`
//! - `DELETE /api/integrations/pugu/link` → unlink (clears credential + link)
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use chrono::{Duration as ChronoDuration, Utc};
use serde::Deserialize;
use serde_json::json;

use crate::error::ApiError;
use crate::store::{random_hex, stamp};
use crate::AppState;

/// Browser-binding cookie for the Pugu handoff. Without it a valid `state`
/// proves only that *some* server flow existed, which would let an attacker
/// attach a victim's Pugu workspace to the attacker's Huuk workspace.
pub(crate) const PUGU_STATE_COOKIE: &str = "cp_pugu_link_state";

fn state_cookie(state: &str) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((PUGU_STATE_COOKIE, state.to_string()))
        .path("/api/integrations")
        .http_only(true)
        .secure(crate::handlers::cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::minutes(crate::pugu::LINK_TTL_MIN))
        .build()
        .to_string()
}

/// The callback the Pugu authorize page redirects to.
fn callback_url(public_url: &str) -> Result<String, ApiError> {
    let base = public_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(ApiError::bad_request(
            "PUBLIC_URL must be set for the Pugu workspace handoff",
        ));
    }
    Ok(format!("{base}/api/integrations/pugu/callback"))
}

fn frontend_redirect_url(frontend: &str, status: &str, reason: &str) -> String {
    let base = frontend.trim().trim_end_matches('/');
    if reason.is_empty() {
        format!("{base}/#/branding?tab=integrations&pugu={status}")
    } else {
        format!(
            "{base}/#/branding?tab=integrations&pugu={status}&reason={}",
            url_escape(reason)
        )
    }
}

/// `POST /api/integrations/pugu/link` — owner starts the handoff. Returns the
/// Pugu authorize URL and sets the binding cookie.
pub async fn link_start(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let (settings, public_url, token, workspace_id, workspace_name) = {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        let workspace_id = crate::handlers::active_workspace_id(&store, &headers)?;
        crate::handlers::ensure_workspace_owner(&store, &headers, &workspace_id)?;
        let settings = store.pugu.clone();
        if !settings.configured() {
            return Err(ApiError::bad_request(
                "Pugu is not configured on this server",
            ));
        }
        let (workspace_id, workspace_name) = {
            let credential_missing = !store.has_platform_token(&workspace_id, "pugu");
            let (linked_id, name) = {
                let workspace = store
                    .workspace(&workspace_id)
                    .ok_or_else(|| ApiError::not_found("workspace not found"))?;
                (workspace.pugu_workspace_id.clone(), workspace.name.clone())
            };
            if !linked_id.is_empty() && !credential_missing {
                return Err(ApiError::bad_request(
                    "this workspace is already linked to Pugu — unlink first to switch",
                ));
            }
            if credential_missing && !linked_id.is_empty() {
                // Restart or a failed vault left a half-link. Clear it so the
                // owner can start a fresh handoff instead of being stuck.
                if let Some(workspace) = store.workspace_mut(&workspace_id) {
                    workspace.pugu_workspace_id.clear();
                    workspace.pugu_workspace_name.clear();
                    workspace.pugu_linked_at = None;
                }
            }
            (workspace_id, name)
        };
        store.prune_ephemeral();
        let token = format!("pg-{}", random_hex(16));
        let mut entry = crate::oauth::OAuthState::new("pugu", &workspace_id);
        entry.account = crate::handlers::current_account(&store, &headers).unwrap_or_default();
        store.oauth_states.insert(token.clone(), entry);
        (
            settings,
            store.oauth.public_url.clone(),
            token,
            workspace_id,
            workspace_name,
        )
    };
    let redirect_uri = callback_url(&public_url)?;
    let authorize = format!(
        "{}/integrations/huuk/authorize?state={}&redirect_uri={}&workspace_id={}&workspace_name={}&scopes={}",
        settings.base_url,
        token,
        url_escape(&redirect_uri),
        workspace_id,
        url_escape(&workspace_name),
        url_escape(crate::pugu::LINK_SCOPES),
    );
    let mut response = Json(json!({ "url": authorize })).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&state_cookie(&token)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

/// `GET /api/integrations/pugu/callback` — Pugu redirect target. The token is
/// bound to the browser by an HttpOnly cookie; the state is single-use.
pub async fn link_callback(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Result<Response, ApiError> {
    let (frontend_url, public_url) = {
        let store = s.read().await;
        (
            store.oauth.frontend_url.clone(),
            store.oauth.public_url.clone(),
        )
    };
    let fail = |reason: &str| frontend_redirect_url(&frontend_url, "error", reason);
    if let Some(err) = q.error.clone() {
        let reason = q.error_description.clone().unwrap_or(err);
        return Ok(Redirect::to(&fail(&reason)).into_response());
    }
    let state = q.state.clone().unwrap_or_default();
    if state.is_empty()
        || crate::handlers::cookie_value(&headers, PUGU_STATE_COOKIE) != Some(state.as_str())
    {
        return Ok(
            Redirect::to(&fail("Pugu link state does not match this browser")).into_response(),
        );
    }
    let (settings, entry) = {
        let mut store = s.write().await;
        store.prune_ephemeral();
        let entry = store
            .oauth_states
            .get(&state)
            .cloned()
            .ok_or_else(|| ApiError::bad_request("invalid or expired Pugu link state"))?;
        if entry.platform != "pugu" {
            return Ok(Redirect::to(&fail("link state does not match Pugu")).into_response());
        }
        if Utc::now() - entry.created > ChronoDuration::minutes(crate::pugu::LINK_TTL_MIN) {
            store.oauth_states.remove(&state);
            return Ok(Redirect::to(&fail("link state expired")).into_response());
        }
        if store.setup.auth_required
            && !entry.account.is_empty()
            && crate::handlers::current_account(&store, &headers)
                .as_deref()
                .is_none_or(|email| !email.eq_ignore_ascii_case(&entry.account))
        {
            return Ok(
                Redirect::to(&fail("this Pugu link was started by a different account"))
                    .into_response(),
            );
        }
        store.oauth_states.remove(&state);
        (store.pugu.clone(), entry)
    };
    if s.read().await.workspace(&entry.workspace_id).is_none() {
        return Ok(Redirect::to(&fail(
            "the workspace was deleted — link again from a live workspace",
        ))
        .into_response());
    }
    let code = q.code.clone().unwrap_or_default();
    if code.is_empty() {
        return Ok(Redirect::to(&fail("Pugu did not return a link code")).into_response());
    }
    let redirect_uri = match callback_url(&public_url) {
        Ok(url) => url,
        Err(_) => {
            return Ok(Redirect::to(&fail(
                "PUBLIC_URL must be set for the Pugu workspace handoff",
            ))
            .into_response());
        }
    };
    let exchanged = match settings.link_exchange(&code, &redirect_uri).await {
        Ok(value) => value,
        Err(error) => return Ok(Redirect::to(&fail(&error)).into_response()),
    };
    let credential = crate::composio::string_at(
        &exchanged,
        &["credential", "token", "service_token", "access_token"],
    )
    .map(str::to_string)
    .unwrap_or_default();
    let pugu_workspace_id = crate::composio::string_at(
        &exchanged,
        &["workspace_id", "workspaceId", "pugu_workspace_id"],
    )
    .map(str::to_string)
    .unwrap_or_default();
    let pugu_workspace_name =
        crate::composio::string_at(&exchanged, &["workspace_name", "workspaceName", "name"])
            .map(str::to_string)
            .unwrap_or_default();
    if !credential.is_empty() && !credential.starts_with("pgi_") {
        tracing::warn!("pugu link credential is missing the pgi_ prefix — storing it anyway so a staging Pugu can still link");
    }
    if credential.is_empty() || pugu_workspace_id.is_empty() {
        return Ok(
            Redirect::to(&fail("Pugu did not return a workspace credential")).into_response(),
        );
    }
    {
        let mut store = s.write().await;
        let workspace_id = entry.workspace_id.clone();
        // Same vault as provider tokens, AAD-bound to this workspace's slot.
        store.set_platform_token(&workspace_id, "pugu", &credential);
        let Some(workspace) = store.workspace_mut(&workspace_id) else {
            store.clear_platform_token(&workspace_id, "pugu");
            return Ok(Redirect::to(&fail(
                "the workspace was deleted — link again from a live workspace",
            ))
            .into_response());
        };
        workspace.pugu_workspace_id = pugu_workspace_id;
        workspace.pugu_workspace_name = pugu_workspace_name;
        workspace.pugu_linked_at = Some(stamp());
    }
    Ok(Redirect::to(&frontend_redirect_url(&frontend_url, "ok", "")).into_response())
}

/// `GET /api/integrations/pugu/status` — link state for the active workspace.
/// Any workspace member may read it; only the owner may change it.
pub async fn link_status(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let store = s.read().await;
    let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
    let workspace = store
        .workspace(&ws_id)
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    let last_sync_at = store
        .pugu_brain
        .get(&ws_id)
        .map(|cached| cached.updated_at.clone())
        .unwrap_or_default();
    Ok(Json(json!({
        "linked": !workspace.pugu_workspace_id.is_empty() && store.has_platform_token(&ws_id, "pugu"),
        "puguWorkspaceId": workspace.pugu_workspace_id,
        "puguWorkspaceName": workspace.pugu_workspace_name,
        "linkedAt": workspace.pugu_linked_at,
        "lastSyncAt": if last_sync_at.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(last_sync_at) },
    })))
}

/// `DELETE /api/integrations/pugu/link` — owner unlinks. Revokes the
/// workspace credential at Pugu when reachable, then clears the sealed
/// credential and the link fields so sync stops; already-synced rows are kept.
pub async fn unlink(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (settings, credential) = {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
        crate::handlers::ensure_workspace_owner(&store, &headers, &ws_id)?;
        let credential = store.platform_token(&ws_id, "pugu");
        (store.pugu.clone(), credential)
    };
    if let Some(credential) = credential.as_deref() {
        if let Err(error) = settings.revoke_token(credential).await {
            tracing::warn!(%error, "pugu token revoke failed; clearing the local link anyway");
        }
    }
    {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
        crate::handlers::ensure_workspace_owner(&store, &headers, &ws_id)?;
        store.clear_platform_token(&ws_id, "pugu");
        if let Some(workspace) = store.workspace_mut(&ws_id) {
            workspace.pugu_workspace_id.clear();
            workspace.pugu_workspace_name.clear();
            workspace.pugu_linked_at = None;
        }
        store.pugu_brain.remove(&ws_id);
    }
    Ok(Json(json!({ "ok": true })))
}

fn url_escape(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
