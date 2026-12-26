use rusqlite::{Connection, TransactionBehavior};

use crate::error::StoreError;

pub const CURRENT_SCHEMA_VERSION: i64 = 6;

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

const V2_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bridge_inbox (
    id              TEXT PRIMARY KEY,
    source_url      TEXT NOT NULL,
    base_url        TEXT,
    page_url        TEXT,
    title           TEXT NOT NULL,
    headers_json    TEXT NOT NULL DEFAULT '[]',
    manifest_body   TEXT,
    is_drm          INTEGER NOT NULL DEFAULT 0 CHECK (is_drm IN (0, 1)),
    drm_reason      TEXT,
    action          TEXT NOT NULL CHECK (action IN ('preview', 'download')),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'consumed')),
    created_at      INTEGER NOT NULL,
    consumed_at     INTEGER
);

CREATE INDEX IF NOT EXISTS idx_bridge_inbox_status_created
    ON bridge_inbox(status, created_at ASC);
"#;

const V3_MIGRATION_SQL: &str = r#"
ALTER TABLE job_streams RENAME COLUMN stream_url TO base_url;
ALTER TABLE job_streams ADD COLUMN request_origin TEXT NOT NULL DEFAULT '';
UPDATE job_streams SET request_origin = base_url WHERE request_origin = '';
"#;

const V4_MIGRATION_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_job_streams_job_id ON job_streams(job_id);
CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_segments_pending_seq ON segments(stream_id, seq_index) WHERE state != 'done';
"#;

const V5_MIGRATION_SQL: &str = r#"
ALTER TABLE jobs ADD COLUMN selection_json TEXT;
"#;

const V6_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bridge_inbox (
    id              TEXT PRIMARY KEY,
    source_url      TEXT NOT NULL,
    base_url        TEXT,
    page_url        TEXT,
    title           TEXT NOT NULL,
    headers_json    TEXT NOT NULL DEFAULT '[]',
    manifest_body   TEXT,
    is_drm          INTEGER NOT NULL DEFAULT 0 CHECK (is_drm IN (0, 1)),
    drm_reason      TEXT,
    action          TEXT NOT NULL CHECK (action IN ('preview', 'download')),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'consumed')),
    created_at      INTEGER NOT NULL,
    consumed_at     INTEGER
);
ALTER TABLE bridge_inbox ADD COLUMN subtitles_json TEXT NOT NULL DEFAULT '[]';
"#;

pub fn configure_and_migrate(conn: &mut Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;

    let version: i64 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(StoreError::InvalidData(format!(
            "database schema version {version} is newer than supported version {CURRENT_SCHEMA_VERSION}"
        )));
    }
    if version < 1 {
        apply_migration(conn, V1_MIGRATION_SQL, 1)?;
    }
    if version < 2 {
        apply_migration(conn, V2_MIGRATION_SQL, 2)?;
    }
    if version < 3 {
        apply_migration(conn, V3_MIGRATION_SQL, 3)?;
    }
    if version < 4 {
        apply_migration(conn, V4_MIGRATION_SQL, 4)?;
    }
    if version < 5 {
        apply_migration(conn, V5_MIGRATION_SQL, 5)?;
    }
    if version < 6 {
        apply_migration(conn, V6_MIGRATION_SQL, CURRENT_SCHEMA_VERSION)?;
    }
    Ok(())
}

fn apply_migration(
    conn: &mut Connection,
    sql: &str,
    target_version: i64,
) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: i64 = tx.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if current >= target_version {
        return Ok(());
    }
    tx.execute_batch(sql)?;
    tx.execute_batch(&format!("PRAGMA user_version = {target_version};"))?;
    tx.commit()?;
    Ok(())
}
