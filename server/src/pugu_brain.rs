//! Brand Brain sync: Pugu Voice/Audiences/Products/Pillars → Huuk (#45).
//!
//! Pugu seeds four Brand Brain content types per workspace (`voice`,
//! `audiences`, `products`, `messaging-pillars`). Huuk keeps its own flat
//! `Brand` and the Studio only reads brand name/logo, so brand knowledge stops
//! at the Pugu boundary. This module normalizes the Pugu read model, caches it
//! per linked workspace, and exposes it plus an explicit opt-in one-way
//! mapping — Huuk never silently overwrites local Brand fields.
//!
//! Cache policy: refresh on demand (`?refresh=1`) and whenever the caller
//! wants fresh data; a stale copy is served with `stale: true` when Pugu is
//! unreachable instead of failing the request. A Pugu outage degrades to
//! cached data, never an error page (unless nothing was ever cached).
use axum::{
    extract::{Query, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ts_rs::TS;

use crate::error::ApiError;
use crate::AppState;

/// Freshness window: a cached copy younger than this is served as-is unless
/// `?refresh=1` forces a fetch.
pub const BRAIN_TTL_SECS: i64 = 300;

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../app/src/api/types/",
    rename_all = "camelCase"
)]
pub struct BrainVoice {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub tone: String,
    #[serde(default)]
    pub do_: Vec<String>,
    #[serde(default)]
    pub dont: Vec<String>,
    #[serde(default)]
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../app/src/api/types/",
    rename_all = "camelCase"
)]
pub struct BrainAudience {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub pain_points: Vec<String>,
    #[serde(default)]
    pub goals: Vec<String>,
    #[serde(default)]
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../app/src/api/types/",
    rename_all = "camelCase"
)]
pub struct BrainProduct {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub audience: String,
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub differentiators: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../app/src/api/types/",
    rename_all = "camelCase"
)]
pub struct BrainPillar {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub proof_points: Vec<String>,
    #[serde(default)]
    pub audience: String,
}

/// Normalized Brand Brain for one Pugu workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../app/src/api/types/",
    rename_all = "camelCase"
)]
pub struct BrandBrain {
    #[serde(default)]
    pub voices: Vec<BrainVoice>,
    #[serde(default)]
    pub audiences: Vec<BrainAudience>,
    #[serde(default)]
    pub products: Vec<BrainProduct>,
    #[serde(default)]
    pub pillars: Vec<BrainPillar>,
}

/// Cached copy with revision bookkeeping.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedBrain {
    pub brain: BrandBrain,
    pub updated_at: String,
    pub revision: u64,
}

fn strings(value: &Value, keys: &[&str]) -> Vec<String> {
    for key in keys {
        if let Some(items) = value.get(*key).and_then(Value::as_array) {
            return items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
        }
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return vec![text.to_string()];
            }
        }
    }
    vec![]
}

fn text(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(found) = value.get(*key).and_then(Value::as_str) {
            if !found.trim().is_empty() {
                return found.trim().to_string();
            }
        }
    }
    String::new()
}

fn id_of(item: &Value) -> String {
    text(item, &["id", "entryId", "slug"])
}

fn array_of(payload: &Value, keys: &[&str]) -> Vec<Value> {
    for key in keys {
        if let Some(items) = payload.get(*key).and_then(Value::as_array) {
            return items.clone();
        }
    }
    if let Some(items) = payload.as_array() {
        return items.clone();
    }
    vec![]
}

/// Normalizes a Pugu Brand Brain payload. Accepts both the keyed shape
/// (`{ voice: [...], audiences: [...], ... }`, singular or plural keys) and a
/// bare array (treated as voices for forward compatibility).
pub fn normalize_brand_brain(payload: &Value) -> BrandBrain {
    let mut brain = BrandBrain::default();
    for item in array_of(payload, &["voice", "voices"]) {
        brain.voices.push(BrainVoice {
            id: id_of(&item),
            title: text(&item, &["title", "name"]),
            tone: text(&item, &["tone", "voice"]),
            do_: strings(&item, &["do", "dos"]),
            dont: strings(&item, &["dont", "donts"]),
            examples: strings(&item, &["examples", "example"]),
        });
    }
    for item in array_of(payload, &["audiences", "audience"]) {
        brain.audiences.push(BrainAudience {
            id: id_of(&item),
            title: text(&item, &["title", "name"]),
            description: text(&item, &["description", "summary"]),
            pain_points: strings(&item, &["painPoints", "pain_points", "pains"]),
            goals: strings(&item, &["goals", "goal"]),
            channels: strings(&item, &["channels", "channel"]),
        });
    }
    for item in array_of(payload, &["products", "product"]) {
        brain.products.push(BrainProduct {
            id: id_of(&item),
            title: text(&item, &["title", "name"]),
            summary: text(&item, &["summary", "description"]),
            audience: text(&item, &["audience"]),
            price: text(&item, &["price"]),
            differentiators: strings(&item, &["differentiators", "differentiator"]),
        });
    }
    for item in array_of(
        payload,
        &[
            "pillars",
            "messaging-pillars",
            "messaging_pillars",
            "pillar",
        ],
    ) {
        brain.pillars.push(BrainPillar {
            id: id_of(&item),
            title: text(&item, &["title", "name"]),
            message: text(&item, &["message", "pillar"]),
            proof_points: strings(&item, &["proofPoints", "proof_points", "proof"]),
            audience: text(&item, &["audience"]),
        });
    }
    brain
}

#[derive(Debug, Deserialize)]
pub struct BrainQuery {
    pub refresh: Option<String>,
}

/// `GET /api/integrations/pugu/brand-brain` — normalized Brand Brain for the
/// active workspace's linked Pugu workspace. Serves the cache when fresh;
/// `?refresh=1` forces a fetch. A Pugu outage with a warm cache returns the
/// stale copy (`stale: true`); without any cache it fails with an actionable
/// 502.
pub async fn get_brand_brain(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BrainQuery>,
) -> Result<axum::Json<Value>, ApiError> {
    let (settings, ws_id, pugu_ws, credential) = {
        let mut store = s.write().await;
        // Any signed-in workspace member may read brand context; only owners
        // link/apply. Isolation still comes from the active workspace header.
        if store.setup.auth_required && !crate::handlers::has_read_access(&store, &headers) {
            return Err(ApiError::unauthorized("sign in to read the Brand Brain"));
        }
        let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
        let pugu_ws = {
            let workspace = store
                .workspace(&ws_id)
                .ok_or_else(|| ApiError::not_found("workspace not found"))?;
            if workspace.pugu_workspace_id.is_empty() {
                return Err(ApiError::bad_request(
                    "link a Pugu workspace first (Settings → Integrations)",
                ));
            }
            workspace.pugu_workspace_id.clone()
        };
        let credential = store.platform_token(&ws_id, "pugu").ok_or_else(|| {
            ApiError::bad_request("Pugu link is missing its credential — unlink and link again")
        })?;
        (store.pugu.clone(), ws_id, pugu_ws, credential)
    };
    let force = query
        .refresh
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !force {
        if let Some(cached) = fresh_cache(&s, &ws_id).await {
            return Ok(axum::Json(cached_view(&cached, false)));
        }
    }
    match settings.brand_brain_as(&pugu_ws, &credential).await {
        Ok(payload) => {
            let brain = normalize_brand_brain(&payload);
            let view = {
                let mut store = s.write().await;
                let revision = store
                    .pugu_brain
                    .get(&ws_id)
                    .map(|cached| cached.revision + 1)
                    .unwrap_or(1);
                let cached = CachedBrain {
                    brain,
                    updated_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    revision,
                };
                let view = cached_view(&cached, false);
                store.pugu_brain.insert(ws_id, cached);
                view
            };
            Ok(axum::Json(view))
        }
        Err(error) => {
            if let Some(cached) = {
                let store = s.read().await;
                store.pugu_brain.get(&ws_id).cloned()
            } {
                tracing::warn!(%error, "pugu brand-brain fetch failed; serving stale cache");
                return Ok(axum::Json(cached_view(&cached, true)));
            }
            Err(ApiError::bad_gateway(&format!(
                "Pugu is unreachable and no Brand Brain is cached: {error}"
            )))
        }
    }
}

async fn fresh_cache(s: &AppState, ws_id: &str) -> Option<CachedBrain> {
    let store = s.read().await;
    let cached = store.pugu_brain.get(ws_id)?.clone();
    let updated = chrono::DateTime::parse_from_rfc3339(&cached.updated_at).ok()?;
    let age = chrono::Utc::now().signed_duration_since(updated);
    if age.num_seconds() <= BRAIN_TTL_SECS {
        Some(cached)
    } else {
        None
    }
}

fn cached_view(cached: &CachedBrain, stale: bool) -> Value {
    serde_json::json!({
        "voices": cached.brain.voices,
        "audiences": cached.brain.audiences,
        "products": cached.brain.products,
        "pillars": cached.brain.pillars,
        "updatedAt": cached.updated_at,
        "revision": cached.revision,
        "stale": stale,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyBrain {
    pub voice_id: Option<String>,
    pub audience_id: Option<String>,
}

/// `POST /api/integrations/pugu/brand-brain/apply` — explicit opt-in one-way
/// mapping from cached entries into Huuk's flat Brand. Never runs implicitly:
/// the caller names the entries, and only `voice → Brand.voice` and
/// `audience → Brand.audience` are mapped.
pub async fn apply_brand_brain(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<ApplyBrain>,
) -> Result<axum::Json<Value>, ApiError> {
    let (voice, audience) = {
        let mut store = s.write().await;
        crate::handlers::require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = crate::handlers::active_workspace_id(&store, &headers)?;
        crate::handlers::ensure_workspace_owner(&store, &headers, &ws_id)?;
        let cached = store.pugu_brain.get(&ws_id).cloned().ok_or_else(|| {
            ApiError::bad_request("refresh the Brand Brain first — nothing is cached")
        })?;
        let voice = body.voice_id.as_deref().map(|id| {
            cached
                .brain
                .voices
                .iter()
                .find(|v| v.id == id)
                .map(|v| {
                    if v.tone.is_empty() {
                        v.title.clone()
                    } else {
                        v.tone.clone()
                    }
                })
                .ok_or_else(|| ApiError::bad_request("unknown voice id"))
        });
        let audience = body.audience_id.as_deref().map(|id| {
            cached
                .brain
                .audiences
                .iter()
                .find(|a| a.id == id)
                .map(|a| {
                    if a.description.is_empty() {
                        a.title.clone()
                    } else {
                        a.description.clone()
                    }
                })
                .ok_or_else(|| ApiError::bad_request("unknown audience id"))
        });
        let voice = voice.transpose()?;
        let audience = audience.transpose()?;
        if voice.is_none() && audience.is_none() {
            return Err(ApiError::bad_request(
                "name a voice_id and/or audience_id to apply",
            ));
        }
        let workspace = store
            .workspace_mut(&ws_id)
            .ok_or_else(|| ApiError::not_found("workspace not found"))?;
        if let Some(voice) = voice.clone() {
            workspace.brand.voice = voice;
        }
        if let Some(audience) = audience.clone() {
            workspace.brand.audience = audience;
        }
        (voice, audience)
    };
    Ok(axum::Json(serde_json::json!({
        "ok": true,
        "voice": voice,
        "audience": audience,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::json!({
            "voice": [{ "id": "v1", "title": "Warm", "tone": "warm, direct", "do": ["show process"], "dont": ["hype"], "examples": ["hi"] }],
            "audiences": [{ "id": "a1", "title": "Creators", "description": "City creators", "painPoints": ["time"], "goals": ["reach"], "channels": ["tiktok"] }],
            "products": [{ "id": "p1", "title": "Planner", "summary": "Plan fast", "audience": "Creators", "price": "free", "differentiators": ["fast"] }],
            "messaging-pillars": [{ "id": "m1", "title": "Calm", "message": "Slow mornings", "proofPoints": ["story"], "audience": "Creators" }]
        })
    }

    #[test]
    fn normalization_reads_all_four_sections() {
        let brain = normalize_brand_brain(&fixture());
        assert_eq!(brain.voices.len(), 1);
        assert_eq!(brain.voices[0].tone, "warm, direct");
        assert_eq!(brain.voices[0].do_, vec!["show process"]);
        assert_eq!(brain.audiences[0].pain_points, vec!["time"]);
        assert_eq!(brain.products[0].price, "free");
        assert_eq!(brain.pillars.len(), 1);
        assert_eq!(brain.pillars[0].proof_points, vec!["story"]);
    }

    #[test]
    fn normalization_tolerates_missing_sections() {
        let brain = normalize_brand_brain(&serde_json::json!({}));
        assert!(brain.voices.is_empty());
        assert!(brain.audiences.is_empty());
        assert!(brain.products.is_empty());
        assert!(brain.pillars.is_empty());
        let brain = normalize_brand_brain(&serde_json::json!({ "audiences": [{ "id": "a9" }] }));
        assert_eq!(brain.audiences.len(), 1);
        assert_eq!(brain.audiences[0].title, "");
    }
}
