PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS api_keys (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT    NOT NULL,
    key_hash     TEXT    NOT NULL UNIQUE,
    key_prefix   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER,
    revoked_at   INTEGER
);

CREATE TABLE IF NOT EXISTS files (
    id                TEXT    PRIMARY KEY,
    sha256            TEXT    NOT NULL,
    mime              TEXT    NOT NULL,
    size_bytes        INTEGER NOT NULL,
    original_name     TEXT,
    width             INTEGER,
    height            INTEGER,
    created_at        INTEGER NOT NULL,
    expires_at        INTEGER,
    delete_token_hash TEXT    NOT NULL,
    uploader_kind     TEXT    NOT NULL,
    uploader_ref      TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_files_sha      ON files (sha256);
CREATE INDEX IF NOT EXISTS idx_files_expires  ON files (expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_files_uploader ON files (uploader_kind, uploader_ref, sha256);
