use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn link_workspace_sync(state: &content_planner_server::AppState, token: &str) {
    let mut store = state.write().await;
    let ws = content_planner_server::store::DEFAULT_WORKSPACE_ID;
    if let Some(workspace) = store.workspaces.iter_mut().find(|w| w.id == ws) {
        workspace.pugu_workspace_id = "7".into();
    }
    store.set_platform_token(ws, "pugu", token);
}

async fn fake_pugu() -> (
    String,
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Value>>>,
) {
    let upserts: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Value>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let stored = upserts.clone();
    let app = Router::new()
        .route(
            "/api/integrations/v1/content-calendar",
            get(|| async { Json(json!({ "rows": [] })) }),
        )
        .route(
            "/api/integrations/v1/content-calendar/upsert",
            post(move |Json(body): Json<Value>| {
                let stored = stored.clone();
                async move {
                    for row in body
                        .get("rows")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                    {
                        if let Some(id) = row.get("huukId").and_then(Value::as_str) {
                            stored.lock().unwrap().insert(id.to_string(), row);
                        }
                    }
                    Json(json!({ "ok": true }))
                }
            }),
        )
        .route(
            "/api/integrations/v1/content-calendar/batch",
            post({
                let upserts = upserts.clone();
                move |Json(body): Json<Value>| {
                    let upserts = upserts.clone();
                    async move {
                        for row in body
                            .get("rows")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                        {
                            if let Some(id) = row.get("huukId").and_then(Value::as_str) {
                                upserts.lock().unwrap().insert(id.to_string(), row);
                            }
                        }
                        Json(json!({ "ok": true }))
                    }
                }
            }),
        )
        .route(
            "/debug/upserts",
            get({
                let upserts = upserts.clone();
                move || {
                    let upserts = upserts.clone();
                    async move { Json(json!({ "rows": upserts.lock().unwrap().clone() })) }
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
    (format!("http://{address}"), upserts)
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

#[tokio::test]
async fn sync_state_and_retry_flow_round_trips() {
    // Env is process-global: this file has exactly one test so nothing races.
    let (base, upserts) = fake_pugu().await;
    std::env::set_var("PUGU_API_URL", &base);
    std::env::set_var("PUGU_SERVICE_TOKEN", "test-token");
    std::env::set_var("PUBLIC_URL", "https://app.test");
    std::env::set_var("FRONTEND_URL", "https://app.test");

    let state = content_planner_server::new_state();
    {
        let mut store = state.write().await;
        store.pugu = content_planner_server::pugu::PuguSettings::from_env();
    }
    link_workspace_sync(&state, "test-token").await;
    {
        let mut store = state.write().await;
        store.posts.push(content_planner_server::model::Post {
            id: "p-sync-1".into(),
            month: 11,
            year: 2026,
            topic: "Sync me".into(),
            pillar: "Calm".into(),
            format: "article".into(),
            goal: "reach".into(),
            date: Some("2026-11-20".into()),
            time: "09:00".into(),
            status: "Draft".into(),
            hook: String::new(),
            caption: String::new(),
            cta: String::new(),
            hashtag_group: String::new(),
            hashtags: vec![],
            image_url: String::new(),
            note: String::new(),
            done: false,
            platforms: vec![],
            locked_by: None,
            locked_by_key: None,
        });
        store
            .post_workspace
            .insert("p-sync-1".into(), "ws-default".into());
        content_planner_server::pugu_sync::mark_dirty(&mut store, "ws-default", "post:p-sync-1");
    }
    let router = content_planner_server::app(state.clone());

    let retry = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/integrations/pugu/sync/retry")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "huukId": "post:p-sync-1" }).to_string()))
                .expect("retry request"),
        )
        .await
        .expect("retry response");
    assert_eq!(retry.status(), StatusCode::OK);

    let listed = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/integrations/pugu/sync-state")
                    .body(Body::empty())
                    .expect("state request"),
            )
            .await
            .expect("state response"),
    )
    .await;
    let rows = listed
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("huukId").and_then(Value::as_str),
        Some("post:p-sync-1")
    );
    assert_eq!(
        rows[0].get("status").and_then(Value::as_str),
        Some("synced")
    );

    // Metrics import fans out to one batched Pugu upsert, not one per row.
    {
        let mut store = state.write().await;
        store.setup.platforms.clear();
        let post = store
            .posts
            .iter_mut()
            .find(|p| p.id == "p-sync-1")
            .expect("post");
        post.platforms = vec!["tiktok".into()];
        store.metrics.push(content_planner_server::model::Metric {
            post_id: "p-sync-1".into(),
            platform: "tiktok".into(),
            likes: 42,
            views: 900,
        });
        store.metric_workspace.insert(
            content_planner_server::store::Store::metric_key("p-sync-1", "tiktok"),
            "ws-default".into(),
        );
    }
    let imported = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/metrics/import")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "platform": "tiktok", "month": 11, "year": 2026 }).to_string(),
                    ))
                    .expect("import request"),
            )
            .await
            .expect("import response"),
    )
    .await;
    assert!(
        imported
            .get("puguSynced")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 1
    );
    let listed = body_json(
        router
            .oneshot(
                Request::builder()
                    .uri("/api/integrations/pugu/sync-state")
                    .body(Body::empty())
                    .expect("state request"),
            )
            .await
            .expect("state response"),
    )
    .await;
    let rows = listed
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(rows
        .iter()
        .any(|row| row.get("huukId").and_then(Value::as_str) == Some("post:p-sync-1")));
    // The import regenerates metrics deterministically; the upserted Pugu row
    // must carry exactly what the import reported (one batched write).
    let reported_likes = imported
        .get("metrics")
        .and_then(Value::as_array)
        .and_then(|metrics| metrics.first())
        .and_then(|metric| metric.get("likes"))
        .and_then(Value::as_u64);
    let stored = upserts.lock().unwrap().clone();
    let pushed = stored.get("post:p-sync-1").expect("upserted row");
    assert_eq!(
        pushed.get("engagement").and_then(Value::as_u64),
        reported_likes,
        "metrics ride on the Pugu row"
    );
    assert!(pushed.get("lastSyncedAt").and_then(Value::as_str).is_some());
    assert!(listed
        .get("audit")
        .and_then(Value::as_array)
        .map(|audit| !audit.is_empty())
        .unwrap_or(false));
    assert!(listed
        .get("audit")
        .and_then(Value::as_array)
        .map(|audit| !audit.is_empty())
        .unwrap_or(false));
}
