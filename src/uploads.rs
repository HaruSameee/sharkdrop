use std::path::Path as FsPath;

use axum::{
    Json,
    body::Body,
    extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State},
    http::{StatusCode, header},
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    fs::{self, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
};

use crate::{
    App,
    auth::{self, ApiUser},
    db::{self, Upload, User},
    error::AppError,
    media,
};

const ABANDONED_AFTER: i64 = 24 * 3600;

/// Drops directories and control characters, and cuts to 200 characters.
fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return "file".into();
    }
    if clean.chars().count() <= 200 {
        return clean.into();
    }
    // Keep the extension of an overlong name.
    match clean.rsplit_once('.') {
        Some((stem, ext)) if ext.len() <= 10 => {
            let stem: String = stem.chars().take(180).collect();
            format!("{stem}.{ext}")
        }
        _ => clean.chars().take(200).collect(),
    }
}

fn too_large(app: &App) -> AppError {
    AppError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "1ファイルの上限は{}です",
            crate::human_size(app.config.max_file())
        ),
    )
}

fn over_quota() -> AppError {
    AppError::new(
        StatusCode::INSUFFICIENT_STORAGE,
        "容量の上限を超えます。いらないファイルを消してください",
    )
}

/// Refuses early what could not be stored in the end.
async fn check_room(app: &App, user: &User, size: i64) -> Result<(), AppError> {
    if size > app.config.max_file() {
        return Err(too_large(app));
    }
    if db::usage(&app.db, user.id).await? + size > user.quota_bytes {
        return Err(over_quota());
    }
    let stat = rustix::fs::statvfs(&app.config.data_dir).map_err(std::io::Error::from)?;
    let free = i64::try_from(stat.f_bavail * stat.f_frsize).unwrap_or(i64::MAX);
    let promised: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size - received), 0) FROM uploads")
        .fetch_one(&app.db)
        .await?;
    if free - promised - size < app.config.min_free() {
        return Err(AppError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "サーバーの空き容量が足りません",
        ));
    }
    Ok(())
}

/// Turns a finished temporary file into a published one. `upload` is the
/// chunked upload it came from, which stops counting towards the quota.
async fn publish(
    app: &App,
    user: &User,
    tmp: &FsPath,
    name: &str,
    upload: Option<&str>,
) -> Result<Json<Value>, AppError> {
    let mut head = Vec::new();
    fs::File::open(tmp)
        .await?
        .take(4096)
        .read_to_end(&mut head)
        .await?;
    if head.is_empty() {
        return Err(AppError::bad("空のファイルは上げられません"));
    }
    let named_ext = media::url_ext(name);
    let ty = media::sniff(&head, &named_ext);
    let ext = ty.ext.map_or(named_ext, String::from);

    let slug = loop {
        let slug = auth::random_slug();
        if db::file_by_slug(&app.db, &slug).await?.is_none() {
            break slug;
        }
    };
    let thumb = app.thumb_path(&slug);
    let done = {
        let _permit = app.media.acquire().await.map_err(AppError::internal)?;
        let (tmp, thumb, strip) = (tmp.to_path_buf(), thumb.clone(), user.strip_metadata);
        tokio::task::spawn_blocking(move || media::process(&tmp, &thumb, ty, strip)).await??
    };

    let path = app.file_path(&slug);
    let size = i64::try_from(fs::metadata(tmp).await?.len()).unwrap_or(i64::MAX);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).await?;
    }
    fs::rename(tmp, &path).await?;

    let delete_token = auth::random_hex(16);
    let inserted: Result<bool, sqlx::Error> = async {
        let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(id) = upload {
            sqlx::query("DELETE FROM uploads WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let rows = sqlx::query(
            "INSERT INTO files (slug, user_id, name, ext, mime, kind, size, width, height,
                                has_thumb, delete_hash, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
             WHERE (SELECT COALESCE(SUM(size), 0) FROM files WHERE user_id = ?2)
                 + (SELECT COALESCE(SUM(size), 0) FROM uploads WHERE user_id = ?2)
                 + ?7 <= (SELECT quota_bytes FROM users WHERE id = ?2)",
        )
        .bind(&slug)
        .bind(user.id)
        .bind(name)
        .bind(&ext)
        .bind(ty.mime)
        .bind(ty.kind)
        .bind(size)
        .bind(done.width)
        .bind(done.height)
        .bind(done.has_thumb)
        .bind(auth::hash_token(&delete_token))
        .bind(crate::now())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(rows == 1)
    }
    .await;
    match inserted {
        Ok(true) => {}
        other => {
            let _ = fs::remove_file(&path).await;
            let _ = fs::remove_file(&thumb).await;
            other?;
            return Err(over_quota());
        }
    }
    tracing::info!(user = user.name, slug, size, mime = ty.mime, "stored");

    let page_url = app.url(&slug);
    let raw_url = app.url(&format!("{slug}.{ext}"));
    let mut answer = json!({
        "url": if user.embed_enabled { &page_url } else { &raw_url },
        "page_url": page_url,
        "raw_url": raw_url,
        "thumb_url": if done.has_thumb { app.url(&format!("t/{slug}")) } else { String::new() },
        "delete_url": app.url(&format!("d/{slug}/{delete_token}")),
        "size": size,
    });
    if done.metadata_left {
        answer["warning"] = "この形式は位置情報などを消せないので、残っているかもしれません".into();
    }
    Ok(Json(answer))
}

/// `POST /api/upload`: one multipart request, as ShareX sends it.
pub async fn simple(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    mut req: Request,
) -> Result<Json<Value>, AppError> {
    let announced = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    // The multipart framing is a few hundred bytes; do not refuse a file for it.
    check_room(&app, &user, (announced - 1024).max(0)).await?;

    DefaultBodyLimit::disable().apply(&mut req);
    let mut form = Multipart::from_request(req, &app)
        .await
        .map_err(|e| AppError::bad(e.body_text()))?;
    while let Some(mut field) = form
        .next_field()
        .await
        .map_err(|e| AppError::bad(e.body_text()))?
    {
        let Some(name) = field.file_name().map(clean_name) else {
            continue;
        };
        let tmp = app.tmp_path(&format!("s{}", auth::random_hex(16)));
        let result = async {
            let mut file = fs::File::create(&tmp).await?;
            let mut size = 0i64;
            while let Some(part) = field
                .chunk()
                .await
                .map_err(|e| AppError::bad(e.body_text()))?
            {
                size += part.len() as i64;
                if size > app.config.max_file() {
                    return Err(too_large(&app));
                }
                file.write_all(&part).await?;
            }
            file.sync_all().await?;
            drop(file);
            publish(&app, &user, &tmp, &name, None).await
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&tmp).await;
        }
        return result;
    }
    Err(AppError::bad("ファイルが入っていません"))
}

#[derive(Deserialize)]
pub struct Start {
    name: String,
    size: i64,
}

fn state(app: &App, id: &str, received: i64) -> Json<Value> {
    Json(json!({ "id": id, "received": received, "chunk": app.config.chunk() }))
}

/// `POST /api/uploads`: opens a chunked upload and sets its space aside.
pub async fn start(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    Json(start): Json<Start>,
) -> Result<Json<Value>, AppError> {
    if start.size <= 0 {
        return Err(AppError::bad("空のファイルは上げられません"));
    }
    check_room(&app, &user, start.size).await?;
    let id = auth::random_hex(16);
    fs::File::create(app.tmp_path(&id)).await?;
    sqlx::query("INSERT INTO uploads (id, user_id, name, size, updated_at) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(user.id)
        .bind(clean_name(&start.name))
        .bind(start.size)
        .bind(crate::now())
        .execute(&app.db)
        .await?;
    Ok(state(&app, &id, 0))
}

async fn find(app: &App, user: &User, id: &str) -> Result<Upload, AppError> {
    sqlx::query_as("SELECT * FROM uploads WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user.id)
        .fetch_optional(&app.db)
        .await?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "このアップロードはもうありません"))
}

/// Held while a request works on an upload, so that two never write at once.
struct Busy<'a>(&'a App, String);

impl<'a> Busy<'a> {
    fn claim(app: &'a App, id: &str) -> Result<Self, AppError> {
        let mut busy = app.busy_uploads.lock().unwrap_or_else(|e| e.into_inner());
        if !busy.insert(id.to_string()) {
            return Err(AppError::new(
                StatusCode::CONFLICT,
                "前の送信がまだ終わっていません",
            ));
        }
        Ok(Self(app, id.to_string()))
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut busy = self
            .0
            .busy_uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        busy.remove(&self.1);
    }
}

pub async fn status(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let upload = find(&app, &user, &id).await?;
    Ok(state(&app, &id, upload.received))
}

#[derive(Deserialize)]
pub struct Offset {
    offset: i64,
}

/// `PUT /api/uploads/{id}?offset=N`: the bytes that follow the first N.
/// A chunk that breaks off is thrown away whole; the client sends it again.
pub async fn chunk(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    Path(id): Path<String>,
    Query(Offset { offset }): Query<Offset>,
    body: Body,
) -> Result<Json<Value>, AppError> {
    let _busy = Busy::claim(&app, &id)?;
    let upload = find(&app, &user, &id).await?;
    if offset != upload.received {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "送る位置がずれています",
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .open(app.tmp_path(&id))
        .await?;
    // Leftovers of a broken chunk may lie beyond this point.
    file.set_len(offset as u64).await?;
    file.seek(SeekFrom::Start(offset as u64)).await?;
    let mut received = offset;
    let mut stream = body.into_data_stream();
    while let Some(part) = stream.next().await {
        let part = part.map_err(|_| AppError::bad("途中で通信が切れました"))?;
        received += part.len() as i64;
        if received > upload.size {
            return Err(AppError::bad("申告したサイズより大きいです"));
        }
        file.write_all(&part).await?;
    }
    // Synced now, in small pieces: at the end it could outlast the proxy's timeout.
    file.sync_data().await?;
    sqlx::query("UPDATE uploads SET received = ?, updated_at = ? WHERE id = ?")
        .bind(received)
        .bind(crate::now())
        .bind(&id)
        .execute(&app.db)
        .await?;
    Ok(state(&app, &id, received))
}

pub async fn finish(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let _busy = Busy::claim(&app, &id)?;
    let upload = find(&app, &user, &id).await?;
    if upload.received != upload.size {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "まだ全部届いていません",
        ));
    }
    publish(&app, &user, &app.tmp_path(&id), &upload.name, Some(&id)).await
}

pub async fn cancel(
    State(app): State<App>,
    ApiUser(user): ApiUser,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let _busy = Busy::claim(&app, &id)?;
    find(&app, &user, &id).await?;
    discard(&app, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn discard(app: &App, id: &str) -> Result<(), AppError> {
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(id)
        .execute(&app.db)
        .await?;
    let _ = fs::remove_file(app.tmp_path(id)).await;
    Ok(())
}

/// Drops uploads nobody has touched for a day, and expired sessions.
pub async fn expire(app: &App) -> Result<(), AppError> {
    let now = crate::now();
    let old: Vec<String> = sqlx::query_scalar("SELECT id FROM uploads WHERE updated_at < ?")
        .bind(now - ABANDONED_AFTER)
        .fetch_all(&app.db)
        .await?;
    for id in old {
        if let Ok(_busy) = Busy::claim(app, &id) {
            discard(app, &id).await?;
        }
    }
    sqlx::query("DELETE FROM sessions WHERE expires_at < ?")
        .bind(now)
        .execute(&app.db)
        .await?;
    Ok(())
}

/// At startup: temporary files that no unfinished upload refers to.
pub async fn clean_tmp(app: &App) -> Result<(), AppError> {
    let live: Vec<String> = sqlx::query_scalar("SELECT id FROM uploads")
        .fetch_all(&app.db)
        .await?;
    let mut dir = fs::read_dir(app.config.data_dir.join("tmp")).await?;
    while let Some(entry) = dir.next_entry().await? {
        if !live.iter().any(|id| entry.file_name() == id.as_str()) {
            fs::remove_file(entry.path()).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::clean_name;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("C:\\a\\../b.png"), "b.png");
        assert_eq!(clean_name("a\r\nb.txt"), "ab.txt");
        assert_eq!(clean_name(" / "), "file");
        assert!(clean_name(&format!("{}.jpeg", "あ".repeat(300))).ends_with("あ.jpeg"));
    }
}
