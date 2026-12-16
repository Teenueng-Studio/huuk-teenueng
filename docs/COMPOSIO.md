# Composio setup (social connectors + MCP)

Huuk uses [Composio](https://composio.dev) as the credential broker for social
platforms. The server keeps one project API key; provider OAuth tokens stay in
Composio and never enter the snapshot.

## 1. Keys

| Key | Prefix | Used for |
|---|---|---|
| Project API key | `ak_...` | Required. REST v3.1: Connect Links, connected accounts, tools, sessions |
| User key | `uak_...` | Local/owner verification only (`x-user-api-key`); reaches every project the user can access — never use in production |
| Scoped MCP key | `ak_...` | Required for MCP. Session management + Session tool execution only; MCP fails closed without it |
| Connect/session key | `ck_...` | **Not accepted** by the Platform REST API — it returns `401 APIKey_InvalidAPIKey` |

Create the project key at **platform.composio.dev → Settings → Project
Settings → API Keys**. A CLI login (`composio login`) stores a `uak_` user key
that also works through `COMPOSIO_USER_API_KEY`; Huuk picks the header from the
key prefix.

```env
COMPOSIO_API_KEY=ak_...
COMPOSIO_BASE_URL=https://backend.composio.dev/api/v3.1
# Required for MCP: Session management + Session tool execution only.
COMPOSIO_MCP_API_KEY=ak_...
PUBLIC_URL=https://app.example.com   # Composio must reach /api/oauth/*/complete/*
```

### Production key hardening (#21)

- Keys come only from the environment (production: the VM secret store via
  `deploy/.env.vm`, never committed). The codebase contains placeholders
  (`ak_...`, `uak_...`) only.
- Nothing logs or returns the REST project key: `Debug` prints only
  `configured`/`mcp_key` booleans, error strings redact both keys, and the
  only key ever sent to a client is the scoped MCP key in `POST /api/mcp/session`.
- Missing keys fail fast: REST without `COMPOSIO_API_KEY` reports
  `Composio is not configured (set COMPOSIO_API_KEY)`; MCP without
  `COMPOSIO_MCP_API_KEY` (or with it equal to the project key) is rejected —
  the project key is never substituted.
- Keys are scoped per workspace: every session uses `user_id = huuk:{workspace_id}`,
  connected accounts live on that workspace's `PlatformConnection.composioAccounts`,
  and MCP list/revoke filter by `workspace_id`.
- Startup warnings (no key material printed): `uak_` REST key, missing MCP key,
  MCP key equal to the project key.

Rotation checklist (dashboard/VM access, out-of-band):

1. Create the `ak_` project key and the scoped `COMPOSIO_MCP_API_KEY`.
2. Write them into the gitignored `deploy/.env.vm`, restart, confirm the startup
   warnings are gone.
3. Revoke any exposed `uak_`, `ck_`, and `xver` tokens.
4. Re-run `git grep -nE 'uak_[A-Za-z0-9_-]{10,}|ck_[A-Za-z0-9_-]{10,}'`; only
   placeholders should remain. History check: `git log -p -S "ak_"` shows no
   committed secret (only `ak_...` placeholders and `ak_test_*` test fixtures).

## 2. Auth Configs

Current project (`teenuengstudio_workspace_first_project`) has managed Auth
Configs for `facebook`, `instagram`, and `youtube`. Connect Links for those three
were verified against the live Composio API.

| Toolkit | Managed OAuth | Notes |
|---|---|---|
| `facebook` | Yes | Facebook Pages only |
| `instagram` | Yes | Business/Creator accounts only |
| `youtube` | Yes | Google OAuth |
| `threads` | No | Create a Threads app and add its id/secret to a Composio Auth Config |
| `tiktok` | No | Create a TikTok app and add its client key/secret; publishing needs an audited app |
| `twitter` | No | Customer-owned X app (no managed OAuth); link the app to an X project |

Without an Auth Config, session creation fails with
`The following toolkits require auth configs but none exist and cannot be auto-created`.
Huuk rewrites that raw error into an actionable message naming the toolkit and
this section (see `missing_auth_config_message`; unrelated errors pass through
untouched). Create them with:

```sh
composio dev auth-configs create huuk_instagram --toolkit instagram \
  --project-name teenuengstudio_workspace_first_project
```

### Threads Auth Config

One-time setup (dashboard access required; no secrets go in the repo):

1. Create a Threads app in the Meta developer dashboard (separate App ID/secret
   from any Facebook/Instagram app). Request `threads_basic` +
   `threads_content_publish`.
2. Add the redirect URI `https://backend.composio.dev/api/v1/auth-apps/add`
   to that Threads app's allowed redirects.
3. Create a Threads **Auth Config** in the Huuk Composio project with the app's
   ID/secret.
4. Verify per-workspace Connect: connect from a second workspace and confirm
   the account reference stays on that workspace and revokes cleanly
   (`POST /api/platforms/threads/disconnect` revokes at Composio and clears
   only that workspace's reference). No owner or shared Threads account is
   used for customers; Huuk stores only the account reference, never the token.
5. Confirm publishing through the existing adapter:
   `THREADS_CREATE_AND_SHARE_POST` (text + optional link/image, 500-character
   limit) against the connected account.

Publishing needs no TikTok-style audit; any Threads account with the granted
scopes can post publicly.

### TikTok Auth Config

One-time setup (dashboard access required; no secrets go in the repo):

1. Create a TikTok developer app with **Login Kit** + **Content Posting API**.
   Scopes: `user.info.basic`, `user.info.profile`, `user.info.stats`,
   `video.list`, `video.upload`, `video.publish`.
2. Add the redirect URI `https://backend.composio.dev/api/v1/auth-apps/add`
   to that TikTok app.
3. Create a TikTok **Auth Config** in the Huuk Composio project with the app's
   client key/secret.
4. Verify per-workspace Connect: connect from a second workspace and confirm
   the account reference stays on that workspace and revokes cleanly
   (`POST /api/platforms/tiktok/disconnect` revokes at Composio and clears
   only that workspace's reference). No owner or personal TikTok account is
   used for customers; Huuk stores only the account reference, never the token.

Public-posting audit (community notes from a passed Content Posting API review —
validated against TikTok's Content Sharing Guidelines; no third-party service
involved):

- Direct Post (`video.publish`) review checks the live web UI: call
  `/v2/post/publish/creator_info/query/` before publishing, display the
  creator's nickname/avatar, render an **un-defaulted** privacy dropdown from
  `privacy_level_options`, keep comment/duet/stitch toggles unchecked by
  default, and include commercial-content disclosure controls. The audit
  requires one continuous unedited screen recording: OAuth consent → connect →
  publish → video visible on the TikTok profile.
- Until Direct Post review clears, `video.publish` uploads are forced to
  `SELF_ONLY` (private), the connected TikTok account itself must be private,
  and uploads are capped at 5 users per 24h. `video.upload`
  (`/v2/post/publish/inbox/video/init/`) is the interim path: clips land in
  the creator's TikTok app inbox for manual posting without waiting on audit.
- `PULL_FROM_URL` rejects unverified hosts with `403 url_ownership_unverified` —
  verify the exact media domain/URL prefix in the TikTok Developer Portal or
  use chunked `FILE_UPLOAD`. `video/init` returning `200` only queues
  transcoding; poll `/v2/post/publish/status/fetch/` until `PUBLISH_COMPLETE`
  (or `SEND_TO_USER_INBOX`) before marking a workspace post published.
- Access tokens expire in 24h with rotating refresh tokens. Huuk stores no
  tokens — Composio holds them — so no per-workspace refresh mutex is needed
  in Huuk; concurrent uploads share the workspace's Composio account.

### X Auth Config

One-time setup (dashboard access required; no secrets go in the repo).
Composio has **no managed OAuth for X** — every customer connects with their
own X developer app:

1. Create an app in the X Developer Portal and **link it to a project**
   (unlinked apps fail with `client-not-enrolled` / `App not linked to
   project`). Request scopes `tweet.read`, `users.read` (identity) and
   `tweet.write` (posting).
2. Set the app's OAuth callback to **exactly the callback shown by the current
   Composio auth-config flow** — not a legacy v1 callback from older examples.
3. Create an X **Auth Config** in the Huuk Composio project (toolkit slug
   `twitter`) with that app's client ID/secret.
4. Verify per-workspace Connect and disconnect exactly like TikTok/Threads
   above (`POST /api/composio/twitter/connect`,
   `POST /api/platforms/x/disconnect`). No owner or shared X account is used;
   Huuk stores only the account reference, never the token.

Publishing scope decision (#17): **text (+ inline link) only** via
`TWITTER_CREATION_OF_A_POST` (280 characters, X counts URLs/Unicode specially,
so over-long text is rejected, never truncated). Media needs pre-uploaded
`media_media_ids` (multi-step upload) and is a documented follow-up; app-only
actions (search/counts) read the auth-config bearer token and are out of scope
for Huuk, which publishes and reads the authenticated profile only.

Copy this pattern for any future toolkit: one Auth Config per toolkit,
same per-workspace Connect callback binding, same disconnect flow
(Threads #16 and TikTok #15 already follow it).

## 3. Connect flow

1. Connections → platform → Connect.
2. `GET /api/oauth/{platform}/start` creates a Composio session and Connect Link.
3. The browser authorizes on Composio and returns to
   `/api/oauth/{platform}/complete/{token}`.
4. Huuk stores only `{toolkit, connectedAccountId, status, handle, externalId}`.
   Meta authorizes Facebook first, then Instagram automatically.
5. Disconnect revokes the connected account at Composio.

Huuk stores no social tokens. The only exception is the legacy direct-OAuth
path, used when `COMPOSIO_API_KEY` is unset.

## 4. Publishing and sync

- Facebook: `FACEBOOK_CREATE_POST` / `FACEBOOK_CREATE_PHOTO_POST`
- Instagram: `INSTAGRAM_CREATE_MEDIA_CONTAINER` → `INSTAGRAM_POST_IG_USER_MEDIA_PUBLISH`
- Threads: `THREADS_CREATE_AND_SHARE_POST`
- X: `TWITTER_CREATION_OF_A_POST` (text only, 280 chars); identity via
  `TWITTER_USER_LOOKUP_ME`
- TikTok: `TIKTOK_QUERY_CREATOR_INFO` → `TIKTOK_PUBLISH_VIDEO` (PULL_FROM_URL) →
  poll `TIKTOK_FETCH_PUBLISH_STATUS`. The content needs a public https `video_url`
  (Studio video field); privacy comes from the creator's options (`SELF_ONLY`
  until the app passes audit).
- Meta sync uses Proxy Execute against Graph so the existing parsers keep working.
- Threads/YouTube/TikTok sync uses the toolkit list tools and merges into the
  workspace live mirror.

## 5. Session MCP (owner only)

MCP is not hosted by Huuk. Huuk mints a Composio session scoped to the
workspace's connected toolkits and returns its MCP URL.

```http
POST /api/mcp/session
Cookie: cp_session=...
```

Response:

```json
{
  "sessionId": "sess_...",
  "url": "https://backend.composio.dev/.../mcp",
  "headers": { "x-api-key": "ak_...skipped..." },
  "toolkits": ["facebook", "instagram", "threads"],
  "createdAt": "2026-12-11 10:00"
}
```

Client config:

```json
{
  "mcpServers": {
    "huuk-social": {
      "type": "http",
      "url": "<sessionId URL>",
      "headers": { "x-api-key": "<headers.x-api-key>" }
    }
  }
}
```

- `GET /api/mcp/session` lists the workspace's sessions.
- `DELETE /api/mcp/session/{id}` revokes the Composio session.
- Only `platforms.manage` + workspace owner can create/list/delete.
- The session tool allowlist excludes DMs, ad spend, comment moderation and
  destructive tools. Tool calls still bypass Huuk's draft/plan gates — treat the
  generated key as a secret.
