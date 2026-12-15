//! Single-campaign writes: pause/resume/archive, budget edits, and the paused
//! deep-copy duplicate. Each call validates against the workspace mirror,
//! hits Graph once, then patches the mirror + audit trail.

use serde_json::{json, Value};

use crate::AppState;

use super::super::graph::graph_post;
use super::boost::{adset_goal, rollback_campaign};
use super::context::{begin_write, manage_context, push_audit};

/// New-campaign input, validated before any store lock or Graph call.
pub struct NewCampaign {
    pub name: String,
    pub objective: String,
    pub daily_budget: Option<u64>,
    pub lifetime_budget: Option<u64>,
    pub countries: Vec<String>,
    pub page_id: String,
    pub link: String,
    pub message: String,
    pub image_url: Option<String>,
}

/// Pure request validation shared by the handler and the tests.
pub fn validate_campaign_input(input: &NewCampaign) -> Result<String, String> {
    if input.name.trim().is_empty() {
        return Err("name is required".into());
    }
    match (input.daily_budget, input.lifetime_budget) {
        (Some(d), None) if d > 0 => {}
        (None, Some(l)) if l > 0 => {}
        _ => {
            return Err(
                "provide exactly one positive budget (dailyBudget or lifetimeBudget)".into(),
            );
        }
    }
    if input.countries.is_empty() {
        return Err("pick at least one country to target".into());
    }
    if input.page_id.trim().is_empty() {
        return Err("reconnect Meta and pick a Page".into());
    }
    if input.message.trim().is_empty() {
        return Err("message is required".into());
    }
    if !(input.link.starts_with("https://") || input.link.starts_with("http://")) {
        return Err("link must be an http(s) URL".into());
    }
    let objective = input.objective.to_uppercase();
    // Same constraint as boost: LEADS/SALES need pixel/lead-form config that
    // the link_data creative does not carry yet.
    if !["OUTCOME_AWARENESS", "OUTCOME_TRAFFIC", "OUTCOME_ENGAGEMENT"].contains(&objective.as_str())
    {
        return Err(format!(
            "objective {objective} is not supported yet — use an awareness, traffic or engagement campaign"
        ));
    }
    Ok(objective)
}

/// Creates a paused campaign + ad set + link_data ad from Huuk content fields.
/// Nothing spends until the user resumes it. A halfway failure rolls the
/// campaign back (deleting it cascades to the ad set and ad on Meta's side),
/// and the workspace mirror is refreshed so the new objects show up.
#[allow(clippy::too_many_arguments)]
pub async fn create_campaign(
    state: &AppState,
    workspace_id: &str,
    input: NewCampaign,
    account_id: Option<&str>,
    actor: &str,
) -> Result<String, String> {
    let objective = validate_campaign_input(&input)?;
    let ctx = {
        let mut store = state.write().await;
        manage_context(&mut store, workspace_id, account_id)?
    };
    let base = ctx.oauth.graph_base.clone();
    let act = &ctx.account_id;

    // 1) Campaign (paused, budget at campaign level).
    let mut campaign_fields = vec![
        ("name", input.name.clone()),
        ("objective", objective.clone()),
        ("status", "PAUSED".into()),
        ("special_ad_categories", "[]".into()),
    ];
    match (input.daily_budget, input.lifetime_budget) {
        (Some(daily), None) => campaign_fields.push(("daily_budget", daily.to_string())),
        (None, Some(lifetime)) => {
            campaign_fields.push(("lifetime_budget", lifetime.to_string()));
        }
        _ => unreachable!("validated above"),
    }
    let campaign = graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/campaigns"),
        &campaign_fields
            .iter()
            .map(|(key, value)| (*key, value.clone()))
            .collect::<Vec<_>>(),
        &ctx.token,
    )
    .await
    .map_err(|e| format!("campaign: {e}"))?;
    let campaign_id = campaign
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if campaign_id.is_empty() {
        return Err("campaign: Meta did not return an id".into());
    }

    // 2) Ad set (paused, impressions billing).
    let (goal, billing) = adset_goal(objective.as_str());
    let targeting = json!({
        "geo_locations": { "countries": input.countries },
        "age_min": 18,
        "age_max": 65,
    });
    let adset = match graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/adsets"),
        &[
            ("name", format!("{} — audience", input.name)),
            ("campaign_id", campaign_id.clone()),
            ("status", "PAUSED".into()),
            ("optimization_goal", goal.into()),
            ("billing_event", billing.into()),
            ("targeting", targeting.to_string()),
            (
                "promoted_object",
                json!({ "page_id": input.page_id }).to_string(),
            ),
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
    let adset_id = adset
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if adset_id.is_empty() {
        rollback_campaign(&ctx, &base, &campaign_id).await;
        return Err("ad set: Meta did not return an id".into());
    }

    // 3) Link-data creative under the Page, then the paused ad.
    let mut link_data = json!({
        "link": input.link,
        "message": input.message,
    });
    if let Some(image) = input.image_url.filter(|url| url.starts_with("https://")) {
        link_data["image_url"] = json!(image);
    }
    let creative = match graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/adcreatives"),
        &[
            ("name", format!("{} — creative", input.name)),
            (
                "object_story_spec",
                json!({
                    "page_id": input.page_id,
                    "link_data": link_data,
                })
                .to_string(),
            ),
        ],
        &ctx.token,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            rollback_campaign(&ctx, &base, &campaign_id).await;
            return Err(format!("creative: {error}"));
        }
    };
    let creative_id = creative
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if creative_id.is_empty() {
        rollback_campaign(&ctx, &base, &campaign_id).await;
        return Err("creative: Meta did not return an id".into());
    }
    match graph_post(
        &base,
        &ctx.oauth,
        &format!("/{act}/ads"),
        &[
            ("name", format!("{} — ad", input.name)),
            ("adset_id", adset_id.clone()),
            ("status", "PAUSED".into()),
            (
                "creative",
                json!({ "creative_id": creative_id }).to_string(),
            ),
        ],
        &ctx.token,
    )
    .await
    {
        Ok(_) => {}
        Err(error) => {
            rollback_campaign(&ctx, &base, &campaign_id).await;
            return Err(format!("ad: {error}"));
        }
    }

    {
        let mut store = state.write().await;
        if let Some(workspace) = store.workspace_mut(workspace_id) {
            push_audit(
                workspace,
                "campaign created",
                &campaign_id,
                &format!("ad set {adset_id} (paused)"),
                actor,
            );
        }
    }
    // Best effort: surface the new objects in the mirror right away instead
    // of waiting for the next sync. A refresh failure never fails the create.
    if let Err(error) = crate::ads::refresh_workspace_ads(state, workspace_id).await {
        tracing::warn!(%error, "post-create mirror refresh failed");
    }
    Ok(campaign_id)
}

/// Sets a campaign's status (ACTIVE | PAUSED | ARCHIVED).
pub async fn set_campaign_status(
    state: &AppState,
    workspace_id: &str,
    campaign_id: &str,
    status: &str,
    actor: &str,
) -> Result<(), String> {
    let status = status.to_uppercase();
    if !["ACTIVE", "PAUSED", "ARCHIVED"].contains(&status.as_str()) {
        return Err("status must be ACTIVE, PAUSED or ARCHIVED".into());
    }
    let ctx = begin_write(state, workspace_id, campaign_id).await?;
    let base = ctx.oauth.graph_base.clone();
    graph_post(
        &base,
        &ctx.oauth,
        &format!("/{campaign_id}"),
        &[("status", status.clone())],
        &ctx.token,
    )
    .await?;
    let mut store = state.write().await;
    if let Some(workspace) = store.workspace_mut(workspace_id) {
        if let Some(campaign) = workspace
            .ads
            .campaigns
            .iter_mut()
            .find(|c| c.id == campaign_id)
        {
            campaign.status = status.clone();
            campaign.effective_status = status.clone();
        }
        push_audit(
            workspace,
            &format!("campaign {}", status.to_lowercase()),
            campaign_id,
            "",
            actor,
        );
    }
    Ok(())
}

/// Updates a campaign budget (minor currency units).
pub async fn set_campaign_budget(
    state: &AppState,
    workspace_id: &str,
    campaign_id: &str,
    daily: Option<u64>,
    lifetime: Option<u64>,
    actor: &str,
) -> Result<(), String> {
    if daily.is_none() && lifetime.is_none() {
        return Err("provide dailyBudget or lifetimeBudget".into());
    }
    if daily.is_some() && lifetime.is_some() {
        // Meta rejects a campaign PATCH that sends both budget types.
        return Err("provide only one of dailyBudget or lifetimeBudget".into());
    }
    if daily == Some(0) || lifetime == Some(0) {
        return Err("budgets must be greater than zero".into());
    }
    let ctx = begin_write(state, workspace_id, campaign_id).await?;
    let mut fields: Vec<(&str, String)> = Vec::new();
    if let Some(v) = daily {
        fields.push(("daily_budget", v.to_string()));
    }
    if let Some(v) = lifetime {
        fields.push(("lifetime_budget", v.to_string()));
    }
    let base = ctx.oauth.graph_base.clone();
    graph_post(
        &base,
        &ctx.oauth,
        &format!("/{campaign_id}"),
        &fields,
        &ctx.token,
    )
    .await?;
    let mut store = state.write().await;
    if let Some(workspace) = store.workspace_mut(workspace_id) {
        if let Some(campaign) = workspace
            .ads
            .campaigns
            .iter_mut()
            .find(|c| c.id == campaign_id)
        {
            if let Some(v) = daily {
                campaign.daily_budget = v;
            }
            if let Some(v) = lifetime {
                campaign.lifetime_budget = v;
            }
        }
        let detail = match (daily, lifetime) {
            (Some(d), Some(l)) => format!("daily {d}, lifetime {l}"),
            (Some(d), None) => format!("daily {d}"),
            (None, Some(l)) => format!("lifetime {l}"),
            (None, None) => String::new(),
        };
        push_audit(workspace, "budget updated", campaign_id, &detail, actor);
    }
    Ok(())
}

/// Duplicates a campaign (deep copy: campaign + ad sets + ads), paused.
pub async fn duplicate_campaign(
    state: &AppState,
    workspace_id: &str,
    campaign_id: &str,
    actor: &str,
) -> Result<String, String> {
    let ctx = begin_write(state, workspace_id, campaign_id).await?;
    let base = ctx.oauth.graph_base.clone();
    let body = graph_post(
        &base,
        &ctx.oauth,
        &format!("/{campaign_id}/copies"),
        &[
            ("deep_copy", "true".into()),
            ("status_option", "PAUSED".into()),
        ],
        &ctx.token,
    )
    .await?;
    let new_id = body
        .get("copied_campaign_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if new_id.is_empty() {
        return Err("Meta did not return the copied campaign id".into());
    }
    let mut store = state.write().await;
    if let Some(workspace) = store.workspace_mut(workspace_id) {
        push_audit(
            workspace,
            "campaign duplicated",
            campaign_id,
            &format!("copy {new_id} (paused)"),
            actor,
        );
    }
    Ok(new_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> NewCampaign {
        NewCampaign {
            name: "Launch".into(),
            objective: "OUTCOME_TRAFFIC".into(),
            daily_budget: Some(500),
            lifetime_budget: None,
            countries: vec!["TH".into()],
            page_id: "page-1".into(),
            link: "https://example.com/launch".into(),
            message: "Launch day".into(),
            image_url: Some("https://example.com/hero.jpg".into()),
        }
    }

    #[test]
    fn campaign_rejects_each_bad_field_before_any_io() {
        assert_eq!(
            validate_campaign_input(&input()).unwrap(),
            "OUTCOME_TRAFFIC"
        );
        let mut bad = input();
        bad.name = "  ".into();
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.daily_budget = None;
        bad.lifetime_budget = None;
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.lifetime_budget = Some(1000);
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.daily_budget = Some(0);
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.countries.clear();
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.link = "not-a-url".into();
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.message = "  ".into();
        assert!(validate_campaign_input(&bad).is_err());
        let mut bad = input();
        bad.objective = "OUTCOME_SALES".into();
        assert!(validate_campaign_input(&bad).is_err());
    }
}
