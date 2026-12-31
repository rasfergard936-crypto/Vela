use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, TransactionBehavior};

use crate::error::StoreError;

// Append only. The one-based position is the version committed by each step.
const MIGRATIONS: &[&str] = &[
    V1_MIGRATION_SQL,
    V2_MIGRATION_SQL,
    V3_MIGRATION_SQL,
    V4_MIGRATION_SQL,
    V5_MIGRATION_SQL,
    V6_MIGRATION_SQL,
    V7_MIGRATION_SQL,
    V8_MIGRATION_SQL,
    V9_MIGRATION_SQL,
];
pub const CURRENT_SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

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

const V7_MIGRATION_SQL: &str = r#"
ALTER TABLE jobs ADD COLUMN delivery_warning TEXT;
CREATE TABLE pending_deliveries (
    job_id TEXT PRIMARY KEY NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    staged_path TEXT NOT NULL,
    target_path TEXT NOT NULL,
    verified_bytes INTEGER NOT NULL CHECK (verified_bytes > 0),
    fingerprint TEXT NOT NULL,
    warning TEXT
);
"#;

const V8_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS job_streams (
    id              TEXT PRIMARY KEY,
    job_id          TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('video', 'audio', 'subtitle')),
    base_url        TEXT NOT NULL,
    request_origin  TEXT NOT NULL DEFAULT '',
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
ALTER TABLE segments ADD COLUMN sha256_hex TEXT;
ALTER TABLE segments ADD COLUMN duration_secs REAL;
ALTER TABLE segments ADD COLUMN discontinuity INTEGER NOT NULL DEFAULT 0;
"#;

const V9_MIGRATION_SQL: &str = r#"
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
    consumed_at     INTEGER,
    subtitles_json  TEXT NOT NULL DEFAULT '[]'
);
ALTER TABLE bridge_inbox ADD COLUMN request_id TEXT;
ALTER TABLE bridge_inbox ADD COLUMN payload_hash TEXT;
ALTER TABLE bridge_inbox ADD COLUMN claim_token TEXT;
ALTER TABLE bridge_inbox ADD COLUMN claim_expires_at INTEGER;
ALTER TABLE bridge_inbox ADD COLUMN result_kind TEXT;
ALTER TABLE bridge_inbox ADD COLUMN job_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_bridge_inbox_request_id
    ON bridge_inbox(request_id) WHERE request_id IS NOT NULL;
ALTER TABLE jobs ADD COLUMN bridge_inbox_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_jobs_bridge_inbox_id
    ON jobs(bridge_inbox_id) WHERE bridge_inbox_id IS NOT NULL;
"#;

pub fn configure_and_migrate(conn: &mut Connection) -> Result<(), StoreError> {
    configure_with_migrations(conn, MIGRATIONS)
}

fn configure_with_migrations(conn: &mut Connection, steps: &[&str]) -> Result<(), StoreError> {
    conn.busy_timeout(LOCK_TIMEOUT)?;
    let supported = steps.len() as i64;
    let version = checked_version(conn, supported)?;
    enable_wal(conn)?;
    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;

    for (index, sql) in steps.iter().enumerate().skip(version as usize) {
        let target = index as i64 + 1;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The other process may have migrated the database while we waited for the lock.
        if checked_version(&tx, supported)? >= target {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()?;
    }
    Ok(())
}

fn checked_version(conn: &Connection, supported: i64) -> Result<i64, StoreError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > supported {
        return Err(StoreError::InvalidData(format!(
            "database schema version {version} is newer than supported version {supported}"
        )));
    }
    if version < 0 {
        return Err(StoreError::InvalidData(format!(
            "invalid database schema version {version}"
        )));
    }
    Ok(version)
}

fn enable_wal(conn: &Connection) -> rusqlite::Result<()> {
    // Two first opens can race to upgrade a read lock. SQLite may return BUSY
    // without invoking its busy handler. Retry only this pragma within the same budget.
    let deadline = Instant::now() + LOCK_TIMEOUT;
    let mut delay = Duration::from_millis(5);
    while let Err(err) = conn.execute_batch("PRAGMA journal_mode = WAL;") {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if err.sqlite_error_code() != Some(ErrorCode::DatabaseBusy) || remaining <= delay {
            return Err(err);
        }
        std::thread::sleep(delay);
        conn.busy_timeout(deadline.saturating_duration_since(Instant::now()))?;
        delay = (delay * 2).min(Duration::from_millis(100));
    }
    conn.busy_timeout(LOCK_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_legacy_schema(conn: &Connection, start: usize) -> rusqlite::Result<()> {
        for sql in &MIGRATIONS[..start] {
            conn.execute_batch(sql)?;
        }
        conn.pragma_update(None, "user_version", start as i64)?;
        if start >= 1 {
            conn.execute_batch(
                "INSERT INTO jobs (id, source_url, title, output_dir, format_profile,
                    quality_target, engine_kind, state, created_at, updated_at)
                 VALUES ('job', 'https://example.org/v.mp4', 'Eski iş', 'out',
                    'mp4_universal', 'best', 'native_direct', 'paused', 1, 1);",
            )?;
        }
        if start >= 2 {
            conn.execute_batch(
                "INSERT INTO bridge_inbox (id, source_url, title, action, status, created_at)
                 VALUES ('preview', 'https://example.org/v.mp4', 'Önizleme', 'preview', 'pending', 2);",
            )?;
        }
        if start >= 6 {
            conn.execute("UPDATE bridge_inbox SET subtitles_json = ?1", [SUBTITLES])?;
        }
        Ok(())
    }

    const SUBTITLES: &str = r#"[{"url":"https://example.org/tr.vtt","language":"tr"}]"#;

    #[test]
    fn next_step_runs_from_each_previous_schema() -> Result<(), StoreError> {
        let mut steps = MIGRATIONS.to_vec();
        steps.push("CREATE TABLE next_step (job_id TEXT PRIMARY KEY REFERENCES jobs(id));");

        for start in 0..=MIGRATIONS.len() {
            let mut conn = Connection::open_in_memory()?;
            seed_legacy_schema(&conn, start)?;
            configure_with_migrations(&mut conn, &steps)?;
            configure_with_migrations(&mut conn, &steps)?;

            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            assert_eq!(version, CURRENT_SCHEMA_VERSION + 1, "from v{start}");
            conn.prepare("SELECT job_id FROM next_step")?;
            conn.prepare("SELECT job_id, staged_path, target_path, verified_bytes, fingerprint, warning FROM pending_deliveries")?;
            conn.prepare("SELECT delivery_warning FROM jobs")?;
            conn.prepare("SELECT selection_json FROM jobs")?;
            conn.prepare("SELECT base_url, request_origin FROM job_streams")?;
            conn.prepare("SELECT sha256_hex, duration_secs, discontinuity FROM segments")?;
            conn.prepare("SELECT subtitles_json, request_id, payload_hash, claim_token, claim_expires_at, result_kind, job_id FROM bridge_inbox")?;
            conn.prepare("SELECT bridge_inbox_id FROM jobs")?;
            if start >= 1 {
                conn.execute("INSERT INTO next_step VALUES ('job')", [])?;
                let title: String = conn.query_row(
                    "SELECT title FROM jobs WHERE id = 'job' AND state = 'paused'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(title, "Eski iş");
            }
            if start >= 2 {
                let subs: String = conn.query_row(
                    "SELECT subtitles_json FROM bridge_inbox
                     WHERE id = 'preview' AND action = 'preview' AND status = 'pending'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(subs, if start >= 6 { SUBTITLES } else { "[]" });
            }

            let check: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            assert_eq!(check, "ok");
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            assert!(matches!(
                configure_and_migrate(&mut conn),
                Err(StoreError::InvalidData(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn invalid_version_is_rejected_before_creating_tables() -> Result<(), StoreError> {
        for version in [-1, CURRENT_SCHEMA_VERSION + 1] {
            let mut conn = Connection::open_in_memory()?;
            conn.pragma_update(None, "user_version", version)?;
            assert!(matches!(
                configure_and_migrate(&mut conn),
                Err(StoreError::InvalidData(_))
            ));
            let after: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            assert_eq!(after, version);
            assert!(!conn.prepare("SELECT 1 FROM sqlite_schema")?.exists([])?);
        }
        Ok(())
    }

    #[test]
    fn failed_step_rolls_back_schema_data_and_version_before_retry() -> Result<(), StoreError> {
        let mut conn = Connection::open_in_memory()?;
        seed_legacy_schema(&conn, MIGRATIONS.len())?;
        let mut steps = MIGRATIONS.to_vec();
        steps.push(
            "CREATE TABLE next_step (id INTEGER);
             DELETE FROM bridge_inbox;
             INSERT INTO missing_table VALUES (1);",
        );
        assert!(matches!(
            configure_with_migrations(&mut conn, &steps),
            Err(StoreError::Sqlite(_))
        ));
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        let subs: String =
            conn.query_row("SELECT subtitles_json FROM bridge_inbox", [], |r| r.get(0))?;
        assert_eq!(subs, SUBTITLES);

        steps.pop();
        steps.push("CREATE TABLE next_step (id INTEGER);");
        configure_with_migrations(&mut conn, &steps)?;
        conn.prepare("SELECT id FROM next_step")?;
        Ok(())
    }
}
