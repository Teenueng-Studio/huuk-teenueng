//! HTTP handlers. Each one locks the in-memory store, mutates or reads it, and
//! returns JSON with camelCase fields (matching the frontend types).
//!
//! Security posture: mutations are permission-gated (when `authRequired` is
//! on), passwords are hashed/verified off the async runtime, login attempts are
//! rate-limited, and every field is validated before it reaches the store.
use std::collections::HashSet;

use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    Json,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

use crate::error::{ApiError, AppJson, AppQuery};
use crate::model::*;
use crate::store::{
    hash_password, normalize_username, random_hex, session_key, stamp, uid, verify_password,
    Account, Store, DEFAULT_WORKSPACE_ID, MAX_ACCOUNTS, PASSWORD_MAX_CHARS, PASSWORD_MIN_CHARS,
};
use crate::AppState;

/// Short free-text field limit.
const MAX_TEXT: usize = 200;
/// Long free-text (captions, notes, ideas) limit.
const MAX_LONG_TEXT: usize = 5000;
/// List field limits.
const MAX_LIST_ITEMS: usize = 100;
const MAX_LIST_ITEM: usize = 200;

#[derive(Deserialize)]
pub struct MonthQuery {
    pub month: Option<u32>,
    pub year: Option<u32>,
}

#[derive(Deserialize)]
pub struct AddOptionBody {
    pub list: String,
    pub item: String,
}

#[derive(Deserialize)]
pub struct AddTagBody {
    pub tag: String,
}

#[derive(Deserialize)]
pub struct UserBody {
    pub name: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Deserialize)]
pub struct RoleBody {
    pub name: String,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Deserialize)]
pub struct RegisterBody {
    pub name: String,
    #[serde(default)]
    pub username: String,
    pub email: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct LoginBody {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordBody {
    pub old_password: String,
    pub new_password: String,
}

#[derive(Deserialize)]
pub struct UpdateProfileBody {
    pub name: String,
}

#[derive(Deserialize)]
pub struct LockBody {
    #[serde(default)]
    pub user: String,
}

#[derive(Deserialize)]
pub struct ImportBody {
    pub platform: String,
    pub month: u32,
    /// Omitted/0 = the workspace year.
    #[serde(default)]
    pub year: u32,
}

// ---- shared helpers ----

/// HttpOnly session cookie used by the browser flow; the SPA never sees the
/// token. API clients may keep using `Authorization: Bearer` instead.
pub const SESSION_COOKIE: &str = "cp_session";

/// Browser-bound single-use state for social sign-in (login CSRF protection).
pub const OAUTH_STATE_COOKIE: &str = "cp_oauth_state";

/// Session cookie lifetime (mirrors the store's session TTL).
const SESSION_MAX_AGE_SECS: i64 = crate::store::SESSION_TTL_DAYS * 24 * 60 * 60;

/// Social-login state cookie lifetime; matches `oauth::STATE_TTL_MIN`.
const OAUTH_STATE_MAX_AGE_SECS: i64 = 10 * 60;

/// Extracts the token from an `Authorization: Bearer <token>` header.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Extracts the session token from the `cp_session` cookie.
fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    cookie_value(headers, SESSION_COOKIE)
}

pub(crate) fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

/// Cookie-first token resolution: browsers authenticate with the HttpOnly
/// cookie, non-browser clients (tests, desktop, scripts) with `Bearer`.
fn request_token(headers: &HeaderMap) -> Option<&str> {
    cookie_token(headers).or_else(|| bearer_token(headers))
}

/// `Set-Cookie` value for a session. `Secure` is on unless `COOKIE_SECURE=0`
/// (plain-HTTP LAN testing); `Max-Age=0` clears the cookie.
fn session_cookie(token: &str, max_age_secs: i64) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((SESSION_COOKIE, token.to_string()))
        .path("/")
        .http_only(true)
        .secure(cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::seconds(max_age_secs))
        .build()
        .to_string()
}

fn has_admin_recovery_token(store: &Store, headers: &HeaderMap) -> bool {
    let Some(expected) = store.admin_token.as_deref() else {
        return false;
    };
    headers
        .get("x-admin-token")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|provided| constant_time_eq(provided, expected))
}

pub(crate) fn cookie_secure() -> bool {
    !matches!(
        std::env::var("COOKIE_SECURE")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Ok("0") | Ok("false") | Ok("no")
    )
}

fn oauth_state_cookie(state: &str) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((OAUTH_STATE_COOKIE, state.to_string()))
        .path("/api/auth/oauth")
        .http_only(true)
        .secure(cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::seconds(OAUTH_STATE_MAX_AGE_SECS))
        .build()
        .to_string()
}

fn clear_oauth_state_cookie() -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((OAUTH_STATE_COOKIE, String::new()))
        .path("/api/auth/oauth")
        .http_only(true)
        .secure(cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::seconds(0))
        .build()
        .to_string()
}

/// JSON response that also sets (or clears) the session cookie.
fn json_with_cookie(body: serde_json::Value, cookie: String) -> Response {
    let mut res = Json(body).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, value);
    }
    res
}

/// Resolves a cookie/bearer token to a live session's account email, removing
/// the session from the store when it has expired.
fn require_session(store: &mut Store, headers: &HeaderMap) -> Result<String, ApiError> {
    let token =
        request_token(headers).ok_or_else(|| ApiError::unauthorized("missing session token"))?;
    let session = store
        .session(token)
        .cloned()
        .ok_or_else(|| ApiError::unauthorized("invalid token"))?;
    if session.expires <= Utc::now() {
        store.revoke_session(token);
        return Err(ApiError::unauthorized("invalid token"));
    }
    Ok(session.email)
}

/// The display name of the account behind an email.
fn account_name(store: &Store, email: &str) -> Option<String> {
    store.accounts.get(email).map(|a| a.name.clone())
}

/// Whether the caller holds a post lock. New locks carry the immutable account
/// email; legacy locks fall back to the display name.
fn lock_held_by(post: &Post, email: Option<&str>, display: Option<&str>) -> bool {
    let Some(holder) = post.locked_by.as_deref() else {
        return true;
    };
    if let (Some(key), Some(email)) = (post.locked_by_key.as_deref(), email) {
        return key.eq_ignore_ascii_case(email);
    }
    display.is_some_and(|name| name == holder)
}

/// The wire-facing user for an account: its linked directory entry (matched by
/// unique username), or a Viewer fallback when the entry was removed.
fn user_view(store: &Store, email: &str) -> Option<User> {
    let account = store.accounts.get(email)?;
    let mut user = store
        .directory_entry_for_account(email)
        .cloned()
        .unwrap_or(User {
            name: account.name.clone(),
            role: "Viewer".into(),
            username: None,
        });
    // The wire user always describes the account, even if a legacy directory
    // row still carries an older display label.
    user.name = account.name.clone();
    user.username = Some(account.username.clone());
    Some(user)
}

/// Wire-facing user JSON with the account's SaaS plan attached. Auth responses
/// use this so the UI can show the current package.
fn user_json(store: &Store, email: &str) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(user_view(store, email)?).ok()?;
    if let (Some(obj), Some(account)) = (value.as_object_mut(), store.accounts.get(email)) {
        obj.insert("plan".to_string(), serde_json::json!(account.plan));
        obj.insert("email".to_string(), serde_json::json!(account.email));
    }
    Some(value)
}

/// Whether the caller may change publish state (demo mode / operator token =
/// allowed). Used to stop a write-only role from unpublishing live content
/// through the generic PATCH or a revision restore.
fn caller_can_publish(store: &Store, headers: &HeaderMap) -> bool {
    match current_account(store, headers) {
        Some(email) => role_has(
            &store.setup,
            &store.role_for_account(&email),
            "content.publish",
        ),
        None => true,
    }
}

/// Permissions of one named role.
fn role_permissions(store: &Store, role: &str) -> Vec<String> {
    store
        .setup
        .roles
        .iter()
        .find(|candidate| candidate.name == role)
        .map(|candidate| candidate.permissions.clone())
        .unwrap_or_default()
}

/// A caller must not be able to grant permissions it does not hold itself.
/// `None` is demo mode / the operator recovery token (unrestricted).
fn ensure_can_grant(
    store: &Store,
    caller: Option<&str>,
    permissions: &[String],
) -> Result<(), ApiError> {
    let Some(email) = caller else {
        return Ok(());
    };
    let allowed = role_permissions(store, &store.role_for_account(email));
    if let Some(missing) = permissions
        .iter()
        .find(|permission| !allowed.iter().any(|p| p == *permission))
    {
        return Err(ApiError::forbidden(&format!(
            "you cannot grant a permission you do not hold: {missing}"
        )));
    }
    Ok(())
}

fn role_has(setup: &SetupConfig, role: &str, perm: &str) -> bool {
    setup
        .roles
        .iter()
        .find(|r| r.name == role)
        .map(|r| r.permissions.iter().any(|p| p == perm))
        .unwrap_or(false)
}

/// Constant-time string comparison (for the operator recovery token).
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Read-access check shared by the read-auth middleware and `get_setup`.
/// While `authRequired` is off (demo mode) everything is readable; otherwise a
/// live session (cookie or bearer) — or the operator recovery token — is
/// required.
pub(crate) fn has_read_access(store: &Store, headers: &HeaderMap) -> bool {
    if let Some(expected) = store.admin_token.as_deref() {
        if let Some(provided) = headers.get("x-admin-token").and_then(|v| v.to_str().ok()) {
            if constant_time_eq(provided, expected) {
                return true;
            }
        }
    }
    if !store.setup.auth_required {
        return true;
    }
    request_token(headers)
        .and_then(|token| store.session(token))
        .is_some_and(|session| session.expires > Utc::now())
}

/// Authorization gate for mutating handlers. While `authRequired` is off (demo
/// mode) everything is allowed and `None` is returned; otherwise the bearer
/// token's account must resolve to a directory role carrying `perm` —
/// missing/expired/unknown token → 401, role without the permission → 403, and
/// the account email is returned so handlers can derive the actor's name
/// instead of trusting client input. A valid `X-Admin-Token` (env
/// `ADMIN_TOKEN`) bypasses role checks as a break-glass recovery path.
/// Email of the signed-in account while auth is on. `None` in demo mode and
/// for the operator recovery token — both of which see every workspace.
pub(crate) fn current_account(store: &Store, headers: &HeaderMap) -> Option<String> {
    if !store.setup.auth_required {
        return None;
    }
    request_token(headers)
        .and_then(|token| store.session(token))
        .filter(|session| session.expires > Utc::now())
        .map(|session| session.email.clone())
}

/// Resolves the workspace a request targets: the `X-Workspace-Id` header when
/// it names a workspace the account may use, otherwise the account's first
/// workspace. Mutating handlers resolve the id before taking a mutable borrow.
/// Workspace-level owner gate for actions that spend money or replace the
/// connected provider account. Demo mode / the operator token (None) pass;
/// legacy ownerless workspaces stay manageable by their members.
pub(crate) fn ensure_workspace_owner(
    store: &Store,
    headers: &HeaderMap,
    workspace_id: &str,
) -> Result<(), ApiError> {
    let Some(email) = current_account(store, headers) else {
        return Ok(());
    };
    let workspace = store
        .workspace(workspace_id)
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    if !workspace.owner.is_empty() && !workspace.owner.eq_ignore_ascii_case(&email) {
        return Err(ApiError::forbidden(
            "only the workspace owner can change connected accounts or ads",
        ));
    }
    Ok(())
}

pub(crate) fn active_workspace_id(store: &Store, headers: &HeaderMap) -> Result<String, ApiError> {
    let requested = headers.get("x-workspace-id").and_then(|v| v.to_str().ok());
    let account = current_account(store, headers);
    store
        .resolve_workspace_id(requested, account.as_deref())
        .ok_or_else(|| ApiError::bad_request("no workspace exists — create one first"))
}

pub(crate) fn require_perm(
    store: &mut Store,
    headers: &HeaderMap,
    perm: &str,
) -> Result<Option<String>, ApiError> {
    if let Some(expected) = store.admin_token.clone() {
        if let Some(provided) = headers.get("x-admin-token").and_then(|v| v.to_str().ok()) {
            if constant_time_eq(provided, &expected) {
                tracing::warn!(permission = perm, "admin recovery token used");
                return Ok(None);
            }
        }
    }
    if !store.setup.auth_required {
        return Ok(None);
    }
    let email = require_session(store, headers)?;
    let role = store.role_for_account(&email);
    let allowed = store
        .setup
        .roles
        .iter()
        .find(|r| r.name == role)
        .map(|r| r.permissions.iter().any(|p| p == perm))
        .unwrap_or(false);
    if allowed {
        Ok(Some(email))
    } else {
        tracing::warn!(permission = perm, "permission denied");
        Err(ApiError::forbidden(&format!("missing permission: {perm}")))
    }
}

fn validate_roles(roles: &[Role]) -> Result<(), ApiError> {
    for role in roles {
        if role.name.trim().is_empty() {
            return Err(ApiError::bad_request("role name is required"));
        }
        validate_len("role name", &role.name, MAX_TEXT)?;
        if role.permissions.len() > KNOWN_PERMISSIONS.len() {
            return Err(ApiError::bad_request("too many permissions"));
        }
        for perm in &role.permissions {
            if !KNOWN_PERMISSIONS.contains(&perm.as_str()) {
                return Err(ApiError::bad_request(&format!(
                    "unknown permission '{perm}'"
                )));
            }
        }
    }
    Ok(())
}

/// Guards the full-roles replacement on `PATCH /api/setup` with the same rules
/// as `POST/DELETE /api/setup/roles`: real names, known permissions, no
/// duplicates, at least one role, and every role a directory user holds must
/// survive the replacement.
fn validate_role_set(store: &Store, roles: &[Role]) -> Result<(), ApiError> {
    validate_roles(roles)?;
    if roles.is_empty() {
        return Err(ApiError::bad_request("at least one role is required"));
    }
    for (i, role) in roles.iter().enumerate() {
        if roles[i + 1..].iter().any(|r| r.name == role.name) {
            return Err(ApiError::bad_request(&format!(
                "duplicate role name: {}",
                role.name
            )));
        }
    }
    for user in &store.setup.users {
        if !roles.iter().any(|r| r.name == user.role) {
            return Err(ApiError::bad_request(&format!(
                "role is in use: {}",
                user.role
            )));
        }
    }
    if store.setup.auth_required
        && !roles
            .iter()
            .any(|role| role.permissions.iter().any(|p| p == "users.manage"))
    {
        return Err(ApiError::bad_request(
            "at least one role must keep users.manage",
        ));
    }
    Ok(())
}

fn validate_len(field: &str, value: &str, max: usize) -> Result<(), ApiError> {
    if value.chars().count() > max {
        return Err(ApiError::bad_request(&format!(
            "{field} must be at most {max} characters"
        )));
    }
    Ok(())
}

fn validate_month(month: u32) -> Result<(), ApiError> {
    if !(1..=12).contains(&month) {
        return Err(ApiError::bad_request("month must be between 1 and 12"));
    }
    Ok(())
}

/// Planning years stay in the same range as the workspace year.
fn validate_year(year: u32) -> Result<(), ApiError> {
    if !(1970..=9999).contains(&year) {
        return Err(ApiError::bad_request("year must be between 1970 and 9999"));
    }
    Ok(())
}

/// Extracts the year prefix from a YYYY-MM-DD date, if well-formed.
fn year_of_date(value: &str) -> Option<u32> {
    let y = value.get(..4)?.parse::<u32>().ok()?;
    (1970..=9999).contains(&y).then_some(y)
}

fn validate_date(field: &str, value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Ok(());
    }
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(|_| ())
        .map_err(|_| ApiError::bad_request(&format!("{field} must be a YYYY-MM-DD date")))
}

fn validate_time(field: &str, value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Ok(());
    }
    chrono::NaiveTime::parse_from_str(value, "%H:%M")
        .map(|_| ())
        .map_err(|_| ApiError::bad_request(&format!("{field} must be a HH:MM time")))
}

fn validate_list(field: &str, values: &[String]) -> Result<(), ApiError> {
    if values.len() > MAX_LIST_ITEMS {
        return Err(ApiError::bad_request(&format!(
            "{field} must have at most {MAX_LIST_ITEMS} items"
        )));
    }
    for value in values {
        validate_len(field, value, MAX_LIST_ITEM)?;
    }
    Ok(())
}

fn validate_post(post: &Post, setup: &SetupConfig) -> Result<(), ApiError> {
    validate_month(post.month)?;
    validate_year(post.year)?;
    if post.topic.trim().is_empty() {
        return Err(ApiError::bad_request("topic is required"));
    }
    validate_len("topic", &post.topic, MAX_TEXT)?;
    validate_len("pillar", &post.pillar, MAX_TEXT)?;
    validate_len("format", &post.format, MAX_TEXT)?;
    validate_len("goal", &post.goal, MAX_TEXT)?;
    validate_len("hook", &post.hook, MAX_LONG_TEXT)?;
    validate_len("caption", &post.caption, MAX_LONG_TEXT)?;
    validate_len("cta", &post.cta, MAX_TEXT)?;
    validate_len("hashtagGroup", &post.hashtag_group, MAX_TEXT)?;
    validate_len("note", &post.note, MAX_LONG_TEXT)?;
    validate_len("imageUrl", &post.image_url, 2000)?;
    if let Some(date) = &post.date {
        validate_date("date", date)?;
        if let Ok(parsed) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") {
            use chrono::Datelike;
            if parsed.year() as u32 != post.year || parsed.month() != post.month {
                return Err(ApiError::bad_request(
                    "date must fall inside the selected month/year",
                ));
            }
        }
    }
    validate_time("time", &post.time)?;
    if !post.status.trim().is_empty()
        && !setup.statuses.is_empty()
        && !setup.statuses.iter().any(|s| s == &post.status)
    {
        return Err(ApiError::bad_request(&format!(
            "unknown status '{}'",
            post.status
        )));
    }
    validate_list("hashtags", &post.hashtags)?;
    validate_list("platforms", &post.platforms)?;
    for platform in &post.platforms {
        if !setup.platforms.is_empty() && !setup.platforms.iter().any(|p| p == platform) {
            return Err(ApiError::bad_request(&format!(
                "unknown platform '{platform}'"
            )));
        }
    }
    Ok(())
}

// ---- health ----

pub async fn health() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok", "service": "content-planner-server" }))
}

/// Deep health check (`GET /healthz`) per Master Engineering SOP §3.4.
/// Executes `SELECT 1` against PostgreSQL when a database pool is configured.
pub async fn healthz(State(s): State<AppState>) -> Result<&'static str, StatusCode> {
    let pool = {
        let store = s.read().await;
        store.db.clone()
    };
    if let Some(pool) = pool {
        crate::db::check_health(&pool)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    }
    Ok("OK")
}

/// Readiness: the store is reachable and serving.
pub async fn ready(State(s): State<AppState>) -> Json<serde_json::Value> {
    let store = s.read().await;
    Json(json!({
        "status": "ready",
        "service": "content-planner-server",
        "version": env!("CARGO_PKG_VERSION"),
        "demoMode": store.demo_mode,
        "authRequired": store.setup.auth_required,
        "static": crate::static_dir().is_some(),
        "pugu": if store.pugu.configured() { "configured" } else { "unconfigured" },
    }))
}

/// Opening http://localhost:8787 in a browser says hello.
pub async fn root() -> &'static str {
    "Server on"
}

/// JSON envelope for a known route called with an unsupported method.
pub async fn method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(crate::error::ApiErrorResponse::new(
            "METHOD_NOT_ALLOWED",
            "method not allowed",
        )),
    )
        .into_response()
}

// ---- API documentation (Swagger UI, assets vendored under server/swagger/) ----

/// Interactive API documentation.
pub async fn api_docs() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("../swagger/index.html"),
    )
}

/// Swagger UI stylesheet.
pub async fn api_docs_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../swagger/swagger-ui.css"),
    )
}

/// Swagger UI bundle.
pub async fn api_docs_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../swagger/swagger-ui-bundle.js"),
    )
}

/// Swagger UI bootstrap (points the UI at `/api/openapi.yaml`).
pub async fn api_docs_init() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../swagger/swagger-init.js"),
    )
}

/// The OpenAPI 3.0 document that describes this API.
pub async fn openapi_spec() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        include_str!("../openapi.yaml"),
    )
}

/// JSON 404 for unmatched routes.
pub async fn not_found() -> ApiError {
    ApiError::not_found("route not found")
}

// ---- setup ----

pub async fn get_setup(State(s): State<AppState>, headers: HeaderMap) -> Json<SetupConfig> {
    let store = s.read().await;
    let mut setup = store.setup.clone();
    let authorized = has_read_access(&store, &headers);
    // The navbar label is the active workspace's name, so the settings field
    // always shows the workspace the user is actually editing. Anonymous
    // callers only get the default/first workspace used by the sign-in screen.
    let requested = if authorized {
        headers.get("x-workspace-id").and_then(|v| v.to_str().ok())
    } else {
        None
    };
    let account = if authorized {
        current_account(&store, &headers)
    } else {
        None
    };
    if let Some(id) = store.resolve_workspace_id(requested, account.as_deref()) {
        if let Some(ws) = store.workspace(&id) {
            setup.workspace_name = ws.name.clone();
        }
    }
    // The staff directory (emails/usernames) is admin-only. Roles stay visible
    // to signed-in members because the UI needs its own permission matrix.
    let can_see_directory = store.demo_mode
        || account.as_deref().is_some_and(|email| {
            role_has(&store.setup, &store.role_for_account(email), "users.manage")
        })
        || has_admin_recovery_token(&store, &headers);
    if !can_see_directory {
        setup.users.clear();
    }
    if !authorized {
        // Pre-login callers get the workspace/branding config they need to
        // render the sign-in screen — never the staff directory or role matrix.
        setup.users.clear();
        setup.roles.clear();
    }
    setup.allow_registration = store.allow_registration && store.accounts.len() < MAX_ACCOUNTS;
    Json(setup)
}

pub async fn patch_setup(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(patch): AppJson<SetupPatch>,
) -> Result<Json<SetupConfig>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "setup.write")?;
    // Stage every change and validate before committing, so a rejected patch
    // can never leave a partially-applied configuration behind.
    let mut next = store.setup.clone();
    if let Some(v) = patch.language {
        let v = v.trim().to_uppercase();
        if v != "EN" {
            return Err(ApiError::bad_request("language must be EN"));
        }
        next.language = v;
    }
    if let Some(v) = patch.year {
        if !(1970..=9999).contains(&v) {
            return Err(ApiError::bad_request("year must be between 1970 and 9999"));
        }
        next.year = v;
    }
    if let Some(v) = patch.owner {
        let v = v.trim().to_string();
        if v.is_empty() {
            return Err(ApiError::bad_request("owner is required"));
        }
        validate_len("owner", &v, MAX_TEXT)?;
        next.owner = v;
    }
    let mut workspace_rename: Option<String> = None;
    if let Some(v) = patch.workspace_name {
        let v = v.trim().to_string();
        if v.is_empty() {
            return Err(ApiError::bad_request("workspaceName is required"));
        }
        validate_len("workspaceName", &v, 80)?;
        next.workspace_name = v.clone();
        workspace_rename = Some(v);
    }
    if let Some(v) = patch.show_editable_colors {
        next.show_editable_colors = v;
    }
    if let Some(v) = patch.auth_required {
        // In a real deployment auth enforcement is an operator decision, not a
        // runtime toggle: turning it off would make every require_perm call
        // return Ok(None) and expose the staff directory. Demo mode keeps the
        // existing toggle for local workflows.
        if v != store.setup.auth_required && !store.demo_mode {
            return Err(ApiError::forbidden(
                "authRequired is controlled by the deployment (AUTH_REQUIRED)",
            ));
        }
        next.auth_required = v;
    }
    if let Some(roles) = patch.roles {
        validate_role_set(&store, &roles)?;
        let caller = current_account(&store, &headers);
        for role in &roles {
            ensure_can_grant(&store, caller.as_deref(), &role.permissions)?;
        }
        next.roles = roles;
    }
    store.setup = next;
    // Renaming the "workspace" in Settings renames the active workspace, so
    // the navbar label and the settings field always agree.
    if let Some(name) = workspace_rename {
        if let Ok(id) = active_workspace_id(&store, &headers) {
            if let Some(ws) = store.workspace_mut(&id) {
                ws.name = name;
            }
        }
    }
    Ok(Json(store.setup.clone()))
}

pub async fn add_option(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<AddOptionBody>,
) -> Result<Json<SetupConfig>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "setup.write")?;
    let item = body.item.trim().to_string();
    validate_len("option", &item, MAX_LIST_ITEM)?;
    {
        let list = match body.list.as_str() {
            "pillars" => &mut store.setup.pillars,
            "formats" => &mut store.setup.formats,
            "goals" => &mut store.setup.goals,
            "statuses" => &mut store.setup.statuses,
            "platforms" => &mut store.setup.platforms,
            other => {
                return Err(ApiError::bad_request(&format!(
                    "unknown option list '{other}'"
                )))
            }
        };
        if !item.is_empty() && !list.contains(&item) {
            list.push(item);
        }
    }
    Ok(Json(store.setup.clone()))
}

pub async fn add_user(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<UserBody>,
) -> Result<Json<SetupConfig>, ApiError> {
    let mut store = s.write().await;
    let caller = require_perm(&mut store, &headers, "users.manage")?;
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    validate_len("name", &name, MAX_TEXT)?;
    // Account-linked entries carry a username and may share a display name.
    // Manual directory rows stay unique by name so the list has stable keys.
    if store
        .setup
        .users
        .iter()
        .any(|u| u.username.is_none() && u.name.eq_ignore_ascii_case(&name))
    {
        return Err(ApiError::bad_request("user already exists"));
    }
    let role = if body.role.trim().is_empty() {
        "Editor".to_string()
    } else {
        body.role.trim().to_string()
    };
    if !store.setup.roles.iter().any(|r| r.name == role) {
        return Err(ApiError::bad_request(&format!("unknown role '{role}'")));
    }
    ensure_can_grant(&store, caller.as_deref(), &role_permissions(&store, &role))?;
    store.setup.users.push(User {
        name,
        role,
        username: None,
    });
    Ok(Json(store.setup.clone()))
}

pub async fn remove_user(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<SetupConfig>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "users.manage")?;
    let key = name.trim().trim_start_matches('@').to_string();
    // Account-linked rows are addressed by their unique username; manual rows
    // fall back to a unique display name. This keeps duplicate display names
    // from ever deleting the wrong role.
    let target = store.setup.users.iter().position(|user| {
        user.username
            .as_deref()
            .is_some_and(|handle| handle.eq_ignore_ascii_case(&key))
    });
    let target = match target {
        Some(index) => index,
        None => {
            let same_name: Vec<usize> = store
                .setup
                .users
                .iter()
                .enumerate()
                .filter(|(_, user)| user.name == key)
                .map(|(index, _)| index)
                .collect();
            match same_name.as_slice() {
                [index] => *index,
                [] => return Err(ApiError::not_found("user not found")),
                _ => {
                    return Err(ApiError::bad_request(
                        "multiple users share that name; remove by username",
                    ))
                }
            }
        }
    };
    if store.setup.users.len() <= 1 {
        return Err(ApiError::bad_request("cannot remove the last user"));
    }
    if store.setup.auth_required {
        let target_role = store.setup.users[target].role.clone();
        if role_has(&store.setup, &target_role, "users.manage") {
            let admins = store
                .setup
                .users
                .iter()
                .filter(|u| role_has(&store.setup, &u.role, "users.manage"))
                .filter(|u| {
                    u.username
                        .as_deref()
                        .is_some_and(|handle| store.email_for_username(handle).is_some())
                })
                .count();
            if admins <= 1 {
                return Err(ApiError::bad_request(
                    "cannot remove the last administrator",
                ));
            }
        }
    }
    store.setup.users.remove(target);
    Ok(Json(store.setup.clone()))
}

pub async fn add_role(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<RoleBody>,
) -> Result<Json<SetupConfig>, ApiError> {
    let mut store = s.write().await;
    let caller = require_perm(&mut store, &headers, "users.manage")?;
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("role name is required"));
    }
    if store.setup.roles.iter().any(|r| r.name == name) {
        return Err(ApiError::bad_request("role already exists"));
    }
    let role = Role {
        name,
        permissions: body.permissions,
    };
    validate_roles(std::slice::from_ref(&role))?;
    ensure_can_grant(&store, caller.as_deref(), &role.permissions)?;
    store.setup.roles.push(role);
    Ok(Json(store.setup.clone()))
}

pub async fn remove_role(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<SetupConfig>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "users.manage")?;
    let name = name.trim().to_string();
    if !store.setup.roles.iter().any(|r| r.name == name) {
        return Err(ApiError::not_found("role not found"));
    }
    if store.setup.roles.len() <= 1 {
        return Err(ApiError::bad_request("cannot remove the last role"));
    }
    if store.setup.users.iter().any(|u| u.role == name) {
        return Err(ApiError::bad_request("role is assigned to users"));
    }
    store.setup.roles.retain(|r| r.name != name);
    Ok(Json(store.setup.clone()))
}

// ---- auth (email + password, Argon2id, random expiring sessions) ----

fn validate_password(field: &str, password: &str) -> Result<(), ApiError> {
    let chars = password.chars().count();
    if chars < PASSWORD_MIN_CHARS {
        return Err(ApiError::bad_request(&format!(
            "{field} must be at least {PASSWORD_MIN_CHARS} characters"
        )));
    }
    if chars > PASSWORD_MAX_CHARS {
        return Err(ApiError::bad_request(&format!(
            "{field} must be at most {PASSWORD_MAX_CHARS} characters"
        )));
    }
    Ok(())
}

pub async fn register(
    State(s): State<AppState>,
    AppJson(body): AppJson<RegisterBody>,
) -> Result<Response, ApiError> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    validate_len("name", &name, MAX_TEXT)?;
    let username = normalize_username(&body.username).map_err(|msg| ApiError::bad_request(&msg))?;
    let email = body.email.trim().to_lowercase();
    if email.len() > 254 || !email.contains('@') || email.starts_with('@') || email.ends_with('@') {
        return Err(ApiError::bad_request("a valid email is required"));
    }
    validate_password("password", &body.password)?;

    {
        let store = s.read().await;
        if !store.allow_registration {
            return Err(ApiError::forbidden("registration is disabled"));
        }
        if store.accounts.len() >= MAX_ACCOUNTS {
            return Err(ApiError::forbidden("account limit reached (max 20)"));
        }
        if store.accounts.contains_key(&email) {
            return Err(ApiError::conflict("email already registered"));
        }
        if store.email_for_username(&username).is_some() {
            return Err(ApiError::conflict("username already taken"));
        }
    }

    // Hash off the async runtime, then re-check (another request may have won
    // the race while hashing).
    let password = body.password.clone();
    let password_hash = tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| ApiError::internal("password hashing failed"))?;

    let mut store = s.write().await;
    if store.accounts.contains_key(&email) {
        return Err(ApiError::conflict("email already registered"));
    }
    if store.accounts.len() >= MAX_ACCOUNTS {
        return Err(ApiError::forbidden("account limit reached (max 20)"));
    }
    if store.email_for_username(&username).is_some() {
        return Err(ApiError::conflict("username already taken"));
    }
    // Display names are labels, so two accounts may share one. The username
    // is the unique identity.
    store.accounts.insert(
        email.clone(),
        Account {
            name: name.clone(),
            username: username.clone(),
            email: email.clone(),
            password_hash,
            email_verified: false,
            plan: "free".into(),
            last_active: None,
        },
    );
    store.setup.users.push(User {
        name: name.clone(),
        role: "Viewer".into(),
        username: Some(username),
    });
    let token = store.open_session(&email);
    tracing::info!(email = %email, "account registered");
    let body = json!({ "token": token, "user": user_json(&store, &email) });
    Ok(json_with_cookie(
        body,
        session_cookie(&token, SESSION_MAX_AGE_SECS),
    ))
}

pub async fn login(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<LoginBody>,
) -> Result<Response, ApiError> {
    // The identifier is an email or the unique username.
    let identifier = body.email.trim().to_lowercase();
    if identifier.is_empty() || identifier.len() > 254 {
        return Err(ApiError::unauthorized("invalid email or password"));
    }
    let email = {
        let store = s.read().await;
        store
            .email_for_login(&identifier)
            .unwrap_or_else(|| identifier.clone())
    };
    // Lockout is keyed by account *and* client address so an attacker cannot
    // lock a victim out of their own account from a different IP.
    let attempt_key = format!("{}|{}", email, crate::client_ip(&headers));

    let (hash, known) = {
        let store = s.read().await;
        if let Some(retry) = store.login_retry_after(&attempt_key) {
            return Err(ApiError::too_many_requests(&format!(
                "too many failed attempts — try again in {retry} seconds"
            )));
        }
        match store.accounts.get(&email) {
            Some(account) => (account.password_hash.clone(), true),
            // Verify against a dummy hash so response time does not reveal
            // whether the account exists.
            None => (crate::store::dummy_password_hash().to_string(), false),
        }
    };

    let password = body.password;
    let verified = tokio::task::spawn_blocking(move || verify_password(&password, &hash))
        .await
        .map_err(|_| ApiError::internal("password verification failed"))?;

    if !known || !verified {
        let mut store = s.write().await;
        store.record_login_failure(&attempt_key);
        tracing::warn!(email = %email, "failed login");
        return Err(ApiError::unauthorized("invalid email or password"));
    }

    let mut store = s.write().await;
    store.clear_login_failures(&attempt_key);
    if !store.accounts.contains_key(&email) {
        return Err(ApiError::unauthorized("invalid email or password"));
    }
    let token = store.open_session(&email);
    tracing::info!(email = %email, "login");
    let body = json!({ "token": token, "user": user_json(&store, &email) });
    Ok(json_with_cookie(
        body,
        session_cookie(&token, SESSION_MAX_AGE_SECS),
    ))
}

// ---- Social login (Google OpenID Connect, GitHub OAuth) ----

const GOOGLE_LOGIN_STATE: &str = "google-login";
const GITHUB_LOGIN_STATE: &str = "github-login";

#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    #[allow(dead_code)]
    pub error_description: Option<String>,
}

fn oauth_login_redirect(frontend_url: &str, error: Option<&str>) -> Redirect {
    let base = frontend_url.trim_end_matches('/');
    let fallback = if base.is_empty() {
        "http://localhost:5173/login".to_string()
    } else {
        format!("{base}/login")
    };
    let mut url = Url::parse(&fallback)
        .unwrap_or_else(|_| Url::parse("http://localhost:5173/login").expect("fallback URL"));
    if let Some(error) = error {
        url.query_pairs_mut().append_pair("error", error);
    }
    Redirect::temporary(url.as_str())
}

fn oauth_callback_url(public_url: &str, provider: &str) -> String {
    format!(
        "{}/api/auth/oauth/{provider}/callback",
        public_url.trim_end_matches('/')
    )
}

fn preferred_login_name(preferred: &str, email: &str) -> String {
    let fallback = email.split('@').next().unwrap_or("User");
    let base = if preferred.trim().is_empty() {
        fallback
    } else {
        preferred.trim()
    };
    base.chars().take(80).collect()
}

async fn start_social_login(
    s: &AppState,
    provider: &'static crate::oauth::Provider,
    state_label: &'static str,
    callback_id: &'static str,
    not_configured: &'static str,
) -> Response {
    let mut store = s.write().await;
    let Some((client_id, _)) = store
        .oauth
        .credentials(provider)
        .map(|(id, secret)| (id.to_string(), secret.to_string()))
    else {
        return oauth_login_redirect(&store.oauth.frontend_url, Some(not_configured))
            .into_response();
    };

    store.prune_ephemeral();
    let state = format!("st-{}", random_hex(16));
    store.oauth_states.insert(
        state.clone(),
        crate::oauth::OAuthState::new(state_label, ""),
    );

    let redirect_uri = oauth_callback_url(&store.oauth.public_url, callback_id);
    let mut url = Url::parse(provider.authorize_url).expect("the OAuth authorize URL is valid");
    {
        let scope = provider.scopes.join(provider.scope_sep);
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client_id);
        q.append_pair("redirect_uri", &redirect_uri);
        q.append_pair("response_type", "code");
        q.append_pair("scope", &scope);
        q.append_pair("state", &state);
        for (key, value) in provider.extra_auth_params {
            q.append_pair(key, value);
        }
    }
    let mut response = Redirect::temporary(url.as_str()).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&oauth_state_cookie(&state)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

async fn consume_social_state(
    s: &AppState,
    headers: &HeaderMap,
    state: Option<String>,
    expected: &str,
    provider_name: &str,
) -> Result<(crate::oauth::OauthSettings, bool), ApiError> {
    let mut store = s.write().await;
    store.prune_ephemeral();
    let state = state.ok_or_else(|| ApiError::bad_request("missing state"))?;
    // The state must be the one this browser started: the single-use server
    // entry alone does not prevent login CSRF via an attacker-supplied callback.
    if cookie_value(headers, OAUTH_STATE_COOKIE) != Some(state.as_str()) {
        return Err(ApiError::bad_request(
            "OAuth state does not match this browser",
        ));
    }
    let entry = store
        .oauth_states
        .get(&state)
        .cloned()
        .ok_or_else(|| ApiError::bad_request("invalid or expired state"))?;
    if entry.platform != expected {
        return Err(ApiError::bad_request(&format!(
            "state does not match {provider_name} login"
        )));
    }
    if Utc::now() - entry.created > chrono::Duration::minutes(crate::oauth::STATE_TTL_MIN) {
        store.oauth_states.remove(&state);
        return Err(ApiError::bad_request("state expired"));
    }
    store.oauth_states.remove(&state);
    Ok((store.oauth.clone(), store.allow_registration))
}

async fn finish_social_login(
    s: &AppState,
    frontend_url: &str,
    allow_registration: bool,
    email: &str,
    preferred_name: &str,
    provider: &str,
) -> Result<Response, ApiError> {
    let mut store = s.write().await;
    let token = if store.accounts.contains_key(email) {
        // A verified provider email is proof of ownership. If a local
        // account was pre-registered with this address (no verification), drop
        // the password the pre-registrant chose before opening the session —
        // otherwise they keep access to the victim's new account.
        if let Some(account) = store.accounts.get_mut(email) {
            if !account.email_verified {
                account.email_verified = true;
                account.password_hash.clear();
            }
        }
        store.open_session(email)
    } else {
        if !allow_registration {
            return Ok(
                oauth_login_redirect(frontend_url, Some("registration_disabled")).into_response(),
            );
        }
        if store.accounts.len() >= MAX_ACCOUNTS {
            return Ok(
                oauth_login_redirect(frontend_url, Some("registration_full")).into_response(),
            );
        }
        let name = preferred_login_name(preferred_name, email);
        let username = store.unique_username(email, Some(email));
        store.accounts.insert(
            email.to_string(),
            Account {
                name: name.clone(),
                username: username.clone(),
                email: email.to_string(),
                password_hash: String::new(),
                email_verified: true,
                plan: "free".into(),
                last_active: None,
            },
        );
        store.setup.users.push(User {
            name,
            role: "Viewer".into(),
            username: Some(username),
        });
        store.open_session(email)
    };

    let cookie = session_cookie(&token, SESSION_MAX_AGE_SECS);
    let mut response =
        Redirect::to(&format!("{}/", frontend_url.trim_end_matches('/'))).into_response();
    for value in [cookie, clear_oauth_state_cookie()] {
        let header = HeaderValue::from_str(&value)
            .map_err(|_| ApiError::internal("cannot set the session cookie"))?;
        response.headers_mut().append(header::SET_COOKIE, header);
    }
    tracing::info!(email = %email, provider, "OAuth login");
    Ok(response)
}

/// `GET /api/auth/oauth/google/status` — whether the Google button should show.
pub async fn google_login_status(State(s): State<AppState>) -> Json<Value> {
    let store = s.read().await;
    Json(json!({
        "configured": store.oauth.credentials(&crate::oauth::GOOGLE_LOGIN).is_some()
    }))
}

/// `GET /api/auth/oauth/google/start` — redirect the browser to Google.
pub async fn google_login_start(State(s): State<AppState>) -> Response {
    start_social_login(
        &s,
        &crate::oauth::GOOGLE_LOGIN,
        GOOGLE_LOGIN_STATE,
        "google",
        "google_not_configured",
    )
    .await
}

/// `GET /api/auth/oauth/github/status` — whether the GitHub button should show.
pub async fn github_login_status(State(s): State<AppState>) -> Json<Value> {
    let store = s.read().await;
    Json(json!({
        "configured": store.oauth.credentials(&crate::oauth::GITHUB_LOGIN).is_some()
    }))
}

/// `GET /api/auth/oauth/github/start` — redirect the browser to GitHub.
pub async fn github_login_start(State(s): State<AppState>) -> Response {
    start_social_login(
        &s,
        &crate::oauth::GITHUB_LOGIN,
        GITHUB_LOGIN_STATE,
        "github",
        "github_not_configured",
    )
    .await
}

/// `GET /api/auth/oauth/google/callback` — exchange the code and open a session.
pub async fn google_login_callback(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppQuery(q): AppQuery<OAuthCallbackQuery>,
) -> Result<Response, ApiError> {
    let OAuthCallbackQuery {
        code, state, error, ..
    } = q;
    // Validate and consume the single-use state before any network I/O.
    let (oauth, allow_registration) =
        consume_social_state(&s, &headers, state, GOOGLE_LOGIN_STATE, "Google").await?;

    if error.is_some() {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("google_failed")).into_response(),
        );
    }

    let Some((client_id, client_secret)) = oauth.credentials(&crate::oauth::GOOGLE_LOGIN) else {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("google_not_configured"))
                .into_response(),
        );
    };

    let code = code.unwrap_or_default();
    if code.trim().is_empty() {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("google_failed")).into_response(),
        );
    }

    let redirect_uri = oauth_callback_url(&oauth.public_url, "google");
    let token_json: Value = match oauth
        .http()
        .post(crate::oauth::GOOGLE_LOGIN.token_url)
        .form(&[
            ("code", code.as_str()),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "Google token exchange failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "Google token exchange request failed");
            Value::Null
        }
    };
    let access_token = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if access_token.is_empty() {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("google_failed")).into_response(),
        );
    }

    let user_json: Value = match oauth
        .http()
        .get("https://openidconnect.googleapis.com/v1/userinfo")
        .bearer_auth(access_token)
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "Google userinfo request failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "Google userinfo request failed");
            Value::Null
        }
    };

    let email = user_json
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let verified = user_json
        .get("email_verified")
        .map(|value| {
            value.as_bool().unwrap_or_else(|| {
                value
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("true"))
            })
        })
        .unwrap_or(false);
    if email.is_empty() || !email.contains('@') || !verified {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("google_email_unverified"))
                .into_response(),
        );
    }

    let preferred_name = user_json
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    finish_social_login(
        &s,
        &oauth.frontend_url,
        allow_registration,
        &email,
        &preferred_name,
        "Google",
    )
    .await
}

/// `GET /api/auth/oauth/github/callback` — exchange the code and open a session.
pub async fn github_login_callback(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppQuery(q): AppQuery<OAuthCallbackQuery>,
) -> Result<Response, ApiError> {
    let OAuthCallbackQuery {
        code, state, error, ..
    } = q;
    // Validate and consume the single-use state before any network I/O.
    let (oauth, allow_registration) =
        consume_social_state(&s, &headers, state, GITHUB_LOGIN_STATE, "GitHub").await?;

    if error.is_some() {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("github_failed")).into_response(),
        );
    }

    let Some((client_id, client_secret)) = oauth.credentials(&crate::oauth::GITHUB_LOGIN) else {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("github_not_configured"))
                .into_response(),
        );
    };

    let code = code.unwrap_or_default();
    if code.trim().is_empty() {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("github_failed")).into_response(),
        );
    }

    let redirect_uri = oauth_callback_url(&oauth.public_url, "github");
    let token_json: Value = match oauth
        .http()
        .post(crate::oauth::GITHUB_LOGIN.token_url)
        .header(header::ACCEPT, "application/json")
        .form(&[
            ("code", code.as_str()),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
        ])
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "GitHub token exchange failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "GitHub token exchange request failed");
            Value::Null
        }
    };
    let access_token = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if access_token.is_empty() {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("github_failed")).into_response(),
        );
    }

    let user_json: Value = match oauth
        .http()
        .get("https://api.github.com/user")
        .header(header::ACCEPT, "application/vnd.github+json")
        .header(header::USER_AGENT, "huuk-login")
        .bearer_auth(access_token)
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "GitHub user request failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "GitHub user request failed");
            Value::Null
        }
    };

    let emails_json: Value = match oauth
        .http()
        .get("https://api.github.com/user/emails")
        .header(header::ACCEPT, "application/vnd.github+json")
        .header(header::USER_AGENT, "huuk-login")
        .bearer_auth(access_token)
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "GitHub emails request failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "GitHub emails request failed");
            Value::Null
        }
    };

    let Some(emails) = emails_json.as_array() else {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("github_failed")).into_response(),
        );
    };
    let email = emails
        .iter()
        .find(|entry| {
            entry.get("primary").and_then(Value::as_bool) == Some(true)
                && entry.get("verified").and_then(Value::as_bool) == Some(true)
        })
        .or_else(|| {
            emails
                .iter()
                .find(|entry| entry.get("verified").and_then(Value::as_bool) == Some(true))
        })
        .and_then(|entry| entry.get("email").and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Ok(
            oauth_login_redirect(&oauth.frontend_url, Some("github_email_unverified"))
                .into_response(),
        );
    }

    let preferred_name = user_json
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .or_else(|| user_json.get("login").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();

    finish_social_login(
        &s,
        &oauth.frontend_url,
        allow_registration,
        &email,
        &preferred_name,
        "GitHub",
    )
    .await
}

// ---- Teenueng Auth (OIDC) ----

const OIDC_STATE_COOKIE: &str = "cp_oidc_state";
const OIDC_ID_COOKIE: &str = "cp_oidc_id";
/// Leftover lockout cookie from older deploys. `/start` always clears it so
/// Try again can begin a fresh attempt.
const OIDC_FAILED_COOKIE: &str = "cp_oidc_failed";
pub(crate) const OIDC_STATE_LABEL: &str = "teenueng-login";
/// Login pages (password + 2FA) routinely take longer than a social-connect
/// popup, so OIDC pending states last 30 minutes. Still single-use.
pub(crate) const OIDC_STATE_TTL_MIN: i64 = 30;
const OIDC_STATE_MAX_AGE_SECS: i64 = OIDC_STATE_TTL_MIN * 60;
const OIDC_MAX_PENDING_STATES: usize = 8;
const OIDC_ID_MAX_AGE_SECS: i64 = crate::store::SESSION_TTL_DAYS * 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OidcFail {
    MissingState,
    StateMismatch,
    StateUnknown,
    StateExpired,
    ProviderDenied,
    MissingCode,
    NotConfigured,
    TokenExchange,
    Userinfo,
    EmailUnverified,
}

impl OidcFail {
    fn code(self) -> &'static str {
        match self {
            Self::MissingState => "teueneng_missing_state",
            Self::StateMismatch => "teueneng_state_mismatch",
            Self::StateUnknown => "teueneng_state_unknown",
            Self::StateExpired => "teueneng_state_expired",
            Self::ProviderDenied => "teueneng_provider_denied",
            Self::MissingCode => "teueneng_missing_code",
            Self::NotConfigured => "teueneng_not_configured",
            Self::TokenExchange => "teueneng_token_exchange",
            Self::Userinfo => "teueneng_userinfo",
            Self::EmailUnverified => "teueneng_email_unverified",
        }
    }

    fn log_reason(self) -> &'static str {
        match self {
            Self::MissingState => "missing_state",
            Self::StateMismatch => "state_mismatch",
            Self::StateUnknown => "state_unknown",
            Self::StateExpired => "state_expired",
            Self::ProviderDenied => "provider_denied",
            Self::MissingCode => "missing_code",
            Self::NotConfigured => "not_configured",
            Self::TokenExchange => "token_exchange",
            Self::Userinfo => "userinfo",
            Self::EmailUnverified => "email_unverified",
        }
    }
}

#[derive(Debug, Clone)]
struct OidcSettings {
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    authorize_url: String,
    token_url: String,
    userinfo_url: String,
    end_session_url: String,
}

/// Whether the Teenueng SSO client is configured. The root redirect must not
/// run when it is not: doing so sends every anonymous browser to an error page
/// (and, with the hash-router SPA, back into the redirect in a loop).
pub(crate) fn teueneng_configured() -> bool {
    oidc_settings().is_some()
}

fn oidc_settings() -> Option<OidcSettings> {
    let issuer = std::env::var("TEENUENG_OIDC_ISSUER")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://auth.teenueng.com".to_string());
    let client_id = std::env::var("TEENUENG_OIDC_CLIENT_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())?;
    let client_secret = std::env::var("TEENUENG_OIDC_CLIENT_SECRET")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())?;
    let public_url = std::env::var("PUBLIC_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://huuk.teenueng.com".to_string());
    let redirect_uri = std::env::var("TEENUENG_OIDC_REDIRECT_URI")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("{public_url}/api/auth/oidc/callback"));
    Some(OidcSettings {
        client_id,
        client_secret,
        redirect_uri,
        authorize_url: format!("{issuer}/oauth/v2/authorize"),
        token_url: format!("{issuer}/oauth/v2/token"),
        userinfo_url: format!("{issuer}/oidc/v1/userinfo"),
        end_session_url: format!("{issuer}/oidc/v1/end_session"),
    })
}

fn oidc_state_cookie(states: &str, max_age_secs: i64) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((OIDC_STATE_COOKIE, states.to_string()))
        .path("/api/auth/oidc")
        .http_only(true)
        .secure(cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::seconds(max_age_secs))
        .build()
        .to_string()
}

fn oidc_cookie_states(headers: &HeaderMap) -> Vec<String> {
    cookie_value(headers, OIDC_STATE_COOKIE)
        .unwrap_or("")
        .split('.')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn oidc_join_states(states: &[String]) -> String {
    states.join(".")
}

fn oidc_append_state(headers: &HeaderMap, state: &str) -> String {
    let mut states = oidc_cookie_states(headers);
    states.retain(|existing| existing != state);
    states.push(state.to_string());
    if states.len() > OIDC_MAX_PENDING_STATES {
        let drop = states.len() - OIDC_MAX_PENDING_STATES;
        states.drain(0..drop);
    }
    oidc_join_states(&states)
}

fn oidc_remove_state(headers: &HeaderMap, state: &str) -> String {
    let mut states = oidc_cookie_states(headers);
    states.retain(|existing| existing != state);
    oidc_join_states(&states)
}

fn oidc_failed_cookie(max_age_secs: i64) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((OIDC_FAILED_COOKIE, "1"))
        .path("/")
        .http_only(true)
        .secure(cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::seconds(max_age_secs))
        .build()
        .to_string()
}

fn oidc_failure_page(status: StatusCode, message: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Teenueng sign-in</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:10vh auto;padding:1.5rem;line-height:1.5\">\
         <h1 style=\"font-size:1.25rem\">Teenueng sign-in failed</h1>\
         <p>{message}</p>\
         <p><a href=\"/?local=1\">Use local sign-in</a> · <a href=\"/api/auth/oidc/reset\">Try again</a></p>\
         </body></html>"
    );
    (status, Html(html)).into_response()
}

fn oidc_id_cookie(id_token: &str, max_age_secs: i64) -> String {
    use axum_extra::extract::cookie::{Cookie, SameSite};
    Cookie::build((OIDC_ID_COOKIE, id_token.to_string()))
        .path("/api/auth/oidc")
        .http_only(true)
        .secure(cookie_secure())
        .same_site(SameSite::Lax)
        .max_age(time::Duration::seconds(max_age_secs))
        .build()
        .to_string()
}

async fn consume_oidc_state(
    s: &AppState,
    headers: &HeaderMap,
    state: Option<&str>,
) -> Result<(), OidcFail> {
    let Some(state) = state.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(OidcFail::MissingState);
    };
    // CSRF: the callback state must be one this browser started. Parallel tabs
    // keep several pending values in the same cookie so a second `/start`
    // cannot invalidate the first.
    if !oidc_cookie_states(headers)
        .iter()
        .any(|pending| pending == state)
    {
        return Err(OidcFail::StateMismatch);
    }
    let mut store = s.write().await;
    let Some(entry) = store.oauth_states.get(state).cloned() else {
        store.prune_ephemeral();
        return Err(OidcFail::StateUnknown);
    };
    if entry.platform != OIDC_STATE_LABEL {
        return Err(OidcFail::StateMismatch);
    }
    if Utc::now() - entry.created > chrono::Duration::minutes(OIDC_STATE_TTL_MIN) {
        store.oauth_states.remove(state);
        store.prune_ephemeral();
        return Err(OidcFail::StateExpired);
    }
    store.oauth_states.remove(state);
    store.prune_ephemeral();
    Ok(())
}

fn oidc_error_redirect(frontend_url: &str, fail: OidcFail, remaining_states: &str) -> Response {
    tracing::warn!(reason = fail.log_reason(), "Teenueng SSO failed");
    // `local=1` tells the SSO root middleware not to bounce the browser back
    // into `/start`, so a failed login can never become an infinite loop.
    // The lockout cookie is cleared: Try again must start a fresh attempt.
    // Query stays on the path so the root SSO middleware sees `local=1` and
    // does not bounce back into `/start`. The hash query is what the SPA
    // router actually reads.
    let mut response = Redirect::temporary(&format!(
        "{}/?local=1&auth_error={}#/?local=1&auth_error={}",
        frontend_url.trim_end_matches('/'),
        fail.code(),
        fail.code()
    ))
    .into_response();
    let state_cookie = if remaining_states.is_empty() {
        oidc_state_cookie("", 0)
    } else {
        oidc_state_cookie(remaining_states, OIDC_STATE_MAX_AGE_SECS)
    };
    for cookie in [state_cookie, oidc_failed_cookie(0)] {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// `GET /api/auth/oidc/status` — whether the Teenueng button should show.
pub async fn teueneng_login_status() -> Json<Value> {
    Json(json!({ "configured": oidc_settings().is_some() }))
}

/// `GET /api/auth/oidc/reset` — clear the failure circuit breaker so the user
/// can start a fresh SSO attempt (linked from the error page).
pub async fn teueneng_login_reset(State(s): State<AppState>) -> Response {
    let frontend_url = {
        let store = s.read().await;
        store.oauth.frontend_url.clone()
    };
    let target = format!("{}/", frontend_url.trim_end_matches('/'));
    let mut response = Redirect::temporary(&target).into_response();
    if let Ok(value) = HeaderValue::from_str(&oidc_failed_cookie(0)) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// `GET /api/auth/oidc/start` — start the Zitadel authorization-code flow.
/// Always begins a fresh attempt: leftover lockout cookies are cleared, and a
/// second tab or prefetch appends another pending state instead of replacing
/// the first.
pub async fn teueneng_login_start(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let frontend_url = {
        let store = s.read().await;
        store.oauth.frontend_url.clone()
    };
    let Some(settings) = oidc_settings() else {
        return oidc_failure_page(
            StatusCode::SERVICE_UNAVAILABLE,
            "Teenueng SSO is not configured on this deployment. Ask the operator to set TEENUENG_OIDC_* (or use local sign-in).",
        );
    };

    let state = format!("st-{}", random_hex(16));
    {
        let mut store = s.write().await;
        store.prune_ephemeral();
        store.oauth_states.insert(
            state.clone(),
            crate::oauth::OAuthState::new(OIDC_STATE_LABEL, ""),
        );
    }

    let Ok(mut url) = Url::parse(&settings.authorize_url) else {
        return oidc_error_redirect(&frontend_url, OidcFail::NotConfigured, "");
    };
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &settings.client_id);
        q.append_pair("redirect_uri", &settings.redirect_uri);
        q.append_pair("response_type", "code");
        q.append_pair("scope", "openid profile email");
        q.append_pair("state", &state);
    }
    let mut response = Redirect::temporary(url.as_str()).into_response();
    let cookie_states = oidc_append_state(&headers, &state);
    if let Ok(cookie) =
        HeaderValue::from_str(&oidc_state_cookie(&cookie_states, OIDC_STATE_MAX_AGE_SECS))
    {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    if let Ok(cookie) = HeaderValue::from_str(&oidc_failed_cookie(0)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

/// `GET /api/auth/oidc/callback` — exchange the Zitadel code and open a session.
pub async fn teueneng_login_callback(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppQuery(q): AppQuery<OAuthCallbackQuery>,
) -> Result<Response, ApiError> {
    let frontend_url = {
        let store = s.read().await;
        store.oauth.frontend_url.clone()
    };
    let remaining_after = q
        .state
        .as_deref()
        .map(|state| oidc_remove_state(&headers, state))
        .unwrap_or_else(|| oidc_join_states(&oidc_cookie_states(&headers)));
    if let Err(fail) = consume_oidc_state(&s, &headers, q.state.as_deref()).await {
        return Ok(oidc_error_redirect(&frontend_url, fail, &remaining_after));
    }
    if q.error.is_some() {
        return Ok(oidc_error_redirect(
            &frontend_url,
            OidcFail::ProviderDenied,
            &remaining_after,
        ));
    }
    let Some(settings) = oidc_settings() else {
        return Ok(oidc_error_redirect(
            &frontend_url,
            OidcFail::NotConfigured,
            &remaining_after,
        ));
    };
    let code = q.code.clone().unwrap_or_default();
    if code.trim().is_empty() {
        return Ok(oidc_error_redirect(
            &frontend_url,
            OidcFail::MissingCode,
            &remaining_after,
        ));
    }

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|_| ApiError::internal("cannot create OIDC HTTP client"))?;
    let token_json: Value = match http
        .post(&settings.token_url)
        .basic_auth(&settings.client_id, Some(&settings.client_secret))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", settings.redirect_uri.as_str()),
        ])
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "Teenueng token exchange failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "Teenueng token exchange request failed");
            Value::Null
        }
    };
    let access_token = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if access_token.is_empty() {
        return Ok(oidc_error_redirect(
            &frontend_url,
            OidcFail::TokenExchange,
            &remaining_after,
        ));
    }
    let id_token = token_json
        .get("id_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let user_json: Value = match http
        .get(&settings.userinfo_url)
        .bearer_auth(access_token)
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => res.json().await.unwrap_or(Value::Null),
        Ok(res) => {
            tracing::warn!(status = %res.status(), "Teenueng userinfo request failed");
            Value::Null
        }
        Err(error) => {
            tracing::warn!(%error, "Teenueng userinfo request failed");
            Value::Null
        }
    };
    let email = user_json
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let verified = user_json
        .get("email_verified")
        .map(|value| {
            value.as_bool().unwrap_or_else(|| {
                value
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("true"))
            })
        })
        .unwrap_or(false);
    if user_json.is_null() {
        return Ok(oidc_error_redirect(
            &frontend_url,
            OidcFail::Userinfo,
            &remaining_after,
        ));
    }
    if email.is_empty() || !email.contains('@') || !verified {
        return Ok(oidc_error_redirect(
            &frontend_url,
            OidcFail::EmailUnverified,
            &remaining_after,
        ));
    }
    let preferred_name = user_json
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let allow_registration = {
        let store = s.read().await;
        store.allow_registration
    };
    let mut response = finish_social_login(
        &s,
        &frontend_url,
        allow_registration,
        &email,
        &preferred_name,
        "Teenueng",
    )
    .await?;
    let remaining = q
        .state
        .as_deref()
        .map(|state| oidc_remove_state(&headers, state))
        .unwrap_or_default();
    let state_cookie = if remaining.is_empty() {
        oidc_state_cookie("", 0)
    } else {
        oidc_state_cookie(&remaining, OIDC_STATE_MAX_AGE_SECS)
    };
    for cookie in [state_cookie, oidc_failed_cookie(0)] {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    if !id_token.is_empty() {
        if let Ok(cookie) = HeaderValue::from_str(&oidc_id_cookie(&id_token, OIDC_ID_MAX_AGE_SECS))
        {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
    }
    Ok(response)
}

/// `GET /api/auth/oidc/logout` — clear the local session and end the Zitadel
/// SSO session (RP-initiated logout), then return to the local fallback page.
pub async fn teueneng_logout(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let frontend_url = {
        let store = s.read().await;
        store.oauth.frontend_url.clone()
    };
    let id_token = cookie_value(&headers, OIDC_ID_COOKIE).map(ToString::to_string);
    if let Some(token) = cookie_token(&headers) {
        s.write().await.revoke_session(token);
    }

    let settings = oidc_settings();
    let login_url = format!("{}/", frontend_url.trim_end_matches('/'));
    let mut response = match (id_token.as_deref(), settings.as_ref()) {
        (Some(id_token), Some(settings)) if !id_token.is_empty() => {
            // A malformed issuer must not panic the handler; fall back to the
            // local page if the IdP end-session URL cannot be parsed.
            match Url::parse(&settings.end_session_url) {
                Ok(mut url) => {
                    if url.path() == "/oidc/v1/end_session" {
                        let mut q = url.query_pairs_mut();
                        q.append_pair("id_token_hint", id_token);
                        q.append_pair("client_id", &settings.client_id);
                        q.append_pair("post_logout_redirect_uri", &login_url);
                    }
                    Redirect::temporary(url.as_str()).into_response()
                }
                Err(_) => Redirect::to(&login_url).into_response(),
            }
        }
        _ => Redirect::to(&login_url).into_response(),
    };
    for cookie in [
        session_cookie("", 0),
        oidc_id_cookie("", 0),
        oidc_state_cookie("", 0),
        oidc_failed_cookie(0),
    ] {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// Slides the session behind `POST /api/auth/refresh`: the presented token is
/// revoked, a fresh one is opened for the same account, and the browser gets a
/// re-issued HttpOnly cookie. Bearer clients get the new token in the JSON
/// body (they hold no cookie). The SPA calls this at most once per burst of
/// 401s (single-flight) instead of logging the user out mid-session.
pub async fn refresh(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let via_bearer = bearer_token(&headers).is_some();
    let mut store = s.write().await;
    let old = request_token(&headers)
        .ok_or_else(|| ApiError::unauthorized("missing session token"))?
        .to_string();
    let email = require_session(&mut store, &headers)?;
    store.revoke_session(&old);
    let token = store.open_session(&email);
    tracing::info!(email = %email, "session refreshed");
    let mut body = json!({ "ok": true, "user": user_json(&store, &email) });
    if via_bearer {
        body["token"] = json!(token);
    }
    Ok(json_with_cookie(
        body,
        session_cookie(&token, SESSION_MAX_AGE_SECS),
    ))
}

pub async fn me(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    let email = require_session(&mut store, &headers)?;
    let user = user_json(&store, &email).ok_or_else(|| ApiError::unauthorized("invalid token"))?;
    Ok(Json(json!({ "user": user })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanBody {
    pub plan: String,
}

/// Selects the SaaS package for the signed-in account (free/pro/business).
/// Choosing the free plan is part of self-serve signup, so any signed-in
/// account may select it. Paid plans still require `users.manage` until a
/// billing integration can verify payment.
pub async fn set_plan(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<PlanBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let plan = body.plan.trim().to_lowercase();
    const PLANS: [&str; 7] = [
        "free",
        "starter",
        "growth",
        "agency",
        "pro",
        "business",
        "enterprise",
    ];
    if !PLANS.contains(&plan.as_str()) {
        return Err(ApiError::bad_request("unknown plan"));
    }
    let mut store = s.write().await;
    let email = if plan == "free" {
        require_session(&mut store, &headers)?
    } else {
        match require_perm(&mut store, &headers, "users.manage")? {
            Some(email) => email,
            None => require_session(&mut store, &headers)?,
        }
    };
    if let Some(account) = store.accounts.get_mut(&email) {
        account.plan = plan.clone();
    }
    let user = user_json(&store, &email).ok_or_else(|| ApiError::unauthorized("invalid token"))?;
    tracing::info!(email = %email, plan = %plan, "plan selected");
    Ok(Json(json!({ "user": user })))
}

pub async fn logout(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let mut store = s.write().await;
    let token = request_token(&headers)
        .ok_or_else(|| ApiError::unauthorized("missing session token"))?
        .to_string();
    require_session(&mut store, &headers)?;
    store.revoke_session(&token);
    // Clearing the cookie keeps the browser from replaying the dead token.
    Ok(json_with_cookie(
        json!({ "ok": true }),
        session_cookie("", 0),
    ))
}

/// Revokes every session of the caller's account, including the current one.
pub async fn logout_all(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let mut store = s.write().await;
    let email = require_session(&mut store, &headers)?;
    store.sessions.retain(|_, session| session.email != email);
    Ok(json_with_cookie(
        json!({ "ok": true }),
        session_cookie("", 0),
    ))
}

/// Lists registered accounts for the Setup screen (no hashes, ever).
pub async fn list_accounts(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "users.manage")?;
    let accounts: Vec<(String, String, String)> = store
        .accounts
        .values()
        .map(|a| (a.email.clone(), a.name.clone(), a.username.clone()))
        .collect();
    let mut rows: Vec<serde_json::Value> = accounts
        .into_iter()
        .map(|(email, name, username)| {
            let sessions = store.live_session_count(&email);
            json!({ "name": name, "username": username, "email": email, "sessions": sessions })
        })
        .collect();
    rows.sort_by(|a, b| {
        let key = |row: &serde_json::Value| {
            (
                row["name"].as_str().unwrap_or_default().to_lowercase(),
                row["username"].as_str().unwrap_or_default().to_lowercase(),
            )
        };
        key(a).cmp(&key(b))
    });
    Ok(Json(json!(rows)))
}

/// Deletes an account and revokes all of its sessions. The matching directory
/// entry and any post locks are cleared so the name cannot be reclaimed.
pub async fn delete_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(email): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    let caller = require_perm(&mut store, &headers, "users.manage")?;
    let email = email.trim().to_lowercase();
    if caller.as_deref() == Some(email.as_str()) {
        return Err(ApiError::bad_request("cannot delete your own account"));
    }
    let Some(account) = store.accounts.get(&email).cloned() else {
        return Err(ApiError::not_found("account not found"));
    };
    if store.setup.auth_required {
        let is_admin = role_has(
            &store.setup,
            &store.role_for_account(&email),
            "users.manage",
        );
        let admin_accounts = store
            .accounts
            .values()
            .filter(|candidate| {
                role_has(
                    &store.setup,
                    &store.role_for_account(&candidate.email),
                    "users.manage",
                )
            })
            .count();
        if is_admin && admin_accounts <= 1 {
            return Err(ApiError::bad_request(
                "cannot delete the last administrator account",
            ));
        }
    }
    // Workspace grants must not outlive the account: a later account that
    // reuses the same email (registration, social login) would otherwise
    // inherit ownership/membership. Transfer owned workspaces to another
    // member, else the acting admin, else an unreachable tombstone that the
    // operator token can still manage.
    let fallback_owner = caller
        .clone()
        .filter(|candidate| !candidate.eq_ignore_ascii_case(&email))
        .or_else(|| {
            let mut admins: Vec<String> = store
                .accounts
                .values()
                .filter(|candidate| !candidate.email.eq_ignore_ascii_case(&email))
                .filter(|candidate| {
                    role_has(
                        &store.setup,
                        &store.role_for_account(&candidate.email),
                        "users.manage",
                    )
                })
                .map(|candidate| candidate.email.clone())
                .collect();
            admins.sort();
            admins.into_iter().next()
        });
    for workspace in &mut store.workspaces {
        workspace
            .members
            .retain(|member| !member.eq_ignore_ascii_case(&email));
        if workspace.owner.eq_ignore_ascii_case(&email) {
            workspace.owner = workspace
                .members
                .first()
                .cloned()
                .or_else(|| fallback_owner.clone())
                .unwrap_or_else(|| format!("deleted+{}@huuk.invalid", crate::store::random_hex(4)));
        }
    }
    store.accounts.remove(&email);
    store.sessions.retain(|_, session| session.email != email);
    store.setup.users.retain(|user| {
        if account.username.is_empty() {
            !(user.username.is_none() && user.name.eq_ignore_ascii_case(&account.name))
        } else {
            !user
                .username
                .as_deref()
                .is_some_and(|handle| handle.eq_ignore_ascii_case(&account.username))
        }
    });
    for post in store.posts.iter_mut() {
        let key_matches = post
            .locked_by_key
            .as_deref()
            .is_some_and(|key| key.eq_ignore_ascii_case(&email));
        let name_matches = post
            .locked_by
            .as_deref()
            .is_some_and(|holder| holder.eq_ignore_ascii_case(&account.name));
        if key_matches || name_matches {
            post.locked_by = None;
            post.locked_by_key = None;
        }
    }
    tracing::info!(email = %email, "account deleted");
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/auth/accounts/{email}/reset-password` — admin-issued temporary
/// password. The operator shares it with the user; all existing sessions for
/// that account are revoked. Self-service reset needs an email provider, so
/// this is the pilot-safe recovery path.
pub async fn reset_account_password(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(email): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let email = email.trim().to_lowercase();
    let caller = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "users.manage")?
    };
    if caller.as_deref() == Some(email.as_str()) {
        return Err(ApiError::bad_request(
            "use the change-password form for your own account",
        ));
    }
    {
        let store = s.read().await;
        if !store.accounts.contains_key(&email) {
            return Err(ApiError::not_found("account not found"));
        }
        let target_permissions = role_permissions(&store, &store.role_for_account(&email));
        ensure_can_grant(&store, caller.as_deref(), &target_permissions)?;
    }

    let password = format!("cp-{}", random_hex(6));
    let password_for_hash = password.clone();
    let password_hash = tokio::task::spawn_blocking(move || hash_password(&password_for_hash))
        .await
        .map_err(|_| ApiError::internal("password hashing failed"))?;

    let mut store = s.write().await;
    let Some(account) = store.accounts.get_mut(&email) else {
        return Err(ApiError::not_found("account not found"));
    };
    account.password_hash = password_hash;
    store.sessions.retain(|_, session| session.email != email);
    tracing::info!(email = %email, "account password reset by admin");
    Ok(Json(json!({
        "ok": true,
        "temporaryPassword": password,
    })))
}

/// Updates the caller's own display name. Needs a live session (even in demo
/// mode) but no permission — everyone can edit their own profile. Display
/// names may repeat; the username stays the identity. The directory entry is
/// matched by username so a duplicate name can never steal another role.
pub async fn update_profile(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<UpdateProfileBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    let email = require_session(&mut store, &headers)?;
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    validate_len("name", &name, MAX_TEXT)?;
    let username = store
        .accounts
        .get(&email)
        .map(|account| account.username.clone())
        .unwrap_or_default();
    let old_name = {
        let account = store
            .accounts
            .get_mut(&email)
            .ok_or_else(|| ApiError::unauthorized("invalid token"))?;
        let old = account.name.clone();
        account.name = name.clone();
        old
    };
    if old_name != name {
        if let Some(user) = store.setup.users.iter_mut().find(|user| {
            !username.is_empty()
                && user
                    .username
                    .as_deref()
                    .is_some_and(|handle| handle.eq_ignore_ascii_case(&username))
        }) {
            user.name = name.clone();
        }
        for post in store.posts.iter_mut() {
            if post.locked_by.as_deref() == Some(old_name.as_str()) {
                post.locked_by = Some(name.clone());
            }
        }
    }
    Ok(Json(json!({ "user": user_json(&store, &email) })))
}

pub async fn change_password(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<ChangePasswordBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_password("new password", &body.new_password)?;
    let (email, hash) = {
        let mut store = s.write().await;
        let email = require_session(&mut store, &headers)?;
        let account = store
            .accounts
            .get(&email)
            .ok_or_else(|| ApiError::unauthorized("invalid token"))?;
        (email, account.password_hash.clone())
    };

    let old_password = body.old_password;
    let new_password = body.new_password;
    let (verified, new_hash) = tokio::task::spawn_blocking(move || {
        (
            verify_password(&old_password, &hash),
            hash_password(&new_password),
        )
    })
    .await
    .map_err(|_| ApiError::internal("password hashing failed"))?;

    let mut store = s.write().await;
    if !verified {
        return Err(ApiError::unauthorized("old password is incorrect"));
    }
    let account = store
        .accounts
        .get_mut(&email)
        .ok_or_else(|| ApiError::unauthorized("invalid token"))?;
    account.password_hash = new_hash;
    let current = session_key(request_token(&headers).unwrap_or_default());
    store
        .sessions
        .retain(|key, session| key == &current || session.email != email);
    tracing::info!(email = %email, "password changed");
    Ok(Json(json!({ "ok": true })))
}

// ---- posts ----

pub async fn list_posts(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppQuery(q): AppQuery<MonthQuery>,
) -> Result<Json<Vec<Post>>, ApiError> {
    if let Some(month) = q.month {
        if !(1..=12).contains(&month) {
            // Return an empty list rather than leaking a 400 for a read filter.
            return Ok(Json(Vec::new()));
        }
    }
    if let Some(year) = q.year {
        if !(1970..=9999).contains(&year) {
            return Ok(Json(Vec::new()));
        }
    }
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    Ok(Json(
        store
            .posts
            .iter()
            .filter(|p| Store::scoped_workspace(&store.post_workspace, &p.id) == ws_id.as_str())
            .filter(|p| q.month.is_none_or(|month| p.month == month))
            .filter(|p| q.year.is_none_or(|year| p.year == year))
            .cloned()
            .collect(),
    ))
}

pub async fn add_post(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(mut post): AppJson<Post>,
) -> Result<Json<Post>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "posts.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    post.id = uid("p");
    post.locked_by = None;
    post.locked_by_key = None;
    // Old clients predate the year field and send 0 — assume the workspace year.
    if post.year == 0 {
        post.year = post
            .date
            .as_deref()
            .and_then(year_of_date)
            .unwrap_or(store.setup.year as u32);
    }
    validate_post(&post, &store.setup)?;
    store.posts.push(post.clone());
    store.post_workspace.insert(post.id.clone(), ws_id.clone());
    crate::pugu_sync::mark_dirty(
        &mut store,
        &ws_id,
        &crate::pugu_sync::post_huuk_id(&post.id),
    );
    Ok(Json(post))
}

pub async fn update_post(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(patch): AppJson<PostPatch>,
) -> Result<Json<Post>, ApiError> {
    let mut store = s.write().await;
    let actor_email = require_perm(&mut store, &headers, "posts.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.post_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("post not found"));
    }
    let actor_name = actor_email.as_ref().and_then(|e| account_name(&store, e));
    let setup = store.setup.clone();
    let post = store
        .posts
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::not_found("post not found"))?;
    if !lock_held_by(
        post,
        actor_email.as_deref(),
        actor_name.as_deref().or(patch.user.as_deref()),
    ) {
        let holder = post.locked_by.as_deref().unwrap_or("another user");
        return Err(ApiError::conflict(&format!("post is locked by {holder}")));
    }
    // Apply to a staged copy first: an invalid patch must not corrupt the row.
    let mut candidate = post.clone();
    let retargeted_date = matches!(&patch.date, Some(Some(_)));
    let explicit_year = patch.year.is_some();
    let explicit_month = patch.month.is_some();
    patch.apply(&mut candidate);
    // Retargeting the date without an explicit month/year moves the row along —
    // keep both in sync so the row never strands between filters.
    if retargeted_date {
        if let Some(parsed) = candidate
            .date
            .as_deref()
            .and_then(|value| chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        {
            use chrono::Datelike;
            if !explicit_year {
                candidate.year = parsed.year() as u32;
            }
            if !explicit_month {
                candidate.month = parsed.month();
            }
        }
    }
    validate_post(&candidate, &setup)?;
    *post = candidate;
    crate::pugu_sync::mark_dirty(&mut store, &ws_id, &crate::pugu_sync::post_huuk_id(&id));
    let post = store
        .posts
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::not_found("post not found"))?;
    Ok(Json(post.clone()))
}

/// `DELETE /api/posts/{id}` — removes a planned row. A row locked by someone
/// else cannot be deleted (same rule as editing).
pub async fn delete_post(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    let actor_email = require_perm(&mut store, &headers, "posts.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.post_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("post not found"));
    }
    let actor_name = actor_email.as_ref().and_then(|e| account_name(&store, e));
    let index = store
        .posts
        .iter()
        .position(|p| p.id == id)
        .ok_or_else(|| ApiError::not_found("post not found"))?;
    if !lock_held_by(
        &store.posts[index],
        actor_email.as_deref(),
        actor_name.as_deref(),
    ) {
        let holder = store.posts[index]
            .locked_by
            .as_deref()
            .unwrap_or("another user");
        return Err(ApiError::conflict(&format!("post is locked by {holder}")));
    }
    let archived =
        crate::pugu_sync::archived_row_for(&store, &ws_id, &crate::pugu_sync::post_huuk_id(&id));
    store.posts.remove(index);
    store.post_workspace.remove(&id);
    // Remove the post's imported metrics too; otherwise the performance views
    // keep returning rows for an id that no longer exists.
    store.metrics.retain(|metric| metric.post_id != id);
    store
        .metric_workspace
        .retain(|key, _| !key.starts_with(&format!("{id}:")));
    tracing::info!(post = %id, "post deleted");
    drop(store);
    if let Some(row) = archived {
        let state = s.clone();
        tokio::spawn(async move {
            crate::pugu_sync::archive_row(
                &state,
                &ws_id,
                &crate::pugu_sync::post_huuk_id(&id),
                row,
            )
            .await;
        });
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn lock_post(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<LockBody>,
) -> Result<Json<Post>, ApiError> {
    let mut store = s.write().await;
    let actor_email = require_perm(&mut store, &headers, "posts.lock")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.post_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("post not found"));
    }
    // With auth on the holder is the signed-in account; in demo mode the
    // wireframe keeps the client-supplied name. The account email is stored as
    // the authorization key so renaming the display name cannot steal a lock.
    let holder_key = actor_email.as_ref().map(|email| email.to_lowercase());
    let holder = match actor_email.as_deref() {
        Some(email) => {
            account_name(&store, email).ok_or_else(|| ApiError::unauthorized("invalid token"))?
        }
        None => body.user.trim().to_string(),
    };
    if holder.is_empty() {
        return Err(ApiError::bad_request("user is required to lock a row"));
    }
    validate_len("user", &holder, MAX_TEXT)?;
    let post = store
        .posts
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::not_found("post not found"))?;
    if !lock_held_by(post, holder_key.as_deref(), Some(&holder)) {
        let current = post.locked_by.as_deref().unwrap_or("another user");
        return Err(ApiError::conflict(&format!("post is locked by {current}")));
    }
    post.locked_by = Some(holder);
    post.locked_by_key = holder_key;
    Ok(Json(post.clone()))
}

pub async fn unlock_post(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<LockBody>,
) -> Result<Json<Post>, ApiError> {
    let mut store = s.write().await;
    let actor_email = require_perm(&mut store, &headers, "posts.lock")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.post_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("post not found"));
    }
    let holder = match actor_email.as_deref() {
        Some(email) => {
            account_name(&store, email).ok_or_else(|| ApiError::unauthorized("invalid token"))?
        }
        None => body.user.trim().to_string(),
    };
    if holder.is_empty() {
        return Err(ApiError::bad_request("user is required to unlock a row"));
    }
    let post = store
        .posts
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::not_found("post not found"))?;
    if !lock_held_by(post, actor_email.as_deref(), Some(&holder)) {
        let current = post.locked_by.as_deref().unwrap_or("another user");
        return Err(ApiError::conflict(&format!("post is locked by {current}")));
    }
    post.locked_by = None;
    post.locked_by_key = None;
    Ok(Json(post.clone()))
}

// ---- ideas ----

pub async fn list_ideas(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Idea>>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    Ok(Json(
        store
            .ideas
            .iter()
            .filter(|i| Store::scoped_workspace(&store.idea_workspace, &i.id) == ws_id.as_str())
            .cloned()
            .collect(),
    ))
}

pub async fn add_idea(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(mut idea): AppJson<Idea>,
) -> Result<Json<Idea>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "ideas.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    idea.topic = idea.topic.trim().to_string();
    if idea.topic.is_empty() {
        return Err(ApiError::bad_request("topic is required"));
    }
    validate_len("topic", &idea.topic, MAX_TEXT)?;
    validate_len("format", &idea.format, MAX_TEXT)?;
    validate_len("idea", &idea.idea, MAX_LONG_TEXT)?;
    validate_len("link", &idea.link, 2000)?;
    idea.id = uid("i");
    store.ideas.push(idea.clone());
    store.idea_workspace.insert(idea.id.clone(), ws_id);
    Ok(Json(idea))
}

pub async fn toggle_idea(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Idea>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "ideas.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.idea_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("idea not found"));
    }
    let idea = store
        .ideas
        .iter_mut()
        .find(|i| i.id == id)
        .ok_or_else(|| ApiError::not_found("idea not found"))?;
    idea.done = !idea.done;
    Ok(Json(idea.clone()))
}

pub async fn promote_idea(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppQuery(q): AppQuery<MonthQuery>,
) -> Result<Json<Post>, ApiError> {
    let month = q
        .month
        .ok_or_else(|| ApiError::bad_request("month is required"))?;
    validate_month(month)?;
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "ideas.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.idea_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("idea not found"));
    }
    // Omitted year = the workspace year, so old clients keep working.
    let year = q.year.unwrap_or(store.setup.year as u32);
    validate_year(year)?;
    let idea = store
        .ideas
        .iter()
        .find(|i| i.id == id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("idea not found"))?;
    if idea.done {
        return Err(ApiError::conflict(
            "this idea has already been promoted or completed",
        ));
    }
    let pillar = store
        .setup
        .pillars
        .first()
        .cloned()
        .unwrap_or_else(|| "Pillar I".into());
    let goal = store.setup.goals.first().cloned().unwrap_or_default();
    let group = store
        .hashtags
        .iter()
        .find(|g| Store::scoped_workspace(&store.hashtag_workspace, &g.id) == ws_id.as_str())
        .map(|g| g.title.clone())
        .unwrap_or_default();
    let post = Post {
        id: uid("p"),
        month,
        year,
        topic: idea.topic.clone(),
        pillar,
        format: idea.format.clone(),
        goal,
        date: None,
        time: "09:00".into(),
        status: "Start".into(),
        hook: String::new(),
        caption: idea.idea.clone(),
        cta: String::new(),
        hashtag_group: group,
        hashtags: Vec::new(),
        image_url: idea.link.clone(),
        note: format!("promoted from {}", idea.id),
        done: false,
        platforms: Vec::new(),
        locked_by: None,
        locked_by_key: None,
    };
    validate_post(&post, &store.setup)?;
    if let Some(i) = store.ideas.iter_mut().find(|i| i.id == id) {
        i.done = true;
    }
    store.posts.push(post.clone());
    store.post_workspace.insert(post.id.clone(), ws_id.clone());
    crate::pugu_sync::mark_dirty(
        &mut store,
        &ws_id,
        &crate::pugu_sync::post_huuk_id(&post.id),
    );
    Ok(Json(post))
}

// ---- hashtag groups ----

const MAX_TAG_GROUPS: usize = 100;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagGroupBody {
    pub title: String,
}

/// `POST /api/tags` — creates a hashtag group for the active workspace.
pub async fn create_tag_group(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<TagGroupBody>,
) -> Result<Json<HashtagGroup>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "hashtags.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    let title = body.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    validate_len("title", &title, MAX_TEXT)?;
    let count = store
        .hashtags
        .iter()
        .filter(|group| Store::scoped_workspace(&store.hashtag_workspace, &group.id) == ws_id)
        .count();
    if count >= MAX_TAG_GROUPS {
        return Err(ApiError::bad_request(&format!(
            "at most {MAX_TAG_GROUPS} hashtag groups are allowed per workspace"
        )));
    }
    if store.hashtags.iter().any(|group| {
        Store::scoped_workspace(&store.hashtag_workspace, &group.id) == ws_id
            && group.title.eq_ignore_ascii_case(&title)
    }) {
        return Err(ApiError::conflict(
            "a hashtag group with that title already exists",
        ));
    }
    let group = HashtagGroup {
        id: uid("g"),
        title,
        tags: Vec::new(),
    };
    store.hashtags.push(group.clone());
    store.hashtag_workspace.insert(group.id.clone(), ws_id);
    Ok(Json(group))
}

/// `DELETE /api/tags/{id}` — removes a group (and its tags) from the workspace.
pub async fn delete_tag_group(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "hashtags.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.hashtag_workspace, &id) != ws_id {
        return Err(ApiError::not_found("hashtag group not found"));
    }
    let before = store.hashtags.len();
    store.hashtags.retain(|group| group.id != id);
    if store.hashtags.len() == before {
        return Err(ApiError::not_found("hashtag group not found"));
    }
    store.hashtag_workspace.remove(&id);
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn list_tags(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<HashtagGroup>>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    Ok(Json(
        store
            .hashtags
            .iter()
            .filter(|g| Store::scoped_workspace(&store.hashtag_workspace, &g.id) == ws_id.as_str())
            .cloned()
            .collect(),
    ))
}

pub async fn add_tag(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<AddTagBody>,
) -> Result<Json<HashtagGroup>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "hashtags.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.hashtag_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("hashtag group not found"));
    }
    let tag = body.tag.trim().trim_start_matches('#').to_string();
    validate_len("tag", &tag, MAX_LIST_ITEM)?;
    let group = store
        .hashtags
        .iter_mut()
        .find(|g| g.id == id)
        .ok_or_else(|| ApiError::not_found("hashtag group not found"))?;
    if !tag.is_empty() && !group.tags.contains(&tag) {
        group.tags.push(tag);
    }
    Ok(Json(group.clone()))
}

// ---- metrics ----

pub async fn list_metrics(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Metric>>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    Ok(Json(
        store
            .metrics
            .iter()
            .filter(|m| {
                let key = Store::metric_key(&m.post_id, &m.platform);
                Store::scoped_workspace(&store.metric_workspace, &key) == ws_id.as_str()
            })
            .cloned()
            .collect(),
    ))
}

/// Recomputes deterministic pseudo-metrics for every post scheduled in (`year`,
/// `month`) that targets `platform`, then upserts them into the metric table.
pub async fn import_metrics(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<ImportBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let platform = body.platform.trim().to_string();
    if platform.is_empty() {
        return Err(ApiError::bad_request("platform is required"));
    }
    validate_month(body.month)?;
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "metrics.import")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    // Omitted/0 year = the workspace year, so old clients keep working.
    let year = if body.year == 0 {
        store.setup.year as u32
    } else {
        body.year
    };
    validate_year(year)?;
    if !store.setup.platforms.is_empty() && !store.setup.platforms.iter().any(|p| p == &platform) {
        return Err(ApiError::bad_request(&format!(
            "unknown platform '{platform}'"
        )));
    }
    if !store.demo_mode {
        return Err(ApiError::bad_request(
            "live metric import is not available — Ads spend and ROAS come from the Meta insights refresh, not a synthetic import",
        ));
    }
    let fresh: Vec<Metric> = store
        .posts
        .iter()
        .filter(|p| Store::scoped_workspace(&store.post_workspace, &p.id) == ws_id.as_str())
        .filter(|p| p.month == body.month && p.year == year && p.platforms.contains(&platform))
        .map(|p| {
            // Same formula as the frontend mock, so both data sources agree.
            let hash: u64 = format!("{}{}", p.id, platform)
                .bytes()
                .fold(0u64, |h, b| (h + b as u64) % 100_000);
            let views = 1000 + (hash % 9000);
            Metric {
                post_id: p.id.clone(),
                platform: platform.clone(),
                likes: views / 12,
                views,
            }
        })
        .collect();
    for metric in &fresh {
        let key = Store::metric_key(&metric.post_id, &metric.platform);
        if let Some(row) = store
            .metrics
            .iter_mut()
            .find(|m| m.post_id == metric.post_id && m.platform == metric.platform)
        {
            *row = metric.clone();
        } else {
            store.metrics.push(metric.clone());
        }
        store.metric_workspace.insert(key, ws_id.clone());
    }
    // Batch write-back (#47): one Pugu upsert carrying every affected row, so
    // an import is a single request instead of one per metric. Infallible —
    // failures mark rows pending for the background loop, never the import.
    let huuk_ids: Vec<String> = fresh
        .iter()
        .map(|metric| crate::pugu_sync::post_huuk_id(&metric.post_id))
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    drop(store);
    let synced = crate::pugu_sync::flush_metrics(&s, &ws_id, &huuk_ids).await;
    Ok(Json(
        json!({ "imported": fresh.len(), "metrics": fresh, "puguSynced": synced }),
    ))
}

// ---- finance ----

pub async fn list_txns(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Txn>>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    Ok(Json(
        store
            .txns
            .iter()
            .filter(|t| Store::scoped_workspace(&store.txn_workspace, &t.id) == ws_id.as_str())
            .cloned()
            .collect(),
    ))
}

pub async fn add_txn(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(mut txn): AppJson<Txn>,
) -> Result<Json<Txn>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "finance.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if !txn.amount.is_finite() || txn.amount <= 0.0 || txn.amount > 1e12 {
        return Err(ApiError::bad_request("amount must be a positive number"));
    }
    if txn.kind != "IN" && txn.kind != "OUT" {
        return Err(ApiError::bad_request("kind must be IN or OUT"));
    }
    if txn.date.trim().is_empty() {
        return Err(ApiError::bad_request("date is required"));
    }
    validate_date("date", &txn.date)?;
    validate_len("category", &txn.category, MAX_TEXT)?;
    validate_len("sub", &txn.sub, MAX_TEXT)?;
    txn.id = uid("t");
    store.txns.push(txn.clone());
    store.txn_workspace.insert(txn.id.clone(), ws_id);
    Ok(Json(txn))
}

// ---- brand ----

pub async fn get_brand(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Brand>, ApiError> {
    let store = s.read().await;
    let authorized = has_read_access(&store, &headers);
    let requested = if authorized {
        headers.get("x-workspace-id").and_then(|v| v.to_str().ok())
    } else {
        None
    };
    let account = if authorized {
        current_account(&store, &headers)
    } else {
        None
    };
    let id = store
        .resolve_workspace_id(requested, account.as_deref())
        .ok_or_else(|| ApiError::bad_request("no workspace exists — create one first"))?;
    Ok(Json(
        store
            .workspace(&id)
            .map(|w| w.brand.clone())
            .unwrap_or_else(Brand::empty),
    ))
}

/// Logo slots on the Brand page (main, secondary, social).
const MAX_LOGO_SLOTS: usize = 3;
/// Moodboard images kept per brand.
const MAX_MOODBOARD_IMAGES: usize = 12;
/// Largest accepted brand image (matches the upload body limit below).
pub const BRAND_IMAGE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Pixel bounds for one brand image kind.
#[derive(Clone, Copy, Debug)]
struct ImageBounds {
    min: (u32, u32),
    max: (u32, u32),
}

/// Every brand image is capped at 500×500 px: enough for logos and moodboard
/// thumbnails, small enough that the kit stays light. The frontend shows the
/// same numbers (`src/images.ts`).
const BRAND_IMAGE_BOUNDS: ImageBounds = ImageBounds {
    min: (32, 32),
    max: (500, 500),
};

/// Brand card covers are cropped by the client to 16:9 or 9:16.
const COVER_IMAGE_BOUNDS: ImageBounds = ImageBounds {
    min: (640, 360),
    max: (1920, 1920),
};

/// Which bounds apply to an upload.
fn image_bounds(kind: &str) -> Option<ImageBounds> {
    match kind {
        "logo" | "moodboard" => Some(BRAND_IMAGE_BOUNDS),
        "cover" => Some(COVER_IMAGE_BOUNDS),
        _ => None,
    }
}

/// Reads pixel dimensions from the file header (PNG, JPEG, GIF, WebP) without
/// decoding the image. `None` = unrecognized/corrupt header.
pub fn image_dimensions(name: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase())?;
    match ext.as_str() {
        "png" if bytes.len() >= 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G']) => {
            let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
            let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
            Some((w, h))
        }
        "gif" if bytes.len() >= 10 && bytes.starts_with(b"GIF8") => {
            let w = u16::from_le_bytes(bytes[6..8].try_into().ok()?) as u32;
            let h = u16::from_le_bytes(bytes[8..10].try_into().ok()?) as u32;
            Some((w, h))
        }
        "jpg" | "jpeg" if bytes.len() >= 4 && bytes.starts_with(&[0xFF, 0xD8]) => {
            // Walk the marker segments to the frame header (SOF0..SOF15 minus
            // DHT/JPG/DAC) which carries the dimensions.
            let mut i = 2usize;
            while i + 9 < bytes.len() {
                if bytes[i] != 0xFF {
                    i += 1;
                    continue;
                }
                let marker = bytes[i + 1];
                if (0xC0..=0xCF).contains(&marker)
                    && marker != 0xC4
                    && marker != 0xC8
                    && marker != 0xCC
                {
                    let h = u16::from_be_bytes(bytes[i + 5..i + 7].try_into().ok()?) as u32;
                    let w = u16::from_be_bytes(bytes[i + 7..i + 9].try_into().ok()?) as u32;
                    return Some((w, h));
                }
                if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
                    i += 2;
                    continue;
                }
                let len = u16::from_be_bytes(bytes[i + 2..i + 4].try_into().ok()?) as usize;
                if len < 2 {
                    return None;
                }
                i += 2 + len;
            }
            None
        }
        "webp" if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" => {
            match &bytes[12..16] {
                b"VP8 " => {
                    let w = u16::from_le_bytes(bytes[26..28].try_into().ok()?) as u32 & 0x3FFF;
                    let h = u16::from_le_bytes(bytes[28..30].try_into().ok()?) as u32 & 0x3FFF;
                    Some((w, h))
                }
                b"VP8L" => {
                    let bits = u32::from_le_bytes(bytes[21..25].try_into().ok()?);
                    let w = (bits & 0x3FFF) + 1;
                    let h = ((bits >> 14) & 0x3FFF) + 1;
                    Some((w, h))
                }
                b"VP8X" => {
                    let w =
                        (bytes[24] as u32 | (bytes[25] as u32) << 8 | (bytes[26] as u32) << 16) + 1;
                    let h =
                        (bytes[27] as u32 | (bytes[28] as u32) << 8 | (bytes[29] as u32) << 16) + 1;
                    Some((w, h))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Enforces the kind's pixel bounds; `Err` carries a user-facing message.
fn check_image_bounds(kind: &str, width: u32, height: u32) -> Result<ImageBounds, ApiError> {
    let bounds = image_bounds(kind)
        .ok_or_else(|| ApiError::bad_request("kind must be logo, moodboard or cover"))?;
    if width < bounds.min.0 || height < bounds.min.1 {
        return Err(ApiError::bad_request(&format!(
            "{kind} images must be at least {}×{} px (got {width}×{height})",
            bounds.min.0, bounds.min.1
        )));
    }
    if width > bounds.max.0 || height > bounds.max.1 {
        return Err(ApiError::bad_request(&format!(
            "{kind} images must be at most {}×{} px (got {width}×{height})",
            bounds.max.0, bounds.max.1
        )));
    }
    Ok(bounds)
}

/// A brand image is either an uploaded file served by this API or an https URL.
fn validate_brand_image_url(url: &str) -> Result<(), ApiError> {
    if url.is_empty() {
        return Ok(());
    }
    if url.starts_with("/api/brand/images/") || url.starts_with("https://") {
        return Ok(());
    }
    Err(ApiError::bad_request(
        "brand images must be uploaded here or use an https URL",
    ))
}

/// Image kinds the brand kit accepts (raster only: no SVG, no scripts).
fn image_kind(name: &str, bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase())?;
    let png = bytes.starts_with(&[0x89, b'P', b'N', b'G']);
    let jpg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
    let gif = bytes.starts_with(b"GIF8");
    let webp = bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    match ext.as_str() {
        "png" if png => Some(("png", "image/png")),
        "jpg" | "jpeg" if jpg => Some(("jpg", "image/jpeg")),
        "gif" if gif => Some(("gif", "image/gif")),
        "webp" if webp => Some(("webp", "image/webp")),
        _ => None,
    }
}

fn image_slug(stem: &str) -> String {
    let slug: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "image".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

#[derive(Deserialize)]
pub struct ImageUploadBody {
    pub name: String,
    /// Base64 payload (no `data:` URL prefix).
    pub data: String,
    /// Which slot the image is for: `logo` or `moodboard` (both 32–500 px).
    pub kind: String,
}

async fn create_new_brand_image_file(
    dir: &std::path::Path,
    slug: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<String, ApiError> {
    use tokio::io::AsyncWriteExt;

    let mut n = 2;
    let mut file = format!("{slug}.{ext}");
    loop {
        let path = dir.join(&file);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(mut handle) => {
                if handle.write_all(bytes).await.is_err()
                    || handle.flush().await.is_err()
                    || handle.sync_all().await.is_err()
                {
                    drop(handle);
                    let _ = tokio::fs::remove_file(&path).await;
                    return Err(ApiError::internal("cannot store image"));
                }
                drop(handle);
                return Ok(file);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                file = format!("{slug}-{n}.{ext}");
                n += 1;
            }
            Err(_) => return Err(ApiError::internal("cannot store image")),
        }
    }
}

fn create_new_brand_font_file(
    dir: &std::path::Path,
    slug: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<String, ApiError> {
    use std::io::Write;

    let mut n = 2;
    let mut file = format!("{slug}.{ext}");
    loop {
        let path = dir.join(&file);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut handle) => {
                if handle.write_all(bytes).is_err() {
                    drop(handle);
                    let _ = std::fs::remove_file(&path);
                    return Err(ApiError::internal("cannot store font"));
                }
                return Ok(file);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                file = format!("{slug}-{n}.{ext}");
                n += 1;
            }
            Err(_) => return Err(ApiError::internal("cannot store font")),
        }
    }
}

/// `POST /api/brand/images` — uploads a logo/moodboard image and returns its
/// URL, which the caller then stores in the brand kit.
pub async fn upload_brand_image(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<ImageUploadBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use base64::Engine as _;

    let (r2, dir, workspace_id, db) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "brand.write")?;
        let workspace_id = active_workspace_id(&store, &headers)?;
        (
            store.r2.clone(),
            store.images_dir.clone(),
            workspace_id,
            store.db.clone(),
        )
    };
    if r2.is_none() && dir.is_none() {
        return Err(ApiError::bad_request(
            "image storage is disabled (DATA_FILE is empty and R2 is not configured)",
        ));
    }

    let name = body.name.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body.data.trim())
        .map_err(|_| ApiError::bad_request("invalid image payload"))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("image file is empty"));
    }
    if bytes.len() > BRAND_IMAGE_MAX_BYTES {
        return Err(ApiError::bad_request("image exceeds 4 MB"));
    }
    let Some((ext, mime)) = image_kind(name, &bytes) else {
        return Err(ApiError::bad_request(
            "unsupported image (use .png, .jpg, .webp or .gif)",
        ));
    };
    let kind = body.kind.trim().to_lowercase();
    let (width, height) = image_dimensions(name, &bytes)
        .ok_or_else(|| ApiError::bad_request("could not read the image dimensions"))?;
    check_image_bounds(&kind, width, height)?;

    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    let slug = image_slug(stem);
    let file;
    if let Some(r2) = r2 {
        // No atomic "create if absent" in S3: a random suffix avoids two
        // concurrent uploads choosing the same key and overwriting each other.
        let candidate = format!("{slug}-{}.{ext}", crate::store::random_hex(3));
        let key = crate::storage::image_key(&candidate);
        r2.put(&key, bytes.clone(), mime).await?;
        if let Some(db) = db {
            if let Err(error) = crate::repo::record_media_asset(
                &db,
                &workspace_id,
                &candidate,
                "image",
                &key,
                mime,
                bytes.len() as i64,
            )
            .await
            {
                tracing::warn!(%error, image = %candidate, "cannot record image media asset");
            }
        }
        file = candidate;
    } else {
        let dir = dir.expect("checked above");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|_| ApiError::internal("cannot create image storage"))?;
        file = create_new_brand_image_file(&dir, &slug, ext, &bytes).await?;
    }
    tracing::info!(image = %file, bytes = bytes.len(), width, height, kind = %kind, "brand image uploaded");
    Ok(Json(serde_json::json!({
        "url": format!("/api/brand/images/{file}"),
        "width": width,
        "height": height,
    })))
}

/// `DELETE /api/brand/images/{name}` — removes an uploaded image.
pub async fn delete_brand_image(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (r2, dir, db) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "brand.write")?;
        let workspace_id = active_workspace_id(&store, &headers)?;
        // Uploaded assets are stored in one global namespace. Do not let one
        // tenant delete an image another tenant's brand still references.
        let is_deployment_owner = match current_account(&store, &headers) {
            Some(email) => role_has(&store.setup, &store.role_for_account(&email), "setup.write"),
            None => true,
        };
        let suffix = format!("/api/brand/images/{name}");
        let used_by_other_workspace = store.workspaces.iter().any(|workspace| {
            workspace.id != workspace_id
                && workspace
                    .brand
                    .logos
                    .iter()
                    .chain(workspace.brand.moodboard.iter())
                    .chain(std::iter::once(&workspace.brand.cover_desktop))
                    .chain(std::iter::once(&workspace.brand.cover_mobile))
                    .any(|url| url.ends_with(&suffix))
        });
        if !is_deployment_owner && used_by_other_workspace {
            return Err(ApiError::forbidden(
                "this image is used by another workspace's brand",
            ));
        }
        (store.r2.clone(), store.images_dir.clone(), store.db.clone())
    };
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ApiError::bad_request("invalid image name"));
    }
    if let Some(r2) = r2 {
        let key = crate::storage::image_key(&name);
        let Some(bytes) = r2.get(&key).await? else {
            return Err(ApiError::not_found("image not found"));
        };
        if image_kind(&name, &bytes).is_none() {
            return Err(ApiError::not_found("image not found"));
        }
        r2.delete(&key).await?;
        if let Some(db) = db {
            if let Err(error) = crate::repo::delete_media_asset(&db, &key).await {
                tracing::warn!(%error, image = %name, "cannot delete image media asset");
            }
        }
    } else {
        let dir = dir.ok_or_else(|| ApiError::not_found("image not found"))?;
        let path = dir.join(&name);
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|_| ApiError::not_found("image not found"))?;
        if image_kind(&name, &bytes).is_none() {
            return Err(ApiError::not_found("image not found"));
        }
        tokio::fs::remove_file(&path)
            .await
            .map_err(|_| ApiError::internal("cannot delete image"))?;
    }
    // The object is gone; drop references so brands do not render a broken
    // image after the deletion.
    let suffix = format!("/api/brand/images/{name}");
    {
        let mut store = s.write().await;
        for workspace in &mut store.workspaces {
            workspace.brand.logos.retain(|url| !url.ends_with(&suffix));
            workspace
                .brand
                .moodboard
                .retain(|url| !url.ends_with(&suffix));
            if workspace.brand.cover_desktop.ends_with(&suffix) {
                workspace.brand.cover_desktop.clear();
            }
            if workspace.brand.cover_mobile.ends_with(&suffix) {
                workspace.brand.cover_mobile.clear();
            }
        }
    }
    tracing::info!(image = %name, "brand image deleted");
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Serves an uploaded brand image (public, immutable — safe to cache forever).
pub async fn brand_image_file(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    let (r2, dir) = {
        let store = s.read().await;
        (store.r2.clone(), store.images_dir.clone())
    };
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ApiError::not_found("image not found"));
    }
    let bytes = if let Some(r2) = r2 {
        r2.get(&crate::storage::image_key(&name))
            .await?
            .ok_or_else(|| ApiError::not_found("image not found"))?
    } else {
        let dir = dir.ok_or_else(|| ApiError::not_found("image not found"))?;
        tokio::fs::read(dir.join(&name))
            .await
            .map_err(|_| ApiError::not_found("image not found"))?
    };
    let Some((_ext, mime)) = image_kind(&name, &bytes) else {
        return Err(ApiError::not_found("image not found"));
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

pub async fn save_brand(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(patch): AppJson<BrandPatch>,
) -> Result<Json<Brand>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "brand.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    // Apply the patch to a copy and commit only after every field validates;
    // a 400 must never leave half the brand changed.
    let mut b = store
        .workspace(&ws_id)
        .ok_or_else(|| ApiError::not_found("workspace not found"))?
        .brand
        .clone();
    if let Some(v) = patch.channel {
        validate_len("channel", &v, MAX_TEXT)?;
        b.channel = v;
    }
    if let Some(v) = patch.positioning {
        validate_len("positioning", &v, MAX_TEXT)?;
        b.positioning = v;
    }
    if let Some(v) = patch.slogan {
        validate_len("slogan", &v, MAX_TEXT)?;
        b.slogan = v;
    }
    if let Some(v) = patch.audience {
        validate_len("audience", &v, MAX_TEXT)?;
        b.audience = v;
    }
    if let Some(v) = patch.voice {
        validate_len("voice", &v, MAX_TEXT)?;
        b.voice = v;
    }
    if let Some(v) = patch.dos {
        validate_list("do", &v)?;
        b.dos = v;
    }
    if let Some(v) = patch.donts {
        validate_list("don't", &v)?;
        b.donts = v;
    }
    if let Some(v) = patch.palette {
        validate_list("palette", &v)?;
        b.palette = v;
    }
    if let Some(v) = patch.fonts {
        validate_list("fonts", &v)?;
        b.fonts = v;
    }
    if let Some(v) = patch.logos {
        if v.len() > MAX_LOGO_SLOTS {
            return Err(ApiError::bad_request("too many logo slots (max 3)"));
        }
        for url in &v {
            validate_brand_image_url(url)?;
        }
        b.logos = v;
    }
    if let Some(v) = patch.moodboard {
        if v.len() > MAX_MOODBOARD_IMAGES {
            return Err(ApiError::bad_request("too many moodboard images (max 12)"));
        }
        for url in &v {
            validate_brand_image_url(url)?;
        }
        b.moodboard = v;
    }
    if let Some(v) = patch.cover_desktop {
        validate_brand_image_url(&v)?;
        b.cover_desktop = v;
    }
    if let Some(v) = patch.cover_mobile {
        validate_brand_image_url(&v)?;
        b.cover_mobile = v;
    }
    if let Some(v) = patch.radius {
        if v > 24 {
            return Err(ApiError::bad_request("corner radius is 0–24 px"));
        }
        b.radius = v;
    }
    if let Some(v) = patch.fill_opacity {
        if !(5..=100).contains(&v) {
            return Err(ApiError::bad_request("accent fill is 5–100%"));
        }
        b.fill_opacity = v;
    }
    if let Some(v) = patch.stroke_width {
        if v > 3 {
            return Err(ApiError::bad_request("stroke width is 0–3 px"));
        }
        b.stroke_width = v;
    }
    if let Some(v) = patch.shadow {
        let v = v.trim().to_lowercase();
        if !["none", "soft", "strong"].contains(&v.as_str()) {
            return Err(ApiError::bad_request("shadow is none, soft or strong"));
        }
        b.shadow = v;
    }
    if let Some(workspace) = store.workspace_mut(&ws_id) {
        workspace.brand = b.clone();
    }
    Ok(Json(b))
}

// ---- marketing campaigns ----

const CAMPAIGN_STATUSES: [&str; 4] = ["draft", "active", "paused", "completed"];
const CAMPAIGN_METRICS: [&str; 4] = ["views", "likes", "reach", "posts"];

fn parse_campaign_date(raw: Option<&str>) -> Result<Option<chrono::NaiveDate>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| ApiError::bad_request("dates must be YYYY-MM-DD"))
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let trimmed = value.trim().to_string();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    out
}

fn apply_campaign_patch(target: &mut Campaign, patch: CampaignPatch) {
    if let Some(v) = patch.name {
        target.name = v.trim().to_string();
    }
    if let Some(v) = patch.objective {
        target.objective = v.trim().to_string();
    }
    if let Some(v) = patch.status {
        target.status = v.trim().to_lowercase();
    }
    if let Some(v) = patch.start_date {
        target.start_date = v
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }
    if let Some(v) = patch.end_date {
        target.end_date = v
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }
    if let Some(v) = patch.platforms {
        target.platforms = dedupe(v);
    }
    if let Some(v) = patch.pillars {
        target.pillars = dedupe(v);
    }
    if let Some(v) = patch.hashtags {
        target.hashtags = dedupe(v);
    }
    if let Some(v) = patch.budget {
        target.budget = v;
    }
    if let Some(v) = patch.goal_metric {
        target.goal_metric = v.trim().to_lowercase();
    }
    if let Some(v) = patch.goal_target {
        target.goal_target = v;
    }
    if let Some(v) = patch.owner {
        target.owner = v.trim().to_string();
    }
    if let Some(v) = patch.notes {
        target.notes = v.trim().to_string();
    }
    if let Some(v) = patch.content_ids {
        target.content_ids = dedupe(v);
    }
}

fn validate_campaign(store: &Store, campaign: &Campaign, ws_id: &str) -> Result<(), ApiError> {
    if campaign.name.trim().is_empty() {
        return Err(ApiError::bad_request("campaign name is required"));
    }
    validate_len("name", &campaign.name, MAX_TEXT)?;
    validate_len("objective", &campaign.objective, MAX_TEXT)?;
    validate_len("owner", &campaign.owner, MAX_TEXT)?;
    validate_len("notes", &campaign.notes, MAX_LONG_TEXT)?;
    if !CAMPAIGN_STATUSES.contains(&campaign.status.as_str()) {
        return Err(ApiError::bad_request(
            "status must be draft, active, paused or completed",
        ));
    }
    if !CAMPAIGN_METRICS.contains(&campaign.goal_metric.as_str()) {
        return Err(ApiError::bad_request(
            "goalMetric must be views, likes, reach or posts",
        ));
    }
    if !campaign.budget.is_finite() || !(0.0..=1e12).contains(&campaign.budget) {
        return Err(ApiError::bad_request("budget must be a positive number"));
    }
    if !campaign.goal_target.is_finite() || !(0.0..=1e12).contains(&campaign.goal_target) {
        return Err(ApiError::bad_request(
            "goalTarget must be a positive number",
        ));
    }
    let start = parse_campaign_date(campaign.start_date.as_deref())?;
    let end = parse_campaign_date(campaign.end_date.as_deref())?;
    if let (Some(s), Some(e)) = (start, end) {
        if s > e {
            return Err(ApiError::bad_request(
                "endDate must be on or after startDate",
            ));
        }
    }
    validate_list("platforms", &campaign.platforms)?;
    validate_list("pillars", &campaign.pillars)?;
    validate_list("hashtags", &campaign.hashtags)?;
    if campaign.content_ids.len() > MAX_LIST_ITEMS {
        return Err(ApiError::bad_request(
            "contentIds must have at most 100 items",
        ));
    }
    for id in &campaign.content_ids {
        if !store
            .content
            .iter()
            .any(|c| &c.id == id && Store::scoped_workspace(&store.content_workspace, id) == ws_id)
        {
            return Err(ApiError::bad_request(&format!(
                "unknown content item: {id}"
            )));
        }
    }
    Ok(())
}

pub async fn list_campaigns(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Campaign>>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    Ok(Json(
        store
            .campaigns
            .iter()
            .filter(|c| Store::scoped_workspace(&store.campaign_workspace, &c.id) == ws_id.as_str())
            .cloned()
            .collect(),
    ))
}

pub async fn get_campaign(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Campaign>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.campaign_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("campaign not found"));
    }
    store
        .campaigns
        .iter()
        .find(|c| c.id == id)
        .cloned()
        .map(Json)
        .ok_or_else(|| ApiError::not_found("campaign not found"))
}

pub async fn create_campaign(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(patch): AppJson<CampaignPatch>,
) -> Result<Json<Campaign>, ApiError> {
    let mut store = s.write().await;
    let caller = require_perm(&mut store, &headers, "campaigns.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    // Signed-in creator wins; demo/anonymous falls back to the workspace owner.
    let owner = caller
        .as_deref()
        .and_then(|email| account_name(&store, email))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| store.setup.owner.clone());
    let now = stamp();
    let mut campaign = Campaign {
        id: uid("cmp"),
        name: String::new(),
        objective: String::new(),
        status: "draft".into(),
        start_date: None,
        end_date: None,
        platforms: Vec::new(),
        pillars: Vec::new(),
        hashtags: Vec::new(),
        budget: 0.0,
        goal_metric: "views".into(),
        goal_target: 0.0,
        owner,
        notes: String::new(),
        content_ids: Vec::new(),
        created_at: now.clone(),
        updated_at: now,
    };
    apply_campaign_patch(&mut campaign, patch);
    validate_campaign(&store, &campaign, &ws_id)?;
    store.campaigns.push(campaign.clone());
    store.campaign_workspace.insert(campaign.id.clone(), ws_id);
    tracing::info!(campaign = %campaign.id, "campaign created");
    Ok(Json(campaign))
}

pub async fn update_campaign(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(patch): AppJson<CampaignPatch>,
) -> Result<Json<Campaign>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "campaigns.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.campaign_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("campaign not found"));
    }
    let index = store
        .campaigns
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("campaign not found"))?;
    let mut next = store.campaigns[index].clone();
    apply_campaign_patch(&mut next, patch);
    validate_campaign(&store, &next, &ws_id)?;
    next.updated_at = stamp();
    store.campaigns[index] = next.clone();
    tracing::info!(campaign = %next.id, "campaign updated");
    Ok(Json(next))
}

pub async fn delete_campaign(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "campaigns.delete")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.campaign_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("campaign not found"));
    }
    let before = store.campaigns.len();
    store.campaigns.retain(|c| c.id != id);
    if store.campaigns.len() == before {
        return Err(ApiError::not_found("campaign not found"));
    }
    store.campaign_workspace.remove(&id);
    tracing::info!(campaign = %id, "campaign deleted");
    Ok(Json(json!({ "ok": true })))
}

// ---- link-in-bio page ----

const LINK_THEMES: [&str; 3] = ["light", "dark", "accent"];
const MAX_LINK_ROWS: usize = 20;
const MAX_LINK_LABEL: usize = 80;
const MAX_LINK_URL: usize = 500;
const MAX_LINK_BIO: usize = 300;
const MAX_LINK_AVATAR: usize = 1000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkPageInput {
    pub title: String,
    pub bio: String,
    pub slug: String,
    #[serde(default)]
    pub avatar_url: String,
    #[serde(default)]
    pub theme: String,
    #[serde(default)]
    pub accent: String,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub links: Vec<LinkItem>,
}

/// Public slugs are lowercase letters/digits/hyphens, never leading/trailing
/// hyphen, 2–40 characters. Empty is allowed while the page is a draft.
fn valid_link_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if !(2..=40).contains(&bytes.len()) {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Only web/messaging schemes are allowed, so a saved link can never become a
/// `javascript:` / `data:` script when a visitor opens it.
fn valid_link_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
}

/// Avatars may be remote or same-origin uploads (`/api/brand/images/...`).
fn valid_avatar_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || (url.starts_with('/') && !url.starts_with("//"))
}

fn normalize_link_page(input: LinkPageInput) -> Result<LinkPage, ApiError> {
    let title = input.title.trim().to_string();
    let bio = input.bio.trim().to_string();
    let slug = input.slug.trim().to_ascii_lowercase();
    let avatar_url = input.avatar_url.trim().to_string();
    let theme = input.theme.trim().to_ascii_lowercase();
    let theme = if theme.is_empty() {
        "light".to_string()
    } else {
        theme
    };
    let mut accent = input.accent.trim().to_ascii_lowercase();
    if accent.is_empty() {
        accent = "#111111".into();
    }

    validate_len("title", &title, MAX_TEXT)?;
    validate_len("bio", &bio, MAX_LINK_BIO)?;
    validate_len("avatarUrl", &avatar_url, MAX_LINK_AVATAR)?;
    if !LINK_THEMES.contains(&theme.as_str()) {
        return Err(ApiError::bad_request("theme must be light, dark or accent"));
    }
    if !is_hex_color(&accent) {
        return Err(ApiError::bad_request("accent must be a #RRGGBB colour"));
    }
    if input.published && slug.is_empty() {
        return Err(ApiError::bad_request(
            "choose a page link before publishing",
        ));
    }
    if !slug.is_empty() && !valid_link_slug(&slug) {
        return Err(ApiError::bad_request(
            "page link must be 2–40 lowercase letters, numbers or hyphens",
        ));
    }
    if input.published && title.is_empty() {
        return Err(ApiError::bad_request(
            "page title is required before publishing",
        ));
    }
    if !avatar_url.is_empty() && !valid_avatar_url(&avatar_url) {
        return Err(ApiError::bad_request(
            "avatar URL must be an https/http URL or an uploaded image path",
        ));
    }
    if input.links.len() > MAX_LINK_ROWS {
        return Err(ApiError::bad_request(&format!(
            "links must have at most {MAX_LINK_ROWS} items"
        )));
    }

    let mut used = HashSet::new();
    let mut links = Vec::with_capacity(input.links.len());
    for item in input.links {
        let label = item.label.trim().to_string();
        let url = item.url.trim().to_string();
        if label.is_empty() {
            return Err(ApiError::bad_request("link label is required"));
        }
        validate_len("link label", &label, MAX_LINK_LABEL)?;
        if url.is_empty() {
            return Err(ApiError::bad_request("link URL is required"));
        }
        validate_len("link URL", &url, MAX_LINK_URL)?;
        if !valid_link_url(&url) {
            return Err(ApiError::bad_request(
                "link URL must start with https://, http://, mailto: or tel:",
            ));
        }
        let mut id = item.id.trim().to_string();
        if id.is_empty() || id.len() > 64 || !used.insert(id.clone()) {
            id = uid("lnk");
            used.insert(id.clone());
        }
        links.push(LinkItem {
            id,
            label,
            url,
            enabled: item.enabled,
        });
    }

    Ok(LinkPage {
        title,
        bio,
        slug,
        avatar_url,
        theme,
        accent,
        published: input.published,
        links,
        updated_at: stamp(),
    })
}

fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

pub async fn get_link_page(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<LinkPage>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    let page = store
        .workspace(&ws_id)
        .map(|w| w.link_page.clone())
        .unwrap_or_default();
    Ok(Json(page))
}

pub async fn save_link_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(input): AppJson<LinkPageInput>,
) -> Result<Json<LinkPage>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "campaigns.write")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    let page = normalize_link_page(input)?;

    if !page.slug.is_empty()
        && store.workspaces.iter().any(|w| {
            w.id != ws_id
                && !w.link_page.slug.is_empty()
                && w.link_page.slug.eq_ignore_ascii_case(&page.slug)
        })
    {
        return Err(ApiError::bad_request(
            "that page link is already in use — choose another one",
        ));
    }

    let workspace = store
        .workspace_mut(&ws_id)
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    workspace.link_page = page.clone();
    tracing::info!(workspace = %ws_id, slug = %page.slug, "link page saved");
    Ok(Json(page))
}

pub async fn get_public_link_page(
    State(s): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<LinkPage>, ApiError> {
    let store = s.read().await;
    let requested = slug.trim().to_ascii_lowercase();
    let page = store
        .workspaces
        .iter()
        .filter(|w| w.link_page.published)
        .find(|w| w.link_page.slug.eq_ignore_ascii_case(&requested))
        .map(|w| {
            let mut page = w.link_page.clone();
            page.links.retain(|link| link.enabled);
            page
        })
        .ok_or_else(|| ApiError::not_found("link page not found"))?;
    Ok(Json(page))
}

// ---- brand fonts (self-hosted uploads) ----

/// Largest decoded font we accept (the JSON body layer allows ~1.4x this).
pub const FONT_MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FontUploadBody {
    pub name: String,
    /// Base64 payload (the client strips the `data:` URL prefix).
    pub data: String,
}

/// Content type + extension for a supported font file (magic-byte checked).
fn font_kind(name: &str, bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let (ext, mime, ok) = match ext.as_str() {
        "woff2" => ("woff2", "font/woff2", bytes.starts_with(b"wOF2")),
        "woff" => ("woff", "font/woff", bytes.starts_with(b"wOFF")),
        "ttf" => (
            "ttf",
            "font/ttf",
            bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]) || bytes.starts_with(b"true"),
        ),
        "otf" => ("otf", "font/otf", bytes.starts_with(b"OTTO")),
        _ => return None,
    };
    ok.then_some((ext, mime))
}

/// Human family name from an upload: safe characters only, trimmed to 60.
fn font_family(stem: &str) -> String {
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                c
            } else {
                ' '
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "Imported Font".to_string()
    } else {
        collapsed.chars().take(60).collect()
    }
}

fn font_slug(stem: &str) -> String {
    let slug: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "font".to_string()
    } else {
        // Keep file names inside filesystem/object-store limits.
        slug.chars().take(60).collect()
    }
}

/// Manifest entry: uploads keep their human family name even though the file
/// itself is slugified.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FontMeta {
    name: String,
    family: String,
    uploaded_at: i64,
    /// Byte size, recorded on upload so R2 listings do not need a HEAD per file.
    #[serde(default)]
    size: u64,
}

fn manifest_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("fonts.json")
}

/// Serializes local manifest read-modify-write operations so two uploads or
/// deletes cannot lose each other's entries.
static LOCAL_FONT_MANIFEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn load_manifest(dir: &std::path::Path) -> Vec<FontMeta> {
    std::fs::read(manifest_path(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_manifest(dir: &std::path::Path, entries: &[FontMeta]) -> Result<(), ApiError> {
    let bytes = serde_json::to_vec_pretty(entries)
        .map_err(|_| ApiError::internal("cannot serialize font manifest"))?;
    // Write-then-rename so a crash mid-write cannot truncate fonts.json. The
    // temp name is unique so concurrent uploads do not delete each other's file.
    let path = manifest_path(dir);
    let temp = path.with_extension(format!("json.{}.tmp", crate::store::random_hex(4)));
    std::fs::write(&temp, bytes).map_err(|_| ApiError::internal("cannot store font manifest"))?;
    std::fs::rename(&temp, &path).map_err(|_| {
        let _ = std::fs::remove_file(&temp);
        ApiError::internal("cannot store font manifest")
    })
}

fn read_font_assets(dir: &std::path::Path) -> Vec<FontAsset> {
    let manifest = load_manifest(dir);
    let meta_for = |file: &str| manifest.iter().find(|m| m.name == file);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut fonts: Vec<FontAsset> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let bytes = std::fs::read(e.path()).ok()?;
            let (name_ext, _) = font_kind(&name, &bytes)?;
            let stem = name.trim_end_matches(&format!(".{name_ext}"));
            let meta = meta_for(&name);
            let uploaded_at = meta.map(|m| m.uploaded_at).unwrap_or_else(|| {
                e.metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0)
            });
            Some(FontAsset {
                url: format!("/api/brand/fonts/{name}/file"),
                family: meta
                    .map(|m| m.family.clone())
                    .unwrap_or_else(|| font_family(stem)),
                size: bytes.len() as u64,
                uploaded_at,
                name,
            })
        })
        .collect();
    fonts.sort_by_key(|f| f.family.to_lowercase());
    fonts
}

async fn r2_font_manifest(r2: &crate::storage::R2Store) -> Result<Vec<FontMeta>, ApiError> {
    let Some(bytes) = r2.get(crate::storage::FONT_MANIFEST_KEY).await? else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn r2_save_font_manifest(
    r2: &crate::storage::R2Store,
    manifest: &[FontMeta],
) -> Result<(), ApiError> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|_| ApiError::internal("cannot serialize font manifest"))?;
    r2.put(crate::storage::FONT_MANIFEST_KEY, bytes, "application/json")
        .await
}

async fn r2_font_assets(r2: &crate::storage::R2Store) -> Result<Vec<FontAsset>, ApiError> {
    let mut fonts: Vec<FontAsset> = r2_font_manifest(r2)
        .await?
        .into_iter()
        .map(|meta| FontAsset {
            url: format!("/api/brand/fonts/{}/file", meta.name),
            family: meta.family,
            size: meta.size,
            uploaded_at: meta.uploaded_at,
            name: meta.name,
        })
        .collect();
    fonts.sort_by_key(|f| f.family.to_lowercase());
    Ok(fonts)
}

/// Public list of uploaded fonts (the theme needs it without auth).
pub async fn list_fonts(State(s): State<AppState>) -> Json<Vec<FontAsset>> {
    let (r2, dir) = {
        let store = s.read().await;
        (store.r2.clone(), store.fonts_dir.clone())
    };
    if let Some(r2) = r2 {
        return match r2_font_assets(&r2).await {
            Ok(assets) => Json(assets),
            Err(error) => {
                tracing::error!(?error, "cannot list R2 fonts");
                Json(Vec::new())
            }
        };
    }
    let Some(dir) = dir else {
        return Json(Vec::new());
    };
    let assets = tokio::task::spawn_blocking(move || read_font_assets(&dir))
        .await
        .unwrap_or_default();
    Json(assets)
}

pub async fn upload_font(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<FontUploadBody>,
) -> Result<Json<Vec<FontAsset>>, ApiError> {
    use base64::Engine as _;

    let (r2, dir, workspace_id, db) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "brand.write")?;
        let workspace_id = active_workspace_id(&store, &headers)?;
        (
            store.r2.clone(),
            store.fonts_dir.clone(),
            workspace_id,
            store.db.clone(),
        )
    };
    if r2.is_none() && dir.is_none() {
        return Err(ApiError::bad_request(
            "font storage is disabled (DATA_FILE is empty and R2 is not configured)",
        ));
    }

    let name = body.name.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body.data.trim())
        .map_err(|_| ApiError::bad_request("invalid font payload"))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("font file is empty"));
    }
    if bytes.len() > FONT_MAX_BYTES {
        return Err(ApiError::bad_request("font file exceeds 2 MB"));
    }
    let Some((ext, mime)) = font_kind(name, &bytes) else {
        return Err(ApiError::bad_request(
            "unsupported font file (use .woff2, .woff, .ttf or .otf)",
        ));
    };

    let stem = name
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(name)
        .to_string();
    let ext = ext.to_string();
    let size = bytes.len() as u64;

    if let Some(r2) = r2 {
        let _guard = r2.lock_fonts().await;
        let base = format!("{}.{}", font_slug(&stem), ext);
        let mut file = base.clone();
        let mut n = 2;
        while r2.head(&crate::storage::font_key(&file)).await? {
            file = format!("{}-{n}.{ext}", font_slug(&stem));
            n += 1;
        }
        let key = crate::storage::font_key(&file);
        r2.put(&key, bytes, mime).await?;
        if let Some(db) = db {
            if let Err(error) = crate::repo::record_media_asset(
                &db,
                &workspace_id,
                &file,
                "font",
                &key,
                mime,
                size as i64,
            )
            .await
            {
                tracing::warn!(%error, font = %file, "cannot record font media asset");
            }
        }
        let mut manifest = r2_font_manifest(&r2).await?;
        manifest.retain(|m| m.name != file);
        manifest.push(FontMeta {
            family: font_family(&stem),
            uploaded_at: Utc::now().timestamp(),
            name: file.clone(),
            size,
        });
        r2_save_font_manifest(&r2, &manifest).await?;
        tracing::info!(font = %file, bytes = size, "brand font uploaded to R2");
        return Ok(Json(r2_font_assets(&r2).await?));
    }

    let dir = dir.expect("checked above");
    let assets = tokio::task::spawn_blocking(move || -> Result<Vec<FontAsset>, ApiError> {
        let _guard = LOCAL_FONT_MANIFEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::fs::create_dir_all(&dir)
            .map_err(|_| ApiError::internal("cannot create font storage"))?;
        let file = create_new_brand_font_file(&dir, &font_slug(&stem), &ext, &bytes)?;
        let mut manifest = load_manifest(&dir);
        manifest.retain(|m| m.name != file);
        manifest.push(FontMeta {
            family: font_family(&stem),
            uploaded_at: Utc::now().timestamp(),
            name: file.clone(),
            size,
        });
        save_manifest(&dir, &manifest)?;
        tracing::info!(font = %file, bytes = size, "brand font uploaded");
        Ok(read_font_assets(&dir))
    })
    .await
    .map_err(|_| ApiError::internal("font upload task failed"))??;
    Ok(Json(assets))
}

pub async fn delete_font(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<Vec<FontAsset>>, ApiError> {
    let (r2, dir, db) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "brand.write")?;
        // Fonts are deployment-wide (the public theme loads every family), so
        // deleting one is a deployment-owner action, not a per-workspace one.
        let is_deployment_owner = match current_account(&store, &headers) {
            Some(email) => role_has(&store.setup, &store.role_for_account(&email), "setup.write"),
            None => true,
        };
        if !is_deployment_owner {
            return Err(ApiError::forbidden(
                "only the deployment owner can delete shared brand fonts",
            ));
        }
        (store.r2.clone(), store.fonts_dir.clone(), store.db.clone())
    };
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ApiError::bad_request("invalid font name"));
    }
    if let Some(r2) = r2 {
        let _guard = r2.lock_fonts().await;
        let key = crate::storage::font_key(&name);
        let Some(bytes) = r2.get(&key).await? else {
            return Err(ApiError::not_found("font not found"));
        };
        if font_kind(&name, &bytes).is_none() {
            return Err(ApiError::not_found("font not found"));
        }
        r2.delete(&key).await?;
        if let Some(db) = db {
            if let Err(error) = crate::repo::delete_media_asset(&db, &key).await {
                tracing::warn!(%error, font = %name, "cannot delete font media asset");
            }
        }
        let mut manifest = r2_font_manifest(&r2).await?;
        manifest.retain(|m| m.name != name);
        r2_save_font_manifest(&r2, &manifest).await?;
        tracing::info!(font = %name, "brand font deleted from R2");
        return Ok(Json(r2_font_assets(&r2).await?));
    }

    let dir = dir.ok_or_else(|| ApiError::not_found("font not found"))?;
    let assets = tokio::task::spawn_blocking(move || -> Result<Vec<FontAsset>, ApiError> {
        let _guard = LOCAL_FONT_MANIFEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = dir.join(&name);
        let bytes = std::fs::read(&path).map_err(|_| ApiError::not_found("font not found"))?;
        if font_kind(&name, &bytes).is_none() {
            return Err(ApiError::not_found("font not found"));
        }
        std::fs::remove_file(&path).map_err(|_| ApiError::internal("cannot delete font"))?;
        let mut manifest = load_manifest(&dir);
        manifest.retain(|m| m.name != name);
        save_manifest(&dir, &manifest)?;
        tracing::info!(font = %name, "brand font deleted");
        Ok(read_font_assets(&dir))
    })
    .await
    .map_err(|_| ApiError::internal("font delete task failed"))??;
    Ok(Json(assets))
}

/// Serves an uploaded font file (public, immutable — safe to cache forever).
pub async fn font_file(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    let (r2, dir) = {
        let store = s.read().await;
        (store.r2.clone(), store.fonts_dir.clone())
    };
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ApiError::not_found("font not found"));
    }
    let bytes = if let Some(r2) = r2 {
        r2.get(&crate::storage::font_key(&name))
            .await?
            .ok_or_else(|| ApiError::not_found("font not found"))?
    } else {
        let dir = dir.ok_or_else(|| ApiError::not_found("font not found"))?;
        tokio::fs::read(dir.join(&name))
            .await
            .map_err(|_| ApiError::not_found("font not found"))?
    };
    let Some((_ext, mime)) = font_kind(&name, &bytes) else {
        return Err(ApiError::not_found("font not found"));
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

// ---- platform connections ----

/// A connection plus runtime-only fields the UI needs. `hasToken` is never
/// persisted: it says whether a usable provider token exists right now, so the
/// app can ask for a reconnect instead of showing a connection that cannot
/// actually sync.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionView {
    #[serde(flatten)]
    pub connection: PlatformConnection,
    pub has_token: bool,
}

pub async fn list_platforms(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Json<Vec<ConnectionView>> {
    let store = s.read().await;
    let workspace_id = active_workspace_id(&store, &headers).ok();
    let connections = workspace_id
        .as_deref()
        .and_then(|id| store.workspace(id))
        .map(|w| w.connections.clone())
        .unwrap_or_default();
    let views = connections
        .into_iter()
        .map(|connection| ConnectionView {
            has_token: workspace_id.as_deref().is_some_and(|ws| {
                store.has_platform_token(ws, &connection.id) || connection.has_active_composio()
            }),
            connection,
        })
        .collect();
    Json(views)
}

/// Accepted public-profile hosts per platform.
fn profile_hosts(id: &str) -> &'static [&'static str] {
    match id {
        "linkedin" => &["linkedin.com", "www.linkedin.com"],
        "threads" => &[
            "threads.net",
            "www.threads.net",
            "threads.com",
            "www.threads.com",
        ],
        "pinterest" => &["pinterest.com", "www.pinterest.com"],
        "bluesky" => &["bsky.app"],
        "youtube" => &["youtube.com", "www.youtube.com", "youtu.be"],
        "x" | "twitter" => &["x.com", "twitter.com", "www.x.com", "www.twitter.com"],
        "google_business" => &[
            "business.google.com",
            "google.com",
            "www.google.com",
            "maps.google.com",
        ],
        "instagram" => &["instagram.com", "www.instagram.com"],
        "substack" => &["substack.com"],
        "mastodon" => &["mastodon.social"],
        "tiktok" => &["tiktok.com", "www.tiktok.com"],
        "meta" | "facebook" => &["facebook.com", "www.facebook.com", "m.facebook.com"],
        _ => &[],
    }
}

/// A linkable profile is either an @handle or a profile URL on the right host —
/// never the platform home page (which would make "connected" meaningless).
fn valid_profile_handle(id: &str, handle: &str) -> bool {
    let raw = handle.trim();
    if raw.is_empty() {
        return false;
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        let Ok(url) = url::Url::parse(raw) else {
            return false;
        };
        let host = url.host_str().unwrap_or("").to_lowercase();
        if !profile_hosts(id).contains(&host.as_str()) {
            return false;
        }
        let path = url.path().trim_matches('/').to_lowercase();
        return !path.is_empty() && path != "index.html";
    }
    let clean = raw.trim_start_matches('@');
    !clean.is_empty()
        && clean.len() <= 60
        && clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConnectBody {
    /// Public profile URL or @handle; stored so the UI can link to the account.
    #[serde(default)]
    pub handle: Option<String>,
}

pub async fn connect_platform(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<ConnectBody>,
) -> Result<Json<PlatformConnection>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "platforms.manage")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    ensure_workspace_owner(&store, &headers, &ws_id)?;
    let provider =
        crate::oauth::provider(&id).ok_or_else(|| ApiError::not_found("platform not found"))?;
    if store.composio.configured() {
        return Err(ApiError::bad_request(
            "this platform uses Composio — start it from the platform connect button",
        ));
    }
    if store.oauth.configured(provider) {
        return Err(ApiError::bad_request(
            "this platform uses the OAuth redirect flow — start it from the platform login page",
        ));
    }
    if store.setup.auth_required && !store.demo_mode {
        return Err(ApiError::bad_request(
            "platform OAuth is not configured — set the provider credentials or run in demo mode",
        ));
    }
    // Validate before mutating: a rejected handle must not leave the platform
    // marked "connected" without a token.
    let handle = match body.handle {
        Some(raw) => {
            let handle = raw.trim().to_string();
            validate_len("handle", &handle, 200)?;
            if !handle.is_empty() && !valid_profile_handle(&id, &handle) {
                return Err(ApiError::bad_request(
                    "enter a profile URL or @handle (not the platform home page)",
                ));
            }
            Some(handle)
        }
        None => None,
    };
    let mut conn = crate::oauth::mark_connected(&mut store, &ws_id, &id)
        .ok_or_else(|| ApiError::not_found("platform not found"))?;
    if let Some(handle) = handle {
        if let Some(c) = store
            .workspace_mut(&ws_id)
            .and_then(|w| w.connections.iter_mut().find(|c| c.id == id))
        {
            c.handle = handle.clone();
        }
        conn.handle = handle;
    }
    Ok(Json(conn))
}

pub async fn disconnect_platform(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<PlatformConnection>, ApiError> {
    let (connection, settings, composio_accounts) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        let settings = store.composio.clone();
        let connection = {
            let workspace = store
                .workspace_mut(&ws_id)
                .ok_or_else(|| ApiError::not_found("workspace not found"))?;
            // Write access must not survive a disconnect/reconnect: the next
            // account needs its own explicit opt-in.
            workspace.ads_manage = false;
            let c = workspace
                .connections
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| ApiError::not_found("platform not found"))?;
            let accounts = c
                .composio_accounts
                .iter()
                .map(|account| account.connected_account_id.clone())
                .collect::<Vec<_>>();
            c.status = "disconnected".into();
            c.token_type = "—".into();
            c.expires_at = None;
            c.last_sync = None;
            c.provider = String::new();
            c.composio_accounts.clear();
            (c.clone(), accounts)
        };
        store.clear_platform_token(&ws_id, &id);
        // A pending flow for the disconnected platform must not reattach the
        // account after the user asked to disconnect.
        store
            .oauth_states
            .retain(|_, state| !(state.workspace_id == ws_id && state.platform == id));
        store
            .oauth_picks
            .retain(|_, pick| !(pick.workspace_id == ws_id && pick.platform == id));
        store
            .composio_pending
            .retain(|_, pending| !(pending.workspace_id == ws_id && pending.platform == id));
        (connection.0, settings, connection.1)
    };
    for account_id in composio_accounts {
        if let Err(error) = settings.remove_account(&account_id).await {
            tracing::warn!(%error, "composio account removal failed");
        }
    }
    Ok(Json(connection))
}

/// `POST /api/platforms/{id}/sync` — pulls fresh content. With Composio,
/// Facebook/Instagram, Threads, YouTube and TikTok refresh through their
/// toolkits. Without Composio, only Meta has a direct-Graph live integration.
pub async fn sync_platform(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<PlatformConnection>, ApiError> {
    let (ws_id, composio) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        let status = store
            .workspace(&ws_id)
            .and_then(|w| w.connections.iter().find(|c| c.id == id))
            .map(|c| c.status.clone())
            .ok_or_else(|| ApiError::not_found("platform not found"))?;
        if status != "connected" {
            return Err(ApiError::bad_request("platform is not connected"));
        }
        (ws_id, store.composio.configured())
    };
    if id != "meta" && !composio {
        // Do not report a fake successful sync (and invented media counts).
        return Err(ApiError::not_implemented(
            "live sync is not implemented for this provider yet",
        ));
    }
    // Network I/O happens without the store lock (see `live`).
    crate::live::refresh_platform(&s, &ws_id, &id)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    let store = s.read().await;
    let connection = store
        .workspace(&ws_id)
        .and_then(|w| w.connections.iter().find(|c| c.id == id))
        .cloned()
        .ok_or_else(|| ApiError::not_found("platform not found"))?;
    Ok(Json(connection))
}

/// `GET /api/live` — the workspace's mirror of connected-platform content
/// (fetched by sync / the background refresh; never edited in the app).
pub async fn get_live(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<crate::model::LiveData>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    let live = store
        .workspace(&ws_id)
        .map(|w| w.live.clone())
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    Ok(Json(live))
}

// ---- Meta Ads: mirror (read) + management (write) ----

/// `GET /api/ads` — the workspace's Meta Ads mirror. `canManage` tells the UI
/// whether the workspace opt-in is on; the manage endpoints enforce it anyway.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdsView {
    #[serde(flatten)]
    pub ads: crate::model::AdsData,
    pub can_manage: bool,
}

pub async fn get_ads(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdsView>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    let workspace = store
        .workspace(&ws_id)
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    Ok(Json(AdsView {
        ads: workspace.ads.clone(),
        can_manage: workspace.ads_manage,
    }))
}

/// `POST /api/ads/sync` — real Graph refresh of the ads mirror for Meta.
pub async fn sync_ads(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdsView>, ApiError> {
    let ws_id = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        let connected = store.workspace(&ws_id).is_some_and(|w| {
            w.connections
                .iter()
                .any(|c| c.id == "meta" && c.status == "connected")
        });
        if !connected {
            return Err(ApiError::bad_request("connect Meta first"));
        }
        ws_id
    };
    // Network I/O happens without the store lock (see `ads`).
    crate::ads::refresh_workspace_ads(&s, &ws_id)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    get_ads(State(s), headers).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdsManageBody {
    pub enabled: bool,
}

/// `POST /api/ads/manage` — the explicit opt-in for campaign writes. Kept
/// separate from the mirror so reading can never mutate campaigns by accident.
pub async fn set_ads_manage(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<AdsManageBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "platforms.manage")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    ensure_workspace_owner(&store, &headers, &ws_id)?;
    let workspace = store
        .workspace_mut(&ws_id)
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    workspace.ads_manage = body.enabled;
    Ok(Json(
        serde_json::json!({ "canManage": workspace.ads_manage }),
    ))
}

#[derive(Deserialize)]
pub struct AdStatusBody {
    pub status: String,
}

/// `POST /api/ads/campaigns/{id}/status` — pause/resume/archive a campaign.
pub async fn set_ad_campaign_status(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<AdStatusBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (ws_id, actor) = {
        let mut store = s.write().await;
        let actor = require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        (ws_id, actor.unwrap_or_else(|| "operator".into()))
    };
    crate::ads::set_campaign_status(&s, &ws_id, &id, &body.status, &actor)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AdBudgetBody {
    /// Minor currency units (as Graph reports budgets), e.g. 50000 = 500.00.
    pub daily_budget: Option<u64>,
    pub lifetime_budget: Option<u64>,
}

/// `POST /api/ads/campaigns/{id}/budget` — update daily/lifetime budget.
pub async fn set_ad_campaign_budget(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<AdBudgetBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (ws_id, actor) = {
        let mut store = s.write().await;
        let actor = require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        (ws_id, actor.unwrap_or_else(|| "operator".into()))
    };
    crate::ads::set_campaign_budget(
        &s,
        &ws_id,
        &id,
        body.daily_budget,
        body.lifetime_budget,
        &actor,
    )
    .await
    .map_err(|error| ApiError::bad_request(&error))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/ads/campaigns/{id}/duplicate` — deep copy, paused.
pub async fn duplicate_ad_campaign(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (ws_id, actor) = {
        let mut store = s.write().await;
        let actor = require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        (ws_id, actor.unwrap_or_else(|| "operator".into()))
    };
    let new_id = crate::ads::duplicate_campaign(&s, &ws_id, &id, &actor)
        .await
        .map_err(|error| ApiError::bad_request(&error))?;
    Ok(Json(serde_json::json!({ "campaignId": new_id })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoostBody {
    pub name: String,
    pub objective: String,
    /// Minor currency units.
    pub daily_budget: u64,
    pub days: u64,
    pub countries: Vec<String>,
    /// Page post id from the live mirror.
    pub story_id: String,
    /// Ad account (`act_...`) selected in the UI. Omitted = first mirrored
    /// account (legacy clients).
    #[serde(default)]
    pub account_id: Option<String>,
}

/// `POST /api/ads/boost` — create a paused campaign that promotes an existing
/// Page post. Nothing spends until the user resumes it.
pub async fn create_ad_boost(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<BoostBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (ws_id, actor, page_id) = {
        let mut store = s.write().await;
        let actor = require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        let page_id = store
            .workspace(&ws_id)
            .and_then(|w| w.connections.iter().find(|c| c.id == "meta"))
            .map(|c| c.external_id.clone())
            .unwrap_or_default();
        (ws_id, actor.unwrap_or_else(|| "operator".into()), page_id)
    };
    if page_id.is_empty() {
        return Err(ApiError::bad_request("reconnect Meta and pick a Page"));
    }
    let campaign_id = crate::ads::create_boost(
        &s,
        &ws_id,
        &body.name,
        &body.objective,
        body.daily_budget,
        body.days,
        &body.countries,
        &page_id,
        &body.story_id,
        body.account_id.as_deref(),
        &actor,
    )
    .await
    .map_err(|error| ApiError::bad_request(&error))?;
    Ok(Json(serde_json::json!({ "campaignId": campaign_id })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCampaignBody {
    pub name: String,
    pub objective: String,
    pub daily_budget: Option<u64>,
    pub lifetime_budget: Option<u64>,
    pub countries: Vec<String>,
    pub link: String,
    pub message: String,
    pub image_url: Option<String>,
    pub account_id: Option<String>,
}

/// `POST /api/ads/campaigns` — creates a paused campaign + ad set + link-data
/// ad from Huuk fields. Mirrors the boost flow (validation first, rollback on
/// halfway failure, audit + mirror refresh).
pub async fn create_ad_campaign(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<CreateCampaignBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (ws_id, actor, page_id) = {
        let mut store = s.write().await;
        let actor = require_perm(&mut store, &headers, "platforms.manage")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        ensure_workspace_owner(&store, &headers, &ws_id)?;
        let page_id = store
            .workspace(&ws_id)
            .and_then(|w| w.connections.iter().find(|c| c.id == "meta"))
            .map(|c| c.external_id.clone())
            .unwrap_or_default();
        (ws_id, actor.unwrap_or_else(|| "operator".into()), page_id)
    };
    if page_id.is_empty() {
        return Err(ApiError::bad_request("reconnect Meta and pick a Page"));
    }
    let campaign_id = crate::ads::create_campaign(
        &s,
        &ws_id,
        crate::ads::NewCampaign {
            name: body.name,
            objective: body.objective,
            daily_budget: body.daily_budget,
            lifetime_budget: body.lifetime_budget,
            countries: body.countries,
            page_id,
            link: body.link,
            message: body.message,
            image_url: body.image_url,
        },
        body.account_id.as_deref(),
        &actor,
    )
    .await
    .map_err(|error| ApiError::bad_request(&error))?;
    Ok(Json(serde_json::json!({ "campaignId": campaign_id })))
}

// ---- CMS: content studio ----

#[derive(Deserialize)]
pub struct ContentQuery {
    pub status: Option<String>,
    pub q: Option<String>,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// URL-safe slug from a title (ASCII; non-ASCII collapses to a placeholder).
fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "content".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Slug for a new item. Non-ASCII titles collapse to "content", so append the
/// item id to keep Thai/Chinese titles from all sharing one meaningless URL.
fn default_content_slug(title: &str, id: &str) -> String {
    let base = slugify(title);
    if base == "content" {
        let suffix = id.rsplit('-').next().unwrap_or("item");
        format!("content-{suffix}")
    } else {
        base
    }
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 120
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn unique_slug(existing: &[Content], base: &str, exclude_id: Option<&str>) -> String {
    let taken = |slug: &str| {
        existing
            .iter()
            .any(|c| Some(c.id.as_str()) != exclude_id && c.slug == slug)
    };
    if !taken(base) {
        return base.to_string();
    }
    for n in 2..10_000u32 {
        let candidate = format!("{base}-{n}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", crate::store::random_hex(4))
}

/// Flips scheduled items whose time has arrived to published. Called by the
/// background scheduler loop and by the content read paths (lazy catch-up).
/// Returns whether anything changed so callers can bump the realtime revision.
pub fn promote_due_scheduled(store: &mut Store) -> bool {
    let now = Utc::now();
    let mut changed = false;
    let mut promoted: Vec<String> = Vec::new();
    for c in store.content.iter_mut() {
        if c.status != "scheduled" {
            continue;
        }
        let due = c
            .scheduled_for
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|at| at <= now)
            .unwrap_or(false);
        if due {
            let stamp = now.to_rfc3339_opts(SecondsFormat::Secs, true);
            c.status = "published".into();
            c.published_at = Some(stamp.clone());
            c.scheduled_for = None;
            c.updated_at = stamp;
            c.version += 1;
            changed = true;
            promoted.push(c.id.clone());
        }
    }
    for id in promoted {
        if let Some(ws) = store.content_workspace.get(&id).cloned() {
            crate::pugu_sync::mark_dirty(store, &ws, &crate::pugu_sync::content_huuk_id(&id));
        }
    }
    changed
}

fn validate_content(content: &Content) -> Result<(), ApiError> {
    if content.title.trim().is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    validate_len("title", &content.title, 200)?;
    if !valid_slug(&content.slug) {
        return Err(ApiError::bad_request(
            "slug must use lowercase letters, numbers and dashes",
        ));
    }
    if !CONTENT_KINDS.contains(&content.kind.as_str()) {
        return Err(ApiError::bad_request("kind must be article, page or note"));
    }
    if !CONTENT_STATUSES.contains(&content.status.as_str()) {
        return Err(ApiError::bad_request("unknown content status"));
    }
    validate_len("body", &content.body, 200_000)?;
    validate_len("excerpt", &content.excerpt, 500)?;
    validate_len("heroImageUrl", &content.hero_image_url, 2_000)?;
    validate_len("videoUrl", &content.video_url, 2_000)?;
    validate_len("seoTitle", &content.seo_title, 200)?;
    validate_len("seoDescription", &content.seo_description, 500)?;
    if content.tags.len() > 20 {
        return Err(ApiError::bad_request("tags must have at most 20 items"));
    }
    for tag in &content.tags {
        validate_len("tag", tag, 50)?;
    }
    Ok(())
}

fn check_content_version(content: &Content, version: Option<u32>) -> Result<(), ApiError> {
    let version = version.ok_or_else(|| ApiError::bad_request("version is required"))?;
    if content.version != version {
        return Err(ApiError::conflict(&format!(
            "content changed since version {version} (current version is {})",
            content.version
        )));
    }
    Ok(())
}

/// Stores the pre-edit state as a revision (bounded history).
fn push_revision(content: &mut Content, author: &str, note: &str) {
    let next = content
        .revisions
        .iter()
        .map(|r| r.revision)
        .max()
        .unwrap_or(0)
        + 1;
    content.revisions.push(ContentRevision {
        revision: next,
        saved_at: now_iso(),
        author: author.to_string(),
        note: note.to_string(),
        title: content.title.clone(),
        body: content.body.clone(),
        excerpt: content.excerpt.clone(),
        seo_title: content.seo_title.clone(),
        seo_description: content.seo_description.clone(),
        tags: content.tags.clone(),
        status: content.status.clone(),
        slug: Some(content.slug.clone()),
        kind: Some(content.kind.clone()),
        hero_image_url: Some(content.hero_image_url.clone()),
        video_url: Some(content.video_url.clone()),
    });
    if content.revisions.len() > MAX_CONTENT_REVISIONS {
        let excess = content.revisions.len() - MAX_CONTENT_REVISIONS;
        content.revisions.drain(0..excess);
    }
}

/// The display name recorded on content edits: the signed-in account, or the
/// client-supplied/demo fallback while auth is off.
fn content_actor(
    store: &mut Store,
    headers: &HeaderMap,
    perm: &str,
    fallback: &str,
) -> Result<String, ApiError> {
    let email = require_perm(store, headers, perm)?;
    // Even while auth is off, attribute to the signed-in account when the
    // request carries a valid session (client studio demo mode).
    let email = match email {
        Some(email) => Some(email),
        None => request_token(headers)
            .and_then(|token| store.session(token))
            .filter(|session| session.expires > Utc::now())
            .map(|session| session.email.clone()),
    };
    if let Some(email) = email {
        return Ok(account_name(store, &email).unwrap_or_else(|| store.setup.owner.clone()));
    }
    let fallback = fallback.trim();
    Ok(if fallback.is_empty() {
        store.setup.owner.clone()
    } else {
        fallback.to_string()
    })
}

/// API view: revision bodies are omitted from the item payload (fetch a
/// revision explicitly when you need its text).
fn content_view(mut content: Content) -> Content {
    for revision in &mut content.revisions {
        revision.body = String::new();
    }
    content
}

pub async fn list_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppQuery(q): AppQuery<ContentQuery>,
) -> Result<Json<Vec<ContentSummary>>, ApiError> {
    let mut store = s.write().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    if promote_due_scheduled(&mut store) {
        crate::realtime::bump();
    }
    let needle = q.q.unwrap_or_default().trim().to_lowercase();
    let mut rows: Vec<ContentSummary> = store
        .content
        .iter()
        .filter(|c| Store::scoped_workspace(&store.content_workspace, &c.id) == ws_id.as_str())
        .filter(|c| q.status.as_deref().is_none_or(|status| c.status == status))
        .filter(|c| {
            needle.is_empty()
                || c.title.to_lowercase().contains(&needle)
                || c.excerpt.to_lowercase().contains(&needle)
                || c.tags.iter().any(|t| t.to_lowercase().contains(&needle))
        })
        .map(Content::summary)
        .collect();
    rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(Json(rows))
}

pub async fn get_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    if promote_due_scheduled(&mut store) {
        crate::realtime::bump();
    }
    store
        .content
        .iter()
        .find(|c| c.id == id)
        .cloned()
        .map(content_view)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("content not found"))
}

pub async fn create_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(mut content): AppJson<Content>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.write", &content.author)?;
    let ws_id = active_workspace_id(&store, &headers)?;
    content.id = uid("c");
    content.author = author;
    content.version = 1;
    content.created_at = now_iso();
    content.updated_at = content.created_at.clone();
    content.published_at = None;
    content.scheduled_for = None;
    content.revisions = Vec::new();
    if !CONTENT_STATUSES.contains(&content.status.as_str())
        || !matches!(content.status.as_str(), "draft" | "review")
    {
        content.status = "draft".into();
    }
    if content.slug.trim().is_empty() {
        content.slug = default_content_slug(&content.title, &content.id);
    }
    content.slug = unique_slug(&store.content, &content.slug, None);
    validate_content(&content)?;
    store.content.push(content.clone());
    store
        .content_workspace
        .insert(content.id.clone(), ws_id.clone());
    crate::pugu_sync::mark_dirty(
        &mut store,
        &ws_id,
        &crate::pugu_sync::content_huuk_id(&content.id),
    );
    Ok(Json(content_view(content)))
}

pub async fn update_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(patch): AppJson<ContentPatch>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.write", "")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let index = store
        .content
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    check_content_version(&store.content[index], patch.version)?;
    // Editing the body of a live item is a publish-level operation. Without
    // this a write-only role could silently change a published article.
    if matches!(
        store.content[index].status.as_str(),
        "published" | "scheduled"
    ) && !caller_can_publish(&store, &headers)
    {
        return Err(ApiError::forbidden(
            "editing published or scheduled content requires content.publish",
        ));
    }
    let note = patch.note.clone().unwrap_or_else(|| "Edit".into());
    if let Some(status) = patch.status.as_deref() {
        if !matches!(status, "draft" | "review" | "archived") {
            return Err(ApiError::bad_request(
                "status can only be set to draft, review or archived here",
            ));
        }
        // Taking published/scheduled content offline is a publish action, not
        // a plain edit. Without this, a role with only `content.write` could
        // hide live content through the generic PATCH.
        if matches!(
            store.content[index].status.as_str(),
            "published" | "scheduled"
        ) && status != store.content[index].status
            && !caller_can_publish(&store, &headers)
        {
            return Err(ApiError::forbidden(
                "changing a published or scheduled item requires content.publish",
            ));
        }
    }
    let mut candidate = store.content[index].clone();
    patch.apply(&mut candidate);
    if candidate.slug.trim().is_empty() {
        return Err(ApiError::bad_request("slug is required"));
    }
    candidate.slug = unique_slug(&store.content, &candidate.slug, Some(&id));
    validate_content(&candidate)?;

    push_revision(&mut store.content[index], &author, &note);
    let revisions = store.content[index].revisions.clone();
    candidate.revisions = revisions;
    candidate.version = store.content[index].version + 1;
    candidate.updated_at = now_iso();
    store.content[index] = candidate.clone();
    crate::pugu_sync::mark_dirty(&mut store, &ws_id, &crate::pugu_sync::content_huuk_id(&id));
    Ok(Json(content_view(candidate)))
}

pub async fn publish_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<VersionBody>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.publish", "")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let index = store
        .content
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    check_content_version(&store.content[index], Some(body.version))?;
    if store.content[index].title.trim().is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    push_revision(&mut store.content[index], &author, "Published");
    let stamp = now_iso();
    let content = &mut store.content[index];
    content.status = "published".into();
    content.published_at = Some(stamp.clone());
    content.scheduled_for = None;
    content.updated_at = stamp;
    content.version += 1;
    crate::pugu_sync::mark_dirty(&mut store, &ws_id, &crate::pugu_sync::content_huuk_id(&id));
    let content = &store.content[index];
    Ok(Json(content_view(content.clone())))
}

pub async fn unpublish_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<VersionBody>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.publish", "")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let index = store
        .content
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    check_content_version(&store.content[index], Some(body.version))?;
    push_revision(&mut store.content[index], &author, "Unpublished");
    let stamp = now_iso();
    let content = &mut store.content[index];
    content.status = "draft".into();
    content.scheduled_for = None;
    // A draft has no publication timestamp; leaving it set made summaries
    // report a published draft after unpublishing.
    content.published_at = None;
    content.updated_at = stamp;
    content.version += 1;
    crate::pugu_sync::mark_dirty(&mut store, &ws_id, &crate::pugu_sync::content_huuk_id(&id));
    let content = &store.content[index];
    Ok(Json(content_view(content.clone())))
}

pub async fn schedule_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<ScheduleBody>,
) -> Result<Json<Content>, ApiError> {
    let when = DateTime::parse_from_rfc3339(body.scheduled_for.trim())
        .map_err(|_| ApiError::bad_request("scheduledFor must be an RFC 3339 timestamp"))?
        .with_timezone(&Utc);
    if when <= Utc::now() {
        return Err(ApiError::bad_request("scheduledFor must be in the future"));
    }
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.publish", "")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let index = store
        .content
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    check_content_version(&store.content[index], Some(body.version))?;
    push_revision(&mut store.content[index], &author, "Scheduled");
    let stamp = now_iso();
    let content = &mut store.content[index];
    content.status = "scheduled".into();
    content.published_at = None;
    content.scheduled_for = Some(when.to_rfc3339_opts(SecondsFormat::Secs, true));
    content.updated_at = stamp;
    content.version += 1;
    crate::pugu_sync::mark_dirty(&mut store, &ws_id, &crate::pugu_sync::content_huuk_id(&id));
    let content = &store.content[index];
    Ok(Json(content_view(content.clone())))
}

pub async fn delete_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    require_perm(&mut store, &headers, "content.delete")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let before = store.content.len();
    let archived =
        crate::pugu_sync::archived_row_for(&store, &ws_id, &crate::pugu_sync::content_huuk_id(&id));
    store.content.retain(|c| c.id != id);
    if store.content.len() == before {
        return Err(ApiError::not_found("content not found"));
    }
    store.content_workspace.remove(&id);
    // Campaign deliverables must not keep pointing at a deleted item: the
    // campaign PATCH validator rejects unknown ids, which would make the
    // campaign permanently uneditable.
    for campaign in &mut store.campaigns {
        campaign.content_ids.retain(|content_id| content_id != &id);
    }
    // Public review links must not outlive their content. The public endpoint
    // already returns 404, but deleting the rows avoids orphaned PII/comments.
    store.reviews.retain(|review| review.content_id != id);
    drop(store);
    if let Some(row) = archived {
        let state = s.clone();
        tokio::spawn(async move {
            crate::pugu_sync::archive_row(
                &state,
                &ws_id,
                &crate::pugu_sync::content_huuk_id(&id),
                row,
            )
            .await;
        });
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn duplicate_content(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.write", "")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let original = store
        .content
        .iter()
        .find(|c| c.id == id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    let stamp = now_iso();
    let mut copy = original;
    copy.id = uid("c");
    copy.title = format!("{} (copy)", copy.title);
    copy.slug = unique_slug(
        &store.content,
        &default_content_slug(&copy.title, &copy.id),
        None,
    );
    copy.status = "draft".into();
    copy.published_at = None;
    copy.scheduled_for = None;
    copy.version = 1;
    copy.author = author;
    copy.created_at = stamp.clone();
    copy.updated_at = stamp;
    copy.revisions = Vec::new();
    store.content.push(copy.clone());
    store
        .content_workspace
        .insert(copy.id.clone(), ws_id.clone());
    crate::pugu_sync::mark_dirty(
        &mut store,
        &ws_id,
        &crate::pugu_sync::content_huuk_id(&copy.id),
    );
    Ok(Json(content_view(copy)))
}

pub async fn list_content_revisions(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Vec<ContentRevision>>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let content = store
        .content
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    let mut revisions = content.revisions.clone();
    revisions.sort_by_key(|r| std::cmp::Reverse(r.revision));
    Ok(Json(revisions))
}

pub async fn get_content_revision(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, revision)): Path<(String, u32)>,
) -> Result<Json<ContentRevision>, ApiError> {
    let store = s.read().await;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let content = store
        .content
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    content
        .revisions
        .iter()
        .find(|r| r.revision == revision)
        .cloned()
        .map(Json)
        .ok_or_else(|| ApiError::not_found("revision not found"))
}

pub async fn restore_content_revision(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, revision)): Path<(String, u32)>,
    AppJson(body): AppJson<VersionBody>,
) -> Result<Json<Content>, ApiError> {
    let mut store = s.write().await;
    let author = content_actor(&mut store, &headers, "content.write", "")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let index = store
        .content
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    check_content_version(&store.content[index], Some(body.version))?;
    if matches!(
        store.content[index].status.as_str(),
        "published" | "scheduled"
    ) && !caller_can_publish(&store, &headers)
    {
        return Err(ApiError::forbidden(
            "restoring a published or scheduled item requires content.publish",
        ));
    }
    let revision = store.content[index]
        .revisions
        .iter()
        .find(|r| r.revision == revision)
        .cloned()
        .ok_or_else(|| ApiError::not_found("revision not found"))?;

    // Stage the restored state and validate it before committing, so a bad
    // historical slug/kind cannot leave a half-restored item or a new revision.
    let mut candidate = store.content[index].clone();
    push_revision(
        &mut candidate,
        &author,
        &format!("Restored revision {}", revision.revision),
    );
    candidate.title = revision.title;
    candidate.body = revision.body;
    candidate.excerpt = revision.excerpt;
    candidate.seo_title = revision.seo_title;
    candidate.seo_description = revision.seo_description;
    candidate.tags = revision.tags;
    if let Some(slug) = revision.slug.filter(|slug| !slug.trim().is_empty()) {
        candidate.slug = unique_slug(&store.content, &slug, Some(&id));
    }
    if let Some(kind) = revision.kind {
        candidate.kind = kind;
    }
    if let Some(hero) = revision.hero_image_url {
        candidate.hero_image_url = hero;
    }
    if let Some(video) = revision.video_url {
        candidate.video_url = video;
    }
    // Never silently republish restored text.
    candidate.status = if matches!(revision.status.as_str(), "draft" | "review") {
        revision.status
    } else {
        "draft".into()
    };
    candidate.published_at = None;
    candidate.scheduled_for = None;
    candidate.updated_at = now_iso();
    candidate.version = store.content[index].version + 1;
    validate_content(&candidate)?;
    store.content[index] = candidate.clone();
    Ok(Json(content_view(candidate)))
}

// ---- social publishing (Meta Facebook Page MVP) ----

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SocialPublishBody {
    /// facebook | instagram | threads | x | tiktok
    pub platform: String,
    /// Optional override; falls back to the content title/excerpt.
    pub message: String,
    /// Optional link to include in the Page post.
    pub link: String,
    /// TikTok Direct Post: required privacy level from creator_info.
    #[serde(default)]
    pub privacy_level: String,
    #[serde(default = "default_true")]
    pub disable_comment: bool,
    #[serde(default = "default_true")]
    pub disable_duet: bool,
    #[serde(default = "default_true")]
    pub disable_stitch: bool,
    #[serde(default)]
    pub brand_content_toggle: bool,
    #[serde(default)]
    pub brand_organic_toggle: bool,
    /// TikTok inbox upload instead of Direct Post.
    #[serde(default)]
    pub inbox: bool,
}

fn default_true() -> bool {
    true
}

fn social_publish_key(workspace_id: &str, content_id: &str, platform: &str) -> String {
    format!("{workspace_id}:{content_id}:{platform}")
}

fn map_publish_error(platform: &str, error: &str) -> ApiError {
    let lower = error.to_ascii_lowercase();
    if lower.contains("401")
        || lower.contains("expired")
        || lower.contains("unauthorized")
        || lower.contains("invalid_token")
        || lower.contains("session has expired")
        || lower.contains("reconnect")
    {
        return ApiError::bad_request(&format!(
            "{platform} connection expired — reconnect {platform} in Connections, then publish again"
        ));
    }
    ApiError::bad_request(&format!("{platform} publish failed: {error}"))
}

/// `POST /api/content/{id}/social-publish` — publishes the content to the
/// workspace's connected Facebook Page. The content itself is not modified.
/// Social publish with Pugu write-back (#47): records the provider permalink
/// on success or a `Failed` override on error, then marks the row dirty. The
/// recording is infallible — a Pugu outage never fails publishing.
pub async fn publish_content_social(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<SocialPublishBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let content_id = id.clone();
    let ws_id = {
        let store = s.read().await;
        active_workspace_id(&store, &headers).ok()
    };
    let out =
        publish_content_social_inner(State(s.clone()), headers, Path(id), AppJson(body)).await;
    let Some(ws_id) = ws_id else {
        return out;
    };
    let mut store = s.write().await;
    match &out {
        Ok(Json(value)) => {
            let url = value.get("url").and_then(Value::as_str).map(str::to_string);
            if let Ok(result) =
                serde_json::from_value::<crate::social::SocialPublishResult>(value.clone())
            {
                let platform = result.platform.clone();
                store
                    .social_publishes
                    .insert(social_publish_key(&ws_id, &content_id, &platform), result);
            }
            crate::pugu_sync::note_social_outcome(
                &mut store,
                &ws_id,
                &content_id,
                url.as_deref(),
                None,
            );
        }
        Err(error) => {
            let message = error.message().to_string();
            crate::pugu_sync::note_social_outcome(
                &mut store,
                &ws_id,
                &content_id,
                None,
                Some(&message),
            );
        }
    }
    out
}

/// `GET /api/platforms/tiktok/creator-info` — nickname, avatar and privacy
/// options for the connected workspace TikTok account. The publish UI must
/// show these before Direct Post.
pub async fn tiktok_creator_info(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (composio, owner, account_id) = {
        let mut store = s.write().await;
        require_perm(&mut store, &headers, "content.publish")?;
        let ws_id = active_workspace_id(&store, &headers)?;
        if !store.composio.configured() {
            return Err(ApiError::bad_request(
                "connect a TikTok account with Composio before publishing",
            ));
        }
        let account = store
            .workspace(&ws_id)
            .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "tiktok"))
            .and_then(|connection| connection.active_composio_account("tiktok"))
            .cloned()
            .ok_or_else(|| {
                ApiError::bad_request("connect a TikTok account with Composio before publishing")
            })?;
        (
            store.composio.clone(),
            crate::composio::owner_id(&ws_id),
            account.connected_account_id,
        )
    };
    let creator = crate::social::query_tiktok_creator_info(&composio, &owner, &account_id)
        .await
        .map_err(|error| map_publish_error("tiktok", &error))?;
    let options = crate::composio::find_array(&creator, "privacy_level_options", 3)
        .cloned()
        .unwrap_or_default();
    Ok(Json(json!({
        "creatorNickname": crate::composio::find_string(&creator, "creator_nickname", 3).unwrap_or(""),
        "creatorAvatarUrl": crate::composio::find_string(&creator, "creator_avatar_url", 3).unwrap_or(""),
        "privacyLevelOptions": options,
        "commentDisabled": crate::composio::find_string(&creator, "comment_disabled", 2).is_some(),
        "duetDisabled": false,
        "stitchDisabled": false,
        "maxVideoPostDurationSec": creator.get("max_video_post_duration_sec").cloned().unwrap_or(json!(0)),
    })))
}

async fn publish_content_social_inner(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    AppJson(body): AppJson<SocialPublishBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    let account = require_perm(&mut store, &headers, "content.publish")?;
    let ws_id = active_workspace_id(&store, &headers)?;
    // Gate on the workspace owner's plan; a member's personal plan must not
    // change another workspace's capabilities (and vice versa).
    if let Some(email) = account.as_deref() {
        let caller_plan = store
            .accounts
            .get(email)
            .map(|account| account.plan.as_str())
            .unwrap_or("free");
        let plan = store.workspace_owner_plan(&ws_id, caller_plan);
        if !crate::billing::allows_social_publish(&plan) {
            return Err(ApiError::forbidden(
                "social publishing is not included in this plan",
            ));
        }
    }
    if Store::scoped_workspace(&store.content_workspace, &id) != ws_id.as_str() {
        return Err(ApiError::not_found("content not found"));
    }
    let content = store
        .content
        .iter()
        .find(|content| content.id == id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("content not found"))?;

    let platform = if body.platform.trim().is_empty() {
        "facebook"
    } else {
        body.platform.trim()
    };
    if !matches!(
        platform,
        "facebook" | "instagram" | "threads" | "x" | "tiktok"
    ) {
        return Err(ApiError::bad_request(
            "supported publishing platforms: facebook, instagram, threads, x, tiktok",
        ));
    }

    // Retrying a successful publish must not create a second provider post.
    let publish_key = social_publish_key(&ws_id, &id, platform);
    if let Some(previous) = store.social_publishes.get(&publish_key).cloned() {
        return Ok(Json(json!(previous)));
    }

    let default_message = if content.excerpt.trim().is_empty() {
        content.title.clone()
    } else {
        format!("{}\n\n{}", content.title, content.excerpt)
    };
    let message = if body.message.trim().is_empty() {
        default_message
    } else {
        body.message.trim().to_string()
    };
    let link = body.link.trim();
    let link = if link.is_empty() {
        None
    } else {
        Some(link.to_string())
    };
    let with_link = |text: &str| match &link {
        Some(link) => format!("{text}\n\n{link}"),
        None => text.to_string(),
    };
    let composio = store.composio.clone();

    match platform {
        "facebook" => {
            if composio.configured() {
                let account = store
                    .workspace(&ws_id)
                    .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "meta"))
                    .and_then(|connection| connection.active_composio_account("facebook"))
                    .cloned()
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            "connect a Facebook Page with Composio before publishing",
                        )
                    })?;
                let owner = crate::composio::owner_id(&ws_id);
                let image_url = content
                    .hero_image_url
                    .trim()
                    .starts_with("https://")
                    .then(|| content.hero_image_url.clone());
                drop(store);
                let result = crate::social::publish_facebook_composio(
                    &composio,
                    &owner,
                    &account.connected_account_id,
                    &account.external_id,
                    &message,
                    link.as_deref(),
                    image_url.as_deref(),
                )
                .await
                .map_err(|error| {
                    ApiError::bad_request(&format!("facebook publish failed: {error}"))
                })?;
                return Ok(Json(json!(result)));
            }
            let page_id = store
                .workspace(&ws_id)
                .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "meta"))
                .filter(|connection| {
                    connection.status == "connected" && !connection.external_id.is_empty()
                })
                .map(|connection| connection.external_id.clone())
                .ok_or_else(|| ApiError::bad_request("connect a Meta Page before publishing"))?;
            let page_token = store
                .platform_token(&ws_id, "meta")
                .ok_or_else(|| ApiError::bad_request("connect a Meta Page before publishing"))?;
            let oauth = store.oauth.clone();
            let graph_base = oauth.graph_base.clone();
            drop(store);

            let result = crate::social::publish_facebook_page(
                oauth.http(),
                &graph_base,
                &page_id,
                &page_token,
                &message,
                link.as_deref(),
            )
            .await
            .map_err(|error| ApiError::bad_request(&format!("facebook publish failed: {error}")))?;
            Ok(Json(json!(result)))
        }
        "instagram" => {
            if content.hero_image_url.trim().is_empty() {
                return Err(ApiError::bad_request(
                    "Instagram publishing needs a public hero image on this content",
                ));
            }
            if composio.configured() {
                let account = store
                    .workspace(&ws_id)
                    .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "meta"))
                    .and_then(|connection| connection.active_composio_account("instagram"))
                    .cloned()
                    .ok_or_else(|| {
                        ApiError::bad_request("connect Instagram with Composio before publishing")
                    })?;
                let owner = crate::composio::owner_id(&ws_id);
                let image_url = content.hero_image_url.clone();
                let caption = with_link(&message);
                drop(store);
                let result = crate::social::publish_instagram_composio(
                    &composio,
                    &owner,
                    &account.connected_account_id,
                    &account.external_id,
                    &image_url,
                    &caption,
                )
                .await
                .map_err(|error| {
                    ApiError::bad_request(&format!("instagram publish failed: {error}"))
                })?;
                return Ok(Json(json!(result)));
            }
            let page_id = store
                .workspace(&ws_id)
                .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "meta"))
                .filter(|connection| {
                    connection.status == "connected" && !connection.external_id.is_empty()
                })
                .map(|connection| connection.external_id.clone())
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "connect a Meta Page with a linked Instagram account before publishing",
                    )
                })?;
            let has_publish_scope = store
                .workspace(&ws_id)
                .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "meta"))
                .is_some_and(|connection| {
                    connection
                        .scopes
                        .iter()
                        .any(|scope| scope == "instagram_content_publish")
                });
            if !has_publish_scope {
                return Err(ApiError::bad_request(
                    "reconnect Meta after enabling Instagram publishing (META_INSTAGRAM_PUBLISH=1 and instagram_content_publish approved)",
                ));
            }
            let page_token = store.platform_token(&ws_id, "meta").ok_or_else(|| {
                ApiError::bad_request(
                    "connect a Meta Page with a linked Instagram account before publishing",
                )
            })?;
            let oauth = store.oauth.clone();
            let graph_base = oauth.graph_base.clone();
            let image_url = content.hero_image_url.clone();
            let caption = with_link(&message);
            drop(store);

            let account = crate::social::fetch_instagram_business_account(
                oauth.http(),
                &graph_base,
                &page_id,
                &page_token,
            )
            .await
            .map_err(|error| {
                ApiError::bad_request(&format!("instagram account unavailable: {error}"))
            })?;
            let result = crate::social::publish_instagram_image(
                oauth.http(),
                &graph_base,
                &account.id,
                &account.username,
                &page_token,
                &image_url,
                &caption,
            )
            .await
            .map_err(|error| {
                ApiError::bad_request(&format!("instagram publish failed: {error}"))
            })?;
            Ok(Json(json!(result)))
        }
        "x" => {
            // X has no direct-OAuth path in Huuk: publishing always goes
            // through the workspace's Composio account.
            if !composio.configured() {
                return Err(ApiError::bad_request(
                    "connect an X account with Composio before publishing",
                ));
            }
            let account = store
                .workspace(&ws_id)
                .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "x"))
                .and_then(|connection| connection.active_composio_account("twitter"))
                .cloned()
                .ok_or_else(|| {
                    ApiError::bad_request("connect an X account with Composio before publishing")
                })?;
            let owner = crate::composio::owner_id(&ws_id);
            let text = with_link(&message);
            drop(store);
            let result = crate::social::publish_x_composio(
                &composio,
                &owner,
                &account.connected_account_id,
                &text,
            )
            .await
            .map_err(|error| ApiError::bad_request(&format!("x publish failed: {error}")))?;
            Ok(Json(json!(result)))
        }
        "tiktok" => {
            // TikTok has no direct-OAuth publish path in Huuk: publishing
            // always goes through the workspace's Composio account via
            // PULL_FROM_URL, so the content needs a public video URL.
            if !composio.configured() {
                return Err(ApiError::bad_request(
                    "connect a TikTok account with Composio before publishing",
                ));
            }
            let account = store
                .workspace(&ws_id)
                .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "tiktok"))
                .and_then(|connection| connection.active_composio_account("tiktok"))
                .cloned()
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "connect a TikTok account with Composio before publishing",
                    )
                })?;
            let owner = crate::composio::owner_id(&ws_id);
            let caption = with_link(&message);
            let video_url = content.video_url.clone();
            let opts = crate::social::TikTokPublishOpts {
                privacy_level: body.privacy_level.clone(),
                disable_comment: body.disable_comment,
                disable_duet: body.disable_duet,
                disable_stitch: body.disable_stitch,
                brand_content_toggle: body.brand_content_toggle,
                brand_organic_toggle: body.brand_organic_toggle,
                inbox: body.inbox,
            };
            drop(store);
            let result = crate::social::publish_tiktok_composio(
                &composio,
                &owner,
                &account.connected_account_id,
                &video_url,
                &caption,
                &opts,
            )
            .await
            .map_err(|error| map_publish_error("tiktok", &error))?;
            Ok(Json(json!(result)))
        }
        _ => {
            if composio.configured() {
                let account = store
                    .workspace(&ws_id)
                    .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "threads"))
                    .and_then(|connection| connection.active_composio_account("threads"))
                    .cloned()
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            "connect a Threads account with Composio before publishing",
                        )
                    })?;
                let owner = crate::composio::owner_id(&ws_id);
                let text = with_link(&message);
                let image_url = content
                    .hero_image_url
                    .trim()
                    .starts_with("https://")
                    .then(|| content.hero_image_url.clone());
                drop(store);
                let result = crate::social::publish_threads_composio(
                    &composio,
                    &owner,
                    &account.connected_account_id,
                    &text,
                    image_url.as_deref(),
                )
                .await
                .map_err(|error| {
                    ApiError::bad_request(&format!("threads publish failed: {error}"))
                })?;
                return Ok(Json(json!(result)));
            }
            let connection = store
                .workspace(&ws_id)
                .and_then(|workspace| workspace.connections.iter().find(|c| c.id == "threads"))
                .filter(|connection| connection.status == "connected")
                .cloned()
                .ok_or_else(|| {
                    ApiError::bad_request("connect a Threads account before publishing")
                })?;
            let access_token = store.platform_token(&ws_id, "threads").ok_or_else(|| {
                ApiError::bad_request("connect a Threads account before publishing")
            })?;
            let oauth = store.oauth.clone();
            let graph_base = crate::oauth::threads_graph_base();
            let text = with_link(&message);
            // Threads supports text-only posts; only attach a hero image when
            // it is already a public URL (relative CMS paths are not fetchable
            // by Threads).
            let image_url = content
                .hero_image_url
                .trim()
                .starts_with("https://")
                .then(|| content.hero_image_url.clone());
            drop(store);

            let result = crate::social::publish_threads(
                oauth.http(),
                &graph_base,
                &connection.external_id,
                &connection.handle,
                &access_token,
                &text,
                image_url.as_deref(),
            )
            .await
            .map_err(|error| ApiError::bad_request(&format!("threads publish failed: {error}")))?;
            Ok(Json(json!(result)))
        }
    }
}

// ---- public delivery (published content only) ----

// The public reader has no tenant identifier yet. The index stays limited to
// the default workspace so shared `/read` does not mix every tenant's feed;
// published direct links are resolved globally because content slugs are
// already unique across the store.
pub async fn list_public_content(State(s): State<AppState>) -> Json<Vec<ContentSummary>> {
    let mut store = s.write().await;
    if promote_due_scheduled(&mut store) {
        crate::realtime::bump();
    }
    let mut rows: Vec<ContentSummary> = store
        .content
        .iter()
        .filter(|c| {
            c.status == "published"
                && Store::scoped_workspace(&store.content_workspace, &c.id) == DEFAULT_WORKSPACE_ID
        })
        .map(Content::summary)
        .collect();
    rows.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    Json(rows)
}

pub async fn get_public_content(
    State(s): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut store = s.write().await;
    if promote_due_scheduled(&mut store) {
        crate::realtime::bump();
    }
    let content = store
        .content
        .iter()
        .find(|c| c.slug == slug && c.status == "published")
        .ok_or_else(|| ApiError::not_found("content not found"))?;
    Ok(Json(json!({
        "id": content.id,
        "title": content.title,
        "slug": content.slug,
        "kind": content.kind,
        "body": content.body,
        "excerpt": content.excerpt,
        "heroImageUrl": content.hero_image_url,
        "tags": content.tags,
        "author": content.author,
        "publishedAt": content.published_at,
        "updatedAt": content.updated_at,
    })))
}

// ---- client onboarding: admin-created accounts ----

/// Creates a sign-in account and (if needed) its directory entry, so an admin
/// can onboard a client without opening public registration. When no password
/// is supplied, one is generated and returned exactly once.
pub async fn create_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    AppJson(body): AppJson<NewAccountBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    validate_len("name", &name, MAX_TEXT)?;
    let email = body.email.trim().to_lowercase();
    if email.len() > 254 || !email.contains('@') || email.starts_with('@') || email.ends_with('@') {
        return Err(ApiError::bad_request("a valid email is required"));
    }
    let role = if body.role.trim().is_empty() {
        "Viewer".to_string()
    } else {
        body.role.trim().to_string()
    };
    let password_input = body.password.clone().unwrap_or_default();
    let generated = password_input.is_empty();
    let password = if generated {
        format!("cp-{}", crate::store::random_hex(6))
    } else {
        validate_password("password", &password_input)?;
        password_input
    };

    let username;
    {
        let mut store = s.write().await;
        let caller = require_perm(&mut store, &headers, "users.manage")?;
        if store.accounts.len() >= MAX_ACCOUNTS {
            return Err(ApiError::forbidden("account limit reached (max 20)"));
        }
        if !store.setup.roles.iter().any(|r| r.name == role) {
            return Err(ApiError::bad_request(&format!("unknown role '{role}'")));
        }
        ensure_can_grant(&store, caller.as_deref(), &role_permissions(&store, &role))?;
        if store.accounts.contains_key(&email) {
            return Err(ApiError::conflict("email already registered"));
        }
        let requested_username = body.username.as_deref().unwrap_or_default();
        username = if requested_username.trim().is_empty() {
            // Older admin clients did not send a username; derive one from the
            // email instead of rejecting the request.
            store.unique_username(&email, Some(&email))
        } else {
            normalize_username(requested_username).map_err(|msg| ApiError::bad_request(&msg))?
        };
        if store.email_for_username(&username).is_some() {
            return Err(ApiError::conflict("username already taken"));
        }
        // Directory rows are only mutated in the final critical section below,
        // once the password hash exists and every check can no longer fail.
    }

    let password_for_hash = password.clone();
    let password_hash = tokio::task::spawn_blocking(move || hash_password(&password_for_hash))
        .await
        .map_err(|_| ApiError::internal("password hashing failed"))?;

    let mut store = s.write().await;
    if store.accounts.contains_key(&email) {
        return Err(ApiError::conflict("email already registered"));
    }
    if store.accounts.len() >= MAX_ACCOUNTS {
        return Err(ApiError::forbidden("account limit reached (max 20)"));
    }
    if store.email_for_username(&username).is_some() {
        return Err(ApiError::conflict("username already taken"));
    }
    // Display names may repeat; username is the unique directory key. Do this
    // together with the account insert so a failed request cannot strand a
    // privileged directory row that a later account would inherit.
    if let Some(user) = store
        .setup
        .users
        .iter_mut()
        .find(|u| u.username.as_deref() == Some(username.as_str()))
    {
        user.name = name.clone();
        user.role = role.clone();
    } else if let Some(user) = store
        .setup
        .users
        .iter_mut()
        .find(|u| u.username.is_none() && u.name.eq_ignore_ascii_case(&name))
    {
        user.name = name.clone();
        user.role = role.clone();
        user.username = Some(username.clone());
    } else {
        store.setup.users.push(User {
            name: name.clone(),
            role: role.clone(),
            username: Some(username.clone()),
        });
    }
    store.accounts.insert(
        email.clone(),
        Account {
            name: name.clone(),
            username: username.clone(),
            email: email.clone(),
            password_hash,
            email_verified: false,
            plan: "free".into(),
            last_active: None,
        },
    );
    tracing::info!(email = %email, username = %username, role = %role, "account created by admin");
    Ok(Json(json!({
        "ok": true,
        "account": { "name": name, "username": username, "email": email, "role": role, "sessions": 0 },
        "temporaryPassword": if generated { Some(password) } else { None },
    })))
}

// ---- built SPA serving (no-Docker deployment) ----

/// Fallback for every unmatched route: JSON 404 under `/api`, otherwise the
/// built SPA (or the JSON envelope when no `STATIC_DIR` is configured).
pub async fn serve_fallback(static_dir: Option<std::path::PathBuf>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path == "/api" || path.starts_with("/api/") {
        return ApiError::not_found("route not found").into_response();
    }
    let Some(dir) = static_dir else {
        return ApiError::not_found("route not found").into_response();
    };
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let mut response = (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(crate::error::ApiErrorResponse::new(
                "METHOD_NOT_ALLOWED",
                "method not allowed",
            )),
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    serve_static_file(&dir, &path).await
}

async fn serve_static_file(dir: &std::path::Path, url_path: &str) -> Response {
    let relative = url_path.trim_start_matches('/');
    // Reject traversal attempts (literal or percent-encoded separators/dots).
    let suspicious = relative.split('/').any(|segment| {
        let lower = segment.to_ascii_lowercase();
        segment == ".."
            || lower.contains("%2e")
            || lower.contains("%2f")
            || lower.contains("%5c")
            || segment.contains('\\')
    });
    if relative.contains('\0') || suspicious {
        return ApiError::not_found("not found").into_response();
    }

    let requested = if relative.is_empty() {
        dir.join("index.html")
    } else {
        dir.join(relative)
    };
    let mut file = requested.clone();
    let exists = tokio::fs::metadata(&file)
        .await
        .map(|meta| meta.is_file())
        .unwrap_or(false);
    if !exists {
        // Client-side routes fall back to the app shell; missing assets stay 404.
        if std::path::Path::new(relative).extension().is_some() {
            return ApiError::not_found("not found").into_response();
        }
        file = dir.join("index.html");
    }

    match tokio::fs::read(&file).await {
        Ok(bytes) => {
            let name = file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let mut response = Response::new(Body::from(bytes));
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(mime_for(name)),
            );
            // Cache by the file actually served: a client-side route resolved
            // to index.html must never inherit the 1-hour static-file cache.
            let cache = if name == "index.html" {
                "no-store"
            } else {
                cache_for(relative)
            };
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
            response
        }
        Err(_) => ApiError::not_found("not found").into_response(),
    }
}

fn mime_for(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn cache_for(relative_path: &str) -> &'static str {
    if relative_path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if relative_path.is_empty() || relative_path.ends_with(".html") {
        "no-cache"
    } else {
        "public, max-age=3600"
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    fn gif(w: u16, h: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&w.to_le_bytes());
        bytes.extend_from_slice(&h.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        // APP0 segment to exercise segment skipping.
        bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        bytes.extend_from_slice(b"JFIF\0");
        bytes.extend_from_slice(&[0; 9]);
        // SOF0 with dimensions.
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    fn webp_vp8x(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8X");
        bytes.extend_from_slice(&[10, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        let w = w - 1;
        let h = h - 1;
        bytes.extend_from_slice(&[w as u8, (w >> 8) as u8, (w >> 16) as u8]);
        bytes.extend_from_slice(&[h as u8, (h >> 8) as u8, (h >> 16) as u8]);
        bytes
    }

    #[test]
    fn dimensions_are_read_from_every_supported_header() {
        assert_eq!(image_dimensions("a.png", &png(640, 480)), Some((640, 480)));
        assert_eq!(image_dimensions("a.gif", &gif(320, 200)), Some((320, 200)));
        assert_eq!(
            image_dimensions("a.jpg", &jpeg(1200, 630)),
            Some((1200, 630))
        );
        assert_eq!(image_dimensions("a.jpeg", &jpeg(10, 20)), Some((10, 20)));
        assert_eq!(
            image_dimensions("a.webp", &webp_vp8x(800, 600)),
            Some((800, 600))
        );
        assert_eq!(image_dimensions("a.png", b"not an image"), None);
        assert_eq!(image_dimensions("a.bmp", &png(1, 1)), None);
    }

    #[test]
    fn bounds_are_enforced_for_every_brand_image() {
        assert!(check_image_bounds("logo", 500, 500).is_ok());
        assert!(check_image_bounds("logo", 32, 32).is_ok());
        assert!(check_image_bounds("moodboard", 320, 240).is_ok());
        let small = message(check_image_bounds("logo", 16, 16).unwrap_err());
        assert!(small.contains("at least 32×32"), "{small}");
        let big = message(check_image_bounds("logo", 501, 501).unwrap_err());
        assert!(big.contains("at most 500×500"), "{big}");
        let wide = message(check_image_bounds("moodboard", 900, 200).unwrap_err());
        assert!(wide.contains("at most 500×500"), "{wide}");

        let unknown = message(check_image_bounds("banner", 400, 400).unwrap_err());
        assert!(unknown.contains("logo, moodboard or cover"), "{unknown}");
    }

    fn message(error: crate::error::ApiError) -> String {
        use crate::error::ApiError;
        match error {
            ApiError::NotFound(m)
            | ApiError::BadRequest(m)
            | ApiError::Unauthorized(m)
            | ApiError::Forbidden(m)
            | ApiError::Conflict(m)
            | ApiError::BadGateway(m)
            | ApiError::PayloadTooLarge(m)
            | ApiError::TooManyRequests(m)
            | ApiError::NotImplemented(m)
            | ApiError::Internal(m) => m,
        }
    }
}
