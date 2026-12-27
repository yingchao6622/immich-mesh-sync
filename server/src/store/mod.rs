use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{AppError, AppResult};
use crate::models::{
    AckPulledItem, AssetOrigin, AssetRecord, DeviceAssetRecord, DeviceAssetState, DeviceRecord,
    ExifStatus, GlobalStatus, HashAliasKind, MediaType, Platform, PullAlbumSummary, PullAssetItem,
};

const SCHEMA_SQL: &str = include_str!("schema.sql");

#[derive(Debug, Clone)]
pub struct PresentDeviceAssetRow {
    pub local_id: String,
    pub immich_asset_id: String,
    pub file_size: i64,
    pub modified_at: i64,
    pub original_filename: String,
    pub canonical_taken_at: i64,
    pub global_status: GlobalStatus,
}

pub struct Store {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    reader_rr: AtomicUsize,
    assets_generation: AtomicU64,
}

impl Store {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer = Connection::open(path)?;
        writer.busy_timeout(std::time::Duration::from_secs(5))?;
        writer.execute_batch(SCHEMA_SQL)?;
        Self::ensure_migrations(&writer)?;
        // The coordinator owns this database. Never replay an interrupted remote delete.
        writer.execute(
            "UPDATE dedup_history SET state='needs_review' WHERE state='running'",
            [],
        )?;

        // Open readers only after WAL initialization and migrations have committed.
        let mut readers = Vec::with_capacity(2);
        for _ in 0..2 {
            let reader = Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            reader.busy_timeout(std::time::Duration::from_secs(5))?;
            reader.execute_batch("PRAGMA temp_store = MEMORY; PRAGMA query_only = ON;")?;
            readers.push(Mutex::new(reader));
        }

        Ok(Self {
            writer: Mutex::new(writer),
            readers,
            reader_rr: AtomicUsize::new(0),
            assets_generation: AtomicU64::new(1),
        })
    }

    pub fn open_in_memory() -> AppResult<Self> {
        let writer = Connection::open_in_memory()?;
        writer.execute_batch(SCHEMA_SQL)?;
        Self::ensure_migrations(&writer)?;
        Ok(Self {
            writer: Mutex::new(writer),
            readers: Vec::new(),
            reader_rr: AtomicUsize::new(0),
            assets_generation: AtomicU64::new(1),
        })
    }

    fn ensure_migrations(conn: &Connection) -> AppResult<()> {
        let mut stmt = conn.prepare("PRAGMA table_info(assets)")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        if !cols.iter().any(|c| c == "album_name") {
            conn.execute("ALTER TABLE assets ADD COLUMN album_name TEXT", [])?;
        }
        if !cols.iter().any(|c| c == "tz_offset_explicit") {
            conn.execute("ALTER TABLE assets ADD COLUMN tz_offset_explicit INTEGER", [])?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_assets_live_photo_video_id ON assets(live_photo_video_id) WHERE live_photo_video_id IS NOT NULL",
            [],
        )?;
        conn.execute_batch(
            r#"
            CREATE INDEX IF NOT EXISTS idx_hash_aliases_asset_kind_sha1
                ON hash_aliases(immich_asset_id, kind, sha1);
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
            "#,
        )?;
        Ok(())
    }

    fn lock_write(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.writer
            .lock()
            .map_err(|_| AppError::Internal("sqlite writer mutex poisoned".to_string()))
    }

    fn lock_read(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        if self.readers.is_empty() {
            return self.lock_write();
        }
        let count = self.readers.len();
        let start = self.reader_rr.fetch_add(1, Ordering::Relaxed) % count;
        for offset in 0..count {
            let index = (start + offset) % count;
            if let Ok(guard) = self.readers[index].try_lock() {
                return Ok(guard);
            }
        }
        self.readers[start]
            .lock()
            .map_err(|_| AppError::Internal("sqlite reader mutex poisoned".to_string()))
    }

    pub fn assets_generation(&self) -> u64 {
        self.assets_generation.load(Ordering::Acquire)
    }

    fn bump_assets_generation(&self) {
        self.assets_generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn count_assets(&self) -> AppResult<i64> {
        let conn = self.lock_read()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM assets", [], |r| r.get(0))?;
        Ok(count)
    }

    pub fn register_device(
        &self,
        device_id: &str,
        platform: Platform,
        device_name: &str,
    ) -> AppResult<DeviceRecord> {
        let conn = self.lock_write()?;
        let now = Utc::now().timestamp();
        conn.execute(
            r#"
            INSERT INTO devices (device_id, platform, device_name, last_pull_taken_at, last_pull_asset_id, last_sync_at)
            VALUES (?1, ?2, ?3, 0, '', ?4)
            ON CONFLICT(device_id) DO UPDATE SET
                platform = excluded.platform,
                device_name = excluded.device_name
            "#,
            params![device_id, platform.as_str(), device_name, now],
        )?;
        Self::get_device_locked(&conn, device_id)?
            .ok_or_else(|| AppError::Internal("device missing after upsert".to_string()))
    }

    pub fn get_device(&self, device_id: &str) -> AppResult<Option<DeviceRecord>> {
        let conn = self.lock_read()?;
        Self::get_device_locked(&conn, device_id)
    }

    fn get_device_locked(conn: &Connection, device_id: &str) -> AppResult<Option<DeviceRecord>> {
        let row = conn
            .query_row(
                r#"
                SELECT device_id, platform, device_name, last_pull_taken_at, last_pull_asset_id, last_sync_at
                FROM devices WHERE device_id = ?1
                "#,
                params![device_id],
                |r| {
                    let platform_str: String = r.get(1)?;
                    Ok(DeviceRecord {
                        device_id: r.get(0)?,
                        platform: Platform::from_db(&platform_str),
                        device_name: r.get(2)?,
                        last_pull_taken_at: r.get(3)?,
                        last_pull_asset_id: r.get(4)?,
                        last_sync_at: r.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn touch_device_sync(&self, device_id: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        let now = Utc::now().timestamp();
        conn.execute(
            "UPDATE devices SET last_sync_at = ?1 WHERE device_id = ?2",
            params![now, device_id],
        )?;
        Ok(())
    }

    /// Removes a device record and all its per-device local mappings without touching `assets`
    /// or Immich. Returns `(removed_device_rows, removed_device_asset_rows)`.
    pub fn delete_device(&self, device_id: &str) -> AppResult<(usize, usize)> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let removed_links = tx.execute(
            "DELETE FROM device_assets WHERE device_id = ?1",
            params![device_id],
        )?;
        let removed_dev = tx.execute(
            "DELETE FROM devices WHERE device_id = ?1",
            params![device_id],
        )?;
        tx.commit()?;
        Ok((removed_dev, removed_links))
    }

    pub fn get_meta(&self, key: &str) -> AppResult<Option<String>> {
        let conn = self.lock_read()?;
        let val = conn
            .query_row(
                "SELECT value FROM coordinator_meta WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute(
            r#"
            INSERT INTO coordinator_meta (key, value) VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
            params![key, value],
        )?;
        Ok(())
    }

    pub fn upsert_asset(&self, asset: &AssetRecord) -> AppResult<()> {
        self.upsert_assets_batch(std::slice::from_ref(asset))?;
        Ok(())
    }

    pub fn upsert_assets_batch(&self, assets: &[AssetRecord]) -> AppResult<usize> {
        let (imported, _) = self.upsert_assets_batch_inner(assets, false, None)?;
        Ok(imported)
    }

    /// Authoritative full-library sync from Immich: overwrites album assignments and marks any
    /// previously tracked asset missing from Immich (e.g., merged duplicates or emptied trash)
    /// as `DELETED_PERMANENT` so devices never hit 404 when pulling.
    pub fn upsert_assets_batch_authoritative(
        &self,
        assets: &[AssetRecord],
        sync_ts: i64,
    ) -> AppResult<(usize, usize)> {
        self.upsert_assets_batch_inner(assets, true, Some(sync_ts))
    }

    // A missing search result is not proof that Immich permanently deleted a file.
    // Stop before issuing an unbounded number of individual remote checks.
    pub(crate) fn missing_before_import(
        &self,
        records: &[AssetRecord],
        cutoff: i64,
    ) -> AppResult<Vec<String>> {
        let incoming: std::collections::HashSet<_> =
            records.iter().map(|r| r.immich_asset_id.as_str()).collect();
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            "SELECT immich_asset_id FROM assets WHERE updated_at < ?1
             AND global_status IN ('ACTIVE','ARCHIVED_RETENTION')",
        )?;
        let mut missing = Vec::new();
        let mut rows = stmt.query([cutoff])?;
        while let Some(row) = rows.next()? {
            let id = row
                .get_ref(0)?
                .as_str()
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if !incoming.contains(id) {
                missing.push(id.to_owned());
                if missing.len() > 50 {
                    return Err(AppError::Conflict(
                        "远端清单缺失超过 50 项，已停止对账".into(),
                    ));
                }
            }
        }
        Ok(missing)
    }

    pub(crate) fn upsert_assets_batch_inner(
        &self,
        assets: &[AssetRecord],
        overwrite_album: bool,
        prune_before_ts: Option<i64>,
    ) -> AppResult<(usize, usize)> {
        if assets.is_empty() {
            return Ok((0, 0));
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        {
            let album_update_expr = if overwrite_album {
                "excluded.album_name"
            } else if prune_before_ts.is_some() {
                "COALESCE(assets.album_name, excluded.album_name)"
            } else {
                "COALESCE(excluded.album_name, assets.album_name)"
            };
            let sql = format!(
                r#"
                INSERT INTO assets (
                    immich_asset_id, raw_sha1, media_type, mime_type, original_filename,
                    file_size, canonical_taken_at, tz_offset_seconds, tz_offset_explicit, exif_status,
                    global_status, live_photo_video_id, album_name, updated_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                ON CONFLICT(immich_asset_id) DO UPDATE SET
                    raw_sha1 = CASE WHEN excluded.raw_sha1 != '' THEN excluded.raw_sha1 ELSE assets.raw_sha1 END,
                    media_type = excluded.media_type,
                    mime_type = CASE WHEN excluded.mime_type != '' THEN excluded.mime_type ELSE assets.mime_type END,
                    original_filename = CASE WHEN excluded.original_filename != '' THEN excluded.original_filename ELSE assets.original_filename END,
                    file_size = CASE WHEN excluded.file_size > 0 THEN excluded.file_size ELSE assets.file_size END,
                    canonical_taken_at = excluded.canonical_taken_at,
                    tz_offset_seconds = COALESCE(excluded.tz_offset_explicit, assets.tz_offset_explicit, excluded.tz_offset_seconds),
                    tz_offset_explicit = COALESCE(excluded.tz_offset_explicit, assets.tz_offset_explicit),
                    exif_status = excluded.exif_status,
                    global_status = excluded.global_status,
                    live_photo_video_id = COALESCE(excluded.live_photo_video_id, assets.live_photo_video_id),
                    album_name = {album_update_expr},
                    updated_at = excluded.updated_at
                "#
            );
            let mut stmt_asset = tx.prepare(&sql)?;
            let mut stmt_alias = tx.prepare(
                r#"
                INSERT OR IGNORE INTO hash_aliases (sha1, immich_asset_id, kind, created_at)
                VALUES (?1, ?2, ?3, ?4)
                "#,
            )?;

            for asset in assets {
                let sha_lower = asset.raw_sha1.to_lowercase();
                let fallback_tz = asset.tz_offset_seconds.unwrap_or(28800);
                stmt_asset.execute(params![
                    asset.immich_asset_id,
                    sha_lower,
                    asset.media_type.as_str(),
                    asset.mime_type,
                    asset.original_filename,
                    asset.file_size,
                    asset.canonical_taken_at,
                    fallback_tz,
                    asset.tz_offset_seconds,
                    asset.exif_status.as_str(),
                    asset.global_status.as_str(),
                    asset.live_photo_video_id,
                    asset.album_name,
                    asset.updated_at,
                ])?;

                if !sha_lower.is_empty() {
                    stmt_alias.execute(params![
                        sha_lower,
                        asset.immich_asset_id,
                        HashAliasKind::Raw.as_str(),
                        asset.updated_at,
                    ])?;
                }
            }
        }

        let pruned = if let Some(cutoff_ts) = prune_before_ts {
            let (missing, total): (i64, i64) = tx.query_row(
                "SELECT COUNT(*) FILTER (WHERE updated_at < ?1), COUNT(*) FROM assets WHERE global_status IN ('ACTIVE','ARCHIVED_RETENTION')",
                params![cutoff_ts], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if missing > 50 || (missing > 1 && missing * 20 > total) {
                return Err(AppError::Conflict(format!(
                    "远端清单缺失 {missing}/{total} 项，已回滚对账，请核对图库权限及清单完整性"
                )));
            }
            tx.execute(
                r#"
                UPDATE assets
                SET global_status = 'DELETED_PERMANENT', updated_at = ?1
                WHERE updated_at < ?1 AND global_status IN ('ACTIVE','ARCHIVED_RETENTION')
                "#,
                params![cutoff_ts],
            )?
        } else {
            0
        };

        tx.commit()?;
        self.bump_assets_generation();
        Ok((assets.len(), pruned))
    }

    pub fn get_asset(&self, immich_asset_id: &str) -> AppResult<Option<AssetRecord>> {
        let conn = self.lock_read()?;
        let row = conn
            .query_row(
                r#"
                SELECT immich_asset_id, raw_sha1, media_type, mime_type, original_filename,
                       file_size, canonical_taken_at, tz_offset_explicit, exif_status,
                       global_status, live_photo_video_id, album_name, updated_at
                FROM assets WHERE immich_asset_id = ?1
                "#,
                params![immich_asset_id],
                |r| {
                    let media_type: String = r.get(2)?;
                    let exif_status: String = r.get(8)?;
                    let global_status: String = r.get(9)?;
                    Ok(AssetRecord {
                        immich_asset_id: r.get(0)?,
                        raw_sha1: r.get(1)?,
                        media_type: MediaType::from_db(&media_type),
                        mime_type: r.get(3)?,
                        original_filename: r.get(4)?,
                        file_size: r.get(5)?,
                        canonical_taken_at: r.get(6)?,
                        tz_offset_seconds: r.get(7)?,
                        exif_status: ExifStatus::from_db(&exif_status),
                        global_status: GlobalStatus::from_db(&global_status),
                        live_photo_video_id: r.get(10)?,
                        album_name: r.get(11)?,
                        updated_at: r.get(12)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn lookup_asset_by_sha1(&self, sha1: &str) -> AppResult<Option<(String, GlobalStatus)>> {
        let conn = self.lock_read()?;
        let norm = sha1.trim().to_lowercase();
        let row = conn
            .query_row(
                r#"
                SELECT * FROM (
                SELECT a.immich_asset_id, a.global_status
                FROM hash_aliases h
                JOIN assets a ON a.immich_asset_id = h.immich_asset_id
                WHERE h.sha1 = ?1
                UNION
                SELECT immich_asset_id, global_status FROM assets WHERE raw_sha1 = ?1 AND ?1 != ''
                ) ORDER BY CASE global_status WHEN 'ACTIVE' THEN 0 WHEN 'ARCHIVED_RETENTION' THEN 1 ELSE 2 END, immich_asset_id
                LIMIT 1
                "#,
                params![norm],
                |r| {
                    let status_str: String = r.get(1)?;
                    Ok((r.get(0)?, GlobalStatus::from_db(&status_str)))
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn lookup_active_or_archived_by_payload_sha1(
        &self,
        payload_sha1: &str,
    ) -> AppResult<Option<(String, GlobalStatus)>> {
        let conn = self.lock_read()?;
        let clean = payload_sha1.trim().to_lowercase();
        if clean.is_empty() {
            return Ok(None);
        }
        let base_key = format!("payload:{clean}");
        // Secondary slots for duplicate assets with the same pixel payload use `payload:<hex>#<id>`.
        // '#' (ASCII 35) .. '$' (ASCII 36) lets SQLite use a B-tree range scan on the PRIMARY KEY.
        let range_lo = format!("{base_key}#");
        let range_hi = format!("{base_key}$");
        let row = conn
            .query_row(
                r#"
                SELECT a.immich_asset_id, a.global_status
                FROM hash_aliases h
                JOIN assets a ON a.immich_asset_id = h.immich_asset_id
                WHERE (h.sha1 = ?1 OR (h.sha1 >= ?2 AND h.sha1 < ?3))
                  AND a.global_status IN ('ACTIVE','ARCHIVED_RETENTION')
                ORDER BY CASE WHEN a.global_status = 'ACTIVE' THEN 0 ELSE 1 END
                LIMIT 1
                "#,
                params![base_key, range_lo, range_hi],
                |r| {
                    let status_str: String = r.get(1)?;
                    Ok((r.get(0)?, GlobalStatus::from_db(&status_str)))
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Batched read-only lookup for `check_hashes`: checks `(raw_sha1, payload_sha1)` pairs under a
    /// single read connection + prepared statements so 200-item chunks avoid 200 lock acquisitions.
    pub fn lookup_assets_by_hashes_batch(
        &self,
        queries: &[(String, Option<String>)],
    ) -> AppResult<Vec<Option<(String, GlobalStatus)>>> {
        if queries.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_read()?;
        let tx = conn.unchecked_transaction()?;
        let mut raw_stmt = tx.prepare(
            r#"
            SELECT * FROM (
            SELECT a.immich_asset_id, a.global_status
            FROM hash_aliases h
            JOIN assets a ON a.immich_asset_id = h.immich_asset_id
            WHERE h.sha1 = ?1
            UNION
            SELECT immich_asset_id, global_status FROM assets WHERE raw_sha1 = ?1 AND ?1 != ''
            ) ORDER BY CASE global_status WHEN 'ACTIVE' THEN 0 WHEN 'ARCHIVED_RETENTION' THEN 1 ELSE 2 END, immich_asset_id
            LIMIT 1
            "#,
        )?;
        let mut pay_stmt = tx.prepare(
            r#"
            SELECT a.immich_asset_id, a.global_status
            FROM hash_aliases h
            JOIN assets a ON a.immich_asset_id = h.immich_asset_id
            WHERE (h.sha1 = ?1 OR (h.sha1 >= ?2 AND h.sha1 < ?3))
              AND a.global_status IN ('ACTIVE','ARCHIVED_RETENTION')
            ORDER BY CASE WHEN a.global_status = 'ACTIVE' THEN 0 ELSE 1 END
            LIMIT 1
            "#,
        )?;

        let mut out = Vec::with_capacity(queries.len());
        for (sha1, payload_sha1) in queries {
            let norm = sha1.trim().to_lowercase();
            let raw_hit = raw_stmt
                .query_row(params![norm], |r| {
                    let status_str: String = r.get(1)?;
                    Ok((r.get::<_, String>(0)?, GlobalStatus::from_db(&status_str)))
                })
                .optional()?;

            if let Some((aid, gs)) = raw_hit
                && matches!(gs, GlobalStatus::Active | GlobalStatus::ArchivedRetention)
            {
                out.push(Some((aid, gs)));
                continue;
            }

            let mut pay_hit = None;
            if let Some(psha) = payload_sha1.as_deref() {
                let clean = psha.trim().to_lowercase();
                if !clean.is_empty() {
                    let base_key = format!("payload:{clean}");
                    let range_lo = format!("{base_key}#");
                    let range_hi = format!("{base_key}$");
                    pay_hit = pay_stmt
                        .query_row(params![base_key, range_lo, range_hi], |r| {
                            let status_str: String = r.get(1)?;
                            Ok((r.get::<_, String>(0)?, GlobalStatus::from_db(&status_str)))
                        })
                        .optional()?;
                }
            }
            out.push(pay_hit);
        }
        Ok(out)
    }

    pub fn get_assets_batch(
        &self,
        ids: &[String],
    ) -> AppResult<std::collections::HashMap<String, AssetRecord>> {
        let mut map = std::collections::HashMap::with_capacity(ids.len());
        if ids.is_empty() {
            return Ok(map);
        }
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            "SELECT immich_asset_id, raw_sha1, media_type, mime_type, original_filename,
                    file_size, canonical_taken_at, tz_offset_seconds, exif_status,
                    global_status, live_photo_video_id, album_name, updated_at
             FROM assets WHERE immich_asset_id = ?1",
        )?;
        for id in ids {
            if map.contains_key(id) {
                continue;
            }
            if let Some(rec) = stmt
                .query_row(params![id], |r| {
                    let mt: String = r.get(2)?;
                    let es: String = r.get(8)?;
                    let gs: String = r.get(9)?;
                    Ok(AssetRecord {
                        immich_asset_id: r.get(0)?,
                        raw_sha1: r.get(1)?,
                        media_type: MediaType::from_db(&mt),
                        mime_type: r.get(3)?,
                        original_filename: r.get(4)?,
                        file_size: r.get(5)?,
                        canonical_taken_at: r.get(6)?,
                        tz_offset_seconds: r.get(7)?,
                        exif_status: ExifStatus::from_db(&es),
                        global_status: GlobalStatus::from_db(&gs),
                        live_photo_video_id: r.get(10)?,
                        album_name: r.get(11)?,
                        updated_at: r.get(12)?,
                    })
                })
                .optional()?
            {
                map.insert(id.clone(), rec);
            }
        }
        Ok(map)
    }

    pub fn upsert_hash_alias(
        &self,
        sha1: &str,
        immich_asset_id: &str,
        kind: HashAliasKind,
        now: i64,
    ) -> AppResult<()> {
        let conn = self.lock_write()?;
        let norm = sha1.trim().to_lowercase();
        if norm.is_empty() {
            return Ok(());
        }
        if kind == HashAliasKind::ImagePayload {
            let base_key = if norm.starts_with("payload:") {
                norm
            } else {
                format!("payload:{norm}")
            };
            let existing: Option<(String, String)> = conn
                .query_row(
                    r#"
                    SELECT h.immich_asset_id, a.global_status
                    FROM hash_aliases h
                    JOIN assets a ON a.immich_asset_id = h.immich_asset_id
                    WHERE h.sha1 = ?1
                    "#,
                    params![base_key],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;

            let slot_key = match existing {
                None => base_key,
                Some((ref eid, _)) if eid == immich_asset_id => base_key,
                Some((_, ref gs)) if gs == "DELETED_PERMANENT" || gs == "TRASHED" => base_key,
                Some(_) => format!("{base_key}#{immich_asset_id}"),
            };

            conn.execute(
                r#"
                INSERT OR REPLACE INTO hash_aliases (sha1, immich_asset_id, kind, created_at)
                VALUES (?1, ?2, ?3, ?4)
                "#,
                params![slot_key, immich_asset_id, kind.as_str(), now],
            )?;
        } else {
            conn.execute(
                r#"
                INSERT OR IGNORE INTO hash_aliases (sha1, immich_asset_id, kind, created_at)
                VALUES (?1, ?2, ?3, ?4)
                "#,
                params![norm, immich_asset_id, kind.as_str(), now],
            )?;
        }
        Ok(())
    }

    /// Marks an asset whose filename/MIME looked like JPEG/PNG but whose bytes could not yield
    /// a payload hash (e.g. a HEIC disguised with `.jpg`) so incremental index runs skip it.
    pub fn mark_payload_skipped(&self, immich_asset_id: &str, now: i64) -> AppResult<()> {
        let conn = self.lock_write()?;
        let key = format!("payload_skip:{immich_asset_id}");
        conn.execute(
            r#"
            INSERT OR REPLACE INTO hash_aliases (sha1, immich_asset_id, kind, created_at)
            VALUES (?1, ?2, 'IMAGE_PAYLOAD_SKIP', ?3)
            "#,
            params![key, immich_asset_id, now],
        )?;
        Ok(())
    }

    pub fn upsert_device_asset(&self, rec: &DeviceAssetRecord) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute(
            r#"
            INSERT INTO device_assets (
                device_id, local_id, immich_asset_id, local_sha1,
                file_size, modified_at, origin, state, last_seen_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(device_id, local_id) DO UPDATE SET
                immich_asset_id = excluded.immich_asset_id,
                local_sha1 = excluded.local_sha1,
                file_size = excluded.file_size,
                modified_at = excluded.modified_at,
                origin = excluded.origin,
                state = excluded.state,
                last_seen_at = excluded.last_seen_at
            "#,
            params![
                rec.device_id,
                rec.local_id,
                rec.immich_asset_id,
                rec.local_sha1.to_lowercase(),
                rec.file_size,
                rec.modified_at,
                rec.origin.as_str(),
                rec.state.as_str(),
                rec.last_seen_at,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_device_assets_batch(&self, recs: &[DeviceAssetRecord]) -> AppResult<()> {
        if recs.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                r#"
                INSERT INTO device_assets (
                    device_id, local_id, immich_asset_id, local_sha1,
                    file_size, modified_at, origin, state, last_seen_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(device_id, local_id) DO UPDATE SET
                    immich_asset_id = excluded.immich_asset_id,
                    local_sha1 = excluded.local_sha1,
                    file_size = excluded.file_size,
                    modified_at = excluded.modified_at,
                    origin = excluded.origin,
                    state = excluded.state,
                    last_seen_at = excluded.last_seen_at
                "#,
            )?;
            for rec in recs {
                stmt.execute(params![
                    rec.device_id,
                    rec.local_id,
                    rec.immich_asset_id,
                    rec.local_sha1.to_lowercase(),
                    rec.file_size,
                    rec.modified_at,
                    rec.origin.as_str(),
                    rec.state.as_str(),
                    rec.last_seen_at,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_device_present_assets(
        &self,
        device_id: &str,
    ) -> AppResult<Vec<PresentDeviceAssetRow>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT da.local_id, da.immich_asset_id, da.file_size, da.modified_at,
                   a.original_filename, a.canonical_taken_at, a.global_status
            FROM device_assets da
            JOIN assets a ON a.immich_asset_id = da.immich_asset_id
            WHERE da.device_id = ?1 AND da.state = 'PRESENT'
            "#,
        )?;
        let rows = stmt
            .query_map(params![device_id], |r| {
                let status_str: String = r.get(6)?;
                Ok(PresentDeviceAssetRow {
                    local_id: r.get(0)?,
                    immich_asset_id: r.get(1)?,
                    file_size: r.get(2)?,
                    modified_at: r.get(3)?,
                    original_filename: r.get(4)?,
                    canonical_taken_at: r.get(5)?,
                    global_status: GlobalStatus::from_db(&status_str),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn resolve_device_local_ids_to_assets(
        &self,
        device_id: &str,
        local_ids: &[String],
    ) -> AppResult<Vec<(String, String)>> {
        let conn = self.lock_read()?;
        let mut out = Vec::with_capacity(local_ids.len());
        let mut stmt = conn.prepare(
            r#"
            SELECT local_id, immich_asset_id
            FROM device_assets
            WHERE device_id = ?1 AND local_id = ?2 AND state = 'PRESENT'
            "#,
        )?;
        for lid in local_ids {
            if let Some(pair) = stmt
                .query_row(params![device_id, lid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?
            {
                out.push(pair);
            }
        }
        Ok(out)
    }

    pub fn mark_confirmed_deletes(
        &self,
        device_id: &str,
        pairs: &[(String, String)],
    ) -> AppResult<usize> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();
        for (local_id, immich_asset_id) in pairs {
            let updated = tx.execute(
                r#"
                UPDATE device_assets
                SET state = 'REMOVED_BY_USER', last_seen_at = ?1
                WHERE device_id = ?2 AND local_id = ?3 AND immich_asset_id = ?4 AND state = 'PRESENT'
                "#,
                params![now, device_id, local_id, immich_asset_id],
            )?;
            if updated != 1 {
                return Err(AppError::Conflict("设备映射已改变，需重新对账".into()));
            }
            tx.execute(
                r#"
                UPDATE assets
                SET global_status = 'ARCHIVED_RETENTION', updated_at = ?1
                WHERE immich_asset_id = ?2 AND global_status = 'ACTIVE'
                "#,
                params![now, immich_asset_id],
            )?;
        }
        tx.commit()?;
        if !pairs.is_empty() {
            self.bump_assets_generation();
        }
        Ok(pairs.len())
    }

    pub fn mark_cleaned_local_ids(
        &self,
        device_id: &str,
        local_ids: &[String],
    ) -> AppResult<usize> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();
        let mut changed = 0usize;
        for lid in local_ids {
            changed += tx.execute(
                r#"
                UPDATE device_assets
                SET state = 'CLEANED_RETENTION', last_seen_at = ?1
                WHERE device_id = ?2 AND local_id = ?3
                "#,
                params![now, device_id, lid],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn ignored_dedup_groups(&self) -> AppResult<std::collections::HashSet<String>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare("SELECT group_id FROM ignored_dedup_groups")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_dedup_ignored(&self, id: &str, ignored: bool) -> AppResult<()> {
        let conn = self.lock_write()?;
        if ignored {
            conn.execute(
                "INSERT OR IGNORE INTO ignored_dedup_groups VALUES (?1, ?2)",
                params![id, Utc::now().timestamp()],
            )?;
        } else {
            conn.execute("DELETE FROM ignored_dedup_groups WHERE group_id=?1", [id])?;
        }
        Ok(())
    }

    pub fn begin_dedup(&self, scan: &str, group: &crate::models::DedupGroup) -> AppResult<i64> {
        let targets = serde_json::to_string(&group.trash_asset_ids)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO dedup_history(scan_id, group_id, keep_id, targets, state, created_at)
             VALUES (?1, ?2, ?3, ?4, 'running', ?5)",
            params![
                scan,
                group.group_id,
                group.keep_asset_id,
                targets,
                Utc::now().timestamp()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn begin_dedup_batch(
        &self,
        scan: &str,
        groups: &[&crate::models::DedupGroup],
    ) -> AppResult<Vec<i64>> {
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now().timestamp();
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let mut ids = Vec::with_capacity(groups.len());
        {
            let mut stmt = tx.prepare(
                "INSERT INTO dedup_history(scan_id, group_id, keep_id, targets, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5)",
            )?;
            for group in groups {
                let targets = serde_json::to_string(&group.trash_asset_ids)
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                stmt.execute(params![
                    scan,
                    group.group_id,
                    group.keep_asset_id,
                    targets,
                    now
                ])?;
                ids.push(tx.last_insert_rowid());
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    pub fn finish_dedup(&self, id: i64, complete: bool, count: usize) -> AppResult<()> {
        let state = if complete {
            "completed"
        } else {
            "needs_review"
        };
        if self.lock_write()?.execute(
            "UPDATE dedup_history SET state=?2, trashed_count=?3 WHERE id=?1 AND state='running'",
            params![id, state, count as i64],
        )? != 1
        {
            return Err(AppError::Conflict("去重记录已变化，需核对回收站".into()));
        }
        Ok(())
    }

    pub fn finish_dedup_batch(&self, outcomes: &[(i64, bool, usize)]) -> AppResult<()> {
        if outcomes.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE dedup_history SET state=?2, trashed_count=?3 WHERE id=?1 AND state='running'",
            )?;
            for &(id, complete, count) in outcomes {
                let state = if complete {
                    "completed"
                } else {
                    "needs_review"
                };
                if stmt.execute(params![id, state, count as i64])? != 1 {
                    return Err(AppError::Conflict("去重记录已变化，需核对回收站".into()));
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn dedup_history(&self, before: i64) -> AppResult<Vec<serde_json::Value>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            "SELECT id,scan_id,group_id,keep_id,targets,state,trashed_count,created_at
             FROM dedup_history WHERE id < ?1 ORDER BY id DESC LIMIT 50",
        )?;
        let rows = stmt.query_map([before], |r| {
            let targets: String = r.get(4)?;
            Ok(serde_json::json!({
                "id": r.get::<_,i64>(0)?, "scan_id": r.get::<_,String>(1)?,
                "group_id": r.get::<_,String>(2)?, "keep_id": r.get::<_,String>(3)?,
                "planned_ids": serde_json::from_str::<Vec<String>>(&targets).ok(),
                "state": r.get::<_,String>(5)?, "trashed_count": r.get::<_,i64>(6)?,
                "created_at": r.get::<_,i64>(7)?,
            }))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn dedup_batches(&self, limit: usize) -> AppResult<Vec<serde_json::Value>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            "SELECT scan_id,
                    MAX(created_at) AS latest_at,
                    COUNT(*) AS group_count,
                    SUM(CASE WHEN state = 'completed' THEN 1 ELSE 0 END) AS completed_groups,
                    SUM(CASE WHEN state = 'needs_review' THEN 1 ELSE 0 END) AS needs_review_groups,
                    SUM(CASE WHEN state = 'running' THEN 1 ELSE 0 END) AS running_groups,
                    SUM(trashed_count) AS trashed_count
             FROM dedup_history
             GROUP BY scan_id
             ORDER BY latest_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit.clamp(1, 100) as i64], |r| {
            Ok(serde_json::json!({
                "scan_id": r.get::<_, String>(0)?,
                "created_at": r.get::<_, i64>(1)?,
                "group_count": r.get::<_, i64>(2)?,
                "completed_groups": r.get::<_, i64>(3)?,
                "needs_review_groups": r.get::<_, i64>(4)?,
                "running_groups": r.get::<_, i64>(5)?,
                "trashed_count": r.get::<_, i64>(6)?,
            }))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn dedup_batch_trashed_asset_ids(&self, scan_id: &str) -> AppResult<Vec<String>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            "SELECT targets FROM dedup_history WHERE scan_id = ?1 AND trashed_count > 0",
        )?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let rows = stmt.query_map([scan_id], |r| r.get::<_, String>(0))?;
        for row in rows {
            let raw = row?;
            if let Ok(ids) = serde_json::from_str::<Vec<String>>(&raw) {
                for id in ids {
                    if seen.insert(id.clone()) {
                        out.push(id);
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn retention_page_with_status(
        &self,
        after: &str,
    ) -> AppResult<Vec<(String, GlobalStatus, i64)>> {
        self.retention_page_with_status_limit(after, 32)
    }

    pub fn retention_page_with_status_limit(
        &self,
        after: &str,
        limit: usize,
    ) -> AppResult<Vec<(String, GlobalStatus, i64)>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            "SELECT immich_asset_id, global_status, updated_at FROM assets WHERE global_status IN ('ARCHIVED_RETENTION','TRASHED')
             AND immich_asset_id > ?1 ORDER BY immich_asset_id LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after, limit.clamp(1, 500) as i64], |r| {
            let id: String = r.get(0)?;
            let gs_str: String = r.get(1)?;
            let updated_at: i64 = r.get(2)?;
            Ok((id, GlobalStatus::from_db(&gs_str), updated_at))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_global_status_from_batch(
        &self,
        items: &[(String, GlobalStatus, i64)],
        target: GlobalStatus,
    ) -> AppResult<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();
        let mut updated = 0usize;
        for (id, expected_from, expected_updated_at) in items {
            let next_updated_at = now.max(expected_updated_at.saturating_add(1));
            updated += tx.execute(
                "UPDATE assets SET global_status = ?1, updated_at = ?2 WHERE immich_asset_id = ?3 AND global_status = ?4 AND updated_at = ?5",
                params![
                    target.as_str(),
                    next_updated_at,
                    id,
                    expected_from.as_str(),
                    expected_updated_at
                ],
            )?;
        }
        tx.commit()?;
        if updated > 0 {
            self.bump_assets_generation();
        }
        Ok(updated)
    }

    pub fn set_global_status_batch(
        &self,
        asset_ids: &[String],
        status: GlobalStatus,
    ) -> AppResult<usize> {
        if asset_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();
        let mut updated = 0usize;
        for id in asset_ids {
            updated += tx.execute(
                "UPDATE assets SET global_status = ?1, updated_at = ?2 WHERE immich_asset_id = ?3",
                params![status.as_str(), now, id],
            )?;
        }
        tx.commit()?;
        if updated > 0 {
            self.bump_assets_generation();
        }
        Ok(updated)
    }

    pub fn compute_missing_pull_summary(&self, device_id: &str) -> AppResult<(i64, i64)> {
        let conn = self.lock_read()?;
        let (count, total_bytes): (i64, i64) = conn.query_row(
            r#"
            SELECT COUNT(*), COALESCE(SUM(a.file_size), 0)
            FROM assets a
            WHERE a.global_status = 'ACTIVE'
              AND NOT EXISTS (
                  SELECT 1 FROM device_assets da
                  WHERE da.device_id = ?1
                    AND da.immich_asset_id = a.immich_asset_id
                    AND da.state = 'PRESENT'
              )
              AND NOT EXISTS (
                  SELECT 1 FROM assets lp
                  WHERE lp.live_photo_video_id = a.immich_asset_id
                    AND lp.live_photo_video_id IS NOT NULL
                    AND lp.global_status = 'ACTIVE'
              )
            "#,
            params![device_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((count, total_bytes))
    }

    pub fn compute_missing_pull_albums(&self, device_id: &str) -> AppResult<Vec<PullAlbumSummary>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            WITH missing AS (
                SELECT a.immich_asset_id, a.album_name, a.file_size,
                       ROW_NUMBER() OVER (
                           PARTITION BY a.album_name
                           ORDER BY a.canonical_taken_at DESC, a.immich_asset_id DESC
                       ) AS rn
                FROM assets a
                WHERE a.global_status = 'ACTIVE'
                  AND NOT EXISTS (
                      SELECT 1 FROM device_assets da
                      WHERE da.device_id = ?1
                        AND da.immich_asset_id = a.immich_asset_id
                        AND da.state = 'PRESENT'
                  )
                  AND NOT EXISTS (
                      SELECT 1 FROM assets lp
                      WHERE lp.live_photo_video_id = a.immich_asset_id
                        AND lp.live_photo_video_id IS NOT NULL
                        AND lp.global_status = 'ACTIVE'
                  )
            )
            SELECT album_name,
                   COUNT(*) AS cnt,
                   COALESCE(SUM(file_size), 0) AS bytes,
                   MAX(CASE WHEN rn = 1 THEN immich_asset_id END) AS cover_asset_id
            FROM missing
            GROUP BY album_name
            ORDER BY cnt DESC, album_name ASC
            "#,
        )?;
        let rows = stmt
            .query_map(params![device_id], |r| {
                Ok(PullAlbumSummary {
                    album_name: r.get(0)?,
                    missing_count: r.get(1)?,
                    missing_bytes: r.get(2)?,
                    cover_asset_id: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn query_pull_batch(
        &self,
        device_id: &str,
        cursor: Option<(i64, &str)>,
        albums_filter: Option<&[Option<String>]>,
        descending: bool,
        limit: usize,
        default_tz_offset_seconds: i32,
    ) -> AppResult<(Vec<PullAssetItem>, bool)> {
        if let Some(filter) = albums_filter
            && filter.is_empty()
        {
            return Ok((Vec::new(), false));
        }

        let conn = self.lock_read()?;
        let fetch_limit = (limit as i64) + 1;
        let row_mapper = |r: &rusqlite::Row<'_>| {
            let media_type: String = r.get(2)?;
            let explicit_tz: Option<i32> = r.get(7)?;
            let exif_status: String = r.get(8)?;
            Ok(PullAssetItem {
                immich_asset_id: r.get(0)?,
                raw_sha1: r.get(1)?,
                media_type: MediaType::from_db(&media_type),
                mime_type: r.get(3)?,
                original_filename: r.get(4)?,
                file_size: r.get(5)?,
                canonical_taken_at: r.get(6)?,
                tz_offset_seconds: explicit_tz.unwrap_or(default_tz_offset_seconds),
                explicit_tz_offset_seconds: explicit_tz,
                exif_status: ExifStatus::from_db(&exif_status),
                album_name: r.get(9)?,
                live_photo_video_id: r.get(10)?,
            })
        };

        let mut sql = String::from(
            r#"
            SELECT a.immich_asset_id, a.raw_sha1, a.media_type, a.mime_type,
                   a.original_filename, a.file_size, a.canonical_taken_at,
                   a.tz_offset_explicit, a.exif_status, a.album_name,
                   a.live_photo_video_id
            FROM assets a
            WHERE a.global_status = 'ACTIVE'
              AND NOT EXISTS (
                  SELECT 1 FROM device_assets da
                  WHERE da.device_id = ?1
                    AND da.immich_asset_id = a.immich_asset_id
                    AND da.state = 'PRESENT'
              )
              AND NOT EXISTS (
                  SELECT 1 FROM assets lp
                  WHERE lp.live_photo_video_id = a.immich_asset_id
                    AND lp.live_photo_video_id IS NOT NULL
                    AND lp.global_status = 'ACTIVE'
              )
            "#,
        );

        let mut dyn_params: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Text(device_id.to_string())];

        if let Some((cursor_taken_at, cursor_asset_id)) = cursor {
            let p_ts = dyn_params.len() + 1;
            let p_aid = dyn_params.len() + 2;
            let op = if descending { "<" } else { ">" };
            sql.push_str(&format!(
                " AND (a.canonical_taken_at {op} ?{p_ts} OR (a.canonical_taken_at = ?{p_ts} AND a.immich_asset_id {op} ?{p_aid}))"
            ));
            dyn_params.push(rusqlite::types::Value::Integer(cursor_taken_at));
            dyn_params.push(rusqlite::types::Value::Text(cursor_asset_id.to_string()));
        }

        if let Some(filter) = albums_filter {
            let mut include_null = false;
            let mut named: Vec<&str> = Vec::new();
            for entry in filter {
                match entry {
                    None => include_null = true,
                    Some(s) => named.push(s.as_str()),
                }
            }
            let mut clauses = Vec::new();
            if include_null {
                clauses.push("a.album_name IS NULL".to_string());
            }
            if !named.is_empty() {
                let mut placeholders = Vec::with_capacity(named.len());
                for name in named {
                    let idx = dyn_params.len() + 1;
                    placeholders.push(format!("?{idx}"));
                    dyn_params.push(rusqlite::types::Value::Text(name.to_string()));
                }
                clauses.push(format!("a.album_name IN ({})", placeholders.join(", ")));
            }
            if !clauses.is_empty() {
                sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
            }
        }

        let p_lim = dyn_params.len() + 1;
        let dir = if descending { "DESC" } else { "ASC" };
        sql.push_str(&format!(
            " ORDER BY a.canonical_taken_at {dir}, a.immich_asset_id {dir} LIMIT ?{p_lim}"
        ));
        dyn_params.push(rusqlite::types::Value::Integer(fetch_limit));

        let mut stmt = conn.prepare(&sql)?;
        let mut items = stmt
            .query_map(rusqlite::params_from_iter(dyn_params.iter()), row_mapper)?
            .collect::<Result<Vec<_>, _>>()?;

        let has_more = items.len() > limit;
        if has_more {
            items.truncate(limit);
        }
        Ok((items, has_more))
    }

    pub fn ack_pulled_batch(
        &self,
        device_id: &str,
        items: &[AckPulledItem],
        cursor_taken_at: Option<i64>,
        cursor_asset_id: Option<&str>,
    ) -> AppResult<(usize, i64, String)> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();

        {
            let mut stmt_da = tx.prepare(
                r#"
                INSERT INTO device_assets (
                    device_id, local_id, immich_asset_id, local_sha1,
                    file_size, modified_at, origin, state, last_seen_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(device_id, local_id) DO UPDATE SET
                    immich_asset_id = excluded.immich_asset_id,
                    local_sha1 = excluded.local_sha1,
                    file_size = excluded.file_size,
                    modified_at = excluded.modified_at,
                    origin = excluded.origin,
                    state = 'PRESENT',
                    last_seen_at = excluded.last_seen_at
                "#,
            )?;
            let mut stmt_alias = tx.prepare(
                r#"
                INSERT OR IGNORE INTO hash_aliases (sha1, immich_asset_id, kind, created_at)
                VALUES (?1, ?2, ?3, ?4)
                "#,
            )?;

            for item in items {
                let local_sha1 = item.local_sha1.trim().to_lowercase();
                stmt_da.execute(params![
                    device_id,
                    item.local_id,
                    item.immich_asset_id,
                    local_sha1,
                    item.file_size,
                    item.modified_at,
                    AssetOrigin::Pulled.as_str(),
                    DeviceAssetState::Present.as_str(),
                    now,
                ])?;

                if !local_sha1.is_empty() {
                    let kind = if item.exif_patched {
                        HashAliasKind::ExifPatched
                    } else {
                        HashAliasKind::Raw
                    };
                    stmt_alias.execute(params![
                        local_sha1,
                        item.immich_asset_id,
                        kind.as_str(),
                        now
                    ])?;
                }
            }
        }

        if let (Some(ts), Some(aid)) = (cursor_taken_at, cursor_asset_id) {
            tx.execute(
                r#"
                UPDATE devices
                SET last_pull_taken_at = ?1, last_pull_asset_id = ?2, last_sync_at = ?3
                WHERE device_id = ?4
                "#,
                params![ts, aid, now, device_id],
            )?;
        } else {
            tx.execute(
                "UPDATE devices SET last_sync_at = ?1 WHERE device_id = ?2",
                params![now, device_id],
            )?;
        }

        let (last_ts, last_aid): (i64, String) = tx.query_row(
            "SELECT last_pull_taken_at, last_pull_asset_id FROM devices WHERE device_id = ?1",
            params![device_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        tx.commit()?;
        Ok((items.len(), last_ts, last_aid))
    }

    pub fn list_device_asset_timestamps(
        &self,
        device_id: &str,
    ) -> AppResult<Vec<crate::models::DeviceTimestampItem>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT da.local_id, da.immich_asset_id, da.local_sha1, da.file_size,
                   a.canonical_taken_at, a.media_type, a.mime_type, a.original_filename,
                   a.album_name
            FROM device_assets da
            JOIN assets a ON a.immich_asset_id = da.immich_asset_id
            WHERE da.device_id = ?1
              AND da.state = 'PRESENT'
              AND a.canonical_taken_at > 0
            ORDER BY a.canonical_taken_at ASC
            "#,
        )?;
        let rows = stmt
            .query_map(params![device_id], |r| {
                let mt: String = r.get(5)?;
                Ok(crate::models::DeviceTimestampItem {
                    local_id: r.get(0)?,
                    immich_asset_id: r.get(1)?,
                    local_sha1: r.get(2)?,
                    file_size: r.get(3)?,
                    canonical_taken_at: r.get(4)?,
                    media_type: MediaType::from_db(&mt),
                    mime_type: r.get(6)?,
                    original_filename: r.get(7)?,
                    album_name: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_unindexed_payload_image_ids(&self) -> AppResult<Vec<(String, String)>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT a.immich_asset_id, a.original_filename
            FROM assets a
            WHERE a.global_status = 'ACTIVE'
              AND a.media_type = 'IMAGE'
              AND (
                  LOWER(a.mime_type) IN ('image/jpeg', 'image/jpg', 'image/png')
                  OR LOWER(a.original_filename) LIKE '%.jpg'
                  OR LOWER(a.original_filename) LIKE '%.jpeg'
                  OR LOWER(a.original_filename) LIKE '%.png'
              )
              AND NOT EXISTS (
                  SELECT 1 FROM hash_aliases ha
                  WHERE ha.immich_asset_id = a.immich_asset_id
                    AND ha.kind IN ('IMAGE_PAYLOAD', 'IMAGE_PAYLOAD_SKIP')
              )
            ORDER BY a.canonical_taken_at DESC
            "#,
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_admin_asset_stats(&self) -> AppResult<crate::models::AdminAssetStats> {
        let conn = self.lock_read()?;
        let tx = conn.unchecked_transaction()?;
        let active_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM assets WHERE global_status = 'ACTIVE'",
            [],
            |r| r.get(0),
        )?;
        let archived_retention_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM assets WHERE global_status = 'ARCHIVED_RETENTION'",
            [],
            |r| r.get(0),
        )?;
        let deleted_permanent_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM assets WHERE global_status = 'DELETED_PERMANENT'",
            [],
            |r| r.get(0),
        )?;
        let indexable_image_count: i64 = tx.query_row(
            r#"
            SELECT COUNT(*) FROM assets
            WHERE global_status = 'ACTIVE'
              AND media_type = 'IMAGE'
              AND (
                  LOWER(mime_type) IN ('image/jpeg', 'image/jpg', 'image/png')
                  OR LOWER(original_filename) LIKE '%.jpg'
                  OR LOWER(original_filename) LIKE '%.jpeg'
                  OR LOWER(original_filename) LIKE '%.png'
              )
            "#,
            [],
            |r| r.get(0),
        )?;
        let payload_indexed_count: i64 = tx.query_row(
            r#"
            SELECT COUNT(DISTINCT ha.immich_asset_id)
            FROM hash_aliases ha
            JOIN assets a ON a.immich_asset_id = ha.immich_asset_id
            WHERE ha.kind IN ('IMAGE_PAYLOAD', 'IMAGE_PAYLOAD_SKIP')
              AND a.global_status = 'ACTIVE'
              AND a.media_type = 'IMAGE'
              AND (
                  LOWER(a.mime_type) IN ('image/jpeg', 'image/jpg', 'image/png')
                  OR LOWER(a.original_filename) LIKE '%.jpg'
                  OR LOWER(a.original_filename) LIKE '%.jpeg'
                  OR LOWER(a.original_filename) LIKE '%.png'
              )
            "#,
            [],
            |r| r.get(0),
        )?;
        let live_photo_pair_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM assets WHERE global_status = 'ACTIVE' AND live_photo_video_id IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        let (trashed_count, active_bytes, missing_checksums) = tx.query_row(
            "SELECT COUNT(*) FILTER (WHERE global_status='TRASHED'),
                COALESCE(SUM(MAX(file_size,0)) FILTER (WHERE global_status='ACTIVE'),0),
                COUNT(*) FILTER (WHERE global_status='ACTIVE' AND raw_sha1='') FROM assets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let untracked_companions = tx.query_row(
            "SELECT COUNT(*) FROM assets a WHERE a.global_status='ACTIVE' AND a.live_photo_video_id IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM assets v WHERE v.immich_asset_id=a.live_photo_video_id AND v.global_status='ACTIVE')",
            [], |r| r.get(0))?;
        let skipped_images = tx.query_row(
            "SELECT COUNT(DISTINCT h.immich_asset_id) FROM hash_aliases h JOIN assets a USING (immich_asset_id)
             WHERE h.kind='IMAGE_PAYLOAD_SKIP' AND a.global_status='ACTIVE'", [], |r| r.get(0))?;
        Ok(crate::models::AdminAssetStats {
            trashed_count,
            untracked_companions,
            active_bytes,
            missing_checksums,
            skipped_images,
            active_count,
            archived_retention_count,
            deleted_permanent_count,
            indexable_image_count,
            payload_indexed_count,
            live_photo_pair_count,
        })
    }

    pub fn list_admin_devices(&self) -> AppResult<Vec<crate::models::AdminDeviceSummary>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT d.device_id, d.platform, d.device_name,
                   d.last_pull_taken_at, d.last_sync_at,
                   COUNT(da.local_id) AS present_count
            FROM devices d
            LEFT JOIN device_assets da
              ON da.device_id = d.device_id AND da.state = 'PRESENT'
            GROUP BY d.device_id
            ORDER BY d.last_sync_at DESC
            "#,
        )?;
        let rows = stmt
            .query_map([], |r| {
                let plat: String = r.get(1)?;
                Ok(crate::models::AdminDeviceSummary {
                    device_id: r.get(0)?,
                    platform: Platform::from_db(&plat),
                    device_name: r.get(2)?,
                    last_pull_taken_at: r.get(3)?,
                    last_sync_at: r.get(4)?,
                    present_count: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn ping(&self) -> AppResult<()> {
        let conn = self.lock_read()?;
        let _: i64 = conn.query_row("SELECT 1", [], |r| r.get(0))?;
        Ok(())
    }

    pub fn list_retention_assets(
        &self,
        limit: usize,
        offset: usize,
    ) -> AppResult<(i64, Vec<crate::models::RetentionAssetItem>)> {
        let conn = self.lock_read()?;
        let tx = conn.unchecked_transaction()?;
        let total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM assets WHERE global_status = 'ARCHIVED_RETENTION'",
            [],
            |r| r.get(0),
        )?;
        let mut stmt = tx.prepare(
            r#"
            SELECT immich_asset_id, original_filename, media_type, mime_type,
                   file_size, canonical_taken_at, album_name, updated_at,
                   (live_photo_video_id IS NOT NULL) AS is_live_photo
            FROM assets
            WHERE global_status = 'ARCHIVED_RETENTION'
            ORDER BY updated_at DESC, canonical_taken_at DESC
            LIMIT ?1 OFFSET ?2
            "#,
        )?;
        let rows = stmt
            .query_map(params![limit as i64, offset as i64], |r| {
                let mt: String = r.get(2)?;
                Ok(crate::models::RetentionAssetItem {
                    immich_asset_id: r.get(0)?,
                    original_filename: r.get(1)?,
                    media_type: MediaType::from_db(&mt),
                    mime_type: r.get(3)?,
                    file_size: r.get(4)?,
                    canonical_taken_at: r.get(5)?,
                    album_name: r.get(6)?,
                    updated_at: r.get(7)?,
                    is_live_photo: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((total, rows))
    }

    /// Creates a consistent, compacted, single-file SQLite backup snapshot while the database
    /// remains online in WAL mode.
    pub fn backup_to_file(&self, dest: &Path) -> AppResult<()> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // VACUUM INTO accepts an empty private tempfile and refuses non-empty files.
        let dest_str = dest
            .to_str()
            .ok_or_else(|| AppError::Internal("invalid backup destination path".to_string()))?;
        let conn = self.lock_write()?;
        conn.execute("VACUUM INTO ?1", params![dest_str])?;
        Ok(())
    }

    pub fn list_active_assets_for_time_scan(&self) -> AppResult<Vec<TimeScanAssetRow>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT immich_asset_id, original_filename, media_type, album_name,
                   live_photo_video_id, exif_status, canonical_taken_at,
                   tz_offset_seconds, tz_offset_explicit
            FROM assets
            WHERE global_status = 'ACTIVE'
              AND immich_asset_id NOT IN (
                  SELECT live_photo_video_id FROM assets WHERE live_photo_video_id IS NOT NULL
              )
            ORDER BY canonical_taken_at DESC, immich_asset_id ASC
            "#,
        )?;
        let rows = stmt
            .query_map([], |r| {
                let mt: String = r.get(2)?;
                let es: String = r.get(5)?;
                Ok(TimeScanAssetRow {
                    immich_asset_id: r.get(0)?,
                    original_filename: r.get(1)?,
                    media_type: MediaType::from_db(&mt),
                    album_name: r.get(3)?,
                    live_photo_video_id: r.get(4)?,
                    exif_status: ExifStatus::from_db(&es),
                    canonical_taken_at: r.get(6)?,
                    tz_offset_seconds: r.get(7)?,
                    tz_offset_explicit: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_asset_for_time_fix(&self, asset_id: &str) -> AppResult<Option<TimeScanAssetRow>> {
        let conn = self.lock_read()?;
        let row = conn
            .query_row(
                r#"
                SELECT immich_asset_id, original_filename, media_type, album_name,
                       live_photo_video_id, exif_status, canonical_taken_at,
                       tz_offset_seconds, tz_offset_explicit
                FROM assets
                WHERE immich_asset_id = ?1
                "#,
                params![asset_id],
                |r| {
                    let mt: String = r.get(2)?;
                    let es: String = r.get(5)?;
                    Ok(TimeScanAssetRow {
                        immich_asset_id: r.get(0)?,
                        original_filename: r.get(1)?,
                        media_type: MediaType::from_db(&mt),
                        album_name: r.get(3)?,
                        live_photo_video_id: r.get(4)?,
                        exif_status: ExifStatus::from_db(&es),
                        canonical_taken_at: r.get(6)?,
                        tz_offset_seconds: r.get(7)?,
                        tz_offset_explicit: r.get(8)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn update_asset_taken_at(
        &self,
        asset_id: &str,
        new_taken_at: i64,
        new_tz_offset: i32,
        new_tz_explicit: Option<i32>,
        new_exif_status: ExifStatus,
    ) -> AppResult<()> {
        let conn = self.lock_write()?;
        let now = Utc::now().timestamp();
        let changed = conn.execute(
            r#"
            UPDATE assets
            SET canonical_taken_at = ?2,
                tz_offset_seconds = ?3,
                tz_offset_explicit = ?4,
                exif_status = ?5,
                updated_at = ?6
            WHERE immich_asset_id = ?1
            "#,
            params![
                asset_id,
                new_taken_at,
                new_tz_offset,
                new_tz_explicit,
                new_exif_status.as_str(),
                now
            ],
        )?;
        if changed > 0 {
            self.bump_assets_generation();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_asset_time_fix_and_record_history(
        &self,
        batch_id: &str,
        immich_asset_id: &str,
        original_filename: &str,
        old_taken_at: i64,
        old_tz_offset: i32,
        old_tz_explicit: Option<i32>,
        old_exif_status: ExifStatus,
        new_taken_at: i64,
        new_tz_offset: i32,
        new_exif_status: ExifStatus,
        rule_note: &str,
    ) -> AppResult<()> {
        let mut conn = self.lock_write()?;
        let now = Utc::now().timestamp();
        let tx = conn.transaction()?;
        tx.execute(
            r#"
            UPDATE assets
            SET canonical_taken_at = ?2,
                tz_offset_seconds = ?3,
                tz_offset_explicit = ?4,
                exif_status = ?5,
                updated_at = ?6
            WHERE immich_asset_id = ?1
            "#,
            params![
                immich_asset_id,
                new_taken_at,
                new_tz_offset,
                Some(new_tz_offset),
                new_exif_status.as_str(),
                now
            ],
        )?;
        tx.execute(
            r#"
            INSERT INTO time_fix_history (
                batch_id, immich_asset_id, original_filename,
                old_taken_at, old_tz_offset, old_tz_explicit, old_exif_status,
                new_taken_at, new_tz_offset, rule_note, reverted_at, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11)
            "#,
            params![
                batch_id,
                immich_asset_id,
                original_filename,
                old_taken_at,
                old_tz_offset,
                old_tz_explicit,
                old_exif_status.as_str(),
                new_taken_at,
                new_tz_offset,
                rule_note,
                now
            ],
        )?;
        tx.commit()?;
        self.bump_assets_generation();
        Ok(())
    }

    pub fn revert_asset_and_mark_history_row(
        &self,
        history_row_id: i64,
        asset_id: &str,
        old_taken_at: i64,
        old_tz_offset: i32,
        old_tz_explicit: Option<i32>,
        old_exif_status: ExifStatus,
    ) -> AppResult<()> {
        let mut conn = self.lock_write()?;
        let now = Utc::now().timestamp();
        let tx = conn.transaction()?;
        tx.execute(
            r#"
            UPDATE assets
            SET canonical_taken_at = ?2,
                tz_offset_seconds = ?3,
                tz_offset_explicit = ?4,
                exif_status = ?5,
                updated_at = ?6
            WHERE immich_asset_id = ?1
            "#,
            params![
                asset_id,
                old_taken_at,
                old_tz_offset,
                old_tz_explicit,
                old_exif_status.as_str(),
                now
            ],
        )?;
        tx.execute(
            "UPDATE time_fix_history SET reverted_at = ?2 WHERE id = ?1 AND reverted_at IS NULL",
            params![history_row_id, now],
        )?;
        tx.commit()?;
        self.bump_assets_generation();
        Ok(())
    }

    pub fn can_undo(&self, row: &TimeFixHistoryRow) -> AppResult<bool> {
        Ok(self.lock_read()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM assets a WHERE a.immich_asset_id=?1
             AND canonical_taken_at=?2 AND tz_offset_seconds=?3 AND global_status='ACTIVE'
             AND NOT EXISTS(SELECT 1 FROM time_fix_history h WHERE h.immich_asset_id=?1
             AND h.id>?4 AND h.reverted_at IS NULL))",
            params![
                row.immich_asset_id,
                row.new_taken_at,
                row.new_tz_offset,
                row.id
            ],
            |r| r.get(0),
        )?)
    }

    pub fn list_time_fix_batches(
        &self,
        limit: usize,
        offset: usize,
    ) -> AppResult<Vec<crate::models::TimeFixBatchSummary>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT batch_id,
                   COUNT(*) AS item_count,
                   MIN(rule_note) AS rule_note,
                   MIN(original_filename) AS sample_filename,
                   MIN(created_at) AS created_at,
                   CASE WHEN COUNT(reverted_at) = COUNT(*) THEN MAX(reverted_at) ELSE NULL END AS reverted_at
            FROM time_fix_history
            GROUP BY batch_id
            ORDER BY created_at DESC, MAX(id) DESC
            LIMIT ?1 OFFSET ?2
            "#,
        )?;
        let rows = stmt
            .query_map(params![limit as i64, offset as i64], |r| {
                Ok(crate::models::TimeFixBatchSummary {
                    batch_id: r.get(0)?,
                    item_count: r.get::<_, i64>(1)? as usize,
                    rule_note: r.get(2)?,
                    sample_filename: r.get(3)?,
                    created_at: r.get(4)?,
                    reverted_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_time_fix_batch_items(&self, batch_id: &str) -> AppResult<Vec<TimeFixHistoryRow>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT id, immich_asset_id, original_filename,
                   old_taken_at, old_tz_offset, old_tz_explicit, old_exif_status,
                   new_taken_at, new_tz_offset, reverted_at
            FROM time_fix_history
            WHERE batch_id = ?1
            ORDER BY id ASC
            "#,
        )?;
        let rows = stmt
            .query_map(params![batch_id], |r| {
                let es: String = r.get(6)?;
                Ok(TimeFixHistoryRow {
                    id: r.get(0)?,
                    immich_asset_id: r.get(1)?,
                    original_filename: r.get(2)?,
                    old_taken_at: r.get(3)?,
                    old_tz_offset: r.get(4)?,
                    old_tz_explicit: r.get(5)?,
                    old_exif_status: ExifStatus::from_db(&es),
                    new_taken_at: r.get(7)?,
                    new_tz_offset: r.get(8)?,
                    reverted_at: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// List all active non-companion assets with file_size & payload_sha1 (from `hash_aliases`)
    /// for Safe Deduplication.
    pub fn list_active_assets_for_dedup(&self) -> AppResult<Vec<DedupAssetRow>> {
        let conn = self.lock_read()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT a.immich_asset_id, a.original_filename, a.media_type, a.file_size,
                   (
                       SELECT h.sha1 FROM hash_aliases h
                       WHERE h.immich_asset_id = a.immich_asset_id
                         AND h.kind = 'IMAGE_PAYLOAD'
                       LIMIT 1
                   ) AS payload_key,
                   a.canonical_taken_at, a.tz_offset_seconds,
                   a.exif_status, a.album_name, a.live_photo_video_id, a.raw_sha1
            FROM assets a
            WHERE a.global_status = 'ACTIVE'
              AND NOT EXISTS (
                  SELECT 1 FROM assets p
                  WHERE p.live_photo_video_id = a.immich_asset_id
                    AND p.global_status = 'ACTIVE'
              )
            ORDER BY a.canonical_taken_at ASC, a.immich_asset_id ASC
            "#,
        )?;
        let rows = stmt
            .query_map([], |r| {
                let mt: String = r.get(2)?;
                let raw_pkey: Option<String> = r.get(4)?;
                let payload_sha1 = raw_pkey.and_then(|s| {
                    let body = s.strip_prefix("payload:")?;
                    let hex = body.split('#').next().unwrap_or(body).trim();
                    if hex.is_empty() {
                        None
                    } else {
                        Some(hex.to_string())
                    }
                });
                let es: String = r.get(7)?;
                let tz_opt: Option<i32> = r.get(6)?;
                Ok(DedupAssetRow {
                    immich_asset_id: r.get(0)?,
                    original_filename: r.get(1)?,
                    media_type: MediaType::from_db(&mt),
                    file_size: r.get(3)?,
                    payload_sha1,
                    raw_sha1: r.get(10)?,
                    canonical_taken_at: r.get(5)?,
                    tz_offset_explicit: tz_opt,
                    exif_status: ExifStatus::from_db(&es),
                    album_name: r.get(8)?,
                    live_photo_video_id: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Test-only helper that acquires the serialized writer mutex and opens an uncommitted write
    /// transaction while `f` executes, allowing integration tests to assert concurrent WAL reads.
    #[doc(hidden)]
    pub fn with_writer_tx_for_test<R>(&self, f: impl FnOnce() -> R) -> AppResult<R> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO coordinator_meta (key, value) VALUES ('__wal_test__', '1')",
            [],
        )?;
        let out = f();
        tx.rollback()?;
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct DedupAssetRow {
    pub raw_sha1: String,
    pub immich_asset_id: String,
    pub original_filename: String,
    pub media_type: MediaType,
    pub file_size: i64,
    pub payload_sha1: Option<String>,
    pub canonical_taken_at: i64,
    pub tz_offset_explicit: Option<i32>,
    pub exif_status: ExifStatus,
    pub album_name: Option<String>,
    pub live_photo_video_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TimeScanAssetRow {
    pub immich_asset_id: String,
    pub original_filename: String,
    pub media_type: MediaType,
    pub album_name: Option<String>,
    pub live_photo_video_id: Option<String>,
    pub exif_status: ExifStatus,
    pub canonical_taken_at: i64,
    pub tz_offset_seconds: i32,
    pub tz_offset_explicit: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct TimeFixHistoryRow {
    pub id: i64,
    pub immich_asset_id: String,
    pub original_filename: String,
    pub old_taken_at: i64,
    pub old_tz_offset: i32,
    pub old_tz_explicit: Option<i32>,
    pub old_exif_status: ExifStatus,
    pub new_taken_at: i64,
    pub new_tz_offset: i32,
    pub reverted_at: Option<i64>,
}
