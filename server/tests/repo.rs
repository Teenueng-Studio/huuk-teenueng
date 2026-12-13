//! Round-trip tests for the normalized PostgreSQL projection.
//!
//! The test needs a PostgreSQL database. In CI `DATABASE_URL` points at the
//! service container; locally the test is skipped when the variable is absent.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use content_planner_server::{app, db, new_state, repo};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

/// The tests share one database, so serialize them instead of racing on the
/// truncate at the start of each test.
static DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let pool = db::init_pool(&url).await.expect("connect to DATABASE_URL");
    db::run_migrations(&pool)
        .await
        .expect("run migrations for repo test");
    sqlx::query(
        r#"
        TRUNCATE app_settings, users, workspaces, workspace_members, sessions,
                 posts, post_platforms, ideas, hashtag_groups, metrics,
                 finance_entries, content_items, content_revisions, campaigns,
                 campaign_content, platform_connections, platform_tokens,
                 review_links, media_assets, outbox_events, store_meta,
                 app_state_snapshots
        CASCADE
        "#,
    )
    .execute(&pool)
    .await
    .expect("truncate normalized tables");
    Some(pool)
}

fn sort_key(value: &Value) -> String {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| value.get("email").and_then(Value::as_str))
        .or_else(|| value.get("postId").and_then(Value::as_str))
        .unwrap_or_default();
    let platform = value
        .get("platform")
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("{id}:{platform}")
}

fn order(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|rows| rows.iter().map(sort_key).collect())
        .unwrap_or_default()
}

fn normalize(bytes: &[u8]) -> Value {
    let mut snapshot: Value = serde_json::from_slice(bytes).expect("snapshot JSON");
    for key in [
        "posts",
        "ideas",
        "hashtags",
        "metrics",
        "txns",
        "workspaces",
        "content",
        "campaigns",
        "reviews",
        "accounts",
    ] {
        if let Some(rows) = snapshot.get_mut(key).and_then(Value::as_array_mut) {
            rows.sort_by_key(sort_key);
        }
    }
    if let Some(rows) = snapshot.get_mut("sessions").and_then(Value::as_array_mut) {
        rows.sort_by_key(|row| {
            row.as_array()
                .and_then(|pair| pair.first())
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        });
    }
    snapshot
}

#[tokio::test]
async fn snapshot_round_trips_through_normalized_tables() {
    let _guard = DB_LOCK.lock().await;
    let Some(pool) = pool().await else {
        eprintln!("skipping repo test: DATABASE_URL is not set");
        return;
    };

    let mut store = content_planner_server::store::Store::seed();
    // Review links used to exist only in the JSON snapshot; the normalized
    // loader dropped them. Keep one in this round-trip so that cannot regress.
    store
        .reviews
        .push(content_planner_server::model::ReviewLink {
            id: "rl-test".into(),
            token_hash: content_planner_server::store::session_key("review-token"),
            workspace_id: content_planner_server::store::DEFAULT_WORKSPACE_ID.into(),
            content_id: "c-welcome".into(),
            created_by: "Round Trip".into(),
            created_at: "2026-12-03T00:00:00Z".into(),
            expires_at: "2027-12-03T00:00:00Z".into(),
            revoked: false,
            revoked_at: None,
            allow_download: true,
            comments: Vec::new(),
            decision: None,
            decision_note: String::new(),
            decided_at: None,
            decided_version: None,
        });
    let original = store.snapshot_bytes().expect("serialize seed snapshot");

    repo::sync_snapshot(&pool, &original)
        .await
        .expect("sync seed snapshot");
    let loaded = repo::load_store(&pool)
        .await
        .expect("load normalized store")
        .expect("normalized marker present");
    let round_trip = loaded.snapshot_bytes().expect("serialize loaded store");
    let original_value: Value = serde_json::from_slice(&original).expect("original snapshot JSON");
    let round_trip_value: Value =
        serde_json::from_slice(&round_trip).expect("round-trip snapshot JSON");

    for key in [
        "workspaces",
        "posts",
        "ideas",
        "hashtags",
        "metrics",
        "txns",
        "content",
        "campaigns",
        "reviews",
    ] {
        assert_eq!(
            order(&original_value, key),
            order(&round_trip_value, key),
            "order for {key} changed"
        );
    }
    assert_eq!(normalize(&original), normalize(&round_trip));
    assert_eq!(loaded.reviews.len(), 1, "review links must survive a load");

    // Promoted columns (not just the JSON payload) must be populated.
    let email = loaded
        .accounts
        .values()
        .next()
        .expect("seed account")
        .email
        .clone();
    let (pw_hash,): (String,) = sqlx::query_as("SELECT pw_hash FROM users WHERE email = $1")
        .bind(&email)
        .fetch_one(&pool)
        .await
        .expect("read projected pw_hash");
    assert!(!pw_hash.is_empty(), "projected password hash is empty");

    // Re-syncing the same snapshot must be idempotent.
    repo::sync_snapshot(&pool, &round_trip)
        .await
        .expect("sync loaded snapshot");
    let again = repo::load_store(&pool)
        .await
        .expect("load normalized store again")
        .expect("normalized marker present");
    assert_eq!(
        normalize(&round_trip),
        normalize(&again.snapshot_bytes().expect("serialize second load"))
    );
}

#[tokio::test]
async fn deleting_an_entity_prunes_its_normalized_row() {
    let _guard = DB_LOCK.lock().await;
    let Some(pool) = pool().await else {
        eprintln!("skipping repo test: DATABASE_URL is not set");
        return;
    };

    let mut store = content_planner_server::store::Store::seed();
    assert!(!store.posts.is_empty(), "seed must contain posts");
    let original = store.snapshot_bytes().expect("serialize seed snapshot");
    repo::sync_snapshot(&pool, &original)
        .await
        .expect("sync seed snapshot");

    let removed = store.posts.pop().expect("a post to remove");
    store.post_workspace.remove(&removed.id);
    let reduced = store.snapshot_bytes().expect("serialize reduced store");
    repo::sync_snapshot(&pool, &reduced)
        .await
        .expect("sync reduced snapshot");

    let loaded = repo::load_store(&pool)
        .await
        .expect("load normalized store")
        .expect("normalized marker present");
    assert_eq!(loaded.posts.len(), store.posts.len());
    assert!(!loaded.posts.iter().any(|post| post.id == removed.id));
}

async fn json_call(app: axum::Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let res = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn planner_content_schedule_round_trip_survives_a_normalized_restart() {
    let _guard = DB_LOCK.lock().await;
    let Some(pool) = pool().await else {
        eprintln!("skipping repo test: DATABASE_URL is not set");
        return;
    };

    let state = new_state();
    let app = app(state.clone());

    let (status, idea) = json_call(
        app.clone(),
        "POST",
        "/api/ideas",
        json!({
            "topic": "Persisted idea", "format": "Short-video",
            "idea": "survives a restart", "link": "", "done": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let idea_id = idea["id"].as_str().expect("idea id").to_string();

    let (status, promoted) = json_call(
        app.clone(),
        "POST",
        &format!("/api/ideas/{idea_id}/promote?month=3&year=2026"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let post_id = promoted["id"].as_str().expect("post id").to_string();
    assert_eq!(promoted["month"], 3);
    assert_eq!(promoted["year"], 2026);

    let (status, rescheduled) = json_call(
        app.clone(),
        "PATCH",
        &format!("/api/posts/{post_id}"),
        json!({ "date": "2026-04-02", "time": "14:30" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rescheduled["date"], "2026-04-02");
    assert_eq!(rescheduled["time"], "14:30");
    assert_eq!(rescheduled["month"], 4);
    assert_eq!(rescheduled["year"], 2026);

    let (status, content) = json_call(
        app.clone(),
        "POST",
        "/api/content",
        json!({ "title": "Persisted article", "body": "Scheduling must survive." }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let content_id = content["id"].as_str().expect("content id").to_string();
    let version = content["version"].as_i64().expect("content version");

    let schedule_at = (chrono::Utc::now() + chrono::Duration::days(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let (status, scheduled) = json_call(
        app.clone(),
        "POST",
        &format!("/api/content/{content_id}/schedule"),
        json!({ "version": version, "scheduledFor": schedule_at }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(scheduled["status"], "scheduled");
    assert_eq!(scheduled["scheduledFor"], schedule_at);

    let bytes = state
        .read()
        .await
        .snapshot_bytes()
        .expect("serialize live store");
    repo::sync_snapshot(&pool, &bytes)
        .await
        .expect("sync planner round trip");
    let loaded = repo::load_store(&pool)
        .await
        .expect("load normalized store")
        .expect("normalized marker present");

    let idea = loaded
        .ideas
        .iter()
        .find(|row| row.id == idea_id)
        .expect("idea survives the restart");
    assert!(idea.done, "promotion marks the idea done");

    let post = loaded
        .posts
        .iter()
        .find(|row| row.id == post_id)
        .expect("promoted post survives the restart");
    assert_eq!(post.date.as_deref(), Some("2026-04-02"));
    assert_eq!(post.time, "14:30");
    assert_eq!(post.month, 4);
    assert_eq!(post.year, 2026);

    let content = loaded
        .content
        .iter()
        .find(|row| row.id == content_id)
        .expect("content survives the restart");
    assert_eq!(content.status, "scheduled");
    assert_eq!(content.scheduled_for.as_deref(), Some(schedule_at.as_str()));

    let default_ws = content_planner_server::store::DEFAULT_WORKSPACE_ID;
    let (idea_ws, idea_done): (String, bool) =
        sqlx::query_as("SELECT workspace_id, done FROM ideas WHERE id = $1")
            .bind(&idea_id)
            .fetch_one(&pool)
            .await
            .expect("read projected idea");
    assert_eq!(idea_ws, default_ws);
    assert!(idea_done);

    let (post_ws, post_date, post_month, post_year): (String, Option<String>, i32, i32) =
        sqlx::query_as("SELECT workspace_id, date, month, year FROM posts WHERE id = $1")
            .bind(&post_id)
            .fetch_one(&pool)
            .await
            .expect("read projected post");
    assert_eq!(post_ws, default_ws);
    assert_eq!(post_date.as_deref(), Some("2026-04-02"));
    assert_eq!((post_month, post_year), (4, 2026));

    let (content_ws, content_status, content_schedule): (String, String, Option<String>) =
        sqlx::query_as(
            "SELECT workspace_id, status, scheduled_for FROM content_items WHERE id = $1",
        )
        .bind(&content_id)
        .fetch_one(&pool)
        .await
        .expect("read projected content");
    assert_eq!(content_ws, default_ws);
    assert_eq!(content_status, "scheduled");
    assert_eq!(content_schedule.as_deref(), Some(schedule_at.as_str()));
}
