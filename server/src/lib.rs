//! Huuk by teenueng REST backend.
//!
//! Mirrors the frontend's mock API surface (`wireframe/src/mock/api.ts`) with an
//! in-memory store plus optional JSON snapshots. Swap `store::Store` for a
//! database repository later; the handlers and the HTTP contract stay the same.
pub mod ads;
pub mod billing;
pub mod composio;
pub mod db;
pub mod error;
pub mod handlers;
pub mod live;
pub mod mcp;
pub mod model;
pub mod oauth;
pub mod pugu;
pub mod pugu_brain;
pub mod pugu_link;
pub mod pugu_sync;
pub mod realtime;
pub mod repo;
pub mod review;
pub mod secrets;
pub mod social;
pub mod storage;
pub mod store;
pub mod workspaces;

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::{header::CONTENT_TYPE, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Json, Router,
};

use error::{ApiError, ApiErrorResponse};
use tokio::sync::RwLock;
use tower_http::{
    cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer},
    trace::TraceLayer,
};

pub type AppState = Arc<RwLock<store::Store>>;

/// Largest accepted request body. Content bodies allow 200k characters, which
/// is ~600 KB for Thai text in JSON, so the old 256 KiB cap rejected valid,
/// documented bodies before the character validator ran.
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Request deadline — keeps a stuck handler from pinning a connection forever.
pub const REQUEST_TIMEOUT_SECS: u64 = 30;

/// Content Security Policy for JSON API responses (nothing may load).
const API_CSP: &str = "default-src 'none'; frame-ancestors 'none'";

/// Content Security Policy for the served SPA (its own bundle, images over
/// https, API calls to itself).
const APP_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob: https:; font-src 'self' data:; connect-src 'self'; \
frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// Rate-limit window shared by every bucket. Limits are per client IP and route
/// class; buckets reset on a fixed window so memory stays bounded.
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX_BUCKETS: usize = 50_000;
const AUTH_RATE_LIMIT: u32 = 20;
const OAUTH_RATE_LIMIT: u32 = 30;
const UPLOAD_RATE_LIMIT: u32 = 10;
const GENERAL_RATE_LIMIT: u32 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RateClass {
    Auth,
    OAuth,
    Upload,
    General,
}

impl RateClass {
    fn limit(self) -> u32 {
        match self {
            Self::Auth => AUTH_RATE_LIMIT,
            Self::OAuth => OAUTH_RATE_LIMIT,
            Self::Upload => UPLOAD_RATE_LIMIT,
            Self::General => GENERAL_RATE_LIMIT,
        }
    }
}

struct RateBucket {
    started: Instant,
    count: u32,
}

struct RateLimitStore {
    buckets: HashMap<(String, RateClass), RateBucket>,
    last_sweep: Instant,
}

/// Small fixed-window limiter shared by a router (clones share the same map).
#[derive(Clone)]
struct RateLimiter {
    inner: Arc<Mutex<RateLimitStore>>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(RateLimitStore {
                buckets: HashMap::new(),
                last_sweep: Instant::now(),
            })),
        }
    }

    /// Returns `Err(retry_after_secs)` when the client exceeded its budget.
    fn check(&self, ip: &str, class: RateClass) -> Result<(), u64> {
        let now = Instant::now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Sweep expired buckets periodically instead of on every request.
        if now.duration_since(inner.last_sweep) >= RATE_LIMIT_WINDOW {
            inner
                .buckets
                .retain(|_, bucket| now.duration_since(bucket.started) < RATE_LIMIT_WINDOW);
            inner.last_sweep = now;
        }

        let key = (ip.to_string(), class);
        if let Some(bucket) = inner.buckets.get_mut(&key) {
            let elapsed = now.duration_since(bucket.started);
            if elapsed >= RATE_LIMIT_WINDOW {
                *bucket = RateBucket {
                    started: now,
                    count: 1,
                };
            } else if bucket.count >= class.limit() {
                let retry = RATE_LIMIT_WINDOW.saturating_sub(elapsed);
                return Err(retry.as_secs().max(1));
            } else {
                bucket.count += 1;
            }
            return Ok(());
        }

        // Bound the map even if a caller can spoof many distinct addresses.
        if inner.buckets.len() >= RATE_LIMIT_MAX_BUCKETS {
            return Err(RATE_LIMIT_WINDOW.as_secs());
        }
        inner.buckets.insert(
            key,
            RateBucket {
                started: now,
                count: 1,
            },
        );
        Ok(())
    }
}

pub fn new_state() -> AppState {
    Arc::new(RwLock::new(store::Store::seed()))
}

/// Directory of built frontend assets (`STATIC_DIR`), when the binary should
/// also serve the SPA (the no-Docker deployment).
pub fn static_dir() -> Option<PathBuf> {
    std::env::var("STATIC_DIR")
        .ok()
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| !path.as_os_str().is_empty())
}

pub fn app(state: AppState) -> Router {
    app_with_static(state, static_dir())
}

/// Builds the router. API routes always win; everything else either serves the
/// SPA from `static_dir` or returns the JSON 404 envelope.
pub fn app_with_static(state: AppState, static_dir: Option<PathBuf>) -> Router {
    let fallback_dir = static_dir.clone();
    let rate_limiter = RateLimiter::new();
    let mut router = Router::new()
        .route("/healthz", get(handlers::healthz))
        .route("/api/health", get(handlers::health))
        .route("/api/ready", get(handlers::ready))
        .route("/api/events", get(realtime::events))
        .route(
            "/api/setup",
            get(handlers::get_setup).patch(handlers::patch_setup),
        )
        .route("/api/setup/options", post(handlers::add_option))
        .route("/api/setup/users", post(handlers::add_user))
        .route("/api/setup/users/{name}", delete(handlers::remove_user))
        .route("/api/setup/roles", post(handlers::add_role))
        .route("/api/setup/roles/{name}", delete(handlers::remove_role))
        .route("/api/auth/register", post(handlers::register))
        .route("/api/auth/login", post(handlers::login))
        .route(
            "/api/auth/oauth/google/status",
            get(handlers::google_login_status),
        )
        .route(
            "/api/auth/oauth/google/start",
            get(handlers::google_login_start),
        )
        .route(
            "/api/auth/oauth/google/callback",
            get(handlers::google_login_callback),
        )
        .route(
            "/api/auth/oauth/github/status",
            get(handlers::github_login_status),
        )
        .route(
            "/api/auth/oauth/github/start",
            get(handlers::github_login_start),
        )
        .route(
            "/api/auth/oauth/github/callback",
            get(handlers::github_login_callback),
        )
        .route(
            "/api/auth/oidc/status",
            get(handlers::teueneng_login_status),
        )
        .route("/api/auth/oidc/start", get(handlers::teueneng_login_start))
        .route(
            "/api/auth/oidc/callback",
            get(handlers::teueneng_login_callback),
        )
        .route("/api/auth/oidc/logout", get(handlers::teueneng_logout))
        .route("/api/auth/oidc/reset", get(handlers::teueneng_login_reset))
        .route("/api/auth/refresh", post(handlers::refresh))
        .route("/api/auth/me", get(handlers::me))
        .route("/api/auth/logout", post(handlers::logout))
        .route("/api/auth/logout-all", post(handlers::logout_all))
        .route("/api/auth/change-password", post(handlers::change_password))
        .route("/api/auth/plan", post(handlers::set_plan))
        .route(
            "/api/auth/profile",
            axum::routing::patch(handlers::update_profile),
        )
        .route(
            "/api/auth/accounts",
            get(handlers::list_accounts).post(handlers::create_account),
        )
        .route(
            "/api/auth/accounts/{email}",
            delete(handlers::delete_account),
        )
        .route(
            "/api/auth/accounts/{email}/reset-password",
            post(handlers::reset_account_password),
        )
        .route(
            "/api/content",
            get(handlers::list_content).post(handlers::create_content),
        )
        .route(
            "/api/content/{id}",
            get(handlers::get_content)
                .patch(handlers::update_content)
                .delete(handlers::delete_content),
        )
        .route("/api/content/{id}/publish", post(handlers::publish_content))
        .route(
            "/api/content/{id}/unpublish",
            post(handlers::unpublish_content),
        )
        .route(
            "/api/content/{id}/schedule",
            post(handlers::schedule_content),
        )
        .route(
            "/api/content/{id}/duplicate",
            post(handlers::duplicate_content),
        )
        .route(
            "/api/content/{id}/revisions",
            get(handlers::list_content_revisions),
        )
        .route(
            "/api/content/{id}/revisions/{revision}",
            get(handlers::get_content_revision),
        )
        .route(
            "/api/content/{id}/revisions/{revision}/restore",
            post(handlers::restore_content_revision),
        )
        .route(
            "/api/content/{id}/review-links",
            get(review::list_review_links).post(review::create_review_link),
        )
        .route(
            "/api/content/{id}/social-publish",
            post(handlers::publish_content_social),
        )
        .route(
            "/api/platforms/tiktok/creator-info",
            get(handlers::tiktok_creator_info),
        )
        .route("/api/review-links/{id}", delete(review::revoke_review_link))
        .route("/api/public/reviews", get(review::get_public_review))
        .route(
            "/api/public/reviews/comments",
            post(review::add_public_review_comment),
        )
        .route(
            "/api/public/reviews/decision",
            post(review::submit_public_review_decision),
        )
        .route("/api/public/content", get(handlers::list_public_content))
        .route(
            "/api/public/content/{slug}",
            get(handlers::get_public_content),
        )
        .route(
            "/api/posts",
            get(handlers::list_posts).post(handlers::add_post),
        )
        .route(
            "/api/posts/{id}",
            patch(handlers::update_post).delete(handlers::delete_post),
        )
        .route("/api/posts/{id}/lock", post(handlers::lock_post))
        .route("/api/posts/{id}/unlock", post(handlers::unlock_post))
        .route(
            "/api/ideas",
            get(handlers::list_ideas).post(handlers::add_idea),
        )
        .route("/api/ideas/{id}/toggle", post(handlers::toggle_idea))
        .route("/api/ideas/{id}/promote", post(handlers::promote_idea))
        .route(
            "/api/tags",
            get(handlers::list_tags).post(handlers::create_tag_group),
        )
        .route(
            "/api/tags/{id}",
            post(handlers::add_tag).delete(handlers::delete_tag_group),
        )
        .route("/api/metrics", get(handlers::list_metrics))
        .route("/api/metrics/import", post(handlers::import_metrics))
        .route("/api/live", get(handlers::get_live))
        .route("/api/ads", get(handlers::get_ads))
        .route("/api/ads/sync", post(handlers::sync_ads))
        .route("/api/ads/manage", post(handlers::set_ads_manage))
        .route(
            "/api/ads/campaigns/{id}/status",
            post(handlers::set_ad_campaign_status),
        )
        .route(
            "/api/ads/campaigns/{id}/budget",
            post(handlers::set_ad_campaign_budget),
        )
        .route(
            "/api/ads/campaigns/{id}/duplicate",
            post(handlers::duplicate_ad_campaign),
        )
        .route("/api/ads/boost", post(handlers::create_ad_boost))
        .route("/api/ads/campaigns", post(handlers::create_ad_campaign))
        .route(
            "/api/txns",
            get(handlers::list_txns).post(handlers::add_txn),
        )
        .route(
            "/api/brand",
            get(handlers::get_brand).patch(handlers::save_brand),
        )
        .route(
            "/api/links",
            get(handlers::get_link_page).put(handlers::save_link_page),
        )
        .route(
            "/api/public/links/{slug}",
            get(handlers::get_public_link_page),
        )
        .route(
            "/api/campaigns",
            get(handlers::list_campaigns).post(handlers::create_campaign),
        )
        .route(
            "/api/campaigns/{id}",
            get(handlers::get_campaign)
                .patch(handlers::update_campaign)
                .delete(handlers::delete_campaign),
        )
        .route(
            "/api/brand/fonts",
            get(handlers::list_fonts)
                .post(handlers::upload_font)
                .layer(DefaultBodyLimit::max(handlers::FONT_MAX_BYTES * 2)),
        )
        .route("/api/brand/fonts/{name}", delete(handlers::delete_font))
        .route(
            "/api/brand/images",
            post(handlers::upload_brand_image)
                .layer(DefaultBodyLimit::max(handlers::BRAND_IMAGE_MAX_BYTES * 2)),
        )
        .route(
            "/api/brand/images/{name}",
            get(handlers::brand_image_file).delete(handlers::delete_brand_image),
        )
        .route("/api/brand/fonts/{name}/file", get(handlers::font_file))
        .route(
            "/api/workspaces",
            get(workspaces::list).post(workspaces::create),
        )
        .route(
            "/api/workspaces/{id}",
            patch(workspaces::rename).delete(workspaces::remove),
        )
        .route(
            "/api/workspaces/{id}/members",
            get(workspaces::list_members).post(workspaces::add_member),
        )
        .route(
            "/api/workspaces/{id}/members/{email}",
            delete(workspaces::remove_member),
        )
        .route("/api/platforms", get(handlers::list_platforms))
        .route(
            "/api/platforms/{id}/connect",
            post(handlers::connect_platform),
        )
        .route(
            "/api/platforms/{id}/disconnect",
            post(handlers::disconnect_platform),
        )
        .route("/api/platforms/{id}/sync", post(handlers::sync_platform))
        .route(
            "/api/mcp/session",
            get(mcp::list_sessions).post(mcp::create_session),
        )
        .route("/api/mcp/session/{id}", delete(mcp::delete_session))
        .route("/api/oauth/{platform}", get(oauth::status))
        .route("/api/oauth/{platform}/start", get(oauth::start))
        .route("/api/oauth/{platform}/callback", get(oauth::callback))
        .route(
            "/api/oauth/{platform}/complete/{token}",
            get(oauth::composio_complete),
        )
        .route("/api/composio/toolkits", get(oauth::composio_toolkits))
        .route(
            "/api/composio/complete/{token}",
            get(oauth::composio_complete_generic),
        )
        .route(
            "/api/composio/{toolkit}/connect",
            post(oauth::composio_connect),
        )
        .route("/api/oauth/{platform}/pending", get(oauth::pending_pick))
        .route("/api/oauth/{platform}/choose", post(oauth::choose_page))
        .route("/api/integrations/pugu/link", post(pugu_link::link_start))
        .route(
            "/api/integrations/pugu/callback",
            get(pugu_link::link_callback),
        )
        .route("/api/integrations/pugu/status", get(pugu_link::link_status))
        .route("/api/integrations/pugu/link", delete(pugu_link::unlink))
        .route(
            "/api/integrations/pugu/brand-brain",
            get(pugu_brain::get_brand_brain),
        )
        .route(
            "/api/integrations/pugu/brand-brain/apply",
            post(pugu_brain::apply_brand_brain),
        )
        .route(
            "/api/integrations/pugu/sync-state",
            get(pugu_sync::sync_state),
        )
        .route(
            "/api/integrations/pugu/sync/retry",
            post(pugu_sync::retry_sync),
        );
    if docs_enabled() {
        router = router
            .route("/api/docs", get(handlers::api_docs))
            .route("/api/docs/swagger-ui.css", get(handlers::api_docs_css))
            .route("/api/docs/swagger-ui-bundle.js", get(handlers::api_docs_js))
            .route("/api/docs/swagger-init.js", get(handlers::api_docs_init))
            .route("/api/openapi.yaml", get(handlers::openapi_spec));
    }
    if static_dir.is_none() {
        // API-only mode: `/` answers with a friendly hello. With a static dir
        // the root falls through to the SPA shell.
        router = router.route("/", get(handlers::root));
    }
    let read_state = state.clone();
    let sso_state = state.clone();
    router
        .method_not_allowed_fallback(handlers::method_not_allowed)
        .fallback(move |req: Request| {
            let dir = fallback_dir.clone();
            async move { handlers::serve_fallback(dir, req).await }
        })
        .layer(middleware::from_fn_with_state(sso_state, root_sso_redirect))
        .layer(middleware::from_fn_with_state(
            read_state,
            require_read_auth,
        ))
        .layer(middleware::from_fn_with_state(
            rate_limiter,
            rate_limit_middleware,
        ))
        .layer(middleware::from_fn(realtime::bump_middleware))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn(timeout_middleware))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(cors_layer())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Swagger UI / OpenAPI spec are on in debug builds and when `SWAGGER_UI=1`
/// (or true/yes/on); release production builds keep them off unless enabled.
fn docs_enabled() -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    std::env::var("SWAGGER_UI")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Origins allowed to call the API. `CORS_ORIGINS` (comma-separated) wins;
/// without it only known local dev origins (plus `FRONTEND_URL`) are allowed.
/// Credential support is on for the HttpOnly session cookie, so arbitrary
/// origins are never mirrored — a browser must match the explicit list.
fn cors_layer() -> CorsLayer {
    let configured = std::env::var("CORS_ORIGINS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|origin| !origin.is_empty() && *origin != "*")
                .filter_map(|origin| origin.parse::<HeaderValue>().ok())
                .collect::<Vec<_>>()
        })
        .filter(|origins| !origins.is_empty());

    let base = CorsLayer::new()
        // `*` cannot be combined with credentials; only explicitly listed
        // origins get the echo-back headers.
        .allow_methods(AllowMethods::mirror_request())
        .allow_headers(AllowHeaders::mirror_request())
        .allow_credentials(true);

    if let Some(origins) = configured {
        return base.allow_origin(AllowOrigin::list(origins));
    }

    // Fail closed: no env list means dev-only origins, never an arbitrary
    // reflection of the request's `Origin` header.
    let mut origins = vec![
        HeaderValue::from_static("http://localhost:5173"),
        HeaderValue::from_static("http://127.0.0.1:5173"),
    ];
    if let Ok(front) = std::env::var("FRONTEND_URL") {
        if let Ok(value) = front.parse::<HeaderValue>() {
            origins.push(value);
        }
    }
    base.allow_origin(AllowOrigin::list(origins))
}

/// Extracts the first valid address from `X-Forwarded-For` / `X-Real-IP`
/// (Caddy overwrites both), falling back to a shared local bucket. Parsing as
/// an IP keeps caller-controlled header bytes from bloating the key map.
fn forwarded_ip(value: &str) -> Option<String> {
    value
        .split(',')
        .next()
        .map(str::trim)
        .map(|candidate| candidate.trim_matches('"'))
        .filter(|candidate| !candidate.is_empty())
        .and_then(|candidate| candidate.parse::<IpAddr>().ok())
        .map(|ip| ip.to_string())
}

pub(crate) fn client_ip(headers: &axum::http::HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(forwarded_ip)
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|value| value.to_str().ok())
                .and_then(forwarded_ip)
        })
        .unwrap_or_else(|| "local".to_string())
}

fn rate_limit_disabled() -> bool {
    std::env::var("RATE_LIMIT_DISABLED")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn rate_class(method: &Method, path: &str) -> Option<RateClass> {
    if !path.starts_with("/api/") {
        return None;
    }
    if matches!(
        path,
        "/api/auth/login" | "/api/auth/register" | "/api/auth/change-password"
    ) {
        return Some(RateClass::Auth);
    }
    if (path.starts_with("/api/oauth/")
        || path.starts_with("/api/auth/oauth/")
        || path.starts_with("/api/auth/oidc/"))
        && (path.ends_with("/start") || path.ends_with("/callback"))
    {
        return Some(RateClass::OAuth);
    }
    if method == Method::POST && matches!(path, "/api/brand/fonts" | "/api/brand/images") {
        return Some(RateClass::Upload);
    }
    Some(RateClass::General)
}

async fn rate_limit_middleware(
    State(limiter): State<RateLimiter>,
    req: Request,
    next: Next,
) -> Response {
    if rate_limit_disabled() {
        return next.run(req).await;
    }
    let Some(class) = rate_class(req.method(), req.uri().path()) else {
        return next.run(req).await;
    };
    let ip = client_ip(req.headers());
    match limiter.check(&ip, class) {
        Ok(()) => next.run(req).await,
        Err(retry_after) => {
            let mut response =
                ApiError::too_many_requests("too many requests; slow down").into_response();
            if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
            response
        }
    }
}

/// `/api` GETs that stay reachable without a session while auth is required:
/// liveness, the redacted setup payload, the public content delivery API,
/// OAuth handshakes/callbacks, the optional API docs, and the brand CI (the
/// whole site is themed from it, including the login and public reader pages).
/// Uploaded font files are fetched by CSS `@font-face`, which cannot carry an
/// `Authorization` header, so they stay open as assets.
fn is_public_read(path: &str) -> bool {
    path == "/api/health"
        || path == "/api/ready"
        || path == "/api/setup"
        || path.starts_with("/api/public/reviews/")
        || path.starts_with("/api/public/")
        || path.starts_with("/api/oauth/")
        || path.starts_with("/api/auth/oauth/")
        || path.starts_with("/api/auth/oidc/")
        || path == "/api/brand"
        || path == "/api/brand/fonts"
        || (path.starts_with("/api/brand/fonts/") && path.ends_with("/file"))
        || path.starts_with("/api/brand/images/")
        || path == "/api/openapi.yaml"
        || path.starts_with("/api/docs")
}

/// Browser navigations to the product shell without a live session go straight
/// to Teenueng Auth. This avoids a client-side `/login` hop and the refresh
/// dance that made the SSO handoff look like a product login screen.
async fn root_sso_redirect(State(s): State<AppState>, req: Request, next: Next) -> Response {
    if req.method() != Method::GET {
        return next.run(req).await;
    }
    let path = req.uri().path();
    if !matches!(path, "/" | "/login" | "/register") {
        return next.run(req).await;
    }
    // Without an OIDC client there is nowhere to send the user; let the SPA
    // show its local login instead of redirecting into a dead end.
    if !handlers::teueneng_configured() {
        return next.run(req).await;
    }
    let query = req.uri().query().unwrap_or_default();
    if query.contains("local=1") || query.contains("error=") || query.contains("auth_error=") {
        return next.run(req).await;
    }
    let accepts_html = req
        .headers()
        .get(axum::http::header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/html"));
    if !accepts_html {
        return next.run(req).await;
    }
    let signed_in = {
        let store = s.read().await;
        handlers::has_read_access(&store, req.headers())
    };
    if signed_in {
        return next.run(req).await;
    }
    let headers = req.headers().clone();
    handlers::teueneng_login_start(State(s), headers).await
}

/// Blocks anonymous reads of everything else under `/api` when `authRequired`
/// is on (authoring data, finance, the account directory, …). Mutations are
/// already gated per-handler by `require_perm`.
async fn require_read_auth(State(s): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let is_read = req.method() == Method::GET || req.method() == Method::HEAD;
    if !is_read || !path.starts_with("/api/") || is_public_read(path) {
        return next.run(req).await;
    }
    let allowed = {
        let store = s.read().await;
        handlers::has_read_access(&store, req.headers())
    };
    if allowed {
        return next.run(req).await;
    }
    ApiError::unauthorized("authentication required").into_response()
}

/// Conservative security headers. API responses are never cacheable and ship a
/// locked-down CSP; served SPA files get their own CSP and honor the cache
/// headers set by the static handler.
async fn security_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut response = next.run(req).await;
    let is_api = path == "/api" || path.starts_with("/api/");
    let is_html = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "strict-transport-security",
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    if is_api || is_html {
        headers.insert(
            "content-security-policy",
            if is_html {
                HeaderValue::from_static(APP_CSP)
            } else {
                HeaderValue::from_static(API_CSP)
            },
        );
    }
    if is_api && !headers.contains_key("cache-control") {
        // Handlers may opt into caching (e.g. uploaded brand fonts).
        headers.insert("cache-control", HeaderValue::from_static("no-store"));
    } else if !is_api && !headers.contains_key("cache-control") {
        headers.insert("cache-control", HeaderValue::from_static("no-cache"));
    }
    response
}

/// Returns a JSON 504 when a handler exceeds [`REQUEST_TIMEOUT_SECS`].
async fn timeout_middleware(req: Request, next: Next) -> Response {
    // SSE is intentionally long-lived; the normal request deadline would cut it.
    if req.uri().path() == "/api/events" {
        return next.run(req).await;
    }
    match tokio::time::timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS), next.run(req)).await {
        Ok(response) => response,
        Err(_) => {
            tracing::warn!("request timed out");
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(ApiErrorResponse::new(
                    "GATEWAY_TIMEOUT",
                    "request timed out",
                )),
            )
                .into_response()
        }
    }
}
