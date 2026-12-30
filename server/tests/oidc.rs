//! Teenueng OIDC login: parallel tabs, expiry, restart, and distinct failures.
//! Env is process-global, so this file keeps a single sequential test.
use axum::{
    body::Body,
    extract::Query,
    http::{Request, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tower::ServiceExt;

fn set_env(key: &str, value: &str) {
    std::env::set_var(key, value);
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    state: Option<String>,
    redirect_uri: Option<String>,
}

async fn mock_idp(token_fail: Arc<AtomicBool>) -> String {
    let app = Router::new()
        .route(
            "/oauth/v2/authorize",
            get(|Query(q): Query<AuthorizeQuery>| async move {
                let redirect = q.redirect_uri.unwrap_or_default();
                let state = q.state.unwrap_or_default();
                Redirect::temporary(&format!("{redirect}?code=ok-code&state={state}"))
            }),
        )
        .route(
            "/oauth/v2/token",
            post({
                let token_fail = token_fail.clone();
                move || {
                    let token_fail = token_fail.clone();
                    async move {
                        if token_fail.load(Ordering::SeqCst) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({ "error": "invalid_grant" })),
                            )
                                .into_response();
                        }
                        Json(json!({
                            "access_token": "access-1",
                            "id_token": "id-1",
                            "token_type": "Bearer"
                        }))
                        .into_response()
                    }
                }
            }),
        )
        .route(
            "/oidc/v1/userinfo",
            get(|| async {
                Json(json!({
                    "email": "owner@studio.local",
                    "email_verified": true,
                    "name": "Studio Owner"
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("idp listener");
    let address = listener.local_addr().expect("idp address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}")
}

fn cookie_from(response: &axum::response::Response, name: &str) -> String {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .to_string()
}

fn merge_cookie(existing: &str, response: &axum::response::Response, name: &str) -> String {
    let next = cookie_from(response, name);
    if next.is_empty() || next.ends_with('=') {
        existing.to_string()
    } else {
        next
    }
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn state_from_authorize(location: &str) -> String {
    url::Url::parse(location)
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find(|(key, _)| key == "state")
                .map(|(_, value)| value.to_string())
        })
        .unwrap_or_default()
}

async fn start(router: axum::Router, cookie: &str) -> axum::response::Response {
    let mut builder = Request::builder().uri("/api/auth/oidc/start");
    if !cookie.is_empty() {
        builder = builder.header("cookie", cookie);
    }
    router
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn callback(router: axum::Router, cookie: &str, query: &str) -> axum::response::Response {
    router
        .oneshot(
            Request::builder()
                .uri(format!("/api/auth/oidc/callback?{query}"))
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn oidc_parallel_tabs_expiry_restart_and_distinct_failures() {
    set_env("COOKIE_SECURE", "0");
    set_env("RATE_LIMIT_DISABLED", "1");
    let token_fail = Arc::new(AtomicBool::new(false));
    let issuer = mock_idp(token_fail.clone()).await;
    set_env("TEENUENG_OIDC_ISSUER", &issuer);
    set_env("TEENUENG_OIDC_CLIENT_ID", "huuk-test");
    set_env("TEENUENG_OIDC_CLIENT_SECRET", "huuk-secret");
    set_env(
        "TEENUENG_OIDC_REDIRECT_URI",
        "https://app.test/api/auth/oidc/callback",
    );
    set_env("FRONTEND_URL", "https://app.test");
    set_env("PUBLIC_URL", "https://app.test");

    let state = content_planner_server::new_state();
    {
        let mut store = state.write().await;
        store.oauth = content_planner_server::oauth::OauthSettings::from_env();
        store.allow_registration = true;
    }
    let router = content_planner_server::app(state.clone());

    // A leftover lockout cookie must not block a fresh start.
    let blocked = start(router.clone(), "cp_oidc_failed=1").await;
    assert_eq!(blocked.status(), StatusCode::TEMPORARY_REDIRECT);
    assert!(location(&blocked).contains("/oauth/v2/authorize"));

    // Tab A starts.
    let start_a = start(router.clone(), "").await;
    assert_eq!(start_a.status(), StatusCode::TEMPORARY_REDIRECT);
    let state_a = state_from_authorize(&location(&start_a));
    let cookie_a = cookie_from(&start_a, "cp_oidc_state");
    assert!(!state_a.is_empty());

    // Tab B / prefetch starts and must not invalidate tab A.
    let start_b = start(router.clone(), &cookie_a).await;
    let state_b = state_from_authorize(&location(&start_b));
    let cookie_ab = merge_cookie(&cookie_a, &start_b, "cp_oidc_state");
    assert_ne!(state_a, state_b);
    assert!(
        cookie_ab.contains(&state_a),
        "first state stays in the cookie"
    );
    assert!(cookie_ab.contains(&state_b), "second state is appended");

    let finish_a = callback(
        router.clone(),
        &cookie_ab,
        &format!("code=ok-code&state={state_a}"),
    )
    .await;
    assert!(
        finish_a.status() == StatusCode::TEMPORARY_REDIRECT
            || finish_a.status() == StatusCode::SEE_OTHER,
        "tab A callback status {}",
        finish_a.status()
    );
    assert!(
        location(&finish_a).starts_with("https://app.test/"),
        "tab A completes after tab B started: {}",
        location(&finish_a)
    );
    assert!(!location(&finish_a).contains("auth_error"));

    // CSRF: callback without the browser cookie is rejected.
    let start_csrf = start(router.clone(), "").await;
    let state_csrf = state_from_authorize(&location(&start_csrf));
    let mismatch = callback(
        router.clone(),
        "",
        &format!("code=ok-code&state={state_csrf}"),
    )
    .await;
    assert!(location(&mismatch).contains("auth_error=teueneng_state_mismatch"));
    assert!(location(&mismatch).contains("local=1"));
    assert!(location(&mismatch).contains("#/?local=1"));

    // Provider denial is its own reason.
    let start_deny = start(router.clone(), "").await;
    let state_deny = state_from_authorize(&location(&start_deny));
    let cookie_deny = cookie_from(&start_deny, "cp_oidc_state");
    let denied = callback(
        router.clone(),
        &cookie_deny,
        &format!("error=access_denied&state={state_deny}"),
    )
    .await;
    assert!(location(&denied).contains("auth_error=teueneng_provider_denied"));

    // Token exchange failure is its own reason.
    token_fail.store(true, Ordering::SeqCst);
    let start_token = start(router.clone(), "").await;
    let state_token = state_from_authorize(&location(&start_token));
    let cookie_token = cookie_from(&start_token, "cp_oidc_state");
    let token_err = callback(
        router.clone(),
        &cookie_token,
        &format!("code=ok-code&state={state_token}"),
    )
    .await;
    assert!(location(&token_err).contains("auth_error=teueneng_token_exchange"));
    token_fail.store(false, Ordering::SeqCst);

    // After any failure, /start still begins a new attempt (no 5-minute lockout).
    let retry = start(router.clone(), "cp_oidc_failed=1").await;
    assert_eq!(retry.status(), StatusCode::TEMPORARY_REDIRECT);
    assert!(location(&retry).contains("/oauth/v2/authorize"));

    // Expired state: plant an old pending login and reject it as expired.
    let start_exp = start(router.clone(), "").await;
    let state_exp = state_from_authorize(&location(&start_exp));
    let cookie_exp = cookie_from(&start_exp, "cp_oidc_state");
    {
        let mut store = state.write().await;
        if let Some(entry) = store.oauth_states.get_mut(&state_exp) {
            entry.created -= chrono::Duration::minutes(31);
        }
    }
    let expired = callback(
        router.clone(),
        &cookie_exp,
        &format!("code=ok-code&state={state_exp}"),
    )
    .await;
    assert!(
        location(&expired).contains("auth_error=teueneng_state_expired")
            || location(&expired).contains("auth_error=teueneng_state_unknown"),
        "expired attempt recovers with a specific error: {}",
        location(&expired)
    );

    // Restart: drop in-memory states; callback reports unknown, then /start works.
    let start_restart = start(router.clone(), "").await;
    let state_restart = state_from_authorize(&location(&start_restart));
    let cookie_restart = cookie_from(&start_restart, "cp_oidc_state");
    {
        let mut store = state.write().await;
        store.oauth_states.clear();
    }
    let unknown = callback(
        router.clone(),
        &cookie_restart,
        &format!("code=ok-code&state={state_restart}"),
    )
    .await;
    assert!(location(&unknown).contains("auth_error=teueneng_state_unknown"));
    let after_restart = start(router.clone(), "").await;
    assert_eq!(after_restart.status(), StatusCode::TEMPORARY_REDIRECT);

    // Missing code after a valid state.
    let start_code = start(router.clone(), "").await;
    let state_code = state_from_authorize(&location(&start_code));
    let cookie_code = cookie_from(&start_code, "cp_oidc_state");
    let missing_code = callback(router.clone(), &cookie_code, &format!("state={state_code}")).await;
    assert!(location(&missing_code).contains("auth_error=teueneng_missing_code"));
}
