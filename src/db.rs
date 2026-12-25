use std::path::Path;

use sqlx::{
    FromRow, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

#[derive(Clone, Debug, FromRow)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub password_hash: String,
    pub is_admin: bool,
    pub disabled: bool,
    pub quota_bytes: i64,
    pub api_key_hash: Option<Vec<u8>>,
    pub strip_metadata: bool,
    pub embed_enabled: bool,
    pub embed_site: String,
    pub embed_author: String,
    pub embed_title: String,
    pub embed_desc: String,
    pub embed_color: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct File {
    pub id: i64,
    pub slug: String,
    pub user_id: i64,
    pub name: String,
    pub ext: String,
    pub mime: String,
    pub kind: String,
    pub size: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub has_thumb: bool,
    pub delete_hash: Vec<u8>,
    pub views: i64,
    pub created_at: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct Upload {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub size: i64,
    pub received: i64,
}

pub async fn open(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(std::time::Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

/// Bytes a user holds, with unfinished uploads counted at their full size.
pub async fn usage(pool: &SqlitePool, user_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (SELECT COALESCE(SUM(size), 0) FROM files WHERE user_id = ?1)
              + (SELECT COALESCE(SUM(size), 0) FROM uploads WHERE user_id = ?1)",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
}

pub async fn file_by_slug(pool: &SqlitePool, slug: &str) -> Result<Option<File>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM files WHERE slug = ?")
        .bind(slug)
        .fetch_optional(pool)
        .await
}

pub async fn user_by_id(pool: &SqlitePool, id: i64) -> Result<Option<User>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn create_invite(
    pool: &SqlitePool,
    is_admin: bool,
    note: &str,
    days: i64,
) -> Result<String, sqlx::Error> {
    let code = crate::auth::random_hex(20);
    let now = crate::now();
    sqlx::query(
        "INSERT INTO invites (code_hash, is_admin, note, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(crate::auth::hash_token(&code))
    .bind(is_admin)
    .bind(note)
    .bind(now)
    .bind(now + days * 86_400)
    .execute(pool)
    .await?;
    Ok(code)
}
