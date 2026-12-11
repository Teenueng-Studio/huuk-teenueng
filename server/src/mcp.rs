//! Composio session MCP for workspace owners.
//!
//! Huuk does not host an MCP server. It creates a Composio session scoped to the
//! workspace's connected social toolkits and returns the session MCP URL plus
//! the dedicated scoped key. The agent then calls Composio's social tools
//! directly; Huuk keeps only the session reference for listing and revocation.
use std::collections::{BTreeSet, HashMap};

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::handlers::{active_workspace_id, ensure_workspace_owner, require_perm};
use crate::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSessionRef {
    pub session_id: String,
    pub workspace_id: String,
    pub toolkits: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSessionView {
    pub session_id: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub toolkits: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSessionSummary {
    pub session_id: String,
    pub toolkits: Vec<String>,
    pub created_at: String,
}

/// `POST /api/mcp/session` — owner-only. Mints a Composio session MCP endpoint.
pub async fn create_session(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<McpSessionView>, ApiError> {
    let (settings, workspace_id, toolkits, accounts) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "platforms.manage")?;
        let workspace_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &workspace_id)?;
        let settings = store.composio.clone();
        if !settings.configured() {
            return Err(ApiError::bad_request(
                "Composio is not configured on this server",
            ));
        }
        let workspace = store
            .workspace(&workspace_id)
            .ok_or_else(|| ApiError::not_found("workspace not found"))?;
        let mut toolkits: BTreeSet<String> = BTreeSet::new();
        let mut accounts: Vec<(String, String)> = Vec::new();
        for connection in &workspace.connections {
            for account in &connection.composio_accounts {
                if !account.status.eq_ignore_ascii_case("ACTIVE") {
                    continue;
                }
                toolkits.insert(account.toolkit.clone());
                accounts.push((
                    account.toolkit.clone(),
                    account.connected_account_id.clone(),
                ));
            }
        }
        if toolkits.is_empty() {
            return Err(ApiError::bad_request(
                "connect at least one social account before creating an MCP session",
            ));
        }
        (
            settings,
            workspace_id,
            toolkits.into_iter().collect::<Vec<_>>(),
            accounts,
        )
    };

    let owner = crate::composio::owner_id(&workspace_id);
    let toolkit_refs: Vec<&str> = toolkits.iter().map(String::as_str).collect();
    let account_refs: Vec<(&str, &str)> = accounts
        .iter()
        .map(|(toolkit, id)| (toolkit.as_str(), id.as_str()))
        .collect();
    let (session_id, url) = settings
        .create_mcp_session(&owner, &toolkit_refs, &account_refs)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    let (header_name, header_value) = settings
        .mcp_header()
        .map_err(|error| ApiError::bad_request(&error))?;
    let created_at = crate::store::stamp();
    {
        let mut store = s.write().await;
        store.mcp_sessions.insert(
            session_id.clone(),
            McpSessionRef {
                session_id: session_id.clone(),
                workspace_id,
                toolkits: toolkits.clone(),
                created_at: created_at.clone(),
            },
        );
    }
    let mut response_headers = HashMap::new();
    response_headers.insert(header_name.to_string(), header_value);
    Ok(Json(McpSessionView {
        session_id,
        url,
        headers: response_headers,
        toolkits,
        created_at,
    }))
}

/// `GET /api/mcp/session` — list the workspace's active MCP sessions.
pub async fn list_sessions(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<McpSessionSummary>>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "platforms.manage")?;
    let workspace_id = active_workspace_id(&store, &headers)?;
    ensure_workspace_owner(&store, &headers, &workspace_id)?;
    let mut sessions: Vec<McpSessionSummary> = store
        .mcp_sessions
        .values()
        .filter(|session| session.workspace_id == workspace_id)
        .map(|session| McpSessionSummary {
            session_id: session.session_id.clone(),
            toolkits: session.toolkits.clone(),
            created_at: session.created_at.clone(),
        })
        .collect();
    sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(Json(sessions))
}

/// `DELETE /api/mcp/session/{id}` — revoke a session at Composio.
pub async fn delete_session(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (settings, removed) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "platforms.manage")?;
        let workspace_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &workspace_id)?;
        let allowed = store
            .mcp_sessions
            .get(&id)
            .is_some_and(|session| session.workspace_id == workspace_id);
        if !allowed {
            return Err(ApiError::not_found("MCP session not found"));
        }
        let settings = store.composio.clone();
        let removed = store.mcp_sessions.remove(&id);
        (settings, removed)
    };
    if removed.is_some() {
        settings.delete_session(&id).await;
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}
