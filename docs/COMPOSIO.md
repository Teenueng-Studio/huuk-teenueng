# Composio setup (social connectors + MCP)

Huuk uses [Composio](https://composio.dev) as the credential broker for social
platforms. The server keeps one project API key; provider OAuth tokens stay in
Composio and never enter the snapshot.

## 1. Keys

| Key | Prefix | Used for |
|---|---|---|
| Project API key | `ak_...` | Recommended. REST v3.1: Connect Links, connected accounts, tools, sessions |
| User key | `uak_...` | Works for local/owner verification (`x-user-api-key`); reaches every project the user can access |
| Scoped MCP key | `ak_...` | Optional; returned to MCP clients so they never receive the full project key |
| Connect/session key | `ck_...` | **Not accepted** by the Platform REST API — it returns `401 APIKey_InvalidAPIKey` |

Create the project key at **platform.composio.dev → Settings → Project
Settings → API Keys**. A CLI login (`composio login`) stores a `uak_` user key
that also works through `COMPOSIO_USER_API_KEY`; Huuk picks the header from the
key prefix.

```env
COMPOSIO_API_KEY=ak_...
COMPOSIO_BASE_URL=https://backend.composio.dev/api/v3.1
# Optional: Session management + Session tool execution only.
COMPOSIO_MCP_API_KEY=ak_...
PUBLIC_URL=https://app.example.com   # Composio must reach /api/oauth/*/complete/*
```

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

Without an Auth Config, session creation fails with
`The following toolkits require auth configs but none exist and cannot be auto-created`.
Create them with:

```sh
composio dev auth-configs create huuk_instagram --toolkit instagram \
  --project-name teenuengstudio_workspace_first_project
```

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
