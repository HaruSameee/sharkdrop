use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use maud::Html;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::{
    App,
    auth::{self, ApiUser},
    db::{self, File, User},
    error::{AppError, PageError},
    pages,
};

/// Nothing uploaded may run as a page of this site, whatever it contains.
const RAW_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; \
                       media-src 'self'; sandbox";
/// Browsers refuse to show a PDF in a sandbox.
const PDF_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; object-src 'self'";
/// `private` keeps copies out of Cloudflare, so a deleted file is gone at once.
const FILE_CACHE: &str = "private, max-age=86400";

async fn find(app: &App, slug: &str) -> Result<File, AppError> {
    db::file_by_slug(&app.db, slug)
        .await?
        .ok_or_else(AppError::not_found)
}

/// `/{slug}` is the page with the embed, `/{slug}.{ext}` the file itself.
pub async fn public(
    State(app): State<App>,
    Path(name): Path<String>,
    req: Request,
) -> Result<Response, PageError> {
    let Some((slug, ext)) = name.split_once('.') else {
        let file = find(&app, &name).await?;
        let owner = db::user_by_id(&app.db, file.user_id)
            .await?
            .ok_or_else(AppError::not_found)?;
        if !is_bot(req.headers()) {
            sqlx::query("UPDATE files SET views = views + 1 WHERE id = ?")
                .bind(file.id)
                .execute(&app.db)
                .await?;
        }
        let excerpt = match file.kind.as_str() {
            "text" => Some(read_start(&app, &file).await?),
            _ => None,
        };
        return Ok(pages::view(&app, &file, &owner, excerpt.as_deref()).into_response());
    };
    let file = find(&app, slug).await?;
    if ext != file.ext {
        return Err(AppError::not_found().into());
    }
    let mut res = send(&app.file_path(slug), req).await?;

    let shown = matches!(
        file.kind.as_str(),
        "image" | "video" | "audio" | "text" | "pdf"
    );
    let disposition = format!(
        "{}; filename*=UTF-8''{}",
        if shown { "inline" } else { "attachment" },
        utf8_percent_encode(&file.name, NON_ALPHANUMERIC)
    );
    let headers = res.headers_mut();
    let mut set = |name: HeaderName, value: &str| {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    };
    set(header::CONTENT_TYPE, &file.mime);
    set(header::CONTENT_DISPOSITION, &disposition);
    set(
        header::CONTENT_SECURITY_POLICY,
        if file.kind == "pdf" { PDF_CSP } else { RAW_CSP },
    );
    set(header::CACHE_CONTROL, FILE_CACHE);
    set(
        HeaderName::from_static("cross-origin-resource-policy"),
        "cross-origin",
    );
    Ok(res)
}

/// Sends a file with support for ranges, which video players seek with.
async fn send(path: &std::path::Path, req: Request) -> Result<Response, AppError> {
    let res = ServeFile::new(path)
        .oneshot(req)
        .await
        .map_err(AppError::internal)?;
    if res.status() == StatusCode::NOT_FOUND {
        return Err(AppError::internal(format!("missing: {}", path.display())));
    }
    Ok(res.map(axum::body::Body::new))
}

async fn read_start(app: &App, file: &File) -> Result<String, AppError> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    tokio::fs::File::open(app.file_path(&file.slug))
        .await?
        .take(64 * 1024)
        .read_to_end(&mut buf)
        .await?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn is_bot(headers: &HeaderMap) -> bool {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .is_none_or(|ua| ua.to_ascii_lowercase().contains("bot"))
}

pub async fn thumb(
    State(app): State<App>,
    Path(slug): Path<String>,
    req: Request,
) -> Result<Response, PageError> {
    let file = find(&app, &slug).await?;
    if !file.has_thumb {
        return Err(AppError::not_found().into());
    }
    let mut res = send(&app.thumb_path(&slug), req).await?;
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(FILE_CACHE));
    Ok(res)
}

/// Fills `{name}` and the like in an embed line.
pub fn fill(template: &str, file: &File, owner: &User) -> String {
    let dims = match (file.width, file.height) {
        (Some(w), Some(h)) => format!("{w}×{h}"),
        _ => String::new(),
    };
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = [
            ("{name}", file.name.clone()),
            ("{size}", crate::human_size(file.size)),
            ("{date}", crate::date(file.created_at)),
            ("{user}", owner.name.clone()),
            ("{dims}", dims.clone()),
        ];
        match known.iter().find(|(key, _)| rest.starts_with(key)) {
            Some((key, value)) => {
                out.push_str(value);
                rest = &rest[key.len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Discord takes the small line above the title from here.
pub async fn oembed(
    State(app): State<App>,
    Path(slug): Path<String>,
) -> Result<Json<Value>, AppError> {
    let file = find(&app, &slug).await?;
    let owner = db::user_by_id(&app.db, file.user_id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let mut answer = json!({ "version": "1.0", "type": "link" });
    if owner.embed_enabled {
        let author = fill(&owner.embed_author, &file, &owner);
        if !author.is_empty() {
            answer["author_name"] = author.into();
            answer["author_url"] = app.url(&slug).into();
        }
        let site = fill(&owner.embed_site, &file, &owner);
        if !site.is_empty() {
            answer["provider_name"] = site.into();
            answer["provider_url"] = app.config.public_url.clone().into();
        }
    }
    Ok(Json(answer))
}

// ---- deleting ----

async fn remove(app: &App, file: &File) -> Result<(), AppError> {
    sqlx::query("DELETE FROM files WHERE id = ?")
        .bind(file.id)
        .execute(&app.db)
        .await?;
    for path in [app.file_path(&file.slug), app.thumb_path(&file.slug)] {
        match tokio::fs::remove_file(&path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::error!("left behind {}: {e}", path.display());
            }
            _ => {}
        }
    }
    tracing::info!(slug = file.slug, "deleted");
    Ok(())
}

pub async fn delete_own(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    Path(slug): Path<String>,
) -> Result<StatusCode, AppError> {
    let file = find(&app, &slug).await?;
    if file.user_id != user.id && !user.is_admin {
        return Err(AppError::not_found());
    }
    remove(&app, &file).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn find_with_token(app: &App, slug: &str, token: &str) -> Result<File, AppError> {
    let file = find(app, slug).await?;
    if auth::hash_token(token) != file.delete_hash {
        return Err(AppError::not_found());
    }
    Ok(file)
}

/// Opening the link only asks: link previews open links too.
pub async fn delete_form(
    State(app): State<App>,
    Path((slug, token)): Path<(String, String)>,
) -> Result<Html, PageError> {
    let file = find_with_token(&app, &slug, &token).await?;
    Ok(pages::confirm_delete(&file))
}

pub async fn delete_by_link(
    State(app): State<App>,
    Path((slug, token)): Path<(String, String)>,
) -> Result<Response, PageError> {
    let file = find_with_token(&app, &slug, &token).await?;
    remove(&app, &file).await?;
    Ok(Redirect::to("/login?m=deleted").into_response())
}
