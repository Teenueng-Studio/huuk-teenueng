use axum::{
    extract::Path,
    http::{Request, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

fn set_env(key: &str, value: &str) {
    std::env::set_var(key, value);
}

async fn fake_composio() -> String {
    let app = Router::new()
        .route(
            "/toolkits",
            get(|| async {
                Json(json!({
                    "items": [{
                        "name": "LinkedIn",
                        "slug": "linkedin",
                        "auth_schemes": ["OAUTH2"],
                        "composio_managed_auth_schemes": ["OAUTH2"],
                        "meta": { "description": "Test LinkedIn", "tools_count": 31 }
                    }],
                    "total_items": 1
                }))
            }),
        )
        .route(
            "/auth_configs",
            get(|| async {
                Json(json!({
                    "items": [{ "toolkit": { "slug": "linkedin" } }],
                    "total_items": 1
                }))
            }),
        )
        .route(
            "/tool_router/session",
            post(|| async {
                Json(json!({
                    "session_id": "sess-1",
                    "mcp": { "type": "http", "url": "https://mcp.composio.dev/sess-1" }
                }))
            }),
        )
        .route(
            "/tool_router/session/{id}/link",
            post(|Json(body): Json<Value>| async move {
                let toolkit = body
                    .get("toolkit")
                    .and_then(Value::as_str)
                    .unwrap_or("facebook");
                Json(json!({
                    "redirect_url": format!("https://connect.composio.dev/link/{toolkit}"),
                    "connected_account_id": format!("ca-{toolkit}")
                }))
            }),
        )
        .route(
            "/connected_accounts/{id}",
            get(|Path(id): Path<String>| async move {
                let toolkit = id.trim_start_matches("ca-");
                Json(json!({
                    "id": id,
                    "toolkit": { "slug": toolkit },
                    "status": "ACTIVE"
                }))
            })
            .delete(|| async { Json(json!({ "ok": true })) }),
        )
        .route(
            "/connected_accounts/{id}/revoke",
            post(|| async { Json(json!({ "ok": true })) }),
        )
        .route(
            "/tool_router/session/{id}",
            delete(|| async { Json(json!({ "ok": true })) }),
        )
        .route(
            "/tools/execute/{tool}",
            post(
                |Path(tool): Path<String>, Json(body): Json<Value>| async move {
                    let arguments = body.get("arguments").cloned().unwrap_or(Value::Null);
                    let data = match tool.as_str() {
                        "FACEBOOK_LIST_MANAGED_PAGES" => json!({
                            "data": [{
                                "id": "page-1",
                                "name": "Test Page",
                                "link": "https://facebook.com/test",
                                "tasks": ["CREATE_CONTENT"]
                            }]
                        }),
                        "INSTAGRAM_GET_USER_INFO" => json!({
                            "id": "ig-1",
                            "username": "testig",
                            "name": "Test IG"
                        }),
                        "FACEBOOK_CREATE_POST" => {
                            if arguments.get("page_id").and_then(Value::as_str) != Some("page-1") {
                                return Json(json!({
                                    "successful": false,
                                    "error": "missing page_id"
                                }));
                            }
                            json!({ "id": "page-1_99" })
                        }
                        "FACEBOOK_CREATE_PHOTO_POST" => {
                            if arguments.get("url").and_then(Value::as_str)
                                != Some("https://example.com/hero.jpg")
                            {
                                return Json(json!({
                                    "successful": false,
                                    "error": "missing image url"
                                }));
                            }
                            json!({ "id": "page-1_100" })
                        }
                        "INSTAGRAM_CREATE_MEDIA_CONTAINER" => {
                            if arguments.get("ig_user_id").and_then(Value::as_str) != Some("ig-1") {
                                return Json(json!({
                                    "successful": false,
                                    "error": "missing ig_user_id"
                                }));
                            }
                            json!({ "id": "container-1" })
                        }
                        "INSTAGRAM_POST_IG_USER_MEDIA_PUBLISH" => json!({ "id": "media-1" }),
                        "INSTAGRAM_GET_IG_MEDIA" => {
                            json!({ "permalink": "https://www.instagram.com/p/media-1/" })
                        }
                        "THREADS_CREATE_AND_SHARE_POST" => json!({ "id": "thread-1" }),
                        "TWITTER_USER_LOOKUP_ME" => json!({
                            "id": "x-1",
                            "username": "testx",
                            "name": "Test X"
                        }),
                        "TWITTER_CREATION_OF_A_POST" => {
                            if arguments
                                .get("text")
                                .and_then(Value::as_str)
                                .is_none_or(|text| text.trim().is_empty())
                            {
                                return Json(json!({
                                    "successful": false,
                                    "error": "missing text"
                                }));
                            }
                            json!({ "id": "post-1" })
                        }
                        "TIKTOK_QUERY_CREATOR_INFO" => json!({
                            "creator_nickname": "Test Studio",
                            "creator_avatar_url": "https://example.com/avatar.png",
                            "privacy_level_options": ["PUBLIC_TO_EVERYONE", "SELF_ONLY"]
                        }),
                        "TIKTOK_UPLOAD_VIDEO" => json!({ "publish_id": "pub-1" }),
                        "TIKTOK_PUBLISH_VIDEO" => {
                            if arguments
                                .get("video_url")
                                .and_then(Value::as_str)
                                .is_none_or(|url| !url.starts_with("https://"))
                            {
                                return Json(json!({
                                    "successful": false,
                                    "error": "missing video_url"
                                }));
                            }
                            json!({ "publish_id": "pub-1" })
                        }
                        "TIKTOK_FETCH_PUBLISH_STATUS" => {
                            if arguments.get("publish_id").and_then(Value::as_str) != Some("pub-1")
                            {
                                return Json(json!({
                                    "successful": false,
                                    "error": "missing publish_id"
                                }));
                            }
                            json!({
                                "status": "PUBLISH_COMPLETE",
                                "share_url": "https://www.tiktok.com/@teststudio/video/123"
                            })
                        }
                        _ => json!({}),
                    };
                    Json(json!({ "successful": true, "data": data }))
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fake composio listener");
    let address = listener.local_addr().expect("fake composio address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}")
}

fn cookie_token(response: &axum::http::Response<axum::body::Body>) -> String {
    let cookie = response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .expect("state cookie");
    cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .split_once('=')
        .expect("cookie value")
        .1
        .to_string()
}

#[tokio::test]
async fn composio_connects_meta_facebook_then_instagram_and_publishes_reference_only() {
    let base = fake_composio().await;
    set_env("COMPOSIO_API_KEY", "ak_test_project_key");
    // Production hardening (#21): MCP requires its own scoped key and never
    // receives the project key.
    set_env("COMPOSIO_MCP_API_KEY", "ak_test_scoped_mcp_key");
    set_env("COMPOSIO_BASE_URL", &format!("{base}/"));
    set_env("PUBLIC_URL", "https://app.test");
    set_env("FRONTEND_URL", "https://app.test");

    let state = content_planner_server::new_state();
    let router = content_planner_server::app(state.clone());

    let start = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/oauth/meta/start")
                .body(axum::body::Body::empty())
                .expect("start request"),
        )
        .await
        .expect("start response");
    assert_eq!(start.status(), StatusCode::OK);
    let facebook_cookie = cookie_token(&start);

    let first = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/oauth/meta/complete/{facebook_cookie}"))
                .header(
                    "cookie",
                    format!("cp_platform_oauth_state={facebook_cookie}"),
                )
                .body(axum::body::Body::empty())
                .expect("facebook callback"),
        )
        .await
        .expect("facebook callback response");
    assert_eq!(first.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        first
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("https://connect.composio.dev/link/instagram")
    );
    let instagram_cookie = cookie_token(&first);

    let second = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/oauth/meta/complete/{instagram_cookie}"))
                .header(
                    "cookie",
                    format!("cp_platform_oauth_state={instagram_cookie}"),
                )
                .body(axum::body::Body::empty())
                .expect("instagram callback"),
        )
        .await
        .expect("instagram callback response");
    assert_eq!(second.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        second
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.test/#/profile?oauth=meta&status=ok")
    );

    {
        let store = state.read().await;
        let workspace = store.workspace("ws-default").expect("workspace");
        let connection = workspace
            .connections
            .iter()
            .find(|connection| connection.id == "meta")
            .expect("meta connection");
        assert_eq!(connection.provider, "composio");
        assert_eq!(connection.status, "connected");
        assert_eq!(connection.composio_accounts.len(), 2);
        assert_eq!(connection.external_id, "page-1");
        assert!(connection.composio_account("facebook").is_some());
        assert!(connection.composio_account("instagram").is_some());
        assert!(
            !store.has_platform_token("ws-default", "meta"),
            "Composio connections must not create local provider tokens"
        );
    }

    {
        let mut store = state.write().await;
        let content = store.content.first_mut().expect("seeded content");
        content.hero_image_url = "https://example.com/hero.jpg".into();
    }
    // Threads is a separate toolkit; connect it through the same flow before
    // testing the Threads publisher.
    let threads_start = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/oauth/threads/start")
                .body(axum::body::Body::empty())
                .expect("threads start request"),
        )
        .await
        .expect("threads start response");
    let threads_cookie = cookie_token(&threads_start);
    let threads_complete = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/oauth/threads/complete/{threads_cookie}"))
                .header(
                    "cookie",
                    format!("cp_platform_oauth_state={threads_cookie}"),
                )
                .body(axum::body::Body::empty())
                .expect("threads callback"),
        )
        .await
        .expect("threads callback response");
    assert_eq!(threads_complete.status(), StatusCode::SEE_OTHER);
    // X (#17): generic Connect Link for the twitter toolkit, same pattern as
    // TikTok. The account reference stays per-workspace; publishing is covered
    // below.
    let x_connect = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/composio/twitter/connect")
                .body(axum::body::Body::empty())
                .expect("x connect request"),
        )
        .await
        .expect("x connect response");
    assert_eq!(x_connect.status(), StatusCode::OK);
    let x_cookie = cookie_token(&x_connect);

    let x_complete = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/composio/complete/{x_cookie}"))
                .header("cookie", format!("cp_platform_oauth_state={x_cookie}"))
                .body(axum::body::Body::empty())
                .expect("x complete request"),
        )
        .await
        .expect("x complete response");
    assert_eq!(x_complete.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        x_complete
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.test/#/profile?oauth=x&status=ok")
    );
    {
        let store = state.read().await;
        let x = store
            .workspace("ws-default")
            .expect("workspace")
            .connections
            .iter()
            .find(|connection| connection.id == "x")
            .expect("x connection");
        assert_eq!(x.provider, "composio");
        assert_eq!(x.handle, "https://x.com/testx");
        assert_eq!(x.external_id, "x-1");
        assert!(x.active_composio_account("twitter").is_some());
        assert!(
            !store.has_platform_token("ws-default", "x"),
            "X must not create local provider tokens"
        );
    }

    let content_id = {
        let store = state.read().await;
        store.content.first().expect("seeded content").id.clone()
    };

    for (platform, expected_url) in [
        ("facebook", "https://www.facebook.com/page-1/posts/100"),
        ("instagram", "https://www.instagram.com/p/media-1/"),
        ("threads", "https://www.threads.com/post/thread-1"),
        ("x", "https://x.com/i/status/post-1"),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/content/{content_id}/social-publish"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        json!({ "platform": platform, "message": "Composio test post" })
                            .to_string(),
                    ))
                    .expect("publish request"),
            )
            .await
            .expect("publish response");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{platform} publish should succeed"
        );
        let body: Value = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .expect("publish body");
        assert_eq!(
            body.get("url").and_then(Value::as_str),
            Some(expected_url),
            "{platform} permalink"
        );
    }

    let mcp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/mcp/session")
                .body(axum::body::Body::empty())
                .expect("mcp session request"),
        )
        .await
        .expect("mcp session response");
    assert_eq!(mcp.status(), StatusCode::OK);
    let mcp_body: Value = axum::body::to_bytes(mcp.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .expect("mcp session body");
    assert_eq!(
        mcp_body.get("url").and_then(Value::as_str),
        Some("https://mcp.composio.dev/sess-1")
    );
    assert_eq!(
        mcp_body
            .get("headers")
            .and_then(|headers| headers.get("x-api-key"))
            .and_then(Value::as_str),
        Some("ak_test_scoped_mcp_key")
    );
    let toolkits = mcp_body
        .get("toolkits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(toolkits.iter().any(|toolkit| toolkit == "facebook"));
    assert!(toolkits.iter().any(|toolkit| toolkit == "threads"));

    let listed = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/mcp/session")
                .body(axum::body::Body::empty())
                .expect("list mcp sessions"),
        )
        .await
        .expect("list mcp sessions response");
    assert_eq!(listed.status(), StatusCode::OK);
    let listed_body: Value = axum::body::to_bytes(listed.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .expect("list body");
    assert_eq!(listed_body.as_array().map(Vec::len), Some(1));

    let deleted = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/mcp/session/sess-1")
                .body(axum::body::Body::empty())
                .expect("delete mcp session"),
        )
        .await
        .expect("delete mcp session response");
    assert_eq!(deleted.status(), StatusCode::OK);

    let catalog = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/composio/toolkits")
                .body(axum::body::Body::empty())
                .expect("catalog request"),
        )
        .await
        .expect("catalog response");
    assert_eq!(catalog.status(), StatusCode::OK);
    let catalog_body: Value = axum::body::to_bytes(catalog.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .expect("catalog body");
    let row = catalog_body
        .get("toolkits")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("slug") == Some(&json!("linkedin")))
        })
        .cloned()
        .expect("linkedin catalog row");
    assert_eq!(row.get("managed"), Some(&json!(true)));
    assert_eq!(row.get("hasAuthConfig"), Some(&json!(true)));

    let connect = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/composio/linkedin/connect")
                .body(axum::body::Body::empty())
                .expect("generic connect request"),
        )
        .await
        .expect("generic connect response");
    assert_eq!(connect.status(), StatusCode::OK);
    let cookie = cookie_token(&connect);

    let complete = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/composio/complete/{cookie}"))
                .header("cookie", format!("cp_platform_oauth_state={cookie}"))
                .body(axum::body::Body::empty())
                .expect("generic complete request"),
        )
        .await
        .expect("generic complete response");
    assert_eq!(complete.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        complete
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.test/#/profile?oauth=linkedin&status=ok")
    );
    let store = state.read().await;
    let linkedin = store
        .workspace("ws-default")
        .expect("workspace")
        .connections
        .iter()
        .find(|connection| connection.id == "linkedin")
        .expect("linkedin connection");
    assert_eq!(linkedin.status, "connected");
    assert!(linkedin.active_composio_account("linkedin").is_some());
    drop(store);

    // TikTok (#15): one-time Auth Config + per-workspace Connect over the same
    // generic flow Threads (#16) and X (#17) will copy. Kept in this test (not
    // a second #[tokio::test]) because the fake Composio base URL travels in
    // process env, which parallel tests would race on.
    let tiktok_connect = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/composio/tiktok/connect")
                .body(axum::body::Body::empty())
                .expect("tiktok connect request"),
        )
        .await
        .expect("tiktok connect response");
    assert_eq!(tiktok_connect.status(), StatusCode::OK);
    let tiktok_cookie = cookie_token(&tiktok_connect);

    let tiktok_complete = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/composio/complete/{tiktok_cookie}"))
                .header("cookie", format!("cp_platform_oauth_state={tiktok_cookie}"))
                .body(axum::body::Body::empty())
                .expect("tiktok complete request"),
        )
        .await
        .expect("tiktok complete response");
    assert_eq!(tiktok_complete.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        tiktok_complete
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.test/#/profile?oauth=tiktok&status=ok")
    );
    {
        let store = state.read().await;
        let tiktok = store
            .workspace("ws-default")
            .expect("workspace")
            .connections
            .iter()
            .find(|connection| connection.id == "tiktok")
            .expect("tiktok connection");
        // Per-workspace: the account reference lives on this workspace, and no
        // local provider token is created for the customer.
        assert_eq!(tiktok.provider, "composio");
        assert!(tiktok.active_composio_account("tiktok").is_some());
        assert!(
            !store.has_platform_token("ws-default", "tiktok"),
            "TikTok must not create local provider tokens"
        );
    }
    // TikTok publishing (#22): PULL_FROM_URL + creator-info privacy pick +
    // polled status, all through the workspace's Composio account.
    {
        let mut store = state.write().await;
        let content = store.content.first_mut().expect("seeded content");
        content.video_url = "https://example.com/clip.mp4".into();
    }
    let tiktok_publish = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/content/{content_id}/social-publish"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({ "platform": "tiktok", "message": "Composio test clip", "privacyLevel": "SELF_ONLY" }).to_string(),
                ))
                .expect("tiktok publish request"),
        )
        .await
        .expect("tiktok publish response");
    assert_eq!(tiktok_publish.status(), StatusCode::OK);
    let tiktok_body: Value = axum::body::to_bytes(tiktok_publish.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .expect("tiktok publish body");
    assert_eq!(
        tiktok_body.get("url").and_then(Value::as_str),
        Some("https://www.tiktok.com/@teststudio/video/123"),
        "tiktok share-url permalink"
    );
    // A retry of the same content+platform returns the stored permalink
    // instead of posting a second TikTok video.
    let tiktok_retry = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/content/{content_id}/social-publish"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({ "platform": "tiktok", "message": "Composio test clip", "privacyLevel": "SELF_ONLY" }).to_string(),
                ))
                .expect("tiktok retry request"),
        )
        .await
        .expect("tiktok retry response");
    assert_eq!(tiktok_retry.status(), StatusCode::OK);
    let retry_body: Value = axum::body::to_bytes(tiktok_retry.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .expect("tiktok retry body");
    assert_eq!(
        retry_body.get("url").and_then(Value::as_str),
        Some("https://www.tiktok.com/@teststudio/video/123")
    );
    let empty_id = {
        let mut store = state.write().await;
        let mut draft = store.content.first().expect("seeded content").clone();
        draft.id = "c-tiktok-empty".into();
        draft.video_url.clear();
        store
            .content_workspace
            .insert(draft.id.clone(), "ws-default".into());
        store.content.push(draft);
        "c-tiktok-empty".to_string()
    };
    let tiktok_no_video = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/content/{empty_id}/social-publish"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({ "platform": "tiktok", "message": "Composio test clip", "privacyLevel": "SELF_ONLY" }).to_string(),
                ))
                .expect("tiktok publish without video request"),
        )
        .await
        .expect("tiktok publish without video response");
    assert_eq!(tiktok_no_video.status(), StatusCode::BAD_REQUEST);
    let tiktok_disconnect = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/platforms/tiktok/disconnect")
                .body(axum::body::Body::empty())
                .expect("tiktok disconnect request"),
        )
        .await
        .expect("tiktok disconnect response");
    assert_eq!(tiktok_disconnect.status(), StatusCode::OK);
    {
        let store = state.read().await;
        let tiktok = store
            .workspace("ws-default")
            .expect("workspace")
            .connections
            .iter()
            .find(|connection| connection.id == "tiktok")
            .expect("tiktok connection");
        assert_eq!(tiktok.status, "disconnected");
        assert!(tiktok.composio_accounts.is_empty());
    }

    // Threads (#16): the generic Connect Link path, mirroring TikTok above.
    // The platform flow earlier already proved Threads publishing works.
    let threads_connect = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/composio/threads/connect")
                .body(axum::body::Body::empty())
                .expect("threads connect request"),
        )
        .await
        .expect("threads connect response");
    assert_eq!(threads_connect.status(), StatusCode::OK);
    let threads_cookie = cookie_token(&threads_connect);

    let threads_complete = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/composio/complete/{threads_cookie}"))
                .header(
                    "cookie",
                    format!("cp_platform_oauth_state={threads_cookie}"),
                )
                .body(axum::body::Body::empty())
                .expect("threads complete request"),
        )
        .await
        .expect("threads complete response");
    assert_eq!(threads_complete.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        threads_complete
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.test/#/profile?oauth=threads&status=ok")
    );
    {
        let store = state.read().await;
        let threads = store
            .workspace("ws-default")
            .expect("workspace")
            .connections
            .iter()
            .find(|connection| connection.id == "threads")
            .expect("threads connection");
        assert_eq!(threads.provider, "composio");
        assert!(threads.active_composio_account("threads").is_some());
        assert!(
            !store.has_platform_token("ws-default", "threads"),
            "Threads must not create local provider tokens"
        );
    }

    // X (#17): disconnect clears the Composio account reference.
    let x_disconnect = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/platforms/x/disconnect")
                .body(axum::body::Body::empty())
                .expect("x disconnect request"),
        )
        .await
        .expect("x disconnect response");
    assert_eq!(x_disconnect.status(), StatusCode::OK);
    {
        let store = state.read().await;
        let x = store
            .workspace("ws-default")
            .expect("workspace")
            .connections
            .iter()
            .find(|connection| connection.id == "x")
            .expect("x connection");
        assert_eq!(x.status, "disconnected");
        assert!(x.composio_accounts.is_empty());
    }

    let disconnect = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/platforms/meta/disconnect")
                .body(axum::body::Body::empty())
                .expect("disconnect request"),
        )
        .await
        .expect("disconnect response");
    assert_eq!(disconnect.status(), StatusCode::OK);
    let store = state.read().await;
    let connection = store
        .workspace("ws-default")
        .expect("workspace")
        .connections
        .iter()
        .find(|connection| connection.id == "meta")
        .expect("meta connection");
    assert_eq!(connection.status, "disconnected");
    assert!(connection.composio_accounts.is_empty());
}
