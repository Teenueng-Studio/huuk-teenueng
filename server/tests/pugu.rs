use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc,
};
use tower::ServiceExt;

use content_planner_server::model::User;
use content_planner_server::store::{hash_password, Account};

fn set_env(key: &str, value: &str) {
    std::env::set_var(key, value);
}

#[derive(Clone)]
struct FakeState {
    brain_hits: Arc<AtomicU32>,
    brain_fail: Arc<AtomicBool>,
}

fn brain_fixture() -> Value {
    json!({
        "voice": [{ "id": "v1", "title": "Warm", "tone": "warm, direct", "do": ["show process"], "dont": ["hype"], "examples": ["hi"] }],
        "audiences": [{ "id": "a1", "title": "Creators", "description": "City creators", "painPoints": ["time"], "goals": ["reach"], "channels": ["tiktok"] }],
        "products": [{ "id": "p1", "title": "Planner", "summary": "Plan fast", "audience": "Creators", "price": "free", "differentiators": ["fast"] }],
        "messaging-pillars": [{ "id": "m1", "title": "Calm", "message": "Slow mornings", "proofPoints": ["story"], "audience": "Creators" }]
    })
}

async fn fake_pugu() -> (String, FakeState) {
    let shared = FakeState {
        brain_hits: Arc::new(AtomicU32::new(0)),
        brain_fail: Arc::new(AtomicBool::new(false)),
    };
    let state = shared.clone();
    let app = Router::new()
        .route(
            "/api/integrations/v1/token",
            post(|Json(body): Json<Value>| async move {
                if body.get("code").and_then(Value::as_str) != Some("one-time-code") {
                    return Json(json!({ "error": { "message": "bad code" } }));
                }
                Json(json!({
                    "credential": "cred-1",
                    "workspace_id": "7",
                    "workspace_name": "Acme",
                }))
            }),
        )
        .route(
            "/api/integrations/v1/brand-brain",
            get(move || {
                let state = state.clone();
                async move {
                    state.brain_hits.fetch_add(1, Ordering::SeqCst);
                    if state.brain_fail.load(Ordering::SeqCst) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "error": { "message": "pugu is down" } })),
                        )
                            .into_response();
                    }
                    (StatusCode::OK, Json(brain_fixture())).into_response()
                }
            }),
        )
        .route(
            "/api/integrations/v1/token/revoke",
            post(|| async { Json(json!({ "ok": true })) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fake pugu listener");
    let address = listener.local_addr().expect("fake pugu address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), shared)
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

fn cookie_token(response: &axum::response::Response<axum::body::Body>) -> String {
    response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .expect("state cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .split_once('=')
        .expect("cookie value")
        .1
        .to_string()
}

#[tokio::test]
async fn pugu_link_handoff_links_and_unlinks_per_workspace() {
    // Unconfigured first: no calls, clear error, no network.
    let state = content_planner_server::new_state();
    let router = content_planner_server::app(state.clone());
    let unconfigured = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/integrations/pugu/link")
                .body(Body::empty())
                .expect("link request"),
        )
        .await
        .expect("link response");
    assert_eq!(unconfigured.status(), StatusCode::BAD_REQUEST);

    // From here the fake Pugu answers; env is process-global so the rest of
    // this test runs sequentially in one task.
    let (base, fake) = fake_pugu().await;
    set_env("PUGU_API_URL", &base);
    set_env("PUGU_SERVICE_TOKEN", "test-token");
    set_env("PUBLIC_URL", "https://app.test");
    set_env("FRONTEND_URL", "https://app.test");

    let state = content_planner_server::new_state();
    // Enable the secret vault so the test covers the sealed path, exactly
    // like production with ADMIN_TOKEN set.
    state
        .write()
        .await
        .enable_token_vault("test-admin-token-long-enough");
    let router = content_planner_server::app(state.clone());

    let start = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/integrations/pugu/link")
                .body(Body::empty())
                .expect("link request"),
        )
        .await
        .expect("link response");
    assert_eq!(start.status(), StatusCode::OK);
    let token = cookie_token(&start);
    let start_body = body_json(start).await;
    let url = start_body
        .get("url")
        .and_then(Value::as_str)
        .expect("authorize url");
    assert!(url.starts_with(&base), "points at Pugu: {url}");
    assert!(url.contains("state="), "binds the flow: {url}");

    let status = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/integrations/pugu/status")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(status.status(), StatusCode::OK);
    assert_eq!(body_json(status).await.get("linked"), Some(&json!(false)));

    // Wrong browser, no cookie: the flow refuses to attach anything.
    let no_cookie = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/integrations/pugu/callback?code=one-time-code&state={token}"
                ))
                .body(Body::empty())
                .expect("callback request"),
        )
        .await
        .expect("callback response");
    assert_eq!(no_cookie.status(), StatusCode::SEE_OTHER);
    assert!(
        no_cookie
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .contains("pugu=error"),
        "callback without the binding cookie fails closed"
    );

    let complete = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/integrations/pugu/callback?code=one-time-code&state={token}"
                ))
                .header("cookie", format!("cp_pugu_link_state={token}"))
                .body(Body::empty())
                .expect("callback request"),
        )
        .await
        .expect("callback response");
    assert_eq!(complete.status(), StatusCode::SEE_OTHER);
    assert!(complete
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .contains("pugu=ok"),);

    {
        let store = state.read().await;
        let workspace = store.workspace("ws-default").expect("workspace");
        assert_eq!(workspace.pugu_workspace_id, "7");
        assert_eq!(workspace.pugu_workspace_name, "Acme");
        assert!(workspace.pugu_linked_at.is_some());
        assert!(
            store.has_platform_token("ws-default", "pugu"),
            "credential sealed for this workspace"
        );
        assert!(
            store
                .platform_tokens_enc
                .keys()
                .any(|key| key.contains("pugu")),
            "sealed copy persisted, never the raw token"
        );
    }
    let linked = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/integrations/pugu/status")
                    .body(Body::empty())
                    .expect("status request"),
            )
            .await
            .expect("status response"),
    )
    .await;
    assert_eq!(linked.get("linked"), Some(&json!(true)));
    assert_eq!(linked.get("puguWorkspaceName"), Some(&json!("Acme")));

    // Single-use state: replaying the callback is rejected.
    let replay = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/integrations/pugu/callback?code=one-time-code&state={token}"
                ))
                .header("cookie", format!("cp_pugu_link_state={token}"))
                .body(Body::empty())
                .expect("replay request"),
        )
        .await
        .expect("replay response");
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);

    // Brand Brain (#45): first fetch normalizes and caches; the second
    // read is served from cache without touching Pugu.
    let brain = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/integrations/pugu/brand-brain")
                    .body(Body::empty())
                    .expect("brain request"),
            )
            .await
            .expect("brain response"),
    )
    .await;
    assert_eq!(brain.get("stale"), Some(&json!(false)));
    assert_eq!(brain.get("revision"), Some(&json!(1)));
    assert_eq!(
        brain.get("voices").and_then(|v| v.as_array()).map(Vec::len),
        Some(1)
    );
    assert_eq!(
        brain
            .get("voices")
            .and_then(|v| v.as_array())
            .and_then(|v| v.first())
            .and_then(|v| v.get("tone"))
            .and_then(Value::as_str),
        Some("warm, direct")
    );
    assert_eq!(fake.brain_hits.load(Ordering::SeqCst), 1);
    let cached = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/integrations/pugu/brand-brain")
                    .body(Body::empty())
                    .expect("cached brain request"),
            )
            .await
            .expect("cached brain response"),
    )
    .await;
    assert_eq!(cached.get("revision"), Some(&json!(1)));
    assert_eq!(fake.brain_hits.load(Ordering::SeqCst), 1);

    // Explicit opt-in mapping only: voice and audience land on the Brand,
    // nothing else changes, unknown ids are rejected.
    let apply = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/integrations/pugu/brand-brain/apply")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "voiceId": "v1", "audienceId": "a1" }).to_string(),
                    ))
                    .expect("apply request"),
            )
            .await
            .expect("apply response"),
    )
    .await;
    assert_eq!(apply.get("ok"), Some(&json!(true)));
    {
        let store = state.read().await;
        let workspace = store.workspace("ws-default").expect("workspace");
        assert_eq!(workspace.brand.voice, "warm, direct");
        assert_eq!(workspace.brand.audience, "City creators");
    }
    let bad_apply = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/integrations/pugu/brand-brain/apply")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "voiceId": "nope" }).to_string()))
                .expect("bad apply request"),
        )
        .await
        .expect("bad apply response");
    assert_eq!(bad_apply.status(), StatusCode::BAD_REQUEST);

    // Pugu outage with a warm cache: stale copy, non-blocking.
    fake.brain_fail.store(true, Ordering::SeqCst);
    let stale = body_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/integrations/pugu/brand-brain?refresh=1")
                    .body(Body::empty())
                    .expect("stale brain request"),
            )
            .await
            .expect("stale brain response"),
    )
    .await;
    assert_eq!(stale.get("stale"), Some(&json!(true)));
    assert_eq!(stale.get("revision"), Some(&json!(1)));
    fake.brain_fail.store(false, Ordering::SeqCst);

    // Unlink clears the credential and the link; already-synced rows stay.
    let unlink = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/integrations/pugu/link")
                .body(Body::empty())
                .expect("unlink request"),
        )
        .await
        .expect("unlink response");
    assert_eq!(unlink.status(), StatusCode::OK);
    {
        let store = state.read().await;
        let workspace = store.workspace("ws-default").expect("workspace");
        assert!(workspace.pugu_workspace_id.is_empty());
        assert!(
            !store.has_platform_token("ws-default", "pugu"),
            "unlink stops all Pugu calls"
        );
    }
    let unlinked_brain = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/integrations/pugu/brand-brain")
                .body(Body::empty())
                .expect("unlinked brain request"),
        )
        .await
        .expect("unlinked brain response");
    assert_eq!(unlinked_brain.status(), StatusCode::BAD_REQUEST);

    // ---- membership and ownership gates (same flow, still sequential) ----
    {
        let mut store = state.write().await;
        store.setup.auth_required = true;
        store.workspaces[0].owner = "owner@studio.local".into();
        if !store.workspaces[0]
            .members
            .contains(&"member@studio.local".to_string())
        {
            store.workspaces[0]
                .members
                .push("member@studio.local".into());
        }
        if let Some(role) = store.setup.roles.iter_mut().find(|r| r.name == "Editor") {
            role.permissions.push("platforms.manage".into());
        }
        store.accounts.insert(
            "member@studio.local".into(),
            Account {
                name: "Member".into(),
                username: "member".into(),
                email: "member@studio.local".into(),
                password_hash: hash_password("longenough123"),
                email_verified: true,
                plan: "free".into(),
                last_active: None,
            },
        );
        store.setup.users.push(User {
            name: "Member".into(),
            role: "Editor".into(),
            username: Some("member".into()),
        });
    }
    let member = {
        let mut store = state.write().await;
        store.open_session("member@studio.local")
    };
    // A signed-in member with platforms.manage still cannot link someone
    // else's workspace.
    let denied = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/integrations/pugu/link")
                .header("authorization", format!("Bearer {member}"))
                .body(Body::empty())
                .expect("link request"),
        )
        .await
        .expect("link response");
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // A flow for a deleted workspace never attaches the credential anywhere.
    {
        let mut store = state.write().await;
        store.oauth_states.insert(
            "pg-gone".into(),
            content_planner_server::oauth::OAuthState::new("pugu", "ws-gone"),
        );
    }
    let gone = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/integrations/pugu/callback?code=one-time-code&state=pg-gone")
                .header("cookie", "cp_pugu_link_state=pg-gone")
                // Auth is on by now, like the owner's browser on prod.
                .header("authorization", format!("Bearer {member}"))
                .body(Body::empty())
                .expect("callback request"),
        )
        .await
        .expect("callback response");
    assert_eq!(gone.status(), StatusCode::SEE_OTHER);
    assert!(gone
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .contains("pugu=error"),);
    let store = state.read().await;
    assert!(
        !store
            .platform_tokens_enc
            .keys()
            .any(|k| k.contains("ws-gone")),
        "nothing is sealed for a deleted workspace"
    );
}
