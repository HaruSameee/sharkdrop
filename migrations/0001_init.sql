CREATE TABLE users (
    id             INTEGER PRIMARY KEY,
    name           TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    password_hash  TEXT    NOT NULL,
    is_admin       INTEGER NOT NULL DEFAULT 0,
    disabled       INTEGER NOT NULL DEFAULT 0,
    quota_bytes    INTEGER NOT NULL,
    api_key_hash   BLOB    UNIQUE,
    strip_metadata INTEGER NOT NULL DEFAULT 1,
    embed_enabled  INTEGER NOT NULL DEFAULT 1,
    embed_site     TEXT    NOT NULL DEFAULT '',
    embed_author   TEXT    NOT NULL DEFAULT '{user}',
    embed_title    TEXT    NOT NULL DEFAULT '{name}',
    embed_desc     TEXT    NOT NULL DEFAULT '{size} ・ {date}',
    embed_color    TEXT    NOT NULL DEFAULT '#f2a7b5',
    created_at     INTEGER NOT NULL
);

CREATE TABLE invites (
    id         INTEGER PRIMARY KEY,
    code_hash  BLOB    NOT NULL UNIQUE,
    is_admin   INTEGER NOT NULL DEFAULT 0,
    note       TEXT    NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_by    INTEGER REFERENCES users(id),
    used_at    INTEGER
);

CREATE TABLE sessions (
    token_hash BLOB    PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);

CREATE TABLE files (
    id          INTEGER PRIMARY KEY,
    slug        TEXT    NOT NULL UNIQUE,
    user_id     INTEGER NOT NULL REFERENCES users(id),
    name        TEXT    NOT NULL,
    ext         TEXT    NOT NULL,
    mime        TEXT    NOT NULL,
    kind        TEXT    NOT NULL,
    size        INTEGER NOT NULL,
    width       INTEGER,
    height      INTEGER,
    has_thumb   INTEGER NOT NULL DEFAULT 0,
    delete_hash BLOB    NOT NULL,
    views       INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
CREATE INDEX files_by_user ON files (user_id, id DESC);

-- 分割アップロードの途中経過
CREATE TABLE uploads (
    id         TEXT    PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    size       INTEGER NOT NULL,
    received   INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);
CREATE INDEX uploads_by_user ON uploads (user_id);
