# Huuk ↔ Pugu integration contract

Huuk is the client. Pugu is cookie-only and same-origin, so every call below is
server-to-server from Huuk. This document is the contract Huuk implements today
so the Pugu side (issues #32–#38) can be reconciled.

Pugu production base: `https://pugu.teenueng.com`  
Override locally with `PUGU_API_URL`.

## Configuration (Huuk)

| Variable | Purpose |
|---|---|
| `PUGU_API_URL` | Pugu origin. Default `https://pugu.teenueng.com` |
| `PUGU_SERVICE_TOKEN` | Bootstrap bearer used only for health and the one-time code exchange |
| `PUGU_TIMEOUT_SECS` | Request timeout, clamped 5–60, default 15 |
| `PUBLIC_URL` | Huuk public origin; callback is `{PUBLIC_URL}/api/integrations/pugu/callback` |

Huuk never stores a Pugu cookie or token in the browser. After the handoff it
seals the workspace credential with `server/src/secrets.rs` (AAD
`{workspace_id}:pugu`).

## Auth

1. Workspace-scoped tokens are prefixed `pgi_`.
2. Every data request sends `Authorization: Bearer <token>`.
3. Pugu resolves `(workspace_id, scopes)` from the token. A client-supplied
   workspace id is never authoritative. Huuk does **not** send `?workspace=`.
4. Scopes Huuk requests: `brand:read`, `calendar:read`, `calendar:write`.

### Owner handoff

1. Huuk owner: `POST /api/integrations/pugu/link` → `{ url }` plus HttpOnly
   `cp_pugu_link_state` cookie.
2. Browser opens Pugu:

```
GET {PUGU_API_URL}/integrations/huuk/authorize
  ?state=<single-use>
  &redirect_uri={PUBLIC_URL}/api/integrations/pugu/callback
  &workspace_id=<huuk workspace id>
  &workspace_name=<urlencoded name>
  &scopes=brand:read,calendar:read,calendar:write
```

3. Pugu redirects to Huuk with `?code=<one-time>&state=<same state>`.
4. Huuk exchanges the code:

```
POST {PUGU_API_URL}/api/integrations/v1/token
Authorization: Bearer {PUGU_SERVICE_TOKEN}
Content-Type: application/json

{ "code": "<one-time>", "redirect_uri": "{PUBLIC_URL}/api/integrations/pugu/callback" }
```

Success body (camelCase or snake_case accepted):

```json
{
  "token": "pgi_…",
  "workspaceId": "7",
  "workspaceName": "Acme",
  "scopes": ["brand:read", "calendar:read", "calendar:write"]
}
```

`credential` is accepted as an alias of `token`.

5. Unlink: Huuk calls revoke, then clears the sealed credential. Synced rows stay.

```
POST {PUGU_API_URL}/api/integrations/v1/token/revoke
Authorization: Bearer pgi_…
{}
```

## Data endpoints

All require the workspace `pgi_` token.

| Method | Path | Scope | Notes |
|---|---|---|---|
| `GET` | `/api/integrations/v1/health` | none / service token | `{ "ok": true }` |
| `GET` | `/api/integrations/v1/brand-brain` | `brand:read` | Normalized Brand Brain |
| `GET` | `/api/integrations/v1/content-calendar?updatedSince=` | `calendar:read` | `{ "rows": [ … ] }` |
| `POST` | `/api/integrations/v1/content-calendar/upsert` | `calendar:write` | `{ "rows": [ row ] }` |
| `POST` | `/api/integrations/v1/content-calendar/batch` | `calendar:write` | `{ "rows": [ … ] }` used for metrics write-back |

### Brand Brain response

```json
{
  "workspaceId": 7,
  "generatedAt": "2026-12-30T00:00:00Z",
  "revision": "…",
  "voice": [{ "id": "v1", "title": "Warm", "tone": "…", "do": [], "dont": [], "examples": [], "updatedAt": "…" }],
  "audiences": [{ "id": "a1", "title": "Creators", "description": "…", "painPoints": [], "goals": [], "channels": [], "updatedAt": "…" }],
  "products": [{ "id": "p1", "title": "Planner", "summary": "…", "audience": "…", "price": "…", "differentiators": [], "updatedAt": "…" }],
  "pillars": [{ "id": "m1", "title": "Calm", "message": "…", "proofPoints": [], "audience": "…", "updatedAt": "…" }]
}
```

Huuk also accepts `voices` and `messaging-pillars`. Missing fields become empty
strings/arrays. Deleted entries should be omitted.

Huuk caches the normalized copy per workspace for 5 minutes. `?refresh=1` forces
a fetch. If Pugu is down and a cache exists, Huuk returns the stale copy with
`stale: true` instead of an error page.

### Content calendar row

External key: `huukId` = `post:<id>` or `content:<id>`.

Columns Huuk writes:

`huukId`, `title`, `pillar`, `format`, `goal`, `date`, `time`, `status`, `hook`,
`caption`, `cta`, `hashtags`, `platforms`, `huukWorkspaceId`, `contentId`,
`publishedAt`, `publishedUrl`, `reach`, `impressions`, `engagement`,
`lastSyncedAt`, `huukUrl`.

Pugu-only (Huuk never overwrites): `notes`, `assignee`, `productionStatus`.

Upsert rules Huuk relies on:

- Insert when `huukId` is absent; update known columns when it exists.
- Never delete; Huuk archives by setting `status` to `archived`.
- Ignore unknown columns.
- Re-upsert of the same `huukId` must not create a second row. A `409` with the
  existing entry id is treated as success.

### Field ownership and conflicts

- Huuk authoritative: title/topic, pillar, format, goal, platforms, hook, cta, body.
- Shared: date, time, status, caption, hashtags.
- Pugu authoritative: notes, assignee, productionStatus.

Huuk stores a hash of the last pushed comparable fields. On pull it applies only
shared fields whose Pugu copy changed. If both sides changed, the row is marked
`conflict` and neither side is overwritten. Locked posts (`Post.lockedBy`) are
never written in either direction.

Pushes debounce ~2s. A background poll runs every 30s. GET retries on 429/5xx;
POST does not retry automatically (the row stays `pending` for a later retry).

## Errors

Stable JSON:

```json
{ "code": "missing_scope", "message": "brand:read is required" }
```

| Status | Huuk behaviour |
|---|---|
| 401 | Ask the owner to relink |
| 403 | Surface missing scope |
| 409 | Treat calendar upsert as already present |
| 422 | Keep the row pending and show the message |
| 429 / 5xx | Retry GETs; keep last Brand Brain cache |

Huuk also accepts a nested `{ "error": { "message": "…" } }` body.

## Huuk endpoints (browser → Huuk)

| Method | Path | Who |
|---|---|---|
| `POST` | `/api/integrations/pugu/link` | Workspace owner |
| `GET` | `/api/integrations/pugu/callback` | Browser return from Pugu |
| `GET` | `/api/integrations/pugu/status` | Any workspace member |
| `DELETE` | `/api/integrations/pugu/link` | Workspace owner |
| `GET` | `/api/integrations/pugu/brand-brain` | Signed-in workspace member |
| `POST` | `/api/integrations/pugu/brand-brain/apply` | Workspace owner |
| `GET` | `/api/integrations/pugu/sync-state` | Workspace member |
| `POST` | `/api/integrations/pugu/sync/retry` | Workspace member |

Workspace isolation is enforced on the server from the session and
`X-Workspace-Id`. A member cannot link or unlink. A replayed `state`/`code` is
rejected.

## Optional later (Pugu #35 / #36)

- HMAC webhook `POST /api/integrations/pugu/events` — not required; polling is
  the fallback.
- Deep links Huuk already emits:
  - `{PUGU}/entries?type=<slug>&workspace=<id>&entry=<id>`
  - `{PUGU}/sheet/content-calendar/<huukId>?workspace=<id>`

## Local mock

```fish
bun ops/scripts/mock-pugu.mjs
```

The mock listens on `http://127.0.0.1:8790`, auto-approves the authorize page,
and implements every endpoint above. Point Huuk at it with
`PUGU_API_URL=http://127.0.0.1:8790` and
`PUGU_SERVICE_TOKEN=mock-pugu-service`.
