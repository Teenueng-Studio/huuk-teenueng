# Meta Ads: direct Graph, not Composio (#27)

Decision: Huuk keeps the direct Meta Graph path for ads. Social publishing
moved to Composio; ads stay direct.

## Why direct

- Customer ad spend touches customer-owned ad accounts, Pages and pixels.
  Those calls need `ads_read` / `ads_management` on the customer's own Meta
  app grant — the same user token the workspace already connected. Routing
  them through a third-party toolkit adds a credential hop with no benefit,
  and Composio's managed Facebook app coverage for ad scopes is unverified.
- The direct path is implemented and tested: mirror sync
  (`server/src/ads/fetch/`), pause/resume/budget/duplicate
  (`server/src/ads/manage/campaign.rs`), boost + full campaign creation
  (`boost.rs`, `manage/campaign.rs::create_campaign`), actionable permission
  errors (`server/src/ads/parse/permission.rs` → "reconnect Meta to grant
  ads access").

## No mixed model

There is exactly one credential model for ads: the workspace Meta user token.
Composio connected accounts are never used for ads calls.

Disconnecting Meta (or the account expiring) can never silently break or
silently keep ads: both disconnect paths clear the management opt-in
(`workspace.ads_manage = false` in `handlers::disconnect_platform` and the
OAuth callback), so the next write fails closed with "turn on campaign
management for this workspace first" until the workspace reconnects and
re-opts in. Covered by `disconnecting_meta_revokes_ads_management_opt_in`.

## Revisit if

- Composio documents ad-scope coverage on its managed Facebook app, or
- Huuk needs an ads action the Graph path does not implement.

Then map sync/manage to Composio tools per toolkit and re-run the same
disconnect/reconnect test matrix.
