use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use sha2::{Digest, Sha256};

use crate::{App, db::User, error::AppError};

const SESSION_DAYS: i64 = 30;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("the OS random source failed");
    buf
}

pub fn random_hex(bytes: usize) -> String {
    (0..bytes)
        .map(|_| format!("{:02x}", random_bytes::<1>()[0]))
        .collect()
}

/// Eight base62 characters, about 47 bits.
pub fn random_slug() -> String {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut slug = String::with_capacity(8);
    while slug.len() < 8 {
        let byte = random_bytes::<1>()[0];
        // 248 = 62 * 4: larger values would favour the first letters.
        if byte < 248 {
            slug.push(ALPHABET[usize::from(byte) % 62] as char);
        }
    }
    slug
}

/// Tokens carry enough entropy of their own, so a plain digest is enough.
pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub async fn hash_password(app: &App, password: String) -> Result<String, AppError> {
    let _permit = app.argon.acquire().await.map_err(AppError::internal)?;
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|h| h.to_string())
            .map_err(AppError::internal)
    })
    .await?
}

/// `hash` is None for an unknown user. The work is done all the same, so the
/// time taken does not tell which names exist.
pub async fn verify_password(
    app: &App,
    password: String,
    hash: Option<String>,
) -> Result<bool, AppError> {
    let hash = match hash {
        Some(hash) => Some(hash),
        None => {
            hash_password(app, password).await?;
            return Ok(false);
        }
    };
    let _permit = app.argon.acquire().await.map_err(AppError::internal)?;
    tokio::task::spawn_blocking(move || {
        let hash = hash.unwrap_or_default();
        let parsed = PasswordHash::new(&hash).map_err(AppError::internal)?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    })
    .await?
}

pub fn check_new_password(password: &str) -> Result<(), AppError> {
    let len = password.chars().count();
    if !(10..=200).contains(&len) {
        return Err(AppError::bad("パスワードは10文字以上にしてください"));
    }
    Ok(())
}

// ---- sessions ----

fn cookie_name(app: &App) -> &'static str {
    // __Host- pins the cookie to this exact host, but needs https.
    if app.config.is_https() {
        "__Host-sharkdrop"
    } else {
        "sharkdrop"
    }
}

fn cookie(app: &App, value: &str, max_age: i64) -> String {
    let secure = if app.config.is_https() {
        "; Secure"
    } else {
        ""
    };
    format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}",
        cookie_name(app)
    )
}

pub async fn start_session(app: &App, user_id: i64) -> Result<String, AppError> {
    let token = random_hex(32);
    sqlx::query("INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, ?)")
        .bind(hash_token(&token))
        .bind(user_id)
        .bind(crate::now() + SESSION_DAYS * 86_400)
        .execute(&app.db)
        .await?;
    Ok(cookie(app, &token, SESSION_DAYS * 86_400))
}

pub fn clear_cookie(app: &App) -> String {
    cookie(app, "", 0)
}

fn session_token(app: &App, headers: &HeaderMap) -> Option<String> {
    let name = cookie_name(app);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// A signed-in person. Pages send everyone else to the login form.
pub struct SessionUser {
    pub user: User,
    pub token_hash: Vec<u8>,
}

async fn session_user(app: &App, headers: &HeaderMap) -> Result<Option<SessionUser>, AppError> {
    let Some(token) = session_token(app, headers) else {
        return Ok(None);
    };
    let token_hash = hash_token(&token);
    let user: Option<User> = sqlx::query_as(
        "SELECT users.* FROM sessions JOIN users ON users.id = sessions.user_id
         WHERE sessions.token_hash = ? AND sessions.expires_at > ? AND users.disabled = 0",
    )
    .bind(&token_hash)
    .bind(crate::now())
    .fetch_optional(&app.db)
    .await?;
    Ok(user.map(|user| SessionUser { user, token_hash }))
}

impl FromRequestParts<App> for SessionUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        match session_user(app, &parts.headers).await {
            Ok(Some(user)) => Ok(user),
            Ok(None) => Err(Redirect::to("/login").into_response()),
            Err(e) => Err(crate::error::PageError(e).into_response()),
        }
    }
}

/// A session or an API key, for `/api`.
pub struct ApiUser(pub User);

impl FromRequestParts<App> for ApiUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        let denied = || {
            AppError::new(
                StatusCode::UNAUTHORIZED,
                "ログインが切れているか、APIキーが違います",
            )
        };
        if let Some(value) = parts.headers.get(header::AUTHORIZATION) {
            let key = value
                .to_str()
                .ok()
                .map(|v| v.strip_prefix("Bearer ").unwrap_or(v).trim())
                .ok_or_else(denied)?;
            let user: Option<User> =
                sqlx::query_as("SELECT * FROM users WHERE api_key_hash = ? AND disabled = 0")
                    .bind(hash_token(key))
                    .fetch_optional(&app.db)
                    .await?;
            return user.map(ApiUser).ok_or_else(denied);
        }
        session_user(app, &parts.headers)
            .await?
            .map(|s| ApiUser(s.user))
            .ok_or_else(denied)
    }
}

/// Stops other sites from using a visitor's session cookie. API keys are not
/// sent by browsers on their own, so requests that carry one are let through.
pub async fn check_origin(State(app): State<App>, req: Request, next: Next) -> Response {
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe && !req.headers().contains_key(header::AUTHORIZATION) {
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok());
        if origin != Some(app.config.public_url.as_str()) {
            return AppError::new(
                StatusCode::FORBIDDEN,
                "別のサイトからの操作は受け付けていません",
            )
            .into_response();
        }
    }
    next.run(req).await
}

// ---- brute force ----

const WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_FAILURES: u32 = 10;

#[derive(Default)]
pub struct Limiter(Mutex<HashMap<String, (u32, Instant)>>);

impl Limiter {
    pub fn check(&self, who: &str) -> Result<(), AppError> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (_, since)| since.elapsed() < WINDOW);
        match map.get(who) {
            Some((n, _)) if *n >= MAX_FAILURES => Err(AppError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "失敗が続いたので止めています。15分ほど待ってください",
            )),
            _ => Ok(()),
        }
    }

    pub fn fail(&self, who: &str) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(who.to_string())
            .or_insert_with(|| (0, Instant::now()))
            .0 += 1;
    }
}

/// The address Cloudflare saw. IPv6 is cut to /64, which one household holds.
pub fn client(headers: &HeaderMap) -> String {
    let ip = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<IpAddr>().ok());
    match ip {
        Some(IpAddr::V4(ip)) => ip.to_string(),
        Some(IpAddr::V6(ip)) => {
            let s = ip.segments();
            format!("{:x}:{:x}:{:x}:{:x}", s[0], s[1], s[2], s[3])
        }
        None => "local".into(),
    }
}
