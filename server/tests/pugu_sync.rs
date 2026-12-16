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

async fn fake_pugu() -> String {
    let app = Router::new()
        .route(
            "/api/integrations/huuk/calendar",
            get(|| async { Json(json!({ "rows": [] })) }),
        )
        .route(
            "/api/integrations/huuk/calendar/upsert",
            post(|Json(body): Json<Value>| async move {
                let rows = body.get("rows").cloned().unwrap_or(Value::Null);
                Json(json!({ "ok": true, "rows": rows }))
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

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

#[tokio::test]
async fn sync_state_and_retry_flow_round_trips() {
    // Env is process-global: this file has exactly one test so nothing races.
    let base = fake_pugu().await;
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
}
