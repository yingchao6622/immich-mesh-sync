PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA temp_store = MEMORY;

CREATE TABLE IF NOT EXISTS assets (
    immich_asset_id     TEXT PRIMARY KEY,
    raw_sha1            TEXT NOT NULL,
    media_type          TEXT NOT NULL,
    mime_type           TEXT NOT NULL,
    original_filename   TEXT NOT NULL,
    file_size           INTEGER NOT NULL,
    canonical_taken_at  INTEGER NOT NULL,
    tz_offset_seconds   INTEGER NOT NULL DEFAULT 28800,
    tz_offset_explicit  INTEGER,
    exif_status         TEXT NOT NULL DEFAULT 'OK',
    global_status       TEXT NOT NULL DEFAULT 'ACTIVE',
    live_photo_video_id TEXT,
    album_name          TEXT,
    updated_at          INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_assets_raw_sha1
    ON assets(raw_sha1);

CREATE INDEX IF NOT EXISTS idx_assets_pull_order
    ON assets(global_status, canonical_taken_at ASC, immich_asset_id ASC);

CREATE INDEX IF NOT EXISTS idx_assets_live_photo_video_id
    ON assets(live_photo_video_id) WHERE live_photo_video_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS hash_aliases (
    sha1            TEXT PRIMARY KEY,
    immich_asset_id TEXT NOT NULL REFERENCES assets(immich_asset_id) ON DELETE CASCADE,
    kind            TEXT NOT NULL,
    created_at      INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_hash_aliases_asset
    ON hash_aliases(immich_asset_id);

CREATE TABLE IF NOT EXISTS device_assets (
    device_id       TEXT NOT NULL,
    local_id        TEXT NOT NULL,
    immich_asset_id TEXT NOT NULL REFERENCES assets(immich_asset_id) ON DELETE CASCADE,
    local_sha1      TEXT NOT NULL,
    file_size       INTEGER NOT NULL,
    modified_at     INTEGER NOT NULL,
    origin          TEXT NOT NULL,
    state           TEXT NOT NULL,
    last_seen_at    INTEGER NOT NULL,
    PRIMARY KEY (device_id, local_id)
);

CREATE INDEX IF NOT EXISTS idx_device_assets_lookup
    ON device_assets(device_id, state, immich_asset_id);

CREATE TABLE IF NOT EXISTS devices (
    device_id          TEXT PRIMARY KEY,
    platform           TEXT NOT NULL,
    device_name        TEXT NOT NULL,
    last_pull_taken_at INTEGER NOT NULL DEFAULT 0,
    last_pull_asset_id TEXT NOT NULL DEFAULT '',
    last_sync_at       INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS coordinator_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS time_fix_history (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_id          TEXT NOT NULL,
    immich_asset_id   TEXT NOT NULL,
    original_filename TEXT NOT NULL,
    old_taken_at      INTEGER NOT NULL,
    old_tz_offset     INTEGER NOT NULL,
    old_tz_explicit   INTEGER,
    old_exif_status   TEXT NOT NULL,
    new_taken_at      INTEGER NOT NULL,
    new_tz_offset     INTEGER NOT NULL,
    rule_note         TEXT NOT NULL,
    reverted_at       INTEGER,
    created_at        INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_time_fix_history_batch
    ON time_fix_history(batch_id);



CREATE INDEX IF NOT EXISTS idx_time_fix_asset_history ON time_fix_history(immich_asset_id, id) WHERE reverted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_assets_retention_check ON assets(immich_asset_id)
    WHERE global_status IN ('ARCHIVED_RETENTION','TRASHED');

CREATE TABLE IF NOT EXISTS dedup_history (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    scan_id         TEXT NOT NULL,
    group_id        TEXT NOT NULL,
    keep_id         TEXT NOT NULL,
    targets         TEXT NOT NULL,
    state           TEXT NOT NULL,
    trashed_count   INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    UNIQUE(scan_id, group_id)
);

CREATE TABLE IF NOT EXISTS ignored_dedup_groups (
    group_id TEXT PRIMARY KEY,
    ignored_at INTEGER NOT NULL
);

-- Keep private recovery data separate from shareable diagnostics.
CREATE TABLE IF NOT EXISTS dedup_receipts (
    history_id INTEGER PRIMARY KEY REFERENCES dedup_history(id),
    task_id INTEGER NOT NULL,
    albums_before TEXT NOT NULL,
    acknowledged INTEGER NOT NULL DEFAULT 0,
    submitted INTEGER NOT NULL DEFAULT 0,
    failure_stage TEXT,
    CHECK(acknowledged >= 0 AND acknowledged <= submitted)
);
CREATE INDEX IF NOT EXISTS dedup_receipts_task ON dedup_receipts(task_id, history_id);

CREATE TABLE IF NOT EXISTS dedup_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    total INTEGER NOT NULL,
    done INTEGER NOT NULL,
    blocked INTEGER NOT NULL
);
