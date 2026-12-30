//! The "boost a planned post" flow: create a paused campaign + ad set + ad
//! that promotes `story_id` (a Page post id from the live mirror). Nothing
//! starts spending until the user resumes it in Ads Manager or Huuk.

use serde_json::json;

use crate::AppState;

use super::super::graph::graph_post;
use super::super::parse::str_of;
use super::context::{manage_context, push_audit, ManageContext};

/// Best-effort rollback for a boost that failed halfway through: deleting the
/// campaign cascades to its ad set and ad on Meta's side.
pub(crate) async fn rollback_campaign(ctx: &ManageContext, base: &str, campaign_id: &str) {
    if campaign_id.is_empty() {
        return;
    }
    if let Err(error) = graph_post(
        base,
        &ctx.oauth,
        &format!("/{campaign_id}"),
        &[("status", "DELETED".to_string())],
        &ctx.token,
    )
    .await
    {
        tracing::warn!(%campaign_id, %error, "boost rollback could not delete the campaign");
    }
}

/// Pure request validation shared by the handler and the tests: every
/// rejection below fires before any store lock or Graph call.
pub fn validate_boost_input(
    name: &str,
    objective: &str,
    daily_budget: u64,
    days: u64,
    countries: &[String],
    story_id: &str,
) -> Result<String, String> {
    if name.trim().is_empty() {
        return Err("name is required".into());
    }
    if daily_budget == 0 {
        return Err("dailyBudget must be greater than zero".into());
    }
    if days == 0 {
        return Err("days must be greater than zero".into());
    }
    if countries.is_empty() {
        return Err("pick at least one country to target".into());
    }
    if story_id.trim().is_empty() {
        return Err("storyId is required (pick a Page post from the live mirror)".into());
    }
    let objective = objective.to_uppercase();
    // LEADS/SALES need a pixel/lead form in `promoted_object`; creating only a
    // campaign+ad set then failing the ad leaves orphaned objects behind. They
    // are rejected until that configuration exists in the request contract.
    if !["OUTCOME_AWARENESS", "OUTCOME_TRAFFIC", "OUTCOME_ENGAGEMENT"].contains(&objective.as_str())
    {
        return Err(format!(
            "objective {objective} is not supported by the boost flow yet — use an awareness, traffic or engagement campaign"
        ));
    }
    Ok(objective)
}

/// The "boost a planned post" flow: create a paused campaign + ad set + ad
/// that promotes `story_id` (a Page post id from the live mirror). Nothing
/// starts spending until the user resumes it in Ads Manager or Huuk.
#[allow(clippy::too_many_arguments)]
pub async fn create_boost(
    state: &AppState,
    workspace_id: &str,
    name: &str,
    objective: &str,
    daily_budget: u64,
    days: u64,
    countries: &[String],
    page_id: &str,
    story_id: &str,
    account_id: Option<&str>,
    actor: &str,
) -> Result<String, String> {
    let objective = validate_boost_input(name, objective, daily_budget, days, countries, story_id)?;
    let ctx = {
        let mut store = state.write().await;
        manage_context(&mut store, workspace_id, account_id)?
    };
    let base = ctx.oauth.graph_base.clone();
    let act = &ctx.account_id;

    // 1) Campaign (paused, budget at campaign level).
    let campaign = graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/campaigns"),
        &[
            ("name", name.to_string()),
            ("objective", objective.clone()),
            ("status", "PAUSED".into()),
            ("daily_budget", daily_budget.to_string()),
            ("special_ad_categories", "[]".into()),
        ],
        &ctx.token,
    )
    .await
    .map_err(|e| format!("campaign: {e}"))?;
    let campaign_id = str_of(&campaign, "id").to_string();
    if campaign_id.is_empty() {
        return Err("campaign: Meta did not return an id".into());
    }

    // 2) Ad set (page promotion, impressions billing).
    let (goal, billing) = adset_goal(objective.as_str());
    let targeting = json!({
        "geo_locations": { "countries": countries },
        "age_min": 18,
        "age_max": 65,
    });
    let adset = match graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/adsets"),
        &[
            ("name", format!("{name} — audience")),
            ("campaign_id", campaign_id.clone()),
            ("status", "PAUSED".into()),
            ("optimization_goal", goal.into()),
            ("billing_event", billing.into()),
            ("targeting", targeting.to_string()),
            ("promoted_object", json!({ "page_id": page_id }).to_string()),
            ("end_time", boost_end(days)),
        ],
        &ctx.token,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            rollback_campaign(&ctx, &base, &campaign_id).await;
            return Err(format!("ad set: {error}"));
        }
    };
    let adset_id = str_of(&adset, "id").to_string();
    if adset_id.is_empty() {
        rollback_campaign(&ctx, &base, &campaign_id).await;
        return Err("ad set: Meta did not return an id".into());
    }

    // 3) Ad referencing the existing Page post (no new creative uploaded).
    let ad = match graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/ads"),
        &[
            ("name", format!("{name} — ad")),
            ("adset_id", adset_id.clone()),
            ("status", "PAUSED".into()),
            (
                "creative",
                json!({ "object_story_id": story_id }).to_string(),
            ),
        ],
        &ctx.token,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            rollback_campaign(&ctx, &base, &campaign_id).await;
            return Err(format!("ad: {error}"));
        }
    };
    let ad_id = str_of(&ad, "id").to_string();
    if ad_id.is_empty() {
        rollback_campaign(&ctx, &base, &campaign_id).await;
        return Err("ad: Meta did not return an id".into());
    }

    if let Err(error) = crate::ads::refresh_workspace_ads(state, workspace_id).await {
        tracing::warn!(%error, "boost created but ads mirror refresh failed");
    }

    let mut store = state.write().await;
    if let Some(workspace) = store.workspace_mut(workspace_id) {
        push_audit(
            workspace,
            "boost created",
            &campaign_id,
            &format!("ad set {adset_id}, ad {ad_id}, paused"),
            actor,
        );
    }
    Ok(campaign_id)
}

/// Optimization goal + billing event for a paused awareness/traffic/
/// engagement campaign. Shared by boost and full campaign creation so both
/// flows buy the same way.
pub(crate) fn adset_goal(objective: &str) -> (&'static str, &'static str) {
    match objective {
        "OUTCOME_AWARENESS" => ("REACH", "IMPRESSIONS"),
        "OUTCOME_ENGAGEMENT" => ("POST_ENGAGEMENT", "IMPRESSIONS"),
        "OUTCOME_LEADS" => ("LEAD_GENERATION", "IMPRESSIONS"),
        "OUTCOME_SALES" => ("OFFSITE_CONVERSIONS", "IMPRESSIONS"),
        _ => ("LINK_CLICKS", "IMPRESSIONS"),
    }
}

/// ISO-8601 end time `days` from now (Graph accepts ISO 8601).
fn boost_end(days: u64) -> String {
    let days = days.clamp(1, 90);
    let end = chrono::Utc::now() + chrono::Duration::days(days as i64);
    end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_end_clamps_to_a_sane_window() {
        let end = boost_end(7);
        assert!(end.ends_with('Z'), "ISO-8601 UTC: {end}");
        // Clamping is visible in the date being in the future, not "now".
        assert!(end > chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    }

    fn countries() -> Vec<String> {
        vec!["TH".to_string()]
    }

    #[test]
    fn boost_rejects_each_bad_field_before_any_io() {
        let ok = |name: &str,
                  objective: &str,
                  budget: u64,
                  days: u64,
                  countries: &[String],
                  story: &str| {
            validate_boost_input(name, objective, budget, days, countries, story)
        };
        assert!(ok("", "OUTCOME_TRAFFIC", 500, 7, &countries(), "p1_2").is_err());
        assert!(ok("n", "OUTCOME_TRAFFIC", 0, 7, &countries(), "p1_2").is_err());
        assert!(ok("n", "OUTCOME_TRAFFIC", 500, 0, &countries(), "p1_2").is_err());
        assert!(ok("n", "OUTCOME_TRAFFIC", 500, 7, &[], "p1_2").is_err());
        assert!(ok("n", "OUTCOME_TRAFFIC", 500, 7, &countries(), "").is_err());
        assert!(ok("n", "OUTCOME_LEADS", 500, 7, &countries(), "p1_2").is_err());
        assert_eq!(
            ok("n", "outcome_traffic", 500, 7, &countries(), "p1_2").unwrap(),
            "OUTCOME_TRAFFIC"
        );
    }
}
