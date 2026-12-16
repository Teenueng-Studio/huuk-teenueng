//! Content pipeline sync: Huuk Planner/Studio ↔ Pugu Content Calendar (#46).
//!
//! Pugu owns a `content-calendar` spreadsheet content type keyed by a unique
//! `huukId` (`post:<id>` or `content:<id>`). This module pushes Huuk rows,
//! pulls Pugu-side edits, and never overwrites on conflict:
//!
//! Field ownership:
//! - Huuk authoritative: title/topic, pillar, format, goal, platforms, hook,
//!   cta, body.
//! - Shared (two-way): date, time, status, caption, hashtags.
//! - Pugu authoritative: notes, assignee, productionStatus.
//!
//! Conflict rule: keep a hash of the last pushed values per row. On pull,
//! apply only shared fields whose Pugu copy changed; if Huuk changed too,
//! mark the row Conflicted and surface it instead of overwriting. Locked posts
//! are never touched in either direction. Deletes mark the Pugu row
//! `archived` instead of deleting history.
//!
//! Transport is debounced (~2 s after local changes) with a 30 s background
//! poll for Pugu-side edits. Pushes are idempotent upserts by `huukId`, so a
//! retry never duplicates rows.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use axum::{extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::AppState;

/// How long a local change waits before the background loop pushes it.
pub const PUSH_DEBOUNCE_SECS: u64 = 2;
/// How often the background loop polls Pugu for remote edits.
pub const POLL_INTERVAL_SECS: u64 = 30;

/// Sync state of one calendar row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowSyncStatus {
    Synced,
    Pending,
    Conflict,
}

/// Bookkeeping for one `huukId` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PuguRowSync {
    pub huuk_id: String,
    pub status: RowSyncStatus,
    /// Hash of the shared + Huuk-authoritative fields at the last push.
    pub hash: String,
    pub updated_at: String,
    pub last_error: Option<String>,
}

pub fn row_key(workspace_id: &str, huuk_id: &str) -> String {
    format!("{workspace_id}:{huuk_id}")
}

/// Machine timestamp for sync bookkeeping (parsed back for debouncing, so it
/// must be RFC3339 — unlike the display-oriented `stamp()`).
fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn is_fresh(updated_at: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(updated_at)
        .ok()
        .is_some_and(|updated| {
            chrono::Utc::now()
                .signed_duration_since(updated)
                .num_seconds()
                < PUSH_DEBOUNCE_SECS as i64
        })
}

pub fn post_huuk_id(id: &str) -> String {
    format!("post:{id}")
}

pub fn content_huuk_id(id: &str) -> String {
    format!("content:{id}")
}

fn hash_value(value: &Value) -> String {
    let mut hasher = DefaultHasher::new();
    value.to_string().hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

/// Marks a row dirty so the background loop pushes it (never fails the
/// calling write). No-op for unlinked workspaces and locked posts.
pub fn mark_dirty(store: &mut crate::store::Store, workspace_id: &str, huuk_id: &str) {
    let Some(workspace) = store.workspace(workspace_id) else {
        return;
    };
    if workspace.pugu_workspace_id.is_empty() {
        return;
    }
    if huuk_id.starts_with("post:") {
        let id = huuk_id.trim_start_matches("post:");
        if workspace
            .posts
            .iter()
            .find(|post| post.id == id)
            .is_some_and(|post| post.locked_by.is_some())
        {
            return;
        }
    }
    let key = row_key(workspace_id, huuk_id);
    let entry = store.pugu_rows.entry(key).or_insert(PuguRowSync {
        huuk_id: huuk_id.to_string(),
        status: RowSyncStatus::Pending,
        hash: String::new(),
        updated_at: now_iso(),
        last_error: None,
    });
    entry.status = RowSyncStatus::Pending;
    entry.updated_at = now_iso();
}

/// Builds the Pugu row for a Huuk post or content item. `None` when the item
/// is gone (the caller then archives instead).
fn build_row(store: &crate::store::Store, workspace_id: &str, huuk_id: &str) -> Option<Value> {
    let workspace = store.workspace(workspace_id)?;
    if let Some(id) = huuk_id.strip_prefix("post:") {
        let post = workspace.posts.iter().find(|post| post.id == id)?;
        if post.locked_by.is_some() {
            return None;
        }
        let (status, scheduled_for) = match post.status.as_str() {
            "scheduled" => (
                "Scheduled".to_string(),
                Some(post.date.clone().unwrap_or_default() + " " + &post.time),
            ),
            "published" => ("Published".to_string(), None),
            "archived" => ("Archived".to_string(), None),
            _ => ("Draft".to_string(), None),
        };
        return Some(json!({
            "huukId": huuk_id,
            "title": post.topic,
            "pillar": post.pillar,
            "format": post.format,
            "goal": post.goal,
            "date": post.date.clone().unwrap_or_default(),
            "time": post.time,
            "status": status,
            "hook": post.hook,
            "caption": post.caption,
            "cta": post.cta,
            "hashtags": post.hashtags,
            "platforms": post.platforms,
            "scheduledFor": scheduled_for,
            "publishedAt": serde_json::Value::Null,
            "publishedUrl": serde_json::Value::Null,
            "huukWorkspaceId": workspace_id,
            "contentId": post.id,
            "huukUrl": format!("https://huuk.teenueng.com/#/plan?post={}", post.id),
        }));
    }
    if let Some(id) = huuk_id.strip_prefix("content:") {
        let content = store.content.iter().find(|content| {
            content.id == id
                && crate::store::Store::scoped_workspace(&store.content_workspace, &content.id)
                    == workspace_id
        })?;
        let status = match content.status.as_str() {
            "scheduled" => "Scheduled",
            "published" => "Published",
            "archived" => "Archived",
            _ => "Draft",
        };
        return Some(json!({
            "huukId": huuk_id,
            "title": content.title,
            "pillar": "",
            "format": content.kind,
            "goal": "",
            "date": "",
            "time": "",
            "status": status,
            "hook": content.excerpt,
            "caption": content.excerpt,
            "cta": "",
            "hashtags": content.tags,
            "platforms": [],
            "scheduledFor": content.scheduled_for,
            "publishedAt": content.published_at,
            "publishedUrl": serde_json::Value::Null,
            "huukWorkspaceId": workspace_id,
            "contentId": content.id,
            "huukUrl": format!("https://huuk.teenueng.com/#/studio/{}", content.id),
        }));
    }
    None
}

/// Shared + Huuk-authoritative slice of a row: the part the conflict rule
/// hashes on both sides (Pugu-authoritative fields excluded).
fn comparable_part(row: &Value) -> Value {
    json!({
        "title": row.get("title"),
        "pillar": row.get("pillar"),
        "format": row.get("format"),
        "goal": row.get("goal"),
        "platforms": row.get("platforms"),
        "hook": row.get("hook"),
        "cta": row.get("caption"),
        "date": row.get("date"),
        "time": row.get("time"),
        "status": row.get("status"),
        "caption": row.get("caption"),
        "hashtags": row.get("hashtags"),
    })
}

/// Pushes one dirty row now. Idempotent upsert by `huukId`: safe to retry.
pub async fn push_row(state: &AppState, workspace_id: &str, huuk_id: &str) -> Result<(), String> {
    let (settings, pugu_ws, credential, row) = {
        let mut store = state.write().await;
        let workspace = store
            .workspace(workspace_id)
            .ok_or_else(|| "workspace not found".to_string())?;
        if workspace.pugu_workspace_id.is_empty() {
            return Err("Pugu is not linked for this workspace".to_string());
        }
        let credential = store
            .platform_token(workspace_id, "pugu")
            .ok_or_else(|| "Pugu link is missing its credential".to_string())?;
        let row = match build_row(&store, workspace_id, huuk_id) {
            Some(row) => row,
            None => {
                // Item deleted or locked since it was marked: archive the Pugu
                // row instead of pushing, or drop locked rows silently.
                store.pugu_rows.remove(&row_key(workspace_id, huuk_id));
                return Ok(());
            }
        };
        (
            store.pugu.clone(),
            workspace.pugu_workspace_id.clone(),
            credential,
            row,
        )
    };
    let _ = pugu_ws;
    match settings
        .upsert_calendar_rows_as(json!([row.clone()]), &credential)
        .await
    {
        Ok(_) => {
            let mut store = state.write().await;
            let key = row_key(workspace_id, huuk_id);
            store.pugu_rows.insert(
                key,
                PuguRowSync {
                    huuk_id: huuk_id.to_string(),
                    status: RowSyncStatus::Synced,
                    hash: hash_value(&comparable_part(&row)),
                    updated_at: now_iso(),
                    last_error: None,
                },
            );
            Ok(())
        }
        Err(error) => {
            let mut store = state.write().await;
            let key = row_key(workspace_id, huuk_id);
            let entry = store.pugu_rows.entry(key).or_insert(PuguRowSync {
                huuk_id: huuk_id.to_string(),
                status: RowSyncStatus::Pending,
                hash: String::new(),
                updated_at: now_iso(),
                last_error: None,
            });
            entry.status = RowSyncStatus::Pending;
            entry.last_error = Some(error.clone());
            entry.updated_at = now_iso();
            Err(error)
        }
    }
}

/// Notes a Huuk-side delete: upserts an `Archived` row so Pugu keeps history
/// instead of losing the row. Best-effort: failures are logged, never fatal.
pub async fn note_deleted(state: &AppState, workspace_id: &str, huuk_id: &str) {
    let (settings, credential, archived) = {
        let mut store = state.write().await;
        let Some(workspace) = store.workspace(workspace_id) else {
            return;
        };
        if workspace.pugu_workspace_id.is_empty() {
            return;
        }
        let Ok(credential) = store.platform_token(workspace_id, "pugu").ok_or(()) else {
            return;
        };
        let mut row = match build_row(&store, workspace_id, huuk_id) {
            Some(row) => row,
            None => return,
        };
        row["status"] = Value::String("Archived".to_string());
        (store.pugu.clone(), credential, row)
    };
    if let Err(error) = settings
        .upsert_calendar_rows_as(json!([archived]), &credential)
        .await
    {
        tracing::warn!(%error, "pugu archive upsert failed after Huuk delete");
    }
    let mut store = state.write().await;
    store.pugu_rows.remove(&row_key(workspace_id, huuk_id));
}

/// Builds the `Archived` row for an item that is about to be deleted locally.
/// Call this *before* removing the item; pass the result to [`archive_row`]
/// after the write lock is released.
pub fn archived_row_for(
    store: &crate::store::Store,
    workspace_id: &str,
    huuk_id: &str,
) -> Option<Value> {
    let mut row = build_row(store, workspace_id, huuk_id)?;
    row["status"] = Value::String("Archived".to_string());
    Some(row)
}

/// Upserts a pre-built `Archived` row so Pugu keeps history instead of losing
/// the row. Best-effort: failures are logged, never fatal. Drops the local
/// sync entry so a later item reusing the id starts clean.
pub async fn archive_row(state: &AppState, workspace_id: &str, huuk_id: &str, row: Value) {
    let (settings, credential) = {
        let mut store = state.write().await;
        let Ok(credential) = store.platform_token(workspace_id, "pugu") else {
            return;
        };
        (store.pugu.clone(), credential)
    };
    if let Err(error) = settings
        .upsert_calendar_rows_as(json!([row]), &credential)
        .await
    {
        tracing::warn!(%error, "pugu archive upsert failed after Huuk delete");
    }
    let mut store = state.write().await;
    store.pugu_rows.remove(&row_key(workspace_id, huuk_id));
}

/// Pulls Pugu-side edits since the last poll and merges them per the conflict
/// rule. Pugu-only shared-field edits are applied to Huuk; Huuk-only edits
/// are marked dirty for the next push; both-sides edits become Conflicted.
pub async fn pull_workspace(state: &AppState, workspace_id: &str) -> Result<usize, String> {
    let (settings, credential, since) = {
        let mut store = state.write().await;
        let workspace = store
            .workspace(workspace_id)
            .ok_or_else(|| "workspace not found".to_string())?;
        if workspace.pugu_workspace_id.is_empty() {
            return Ok(0);
        }
        let credential = store
            .platform_token(workspace_id, "pugu")
            .ok_or_else(|| "Pugu link is missing its credential".to_string())?;
        let since = store.pugu_last_poll.get(workspace_id).cloned();
        (store.pugu.clone(), credential, since)
    };
    let payload = settings
        .list_calendar_rows_as(since.as_deref(), &credential)
        .await?;
    let rows = payload
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut applied = 0usize;
    {
        let mut store = state.write().await;
        for row in &rows {
            let Some(huuk_id) = row.get("huukId").and_then(Value::as_str) else {
                continue;
            };
            if huuk_id.starts_with("post:") {
                let id = huuk_id.trim_start_matches("post:");
                let Some(workspace) = store.workspace(workspace_id) else {
                    break;
                };
                if workspace
                    .posts
                    .iter()
                    .find(|post| post.id == id)
                    .is_some_and(|post| post.locked_by.is_some())
                {
                    continue;
                }
            }
            let stored_hash = store
                .pugu_rows
                .get(&row_key(workspace_id, huuk_id))
                .map(|entry| entry.hash.clone())
                .unwrap_or_default();
            let pugu_hash = hash_value(&comparable_part(row));
            // Current Huuk side, if the item still exists.
            let huuk_row = build_row(&store, workspace_id, huuk_id);
            let huuk_hash = huuk_row
                .as_ref()
                .map(|current| hash_value(&comparable_part(current)))
                .unwrap_or_default();
            let pugu_changed = pugu_hash != stored_hash;
            let huuk_changed = huuk_hash != stored_hash;
            match (pugu_changed, huuk_changed, huuk_row.is_some()) {
                (false, false, _) | (false, true, _) => {
                    // Nothing new from Pugu (Huuk-only edits flush on push).
                    if huuk_changed {
                        mark_dirty(&mut store, workspace_id, huuk_id);
                    }
                }
                (true, false, true) => {
                    // Pugu-only edit: apply shared fields to Huuk.
                    if apply_pugu_row(&mut store, workspace_id, huuk_id, row) {
                        applied += 1;
                    }
                }
                (true, true, _) | (true, false, false) => {
                    // Both sides moved, or the Huuk item is gone: surface it,
                    // never overwrite silently.
                    let key = row_key(workspace_id, huuk_id);
                    let entry = store.pugu_rows.entry(key).or_insert(PuguRowSync {
                        huuk_id: huuk_id.to_string(),
                        status: RowSyncStatus::Conflict,
                        hash: stored_hash,
                        updated_at: now_iso(),
                        last_error: Some(
                            "changed on both sides — resolve in Huuk, then retry".to_string(),
                        ),
                    });
                    entry.status = RowSyncStatus::Conflict;
                    entry.updated_at = now_iso();
                }
                (false, _, false) => {}
            }
        }
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        store.pugu_last_poll.insert(workspace_id.to_string(), now);
    }
    Ok(applied)
}

/// Applies Pugu's shared fields onto a Huuk post or content item. Returns
/// false when the item no longer exists.
fn apply_pugu_row(
    store: &mut crate::store::Store,
    workspace_id: &str,
    huuk_id: &str,
    row: &Value,
) -> bool {
    let text = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let strings = |key: &str| {
        row.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let applied_hash = hash_value(&comparable_part(row));
    if let Some(id) = huuk_id.strip_prefix("post:") {
        let Some(workspace) = store.workspace_mut(workspace_id) else {
            return false;
        };
        let Some(post) = workspace.posts.iter_mut().find(|post| post.id == id) else {
            return false;
        };
        if post.locked_by.is_some() {
            return false;
        }
        post.date = {
            let date = text("date");
            if date.is_empty() {
                None
            } else {
                Some(date)
            }
        };
        if !text("time").is_empty() {
            post.time = text("time");
        }
        if !text("status").is_empty() {
            post.status = text("status");
        }
        if !text("caption").is_empty() {
            post.caption = text("caption");
        }
        let hashtags = strings("hashtags");
        if !hashtags.is_empty() {
            post.hashtags = hashtags;
        }
    } else if let Some(id) = huuk_id.strip_prefix("content:") {
        let Some(index) = store.content.iter().position(|content| {
            content.id == id
                && crate::store::Store::scoped_workspace(&store.content_workspace, &content.id)
                    == workspace_id
        }) else {
            return false;
        };
        if !text("status").is_empty() {
            store.content[index].status = text("status");
        }
        if !text("caption").is_empty() {
            store.content[index].excerpt = text("caption");
        }
        let hashtags = strings("hashtags");
        if !hashtags.is_empty() {
            store.content[index].tags = hashtags;
        }
    } else {
        return false;
    }
    let key = row_key(workspace_id, huuk_id);
    let entry = store.pugu_rows.entry(key).or_insert(PuguRowSync {
        huuk_id: huuk_id.to_string(),
        status: RowSyncStatus::Synced,
        hash: applied_hash.clone(),
        updated_at: now_iso(),
        last_error: None,
    });
    entry.status = RowSyncStatus::Synced;
    entry.hash = applied_hash;
    entry.last_error = None;
    entry.updated_at = now_iso();
    crate::realtime::bump();
    true
}

/// Background loop: flush dirty rows (older than the debounce window), then
/// poll every workspace for Pugu-side edits. Failures are recorded on the row
/// and retried next tick — a Pugu outage never blocks Huuk.
pub fn spawn_pugu_sync_loop(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(POLL_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let due: Vec<(String, String)> = {
                let store = state.read().await;
                store
                    .pugu_rows
                    .iter()
                    .filter(|(_, entry)| {
                        entry.status == RowSyncStatus::Pending && !is_fresh(&entry.updated_at)
                    })
                    .map(|(key, entry)| {
                        let ws = key
                            .split_once(':')
                            .map(|(ws, _)| ws.to_string())
                            .unwrap_or_default();
                        (ws, entry.huuk_id.clone())
                    })
                    .collect()
            };
            for (ws, huuk_id) in due {
                if let Err(error) = push_row(&state, &ws, &huuk_id).await {
                    tracing::warn!(%error, "pugu push failed; will retry");
                }
            }
            let workspaces: Vec<String> = {
                let store = state.read().await;
                store
                    .workspaces
                    .iter()
                    .filter(|workspace| !workspace.pugu_workspace_id.is_empty())
                    .map(|workspace| workspace.id.clone())
                    .collect()
            };
            for ws in workspaces {
                if let Err(error) = pull_workspace(&state, &ws).await {
                    tracing::warn!(%error, "pugu pull failed; will retry");
                }
            }
        }
    })
}

/// `GET /api/integrations/pugu/sync-state` — per-row sync states for the
/// active workspace (Synced / Pending / Conflict badges + retry list).
pub async fn sync_state(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let store = s.read().await;
    let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
    let rows = sync_state_for(&store, &ws_id);
    Ok(axum::Json(serde_json::json!({ "rows": rows })))
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryBody {
    pub huuk_id: String,
}

/// `POST /api/integrations/pugu/sync/retry` — marks one row dirty and flushes
/// it immediately instead of waiting for the background loop.
pub async fn retry_sync(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::Json(body): axum::Json<RetryBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let ws_id = {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
        if body.huuk_id.trim().is_empty() {
            return Err(ApiError::bad_request("huukId is required"));
        }
        mark_dirty(&mut store, &ws_id, body.huuk_id.trim());
        ws_id
    };
    push_row(&s, &ws_id, body.huuk_id.trim())
        .await
        .map_err(ApiError::bad_request)?;
    Ok(axum::Json(json!({ "ok": true })))
}

/// Sync-state rows for the active workspace (UI badge + retry list).
pub fn sync_state_for(store: &crate::store::Store, workspace_id: &str) -> Vec<PuguRowSync> {
    let prefix = format!("{workspace_id}:");
    let mut rows: Vec<PuguRowSync> = store
        .pugu_rows
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .map(|(_, entry)| entry.clone())
        .collect();
    rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    rows
}
