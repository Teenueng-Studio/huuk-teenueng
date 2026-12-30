# E2E verify: connect, sync, publish (#24)

This runbook covers the launch matrix without requiring a production deploy
from this workspace. Local steps use mocks. Production steps that need real
accounts are listed separately and must be run by the owner.

Do **not** publish real posts or ads, connect real social accounts, or change
production secrets from an agent workspace.

## Local (mocks)

```fish
# Postgres
sudo service postgresql start

# Mock Pugu
bun ops/scripts/mock-pugu.mjs &

# API + app (from repo root)
set -x DATABASE_URL postgres://huuk:huuk_dev_password@localhost:5432/huuk
set -x PUGU_API_URL http://127.0.0.1:8790
set -x PUGU_SERVICE_TOKEN mock-pugu-service
set -x PUBLIC_URL http://127.0.0.1:8787
set -x FRONTEND_URL http://127.0.0.1:5173
set -x AUTH_REQUIRED 1
set -x DEMO_MODE 1
bash ops/scripts/dev.sh --db
```

Then run the scripted checks:

```fish
bash ops/scripts/e2e-connect-sync-publish.sh
```

The script asserts:

1. `/api/health` is 200.
2. Login works for the seeded owner.
3. Planner/content APIs are workspace-scoped.
4. Connector catalog returns managed vs needs-Auth-Config state.
5. A second workspace cannot read the first workspace's Pugu link.
6. Brand Brain refresh against the mock returns the four sections.
7. A content row upserts to the mock calendar and a retry does not duplicate.
8. Social publish without a connection returns an actionable error.

Browser walkthrough (manual or Playwright):

1. Log in.
2. Plan a post on `/#/plan`.
3. Build and submit content on `/#/studio`.
4. Open Settings → Integrations and confirm the Pugu card.
5. Open Connections and confirm TikTok/Threads/X show Auth Config guidance
   when Composio has no config.

## Production checklist (owner, real accounts)

Run only after Auth Configs exist. Use a dedicated test workspace, never the
owner's personal social accounts.

For each of Facebook, Instagram, YouTube, LinkedIn, Pinterest, Google Business,
Threads, X, TikTok:

1. Connect from workspace A. Confirm Huuk stored only the Composio account
   reference.
2. Sync and inspect the live mirror.
3. Publish a test post where the platform supports it. TikTok Direct Post
   requires an explicit privacy choice; until the app audit clears, use inbox
   upload or `SELF_ONLY`.
4. Switch to workspace B. Confirm B cannot see A's connection, posts, or Pugu
   link.
5. Disconnect from A and confirm the Composio account is revoked.

Record the result next to #24. Failures must return an actionable error, not a
raw provider payload.

## Ads (#34 / #37)

Local: boost and campaign forms create **paused** objects only after the
workspace opt-in. Insights refresh is the background loop in
`ads/fetch/refresh.rs`; Ads shows `fetchedAt`.

Production: create one paused boost and one paused campaign in a Meta **test**
ad account, then compare spend/ROAS with Ads Manager. Do not resume spend from
this checklist.
