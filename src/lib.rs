pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod media;
pub mod pages;
pub mod serve;
pub mod uploads;

use std::{
    collections::HashSet,
    ops::Deref,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use sqlx::SqlitePool;
use time::{OffsetDateTime, UtcOffset, macros::format_description};
use tokio::sync::Semaphore;

use crate::config::Config;

pub struct Inner {
    pub config: Config,
    pub db: SqlitePool,
    pub logins: auth::Limiter,
    /// Password hashing takes 19 MiB a time.
    pub argon: Semaphore,
    /// Decoding a large picture takes hundreds of MiB.
    pub media: Semaphore,
    /// Chunked uploads that a request is writing to right now.
    pub busy_uploads: Mutex<HashSet<String>>,
}

#[derive(Clone)]
pub struct App(Arc<Inner>);

impl Deref for App {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl App {
    pub async fn open(config: Config) -> Result<Self, Box<dyn std::error::Error>> {
        for dir in ["files", "thumbs", "tmp"] {
            std::fs::create_dir_all(config.data_dir.join(dir))?;
        }
        let db = db::open(&config.data_dir.join("sharkdrop.db")).await?;
        Ok(Self(Arc::new(Inner {
            config,
            db,
            logins: auth::Limiter::default(),
            argon: Semaphore::new(4),
            media: Semaphore::new(2),
            busy_uploads: Mutex::default(),
        })))
    }

    pub fn file_path(&self, slug: &str) -> PathBuf {
        self.config
            .data_dir
            .join("files")
            .join(&slug[..2])
            .join(slug)
    }
    pub fn thumb_path(&self, slug: &str) -> PathBuf {
        self.config.data_dir.join("thumbs").join(slug)
    }
    pub fn tmp_path(&self, id: &str) -> PathBuf {
        self.config.data_dir.join("tmp").join(id)
    }
    pub fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.config.public_url)
    }
}

pub fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Japan time, without a time zone database.
pub fn date(at: i64) -> String {
    OffsetDateTime::from_unix_timestamp(at)
        .ok()
        .zip(UtcOffset::from_hms(9, 0, 0).ok())
        .and_then(|(t, jst)| {
            t.to_offset(jst)
                .format(format_description!("[year]/[month]/[day] [hour]:[minute]"))
                .ok()
        })
        .unwrap_or_default()
}

pub fn human_size(bytes: i64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if n < 1024.0 {
            return match unit {
                "B" => format!("{bytes} B"),
                _ if n < 10.0 => format!("{n:.1} {unit}"),
                _ => format!("{n:.0} {unit}"),
            };
        }
        n /= 1024.0;
    }
    format!("{n:.1} TB")
}

/// Cloudflare answers on plain http too, and a password typed there would
/// travel unencrypted.
async fn force_https(State(app): State<App>, req: Request, next: Next) -> Response {
    if !app.config.is_https() {
        return next.run(req).await;
    }
    let plain = req
        .headers()
        .get("x-forwarded-proto")
        .is_some_and(|v| v == "http");
    let mut res = if plain {
        let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
        Redirect::permanent(&format!("{}{path}", app.config.public_url)).into_response()
    } else {
        next.run(req).await
    };
    res.headers_mut().insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000"),
    );
    res
}

async fn default_headers(mut res: Response) -> Response {
    let headers = res.headers_mut();
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // same-origin, not no-referrer: the latter sends "Origin: null" on our own forms.
        (header::REFERRER_POLICY, "same-origin"),
        (header::HeaderName::from_static("x-robots-tag"), "noindex"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; \
             media-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; \
             frame-ancestors 'none'",
        ),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    res
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(pages::root))
        .route("/login", get(pages::login_form).post(pages::login))
        .route("/logout", post(pages::logout))
        .route("/join/{code}", get(pages::join_form).post(pages::join))
        .route("/files", get(pages::files))
        .route("/settings", get(pages::settings))
        .route("/settings/embed", post(pages::save_embed))
        .route("/settings/password", post(pages::save_password))
        .route("/admin", get(pages::admin))
        .route("/admin/invites/{id}/revoke", post(pages::revoke_invite))
        .route("/admin/users/{id}", post(pages::save_user))
        .route("/api/invites", post(pages::create_invite))
        .route("/api/key", post(pages::create_key))
        .route("/api/upload", post(uploads::simple))
        .route("/api/uploads", post(uploads::start))
        .route(
            "/api/uploads/{id}",
            get(uploads::status)
                .put(uploads::chunk)
                .delete(uploads::cancel),
        )
        .route("/api/uploads/{id}/finish", post(uploads::finish))
        .route("/api/files/{slug}", delete(serve::delete_own))
        .route("/oembed/{slug}", get(serve::oembed))
        .route("/t/{slug}", get(serve::thumb))
        .route(
            "/d/{slug}/{token}",
            get(serve::delete_form).post(serve::delete_by_link),
        )
        .route("/s/{name}", get(pages::asset))
        .route("/healthz", get(|| async { "ok" }))
        .route("/{name}", get(serve::public))
        .fallback(|| async { error::PageError(error::AppError::not_found()) })
        // Upload handlers stream to disk and count for themselves.
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            auth::check_origin,
        ))
        .layer(middleware::map_response(default_headers))
        .layer(middleware::from_fn_with_state(app.clone(), force_https))
        .with_state(app)
}
