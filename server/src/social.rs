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

// ---- Composio-backed publishing ----

fn validate_facebook_message(message: &str) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("message is required".into());
    }
    if message.chars().count() > MAX_MESSAGE_CHARS {
        return Err(format!(
            "message is too long (max {MAX_MESSAGE_CHARS} characters)"
        ));
    }
    Ok(())
}

/// Publishes a Facebook Page post through Composio. Uses a photo post when a
/// public hero image is available, otherwise a text/link post.
pub async fn publish_facebook_composio(
    composio: &crate::composio::ComposioSettings,
    owner: &str,
    connected_account_id: &str,
    page_id: &str,
    message: &str,
    link: Option<&str>,
    image_url: Option<&str>,
) -> Result<SocialPublishResult, String> {
    let page_id = page_id.trim();
    let message = message.trim();
    if page_id.is_empty() {
        return Err("this Facebook connection has no Page id yet — press Sync or reconnect".into());
    }
    validate_facebook_message(message)?;

    let image_url = image_url.map(str::trim).filter(|url| !url.is_empty());
    let (tool, arguments) = match image_url {
        Some(url) if url.starts_with("https://") => (
            "FACEBOOK_CREATE_PHOTO_POST",
            serde_json::json!({
                "page_id": page_id,
                "url": url,
                "message": message,
                "published": true,
            }),
        ),
        _ => {
            let mut args = serde_json::json!({
                "page_id": page_id,
                "message": message,
                "published": true,
            });
            if let Some(link) = link.map(str::trim).filter(|value| !value.is_empty()) {
                args["link"] = serde_json::Value::String(link.to_string());
            }
            ("FACEBOOK_CREATE_POST", args)
        }
    };

    let data = composio
        .execute(tool, owner, connected_account_id, arguments)
        .await?;
    let external_id = crate::composio::string_at(&data, &["post_id", "id"])
        .ok_or_else(|| "facebook publish response did not include a post id".to_string())?
        .to_string();
    Ok(SocialPublishResult {
        platform: "facebook".into(),
        url: permalink_for(&external_id),
        external_id,
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

/// Publishes a single-image Instagram post through Composio.
pub async fn publish_instagram_composio(
    composio: &crate::composio::ComposioSettings,
    owner: &str,
    connected_account_id: &str,
    ig_user_id: &str,
    image_url: &str,
    caption: &str,
) -> Result<SocialPublishResult, String> {
    let image_url = image_url.trim();
    let caption = caption.trim();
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
    let ig_user_id = if ig_user_id.trim().is_empty() {
        "me"
    } else {
        ig_user_id.trim()
    };

    let container = composio
        .execute(
            "INSTAGRAM_CREATE_MEDIA_CONTAINER",
            owner,
            connected_account_id,
            serde_json::json!({
                "ig_user_id": ig_user_id,
                "image_url": image_url,
                "caption": caption,
            }),
        )
        .await?;
    let creation_id = crate::composio::string_at(&container, &["id", "creation_id"])
        .ok_or_else(|| "instagram media response did not include a creation id".to_string())?
        .to_string();

    let published = composio
        .execute(
            "INSTAGRAM_POST_IG_USER_MEDIA_PUBLISH",
            owner,
            connected_account_id,
            serde_json::json!({
                "ig_user_id": ig_user_id,
                "creation_id": creation_id,
                "max_wait_seconds": 120,
            }),
        )
        .await?;
    let media_id = crate::composio::string_at(&published, &["id", "media_id"])
        .ok_or_else(|| "instagram publish response did not include a media id".to_string())?
        .to_string();

    let permalink = match composio
        .execute(
            "INSTAGRAM_GET_IG_MEDIA",
            owner,
            connected_account_id,
            serde_json::json!({ "ig_media_id": media_id, "fields": "permalink" }),
        )
        .await
    {
        Ok(data) => crate::composio::find_string(&data, "permalink", 3)
            .map(str::to_string)
            .filter(|url| url.starts_with("https://")),
        Err(_) => None,
    };

    Ok(SocialPublishResult {
        platform: "instagram".into(),
        external_id: media_id,
        url: permalink.unwrap_or_else(|| "https://www.instagram.com/".into()),
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

/// X posts are capped at 280 characters (provider rule; URLs and Unicode may
/// count extra, so the adapter rejects over-long text instead of truncating).
pub const MAX_X_TEXT_CHARS: usize = 280;

/// Publishes a text post to X through Composio (`TWITTER_CREATION_OF_A_POST`).
/// Scope decision (#17): text (+ inline link) only. Media needs pre-uploaded
/// `media_media_ids` (a separate multi-step upload), so hero images are not
/// attached; that is a documented follow-up, not a silent failure.
pub async fn publish_x_composio(
    composio: &crate::composio::ComposioSettings,
    owner: &str,
    connected_account_id: &str,
    text: &str,
) -> Result<SocialPublishResult, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("text is required".into());
    }
    if text.chars().count() > MAX_X_TEXT_CHARS {
        return Err(format!(
            "x text is too long (max {MAX_X_TEXT_CHARS} characters)"
        ));
    }
    let data = composio
        .execute(
            "TWITTER_CREATION_OF_A_POST",
            owner,
            connected_account_id,
            serde_json::json!({ "text": text }),
        )
        .await?;
    let post_id = crate::composio::string_at(&data, &["id", "post_id", "tweet_id"])
        .ok_or_else(|| "x publish response did not include an id".to_string())?
        .to_string();
    Ok(SocialPublishResult {
        platform: "x".into(),
        // Username-free form; works without an extra lookup.
        url: format!("https://x.com/i/status/{post_id}"),
        external_id: post_id,
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

/// Publishes a Threads text or single-image post through Composio.
pub async fn publish_threads_composio(
    composio: &crate::composio::ComposioSettings,
    owner: &str,
    connected_account_id: &str,
    text: &str,
    image_url: Option<&str>,
) -> Result<SocialPublishResult, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("text is required".into());
    }
    if text.chars().count() > MAX_THREADS_TEXT_CHARS {
        return Err(format!(
            "threads text is too long (max {MAX_THREADS_TEXT_CHARS} characters)"
        ));
    }
    let image_url = image_url.map(str::trim).filter(|url| !url.is_empty());
    if let Some(image) = image_url {
        if !image.starts_with("https://") {
            return Err("threads image URL must be a public https URL".into());
        }
    }
    let mut args = serde_json::json!({
        "media_type": if image_url.is_some() { "IMAGE" } else { "TEXT" },
        "text": text,
        "user_id": "me",
    });
    if let Some(image) = image_url {
        args["image_url"] = serde_json::Value::String(image.to_string());
    }
    let data = composio
        .execute(
            "THREADS_CREATE_AND_SHARE_POST",
            owner,
            connected_account_id,
            args,
        )
        .await?;
    let thread_id = crate::composio::string_at(&data, &["id", "thread_id", "post_id"])
        .ok_or_else(|| "threads publish response did not include an id".to_string())?
        .to_string();
    Ok(SocialPublishResult {
        platform: "threads".into(),
        url: format!("https://www.threads.com/post/{thread_id}"),
        external_id: thread_id,
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

/// TikTok captions are capped at 2200 UTF-16 runes by the provider.
pub const MAX_TIKTOK_CAPTION_CHARS: usize = 2200;

/// PULL_FROM_URL only works for hosts verified in the TikTok Developer Portal
/// (`403 url_ownership_unverified` otherwise), so the video URL must be public
/// https. Chunked FILE_UPLOAD is a documented follow-up, not a silent fallback.
fn check_tiktok_video_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim().to_string();
    if trimmed.is_empty() {
        return Err("tiktok publishing needs a public video URL on this content".into());
    }
    if !trimmed.starts_with("https://") {
        return Err("tiktok video URL must be a public https URL".into());
    }
    // Same 2000-char cap as heroImageUrl: signed/R2 URLs are long, but a
    // longer value is a paste error, not a URL. No extension check — signed
    // URLs often carry no extension.
    if trimmed.len() > 2000 {
        return Err("tiktok video URL is too long (max 2000 characters)".into());
    }
    Ok(trimmed)
}

/// User choices required by TikTok's Content Sharing Guidelines. Privacy is
/// never defaulted to public: the caller must pick a value from
/// `privacy_level_options`. Interaction toggles stay off unless the user
/// turns them on.
#[derive(Debug, Clone, Default)]
pub struct TikTokPublishOpts {
    pub privacy_level: String,
    pub disable_comment: bool,
    pub disable_duet: bool,
    pub disable_stitch: bool,
    pub brand_content_toggle: bool,
    pub brand_organic_toggle: bool,
    /// When true, upload to the creator inbox (`TIKTOK_UPLOAD_VIDEO`) instead
    /// of Direct Post. Useful until the app audit clears.
    pub inbox: bool,
}

/// Reads creator nickname, avatar and allowed privacy levels. The publish UI
/// must call this before Direct Post.
pub async fn query_tiktok_creator_info(
    composio: &crate::composio::ComposioSettings,
    owner: &str,
    connected_account_id: &str,
) -> Result<Value, String> {
    composio
        .execute(
            "TIKTOK_QUERY_CREATOR_INFO",
            owner,
            connected_account_id,
            serde_json::json!({}),
        )
        .await
}

fn privacy_options(creator: &Value) -> Vec<String> {
    crate::composio::find_array(creator, "privacy_level_options", 3)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Accepts the caller's privacy choice only when TikTok listed it. An empty
/// choice is rejected so the UI cannot silently publish as public.
fn resolve_tiktok_privacy(requested: &str, options: &[String]) -> Result<String, String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(
            "choose a TikTok privacy level before publishing — it is never defaulted".into(),
        );
    }
    if options.is_empty() {
        if requested == "SELF_ONLY" {
            return Ok(requested.to_string());
        }
        return Err(
            "TikTok did not return privacy options — reconnect TikTok and try again".into(),
        );
    }
    if options.iter().any(|option| option == requested) {
        Ok(requested.to_string())
    } else {
        Err(format!(
            "privacy level {requested} is not allowed for this TikTok account"
        ))
    }
}

/// Publishes a video to TikTok through Composio (`TIKTOK_PUBLISH_VIDEO`,
/// PULL_FROM_URL) and polls `TIKTOK_FETCH_PUBLISH_STATUS` until the provider
/// finishes transcoding. Returns the share URL when TikTok reports one.
pub async fn publish_tiktok_composio(
    composio: &crate::composio::ComposioSettings,
    owner: &str,
    connected_account_id: &str,
    video_url: &str,
    caption: &str,
    opts: &TikTokPublishOpts,
) -> Result<SocialPublishResult, String> {
    let video_url = check_tiktok_video_url(video_url)?;
    let caption = caption.trim();
    if caption.chars().count() > MAX_TIKTOK_CAPTION_CHARS {
        return Err(format!(
            "tiktok caption is too long (max {MAX_TIKTOK_CAPTION_CHARS} characters)"
        ));
    }
    // Read-before-post: the valid privacy levels are only discoverable here.
    let creator = query_tiktok_creator_info(composio, owner, connected_account_id).await?;
    let options = privacy_options(&creator);
    let privacy_level = if opts.inbox {
        "SELF_ONLY".to_string()
    } else {
        resolve_tiktok_privacy(&opts.privacy_level, &options)?
    };
    let tool = if opts.inbox {
        "TIKTOK_UPLOAD_VIDEO"
    } else {
        "TIKTOK_PUBLISH_VIDEO"
    };
    let published = composio
        .execute(
            tool,
            owner,
            connected_account_id,
            serde_json::json!({
                "video_url": video_url,
                "caption": caption,
                "privacy_level": privacy_level,
                "disable_comment": opts.disable_comment,
                "disable_duet": opts.disable_duet,
                "disable_stitch": opts.disable_stitch,
                "brand_content_toggle": opts.brand_content_toggle,
                "brand_organic_toggle": opts.brand_organic_toggle,
            }),
        )
        .await?;
    let publish_id = crate::composio::string_at(&published, &["publish_id", "id"])
        .ok_or_else(|| "tiktok publish response did not include a publish id".to_string())?
        .to_string();
    // `video/init` returning 200 only queues transcoding; poll until TikTok
    // reports a terminal state instead of marking the post published early.
    let mut last_status = String::new();
    for attempt in 0..12 {
        let status = composio
            .execute(
                "TIKTOK_FETCH_PUBLISH_STATUS",
                owner,
                connected_account_id,
                serde_json::json!({ "publish_id": publish_id }),
            )
            .await?;
        last_status = crate::composio::string_at(&status, &["status", "publish_status"])
            .unwrap_or("")
            .to_string();
        match last_status.as_str() {
            "PUBLISH_COMPLETE" | "SEND_TO_USER_INBOX" => {
                let url = crate::composio::find_string(&status, "share_url", 3)
                    .filter(|url| url.starts_with("https://"))
                    .map(str::to_string)
                    .unwrap_or_else(|| "https://www.tiktok.com/".to_string());
                return Ok(SocialPublishResult {
                    platform: "tiktok".into(),
                    external_id: publish_id,
                    url,
                    published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                });
            }
            "FAILED" | "EXPIRED" | "REVOKED" => {
                let message = crate::composio::find_string(&status, "error", 3)
                    .or_else(|| crate::composio::find_string(&status, "message", 3))
                    .unwrap_or("TikTok could not publish the video");
                return Err(format!("tiktok publish failed: {message}"));
            }
            _ => {}
        }
        if attempt < 11 {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }
    Err(format!(
        "tiktok is still processing the video (publish {publish_id}, last status {last_status}) — check the TikTok app inbox"
    ))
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

    #[test]
    fn tiktok_privacy_is_never_defaulted_to_public() {
        let options = vec!["SELF_ONLY".into(), "PUBLIC_TO_EVERYONE".into()];
        assert!(resolve_tiktok_privacy("", &options).is_err());
        assert_eq!(
            resolve_tiktok_privacy("SELF_ONLY", &options).unwrap(),
            "SELF_ONLY"
        );
        assert!(resolve_tiktok_privacy("PUBLIC_TO_EVERYONE", &["SELF_ONLY".into()]).is_err());
    }

    #[test]
    fn tiktok_video_url_must_be_public_https() {
        assert!(check_tiktok_video_url("").is_err());
        assert!(check_tiktok_video_url("http://example.com/v.mp4").is_err());
        assert_eq!(
            check_tiktok_video_url("  https://example.com/v.mp4  ").unwrap(),
            "https://example.com/v.mp4"
        );
        assert!(
            check_tiktok_video_url(&format!("https://example.com/{}", "v".repeat(2000))).is_err()
        );
    }
}
