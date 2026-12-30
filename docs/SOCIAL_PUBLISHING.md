# Social publishing (Facebook, Instagram, Threads)

The publish action posts the current content to a connected channel without
changing the CMS status. When `COMPOSIO_API_KEY` is set, connections and
provider calls go through Composio: Huuk stores only the connected-account
reference, and provider tokens never reach the app. Without Composio, the
legacy direct Meta/Threads OAuth path still works.

| Destination | Composio toolkit | Notes |
|---|---|---|
| Facebook Page | `facebook` | Text, link, or photo post using the content hero image |
| Instagram | `instagram` | Single-image post using the content hero image |
| Threads | `threads` | Text + optional link/image, 500-character limit |
| X | `twitter` | Text, 280-character limit |
| TikTok | `tiktok` | Public https video URL; privacy must be chosen; inbox fallback available |

## Requirements

- Account plan: `agency`, `business`, or `enterprise`
- Permission: `content.publish`
- `COMPOSIO_API_KEY` with Auth Configs for `facebook`, `instagram`, and
  `threads` (Facebook/Instagram/YouTube use Composio-managed OAuth; Threads
  requires your own Threads app credentials inside the Composio Auth Config)
- Connect the platforms from the Connections screen (Composio Connect Link)
- Instagram: content must have a public HTTPS `heroImageUrl`
- Threads: text is limited to 500 characters; Instagram captions to 2,200

## Composio publishing flow

- Facebook: `FACEBOOK_CREATE_POST` or `FACEBOOK_CREATE_PHOTO_POST`
- Instagram: `INSTAGRAM_CREATE_MEDIA_CONTAINER` then
  `INSTAGRAM_POST_IG_USER_MEDIA_PUBLISH`
- Threads: `THREADS_CREATE_AND_SHARE_POST`

The scheduler uses the same Composio path. No provider token is written to the
snapshot; disconnecting revokes the Composio connected account.

## Endpoint

```http
POST /api/content/{id}/social-publish
Content-Type: application/json

{
  "platform": "facebook" | "instagram" | "threads" | "x" | "tiktok",
  "message": "Optional override; defaults to title + excerpt",
  "link": "https://example.com/post",
  "privacyLevel": "SELF_ONLY",
  "disableComment": true,
  "disableDuet": true,
  "disableStitch": true,
  "inbox": false
}
```

`platform` defaults to `facebook`. The link is sent as a separate Facebook
parameter, appended to the Instagram caption, and appended to the Threads text.

Success:

```json
{
  "platform": "instagram",
  "externalId": "1789...",
  "url": "https://www.instagram.com/p/.../",
  "publishedAt": "2026-12-04T12:34:56Z"
}
```

Common errors:

- `400` — missing connection/token, missing Instagram hero image, empty or
  oversized text, unsupported platform
- `403` — plan does not include social publishing
- `404` — content not in the active workspace

## Provider flow

- Facebook: `POST /{page-id}/feed` with `message`, optional `link`.
- Instagram: resolve `GET /{page-id}?fields=instagram_business_account{id,username}`,
  create `POST /{ig-id}/media` with `image_url` + `caption`, then
  `POST /{ig-id}/media_publish`.
- Threads: create `POST /{threads-user-id}/threads` (TEXT or IMAGE),
  wait for an IMAGE container to finish, then
  `POST /{threads-user-id}/threads_publish`.

## Safety

- Tokens are sent only in request forms/queries; they are never returned or
  logged, and provider error messages are redacted if they echo a token.
- The content status is not changed; this is a separate publish action.
- There is no automatic retry and no provider webhook yet. A failed request
  returns the safe error to the user.
