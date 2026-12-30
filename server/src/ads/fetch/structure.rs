//! One ad account's structure + last-30-days insights (5 read calls — the
//! Marketing API's development tier allows 60 points per ad account per
//! 300 s window, so reads stay batched per account).

use crate::ads::parse::{parse_ad, parse_adset, parse_campaign, parse_insight, str_of};
use crate::model::{Ad, AdAccount, AdCampaign, AdInsight, AdSet};
use crate::oauth::OauthSettings;

use super::super::graph::graph_get_paged;

const CAMPAIGN_FIELDS: &str = "id,name,objective,status,effective_status,buying_type,daily_budget,lifetime_budget,budget_remaining,bid_strategy,special_ad_categories,start_time,stop_time,created_time";
const ADSET_FIELDS: &str = "id,campaign_id,name,status,effective_status,daily_budget,lifetime_budget,optimization_goal,billing_event,bid_amount,start_time,end_time,promoted_object,targeting";
const AD_FIELDS: &str = "id,adset_id,name,status,effective_status,creative{id,name,title,body,image_url,thumbnail_url,object_story_id,effective_object_story_id}";
const INSIGHT_FIELDS: &str =
    "campaign_id,spend,impressions,reach,frequency,clicks,ctr,cpc,cpm,actions,purchase_roas";

use super::{KEEP_ADS, KEEP_ADSETS, KEEP_CAMPAIGNS, KEEP_INSIGHTS};

pub(super) async fn fetch_account_ads(
    oauth: &OauthSettings,
    token: &str,
    account: &AdAccount,
) -> Result<(Vec<AdCampaign>, Vec<AdSet>, Vec<Ad>, Vec<AdInsight>), String> {
    let base = oauth.graph_base.as_str();
    let act = &account.id;

    let campaigns = fetch_campaigns(oauth, token, base, act).await?;
    let adsets = fetch_adsets(oauth, token, base, act).await?;
    let ads = fetch_ads(oauth, token, base, act).await?;
    let insights = match fetch_insights(oauth, token, base, act, &campaigns).await {
        Ok(insights) => insights,
        Err(error) => {
            tracing::warn!(account = %act, %error, "ads insights fetch failed; keeping structure");
            Vec::new()
        }
    };

    Ok((campaigns, adsets, ads, insights))
}

async fn fetch_campaigns(
    oauth: &OauthSettings,
    token: &str,
    base: &str,
    act: &str,
) -> Result<Vec<AdCampaign>, String> {
    let items = graph_get_paged(
        base,
        oauth,
        &format!("/{act}/campaigns"),
        &[("fields", CAMPAIGN_FIELDS)],
        token,
        100,
        KEEP_CAMPAIGNS,
    )
    .await?;
    Ok(items
        .iter()
        .filter_map(|raw| parse_campaign(raw, act))
        .collect())
}

async fn fetch_adsets(
    oauth: &OauthSettings,
    token: &str,
    base: &str,
    act: &str,
) -> Result<Vec<AdSet>, String> {
    let items = graph_get_paged(
        base,
        oauth,
        &format!("/{act}/adsets"),
        &[("fields", ADSET_FIELDS)],
        token,
        200,
        KEEP_ADSETS,
    )
    .await?;
    Ok(items
        .iter()
        .filter_map(|raw| parse_adset(raw, str_of(raw, "campaign_id")))
        .collect())
}

async fn fetch_ads(
    oauth: &OauthSettings,
    token: &str,
    base: &str,
    act: &str,
) -> Result<Vec<Ad>, String> {
    let items = graph_get_paged(
        base,
        oauth,
        &format!("/{act}/ads"),
        &[("fields", AD_FIELDS)],
        token,
        200,
        KEEP_ADS,
    )
    .await?;
    Ok(items
        .iter()
        .filter_map(|raw| parse_ad(raw, str_of(raw, "adset_id")))
        .collect())
}

/// Insights are the one call that can legitimately fail on its own (no spend
/// yet, unsupported objective); the structure is kept in that case.
async fn fetch_insights(
    oauth: &OauthSettings,
    token: &str,
    base: &str,
    act: &str,
    campaigns: &[AdCampaign],
) -> Result<Vec<AdInsight>, String> {
    let objective_of = |campaign_id: &str| -> String {
        campaigns
            .iter()
            .find(|c| c.id == campaign_id)
            .map(|c| c.objective.clone())
            .unwrap_or_default()
    };
    let items = graph_get_paged(
        base,
        oauth,
        &format!("/{act}/insights"),
        &[
            ("level", "campaign"),
            ("date_preset", "last_30d"),
            ("fields", INSIGHT_FIELDS),
        ],
        token,
        200,
        KEEP_INSIGHTS,
    )
    .await
    .map_err(|error| {
        tracing::warn!(account = %act, %error, "ads insights fetch failed");
        error
    })?;
    Ok(items
        .iter()
        .map(|raw| parse_insight(raw, &objective_of(str_of(raw, "campaign_id"))))
        .collect())
}
