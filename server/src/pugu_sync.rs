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

/// Pugu may send title-case statuses (`Scheduled`); Huuk stores lowercase.
pub fn normalize_status(status: &str) -> String {
    match status.trim().to_ascii_lowercase().as_str() {
        "draft" | "review" | "scheduled" | "published" | "archived" | "failed" | "idea"
        | "planned" => status.trim().to_ascii_lowercase(),
        other => other.to_string(),
    }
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
    let linked = store
        .workspace(workspace_id)
        .is_some_and(|workspace| !workspace.pugu_workspace_id.is_empty());
    if !linked {
        return;
    }
    if huuk_id.starts_with("post:") {
        let id = huuk_id.trim_start_matches("post:");
        if scoped_post(store, workspace_id, id).is_some_and(|post| post.locked_by.is_some()) {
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
fn scoped_post<'a>(
    store: &'a crate::store::Store,
    workspace_id: &str,
    id: &str,
) -> Option<&'a crate::model::Post> {
    if crate::store::Store::scoped_workspace(&store.post_workspace, id) != workspace_id {
        return None;
    }
    store.posts.iter().find(|post| post.id == id)
}

fn build_row(store: &crate::store::Store, workspace_id: &str, huuk_id: &str) -> Option<Value> {
    store.workspace(workspace_id)?;
    if let Some(id) = huuk_id.strip_prefix("post:") {
        let post = scoped_post(store, workspace_id, id)?;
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
        let (reach, impressions, engagement) = post_metrics(store, workspace_id, &post.id);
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
            "reach": reach,
            "impressions": impressions,
            "engagement": engagement,
            "lastSyncedAt": now_iso(),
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
            "publishedUrl": content.published_url,
            "huukWorkspaceId": workspace_id,
            "contentId": content.id,
            "huukUrl": format!("https://huuk.teenueng.com/#/studio/{}", content.id),
        }));
    }
    None
}

/// Aggregate imported metrics for one post: reach is the best single
/// placement, impressions/engagement are summed. `lastSyncedAt` is excluded —
/// it changes on every write and would make every row permanently dirty.
fn post_metrics(store: &crate::store::Store, workspace_id: &str, post_id: &str) -> (u64, u64, u64) {
    let mut reach = 0u64;
    let mut impressions = 0u64;
    let mut engagement = 0u64;
    for metric in &store.metrics {
        if metric.post_id != post_id {
            continue;
        }
        if crate::store::Store::scoped_workspace(
            &store.metric_workspace,
            &format!("{post_id}:{}", metric.platform),
        ) != workspace_id
        {
            continue;
        }
        reach = reach.max(metric.views);
        impressions = impressions.saturating_add(metric.views);
        engagement = engagement.saturating_add(metric.likes);
    }
    (reach, impressions, engagement)
}

/// Shared + Huuk-authoritative slice of a row: the part the conflict rule
/// hashes on both sides (Pugu-authoritative fields and `lastSyncedAt` excluded).
fn comparable_part(row: &Value) -> Value {
    json!({
        "title": row.get("title"),
        "pillar": row.get("pillar"),
        "format": row.get("format"),
        "goal": row.get("goal"),
        "platforms": row.get("platforms"),
        "hook": row.get("hook"),
        "cta": row.get("cta"),
        "date": row.get("date"),
        "time": row.get("time"),
        "status": row.get("status"),
        "caption": row.get("caption"),
        "hashtags": row.get("hashtags"),
        "publishedUrl": row.get("publishedUrl"),
        "reach": row.get("reach"),
        "impressions": row.get("impressions"),
        "engagement": row.get("engagement"),
        "error": row.get("error"),
    })
}

/// Pushes one dirty row now. Idempotent upsert by `huukId`: safe to retry.
pub async fn push_row(state: &AppState, workspace_id: &str, huuk_id: &str) -> Result<(), String> {
    let (settings, credential, row) = {
        let mut store = state.write().await;
        {
            let workspace = store
                .workspace(workspace_id)
                .ok_or_else(|| "workspace not found".to_string())?;
            if workspace.pugu_workspace_id.is_empty() {
                return Err("Pugu is not linked for this workspace".to_string());
            }
        }
        let credential = store
            .platform_token(workspace_id, "pugu")
            .ok_or_else(|| "Pugu link is missing its credential".to_string())?;
        let mut row = match build_row(&store, workspace_id, huuk_id) {
            Some(row) => row,
            None => {
                // Item deleted or locked since it was marked: archive the Pugu
                // row instead of pushing, or drop locked rows silently.
                store.pugu_rows.remove(&row_key(workspace_id, huuk_id));
                return Ok(());
            }
        };
        // A pending write-back outcome (e.g. a failed social publish) rides
        // on this push as a Failed status + error, then clears.
        if let Some(pending) = store.pugu_pending.get(&row_key(workspace_id, huuk_id)) {
            row["status"] = Value::String(pending.status.clone());
            row["error"] = pending
                .error
                .clone()
                .map(Value::String)
                .unwrap_or(Value::String(String::new()));
        }
        (store.pugu.clone(), credential, row)
    };
    match settings
        .upsert_calendar_rows_as(json!([row.clone()]), &credential)
        .await
    {
        Ok(_) => {
            let mut store = state.write().await;
            let key = row_key(workspace_id, huuk_id);
            store.pugu_pending.remove(&key);
            store.pugu_rows.insert(
                key.clone(),
                PuguRowSync {
                    huuk_id: huuk_id.to_string(),
                    status: RowSyncStatus::Synced,
                    hash: hash_value(&comparable_part(&row)),
                    updated_at: now_iso(),
                    last_error: None,
                },
            );
            audit_push(
                &mut store,
                PuguAudit {
                    at: now_iso(),
                    workspace_id: workspace_id.to_string(),
                    huuk_id: huuk_id.to_string(),
                    op: "upsert".to_string(),
                    result: "ok".to_string(),
                },
            );
            Ok(())
        }
        Err(error) => {
            // 409 means Pugu already has this huukId. Treat as success and
            // pull on the next cycle instead of inserting a duplicate row.
            if error.contains("409") {
                let mut store = state.write().await;
                let key = row_key(workspace_id, huuk_id);
                store.pugu_pending.remove(&key);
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
                return Ok(());
            }
            let mut store = state.write().await;
            let key = row_key(workspace_id, huuk_id);
            let entry = store.pugu_rows.entry(key.clone()).or_insert(PuguRowSync {
                huuk_id: huuk_id.to_string(),
                status: RowSyncStatus::Pending,
                hash: String::new(),
                updated_at: now_iso(),
                last_error: None,
            });
            entry.status = RowSyncStatus::Pending;
            entry.last_error = Some(error.clone());
            entry.updated_at = now_iso();
            audit_push(
                &mut store,
                PuguAudit {
                    at: now_iso(),
                    workspace_id: workspace_id.to_string(),
                    huuk_id: huuk_id.to_string(),
                    op: "upsert".to_string(),
                    result: format!("error: {error}"),
                },
            );
            Err(error)
        }
    }
}

/// Records a social-publish outcome for the write-back path (#47). Success
/// stores the provider permalink on the content and clears any failure;
/// failure stores a `Failed` override with the Huuk error so the next push
/// surfaces it in Pugu. Infallible: a Pugu outage must never fail publishing.
pub fn note_social_outcome(
    store: &mut crate::store::Store,
    workspace_id: &str,
    content_id: &str,
    url: Option<&str>,
    error: Option<&str>,
) {
    let huuk_id = content_huuk_id(content_id);
    let key = row_key(workspace_id, &huuk_id);
    match (url, error) {
        (Some(link), _) => {
            if let Some(content) = store.content.iter_mut().find(|content| {
                content.id == content_id
                    && crate::store::Store::scoped_workspace(&store.content_workspace, &content.id)
                        == workspace_id
            }) {
                content.published_url = Some(link.to_string());
            }
            store.pugu_pending.remove(&key);
        }
        (None, Some(message)) => {
            store.pugu_pending.insert(
                key,
                PendingWrite {
                    status: "Failed".to_string(),
                    error: Some(message.to_string()),
                    updated_at: now_iso(),
                },
            );
        }
        (None, None) => {}
    }
    if store
        .workspace(workspace_id)
        .is_some_and(|workspace| !workspace.pugu_workspace_id.is_empty())
    {
        mark_dirty(store, workspace_id, &huuk_id);
    }
}

/// Batch metrics write-back (#47): one upsert call carrying every affected
/// row. Rows whose hash is unchanged are skipped; overrides apply; failures
/// mark rows dirty for the background loop instead of failing the import.
pub async fn flush_metrics(state: &AppState, workspace_id: &str, huuk_ids: &[String]) -> usize {
    let (settings, credential, rows) = {
        let mut store = state.write().await;
        let Some(credential) = store.platform_token(workspace_id, "pugu") else {
            return 0;
        };
        let mut rows = Vec::new();
        for huuk_id in huuk_ids {
            let Some(mut row) = build_row(&store, workspace_id, huuk_id) else {
                continue;
            };
            if let Some(pending) = store.pugu_pending.get(&row_key(workspace_id, huuk_id)) {
                row["status"] = Value::String(pending.status.clone());
                row["error"] = pending
                    .error
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::String(String::new()));
            }
            let hash = hash_value(&comparable_part(&row));
            let unchanged = store
                .pugu_rows
                .get(&row_key(workspace_id, huuk_id))
                .is_some_and(|entry| entry.hash == hash);
            if !unchanged {
                rows.push((huuk_id.clone(), hash, row));
            }
        }
        if rows.is_empty() {
            return 0;
        }
        let payload: Vec<Value> = rows.iter().map(|(_, _, row)| row.clone()).collect();
        (store.pugu.clone(), credential, payload)
    };
    let count = rows.len();
    match settings
        .upsert_calendar_rows_as(json!(rows), &credential)
        .await
    {
        Ok(_) => {
            let mut store = state.write().await;
            for row in rows {
                if let Some(huuk_id) = row.get("huukId").and_then(Value::as_str) {
                    let key = row_key(workspace_id, huuk_id);
                    store.pugu_pending.remove(&key);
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
                    audit_push(
                        &mut store,
                        PuguAudit {
                            at: now_iso(),
                            workspace_id: workspace_id.to_string(),
                            huuk_id: huuk_id.to_string(),
                            op: "metrics".to_string(),
                            result: "ok".to_string(),
                        },
                    );
                }
            }
            count
        }
        Err(error) => {
            let mut store = state.write().await;
            for huuk_id in huuk_ids {
                mark_dirty(&mut store, workspace_id, huuk_id);
                audit_push(
                    &mut store,
                    PuguAudit {
                        at: now_iso(),
                        workspace_id: workspace_id.to_string(),
                        huuk_id: huuk_id.clone(),
                        op: "metrics".to_string(),
                        result: format!("error: {error}"),
                    },
                );
            }
            tracing::warn!(%error, "pugu metrics write-back failed; rows marked pending");
            0
        }
    }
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
        let Some(credential) = store.platform_token(workspace_id, "pugu") else {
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
        {
            let workspace = store
                .workspace(workspace_id)
                .ok_or_else(|| "workspace not found".to_string())?;
            if workspace.pugu_workspace_id.is_empty() {
                return Ok(0);
            }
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
                if scoped_post(&store, workspace_id, id)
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
            // No baseline yet (first sync, restart, or re-link). Do not treat
            // that as a two-sided conflict: adopt a matching copy, otherwise
            // push Huuk's current row.
            if stored_hash.is_empty() {
                let key = row_key(workspace_id, huuk_id);
                if huuk_row.is_some() && huuk_hash == pugu_hash {
                    store.pugu_rows.insert(
                        key,
                        PuguRowSync {
                            huuk_id: huuk_id.to_string(),
                            status: RowSyncStatus::Synced,
                            hash: huuk_hash,
                            updated_at: now_iso(),
                            last_error: None,
                        },
                    );
                } else if huuk_row.is_some() {
                    mark_dirty(&mut store, workspace_id, huuk_id);
                }
                continue;
            }
            let pugu_changed = pugu_hash != stored_hash;
            let huuk_changed = huuk_hash != stored_hash;
            match (pugu_changed, huuk_changed, huuk_row.is_some()) {
                (false, _, _) => {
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
        if crate::store::Store::scoped_workspace(&store.post_workspace, id) != workspace_id {
            return false;
        }
        let Some(post) = store.posts.iter_mut().find(|post| post.id == id) else {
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
            post.status = normalize_status(&text("status"));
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
            store.content[index].status = normalize_status(&text("status"));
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
    headers: HeaderMap,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let store = s.read().await;
    let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
    let rows = sync_state_for(&store, &ws_id);
    let audit: Vec<&PuguAudit> = store
        .pugu_audit
        .iter()
        .rev()
        .filter(|entry| entry.workspace_id == ws_id)
        .take(20)
        .collect();
    Ok(axum::Json(json!({ "rows": rows, "audit": audit })))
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
    headers: HeaderMap,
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
        .map_err(|error| ApiError::bad_request(&error))?;
    Ok(axum::Json(json!({ "ok": true })))
}

/// A write-back outcome waiting to ride on the next push (e.g. a failed
/// social publish). Stored separately from the row so a restart or a content
/// edit cannot silently drop the failure state; cleared after a push.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingWrite {
    pub status: String,
    pub error: Option<String>,
    pub updated_at: String,
}

/// One audited Pugu write (workspace, content, row, result). Bounded ring —
/// newest last, oldest dropped past the cap.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PuguAudit {
    pub at: String,
    pub workspace_id: String,
    pub huuk_id: String,
    pub op: String,
    pub result: String,
}

pub const PUGU_AUDIT_CAP: usize = 200;

pub fn audit_push(store: &mut crate::store::Store, entry: PuguAudit) {
    store.pugu_audit.push_back(entry);
    while store.pugu_audit.len() > PUGU_AUDIT_CAP {
        store.pugu_audit.pop_front();
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Post;
    use std::collections::HashMap;
    use std::sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    };

    #[derive(Clone, Default)]
    struct Fake {
        upserts: Arc<Mutex<HashMap<String, Value>>>,
        upsert_calls: Arc<AtomicU32>,
        rows: Arc<Mutex<Vec<Value>>>,
        fail_next: Arc<AtomicBool>,
    }

    async fn fake_pugu(fake: Fake) -> String {
        use axum::{
            response::IntoResponse,
            routing::{get, post},
            Json,
        };
        let app = axum::Router::new()
            .route(
                "/api/integrations/v1/content-calendar",
                get({
                    let fake = fake.clone();
                    move || {
                        let fake = fake.clone();
                        async move {
                            if fake.fail_next.load(Ordering::SeqCst) {
                                return (
                                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(json!({ "error": { "message": "pugu is down" } })),
                                )
                                    .into_response();
                            }
                            let rows = fake.rows.lock().unwrap().clone();
                            (axum::http::StatusCode::OK, Json(json!({ "rows": rows })))
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/api/integrations/v1/content-calendar/batch",
                post({
                    let fake = fake.clone();
                    move |Json(body): Json<Value>| {
                        let fake = fake.clone();
                        async move {
                            fake.upsert_calls.fetch_add(1, Ordering::SeqCst);
                            if fake.fail_next.load(Ordering::SeqCst) {
                                return (
                                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(
                                        json!({ "code": "unavailable", "message": "pugu is down" }),
                                    ),
                                )
                                    .into_response();
                            }
                            for row in body
                                .get("rows")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default()
                            {
                                if let Some(id) = row.get("huukId").and_then(Value::as_str) {
                                    fake.upserts.lock().unwrap().insert(id.to_string(), row);
                                }
                            }
                            (axum::http::StatusCode::OK, Json(json!({ "ok": true })))
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/api/integrations/v1/content-calendar/upsert",
                post({
                    let fake = fake.clone();
                    move |Json(body): Json<Value>| {
                        let fake = fake.clone();
                        async move {
                            fake.upsert_calls.fetch_add(1, Ordering::SeqCst);
                            if fake.fail_next.load(Ordering::SeqCst) {
                                return (
                                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(json!({ "error": { "message": "pugu is down" } })),
                                )
                                    .into_response();
                            }
                            for row in body
                                .get("rows")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default()
                            {
                                if let Some(id) = row.get("huukId").and_then(Value::as_str) {
                                    fake.upserts.lock().unwrap().insert(id.to_string(), row);
                                }
                            }
                            (axum::http::StatusCode::OK, Json(json!({ "ok": true })))
                                .into_response()
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fake pugu listener");
        let address = listener.local_addr().expect("fake pugu address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{address}")
    }

    /// Linked workspace without touching process env (tests in one binary
    /// share env, so env-based config would race across parallel tests).
    async fn linked_state(base: &str) -> (AppState, String) {
        let state: AppState =
            std::sync::Arc::new(tokio::sync::RwLock::new(crate::store::Store::seed()));
        let ws = crate::store::DEFAULT_WORKSPACE_ID.to_string();
        {
            let mut store = state.write().await;
            store.pugu = crate::pugu::PuguSettings::for_tests(
                base,
                Some("test-token"),
                std::time::Duration::from_secs(5),
            );
            if let Some(workspace) = store.workspaces.iter_mut().find(|w| w.id == ws) {
                workspace.pugu_workspace_id = "7".into();
            }
            store.set_platform_token(&ws, "pugu", "test-token");
        }
        (state, ws)
    }

    fn seed_post(store: &mut crate::store::Store, ws: &str, id: &str) {
        store.posts.push(Post {
            id: id.into(),
            month: 11,
            year: 2026,
            topic: "Launch".into(),
            pillar: "Calm".into(),
            format: "article".into(),
            goal: "reach".into(),
            date: Some("2026-11-20".into()),
            time: "09:00".into(),
            status: "Draft".into(),
            hook: "Hook".into(),
            caption: "Caption".into(),
            cta: "go".into(),
            hashtag_group: String::new(),
            hashtags: vec!["launch".into()],
            image_url: String::new(),
            note: String::new(),
            done: false,
            platforms: vec!["tiktok".into()],
            locked_by: None,
            locked_by_key: None,
        });
        store.post_workspace.insert(id.into(), ws.into());
    }

    #[tokio::test]
    async fn push_is_idempotent_per_huuk_id() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-x1");
        }
        push_row(&state, &ws, "post:p-x1").await.expect("push");
        push_row(&state, &ws, "post:p-x1").await.expect("re-push");
        let upserts = fake.upserts.lock().unwrap().clone();
        assert_eq!(upserts.len(), 1, "same huukId upserts, never duplicates");
        let row = &upserts["post:p-x1"];
        assert_eq!(row.get("title").and_then(Value::as_str), Some("Launch"));
        assert_eq!(
            row.get("huukWorkspaceId").and_then(Value::as_str),
            Some(ws.as_str())
        );
        assert_eq!(fake.upsert_calls.load(Ordering::SeqCst), 2);
        let store = state.read().await;
        let entry = store
            .pugu_rows
            .get(&row_key(&ws, "post:p-x1"))
            .expect("row state");
        assert_eq!(entry.status, RowSyncStatus::Synced);
    }

    #[tokio::test]
    async fn pull_applies_pugu_only_edits() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-x1");
        }
        push_row(&state, &ws, "post:p-x1").await.expect("push");
        fake.rows.lock().unwrap().push(serde_json::json!({
            "huukId": "post:p-x1",
            "title": "Launch",
            "pillar": "Calm",
            "format": "article",
            "goal": "reach",
            "date": "2026-11-20",
            "time": "10:00",
            "status": "Scheduled",
            "hook": "Hook",
            "caption": "Edited in Pugu",
            "cta": "go",
            "hashtags": ["launch"],
            "platforms": ["tiktok"],
        }));
        let applied = pull_workspace(&state, &ws).await.expect("pull");
        assert_eq!(applied, 1);
        let store = state.read().await;
        let post = store.posts.iter().find(|p| p.id == "p-x1").expect("post");
        assert_eq!(post.caption, "Edited in Pugu");
        assert_eq!(post.time, "10:00");
        assert_eq!(post.status, "scheduled");
        // Huuk-authoritative fields are untouched by the pull.
        assert_eq!(post.topic, "Launch");
    }

    #[tokio::test]
    async fn pull_without_a_baseline_does_not_false_conflict() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-base");
        }
        let built = {
            let store = state.read().await;
            build_row(&store, &ws, "post:p-base").expect("row")
        };
        fake.rows.lock().unwrap().push(built);
        pull_workspace(&state, &ws).await.expect("pull");
        let store = state.read().await;
        let entry = store
            .pugu_rows
            .get(&row_key(&ws, "post:p-base"))
            .expect("baseline row");
        assert_eq!(entry.status, RowSyncStatus::Synced);
        assert!(!entry.hash.is_empty());
    }

    #[tokio::test]
    async fn both_sides_edited_becomes_conflict_without_overwrite() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-x1");
        }
        push_row(&state, &ws, "post:p-x1").await.expect("push");
        {
            let mut store = state.write().await;
            let post = store
                .posts
                .iter_mut()
                .find(|p| p.id == "p-x1")
                .expect("post");
            post.caption = "Edited in Huuk".into();
        }
        fake.rows.lock().unwrap().push(serde_json::json!({
            "huukId": "post:p-x1",
            "title": "Launch",
            "pillar": "Calm",
            "format": "article",
            "goal": "reach",
            "date": "2026-11-20",
            "time": "09:00",
            "status": "Draft",
            "hook": "Hook",
            "caption": "Edited in Pugu instead",
            "cta": "go",
            "hashtags": ["launch"],
            "platforms": ["tiktok"],
        }));
        pull_workspace(&state, &ws).await.expect("pull");
        let store = state.read().await;
        let entry = store
            .pugu_rows
            .get(&row_key(&ws, "post:p-x1"))
            .expect("row state");
        assert_eq!(entry.status, RowSyncStatus::Conflict);
        let post = store.posts.iter().find(|p| p.id == "p-x1").expect("post");
        assert_eq!(
            post.caption, "Edited in Huuk",
            "Huuk value is never overwritten"
        );
    }

    #[tokio::test]
    async fn locked_posts_are_never_touched() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-x1");
            store
                .posts
                .iter_mut()
                .find(|p| p.id == "p-x1")
                .unwrap()
                .locked_by = Some("Owner".into());
        }
        {
            let mut store = state.write().await;
            mark_dirty(&mut store, &ws, "post:p-x1");
        }
        push_row(&state, &ws, "post:p-x1")
            .await
            .expect("push skips locked");
        assert_eq!(fake.upsert_calls.load(Ordering::SeqCst), 0);
        fake.rows.lock().unwrap().push(serde_json::json!({
            "huukId": "post:p-x1",
            "title": "Launch",
            "pillar": "Calm",
            "format": "article",
            "goal": "reach",
            "date": "2026-11-20",
            "time": "09:00",
            "status": "Draft",
            "hook": "Hook",
            "caption": "Edited in Pugu",
            "cta": "go",
            "hashtags": ["launch"],
            "platforms": ["tiktok"],
        }));
        pull_workspace(&state, &ws).await.expect("pull");
        let store = state.read().await;
        let post = store.posts.iter().find(|p| p.id == "p-x1").expect("post");
        assert_eq!(
            post.caption, "Caption",
            "locked posts are never overwritten"
        );
    }

    #[tokio::test]
    async fn deleted_content_archives_the_pugu_row() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        let huuk_id = "content:c-1".to_string();
        let row = {
            let mut store = state.write().await;
            store.content.push(crate::model::Content {
                id: "c-1".into(),
                title: "Clip".into(),
                slug: "clip".into(),
                kind: "article".into(),
                status: "published".into(),
                body: String::new(),
                excerpt: "Excerpt".into(),
                hero_image_url: String::new(),
                pugu_entry_ids: vec![],
                pugu_entry_titles: vec![],
                video_url: String::new(),
                tags: vec![],
                seo_title: String::new(),
                seo_description: String::new(),
                author: "op".into(),
                created_at: String::new(),
                updated_at: String::new(),
                published_at: None,
                published_url: None,
                scheduled_for: None,
                version: 1,
                revisions: vec![],
            });
            store.content_workspace.insert("c-1".into(), ws.clone());
            archived_row_for(&store, &ws, &huuk_id).expect("archived row")
        };
        archive_row(&state, &ws, &huuk_id, row).await;
        let upserts = fake.upserts.lock().unwrap();
        let archived = upserts.get(&huuk_id).expect("archived row");
        assert_eq!(
            archived.get("status").and_then(Value::as_str),
            Some("Archived")
        );
    }

    #[tokio::test]
    async fn failed_push_stays_pending_with_error_then_recovers() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-x1");
            mark_dirty(&mut store, &ws, "post:p-x1");
        }
        fake.fail_next.store(true, Ordering::SeqCst);
        let error = push_row(&state, &ws, "post:p-x1")
            .await
            .expect_err("5xx must fail the push");
        assert!(!error.is_empty());
        {
            let store = state.read().await;
            let entry = store
                .pugu_rows
                .get(&row_key(&ws, "post:p-x1"))
                .expect("row state");
            assert_eq!(entry.status, RowSyncStatus::Pending);
            assert!(entry.last_error.is_some());
        }
        // Retry after recovery succeeds.
        fake.fail_next.store(false, Ordering::SeqCst);
        push_row(&state, &ws, "post:p-x1")
            .await
            .expect("retry succeeds");
        let store = state.read().await;
        let entry = store
            .pugu_rows
            .get(&row_key(&ws, "post:p-x1"))
            .expect("row state");
        assert_eq!(entry.status, RowSyncStatus::Synced);
        assert!(entry.last_error.is_none());
    }

    #[tokio::test]
    async fn failed_social_publish_marks_row_failed_without_network() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        // A known-bad publish (no provider call is made here — the failure
        // was already observed by the publish path).
        {
            let mut store = state.write().await;
            note_social_outcome(
                &mut store,
                &ws,
                "c-1",
                None,
                Some("composio 400: missing auth config"),
            );
            assert!(
                fake.upserts.lock().unwrap().is_empty(),
                "write-back never blocks publishing"
            );
        }
        // The next push carries the failure state instead of silently dropping it.
        push_row(&state, &ws, "content:c-1")
            .await
            .expect("push failed row");
        // No such content exists, so the row is dropped without a push.
        let upserts = fake.upserts.lock().unwrap().clone();
        assert!(!upserts.contains_key("content:c-1"));
        drop(upserts);
        // With content present, the Failed status rides along.
        {
            let mut store = state.write().await;
            store.content.push(crate::model::Content {
                id: "c-1".into(),
                title: "Clip".into(),
                slug: "clip".into(),
                kind: "article".into(),
                status: "published".into(),
                body: String::new(),
                excerpt: "Excerpt".into(),
                hero_image_url: String::new(),
                pugu_entry_ids: vec![],
                pugu_entry_titles: vec![],
                video_url: String::new(),
                tags: vec![],
                seo_title: String::new(),
                seo_description: String::new(),
                author: "op".into(),
                created_at: String::new(),
                updated_at: String::new(),
                published_at: None,
                published_url: None,
                scheduled_for: None,
                version: 1,
                revisions: vec![],
            });
            store.content_workspace.insert("c-1".into(), ws.clone());
            note_social_outcome(
                &mut store,
                &ws,
                "c-1",
                None,
                Some("composio 400: missing auth config"),
            );
        }
        push_row(&state, &ws, "content:c-1")
            .await
            .expect("push failed row");
        let upserts = fake.upserts.lock().unwrap().clone();
        let row = upserts.get("content:c-1").expect("failed row pushed");
        assert_eq!(row.get("status").and_then(Value::as_str), Some("Failed"));
        assert!(row
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains("auth config"));
        let store = state.read().await;
        let entry = store
            .pugu_rows
            .get(&row_key(&ws, "content:c-1"))
            .expect("row state");
        assert_eq!(entry.status, RowSyncStatus::Synced);
        assert!(store
            .pugu_audit
            .iter()
            .any(|a| a.huuk_id == "content:c-1" && a.result == "ok"));
    }

    #[tokio::test]
    async fn successful_publish_records_permalink_and_clears_failure() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            store.content.push(crate::model::Content {
                id: "c-2".into(),
                title: "Clip 2".into(),
                slug: "clip-2".into(),
                kind: "article".into(),
                status: "published".into(),
                body: String::new(),
                excerpt: String::new(),
                hero_image_url: String::new(),
                pugu_entry_ids: vec![],
                pugu_entry_titles: vec![],
                video_url: String::new(),
                tags: vec![],
                seo_title: String::new(),
                seo_description: String::new(),
                author: "op".into(),
                created_at: String::new(),
                updated_at: String::new(),
                published_at: None,
                published_url: None,
                scheduled_for: None,
                version: 1,
                revisions: vec![],
            });
            store.content_workspace.insert("c-2".into(), ws.clone());
            // An earlier failure is outstanding...
            note_social_outcome(&mut store, &ws, "c-2", None, Some("boom"));
            assert!(store
                .pugu_pending
                .contains_key(&row_key(&ws, "content:c-2")));
            // ...then the publish succeeds.
            note_social_outcome(
                &mut store,
                &ws,
                "c-2",
                Some("https://tiktok.com/@s/v/9"),
                None,
            );
        }
        let store = state.read().await;
        let content = store
            .content
            .iter()
            .find(|c| c.id == "c-2")
            .expect("content");
        assert_eq!(
            content.published_url.as_deref(),
            Some("https://tiktok.com/@s/v/9")
        );
        assert!(!store
            .pugu_pending
            .contains_key(&row_key(&ws, "content:c-2")));
        drop(store);
        push_row(&state, &ws, "content:c-2").await.expect("push");
        let upserts = fake.upserts.lock().unwrap().clone();
        let row = upserts.get("content:c-2").expect("row");
        assert_eq!(
            row.get("publishedUrl").and_then(Value::as_str),
            Some("https://tiktok.com/@s/v/9")
        );
        assert_ne!(row.get("status").and_then(Value::as_str), Some("Failed"));
    }

    #[tokio::test]
    async fn metrics_flush_batches_one_upsert_per_sync_run() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-m1");
            seed_post(&mut store, &ws, "p-m2");
            for (id, views, likes) in [("p-m1", 1000u64, 50u64), ("p-m2", 2000u64, 120u64)] {
                store.metrics.push(crate::model::Metric {
                    post_id: id.into(),
                    platform: "tiktok".into(),
                    likes,
                    views,
                });
                store
                    .metric_workspace
                    .insert(crate::store::Store::metric_key(id, "tiktok"), ws.clone());
            }
        }
        let synced = flush_metrics(
            &state,
            &ws,
            &["post:p-m1".to_string(), "post:p-m2".to_string()],
        )
        .await;
        assert_eq!(synced, 2);
        assert_eq!(
            fake.upsert_calls.load(Ordering::SeqCst),
            1,
            "one batched upsert"
        );
        let upserts = fake.upserts.lock().unwrap().clone();
        let m1 = upserts.get("post:p-m1").expect("row");
        assert_eq!(m1.get("impressions").and_then(Value::as_u64), Some(1000));
        assert_eq!(m1.get("reach").and_then(Value::as_u64), Some(1000));
        assert_eq!(m1.get("engagement").and_then(Value::as_u64), Some(50));
        assert!(m1.get("lastSyncedAt").and_then(Value::as_str).is_some());
        // A repeat flush with nothing changed sends nothing.
        let synced = flush_metrics(
            &state,
            &ws,
            &["post:p-m1".to_string(), "post:p-m2".to_string()],
        )
        .await;
        assert_eq!(synced, 0, "unchanged rows are not re-pushed");
        assert_eq!(fake.upsert_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn metrics_flush_marks_pending_on_pugu_outage() {
        let fake = Fake::default();
        let base = fake_pugu(fake.clone()).await;
        let (state, ws) = linked_state(&base).await;
        {
            let mut store = state.write().await;
            seed_post(&mut store, &ws, "p-m9");
            store.metrics.push(crate::model::Metric {
                post_id: "p-m9".into(),
                platform: "tiktok".into(),
                likes: 10,
                views: 200,
            });
            store.metric_workspace.insert(
                crate::store::Store::metric_key("p-m9", "tiktok"),
                ws.clone(),
            );
        }
        fake.fail_next.store(true, Ordering::SeqCst);
        let synced = flush_metrics(&state, &ws, &["post:p-m9".to_string()]).await;
        assert_eq!(synced, 0);
        let store = state.read().await;
        let entry = store
            .pugu_rows
            .get(&row_key(&ws, "post:p-m9"))
            .expect("row state");
        assert_eq!(entry.status, RowSyncStatus::Pending);
        assert!(store
            .pugu_audit
            .iter()
            .any(|a| a.huuk_id == "post:p-m9" && a.result.starts_with("error")));
    }
}
