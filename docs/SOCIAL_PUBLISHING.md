# Social publishing (Facebook, Instagram, Threads)

The publish action posts the current content to a connected channel without
changing the CMS status. Facebook and Instagram use the workspace's Meta Page
connection; Threads uses its own OAuth connection.

| Destination | Credential / connection | Notes |
|---|---|---|
| Facebook Page | `meta` Page token | Text + optional link |
| Instagram | `meta` Page token + linked business account | Single-image post using the content hero image |
| Threads | `threads` user token | Text + optional link/image, 500-character limit |

## Requirements

- Account plan: `agency`, `business`, or `enterprise`
- Permission: `content.publish`
- Facebook/Instagram: a connected Meta Page; Instagram requires the Page's
  linked Instagram **business/creator** account and `instagram_content_publish`
  (App Review for non-testers; set `META_INSTAGRAM_PUBLISH=1` after approval so the
  Meta OAuth URL requests it)
- Threads: `THREADS_APP_ID` / `THREADS_APP_SECRET`, the Threads app's
  `threads_basic` + `threads_content_publish` permissions, and a connected
  Threads account
- Instagram: content must have a public HTTPS `heroImageUrl`
- Threads: text is limited to 500 characters; Instagram captions to 2,200

## Endpoint

```http
POST /api/content/{id}/social-publish
Content-Type: application/json

{
  "platform": "facebook" | "instagram" | "threads",
  "message": "Optional override; defaults to title + excerpt",
  "link": "https://example.com/post"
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
