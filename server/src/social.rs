//! Publishing to connected social accounts.
//!
//! Facebook Page posts, Instagram image posts, and Threads text/image posts.
//! Facebook and Instagram use a Page access token on the Graph API; Threads
//! uses its own user token on `graph.threads.com`. The caller supplies the
//! base URL so tests and staging can point at a fake provider, mirroring
//! `crate::oauth`.
//!
//! Security rules:
//! - Access tokens are only sent in request forms/queries — never logged,
//!   never echoed in an error, and redacted if the provider repeats them.
//! - Inputs are trimmed and validated before any network I/O.
use chrono::{SecondsFormat, Utc};
use serde_json::Value;

/// Graph's limit for a Page post message (characters, not bytes).
pub const MAX_MESSAGE_CHARS: usize = 60_000;
/// Instagram's caption limit (characters, not bytes).
pub const MAX_INSTAGRAM_CAPTION_CHARS: usize = 2_200;
/// Threads' text-post limit (characters, not bytes).
pub const MAX_THREADS_TEXT_CHARS: usize = 500;

/// A successful publish, shaped for the API response the app consumes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialPublishResult {
    pub platform: String,
    pub external_id: String,
    pub url: String,
    pub published_at: String,
}

/// Public permalink for a post on a Facebook Page.
pub fn facebook_post_url(page_id: &str, post_id: &str) -> String {
    format!("https://www.facebook.com/{page_id}/posts/{post_id}")
}

/// Graph returns `{page-id}_{post-id}` for Page feed posts, but plain ids are
/// possible too; only the two-part shape has a Page permalink.
fn permalink_for(graph_id: &str) -> String {
    match graph_id.split_once('_') {
        Some((id_page, id_post)) if !id_page.is_empty() && !id_post.is_empty() => {
            facebook_post_url(id_page, id_post)
        }
        _ => format!("https://www.facebook.com/{graph_id}"),
    }
}

/// Removes the Page token from any text that may reach a client.
fn redact(text: &str, page_token: &str) -> String {
    if page_token.is_empty() {
        return text.to_string();
    }
    text.replace(page_token, "[redacted]")
}

/// Publishes a text/link post to a Facebook Page and returns its permalink.
pub async fn publish_facebook_page(
    client: &reqwest::Client,
    graph_base: &str,
    page_id: &str,
    page_token: &str,
    message: &str,
    link: Option<&str>,
) -> Result<SocialPublishResult, String> {
    let page_id = page_id.trim();
    let page_token = page_token.trim();
    let message = message.trim();
    let link = link.map(str::trim).filter(|value| !value.is_empty());

    if page_id.is_empty() {
        return Err("page id is required".into());
    }
    if page_token.is_empty() {
        return Err("page token is required".into());
    }
    if message.is_empty() {
        return Err("message is required".into());
    }
    if message.chars().count() > MAX_MESSAGE_CHARS {
        return Err(format!(
            "message is too long (max {MAX_MESSAGE_CHARS} characters)"
        ));
    }

    let base = graph_base.trim().trim_end_matches('/');
    let mut form: Vec<(&str, &str)> = vec![("message", message), ("access_token", page_token)];
    if let Some(link) = link {
        form.push(("link", link));
    }

    let response = client
        .post(format!("{base}/{page_id}/feed"))
        .form(&form)
        .send()
        .await
        .map_err(|e| {
            format!(
                "facebook publish request failed: {}",
                redact(&e.to_string(), page_token)
            )
        })?;

    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("facebook publish response was not JSON (HTTP {status})"))?;

    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Meta error");
        return Err(format!(
            "facebook publish failed: {}",
            redact(message, page_token)
        ));
    }

    let external_id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "facebook publish response did not include a post id".to_string())?
        .to_string();

    Ok(SocialPublishResult {
        platform: "facebook".into(),
        url: permalink_for(&external_id),
        external_id,
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

// ---- Instagram (via the Page's linked business account) ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstagramAccount {
    pub id: String,
    pub username: String,
}

/// Resolves the Instagram business account linked to a Facebook Page.
pub async fn fetch_instagram_business_account(
    client: &reqwest::Client,
    graph_base: &str,
    page_id: &str,
    page_token: &str,
) -> Result<InstagramAccount, String> {
    let base = graph_base.trim().trim_end_matches('/');
    if page_id.trim().is_empty() {
        return Err("page id is required".into());
    }
    if page_token.trim().is_empty() {
        return Err("page token is required".into());
    }
    let response = client
        .get(format!("{base}/{page_id}"))
        .query(&[("fields", "instagram_business_account{id,username}")])
        .query(&[("access_token", page_token)])
        .send()
        .await
        .map_err(|e| {
            format!(
                "instagram account lookup failed: {}",
                redact(&e.to_string(), page_token)
            )
        })?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("instagram account lookup was not JSON (HTTP {status})"))?;
    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Meta error");
        return Err(format!(
            "instagram account lookup failed: {}",
            redact(message, page_token)
        ));
    }
    let account = body
        .get("instagram_business_account")
        .filter(|value| !value.is_null())
        .ok_or_else(|| "this Facebook Page has no linked Instagram business account".to_string())?;
    let id = account
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Instagram account response is missing its id".to_string())?
        .to_string();
    let username = account
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .trim_start_matches('@')
        .to_string();
    Ok(InstagramAccount { id, username })
}

/// Publishes a single-image Instagram post and returns its permalink.
pub async fn publish_instagram_image(
    client: &reqwest::Client,
    graph_base: &str,
    ig_user_id: &str,
    username: &str,
    page_token: &str,
    image_url: &str,
    caption: &str,
) -> Result<SocialPublishResult, String> {
    let ig_user_id = ig_user_id.trim();
    let page_token = page_token.trim();
    let image_url = image_url.trim();
    let caption = caption.trim();

    if ig_user_id.is_empty() {
        return Err("instagram user id is required".into());
    }
    if page_token.is_empty() {
        return Err("page token is required".into());
    }
    if image_url.is_empty() {
        return Err("instagram publishing needs a public image URL".into());
    }
    if !image_url.starts_with("https://") {
        return Err("instagram image URL must be a public https URL".into());
    }
    if caption.chars().count() > MAX_INSTAGRAM_CAPTION_CHARS {
        return Err(format!(
            "caption is too long (max {MAX_INSTAGRAM_CAPTION_CHARS} characters)"
        ));
    }

    let base = graph_base.trim().trim_end_matches('/');
    let mut container_form: Vec<(&str, &str)> =
        vec![("image_url", image_url), ("access_token", page_token)];
    if !caption.is_empty() {
        container_form.push(("caption", caption));
    }
    let response = client
        .post(format!("{base}/{ig_user_id}/media"))
        .form(&container_form)
        .send()
        .await
        .map_err(|e| {
            format!(
                "instagram publish request failed: {}",
                redact(&e.to_string(), page_token)
            )
        })?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("instagram media response was not JSON (HTTP {status})"))?;
    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Meta error");
        return Err(format!(
            "instagram publish failed: {}",
            redact(message, page_token)
        ));
    }
    let creation_id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "instagram media response did not include a creation id".to_string())?
        .to_string();

    let response = client
        .post(format!("{base}/{ig_user_id}/media_publish"))
        .form(&[
            ("creation_id", creation_id.as_str()),
            ("access_token", page_token),
        ])
        .send()
        .await
        .map_err(|e| {
            format!(
                "instagram publish request failed: {}",
                redact(&e.to_string(), page_token)
            )
        })?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("instagram publish response was not JSON (HTTP {status})"))?;
    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Meta error");
        return Err(format!(
            "instagram publish failed: {}",
            redact(message, page_token)
        ));
    }
    let media_id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "instagram publish response did not include a media id".to_string())?
        .to_string();

    let fallback = if username.trim().is_empty() {
        "https://www.instagram.com/".to_string()
    } else {
        format!(
            "https://www.instagram.com/{}/",
            username.trim().trim_start_matches('@')
        )
    };
    let url = instagram_permalink(client, base, &media_id, page_token)
        .await
        .unwrap_or(fallback);

    Ok(SocialPublishResult {
        platform: "instagram".into(),
        external_id: media_id,
        url,
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

async fn instagram_permalink(
    client: &reqwest::Client,
    graph_base: &str,
    media_id: &str,
    page_token: &str,
) -> Option<String> {
    let response = client
        .get(format!("{graph_base}/{media_id}"))
        .query(&[("fields", "permalink")])
        .query(&[("access_token", page_token)])
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    body.get("permalink")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| value.starts_with("https://"))
        .map(str::to_string)
}

// ---- Threads ----

/// Publishes a text or single-image Threads post and returns its permalink.
pub async fn publish_threads(
    client: &reqwest::Client,
    graph_base: &str,
    user_id: &str,
    username: &str,
    access_token: &str,
    text: &str,
    image_url: Option<&str>,
) -> Result<SocialPublishResult, String> {
    let user_id = user_id.trim();
    let access_token = access_token.trim();
    let text = text.trim();
    let image_url = image_url.map(str::trim).filter(|value| !value.is_empty());

    if user_id.is_empty() {
        return Err("threads user id is required".into());
    }
    if access_token.is_empty() {
        return Err("threads token is required".into());
    }
    if text.is_empty() {
        return Err("text is required".into());
    }
    if text.chars().count() > MAX_THREADS_TEXT_CHARS {
        return Err(format!(
            "threads text is too long (max {MAX_THREADS_TEXT_CHARS} characters)"
        ));
    }
    if let Some(image) = image_url {
        if !image.starts_with("https://") {
            return Err("threads image URL must be a public https URL".into());
        }
    }

    let base = graph_base.trim().trim_end_matches('/');
    let mut form: Vec<(&str, &str)> = vec![
        (
            "media_type",
            if image_url.is_some() { "IMAGE" } else { "TEXT" },
        ),
        ("text", text),
        ("access_token", access_token),
    ];
    if let Some(image) = image_url {
        form.push(("image_url", image));
    }
    let response = client
        .post(format!("{base}/{user_id}/threads"))
        .form(&form)
        .send()
        .await
        .map_err(|e| {
            format!(
                "threads publish request failed: {}",
                redact(&e.to_string(), access_token)
            )
        })?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("threads container response was not JSON (HTTP {status})"))?;
    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Threads error");
        return Err(format!(
            "threads publish failed: {}",
            redact(message, access_token)
        ));
    }
    let creation_id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "threads container response did not include an id".to_string())?
        .to_string();

    if image_url.is_some() {
        wait_for_threads_container(client, base, &creation_id, access_token).await?;
    }

    let response = client
        .post(format!("{base}/{user_id}/threads_publish"))
        .form(&[
            ("creation_id", creation_id.as_str()),
            ("access_token", access_token),
        ])
        .send()
        .await
        .map_err(|e| {
            format!(
                "threads publish request failed: {}",
                redact(&e.to_string(), access_token)
            )
        })?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("threads publish response was not JSON (HTTP {status})"))?;
    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Threads error");
        return Err(format!(
            "threads publish failed: {}",
            redact(message, access_token)
        ));
    }
    let thread_id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "threads publish response did not include an id".to_string())?
        .to_string();

    let fallback = if username.trim().is_empty() {
        "https://www.threads.com/".to_string()
    } else {
        format!(
            "https://www.threads.com/@{}/post/{thread_id}",
            username.trim().trim_start_matches('@')
        )
    };
    let url = threads_permalink(client, base, &thread_id, access_token)
        .await
        .unwrap_or(fallback);

    Ok(SocialPublishResult {
        platform: "threads".into(),
        external_id: thread_id,
        url,
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

async fn wait_for_threads_container(
    client: &reqwest::Client,
    graph_base: &str,
    creation_id: &str,
    access_token: &str,
) -> Result<(), String> {
    for attempt in 0..10 {
        let response = client
            .get(format!("{graph_base}/{creation_id}"))
            .query(&[("fields", "status,error_message")])
            .query(&[("access_token", access_token)])
            .send()
            .await
            .map_err(|e| {
                format!(
                    "threads status request failed: {}",
                    redact(&e.to_string(), access_token)
                )
            })?;
        if !response.status().is_success() {
            return Ok(());
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "threads status response was not JSON".to_string())?;
        let status = body
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match status {
            "FINISHED" | "" => return Ok(()),
            "ERROR" | "EXPIRED" => {
                let message = body
                    .get("error_message")
                    .and_then(Value::as_str)
                    .unwrap_or("Threads could not process the image");
                return Err(format!(
                    "threads publish failed: {}",
                    redact(message, access_token)
                ));
            }
            _ => {}
        }
        if attempt < 9 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }
    Err("threads image processing timed out".into())
}

async fn threads_permalink(
    client: &reqwest::Client,
    graph_base: &str,
    thread_id: &str,
    access_token: &str,
) -> Option<String> {
    let response = client
        .get(format!("{graph_base}/{thread_id}"))
        .query(&[("fields", "permalink")])
        .query(&[("access_token", access_token)])
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    body.get("permalink")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| value.starts_with("https://"))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_post_url_uses_the_page_and_post_ids() {
        assert_eq!(
            facebook_post_url("123", "456"),
            "https://www.facebook.com/123/posts/456"
        );
    }

    #[test]
    fn graph_page_post_id_splits_into_a_permalink() {
        assert_eq!(
            permalink_for("123_456"),
            "https://www.facebook.com/123/posts/456"
        );
    }

    #[test]
    fn plain_graph_id_falls_back_to_the_direct_url() {
        assert_eq!(permalink_for("456"), "https://www.facebook.com/456");
    }
}
