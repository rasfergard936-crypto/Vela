use rusqlite::Connection;

use crate::error::StoreError;

pub const CURRENT_SCHEMA_VERSION: i64 = 1;

const V1_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS jobs (
    id              TEXT PRIMARY KEY,
    source_url      TEXT NOT NULL,
    title           TEXT NOT NULL,
    thumbnail_url   TEXT,
    output_dir      TEXT NOT NULL,
    output_path     TEXT,
    format_profile  TEXT NOT NULL CHECK (format_profile IN ('mp4_universal', 'mkv_original', 'audio_mp3', 'audio_m4a')),
    quality_target  TEXT NOT NULL,
    engine_kind     TEXT NOT NULL CHECK (engine_kind IN ('native_hls', 'native_dash', 'native_direct', 'ytdlp_fallback')),
    state           TEXT NOT NULL CHECK (state IN (
                        'queued', 'resolving', 'downloading', 'rate_limited',
                        'paused', 'muxing', 'verifying', 'completed', 'failed', 'cancelled'
                    )),
    total_bytes_est INTEGER NOT NULL DEFAULT 0,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    progress_pct    REAL NOT NULL DEFAULT 0.0 CHECK (progress_pct >= 0.0 AND progress_pct <= 100.0),
    duration_sec    REAL,
    error_code      TEXT,
    error_message   TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS job_streams (
    id              TEXT PRIMARY KEY,
    job_id          TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('video', 'audio', 'subtitle')),
    stream_url      TEXT NOT NULL,
    headers_json    TEXT NOT NULL DEFAULT '{}',
    total_segments  INTEGER NOT NULL DEFAULT 0,
    done_segments   INTEGER NOT NULL DEFAULT 0,
    bytes_done      INTEGER NOT NULL DEFAULT 0,
    temp_dir        TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS segments (
    stream_id       TEXT NOT NULL REFERENCES job_streams(id) ON DELETE CASCADE,
    seq_index       INTEGER NOT NULL,
    url             TEXT NOT NULL,
    byte_range      TEXT,
    key_uri         TEXT,
    iv_hex          TEXT,
    expected_bytes  INTEGER,
    actual_bytes    INTEGER NOT NULL DEFAULT 0,
    file_name       TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('pending', 'done', 'failed')),
    retries         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (stream_id, seq_index)
);

CREATE INDEX IF NOT EXISTS idx_segments_pending ON segments(stream_id, state) WHERE state != 'done';
CREATE INDEX IF NOT EXISTS idx_jobs_state_created ON jobs(state, created_at DESC);

CREATE TABLE IF NOT EXISTS settings (
    key             TEXT PRIMARY KEY,
    value_json      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS host_limits (
    host            TEXT NOT NULL,
    stream_kind     TEXT NOT NULL CHECK (stream_kind IN ('video', 'audio')),
    rps_limit       REAL NOT NULL,
    max_concurrent  INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (host, stream_kind)
);
"#;

pub fn configure_and_migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;

    let version: i64 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if version < CURRENT_SCHEMA_VERSION {
        conn.execute_batch(V1_MIGRATION_SQL)?;
        conn.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
    }
    Ok(())
}
