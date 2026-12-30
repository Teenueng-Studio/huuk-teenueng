//! In-memory state + ids/timestamps, with optional durable JSON snapshots.
//!
//! The store is the single source of truth for every handler (`AppState` wraps
//! it in an `RwLock`). `Store::save_to` writes an atomic snapshot and
//! `Store::load_or_seed` restores one, so a deployment can survive restarts
//! without a database; swapping in a repository later keeps the same surface.
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::model::*;

/// How long a session token stays valid.
pub const SESSION_TTL_DAYS: i64 = 7;

/// How long an expired/revoked review link and its comments are retained for
/// audit before the ephemeral sweep removes them.
pub const REVIEW_RETENTION_DAYS: i64 = 30;

/// Maximum live sessions kept per account (oldest are evicted first).
pub const MAX_SESSIONS_PER_ACCOUNT: usize = 20;

/// Failed logins allowed per account inside [`LOGIN_WINDOW_MIN`] before lockout.
pub const LOGIN_MAX_FAILURES: u32 = 10;
/// Hard cap on failed-login bookkeeping entries (distinct email|IP pairs).
pub const MAX_LOGIN_ATTEMPTS: usize = 10_000;

/// Sliding window for the failed-login lockout.
pub const LOGIN_WINDOW_MIN: i64 = 15;

/// Password length limits (Argon2 hashing cost grows with input size).
pub const PASSWORD_MIN_CHARS: usize = 12;
pub const PASSWORD_MAX_CHARS: usize = 256;

/// Username length limits (stored lowercase, unique per deployment).
pub const USERNAME_MIN_CHARS: usize = 3;
pub const USERNAME_MAX_CHARS: usize = 30;

/// Snapshot format version — bump when the persisted shape changes.
/// v2 moved brand + connections into per-workspace containers.
pub const SNAPSHOT_VERSION: u32 = 2;

/// Id of the workspace created for snapshots that predate workspaces.
pub const DEFAULT_WORKSPACE_ID: &str = "ws-default";

/// Hard cap on sign-in accounts for this deployment.
pub const MAX_ACCOUNTS: usize = 20;

/// Internal sign-in credentials. Never serialized into an API response — the
/// wire-facing user is always `model::User { name, role }`. The snapshot file
/// does contain password hashes; keep it owner-readable only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// Display label. Duplicates are allowed; usernames are the identity.
    pub name: String,
    /// Unique sign-in handle (lowercase). Backfilled for older snapshots.
    #[serde(default)]
    pub username: String,
    pub email: String,
    pub password_hash: String,
    /// True when a verified identity provider or the operator proved this
    /// address. Password self-registration starts false: a later verified
    /// social login then evicts a password set by a pre-registrant.
    #[serde(default)]
    pub email_verified: bool,
    /// SaaS package for this account ("free", "pro", "business").
    #[serde(default = "default_plan")]
    pub plan: String,
    /// Last successful sign-in ("YYYY-MM-DD HH:MM"). Used to hand pre-ownership
    /// workspaces to the account that actually used the deployment.
    #[serde(default)]
    pub last_active: Option<String>,
}

fn default_plan() -> String {
    "free".to_string()
}

/// Trims, lowercases and validates a chosen username. Errors are user-facing:
/// they explain the allowed shape without leaking internals.
pub fn normalize_username(raw: &str) -> Result<String, String> {
    let value = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < USERNAME_MIN_CHARS {
        return Err(format!(
            "username must be at least {USERNAME_MIN_CHARS} characters"
        ));
    }
    if chars.len() > USERNAME_MAX_CHARS {
        return Err(format!(
            "username must be at most {USERNAME_MAX_CHARS} characters"
        ));
    }
    let first = chars.first().copied().unwrap_or_default();
    let last = chars.last().copied().unwrap_or_default();
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return Err("username must start and end with a letter or number".into());
    }
    if !chars
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(
            "username may only contain letters, numbers, dots, underscores and dashes".into(),
        );
    }
    Ok(value)
}

/// Best-effort slug from a display name or email local part, used when the
/// caller did not pick a username (OAuth, legacy snapshots, admin API).
pub fn generated_username(raw: &str) -> String {
    let mut out = String::new();
    let mut previous_sep = false;
    for c in raw
        .trim()
        .trim_start_matches('@')
        .to_ascii_lowercase()
        .chars()
    {
        let ch = if c.is_ascii_alphanumeric() { c } else { '-' };
        if ch == '-' || ch == '.' || ch == '_' {
            if out.is_empty() || previous_sep {
                continue;
            }
            previous_sep = true;
            out.push('-');
        } else {
            previous_sep = false;
            out.push(ch);
        }
        if out.len() >= USERNAME_MAX_CHARS {
            break;
        }
    }
    let trimmed = out
        .trim_matches(|c| matches!(c, '-' | '.' | '_'))
        .to_string();
    if trimmed.len() >= USERNAME_MIN_CHARS {
        trimmed
    } else {
        "user".to_string()
    }
}

/// Appends a numeric suffix until the candidate is unused. Inputs are already
/// sanitized, so truncation stays on ASCII boundaries.
fn unique_username_from(base: &str, taken: &HashSet<String>) -> String {
    let base = if base.len() >= USERNAME_MIN_CHARS {
        base.to_string()
    } else {
        "user".to_string()
    };
    if !taken.contains(&base) {
        return base;
    }
    for n in 2..=9999u32 {
        let suffix = format!("-{n}");
        let keep = USERNAME_MAX_CHARS.saturating_sub(suffix.len()).max(1);
        let stem = &base[..base.len().min(keep)];
        let candidate = format!("{stem}{suffix}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    let suffix = format!("-{}", random_hex(4));
    let keep = USERNAME_MAX_CHARS.saturating_sub(suffix.len()).max(1);
    format!("{}{suffix}", &base[..base.len().min(keep)])
}

/// An active login session. The account is identified by email — display names
/// are only labels, so two accounts can never share one identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub email: String,
    pub expires: DateTime<Utc>,
}

/// Failed-login bookkeeping for one account.
#[derive(Debug, Clone)]
pub struct LoginAttempt {
    pub failures: u32,
    pub window_start: DateTime<Utc>,
}

pub struct Store {
    pub setup: SetupConfig,
    pub posts: Vec<Post>,
    pub ideas: Vec<Idea>,
    pub hashtags: Vec<HashtagGroup>,
    pub metrics: Vec<Metric>,
    pub txns: Vec<Txn>,
    /// Workspaces own the brand identity and the social connections. At least
    /// one always exists; the first one is the fallback when a request does
    /// not send `X-Workspace-Id`.
    pub workspaces: Vec<Workspace>,
    /// CMS content items (articles/pages/notes) with revision history.
    pub content: Vec<Content>,
    /// Marketing campaigns (brief, schedule window, targets, linked content).
    pub campaigns: Vec<Campaign>,
    /// Public review links (token hashes only) with client comments/decisions.
    pub reviews: Vec<ReviewLink>,
    /// Owning workspace for each entity. Kept beside the model rows so the
    /// public DTOs stay unchanged while every tenant sees only its own data.
    pub post_workspace: HashMap<String, String>,
    pub idea_workspace: HashMap<String, String>,
    pub hashtag_workspace: HashMap<String, String>,
    /// Keyed by [`Store::metric_key`] (`post_id:platform`).
    pub metric_workspace: HashMap<String, String>,
    pub txn_workspace: HashMap<String, String>,
    pub content_workspace: HashMap<String, String>,
    pub campaign_workspace: HashMap<String, String>,
    /// Lowercased email → account (internal only, never serialized).
    pub accounts: HashMap<String, Account>,
    /// Session token → session (random 64-char hex tokens, 7-day TTL).
    pub sessions: HashMap<String, Session>,
    /// OAuth client credentials + URLs (from env; empty ⇒ mock mode).
    pub oauth: crate::oauth::OauthSettings,
    /// Composio project settings (from env; empty ⇒ direct-OAuth/mock mode).
    pub composio: crate::composio::ComposioSettings,
    pub pugu: crate::pugu::PuguSettings,
    /// Brand Brain cache per linked workspace (memory-only; refetched after a
    /// restart, stale copy served on Pugu outages).
    pub pugu_brain: HashMap<String, crate::pugu_brain::CachedBrain>,
    /// Pugu calendar row sync state, keyed `{workspace_id}:{huukId}`
    /// (memory-only; rebuilt by push/pull, never persisted).
    pub pugu_rows: HashMap<String, crate::pugu_sync::PuguRowSync>,
    /// Last successful Pugu pull per workspace, RFC3339 (used as `updated_since`).
    pub pugu_last_poll: HashMap<String, String>,
    /// Pending write-back overrides (e.g. failed social publishes), keyed
    /// `{workspace_id}:{huukId}`. Applied on the next push, then cleared.
    pub pugu_pending: HashMap<String, crate::pugu_sync::PendingWrite>,
    /// Successful social publishes keyed `{workspace}:{content}:{platform}`.
    /// A retry returns the stored permalink instead of posting again.
    pub social_publishes: HashMap<String, crate::social::SocialPublishResult>,
    /// Bounded audit trail of Pugu write attempts, newest last.
    pub pugu_audit: std::collections::VecDeque<crate::pugu_sync::PuguAudit>,
    /// Pending Composio Connect Link attempts (memory-only, never persisted).
    pub composio_pending: HashMap<String, crate::composio::PendingConnect>,
    /// Active Composio session MCP endpoints (memory-only; a restart leaves
    /// them valid at Composio but out of the settings list).
    pub mcp_sessions: HashMap<String, crate::mcp::McpSessionRef>,
    /// Pending OAuth `state` values (CSRF protection).
    pub oauth_states: HashMap<String, crate::oauth::OAuthState>,
    /// Pending OAuth page picks (memory-only, never persisted): connect flows
    /// that returned several Pages and wait for the user to choose one.
    pub oauth_picks: HashMap<String, crate::oauth::PendingPick>,
    /// Provider access tokens for connected platforms (internal only; tokens
    /// are never sent to the browser). This map is the in-memory working copy;
    /// `platform_tokens_enc` holds the sealed form that is persisted.
    pub platform_tokens: HashMap<String, String>,
    /// Sealed provider tokens (`{workspace}:{platform}` → ChaCha20-Poly1305
    /// blob), persisted in the snapshot. See `crate::secrets`.
    pub platform_tokens_enc: HashMap<String, String>,
    /// Salt for the token-sealing key (hex, persisted). Regenerated only when
    /// a snapshot does not carry one.
    pub token_salt: String,
    /// Derived token-sealing key. `None` when `ADMIN_TOKEN` is unset/short
    /// (demo mode) — tokens then stay in memory, as before.
    pub token_sealing_key: Option<[u8; 32]>,
    /// Failed-login counters (internal, in-memory only).
    pub login_attempts: HashMap<String, LoginAttempt>,
    /// True when the server runs with the wireframe demo accounts/seed.
    pub demo_mode: bool,
    /// Whether `POST /api/auth/register` is open.
    pub allow_registration: bool,
    /// Optional operator recovery token (`X-Admin-Token` header) for lockout recovery.
    pub admin_token: Option<String>,
    /// Directory for uploaded brand fonts (set at boot; `None` disables them).
    pub fonts_dir: Option<PathBuf>,
    /// Uploaded brand images (logos, moodboard), beside the snapshot.
    pub images_dir: Option<PathBuf>,
    /// Optional R2 bucket for uploads. When present it replaces the local
    /// `fonts_dir`/`images_dir` paths for reads and writes.
    pub r2: Option<crate::storage::R2Store>,
    /// Optional PostgreSQL connection pool for durable persistence and `/healthz`.
    pub db: Option<sqlx::PgPool>,
}

/// Debug output is deliberately redacted: the store holds provider tokens,
/// the operator recovery token, the sealing key and password hashes. A panic
/// or a future `tracing::debug!(?store)` must not print them.
impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("demo_mode", &self.demo_mode)
            .field("auth_required", &self.setup.auth_required)
            .field("accounts", &self.accounts.len())
            .field("sessions", &self.sessions.len())
            .field("workspaces", &self.workspaces.len())
            .field("posts", &self.posts.len())
            .field("content", &self.content.len())
            .field("campaigns", &self.campaigns.len())
            .field("reviews", &self.reviews.len())
            .field("platform_tokens", &self.platform_tokens.len())
            .field("sealed_tokens", &self.platform_tokens_enc.len())
            .field("oauth_states", &self.oauth_states.len())
            .field("oauth_picks", &self.oauth_picks.len())
            .field("composio_pending", &self.composio_pending.len())
            .field("mcp_sessions", &self.mcp_sessions.len())
            .field("database", &self.db.is_some())
            .field("r2", &self.r2.is_some())
            .finish_non_exhaustive()
    }
}

/// Hashes a password with Argon2id (default params); returns a PHC string.
pub fn hash_password(pw: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .unwrap_or_default()
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(pw.as_bytes(), &parsed)
        .is_ok()
}

/// A constant Argon2 hash used to equalize login timing for unknown emails, so
/// the endpoint does not reveal whether an account exists.
pub fn dummy_password_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| hash_password("timing-equalization-placeholder"))
}

/// `bytes` random bytes rendered as lowercase hex.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// A 32-byte random token rendered as 64 lowercase hex characters.
pub fn session_token() -> String {
    random_hex(32)
}

/// Storage key for a session: the token is hashed so the snapshot can keep
/// sessions across restarts without ever holding a usable bearer token.
pub fn session_key(token: &str) -> String {
    use blake2::digest::{Update, VariableOutput};
    let mut out = [0u8; 32];
    if let Ok(mut hasher) = blake2::Blake2bVar::new(32) {
        hasher.update(token.as_bytes());
        let _ = hasher.finalize_variable(&mut out);
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// Collision-resistant identifiers: prefix + 16 random hex chars (64-bit).
pub fn uid(prefix: &str) -> String {
    format!("{prefix}-{}", random_hex(8))
}

pub fn stamp() -> String {
    Utc::now().format("%Y-%m-%d %H:%M").to_string()
}

pub fn plus_days(days: i64) -> String {
    (Utc::now() + Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

#[allow(clippy::too_many_arguments)]
fn post(
    id: &str,
    month: u32,
    year: u32,
    topic: &str,
    pillar: &str,
    format: &str,
    date: &str,
    time: &str,
    status: &str,
    hook: &str,
    caption: &str,
    cta: &str,
    group: &str,
    tags: &[&str],
    done: bool,
    platforms: &[&str],
) -> Post {
    Post {
        id: id.into(),
        month,
        year,
        topic: topic.into(),
        pillar: pillar.into(),
        format: format.into(),
        goal: "10K subscribe".into(),
        date: Some(date.into()),
        time: time.into(),
        status: status.into(),
        hook: hook.into(),
        caption: caption.into(),
        cta: cta.into(),
        hashtag_group: group.into(),
        hashtags: tags.iter().map(|s| s.to_string()).collect(),
        image_url: String::new(),
        note: String::new(),
        done,
        platforms: platforms.iter().map(|s| s.to_string()).collect(),
        locked_by: None,
        locked_by_key: None,
    }
}

/// Demo live mirror: the Meta seed connection with a few mirrored posts so the
/// wireframe shows the "Live" sections without a real refresh.
fn seed_live() -> crate::model::LiveData {
    let fetched = Utc::now().timestamp();
    let post = |id: &str,
                platform: &str,
                kind: &str,
                caption: &str,
                date: &str,
                likes: u64,
                comments: u64,
                shares: u64,
                views: u64| {
        crate::model::LivePost {
            id: id.into(),
            platform: platform.into(),
            kind: kind.into(),
            caption: caption.into(),
            media_url: String::new(),
            thumbnail_url: String::new(),
            permalink: format!("https://www.facebook.com/{id}"),
            created_at: date.into(),
            likes,
            comments,
            shares,
            views,
            reactions: Default::default(),
            reach: 0,
            saves: 0,
            clicks: 0,
            link_clicks: 0,
            video_length: 0,
            video_avg_watch_time: 0.0,
            attachment_title: String::new(),
            link_url: String::new(),
            fetched_at: fetched,
        }
    };
    crate::model::LiveData {
        fetched_at: Some(fetched),
        accounts: vec![
            crate::model::LiveAccount {
                platform: "meta".into(),
                id: "102400000000001".into(),
                username: "Studio Channel".into(),
                followers: 4_820,
                posts: 214,
                engagements: 312,
                net_follows: 46,
                page_views: 1_240,
                video_views: 5_400,
            },
            crate::model::LiveAccount {
                platform: "instagram".into(),
                id: "17841400000000001".into(),
                username: "studio.channel".into(),
                followers: 3_140,
                posts: 128,
                engagements: 0,
                net_follows: 0,
                page_views: 0,
                video_views: 0,
            },
        ],
        posts: vec![
            post(
                "102400000000001_9001",
                "meta",
                "photo",
                "Behind the scenes of the spring shoot.",
                "2026-03-01T06:00:00+0000",
                214,
                18,
                6,
                0,
            ),
            post(
                "102400000000001_9002",
                "meta",
                "video",
                "60-second studio tour.",
                "2026-02-26T09:30:00+0000",
                132,
                9,
                4,
                5_400,
            ),
            post(
                "17841400000000001_7001",
                "instagram",
                "reel",
                "Slow living, honest reviews.",
                "2026-02-24T12:00:00+0000",
                96,
                7,
                0,
                3_100,
            ),
        ],
        error: String::new(),
    }
}

/// Demo ads mirror: one account, two campaigns with settings + insights, so
/// the Campaigns page has real shapes to render without a Graph connection.
fn seed_ads() -> crate::model::AdsData {
    use crate::model::{Ad, AdAccount, AdCampaign, AdInsight, AdSet, AdsData};
    let fetched = Utc::now().timestamp();
    AdsData {
        fetched_at: Some(fetched),
        accounts: vec![AdAccount {
            id: "act_102400000000001".into(),
            name: "Studio Channel Ads".into(),
            status: "active".into(),
            currency: "THB".into(),
            timezone: "Asia/Bangkok".into(),
            business: "Studio Channel".into(),
        }],
        campaigns: vec![
            AdCampaign {
                id: "cmp-ads-1".into(),
                account_id: "act_102400000000001".into(),
                name: "Spring Collection — Traffic".into(),
                objective: "OUTCOME_TRAFFIC".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                buying_type: "AUCTION".into(),
                daily_budget: 50_000,
                budget_remaining: 32_000,
                bid_strategy: "LOWEST_COST_WITHOUT_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-02-20T02:00:00+0000".into(),
                created_time: "2026-02-18T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-2".into(),
                account_id: "act_102400000000001".into(),
                name: "Reels Engagement — Paused".into(),
                objective: "OUTCOME_ENGAGEMENT".into(),
                status: "PAUSED".into(),
                effective_status: "PAUSED".into(),
                buying_type: "AUCTION".into(),
                lifetime_budget: 300_000,
                budget_remaining: 120_000,
                bid_strategy: "LOWEST_COST_WITH_BID_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-02-10T02:00:00+0000".into(),
                created_time: "2026-02-08T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-3".into(),
                account_id: "act_102400000000001".into(),
                name: "October Launch — Sales".into(),
                objective: "OUTCOME_SALES".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                buying_type: "AUCTION".into(),
                daily_budget: 80_000,
                budget_remaining: 61_500,
                bid_strategy: "LOWEST_COST_WITHOUT_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-10-01T02:00:00+0000".into(),
                created_time: "2026-09-28T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-4".into(),
                account_id: "act_102400000000001".into(),
                name: "Retargeting — Warm Audience".into(),
                objective: "OUTCOME_TRAFFIC".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                buying_type: "AUCTION".into(),
                daily_budget: 35_000,
                budget_remaining: 21_000,
                bid_strategy: "LOWEST_COST_WITHOUT_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-10-03T02:00:00+0000".into(),
                created_time: "2026-10-01T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-5".into(),
                account_id: "act_102400000000001".into(),
                name: "Reels Boost — October".into(),
                objective: "OUTCOME_ENGAGEMENT".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                buying_type: "AUCTION".into(),
                daily_budget: 45_000,
                budget_remaining: 33_500,
                bid_strategy: "LOWEST_COST_WITH_BID_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-10-05T02:00:00+0000".into(),
                created_time: "2026-10-03T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-6".into(),
                account_id: "act_102400000000001".into(),
                name: "Subscriber Growth — TH".into(),
                objective: "OUTCOME_LEAD_GENERATION".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                buying_type: "AUCTION".into(),
                daily_budget: 60_000,
                budget_remaining: 48_000,
                bid_strategy: "LOWEST_COST_WITHOUT_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-10-08T02:00:00+0000".into(),
                created_time: "2026-10-06T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-7".into(),
                account_id: "act_102400000000001".into(),
                name: "Holiday Teaser — Awareness".into(),
                objective: "OUTCOME_AWARENESS".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                buying_type: "AUCTION".into(),
                lifetime_budget: 200_000,
                budget_remaining: 152_000,
                bid_strategy: "LOWEST_COST_WITHOUT_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-10-12T02:00:00+0000".into(),
                created_time: "2026-10-10T04:00:00+0000".into(),
                ..Default::default()
            },
            AdCampaign {
                id: "cmp-ads-8".into(),
                account_id: "act_102400000000001".into(),
                name: "Evergreen Promo — Paused".into(),
                objective: "OUTCOME_SALES".into(),
                status: "PAUSED".into(),
                effective_status: "PAUSED".into(),
                buying_type: "AUCTION".into(),
                lifetime_budget: 150_000,
                budget_remaining: 90_000,
                bid_strategy: "LOWEST_COST_WITH_BID_CAP".into(),
                special_ad_categories: vec!["NONE".into()],
                start_time: "2026-09-15T02:00:00+0000".into(),
                created_time: "2026-09-13T04:00:00+0000".into(),
                ..Default::default()
            },
        ],
        adsets: vec![
            AdSet {
                id: "adset-1".into(),
                campaign_id: "cmp-ads-1".into(),
                name: "Bangkok 25-45".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                optimization_goal: "LINK_CLICKS".into(),
                billing_event: "IMPRESSIONS".into(),
                start_time: "2026-02-20T02:00:00+0000".into(),
                targeting: "25-45 · TH · 3 interests".into(),
                promoted_object: "page 102400000000001".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-2".into(),
                campaign_id: "cmp-ads-2".into(),
                name: "Reels viewers".into(),
                status: "PAUSED".into(),
                effective_status: "PAUSED".into(),
                optimization_goal: "POST_ENGAGEMENT".into(),
                billing_event: "IMPRESSIONS".into(),
                targeting: "18-34 · TH".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-3".into(),
                campaign_id: "cmp-ads-3".into(),
                name: "Bangkok shoppers".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                optimization_goal: "OFFSITE_CONVERSIONS".into(),
                billing_event: "IMPRESSIONS".into(),
                start_time: "2026-10-01T02:00:00+0000".into(),
                targeting: "25-44 · TH · 4 interests".into(),
                promoted_object: "page 102400000000001".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-4".into(),
                campaign_id: "cmp-ads-4".into(),
                name: "Site visitors 30d".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                optimization_goal: "LINK_CLICKS".into(),
                billing_event: "IMPRESSIONS".into(),
                start_time: "2026-10-03T02:00:00+0000".into(),
                targeting: "18-44 · TH · retargeting".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-5".into(),
                campaign_id: "cmp-ads-5".into(),
                name: "Reels engagers".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                optimization_goal: "POST_ENGAGEMENT".into(),
                billing_event: "IMPRESSIONS".into(),
                start_time: "2026-10-05T02:00:00+0000".into(),
                targeting: "18-34 · TH · 2 interests".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-6".into(),
                campaign_id: "cmp-ads-6".into(),
                name: "Lookalike subscribers".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                optimization_goal: "LEAD_GENERATION".into(),
                billing_event: "IMPRESSIONS".into(),
                start_time: "2026-10-08T02:00:00+0000".into(),
                targeting: "22-40 · TH · lookalike 2%".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-7".into(),
                campaign_id: "cmp-ads-7".into(),
                name: "Holiday broad".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                optimization_goal: "REACH".into(),
                billing_event: "IMPRESSIONS".into(),
                start_time: "2026-10-12T02:00:00+0000".into(),
                targeting: "18-54 · TH".into(),
                ..Default::default()
            },
            AdSet {
                id: "adset-8".into(),
                campaign_id: "cmp-ads-8".into(),
                name: "Past purchasers".into(),
                status: "PAUSED".into(),
                effective_status: "PAUSED".into(),
                optimization_goal: "OFFSITE_CONVERSIONS".into(),
                billing_event: "IMPRESSIONS".into(),
                targeting: "25-54 · TH · purchasers 180d".into(),
                ..Default::default()
            },
        ],
        ads: vec![
            Ad {
                id: "ad-1".into(),
                adset_id: "adset-1".into(),
                name: "Spring photo — link".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "Spring is here".into(),
                creative_body: "Shop the new collection.".into(),
                story_id: "102400000000001_9001".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-2".into(),
                adset_id: "adset-1".into(),
                name: "Studio tour — video".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "60-second studio tour".into(),
                story_id: "102400000000001_9002".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-3".into(),
                adset_id: "adset-3".into(),
                name: "October collection — carousel".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "The October collection".into(),
                creative_body: "New pieces, limited run.".into(),
                story_id: "102400000000001_9010".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-4".into(),
                adset_id: "adset-4".into(),
                name: "Warm audience — link".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "Still thinking about it?".into(),
                story_id: "102400000000001_9011".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-5".into(),
                adset_id: "adset-5".into(),
                name: "Reels cutdown — 15s".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "Three lighting hacks".into(),
                story_id: "102400000000001_9012".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-6".into(),
                adset_id: "adset-6".into(),
                name: "Newsletter signup — lead".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "Get the weekly edit".into(),
                story_id: "102400000000001_9013".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-7".into(),
                adset_id: "adset-7".into(),
                name: "Holiday teaser — reach".into(),
                status: "ACTIVE".into(),
                effective_status: "ACTIVE".into(),
                creative_title: "Something is coming".into(),
                story_id: "102400000000001_9014".into(),
                ..Default::default()
            },
            Ad {
                id: "ad-8".into(),
                adset_id: "adset-8".into(),
                name: "Evergreen promo — paused".into(),
                status: "PAUSED".into(),
                effective_status: "PAUSED".into(),
                creative_title: "Back by popular demand".into(),
                story_id: "102400000000001_9015".into(),
                ..Default::default()
            },
        ],
        insights: vec![
            AdInsight {
                campaign_id: "cmp-ads-1".into(),
                spend: 1_860.0,
                impressions: 42_000,
                reach: 31_500,
                frequency: 1.33,
                clicks: 1_240,
                ctr: 2.95,
                cpc: 1.5,
                cpm: 44.29,
                results: 1_240,
                result_label: "Link clicks".into(),
                roas: 0.0,
            },
            AdInsight {
                campaign_id: "cmp-ads-2".into(),
                spend: 640.0,
                impressions: 18_200,
                reach: 15_100,
                frequency: 1.21,
                clicks: 410,
                ctr: 2.25,
                cpc: 1.56,
                cpm: 35.16,
                results: 3_400,
                result_label: "Engagements".into(),
                roas: 0.0,
            },
            AdInsight {
                campaign_id: "cmp-ads-3".into(),
                spend: 4_250.0,
                impressions: 96_000,
                reach: 71_000,
                frequency: 1.35,
                clicks: 2_880,
                ctr: 3.0,
                cpc: 1.48,
                cpm: 44.27,
                results: 132,
                result_label: "Purchases".into(),
                roas: 3.1,
            },
            AdInsight {
                campaign_id: "cmp-ads-4".into(),
                spend: 1_120.0,
                impressions: 39_000,
                reach: 24_500,
                frequency: 1.59,
                clicks: 1_380,
                ctr: 3.54,
                cpc: 0.81,
                cpm: 28.72,
                results: 1_380,
                result_label: "Link clicks".into(),
                roas: 2.4,
            },
            AdInsight {
                campaign_id: "cmp-ads-5".into(),
                spend: 2_380.0,
                impressions: 61_000,
                reach: 44_200,
                frequency: 1.38,
                clicks: 1_110,
                ctr: 1.82,
                cpc: 2.14,
                cpm: 39.02,
                results: 7_900,
                result_label: "Engagements".into(),
                roas: 0.0,
            },
            AdInsight {
                campaign_id: "cmp-ads-6".into(),
                spend: 3_010.0,
                impressions: 52_500,
                reach: 38_900,
                frequency: 1.35,
                clicks: 980,
                ctr: 1.87,
                cpc: 3.07,
                cpm: 57.33,
                results: 214,
                result_label: "Leads".into(),
                roas: 1.8,
            },
            AdInsight {
                campaign_id: "cmp-ads-7".into(),
                spend: 890.0,
                impressions: 128_000,
                reach: 102_000,
                frequency: 1.25,
                clicks: 620,
                ctr: 0.48,
                cpc: 1.44,
                cpm: 6.95,
                results: 128_000,
                result_label: "Impressions".into(),
                roas: 0.0,
            },
            AdInsight {
                campaign_id: "cmp-ads-8".into(),
                spend: 540.0,
                impressions: 21_400,
                reach: 17_900,
                frequency: 1.2,
                clicks: 390,
                ctr: 1.82,
                cpc: 1.38,
                cpm: 25.23,
                results: 312,
                result_label: "Purchases".into(),
                roas: 0.0,
            },
        ],
        audit: vec![],
        error: String::new(),
    }
}

/// Demo CMS content: one published article (with a revision), one draft, and
/// one scheduled piece — enough to exercise the whole studio workflow.
fn seed_campaigns() -> Vec<Campaign> {
    vec![
        Campaign {
            id: "cmp-spring".into(),
            name: "Spring Launch".into(),
            objective: "Launch the spring collection with a 4-week content sprint.".into(),
            status: "active".into(),
            start_date: Some("2026-03-01".into()),
            end_date: Some("2026-03-31".into()),
            platforms: vec!["Instagram".into(), "TikTok".into()],
            pillars: vec!["Pillar I".into(), "Pillar II".into()],
            hashtags: vec!["spring".into(), "launch".into()],
            budget: 15_000.0,
            goal_metric: "views".into(),
            goal_target: 250_000.0,
            owner: "Studio Owner".into(),
            notes: "Two posts per week plus one story series.".into(),
            content_ids: vec!["c-march".into()],
            created_at: "2026-02-20 09:00".into(),
            updated_at: "2026-02-20 09:00".into(),
        },
        Campaign {
            id: "cmp-evergreen".into(),
            name: "Evergreen Growth".into(),
            objective: "Keep the back catalogue working with monthly refreshes.".into(),
            status: "draft".into(),
            start_date: Some("2026-04-01".into()),
            end_date: Some("2026-06-30".into()),
            platforms: vec!["Youtube".into()],
            pillars: vec!["Pillar III".into()],
            hashtags: vec!["evergreen".into()],
            budget: 0.0,
            goal_metric: "likes".into(),
            goal_target: 5_000.0,
            owner: "Studio Owner".into(),
            notes: String::new(),
            content_ids: vec![],
            created_at: "2026-03-01 10:00".into(),
            updated_at: "2026-03-01 10:00".into(),
        },
        Campaign {
            id: "cmp-october".into(),
            name: "October Always-On".into(),
            objective: "Keep every channel warm with daily short-form and two long videos.".into(),
            status: "active".into(),
            start_date: Some("2026-10-01".into()),
            end_date: Some("2026-10-31".into()),
            platforms: vec!["Instagram".into(), "TikTok".into(), "Youtube".into()],
            pillars: vec!["Pillar I".into(), "Pillar II".into()],
            hashtags: vec!["october".into(), "launch".into()],
            budget: 12_000.0,
            goal_metric: "views".into(),
            goal_target: 300_000.0,
            owner: "Studio Owner".into(),
            notes: "Daily Reels, two long videos, one story series.".into(),
            content_ids: vec!["c-welcome".into()],
            created_at: "2026-09-25 10:00".into(),
            updated_at: "2026-10-02 09:00".into(),
        },
        Campaign {
            id: "cmp-community".into(),
            name: "Community Q&A".into(),
            objective: "Turn comment questions into a weekly story series.".into(),
            status: "active".into(),
            start_date: Some("2026-10-10".into()),
            end_date: Some("2026-11-10".into()),
            platforms: vec!["Instagram".into()],
            pillars: vec!["Pillar I".into()],
            hashtags: vec!["qanda".into(), "community".into()],
            budget: 3_000.0,
            goal_metric: "likes".into(),
            goal_target: 2_500.0,
            owner: "Studio Owner".into(),
            notes: "Collect questions every Sunday, answer on Thursday.".into(),
            content_ids: vec![],
            created_at: "2026-10-05 11:00".into(),
            updated_at: "2026-10-12 11:00".into(),
        },
        Campaign {
            id: "cmp-holiday".into(),
            name: "Holiday Gift Guide".into(),
            objective: "Build the gift guide and schedule the December push.".into(),
            status: "paused".into(),
            start_date: Some("2026-11-15".into()),
            end_date: Some("2026-12-15".into()),
            platforms: vec!["Instagram".into(), "Youtube".into()],
            pillars: vec!["Pillar III".into()],
            hashtags: vec!["holiday".into(), "giftguide".into()],
            budget: 8_000.0,
            goal_metric: "likes".into(),
            goal_target: 8_000.0,
            owner: "Editor Earn".into(),
            notes: "Waiting on product list from three partners.".into(),
            content_ids: vec!["c-bts".into()],
            created_at: "2026-10-08 15:00".into(),
            updated_at: "2026-10-16 10:00".into(),
        },
        Campaign {
            id: "cmp-review".into(),
            name: "Year in Review".into(),
            objective: "Bundle the year's numbers into one flagship long-form video.".into(),
            status: "draft".into(),
            start_date: Some("2026-12-01".into()),
            end_date: Some("2026-12-31".into()),
            platforms: vec!["Youtube".into(), "Instagram".into()],
            pillars: vec!["Pillar I".into(), "Pillar II".into()],
            hashtags: vec!["recap".into(), "data".into()],
            budget: 5_000.0,
            goal_metric: "views".into(),
            goal_target: 150_000.0,
            owner: "Studio Owner".into(),
            notes: String::new(),
            content_ids: vec!["c-march".into()],
            created_at: "2026-10-14 09:00".into(),
            updated_at: "2026-10-14 09:00".into(),
        },
    ]
}

fn seed_content() -> Vec<Content> {
    let now = Utc::now();
    let at = |days: i64, hours: i64| {
        (now + Duration::days(days) + Duration::hours(hours))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    };
    let welcome = Content {
        id: "c-welcome".into(),
        title: "Why slow mornings changed our year".into(),
        slug: "why-slow-mornings-changed-our-year".into(),
        kind: "article".into(),
        status: "published".into(),
        body: "# Why slow mornings changed our year\n\nWe started filming before sunrise and \
learned more about our audience than any analytics dashboard told us.\n\n## What changed\n\n\
- We plan one meaningful post per day, not five rushed ones\n- The first hour is offline: no \
notifications, just notes\n- Every caption is written the evening before\n\n> Consistency is a \
byproduct of a calm routine, not the other way around.\n\nRead more on the [planner](#/planner/2)."
            .into(),
        excerpt: "Our editorial experiment: one calm hour before the city wakes, and the content it produced."
            .into(),
        hero_image_url: String::new(),
        pugu_entry_ids: Vec::new(),
        pugu_entry_titles: Vec::new(),
        video_url: String::new(),
        tags: vec!["routine".into(), "behind-the-scenes".into()],
        seo_title: "Slow mornings, better content".into(),
        seo_description: "A calm morning routine changed how we plan and publish content.".into(),
        author: "Studio Owner".into(),
        created_at: at(-12, 0),
        updated_at: at(-1, 0),
        published_at: Some(at(-1, 0)),
        published_url: None,
        scheduled_for: None,
        version: 3,
        revisions: vec![ContentRevision {
            revision: 1,
            saved_at: at(-2, 0),
            author: "Studio Owner".into(),
            note: "First draft".into(),
            title: "Slow mornings".into(),
            body: "Draft notes about our slow morning routine.".into(),
            excerpt: "Draft notes.".into(),
            seo_title: String::new(),
            seo_description: String::new(),
            tags: vec!["routine".into()],
            status: "draft".into(),
            slug: Some("slow-mornings".into()),
            kind: Some("article".into()),
            hero_image_url: Some(String::new()),
            video_url: None,
        }],
    };
    let draft = Content {
        id: "c-bts".into(),
        title: "Behind the scenes: the February shoot".into(),
        slug: "behind-the-scenes-february-shoot".into(),
        kind: "article".into(),
        status: "draft".into(),
        body: "## Shot list\n\n1. Kitchen counter reset\n2. Desk before/after\n3. Golden hour close-ups\n\n_Add captions before publishing._".into(),
        excerpt: "Set photos, mistakes and the gear that survived the day.".into(),
        hero_image_url: String::new(),
        pugu_entry_ids: Vec::new(),
        pugu_entry_titles: Vec::new(),
        video_url: String::new(),
        tags: vec!["behind-the-scenes".into()],
        seo_title: String::new(),
        seo_description: String::new(),
        author: "Editor Earn".into(),
        created_at: at(-1, 0),
        updated_at: at(0, -6),
        published_at: None,
        published_url: None,
        scheduled_for: None,
        version: 1,
        revisions: vec![],
    };
    let scheduled = Content {
        id: "c-march".into(),
        title: "March launch announcement".into(),
        slug: "march-launch-announcement".into(),
        kind: "page".into(),
        status: "scheduled".into(),
        body: "**Save the date** — the new spring collection lands March 1.\n\nJoin the newsletter for first access.".into(),
        excerpt: "The spring collection lands March 1 — here is what to expect.".into(),
        hero_image_url: String::new(),
        pugu_entry_ids: Vec::new(),
        pugu_entry_titles: Vec::new(),
        video_url: String::new(),
        tags: vec!["launch".into(), "event".into()],
        seo_title: "March launch".into(),
        seo_description: "Spring collection launching March 1.".into(),
        author: "Studio Owner".into(),
        created_at: at(-1, 0),
        updated_at: at(0, -2),
        published_at: None,
        published_url: None,
        scheduled_for: Some(at(7, 0)),
        version: 1,
        revisions: vec![],
    };
    let about = Content {
        id: "c-about".into(),
        title: "About Teenueng".into(),
        slug: "about-teenueng".into(),
        kind: "page".into(),
        status: "published".into(),
        body: "# About Teenueng\n\nTeenueng is a creative studio. We plan, write and publish content from one calm workspace instead of juggling five tools.\n\n## Two apps, one flow\n\n- **Huuk** is the content workspace: Planner, Studio, review links, social publishing and ads live here.\n- **Pugu** is the brand counterpart: it keeps the Brand Brain (voice, audience, products, pillars) and the content calendar.\n\nHuuk and Pugu talk to each other: link a Pugu workspace once, and Huuk can pull the Brand Brain into the Studio, then write publish results back to the Pugu calendar.".into(),
        excerpt: "What Teenueng is, and how Huuk and Pugu fit together.".into(),
        hero_image_url: String::new(),
        pugu_entry_ids: Vec::new(),
        pugu_entry_titles: Vec::new(),
        video_url: String::new(),
        tags: vec!["guide".into(), "teenueng".into()],
        seo_title: "About Teenueng".into(),
        seo_description: "Teenueng studio: Huuk content workspace plus the Pugu brand counterpart.".into(),
        author: "Studio Owner".into(),
        created_at: at(-4, 0),
        updated_at: at(-4, 0),
        published_at: Some(at(-4, 0)),
        published_url: None,
        scheduled_for: None,
        version: 1,
        revisions: vec![],
    };
    let setup = Content {
        id: "c-setup".into(),
        title: "Setup: connect Huuk to Pugu".into(),
        slug: "setup-huuk-pugu".into(),
        kind: "page".into(),
        status: "published".into(),
        body: "# Setup: connect Huuk to Pugu\n\n## 1. Link a Pugu workspace\n\nOpen Settings → Integrations and link your Pugu workspace. Huuk stores only the workspace reference — never tokens.\n\n## 2. Connect platforms\n\nConnect each platform (Meta, TikTok, Threads, X) from Connections. Each platform connects with its own Composio account, so one workspace can hold several brands safely.\n\n## 3. Pull the Brand Brain\n\nOnce Pugu is linked, open the Studio picker to pull voices and audiences from the Brand Brain. Apply a voice to set the tone of a draft.\n\n## 4. Publish and write back\n\nPublishing from the Studio or the post builder sends the post to the platform and writes the result (permalink, status) back to the Pugu calendar automatically.".into(),
        excerpt: "Link Pugu, connect platforms, pull the Brand Brain, publish with write-back.".into(),
        hero_image_url: String::new(),
        pugu_entry_ids: Vec::new(),
        pugu_entry_titles: Vec::new(),
        video_url: String::new(),
        tags: vec!["guide".into(), "setup".into()],
        seo_title: "Setup: connect Huuk to Pugu".into(),
        seo_description: "Four steps: link Pugu, connect platforms, pull the Brand Brain, publish.".into(),
        author: "Studio Owner".into(),
        created_at: at(-3, 0),
        updated_at: at(-3, 0),
        published_at: Some(at(-3, 0)),
        published_url: None,
        scheduled_for: None,
        version: 1,
        revisions: vec![],
    };
    let workflow = Content {
        id: "c-workflow".into(),
        title: "Daily workflow: plan, write, publish".into(),
        slug: "huuk-pugu-workflow".into(),
        kind: "article".into(),
        status: "published".into(),
        body: "# Daily workflow: plan, write, publish\n\n## Plan\n\nStart in the Planner: one meaningful post per day beats five rushed ones.\n\n## Write\n\nDraft in the Studio. Attach Brand Brain entries from the picker so the tone stays on-voice, and add a video URL when the post targets TikTok.\n\n## Review and publish\n\nShare a review link for approval, then publish to Facebook, Instagram, Threads, X or TikTok from the Studio or the post builder.\n\n## Check the write-back\n\nEvery publish records its permalink and status back to the Pugu calendar. If a sync row shows Failed, retry it from the sync state panel — nothing is lost.".into(),
        excerpt: "The everyday loop: plan in the Planner, write in the Studio, publish, verify the Pugu write-back.".into(),
        hero_image_url: String::new(),
        pugu_entry_ids: Vec::new(),
        pugu_entry_titles: Vec::new(),
        video_url: String::new(),
        tags: vec!["guide".into(), "workflow".into()],
        seo_title: "Daily workflow: plan, write, publish".into(),
        seo_description: "Plan, write with the Brand Brain, publish, and verify the Pugu write-back.".into(),
        author: "Studio Owner".into(),
        created_at: at(-2, 0),
        updated_at: at(-2, 0),
        published_at: Some(at(-2, 0)),
        published_url: None,
        scheduled_for: None,
        version: 1,
        revisions: vec![],
    };
    vec![welcome, draft, scheduled, about, setup, workflow]
}

/// Persisted shape of the store (versioned, JSON). Ephemeral data (OAuth
/// pending states, login counters) is intentionally omitted; provider tokens
/// are persisted only in their sealed form (`platform_tokens_enc`) and
/// sessions only as token hashes, so the snapshot holds no usable secrets.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    setup: SetupConfig,
    posts: Vec<Post>,
    ideas: Vec<Idea>,
    hashtags: Vec<HashtagGroup>,
    metrics: Vec<Metric>,
    txns: Vec<Txn>,
    /// Workspace containers (v2+). Empty in v1 snapshots — the legacy
    /// `brand`/`connections` fields below are migrated into a default
    /// workspace on load.
    #[serde(default)]
    workspaces: Vec<Workspace>,
    /// v1 legacy brand; read on load, never written back.
    #[serde(default, skip_serializing)]
    brand: Option<Brand>,
    /// v1 legacy connections; read on load, never written back.
    #[serde(default, skip_serializing)]
    connections: Option<Vec<PlatformConnection>>,
    #[serde(default)]
    content: Vec<Content>,
    #[serde(default)]
    campaigns: Vec<Campaign>,
    /// Review links + comments. Older snapshots load with no links.
    #[serde(default)]
    reviews: Vec<ReviewLink>,
    /// Per-entity workspace ownership (v2+; older snapshots backfill to the
    /// default workspace on load).
    #[serde(default)]
    post_workspace: HashMap<String, String>,
    #[serde(default)]
    idea_workspace: HashMap<String, String>,
    #[serde(default)]
    hashtag_workspace: HashMap<String, String>,
    #[serde(default)]
    metric_workspace: HashMap<String, String>,
    #[serde(default)]
    txn_workspace: HashMap<String, String>,
    #[serde(default)]
    content_workspace: HashMap<String, String>,
    #[serde(default)]
    campaign_workspace: HashMap<String, String>,
    /// Sealed provider tokens (`Store::platform_tokens_enc`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    platform_tokens_enc: HashMap<String, String>,
    /// Salt for the token-sealing key (hex; `Store::token_salt`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    token_salt: String,
    accounts: Vec<Account>,
    /// Hashed sessions (`store::session_key`), so a restart keeps users signed
    /// in while the snapshot never holds a usable bearer token.
    #[serde(default)]
    sessions: Vec<(String, Session)>,
    /// Successful social publishes so a retry cannot create a duplicate post.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    social_publishes: HashMap<String, crate::social::SocialPublishResult>,
    /// Pending OAuth/OIDC CSRF states. No provider tokens live here; persisting
    /// them lets a login survive a routine process restart.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    oauth_states: HashMap<String, crate::oauth::OAuthState>,
}

/// Atomically replaces `path` with `bytes` (write temp + rename).
///
/// The temp file is created owner-only (0600 on Unix) and synced before the
/// rename, so a crash cannot leave a truncated or group/world-readable store
/// behind. The parent directory is synced too, so the rename itself survives
/// power loss.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("store.json");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", random_hex(8)));

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    file.sync_all()
        .map_err(|e| format!("cannot flush {}: {e}", tmp.display()))?;
    drop(file);

    std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            if let Ok(dir) = File::open(dir) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

/// The provider slots every workspace starts with, all disconnected.
pub fn blank_connections() -> Vec<PlatformConnection> {
    let slot = |id: &str, note: &str| PlatformConnection {
        id: id.into(),
        status: "disconnected".into(),
        handle: String::new(),
        external_id: String::new(),
        scopes: vec![],
        token_type: "—".into(),
        expires_at: None,
        last_sync: None,
        media_count: 0,
        note: note.into(),
        provider: String::new(),
        composio_accounts: vec![],
    };
    vec![
        slot(
            "meta",
            "Facebook Page + linked Instagram · token refresh due day 45",
        ),
        slot("youtube", "Quota 10,000 units/day"),
        slot("tiktok", "Audited app required to publish"),
        slot("linkedin", "Organizations and personal posts via Composio"),
        slot("pinterest", "Boards and pins via Composio"),
        slot("google_business", "Local posts and updates via Composio"),
    ]
}

/// A workspace with a blank brand and the standard disconnected provider slots.
pub fn blank_workspace(id: &str, name: &str) -> Workspace {
    blank_workspace_for(id, name, "")
}

/// A workspace owned by `owner` (an account email; empty = shared).
pub fn blank_workspace_for(id: &str, name: &str, owner: &str) -> Workspace {
    Workspace {
        id: id.to_string(),
        name: name.trim().to_string(),
        created: stamp(),
        owner: owner.to_string(),
        members: vec![],
        brand: Brand::empty(),
        connections: blank_connections(),
        live: crate::model::LiveData::default(),
        ads: crate::model::AdsData::default(),
        ads_manage: false,
        pugu_workspace_id: String::new(),
        pugu_workspace_name: String::new(),
        pugu_linked_at: None,
        link_page: crate::model::LinkPage::default(),
    }
}

impl Store {
    /// Resolves which workspace a request targets: the `X-Workspace-Id`
    /// header when it names a workspace visible to `account`, otherwise the
    /// first visible one. `None` (demo mode / operator token) sees everything.
    pub fn resolve_workspace_id(
        &self,
        requested: Option<&str>,
        account: Option<&str>,
    ) -> Option<String> {
        if let Some(id) = requested {
            if self
                .workspaces
                .iter()
                .any(|w| w.id == id && w.visible_to(account))
            {
                return Some(id.to_string());
            }
        }
        self.workspaces
            .iter()
            .find(|w| w.visible_to(account))
            .map(|w| w.id.clone())
    }

    /// Workspaces visible to `account` (all of them for demo/operator).
    pub fn visible_workspaces(&self, account: Option<&str>) -> Vec<&Workspace> {
        self.workspaces
            .iter()
            .filter(|w| w.visible_to(account))
            .collect()
    }

    pub fn workspace(&self, id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == id)
    }

    /// The plan that governs a workspace's features: the owner's plan, or the
    /// caller's plan for legacy/operator-owned (ownerless) workspaces.
    pub fn workspace_owner_plan(&self, workspace_id: &str, fallback: &str) -> String {
        self.workspace(workspace_id)
            .map(|workspace| workspace.owner.clone())
            .filter(|owner| !owner.is_empty())
            .and_then(|owner| {
                self.accounts
                    .get(&owner)
                    .map(|account| account.plan.clone())
            })
            .unwrap_or_else(|| fallback.to_string())
    }

    pub fn workspace_mut(&mut self, id: &str) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|w| w.id == id)
    }

    /// Internal provider-token slot: one token per workspace and platform, so
    /// connecting the same platform in two workspaces never shares a login.
    pub fn token_key(workspace_id: &str, platform: &str) -> String {
        format!("{workspace_id}:{platform}")
    }

    /// Ownership-map key for a metric row (metrics have no id of their own).
    pub fn metric_key(post_id: &str, platform: &str) -> String {
        format!("{post_id}:{platform}")
    }

    /// The workspace that owns `key`, falling back to the default workspace
    /// for legacy rows written before the ownership maps existed.
    pub fn scoped_workspace<'a>(map: &'a HashMap<String, String>, key: &str) -> &'a str {
        map.get(key)
            .map(String::as_str)
            .unwrap_or(DEFAULT_WORKSPACE_ID)
    }

    /// Enables encrypted-at-rest token storage with `admin_token` as the
    /// sealing secret. No-op for short/empty secrets (demo mode): tokens then
    /// live in memory only.
    pub fn enable_token_vault(&mut self, admin_token: &str) {
        let salt = crate::secrets::from_hex(&self.token_salt).unwrap_or_else(|| {
            let fresh = crate::secrets::new_salt().to_vec();
            // Persist the replacement salt immediately; otherwise every boot
            // derives a different key and all sealed tokens become unusable.
            self.token_salt = crate::secrets::to_hex(&fresh);
            fresh
        });
        self.token_sealing_key = crate::secrets::derive_key(admin_token, &salt);
        if self.token_sealing_key.is_none() {
            tracing::warn!(
                "provider tokens stay in memory: ADMIN_TOKEN is unset or shorter than 16 chars"
            );
        }
    }

    /// Stores a provider token in memory and (when the vault is enabled) seals
    /// it for the snapshot. Never logged.
    pub fn set_platform_token(&mut self, workspace_id: &str, platform: &str, token: &str) {
        let key = Self::token_key(workspace_id, platform);
        if let Some(sealing) = &self.token_sealing_key {
            if let Some(sealed) = crate::secrets::seal(sealing, key.as_bytes(), token) {
                self.platform_tokens_enc.insert(key.clone(), sealed);
            }
        }
        self.platform_tokens.insert(key, token.to_string());
    }

    /// Reads a provider token, decrypting the sealed copy on first use after a
    /// restart and caching it in memory for the process lifetime.
    pub fn platform_token(&mut self, workspace_id: &str, platform: &str) -> Option<String> {
        let key = Self::token_key(workspace_id, platform);
        if let Some(token) = self.platform_tokens.get(&key) {
            return Some(token.clone());
        }
        let sealing = self.token_sealing_key?;
        let sealed = self.platform_tokens_enc.get(&key)?.clone();
        match crate::secrets::open(&sealing, key.as_bytes(), &sealed) {
            Some(token) => {
                self.platform_tokens.insert(key, token.clone());
                Some(token)
            }
            None => {
                tracing::warn!(
                    %key,
                    "stored provider token cannot be decrypted: wrong ADMIN_TOKEN, or the snapshot was sealed before per-workspace token binding (AAD). The token is not used — reconnect the platform to store a fresh one"
                );
                None
            }
        }
    }

    /// Presence check for the UI (does a usable token exist for this
    /// connection?), without decrypting or caching anything.
    pub fn has_platform_token(&self, workspace_id: &str, platform: &str) -> bool {
        let key = Self::token_key(workspace_id, platform);
        self.platform_tokens.contains_key(&key) || self.platform_tokens_enc.contains_key(&key)
    }

    pub fn clear_platform_token(&mut self, workspace_id: &str, platform: &str) {
        let key = Self::token_key(workspace_id, platform);
        self.platform_tokens.remove(&key);
        self.platform_tokens_enc.remove(&key);
        // Derived keys (e.g. `meta#user`: the user token kept alongside the
        // Meta Page token) belong to the same connection and go with it.
        let derived = format!("{key}#");
        self.platform_tokens.retain(|k, _| !k.starts_with(&derived));
        self.platform_tokens_enc
            .retain(|k, _| !k.starts_with(&derived));
    }

    /// Drops every stored token of a deleted workspace (both copies).
    pub fn clear_workspace_tokens(&mut self, workspace_id: &str) {
        let prefix = format!("{workspace_id}:");
        self.platform_tokens
            .retain(|key, _| !key.starts_with(&prefix));
        self.platform_tokens_enc
            .retain(|key, _| !key.starts_with(&prefix));
    }

    /// Drops every planning/content/finance/marketing row owned by
    /// `workspace_id`, together with its ownership mapping. Workspace deletion
    /// should call this before removing the workspace itself.
    pub fn clear_workspace_data(&mut self, workspace_id: &str) {
        let owned = |map: &HashMap<String, String>| -> HashSet<String> {
            map.iter()
                .filter(|(_, ws)| ws.as_str() == workspace_id)
                .map(|(id, _)| id.clone())
                .collect()
        };
        let post_ids = owned(&self.post_workspace);
        self.posts.retain(|p| !post_ids.contains(&p.id));
        self.post_workspace.retain(|_, ws| ws != workspace_id);

        let idea_ids = owned(&self.idea_workspace);
        self.ideas.retain(|i| !idea_ids.contains(&i.id));
        self.idea_workspace.retain(|_, ws| ws != workspace_id);

        let hashtag_ids = owned(&self.hashtag_workspace);
        self.hashtags.retain(|g| !hashtag_ids.contains(&g.id));
        self.hashtag_workspace.retain(|_, ws| ws != workspace_id);

        let metric_keys = owned(&self.metric_workspace);
        self.metrics
            .retain(|m| !metric_keys.contains(&Self::metric_key(&m.post_id, &m.platform)));
        self.metric_workspace.retain(|_, ws| ws != workspace_id);

        let txn_ids = owned(&self.txn_workspace);
        self.txns.retain(|t| !txn_ids.contains(&t.id));
        self.txn_workspace.retain(|_, ws| ws != workspace_id);

        let content_ids = owned(&self.content_workspace);
        self.content.retain(|c| !content_ids.contains(&c.id));
        self.content_workspace.retain(|_, ws| ws != workspace_id);

        let campaign_ids = owned(&self.campaign_workspace);
        self.campaigns.retain(|c| !campaign_ids.contains(&c.id));
        self.campaign_workspace.retain(|_, ws| ws != workspace_id);

        // Review links carry their workspace binding directly.
        self.reviews.retain(|r| r.workspace_id != workspace_id);
    }

    /// Backfills ownership for rows that predate the per-entity maps.
    fn backfill_workspace_maps(&mut self, fallback: &str) {
        for post in &self.posts {
            self.post_workspace
                .entry(post.id.clone())
                .or_insert_with(|| fallback.to_string());
        }
        for idea in &self.ideas {
            self.idea_workspace
                .entry(idea.id.clone())
                .or_insert_with(|| fallback.to_string());
        }
        for group in &self.hashtags {
            self.hashtag_workspace
                .entry(group.id.clone())
                .or_insert_with(|| fallback.to_string());
        }
        for metric in &self.metrics {
            self.metric_workspace
                .entry(Self::metric_key(&metric.post_id, &metric.platform))
                .or_insert_with(|| fallback.to_string());
        }
        for txn in &self.txns {
            self.txn_workspace
                .entry(txn.id.clone())
                .or_insert_with(|| fallback.to_string());
        }
        for content in &self.content {
            self.content_workspace
                .entry(content.id.clone())
                .or_insert_with(|| fallback.to_string());
        }
        for campaign in &self.campaigns {
            self.campaign_workspace
                .entry(campaign.id.clone())
                .or_insert_with(|| fallback.to_string());
        }
    }

    /// Starts a session for the account with `email` and returns the token.
    /// Evicts the oldest sessions when the per-account cap is reached.
    pub fn open_session(&mut self, email: &str) -> String {
        if let Some(account) = self.accounts.get_mut(email) {
            account.last_active = Some(stamp());
        }
        let mut mine: Vec<(String, DateTime<Utc>)> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.email == email)
            .map(|(t, s)| (t.clone(), s.expires))
            .collect();
        if mine.len() >= MAX_SESSIONS_PER_ACCOUNT {
            mine.sort_by_key(|(_, expires)| *expires);
            let excess = mine.len() - MAX_SESSIONS_PER_ACCOUNT + 1;
            for (token, _) in mine.into_iter().take(excess) {
                self.sessions.remove(&token);
            }
        }
        let token = session_token();
        self.sessions.insert(
            session_key(&token),
            Session {
                email: email.to_string(),
                expires: Utc::now() + Duration::days(SESSION_TTL_DAYS),
            },
        );
        token
    }

    /// Looks up a live session by its bearer token (hashed before lookup).
    pub fn session(&self, token: &str) -> Option<&Session> {
        self.sessions.get(&session_key(token))
    }

    /// Revokes one session by its bearer token.
    pub fn revoke_session(&mut self, token: &str) {
        self.sessions.remove(&session_key(token));
    }

    /// Live (non-expired) sessions for an account. Expired entries are pruned.
    pub fn live_session_count(&mut self, email: &str) -> usize {
        let now = Utc::now();
        self.sessions.retain(|_, s| s.expires > now);
        self.sessions.values().filter(|s| s.email == email).count()
    }

    /// Seconds the caller must wait before retrying login for `email`, if the
    /// account is currently locked out after repeated failures.
    pub fn login_retry_after(&self, email: &str) -> Option<i64> {
        let attempt = self.login_attempts.get(email)?;
        if attempt.failures < LOGIN_MAX_FAILURES {
            return None;
        }
        let elapsed = Utc::now() - attempt.window_start;
        let window = Duration::minutes(LOGIN_WINDOW_MIN);
        if elapsed >= window {
            return None;
        }
        Some((window - elapsed).num_seconds().max(1))
    }

    /// Records a failed login, resetting the window after it expires.
    pub fn record_login_failure(&mut self, email: &str) {
        let now = Utc::now();
        let entry = self
            .login_attempts
            .entry(email.to_string())
            .or_insert(LoginAttempt {
                failures: 0,
                window_start: now,
            });
        if now - entry.window_start > Duration::minutes(LOGIN_WINDOW_MIN) {
            entry.failures = 0;
            entry.window_start = now;
        }
        entry.failures += 1;
        self.cap_login_attempts(now);
    }

    /// Keeps the failed-login map bounded even if a caller rotates spoofed IPs
    /// or emails faster than the periodic prune runs.
    fn cap_login_attempts(&mut self, now: DateTime<Utc>) {
        if self.login_attempts.len() <= MAX_LOGIN_ATTEMPTS {
            return;
        }
        self.login_attempts
            .retain(|_, attempt| now - attempt.window_start <= Duration::minutes(LOGIN_WINDOW_MIN));
        if self.login_attempts.len() <= MAX_LOGIN_ATTEMPTS {
            return;
        }
        let mut oldest: Vec<(DateTime<Utc>, String)> = self
            .login_attempts
            .iter()
            .map(|(key, attempt)| (attempt.window_start, key.clone()))
            .collect();
        oldest.sort_by_key(|(started, _)| *started);
        let excess = self.login_attempts.len() - MAX_LOGIN_ATTEMPTS;
        for (_, key) in oldest.into_iter().take(excess) {
            self.login_attempts.remove(&key);
        }
    }

    pub fn clear_login_failures(&mut self, email: &str) {
        self.login_attempts.remove(email);
    }

    /// Drops expired sessions, pending OAuth states and page picks (called
    /// periodically).
    pub fn prune_ephemeral(&mut self) {
        let now = Utc::now();
        self.sessions.retain(|_, s| s.expires > now);
        self.oauth_states.retain(|_, st| {
            let ttl = if st.platform == crate::handlers::OIDC_STATE_LABEL {
                crate::handlers::OIDC_STATE_TTL_MIN
            } else {
                crate::oauth::STATE_TTL_MIN
            };
            now - st.created <= Duration::minutes(ttl)
        });
        let pick_window = Duration::minutes(crate::oauth::PICK_TTL_MIN);
        self.oauth_picks
            .retain(|_, p| now - p.created <= pick_window);
        let connect_window = Duration::minutes(crate::composio::PENDING_TTL_MIN);
        self.composio_pending
            .retain(|_, p| now - p.created <= connect_window);
        self.login_attempts
            .retain(|_, a| now - a.window_start <= Duration::minutes(LOGIN_WINDOW_MIN));
        // Expired/revoked review links are kept for a short audit window, then
        // pruned so comments/PII do not accumulate in memory or snapshots
        // forever. Active links are untouched.
        let retention = Duration::days(REVIEW_RETENTION_DAYS);
        self.reviews.retain(|link| {
            let reference = if link.revoked {
                link.revoked_at.as_deref().unwrap_or(&link.created_at)
            } else {
                link.expires_at.as_str()
            };
            match chrono::DateTime::parse_from_rfc3339(reference) {
                Ok(at) => at.with_timezone(&Utc) + retention > now,
                Err(_) => true,
            }
        });
    }

    /// Lowercase username → account email.
    pub fn email_for_username(&self, username: &str) -> Option<String> {
        let handle = username.trim().trim_start_matches('@').to_ascii_lowercase();
        self.accounts
            .values()
            .find(|account| {
                !account.username.is_empty() && account.username.eq_ignore_ascii_case(&handle)
            })
            .map(|account| account.email.clone())
    }

    /// Resolves an email **or** username to the account email.
    pub fn email_for_login(&self, identifier: &str) -> Option<String> {
        let value = identifier.trim();
        if value.contains('@') {
            let email = value.to_ascii_lowercase();
            return self.accounts.contains_key(&email).then_some(email);
        }
        self.email_for_username(value)
    }

    /// A username derived from `preferred` that no other account holds.
    pub fn unique_username(&self, preferred: &str, exclude_email: Option<&str>) -> String {
        let mut taken: HashSet<String> = self
            .accounts
            .iter()
            .filter(|(email, _)| Some(email.as_str()) != exclude_email)
            .filter(|(_, account)| !account.username.is_empty())
            .map(|(_, account)| account.username.to_ascii_lowercase())
            .collect();
        // Directory rows can outlive an account (legacy/demo snapshots). Never
        // hand out a username that would resolve to one of those stale rows.
        taken.extend(
            self.setup
                .users
                .iter()
                .filter_map(|user| user.username.as_deref())
                .map(str::to_ascii_lowercase),
        );
        unique_username_from(&generated_username(preferred), &taken)
    }

    /// Creates a local account for a verified Teenueng/Google identity when it
    /// does not exist yet. OIDC accounts get an unusable random password; they
    /// authenticate through the identity provider, not the password form.
    pub fn ensure_oidc_account(&mut self, email: &str, name: &str) -> Result<(), &'static str> {
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || !email.contains('@') {
            return Err("invalid email");
        }
        if self.accounts.contains_key(&email) {
            return Ok(());
        }
        if self.accounts.len() >= MAX_ACCOUNTS {
            return Err("account limit reached");
        }
        let display_name = if name.trim().is_empty() {
            email.split('@').next().unwrap_or("User").to_string()
        } else {
            name.trim().to_string()
        };
        let username = self.unique_username(&display_name, None);
        self.accounts.insert(
            email.clone(),
            Account {
                name: display_name.clone(),
                username: username.clone(),
                email: email.clone(),
                password_hash: hash_password(&random_hex(16)),
                email_verified: true,
                plan: default_plan(),
                last_active: None,
            },
        );
        self.setup.users.push(User {
            name: display_name,
            role: "Viewer".into(),
            username: Some(username),
        });
        Ok(())
    }

    /// Directory entry linked to an account by username, with a legacy
    /// name-match fallback for snapshots written before usernames existed.
    pub fn directory_entry_for_account(&self, email: &str) -> Option<&User> {
        let account = self.accounts.get(email)?;
        if !account.username.is_empty() {
            if let Some(entry) = self.setup.users.iter().find(|user| {
                user.username
                    .as_deref()
                    .is_some_and(|handle| handle.eq_ignore_ascii_case(&account.username))
            }) {
                return Some(entry);
            }
        }
        self.setup
            .users
            .iter()
            .find(|user| user.name == account.name)
    }

    /// Role of the account behind an email; falls back to Viewer.
    pub fn role_for_account(&self, email: &str) -> String {
        self.directory_entry_for_account(email)
            .map(|user| user.role.clone())
            .unwrap_or_else(|| "Viewer".to_string())
    }

    /// Ensures every account has a unique username and a linked directory
    /// entry. Idempotent; safe to run on every boot.
    pub fn migrate_account_links(&mut self) {
        // Deterministic order so a restart before the next persist regenerates
        // the same handles.
        let mut emails: Vec<String> = self.accounts.keys().cloned().collect();
        emails.sort();

        let mut taken: HashSet<String> = HashSet::new();
        for email in &emails {
            let Some(account) = self.accounts.get_mut(email) else {
                continue;
            };
            match normalize_username(&account.username) {
                Ok(value) if !taken.contains(&value) => {
                    taken.insert(value.clone());
                    account.username = value;
                }
                _ => {
                    let seed = if account.name.trim().is_empty() {
                        account.email.clone()
                    } else {
                        account.name.clone()
                    };
                    let candidate = unique_username_from(&generated_username(&seed), &taken);
                    taken.insert(candidate.clone());
                    account.username = candidate;
                }
            }
        }

        let accounts: Vec<(String, String)> = emails
            .iter()
            .filter_map(|email| {
                self.accounts
                    .get(email)
                    .map(|account| (account.name.clone(), account.username.clone()))
            })
            .collect();
        for (name, username) in accounts {
            if let Some(index) = self.setup.users.iter().position(|user| {
                user.username
                    .as_deref()
                    .is_some_and(|handle| handle.eq_ignore_ascii_case(&username))
            }) {
                self.setup.users[index].name = name;
                continue;
            }
            if let Some(index) = self
                .setup
                .users
                .iter()
                .position(|user| user.username.is_none() && user.name == name)
            {
                self.setup.users[index].username = Some(username);
                continue;
            }
            if !self
                .setup
                .users
                .iter()
                .any(|user| user.name == name && user.username.as_deref() == Some(&username))
            {
                self.setup.users.push(User {
                    name,
                    role: "Viewer".into(),
                    username: Some(username),
                });
            }
        }

        // Directory handles that no longer belong to an account are stale.
        let live: HashSet<String> = self
            .accounts
            .values()
            .map(|account| account.username.to_ascii_lowercase())
            .collect();
        for user in &mut self.setup.users {
            if let Some(handle) = user.username.clone() {
                if !live.contains(&handle.to_ascii_lowercase()) {
                    user.username = None;
                }
            }
        }
    }

    /// Serializes the durable portion of the store as pretty JSON.
    pub fn snapshot_bytes(&self) -> Result<Vec<u8>, String> {
        let snapshot = Snapshot {
            version: SNAPSHOT_VERSION,
            setup: self.setup.clone(),
            posts: self.posts.clone(),
            ideas: self.ideas.clone(),
            hashtags: self.hashtags.clone(),
            metrics: self.metrics.clone(),
            txns: self.txns.clone(),
            workspaces: self.workspaces.clone(),
            brand: None,
            connections: None,
            content: self.content.clone(),
            campaigns: self.campaigns.clone(),
            reviews: self.reviews.clone(),
            post_workspace: self.post_workspace.clone(),
            idea_workspace: self.idea_workspace.clone(),
            hashtag_workspace: self.hashtag_workspace.clone(),
            metric_workspace: self.metric_workspace.clone(),
            txn_workspace: self.txn_workspace.clone(),
            content_workspace: self.content_workspace.clone(),
            campaign_workspace: self.campaign_workspace.clone(),
            platform_tokens_enc: self.platform_tokens_enc.clone(),
            token_salt: self.token_salt.clone(),
            accounts: self.accounts.values().cloned().collect(),
            // Sessions are stored as token *hashes*, so persisting them keeps
            // users signed in across restarts without storing usable tokens.
            sessions: self
                .sessions
                .iter()
                .map(|(key, session)| (key.clone(), session.clone()))
                .collect(),
            social_publishes: self.social_publishes.clone(),
            oauth_states: self.oauth_states.clone(),
        };
        serde_json::to_vec_pretty(&snapshot).map_err(|e| format!("cannot serialize store: {e}"))
    }

    /// Loads a snapshot from `path`, or seeds a fresh store when it is absent.
    /// A corrupt snapshot is an error — the caller decides whether to stop.
    pub fn load_or_seed(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::seed());
        }
        let bytes =
            std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::from_snapshot_bytes(&bytes)
            .map_err(|e| format!("{} is not a valid snapshot: {e}", path.display()))
    }

    /// Restores a store from serialized snapshot JSON bytes.
    pub fn from_snapshot_bytes(bytes: &[u8]) -> Result<Self, String> {
        let snapshot: Snapshot =
            serde_json::from_slice(bytes).map_err(|e| format!("invalid snapshot JSON: {e}"))?;
        // v1 predates workspaces and is migrated below; v2 is current.
        if snapshot.version != 1 && snapshot.version != SNAPSHOT_VERSION {
            return Err(format!(
                "snapshot version {} is not supported (expected 1 or {SNAPSHOT_VERSION})",
                snapshot.version
            ));
        }
        let mut store = Self::seed();
        store.setup = snapshot.setup;
        store.posts = snapshot.posts;
        // Snapshots saved before per-post years load every year as 0 —
        // attribute those rows to the workspace year.
        for p in &mut store.posts {
            if p.year == 0 {
                p.year = store.setup.year as u32;
            }
        }
        store.ideas = snapshot.ideas;
        store.hashtags = snapshot.hashtags;
        store.metrics = snapshot.metrics;
        store.txns = snapshot.txns;
        store.workspaces = snapshot.workspaces;
        if store.workspaces.is_empty() {
            // v1 snapshot (or a v2 one that lost its workspaces): rebuild the
            // default workspace from the legacy fields / seed defaults.
            let mut workspace = blank_workspace(DEFAULT_WORKSPACE_ID, &store.setup.workspace_name);
            if let Some(brand) = snapshot.brand {
                workspace.brand = brand;
            }
            if let Some(connections) = snapshot.connections {
                workspace.connections = connections;
            }
            store.workspaces = vec![workspace];
            tracing::info!(
                workspace = DEFAULT_WORKSPACE_ID,
                "migrated snapshot to per-workspace storage"
            );
        }
        store.content = snapshot.content;
        store.campaigns = snapshot.campaigns;
        store.reviews = snapshot.reviews;
        store.post_workspace = snapshot.post_workspace;
        store.idea_workspace = snapshot.idea_workspace;
        store.hashtag_workspace = snapshot.hashtag_workspace;
        store.metric_workspace = snapshot.metric_workspace;
        store.txn_workspace = snapshot.txn_workspace;
        store.content_workspace = snapshot.content_workspace;
        store.campaign_workspace = snapshot.campaign_workspace;
        // Snapshots written before per-entity ownership have no map entries;
        // attribute those legacy rows to the default/first workspace so they
        // stay readable without becoming visible to every tenant.
        let fallback = store
            .workspaces
            .iter()
            .find(|w| w.id == DEFAULT_WORKSPACE_ID)
            .map(|w| w.id.clone())
            .or_else(|| store.workspaces.first().map(|w| w.id.clone()))
            .unwrap_or_else(|| DEFAULT_WORKSPACE_ID.to_string());
        store.backfill_workspace_maps(&fallback);
        store.platform_tokens_enc = snapshot.platform_tokens_enc;
        store.token_salt = snapshot.token_salt;
        if store.token_salt.is_empty() {
            store.token_salt = crate::secrets::to_hex(&crate::secrets::new_salt());
        }
        store.accounts = snapshot
            .accounts
            .into_iter()
            .map(|a| (a.email.clone(), a))
            .collect();
        store.migrate_account_links();
        // Restore hashed sessions (expired ones are dropped).
        let now = Utc::now();
        store.sessions = snapshot
            .sessions
            .into_iter()
            .filter(|(_, session)| session.expires > now)
            .collect();
        store.social_publishes = snapshot.social_publishes;
        store.oauth_states = snapshot.oauth_states;
        store.prune_ephemeral();
        tracing::info!(sessions = store.sessions.len(), "restored live sessions");
        store.migrate_platforms();
        Ok(store)
    }

    /// Normalizes connection slots written before Meta replaced the separate
    /// Facebook and Instagram providers: the `facebook` slot becomes `meta`
    /// (its handle upgraded to the Page's profile URL), the `instagram` slot is
    /// dropped — one Meta login covers both — and stored tokens follow.
    pub fn migrate_platforms(&mut self) {
        for workspace in &mut self.workspaces {
            let existing = workspace.connections.clone();
            let mut ordered: Vec<PlatformConnection> = Vec::new();
            for mut slot in blank_connections() {
                if let Some(found) = existing.iter().find(|c| c.id == slot.id) {
                    slot = found.clone();
                } else if slot.id == "meta" {
                    if let Some(old) = existing.iter().find(|c| c.id == "facebook") {
                        slot = old.clone();
                        slot.id = "meta".into();
                    }
                }
                if slot.id == "meta"
                    && !slot.handle.starts_with("http")
                    && !slot.external_id.is_empty()
                {
                    // Older connections stored the Page name; the profile URL is
                    // what the app links to (works for any Page id).
                    slot.handle = format!(
                        "https://www.facebook.com/profile.php?id={}",
                        slot.external_id
                    );
                }
                ordered.push(slot);
            }
            // Never drop a connection just because it is not one of the three
            // standard slots; append it after the standard ones instead.
            for connection in existing {
                if !matches!(connection.id.as_str(), "facebook" | "instagram")
                    && !ordered.iter().any(|slot| slot.id == connection.id)
                {
                    ordered.push(connection);
                }
            }
            workspace.connections = ordered;
        }
        // Provider tokens are keyed `{workspace}:{platform}`; carry the Meta
        // login over and drop the retired Instagram tokens. The sealed map is
        // handled later by `migrate_legacy_encrypted_tokens` because renaming a
        // ciphertext without re-sealing breaks its AAD binding.
        let renamed: Vec<(String, String)> = self
            .platform_tokens
            .iter()
            .filter(|(k, _)| k.contains(":facebook"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (key, token) in renamed {
            self.platform_tokens.remove(&key);
            self.platform_tokens
                .insert(key.replace(":facebook", ":meta"), token);
        }
        self.platform_tokens
            .retain(|k, _| !k.contains(":instagram"));
        self.platform_tokens_enc
            .retain(|k, _| !k.contains(":instagram"));
    }

    /// Re-seals legacy `:facebook` provider tokens under the `:meta` slot.
    /// The ciphertext is AAD-bound to its slot, so it must be opened with the
    /// old AAD and sealed again with the new one (requires the vault key).
    fn migrate_legacy_encrypted_tokens(&mut self) {
        let Some(sealing) = self.token_sealing_key else {
            return;
        };
        let keys: Vec<String> = self.platform_tokens_enc.keys().cloned().collect();
        for key in keys {
            if !key.contains(":facebook") {
                continue;
            }
            let new_key = key.replace(":facebook", ":meta");
            let sealed = self.platform_tokens_enc.get(&key).cloned();
            if let Some(sealed) = sealed {
                if let Some(token) = crate::secrets::open(&sealing, key.as_bytes(), &sealed) {
                    if let Some(re_sealed) =
                        crate::secrets::seal(&sealing, new_key.as_bytes(), &token)
                    {
                        self.platform_tokens_enc.insert(new_key, re_sealed);
                    }
                } else {
                    tracing::warn!(
                        %key,
                        "legacy encrypted provider token could not be migrated; reconnect required"
                    );
                }
            }
            self.platform_tokens_enc.remove(&key);
        }
    }

    /// Writes this store to `path` atomically.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        write_atomic(path, &self.snapshot_bytes()?)
    }

    /// Applies deployment environment settings on top of the seeded/loaded
    /// state: demo mode, auth default, registration open/closed, operator
    /// recovery token, and the optional bootstrap admin account.
    /// A platform entry with no credentials/handles — connectable from the UI.
    fn disconnected_stub(c: &PlatformConnection) -> PlatformConnection {
        PlatformConnection {
            id: c.id.clone(),
            status: "disconnected".into(),
            handle: String::new(),
            external_id: String::new(),
            scopes: Vec::new(),
            token_type: "—".into(),
            expires_at: None,
            last_sync: None,
            media_count: 0,
            note: String::new(),
            provider: String::new(),
            composio_accounts: Vec::new(),
        }
    }

    pub fn apply_env(&mut self) {
        // Snapshots written before platform stubs existed (or an early
        // production seed) have none — restore them so platforms can connect.
        for workspace in &mut self.workspaces {
            if workspace.connections.is_empty() {
                workspace.connections = blank_connections();
                continue;
            }
            for slot in blank_connections() {
                if !workspace.connections.iter().any(|c| c.id == slot.id) {
                    workspace.connections.push(slot);
                }
            }
        }

        // English is the only UI language now; clear any legacy "TH" value.
        self.setup.language = "EN".into();

        // Built-in Owner gains new permissions as the product grows; snapshots
        // written by older versions would otherwise lock the owner out.
        if let Some(owner) = self.setup.roles.iter_mut().find(|r| r.name == "Owner") {
            for perm in KNOWN_PERMISSIONS {
                if !owner.permissions.iter().any(|p| p == perm) {
                    owner.permissions.push(perm.to_string());
                }
            }
        }
        // Older snapshots predate the self-serve workspace-owner role. Add it
        // on boot so the first-workspace bootstrap can assign a safe role.
        if !self
            .setup
            .roles
            .iter()
            .any(|r| r.name == WORKSPACE_OWNER_ROLE)
        {
            self.setup.roles.push(workspace_owner_role());
        }

        let demo = env_bool("DEMO_MODE", false);
        self.demo_mode = demo;
        self.allow_registration = env_bool("ALLOW_REGISTRATION", demo);
        self.setup.allow_registration = self.allow_registration;
        self.admin_token = std::env::var("ADMIN_TOKEN").ok().filter(|t| t.len() >= 16);
        self.setup.auth_required = env_bool("AUTH_REQUIRED", !demo);
        // Persisted provider tokens are sealed with a key derived from the
        // operator secret, so they survive restarts without lying in the clear.
        match self.admin_token.clone() {
            Some(secret) => {
                self.enable_token_vault(&secret);
                self.migrate_legacy_encrypted_tokens();
            }
            None => self.token_sealing_key = None,
        }

        if !demo {
            // Never keep the well-known demo credentials in production.
            self.accounts
                .retain(|email, _| !email.ends_with("@studio.local"));
            self.sessions
                .retain(|_, session| !session.email.ends_with("@studio.local"));
            // Directory handles whose account was just removed must not survive
            // either: a new registration with the same username would otherwise
            // inherit the stale row's role (e.g. demo Owner).
            let live: HashSet<String> = self
                .accounts
                .values()
                .filter(|account| !account.username.is_empty())
                .map(|account| account.username.to_ascii_lowercase())
                .collect();
            self.setup.users.retain(|user| match &user.username {
                Some(handle) => live.contains(&handle.to_ascii_lowercase()),
                None => true,
            });
        } else {
            // A ready-made client account so the content-studio path can be
            // tried locally: client@studio.local / demo1234 (role Client).
            let name = "Studio Client".to_string();
            let email = "client@studio.local".to_string();
            let username = self
                .accounts
                .get(&email)
                .map(|account| account.username.clone())
                .filter(|handle| !handle.is_empty())
                .unwrap_or_else(|| self.unique_username("client", Some(&email)));
            if let Some(account) = self.accounts.get_mut(&email) {
                if account.username.is_empty() {
                    account.username = username.clone();
                }
            }
            if let Some(user) = self
                .setup
                .users
                .iter_mut()
                .find(|user| user.username.is_none() && user.name == name)
            {
                user.username = Some(username.clone());
            } else if !self
                .setup
                .users
                .iter()
                .any(|user| user.username.as_deref() == Some(username.as_str()))
            {
                self.setup.users.push(User {
                    name: name.clone(),
                    role: "Client".into(),
                    username: Some(username.clone()),
                });
            }
            self.accounts
                .entry(email.clone())
                .or_insert_with(|| Account {
                    name,
                    username,
                    email,
                    password_hash: hash_password("demo1234"),
                    email_verified: true,
                    plan: default_plan(),
                    last_active: None,
                });
            if let Some(workspace) = self
                .workspaces
                .iter_mut()
                .find(|w| w.id == DEFAULT_WORKSPACE_ID)
            {
                if workspace.owner.is_empty() {
                    workspace.owner = "owner@studio.local".into();
                    if workspace.members.is_empty() {
                        workspace.members =
                            vec!["editor@studio.local".into(), "client@studio.local".into()];
                    }
                }
            }
        }

        let email = std::env::var("ADMIN_EMAIL")
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let password = std::env::var("ADMIN_PASSWORD").unwrap_or_default();
        if !email.is_empty() && password.len() >= PASSWORD_MIN_CHARS {
            let name = self
                .accounts
                .get(&email)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| email.split('@').next().unwrap_or("Admin").to_string());
            let username = self
                .accounts
                .get(&email)
                .map(|account| account.username.clone())
                .filter(|handle| !handle.is_empty())
                .unwrap_or_else(|| self.unique_username(&email, Some(&email)));
            // Bootstrap only: never overwrite the password or plan of an
            // existing account on every restart. Operators change the password
            // through the app; a reboot must not revert it (or revoke sessions).
            match self.accounts.get(&email).cloned() {
                Some(mut account) => {
                    account.name = name.clone();
                    account.username = username.clone();
                    self.accounts.insert(email.clone(), account);
                }
                None => {
                    self.accounts.insert(
                        email.clone(),
                        Account {
                            name: name.clone(),
                            username: username.clone(),
                            email: email.clone(),
                            password_hash: hash_password(&password),
                            email_verified: true,
                            plan: default_plan(),
                            last_active: None,
                        },
                    );
                }
            }
            if self.setup.owner.trim().is_empty() {
                self.setup.owner = name.clone();
            }
            // A production default workspace must not stay shared/unowned (or
            // owned by the removed demo account) once an operator account
            // exists: hand it to the admin so registered users start clean and
            // can create their own first workspace.
            if !demo {
                if let Some(workspace) = self
                    .workspaces
                    .iter_mut()
                    .find(|w| w.id == DEFAULT_WORKSPACE_ID)
                {
                    if workspace.owner.is_empty() || workspace.owner.ends_with("@studio.local") {
                        workspace.owner = email.clone();
                        workspace
                            .members
                            .retain(|member| !member.ends_with("@studio.local"));
                    }
                }
            }
            if let Some(user) = self
                .setup
                .users
                .iter_mut()
                .find(|user| user.username.as_deref() == Some(username.as_str()))
            {
                user.name = name;
                user.role = "Owner".into();
            } else if !self
                .setup
                .users
                .iter()
                .any(|user| user.name == name && user.username.is_none())
            {
                self.setup.users.push(User {
                    name,
                    role: "Owner".into(),
                    username: Some(username),
                });
            }
        }

        // Workspaces written before per-account ownership are handed to the
        // account that signed in most recently, so the upgrade keeps existing
        // data with the person who was using it. Demo mode stays shared.
        if !demo && self.workspaces.iter().any(|w| w.owner.is_empty()) {
            let owner = self
                .accounts
                .values()
                .filter(|a| a.last_active.is_some())
                .max_by_key(|a| a.last_active.clone())
                .map(|a| a.email.clone())
                .or_else(|| {
                    self.accounts
                        .contains_key(&email)
                        .then(|| email.clone())
                        .filter(|e| !e.is_empty())
                });
            if let Some(owner) = owner {
                let count = self
                    .workspaces
                    .iter()
                    .filter(|w| w.owner.is_empty())
                    .count();
                for workspace in &mut self.workspaces {
                    if workspace.owner.is_empty() {
                        workspace.owner = owner.clone();
                    }
                }
                tracing::info!(
                    owner = %owner,
                    count,
                    "assigned pre-ownership workspaces to the most recent account"
                );
            }
        }

        // Snapshots written before usernames existed get deterministic handles
        // and their directory entries are linked on every boot.
        self.migrate_account_links();
    }

    pub fn seed() -> Self {
        let mut store = Self {
            setup: SetupConfig {
                language: "EN".into(),
                year: 2026,
                owner: "Studio Owner".into(),
                workspace_name: "workspace".into(),
                pillars: vec!["Pillar I".into(), "Pillar II".into(), "Pillar III".into()],
                formats: vec!["Long-video".into(), "Short-video".into()],
                goals: vec!["10K subscribe".into()],
                statuses: vec!["Start".into(), "Design".into(), "Dev".into(), "Done".into()],
                platforms: vec![
                    "Facebook".into(),
                    "Instagram".into(),
                    "TikTok".into(),
                    "Youtube".into(),
                ],
                show_editable_colors: true,
                users: vec![
                    User {
                        name: "Studio Owner".into(),
                        role: "Owner".into(),
                        username: Some("owner".into()),
                    },
                    User {
                        name: "Editor Earn".into(),
                        role: "Editor".into(),
                        username: Some("editor".into()),
                    },
                ],
                auth_required: false,
                allow_registration: true,
                roles: vec![
                    Role {
                        name: "Owner".into(),
                        permissions: KNOWN_PERMISSIONS.iter().map(|p| p.to_string()).collect(),
                    },
                    workspace_owner_role(),
                    Role {
                        name: "Editor".into(),
                        permissions: [
                            "posts.write",
                            "posts.lock",
                            "metrics.import",
                            "ideas.write",
                            "hashtags.write",
                            "content.write",
                            "content.publish",
                            "campaigns.write",
                        ]
                        .iter()
                        .map(|p| p.to_string())
                        .collect(),
                    },
                    Role {
                        name: "Viewer".into(),
                        permissions: vec![],
                    },
                    // Client-facing role: can use the Content Studio only.
                    Role {
                        name: "Client".into(),
                        permissions: ["content.write", "content.publish"]
                            .iter()
                            .map(|p| p.to_string())
                            .collect(),
                    },
                ],
            },
            posts: {
                let mut v = vec![
                    post(
                        "p-morning",
                        2,
                        2026,
                        "Morning Vlog",
                        "Pillar II",
                        "Short-video",
                        "2026-02-03",
                        "08:00",
                        "Done",
                        "POV: slow mornings",
                        "A slow morning routine before the city wakes.",
                        "Save for later",
                        "Reach",
                        &["morning", "vlog", "slow"],
                        true,
                        &["Instagram", "TikTok"],
                    ),
                    post(
                        "p-night",
                        2,
                        2026,
                        "Self-Care Night Routine",
                        "Pillar I",
                        "Long-video",
                        "2026-02-05",
                        "20:00",
                        "Design",
                        "Unwind with me",
                        "Full night routine, no cuts.",
                        "Subscribe",
                        "Niche",
                        &["selfcare", "night"],
                        false,
                        &["Youtube"],
                    ),
                    post(
                        "p-desk",
                        2,
                        2026,
                        "Desk Setup Tour",
                        "Pillar III",
                        "Short-video",
                        "2026-02-06",
                        "12:00",
                        "Start",
                        "My 2026 desk",
                        "Everything on my desk and why.",
                        "Comment yours",
                        "Reach",
                        &["desksetup"],
                        false,
                        &["TikTok", "Instagram"],
                    ),
                    post(
                        "p-budget",
                        2,
                        2026,
                        "Budget Breakfast",
                        "Pillar I",
                        "Short-video",
                        "2026-02-10",
                        "07:30",
                        "Dev",
                        "Eat for under $2",
                        "Three cheap breakfasts that slap.",
                        "Share this",
                        "Niche",
                        &["budget", "food"],
                        false,
                        &["Facebook", "Instagram"],
                    ),
                    post(
                        "p-feed",
                        2,
                        2026,
                        "Feed Aesthetic Tips",
                        "Pillar II",
                        "Long-video",
                        "2026-02-12",
                        "18:00",
                        "Start",
                        "Fix your grid",
                        "Five rules for a coherent feed.",
                        "Follow",
                        "Branded",
                        &["feed", "aesthetic"],
                        false,
                        &["Instagram"],
                    ),
                    post(
                        "p-march",
                        3,
                        2026,
                        "March Teaser",
                        "Pillar I",
                        "Short-video",
                        "2026-03-02",
                        "09:00",
                        "Start",
                        "Coming soon",
                        "What March looks like.",
                        "Stay tuned",
                        "Event",
                        &["march"],
                        false,
                        &["TikTok"],
                    ),
                ];
                // Rich demo feed: a busy current quarter so every dashboard view has data.
                // (id, month, day, topic, pillar, format, time, status, hook, group, tags, platforms)
                #[allow(clippy::type_complexity)]
                let more: &[(
                    &str,
                    u32,
                    u32,
                    &str,
                    &str,
                    &str,
                    &str,
                    &str,
                    &str,
                    &str,
                    &[&str],
                    &[&str],
                )] = &[
                    (
                        "p-oct-01",
                        10,
                        1,
                        "October Roadmap",
                        "Pillar I",
                        "Short-video",
                        "09:00",
                        "Done",
                        "What is coming this month",
                        "Reach",
                        &["october", "planning"],
                        &["Instagram", "TikTok"],
                    ),
                    (
                        "p-oct-02",
                        10,
                        2,
                        "Desk Reset — Fall Edition",
                        "Pillar III",
                        "Carousel",
                        "12:00",
                        "Done",
                        "A calmer desk in one afternoon",
                        "Branded",
                        &["desksetup", "fall"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-03",
                        10,
                        3,
                        "3 Lighting Hacks",
                        "Pillar II",
                        "Short-video",
                        "18:00",
                        "Done",
                        "Stop filming in the dark",
                        "Niche",
                        &["lighting", "tips"],
                        &["TikTok"],
                    ),
                    (
                        "p-oct-04",
                        10,
                        4,
                        "Sunday Q&A",
                        "Pillar I",
                        "Story",
                        "10:00",
                        "Done",
                        "You asked, I answer",
                        "Niche",
                        &["qanda", "community"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-05",
                        10,
                        5,
                        "Budget Grocery Run",
                        "Pillar I",
                        "Short-video",
                        "07:30",
                        "Done",
                        "A week of meals for 500 THB",
                        "Reach",
                        &["budget", "food"],
                        &["Facebook", "Instagram"],
                    ),
                    (
                        "p-oct-06",
                        10,
                        6,
                        "Studio Tour v2",
                        "Pillar II",
                        "Long-video",
                        "20:00",
                        "Done",
                        "Every corner of the studio",
                        "Branded",
                        &["studio", "tour"],
                        &["Youtube"],
                    ),
                    (
                        "p-oct-07",
                        10,
                        7,
                        "Editing My First Reel",
                        "Pillar II",
                        "Short-video",
                        "19:00",
                        "Done",
                        "Raw clip to posted in 30 minutes",
                        "Reach",
                        &["editing", "reels"],
                        &["TikTok"],
                    ),
                    (
                        "p-oct-08",
                        10,
                        8,
                        "Cozy Desk Makeover",
                        "Pillar III",
                        "Long-video",
                        "17:00",
                        "Done",
                        "Warm lights, clean lines",
                        "Niche",
                        &["desksetup", "cozy"],
                        &["Youtube"],
                    ),
                    (
                        "p-oct-09",
                        10,
                        9,
                        "One-Pan Dinner",
                        "Pillar I",
                        "Short-video",
                        "18:30",
                        "Done",
                        "Dinner with fewer dishes",
                        "Reach",
                        &["food", "recipe"],
                        &["Instagram", "TikTok"],
                    ),
                    (
                        "p-oct-10",
                        10,
                        10,
                        "Camera Settings Explained",
                        "Pillar II",
                        "Long-video",
                        "20:00",
                        "Design",
                        "Settings I use every shoot",
                        "Niche",
                        &["camera", "tips"],
                        &["Youtube"],
                    ),
                    (
                        "p-oct-11",
                        10,
                        11,
                        "Golden Hour Walk",
                        "Pillar III",
                        "Story",
                        "17:30",
                        "Design",
                        "The city at 5pm",
                        "Branded",
                        &["goldenhour", "city"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-12",
                        10,
                        12,
                        "Notion Setup for Creators",
                        "Pillar III",
                        "Long-video",
                        "19:00",
                        "Design",
                        "My whole pipeline in one page",
                        "Niche",
                        &["notion", "workflow"],
                        &["Youtube"],
                    ),
                    (
                        "p-oct-13",
                        10,
                        13,
                        "5AM Routine",
                        "Pillar I",
                        "Short-video",
                        "05:30",
                        "Dev",
                        "The first hour decides the day",
                        "Reach",
                        &["morning", "routine"],
                        &["Instagram", "TikTok"],
                    ),
                    (
                        "p-oct-14",
                        10,
                        14,
                        "Mic Test — Under 3K",
                        "Pillar II",
                        "Short-video",
                        "18:00",
                        "Dev",
                        "Cheap mics that sound expensive",
                        "Niche",
                        &["audio", "gear"],
                        &["TikTok"],
                    ),
                    (
                        "p-oct-15",
                        10,
                        15,
                        "Mid-Month Recap",
                        "Pillar I",
                        "Carousel",
                        "12:00",
                        "Dev",
                        "What worked, what flopped",
                        "Reach",
                        &["recap", "metrics"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-16",
                        10,
                        16,
                        "Behind the Shoot",
                        "Pillar II",
                        "Story",
                        "16:00",
                        "Dev",
                        "Mistakes included",
                        "Branded",
                        &["bts", "studio"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-17",
                        10,
                        17,
                        "Fall Playlist",
                        "Pillar III",
                        "Short-video",
                        "20:00",
                        "Start",
                        "Songs for slow afternoons",
                        "Reach",
                        &["music", "fall"],
                        &["TikTok"],
                    ),
                    (
                        "p-oct-18",
                        10,
                        18,
                        "Q&A: Your Questions",
                        "Pillar I",
                        "Story",
                        "11:00",
                        "Start",
                        "Ask me anything",
                        "Niche",
                        &["qanda", "community"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-19",
                        10,
                        19,
                        "Desk Accessories Haul",
                        "Pillar III",
                        "Short-video",
                        "18:00",
                        "Start",
                        "Small upgrades, big difference",
                        "Branded",
                        &["desksetup", "haul"],
                        &["Instagram", "TikTok"],
                    ),
                    (
                        "p-oct-20",
                        10,
                        20,
                        "Long-Form Comeback",
                        "Pillar II",
                        "Long-video",
                        "20:00",
                        "Start",
                        "The 12-minute video you asked for",
                        "Niche",
                        &["longform", "youtube"],
                        &["Youtube"],
                    ),
                    (
                        "p-oct-24",
                        10,
                        24,
                        "Weekend Reset",
                        "Pillar I",
                        "Story",
                        "09:00",
                        "Start",
                        "Reset the space, reset the week",
                        "Reach",
                        &["weekend", "reset"],
                        &["Instagram"],
                    ),
                    (
                        "p-oct-28",
                        10,
                        28,
                        "Month Wrap Teaser",
                        "Pillar II",
                        "Short-video",
                        "19:00",
                        "Start",
                        "November is going to be busy",
                        "Event",
                        &["teaser", "november"],
                        &["TikTok", "Instagram"],
                    ),
                    (
                        "p-sep-01",
                        9,
                        2,
                        "September Planning",
                        "Pillar I",
                        "Carousel",
                        "10:00",
                        "Done",
                        "The month, mapped out",
                        "Reach",
                        &["planning", "september"],
                        &["Instagram"],
                    ),
                    (
                        "p-sep-02",
                        9,
                        5,
                        "Morning Coffee Ritual",
                        "Pillar I",
                        "Short-video",
                        "07:00",
                        "Done",
                        "Three minutes of calm",
                        "Niche",
                        &["coffee", "morning"],
                        &["TikTok"],
                    ),
                    (
                        "p-sep-03",
                        9,
                        9,
                        "Studio Shelf Styling",
                        "Pillar III",
                        "Long-video",
                        "18:00",
                        "Done",
                        "Objects with a story",
                        "Branded",
                        &["desksetup", "styling"],
                        &["Youtube"],
                    ),
                    (
                        "p-sep-04",
                        9,
                        13,
                        "Lens Comparison",
                        "Pillar II",
                        "Long-video",
                        "20:00",
                        "Done",
                        "35mm vs 50mm at home",
                        "Niche",
                        &["camera", "gear"],
                        &["Youtube"],
                    ),
                    (
                        "p-sep-05",
                        9,
                        17,
                        "Weeknight Pasta",
                        "Pillar I",
                        "Short-video",
                        "18:30",
                        "Done",
                        "Twenty minutes, one pan",
                        "Reach",
                        &["food", "recipe"],
                        &["Instagram", "TikTok"],
                    ),
                    (
                        "p-sep-06",
                        9,
                        21,
                        "Editing Workflow",
                        "Pillar II",
                        "Short-video",
                        "19:00",
                        "Done",
                        "My five-step edit",
                        "Niche",
                        &["editing", "workflow"],
                        &["TikTok"],
                    ),
                    (
                        "p-sep-07",
                        9,
                        25,
                        "Books That Changed My Mind",
                        "Pillar III",
                        "Carousel",
                        "12:00",
                        "Done",
                        "Three reads worth your time",
                        "Niche",
                        &["books", "reading"],
                        &["Instagram"],
                    ),
                    (
                        "p-sep-08",
                        9,
                        29,
                        "September Wrap",
                        "Pillar I",
                        "Story",
                        "10:00",
                        "Done",
                        "Thank you for a great month",
                        "Reach",
                        &["recap", "september"],
                        &["Instagram"],
                    ),
                    (
                        "p-nov-01",
                        11,
                        2,
                        "November Teaser",
                        "Pillar II",
                        "Short-video",
                        "19:00",
                        "Design",
                        "Something new is coming",
                        "Event",
                        &["november", "teaser"],
                        &["TikTok"],
                    ),
                    (
                        "p-nov-02",
                        11,
                        6,
                        "Holiday Gift Guide",
                        "Pillar III",
                        "Carousel",
                        "12:00",
                        "Design",
                        "Gifts under 1000 THB",
                        "Branded",
                        &["holiday", "giftguide"],
                        &["Instagram"],
                    ),
                    (
                        "p-nov-03",
                        11,
                        12,
                        "Winter Desk Setup",
                        "Pillar III",
                        "Long-video",
                        "18:00",
                        "Start",
                        "Warmer tones for colder days",
                        "Niche",
                        &["desksetup", "winter"],
                        &["Youtube"],
                    ),
                    (
                        "p-nov-04",
                        11,
                        20,
                        "Year in Review Prep",
                        "Pillar I",
                        "Long-video",
                        "20:00",
                        "Start",
                        "Pulling the numbers together",
                        "Reach",
                        &["recap", "data"],
                        &["Youtube", "Instagram"],
                    ),
                ];
                for &(
                    id,
                    month,
                    day,
                    topic,
                    pillar,
                    format,
                    time,
                    status,
                    hook,
                    group,
                    tags,
                    platforms,
                ) in more
                {
                    let date = format!("2026-{month:02}-{day:02}");
                    let caption = format!("{topic} — the full story.");
                    let done = status == "Done";
                    v.push(post(
                        id,
                        month,
                        2026,
                        topic,
                        pillar,
                        format,
                        &date,
                        time,
                        status,
                        hook,
                        &caption,
                        "Save for later",
                        group,
                        tags,
                        done,
                        platforms,
                    ));
                }
                // Mirrors the mock seed: one row already locked by another user (US-014 demo).
                if let Some(p) = v.iter_mut().find(|p| p.id == "p-night") {
                    p.locked_by = Some("Editor Earn".into());
                }
                v
            },
            ideas: vec![
                Idea {
                    id: "i-1".into(),
                    topic: "Rainy Day Reads".into(),
                    format: "Long-video".into(),
                    idea: "Cozy reading vlog".into(),
                    link: String::new(),
                    done: false,
                },
                Idea {
                    id: "i-2".into(),
                    topic: "Camera Roll Dump".into(),
                    format: "Short-video".into(),
                    idea: "Weekly photo dump".into(),
                    link: String::new(),
                    done: false,
                },
                Idea {
                    id: "i-3".into(),
                    topic: "Q&A Sunday".into(),
                    format: "Long-video".into(),
                    idea: "Answer comments on camera".into(),
                    link: String::new(),
                    done: true,
                },
                Idea {
                    id: "i-4".into(),
                    topic: "October Desk Refresh".into(),
                    format: "Short-video".into(),
                    idea: "Fall-themed desk update with a 500 THB budget".into(),
                    link: String::new(),
                    done: false,
                },
                Idea {
                    id: "i-5".into(),
                    topic: "Creator Budget Diary".into(),
                    format: "Long-video".into(),
                    idea: "A month of spending, itemized".into(),
                    link: String::new(),
                    done: false,
                },
                Idea {
                    id: "i-6".into(),
                    topic: "Hashtag Audit".into(),
                    format: "Short-video".into(),
                    idea: "Which tags actually moved reach this quarter".into(),
                    link: String::new(),
                    done: false,
                },
            ],
            hashtags: vec![
                HashtagGroup {
                    id: "g-niche".into(),
                    title: "Niche".into(),
                    tags: vec!["selfcare".into(), "budget".into(), "desksetup".into()],
                },
                HashtagGroup {
                    id: "g-reach".into(),
                    title: "Reach".into(),
                    tags: vec!["morning".into(), "vlog".into(), "slow".into()],
                },
                HashtagGroup {
                    id: "g-branded".into(),
                    title: "Branded".into(),
                    tags: vec!["feed".into(), "aesthetic".into()],
                },
                HashtagGroup {
                    id: "g-event".into(),
                    title: "Event".into(),
                    tags: vec!["march".into()],
                },
            ],
            metrics: {
                let mut rows = vec![
                    Metric {
                        post_id: "p-morning".into(),
                        platform: "Instagram".into(),
                        likes: 1200,
                        views: 15000,
                    },
                    Metric {
                        post_id: "p-morning".into(),
                        platform: "TikTok".into(),
                        likes: 3400,
                        views: 42000,
                    },
                    Metric {
                        post_id: "p-night".into(),
                        platform: "Youtube".into(),
                        likes: 300,
                        views: 5200,
                    },
                ];
                // (post_id, platform, likes, views) — keeps the two-month trend chart full.
                let more: &[(&str, &str, u64, u64)] = &[
                    ("p-oct-01", "Instagram", 2_140, 38_500),
                    ("p-oct-01", "TikTok", 5_820, 91_000),
                    ("p-oct-02", "Instagram", 1_480, 22_400),
                    ("p-oct-03", "TikTok", 3_960, 74_000),
                    ("p-oct-04", "Instagram", 920, 12_600),
                    ("p-oct-05", "Facebook", 1_120, 26_800),
                    ("p-oct-05", "Instagram", 1_760, 31_200),
                    ("p-oct-06", "Youtube", 2_640, 58_000),
                    ("p-oct-07", "TikTok", 4_410, 83_500),
                    ("p-oct-08", "Youtube", 1_980, 44_700),
                    ("p-oct-09", "Instagram", 2_260, 40_300),
                    ("p-oct-09", "TikTok", 4_870, 88_400),
                    ("p-sep-01", "Instagram", 1_240, 18_900),
                    ("p-sep-02", "TikTok", 2_880, 52_000),
                    ("p-sep-03", "Youtube", 1_740, 39_600),
                    ("p-sep-04", "Youtube", 2_100, 47_800),
                    ("p-sep-05", "Instagram", 1_960, 34_500),
                    ("p-sep-05", "TikTok", 3_520, 66_200),
                    ("p-sep-06", "TikTok", 2_430, 49_800),
                    ("p-sep-07", "Instagram", 1_310, 21_700),
                    ("p-sep-08", "Instagram", 870, 11_400),
                ];
                for &(post_id, platform, likes, views) in more {
                    rows.push(Metric {
                        post_id: post_id.into(),
                        platform: platform.into(),
                        likes,
                        views,
                    });
                }
                rows
            },
            txns: vec![
                Txn {
                    id: "t-1".into(),
                    date: "2026-01-05".into(),
                    amount: 15000.0,
                    kind: "IN".into(),
                    category: "Sponsorship".into(),
                    sub: "Brand A".into(),
                },
                Txn {
                    id: "t-2".into(),
                    date: "2026-01-12".into(),
                    amount: 3200.0,
                    kind: "OUT".into(),
                    category: "Gear".into(),
                    sub: "Mic".into(),
                },
                Txn {
                    id: "t-3".into(),
                    date: "2026-02-03".into(),
                    amount: 15000.0,
                    kind: "IN".into(),
                    category: "Sponsorship".into(),
                    sub: "Brand A".into(),
                },
                Txn {
                    id: "t-4".into(),
                    date: "2026-02-09".into(),
                    amount: 1500.0,
                    kind: "OUT".into(),
                    category: "Props".into(),
                    sub: "Set decor".into(),
                },
                Txn {
                    id: "t-5".into(),
                    date: "2026-02-15".into(),
                    amount: 4800.0,
                    kind: "OUT".into(),
                    category: "Editing".into(),
                    sub: "Freelancer".into(),
                },
                Txn {
                    id: "t-6".into(),
                    date: "2026-02-20".into(),
                    amount: 2200.0,
                    kind: "IN".into(),
                    category: "Affiliate".into(),
                    sub: "Links".into(),
                },
                Txn {
                    id: "t-7".into(),
                    date: "2026-09-03".into(),
                    amount: 18000.0,
                    kind: "IN".into(),
                    category: "Sponsorship".into(),
                    sub: "Brand B".into(),
                },
                Txn {
                    id: "t-8".into(),
                    date: "2026-09-08".into(),
                    amount: 2400.0,
                    kind: "OUT".into(),
                    category: "Gear".into(),
                    sub: "Tripod".into(),
                },
                Txn {
                    id: "t-9".into(),
                    date: "2026-09-16".into(),
                    amount: 3200.0,
                    kind: "OUT".into(),
                    category: "Editing".into(),
                    sub: "Freelancer".into(),
                },
                Txn {
                    id: "t-10".into(),
                    date: "2026-09-28".into(),
                    amount: 2600.0,
                    kind: "IN".into(),
                    category: "Affiliate".into(),
                    sub: "Links".into(),
                },
                Txn {
                    id: "t-11".into(),
                    date: "2026-10-02".into(),
                    amount: 22000.0,
                    kind: "IN".into(),
                    category: "Sponsorship".into(),
                    sub: "Brand C".into(),
                },
                Txn {
                    id: "t-12".into(),
                    date: "2026-10-05".into(),
                    amount: 1800.0,
                    kind: "OUT".into(),
                    category: "Props".into(),
                    sub: "Set decor".into(),
                },
                Txn {
                    id: "t-13".into(),
                    date: "2026-10-09".into(),
                    amount: 4500.0,
                    kind: "OUT".into(),
                    category: "Software".into(),
                    sub: "Annual plan".into(),
                },
                Txn {
                    id: "t-14".into(),
                    date: "2026-10-14".into(),
                    amount: 3100.0,
                    kind: "IN".into(),
                    category: "Affiliate".into(),
                    sub: "Links".into(),
                },
                Txn {
                    id: "t-15".into(),
                    date: "2026-10-17".into(),
                    amount: 5200.0,
                    kind: "OUT".into(),
                    category: "Gear".into(),
                    sub: "Lens".into(),
                },
                Txn {
                    id: "t-16".into(),
                    date: "2026-10-19".into(),
                    amount: 9500.0,
                    kind: "IN".into(),
                    category: "Ad revenue".into(),
                    sub: "October".into(),
                },
            ],
            workspaces: vec![Workspace {
                id: DEFAULT_WORKSPACE_ID.into(),
                name: "workspace".into(),
                created: stamp(),
                owner: String::new(),
                members: vec![],
                brand: Brand {
                    channel: "Studio Channel".into(),
                    positioning: "Slow living, honest reviews".into(),
                    slogan: "Make room for slow".into(),
                    audience: "20–34, city creatives".into(),
                    voice: "Warm, direct, no hype".into(),
                    dos: vec!["Show the process".into(), "Credit sources".into()],
                    donts: vec!["No clickbait".into(), "No fake urgency".into()],
                    palette: vec![
                        "#111111".into(),
                        "#555555".into(),
                        "#999999".into(),
                        "#CCCCCC".into(),
                    ],
                    fonts: vec!["Noto Sans Thai".into(), "DejaVu Sans".into()],
                    logos: vec![],
                    moodboard: vec![],
                    cover_desktop: String::new(),
                    cover_mobile: String::new(),
                    radius: 12,
                    fill_opacity: 100,
                    stroke_width: 1,
                    shadow: "soft".into(),
                },
                connections: {
                    // Demo seed: the Meta slot arrives connected so the
                    // wireframe shows a realistic account.
                    let mut conns = blank_connections();
                    if let Some(c) = conns.iter_mut().find(|c| c.id == "meta") {
                        c.status = "connected".into();
                        c.handle = "https://www.facebook.com/profile.php?id=102400000000001".into();
                        c.external_id = "102400000000001".into();
                        c.scopes = vec![
                            "pages_show_list".into(),
                            "pages_read_engagement".into(),
                            "pages_manage_posts".into(),
                            "read_insights".into(),
                            "business_management".into(),
                            "instagram_basic".into(),
                            "instagram_manage_insights".into(),
                            "ads_read".into(),
                            "ads_management".into(),
                        ];
                        c.token_type = "long-lived".into();
                        c.expires_at = Some("2026-10-18".into());
                        c.last_sync = Some("2026-03-01 06:00".into());
                        c.media_count = 214;
                    }
                    conns
                },
                live: seed_live(),
                ads: seed_ads(),
                ads_manage: false,
                pugu_workspace_id: String::new(),
                pugu_workspace_name: String::new(),
                pugu_linked_at: None,
                link_page: crate::model::LinkPage {
                    title: "Studio Channel".into(),
                    bio: "Slow living, honest reviews — links to everything we make.".into(),
                    slug: "studio-channel".into(),
                    avatar_url: String::new(),
                    theme: "light".into(),
                    accent: "#111111".into(),
                    published: true,
                    links: vec![
                        crate::model::LinkItem {
                            id: "lnk-youtube".into(),
                            label: "Latest video".into(),
                            url: "https://www.youtube.com/@studiochannel".into(),
                            enabled: true,
                        },
                        crate::model::LinkItem {
                            id: "lnk-shop".into(),
                            label: "Shop the collection".into(),
                            url: "https://example.com/shop".into(),
                            enabled: true,
                        },
                        crate::model::LinkItem {
                            id: "lnk-newsletter".into(),
                            label: "Join the newsletter".into(),
                            url: "https://example.com/newsletter".into(),
                            enabled: true,
                        },
                    ],
                    updated_at: stamp(),
                },
            }],
            content: seed_content(),
            campaigns: seed_campaigns(),
            reviews: Vec::new(),
            post_workspace: HashMap::new(),
            idea_workspace: HashMap::new(),
            hashtag_workspace: HashMap::new(),
            metric_workspace: HashMap::new(),
            txn_workspace: HashMap::new(),
            content_workspace: HashMap::new(),
            campaign_workspace: HashMap::new(),
            accounts: {
                let mut accounts = HashMap::new();
                for (name, username, email) in [
                    ("Studio Owner", "owner", "owner@studio.local"),
                    ("Editor Earn", "editor", "editor@studio.local"),
                ] {
                    accounts.insert(
                        email.to_string(),
                        Account {
                            name: name.into(),
                            username: username.into(),
                            email: email.into(),
                            password_hash: hash_password("demo1234"),
                            email_verified: true,
                            plan: default_plan(),
                            last_active: None,
                        },
                    );
                }
                accounts
            },
            sessions: HashMap::new(),
            oauth: crate::oauth::OauthSettings::from_env(),
            composio: crate::composio::ComposioSettings::from_env(),
            pugu: crate::pugu::PuguSettings::from_env(),
            composio_pending: HashMap::new(),
            pugu_brain: HashMap::new(),
            pugu_rows: HashMap::new(),
            pugu_last_poll: HashMap::new(),
            pugu_pending: HashMap::new(),
            social_publishes: HashMap::new(),
            pugu_audit: std::collections::VecDeque::new(),
            mcp_sessions: HashMap::new(),
            oauth_states: HashMap::new(),
            oauth_picks: HashMap::new(),
            platform_tokens: HashMap::new(),
            platform_tokens_enc: HashMap::new(),
            token_salt: crate::secrets::to_hex(&crate::secrets::new_salt()),
            token_sealing_key: None,
            login_attempts: HashMap::new(),
            demo_mode: true,
            allow_registration: true,
            admin_token: None,
            fonts_dir: None,
            images_dir: None,
            r2: None,
            db: None,
        };
        store.backfill_workspace_maps(DEFAULT_WORKSPACE_ID);
        store
    }

    /// A clean production workspace: the same config defaults as [`Self::seed`]
    /// (platforms, pillars, statuses, roles) but without the wireframe demo
    /// rows, demo users, or demo accounts. `apply_env` then adds the bootstrap
    /// Owner from `ADMIN_EMAIL`/`ADMIN_PASSWORD`.
    pub fn fresh() -> Self {
        let mut store = Self::seed();
        store.posts.clear();
        store.ideas.clear();
        store.hashtags.clear();
        store.metrics.clear();
        store.txns.clear();
        store.content.clear();
        store.campaigns.clear();
        store.reviews.clear();
        store.post_workspace.clear();
        store.idea_workspace.clear();
        store.hashtag_workspace.clear();
        store.metric_workspace.clear();
        store.txn_workspace.clear();
        store.content_workspace.clear();
        store.campaign_workspace.clear();
        // Keep one disconnected stub per platform so the UI can connect them
        // (the demo handles/tokens are dropped).
        for workspace in &mut store.workspaces {
            workspace.connections = workspace
                .connections
                .iter()
                .map(Self::disconnected_stub)
                .collect();
            workspace.brand = Brand::empty();
            workspace.live = crate::model::LiveData::default();
            workspace.ads = crate::model::AdsData::default();
            workspace.ads_manage = false;
            workspace.link_page = crate::model::LinkPage::default();
        }
        store.setup.users.clear();
        store.setup.owner = String::new();
        store.accounts.clear();
        store.sessions.clear();
        store.demo_mode = false;
        store.allow_registration = false;
        store
    }
}

/// True when the process should boot with the wireframe demo seed
/// (`DEMO_MODE=1`); production deployments leave it unset.
pub fn demo_env() -> bool {
    env_bool("DEMO_MODE", false)
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_writes_owner_only_files() {
        let dir = std::env::temp_dir().join(format!("cp-store-test-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.json");

        write_atomic(&path, br#"{"ok":true}"#).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), br#"{"ok":true}"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "snapshot must not be group/world readable");
        }
        // no temp files left behind
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file was not renamed away");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn snapshot_never_contains_session_tokens() {
        let mut store = Store::seed();
        let token = store.open_session("owner@studio.local");
        assert_eq!(token.len(), 64);

        let json = String::from_utf8(store.snapshot_bytes().unwrap()).unwrap();
        assert!(
            !json.contains(&token),
            "live token leaked into the snapshot"
        );
        assert!(
            json.contains(&session_key(&token)),
            "only the hash is persisted"
        );
    }

    #[test]
    fn platform_tokens_persist_sealed_and_reload() {
        let secret = "unit-test-admin-secret-0123456789";
        let mut store = Store::seed();
        store.enable_token_vault(secret);
        store.set_platform_token(DEFAULT_WORKSPACE_ID, "meta", "EAAB-page-token");
        assert_eq!(
            store
                .platform_token(DEFAULT_WORKSPACE_ID, "meta")
                .as_deref(),
            Some("EAAB-page-token")
        );

        let bytes = store.snapshot_bytes().unwrap();
        let json = String::from_utf8(bytes.clone()).unwrap();
        assert!(
            !json.contains("EAAB-page-token"),
            "plaintext token leaked into the snapshot"
        );
        assert!(json.contains("platform_tokens_enc"), "{json}");

        let dir = std::env::temp_dir().join(format!("cp-vault-test-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.json");
        std::fs::write(&path, &bytes).unwrap();

        let mut reloaded = Store::load_or_seed(&path).unwrap();
        reloaded.enable_token_vault(secret);
        assert_eq!(
            reloaded
                .platform_token(DEFAULT_WORKSPACE_ID, "meta")
                .as_deref(),
            Some("EAAB-page-token"),
            "sealed token must survive a restart"
        );

        // A different deployment secret cannot open the vault.
        let mut stranger = Store::load_or_seed(&path).unwrap();
        stranger.enable_token_vault("another-admin-secret-9876543210");
        assert!(stranger
            .platform_token(DEFAULT_WORKSPACE_ID, "meta")
            .is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sessions_survive_a_restart_as_hashes() {
        let mut store = Store::seed();
        let token = store.open_session("owner@studio.local");
        assert!(store.session(&token).is_some(), "session opens");

        let bytes = store.snapshot_bytes().unwrap();
        let json = String::from_utf8(bytes.clone()).unwrap();
        assert!(
            !json.contains(&token),
            "the raw bearer token must never be persisted"
        );

        let dir = std::env::temp_dir().join(format!("cp-session-test-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.json");
        std::fs::write(&path, &bytes).unwrap();

        let mut reloaded = Store::load_or_seed(&path).unwrap();
        assert!(
            reloaded.session(&token).is_some(),
            "a restart keeps the user signed in"
        );
        reloaded.revoke_session(&token);
        assert!(reloaded.session(&token).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn platform_tokens_stay_in_memory_without_a_vault() {
        let mut store = Store::seed();
        store.set_platform_token(DEFAULT_WORKSPACE_ID, "meta", "EAAB-page-token");
        let json = String::from_utf8(store.snapshot_bytes().unwrap()).unwrap();
        assert!(!json.contains("EAAB-page-token"));
        assert!(
            !json.contains("platform_tokens_enc"),
            "nothing sealed without a vault"
        );
    }

    #[test]
    fn sealed_tokens_cannot_be_swapped_between_workspace_slots() {
        let mut store = Store::seed();
        store.enable_token_vault("unit-test-admin-secret-0123456789");
        store.set_platform_token(DEFAULT_WORKSPACE_ID, "meta", "EAAB-page-token");

        let source = Store::token_key(DEFAULT_WORKSPACE_ID, "meta");
        let sealed = store.platform_tokens_enc.remove(&source).unwrap();
        store.platform_tokens.clear();
        let other = Store::token_key("ws-other", "meta");
        store.platform_tokens_enc.insert(other.clone(), sealed);

        assert!(
            store.platform_token("ws-other", "meta").is_none(),
            "a sealed token moved to another workspace must fail closed"
        );
        assert!(
            !store.platform_tokens.contains_key(&other),
            "a failed open must not cache a token"
        );
    }

    #[test]
    fn clearing_tokens_removes_both_copies() {
        let mut store = Store::seed();
        store.enable_token_vault("unit-test-admin-secret-0123456789");
        store.set_platform_token(DEFAULT_WORKSPACE_ID, "meta", "tok");
        store.clear_platform_token(DEFAULT_WORKSPACE_ID, "meta");
        assert!(store.platform_token(DEFAULT_WORKSPACE_ID, "meta").is_none());
        assert!(store.platform_tokens_enc.is_empty());

        store.set_platform_token(DEFAULT_WORKSPACE_ID, "meta", "tok2");
        store.clear_workspace_tokens(DEFAULT_WORKSPACE_ID);
        assert!(store.platform_tokens.is_empty());
        assert!(store.platform_tokens_enc.is_empty());
    }
}
