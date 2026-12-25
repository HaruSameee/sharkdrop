use axum::{
    Form, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{AppendHeaders, IntoResponse, Redirect, Response},
};
use maud::{DOCTYPE, Html, html};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;

use crate::{
    App,
    auth::{self, SessionUser},
    date,
    db::{self, File, User},
    error::{AppError, PageError},
    human_size,
    serve::fill,
};

const PER_PAGE: i64 = 60;

const CSS: &str = include_str!("../static/app.css");
const JS: &str = include_str!("../static/app.js");
const ICON: &str = include_str!("../static/icon.svg");

pub async fn asset(Path(name): Path<String>) -> Result<Response, PageError> {
    let (mime, body) = match name.as_str() {
        "app.css" => ("text/css; charset=utf-8", CSS),
        "app.js" => ("text/javascript; charset=utf-8", JS),
        "icon.svg" => ("image/svg+xml", ICON),
        _ => return Err(AppError::not_found().into()),
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        body,
    )
        .into_response())
}

fn message(code: &str) -> Option<&'static str> {
    Some(match code {
        "saved" => "保存しました",
        "password" => "パスワードを変えました。ほかの端末はログアウトされます",
        "deleted" => "ファイルを消しました",
        "bye" => "ログアウトしました",
        "revoked" => "招待を取り消しました",
        _ => return None,
    })
}

#[derive(Deserialize, Default)]
pub struct Notice {
    m: Option<String>,
}

impl Notice {
    fn show(&self) -> Html {
        html! {
            @if let Some(text) = self.m.as_deref().and_then(message) {
                p.notice role="status" { (text) }
            }
        }
    }
}

fn head(title: &str, extra: Html) -> Html {
    html! {
        meta charset="utf-8";
        meta name="viewport" content="width=device-width, initial-scale=1";
        title { (title) }
        link rel="icon" href="/s/icon.svg" type="image/svg+xml";
        link rel="stylesheet" href="/s/app.css";
        script src="/s/app.js" defer {}
        (extra)
    }
}

/// A page outside the app: one narrow column.
fn plain(title: &str, body: Html) -> Html {
    html! {
        (DOCTYPE)
        html lang="ja" {
            head { (head(title, html! {})) }
            body.plain { main { (body) } }
        }
    }
}

/// A page of the app, with the bar on top.
async fn shell(
    app: &App,
    user: &User,
    here: &str,
    title: &str,
    body: Html,
) -> Result<Html, AppError> {
    let used = db::usage(&app.db, user.id).await?;
    let link = |path: &str, label: &str| {
        html! { a href=(path) aria-current=[(path == here).then_some("page")] { (label) } }
    };
    Ok(html! {
        (DOCTYPE)
        html lang="ja" {
            head { (head(&format!("{title} - {}", app.config.site_name), html! {})) }
            body {
                header.bar {
                    a.brand href="/files" {
                        img src="/s/icon.svg" alt="" width="26" height="26";
                        (app.config.site_name)
                    }
                    nav {
                        (link("/files", "ファイル"))
                        (link("/settings", "設定"))
                        @if user.is_admin { (link("/admin", "管理")) }
                    }
                    div.usage {
                        span { (human_size(used)) " / " (human_size(user.quota_bytes)) }
                        meter min="0" max=(user.quota_bytes) high=(user.quota_bytes / 10 * 9)
                            value=(used) aria-label="使っている容量" {}
                    }
                    form method="post" action="/logout" {
                        button.quiet type="submit" { "ログアウト" }
                    }
                }
                main { (body) }
                div #toast role="status" aria-live="polite" {}
            }
        }
    })
}

pub fn error_page(e: &AppError) -> Html {
    plain(
        &e.message,
        html! {
            p.code { (e.status.as_u16()) }
            h1 { (e.message) }
            p { a href="/" { "トップへ" } }
        },
    )
}

pub async fn root(user: Option<SessionUserOrNone>) -> Redirect {
    Redirect::to(if user.is_some() { "/files" } else { "/login" })
}

/// A session if there is one, without the redirect to the login form.
pub struct SessionUserOrNone;

impl axum::extract::OptionalFromRequestParts<App> for SessionUserOrNone {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        app: &App,
    ) -> Result<Option<Self>, Self::Rejection> {
        use axum::extract::FromRequestParts;
        Ok(SessionUser::from_request_parts(parts, app)
            .await
            .ok()
            .map(|_| Self))
    }
}

// ---- signing in ----

fn login_page(app: &App, notice: Html, error: Option<&str>, name: &str) -> Html {
    plain(
        &format!("ログイン - {}", app.config.site_name),
        html! {
            img.mark src="/s/icon.svg" alt="" width="56" height="56";
            h1 { (app.config.site_name) }
            (notice)
            form.stack method="post" action="/login" {
                @if let Some(error) = error { p.error role="alert" { (error) } }
                label { "名前" input name="name" value=(name) autocomplete="username" required autofocus; }
                label { "パスワード"
                    input name="password" type="password" autocomplete="current-password" required;
                }
                button type="submit" { "ログイン" }
            }
            p.muted { "招待された人だけが使えます。" }
        },
    )
}

pub async fn login_form(
    State(app): State<App>,
    user: Option<SessionUserOrNone>,
    Query(notice): Query<Notice>,
) -> Response {
    if user.is_some() {
        let suffix = match notice.m.as_deref() {
            Some("deleted") => "?m=deleted",
            _ => "",
        };
        return Redirect::to(&format!("/files{suffix}")).into_response();
    }
    login_page(&app, notice.show(), None, "").into_response()
}

#[derive(Deserialize)]
pub struct Credentials {
    name: String,
    password: String,
}

pub async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<Credentials>,
) -> Result<Response, PageError> {
    let who = auth::client(&headers);
    app.logins.check(&who)?;
    let user: Option<User> = sqlx::query_as("SELECT * FROM users WHERE name = ? AND disabled = 0")
        .bind(form.name.trim())
        .fetch_optional(&app.db)
        .await?;
    let hash = user.as_ref().map(|u| u.password_hash.clone());
    let ok = auth::verify_password(&app, form.password, hash).await?;
    let Some(user) = user.filter(|_| ok) else {
        app.logins.fail(&who);
        tracing::warn!(who, "failed login");
        return Ok((
            StatusCode::UNAUTHORIZED,
            login_page(
                &app,
                html! {},
                Some("名前かパスワードが違います"),
                form.name.trim(),
            ),
        )
            .into_response());
    };
    let cookie = auth::start_session(&app, user.id).await?;
    Ok((
        AppendHeaders([(header::SET_COOKIE, cookie)]),
        Redirect::to("/files"),
    )
        .into_response())
}

pub async fn logout(State(app): State<App>, session: SessionUser) -> Result<Response, PageError> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(&session.token_hash)
        .execute(&app.db)
        .await?;
    Ok((
        AppendHeaders([(header::SET_COOKIE, auth::clear_cookie(&app))]),
        Redirect::to("/login?m=bye"),
    )
        .into_response())
}

#[derive(FromRow)]
struct Invite {
    id: i64,
    is_admin: bool,
    note: String,
    expires_at: i64,
    used_at: Option<i64>,
    used_name: Option<String>,
}

async fn open_invite(app: &App, headers: &HeaderMap, code: &str) -> Result<Invite, AppError> {
    let who = auth::client(headers);
    app.logins.check(&who)?;
    let invite: Option<Invite> = sqlx::query_as(
        "SELECT *, NULL AS used_name FROM invites
         WHERE code_hash = ? AND used_at IS NULL AND expires_at > ?",
    )
    .bind(auth::hash_token(code))
    .bind(crate::now())
    .fetch_optional(&app.db)
    .await?;
    invite.ok_or_else(|| {
        app.logins.fail(&who);
        AppError::new(
            StatusCode::NOT_FOUND,
            "この招待は使えません。期限切れか、もう使われています",
        )
    })
}

fn join_page(app: &App, code: &str, error: Option<&str>, name: &str) -> Html {
    plain(
        &format!("登録 - {}", app.config.site_name),
        html! {
            img.mark src="/s/icon.svg" alt="" width="56" height="56";
            h1 { (app.config.site_name) "に登録" }
            form.stack method="post" action=(format!("/join/{code}")) {
                @if let Some(error) = error { p.error role="alert" { (error) } }
                label { "名前"
                    input name="name" value=(name) autocomplete="username" required autofocus
                        pattern="[A-Za-z0-9_\\-]{2,24}" title="半角の英数字と _ - で2〜24文字";
                    small { "半角の英数字と _ - で2〜24文字。共有ページに出ます。" }
                }
                label { "パスワード"
                    input name="password" type="password" autocomplete="new-password" minlength="10" required;
                    small { "10文字以上" }
                }
                button type="submit" { "登録する" }
            }
        },
    )
}

pub async fn join_form(
    State(app): State<App>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Result<Html, PageError> {
    open_invite(&app, &headers, &code).await?;
    Ok(join_page(&app, &code, None, ""))
}

pub async fn join(
    State(app): State<App>,
    headers: HeaderMap,
    Path(code): Path<String>,
    Form(form): Form<Credentials>,
) -> Result<Response, PageError> {
    let invite = open_invite(&app, &headers, &code).await?;
    let name = form.name.trim().to_string();
    let again = |error: &str| {
        Ok((
            StatusCode::BAD_REQUEST,
            join_page(&app, &code, Some(error), &name),
        )
            .into_response())
    };
    if !(2..=24).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return again("名前は半角の英数字と _ - で2〜24文字にしてください");
    }
    if let Err(e) = auth::check_new_password(&form.password) {
        return again(&e.message);
    }
    let hash = auth::hash_password(&app, form.password).await?;

    let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE name = ?)")
        .bind(&name)
        .fetch_one(&mut *tx)
        .await?;
    if taken {
        return again("その名前はもう使われています");
    }
    let now = crate::now();
    let user_id = sqlx::query(
        "INSERT INTO users (name, password_hash, is_admin, quota_bytes, created_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&name)
    .bind(hash)
    .bind(invite.is_admin)
    .bind(app.config.default_quota())
    .bind(now)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    // Checked again here: two people may have opened the same link.
    let claimed =
        sqlx::query("UPDATE invites SET used_by = ?, used_at = ? WHERE id = ? AND used_at IS NULL")
            .bind(user_id)
            .bind(now)
            .bind(invite.id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if claimed != 1 {
        return Err(AppError::bad("この招待はもう使われています").into());
    }
    tx.commit().await?;
    tracing::info!(name, "joined");
    let cookie = auth::start_session(&app, user_id).await?;
    Ok((
        AppendHeaders([(header::SET_COOKIE, cookie)]),
        Redirect::to("/files"),
    )
        .into_response())
}

// ---- files ----

#[derive(Deserialize)]
pub struct Filter {
    #[serde(default)]
    q: String,
    #[serde(default)]
    kind: String,
    before: Option<i64>,
    /// Another user's files, for admins.
    user: Option<i64>,
    m: Option<String>,
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "image" => "画像",
        "video" => "動画",
        "audio" => "音声",
        "text" => "テキスト",
        "pdf" => "PDF",
        _ => "その他",
    }
}

fn card(app: &App, f: &File) -> Html {
    html! {
        li.card data-slug=(f.slug) {
            a.thumb href=(format!("/{}", f.slug)) target="_blank" {
                @if f.has_thumb {
                    img src=(format!("/t/{}", f.slug)) alt="" loading="lazy";
                } @else {
                    span { (f.ext) }
                }
            }
            div.about {
                p.name title=(f.name) { (f.name) }
                p.muted { (human_size(f.size)) " ・ " (date(f.created_at)) " ・ " (f.views) "回表示" }
            }
            div.acts {
                button.copy type="button" data-copy=(app.url(&f.slug)) { "リンク" }
                button.quiet type="button" data-copy=(app.url(&format!("{}.{}", f.slug, f.ext))) { "直リンク" }
                button.quiet.danger type="button" data-delete=(f.slug) { "消す" }
            }
        }
    }
}

pub async fn files(
    State(app): State<App>,
    session: SessionUser,
    Query(filter): Query<Filter>,
) -> Result<Html, PageError> {
    let user = session.user;
    let owner = match filter.user {
        Some(id) if user.is_admin && id != user.id => Some(
            db::user_by_id(&app.db, id)
                .await?
                .ok_or_else(AppError::not_found)?,
        ),
        _ => None,
    };
    let q = filter.q.trim();
    let mut list: Vec<File> = sqlx::query_as(
        "SELECT * FROM files
         WHERE user_id = ?1 AND id < ?2
           AND (?3 = '' OR kind = ?3)
           AND (?4 = '' OR instr(lower(name), lower(?4)) > 0 OR slug = ?4)
         ORDER BY id DESC LIMIT ?5",
    )
    .bind(owner.as_ref().map_or(user.id, |o| o.id))
    .bind(filter.before.unwrap_or(i64::MAX))
    .bind(&filter.kind)
    .bind(q)
    .bind(PER_PAGE + 1)
    .fetch_all(&app.db)
    .await?;
    let more = list.len() as i64 > PER_PAGE;
    list.truncate(PER_PAGE as usize);
    let filtered = !q.is_empty() || !filter.kind.is_empty() || filter.before.is_some();

    let body = html! {
        (Notice { m: filter.m.clone() }.show())
        @if let Some(owner) = &owner {
            h1 { (owner.name) " のファイル" }
        } @else {
            section #drop aria-label="アップロード" {
                input #pick type="file" multiple hidden;
                p { "ここにファイルを落とすか、貼り付け（Ctrl+V）" }
                button type="button" data-pick { "ファイルを選ぶ" }
            }
            ul #queue {}
        }
        form.filter method="get" action="/files" {
            @if let Some(owner) = &owner { input type="hidden" name="user" value=(owner.id); }
            input type="search" name="q" value=(q) placeholder="名前で探す" aria-label="名前で探す";
            select name="kind" aria-label="種類" {
                option value="" { "すべて" }
                @for kind in ["image", "video", "audio", "text", "pdf", "other"] {
                    option value=(kind) selected[filter.kind == kind] { (kind_label(kind)) }
                }
            }
            button.quiet type="submit" { "絞り込む" }
        }
        @if list.is_empty() {
            p.empty {
                @if filtered { "当てはまるファイルはありません。" }
                @else if owner.is_some() { "まだファイルがありません。" }
                @else { "まだファイルがありません。ShareX から送るなら、" a href="/settings" { "設定" } "で設定ファイルを作れます。" }
            }
        }
        ul #files.grid { @for f in &list { (card(&app, f)) } }
        @if more {
            @let last = list.last().map_or(0, |f| f.id);
            form.more method="get" action="/files" {
                @if let Some(owner) = &owner { input type="hidden" name="user" value=(owner.id); }
                @if !q.is_empty() { input type="hidden" name="q" value=(q); }
                @if !filter.kind.is_empty() { input type="hidden" name="kind" value=(filter.kind); }
                button.quiet name="before" value=(last) type="submit" { "もっと古いファイル" }
            }
        }
    };
    Ok(shell(&app, &user, "/files", "ファイル", body).await?)
}

// ---- settings ----

pub async fn settings(
    State(app): State<App>,
    session: SessionUser,
    Query(notice): Query<Notice>,
) -> Result<Html, PageError> {
    let u = session.user;
    let body = html! {
        (notice.show())
        section {
            h2 { "ShareX" }
            p { "ボタンを押すと設定ファイル（.sxcu）が落ちてきます。開けば ShareX に登録されます。" }
            @if u.api_key_hash.is_some() {
                p.muted { "もう一度作ると、前の設定ファイルと APIキーは使えなくなります。" }
            }
            button type="button" data-key data-has=[u.api_key_hash.as_ref().map(|_| "1")] { "設定ファイルを作る" }
            p #key hidden {
                "APIキー（この画面を閉じると二度と出ません）"
                code {}
                button.quiet type="button" data-copy="" { "コピー" }
            }
            p.muted { "ShareX から送れるのは1回100MBまで。大きいファイルは「ファイル」の画面から上げてください。" }
        }
        section {
            h2 { "Discord の埋め込み" }
            form #embed.split method="post" action="/settings/embed" {
                div.stack {
                    label.check {
                        input type="checkbox" name="enabled" value="1" checked[u.embed_enabled];
                        "埋め込みをつける"
                        small { "切ると、ShareX に直リンクを返します。" }
                    }
                    label { "サイト名" input name="site" value=(u.embed_site) maxlength="80"; }
                    label { "作者の行" input name="author" value=(u.embed_author) maxlength="80"; }
                    label { "タイトル" input name="title" value=(u.embed_title) maxlength="200"; }
                    label { "説明" textarea name="desc" rows="3" maxlength="500" { (u.embed_desc) } }
                    label { "色" input name="color" type="color"
                        value=(if u.embed_color == "random" { "#f2a7b5" } else { &u.embed_color }); }
                    label.check {
                        input type="checkbox" name="random" value="1" checked[u.embed_color == "random"];
                        "色を毎回ランダムにする"
                    }
                    p.muted { "使える言葉: " code { "{name}" } " " code { "{size}" } " " code { "{date}" } " "
                        code { "{user}" } " " code { "{dims}" } }
                    label.check {
                        input type="checkbox" name="strip" value="1" checked[u.strip_metadata];
                        "写真や動画から位置情報などを消す"
                        small { "JPEG・PNG・WebP・MP4・MOV が対象。HEIC と AVIF は消せません。" }
                    }
                    button type="submit" { "保存" }
                }
                div #preview aria-label="埋め込みの見本" data-user=(u.name) {
                    p.site {} p.author {} p.title {} p.desc {} div.picture {}
                }
            }
        }
        section {
            h2 { "パスワード" }
            form.stack method="post" action="/settings/password" {
                label { "今のパスワード" input name="old" type="password" autocomplete="current-password" required; }
                label { "新しいパスワード"
                    input name="new" type="password" autocomplete="new-password" minlength="10" required;
                    small { "10文字以上" }
                }
                button type="submit" { "変更" }
            }
        }
    };
    Ok(shell(&app, &u, "/settings", "設定", body).await?)
}

#[derive(Deserialize)]
pub struct EmbedForm {
    enabled: Option<String>,
    random: Option<String>,
    strip: Option<String>,
    site: String,
    author: String,
    title: String,
    desc: String,
    color: String,
}

pub async fn save_embed(
    State(app): State<App>,
    session: SessionUser,
    Form(form): Form<EmbedForm>,
) -> Result<Redirect, PageError> {
    let cut = |s: &str, n: usize| -> String { s.trim().chars().take(n).collect() };
    let color = if form.random.is_some() {
        "random".to_string()
    } else if form.color.len() == 7
        && form.color.starts_with('#')
        && form.color[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        form.color
    } else {
        return Err(AppError::bad("色の形式が違います").into());
    };
    sqlx::query(
        "UPDATE users SET embed_enabled = ?, embed_site = ?, embed_author = ?, embed_title = ?,
                          embed_desc = ?, embed_color = ?, strip_metadata = ? WHERE id = ?",
    )
    .bind(form.enabled.is_some())
    .bind(cut(&form.site, 80))
    .bind(cut(&form.author, 80))
    .bind(cut(&form.title, 200))
    .bind(cut(&form.desc, 500))
    .bind(color)
    .bind(form.strip.is_some())
    .bind(session.user.id)
    .execute(&app.db)
    .await?;
    Ok(Redirect::to("/settings?m=saved"))
}

#[derive(Deserialize)]
pub struct PasswordForm {
    old: String,
    new: String,
}

pub async fn save_password(
    State(app): State<App>,
    session: SessionUser,
    headers: HeaderMap,
    Form(form): Form<PasswordForm>,
) -> Result<Redirect, PageError> {
    let who = auth::client(&headers);
    app.logins.check(&who)?;
    if !auth::verify_password(&app, form.old, Some(session.user.password_hash)).await? {
        app.logins.fail(&who);
        return Err(AppError::bad("今のパスワードが違います").into());
    }
    auth::check_new_password(&form.new)?;
    let hash = auth::hash_password(&app, form.new).await?;
    let mut tx = app.db.begin().await?;
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(hash)
        .bind(session.user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ? AND token_hash <> ?")
        .bind(session.user.id)
        .bind(&session.token_hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/settings?m=password"))
}

/// `POST /api/key`: a new key, and the ShareX file that uses it. Needs a
/// session: a leaked key must not be able to replace itself.
pub async fn create_key(
    State(app): State<App>,
    session: SessionUser,
) -> Result<Json<Value>, AppError> {
    let key = format!("sd_{}", auth::random_hex(24));
    sqlx::query("UPDATE users SET api_key_hash = ? WHERE id = ?")
        .bind(auth::hash_token(&key))
        .bind(session.user.id)
        .execute(&app.db)
        .await?;
    let sxcu = json!({
        "Version": "15.0.0",
        "Name": app.config.site_name,
        "DestinationType": "ImageUploader, TextUploader, FileUploader",
        "RequestMethod": "POST",
        "RequestURL": app.url("api/upload"),
        "Headers": { "Authorization": format!("Bearer {key}") },
        "Body": "MultipartFormData",
        "FileFormName": "file",
        "URL": "{json:url}",
        "ThumbnailURL": "{json:thumb_url}",
        "DeletionURL": "{json:delete_url}",
        "ErrorMessage": "{json:error}",
    });
    Ok(Json(json!({
        "key": key,
        "file": format!("{}.sxcu", app.config.site_name),
        "sxcu": sxcu,
    })))
}

// ---- admin ----

fn require_admin(user: &User) -> Result<(), AppError> {
    // The page's existence is no one else's business.
    user.is_admin.then_some(()).ok_or_else(AppError::not_found)
}

#[derive(FromRow)]
struct UserRow {
    #[sqlx(flatten)]
    user: User,
    files: i64,
    bytes: i64,
}

pub async fn admin(
    State(app): State<App>,
    session: SessionUser,
    Query(notice): Query<Notice>,
) -> Result<Html, PageError> {
    let me = session.user;
    require_admin(&me)?;
    let users: Vec<UserRow> = sqlx::query_as(
        "SELECT users.*, COUNT(files.id) AS files, COALESCE(SUM(files.size), 0) AS bytes
         FROM users LEFT JOIN files ON files.user_id = users.id
         GROUP BY users.id ORDER BY users.id",
    )
    .fetch_all(&app.db)
    .await?;
    let invites: Vec<Invite> = sqlx::query_as(
        "SELECT invites.*, users.name AS used_name
         FROM invites LEFT JOIN users ON users.id = invites.used_by
         ORDER BY invites.id DESC LIMIT 30",
    )
    .fetch_all(&app.db)
    .await?;
    let stat = rustix::fs::statvfs(&app.config.data_dir)
        .map_err(|e| AppError::from(std::io::Error::from(e)))?;
    let free = i64::try_from(stat.f_bavail * stat.f_frsize).unwrap_or(i64::MAX);
    let now = crate::now();

    let body = html! {
        (notice.show())
        section {
            h2 { "招待" }
            form #invite.row {
                label { "誰に" input name="note" maxlength="60" placeholder="メモ（本人には見えない）"; }
                button type="submit" { "招待リンクを作る" }
            }
            p #invited hidden {
                "7日間、1回だけ使えます"
                code {}
                button.quiet type="button" data-copy="" { "コピー" }
            }
            @if !invites.is_empty() {
                table {
                    thead { tr { th { "メモ" } th { "状態" } th {} } }
                    tbody { @for i in &invites { tr {
                        td { (i.note) @if i.is_admin { " （管理者）" } }
                        td {
                            @if i.used_at.is_some() { (i.used_name.as_deref().unwrap_or("？")) " が登録済み" }
                            @else if i.expires_at <= now { "期限切れ" }
                            @else { (date(i.expires_at)) " まで" }
                        }
                        td { @if i.used_at.is_none() && i.expires_at > now {
                            form method="post" action=(format!("/admin/invites/{}/revoke", i.id)) {
                                button.quiet.danger type="submit" { "取り消す" }
                            }
                        } }
                    } } }
                }
            }
        }
        section {
            h2 { "ユーザー" }
            p.muted { "ディスクの空き " (human_size(free)) }
            table {
                thead { tr { th { "名前" } th { "ファイル" } th { "使用量" } th { "上限（GB）と停止" } } }
                tbody { @for UserRow { user, files, bytes } in &users { tr {
                    td { (user.name) @if user.is_admin { " （管理者）" } }
                    td { a href=(format!("/files?user={}", user.id)) { (files) "個" } }
                    td { (human_size(*bytes)) }
                    td {
                        form.row method="post" action=(format!("/admin/users/{}", user.id)) {
                            input name="quota_gb" type="number" min="0" max="100000" required
                                value=(user.quota_bytes >> 30) aria-label="上限（GB）";
                            @if user.id != me.id {
                                label.check { input type="checkbox" name="disabled" value="1" checked[user.disabled]; "停止" }
                            }
                            button.quiet type="submit" { "保存" }
                        }
                    }
                } } }
            }
            p.muted { "停止すると、ログインもアップロードもできなくなります。上げたファイルは残ります。" }
        }
    };
    Ok(shell(&app, &me, "/admin", "管理", body).await?)
}

#[derive(Deserialize)]
pub struct NewInvite {
    note: String,
}

pub async fn create_invite(
    State(app): State<App>,
    session: SessionUser,
    Json(new): Json<NewInvite>,
) -> Result<Json<Value>, AppError> {
    require_admin(&session.user)?;
    let note: String = new.note.trim().chars().take(60).collect();
    let code = db::create_invite(&app.db, false, &note, 7).await?;
    Ok(Json(json!({ "url": app.url(&format!("join/{code}")) })))
}

pub async fn revoke_invite(
    State(app): State<App>,
    session: SessionUser,
    Path(id): Path<i64>,
) -> Result<Redirect, PageError> {
    require_admin(&session.user)?;
    sqlx::query("DELETE FROM invites WHERE id = ? AND used_at IS NULL")
        .bind(id)
        .execute(&app.db)
        .await?;
    Ok(Redirect::to("/admin?m=revoked"))
}

#[derive(Deserialize)]
pub struct UserForm {
    quota_gb: u32,
    disabled: Option<String>,
}

pub async fn save_user(
    State(app): State<App>,
    session: SessionUser,
    Path(id): Path<i64>,
    Form(form): Form<UserForm>,
) -> Result<Redirect, PageError> {
    require_admin(&session.user)?;
    sqlx::query("UPDATE users SET quota_bytes = ?, disabled = ? WHERE id = ?")
        .bind(i64::from(form.quota_gb) << 30)
        // Locking yourself out would leave no one to undo it.
        .bind(form.disabled.is_some() && id != session.user.id)
        .bind(id)
        .execute(&app.db)
        .await?;
    Ok(Redirect::to("/admin?m=saved"))
}

// ---- public pages ----

pub fn confirm_delete(file: &File) -> Html {
    plain(
        "ファイルを消す",
        html! {
            h1 { "このファイルを消しますか" }
            p.name { (file.name) }
            p.muted { (human_size(file.size)) " ・ " (date(file.created_at)) }
            form.stack method="post" { button.danger type="submit" { "消す" } }
        },
    )
}

fn embed_tags(app: &App, f: &File, owner: &User, page: &str, raw: &str) -> Html {
    let title = fill(&owner.embed_title, f, owner);
    let desc = fill(&owner.embed_desc, f, owner);
    let color = if owner.embed_color == "random" {
        let [r, g, b] = auth::random_bytes::<3>();
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        owner.embed_color.clone()
    };
    let og = |property: &str, content: &str| html! { meta property=(property) content=(content); };
    html! {
        (og("og:url", page))
        meta name="theme-color" content=(color);
        @if owner.embed_enabled {
            @if !title.is_empty() { (og("og:title", &title)) }
            @if !desc.is_empty() { (og("og:description", &desc)) }
            link rel="alternate" type="application/json+oembed" href=(app.url(&format!("oembed/{}", f.slug)));
        }
        @match f.kind.as_str() {
            "image" => {
                (og("og:type", "website"))
                (og("og:image", raw))
                (og("og:image:type", &f.mime))
                @if let (Some(w), Some(h)) = (f.width, f.height) {
                    (og("og:image:width", &w.to_string()))
                    (og("og:image:height", &h.to_string()))
                }
                meta name="twitter:card" content="summary_large_image";
            }
            "video" => {
                (og("og:type", "video.other"))
                (og("og:video", raw))
                (og("og:video:secure_url", raw))
                (og("og:video:type", &f.mime))
                (og("og:video:width", &f.width.unwrap_or(1280).to_string()))
                (og("og:video:height", &f.height.unwrap_or(720).to_string()))
            }
            "audio" => {
                (og("og:type", "website"))
                (og("og:audio", raw))
                (og("og:audio:type", &f.mime))
            }
            _ => { (og("og:type", "website")) }
        }
    }
}

pub fn view(app: &App, f: &File, owner: &User, excerpt: Option<&str>) -> Html {
    let page = app.url(&f.slug);
    let raw = app.url(&format!("{}.{}", f.slug, f.ext));
    let src = format!("/{}.{}", f.slug, f.ext);
    html! {
        (DOCTYPE)
        html lang="ja" prefix="og: https://ogp.me/ns#" {
            head { (head(&f.name, embed_tags(app, f, owner, &page, &raw))) }
            body.view {
                main {
                    @match f.kind.as_str() {
                        "image" => a.stage href=(src) {
                            img src=(src) alt=(f.name) width=[f.width] height=[f.height];
                        },
                        "video" => div.stage { video src=(src) controls playsinline preload="metadata" {} },
                        "audio" => div.stage { audio src=(src) controls preload="metadata" {} },
                        "text" => pre tabindex="0" { (excerpt.unwrap_or_default()) },
                        _ => div.stage { p.ext { (f.ext) } },
                    }
                    div.caption {
                        div {
                            h1 { (f.name) }
                            p.muted {
                                (human_size(f.size)) " ・ " (date(f.created_at)) " ・ " (owner.name)
                                @if excerpt.is_some() && f.size > 64 * 1024 { " ・ 先頭の64KBだけ表示しています" }
                            }
                        }
                        div.acts {
                            button.quiet type="button" data-copy=(page) { "リンクをコピー" }
                            a.button href=(src) download=(f.name) { "ダウンロード" }
                        }
                    }
                }
                div #toast role="status" aria-live="polite" {}
            }
        }
    }
}
