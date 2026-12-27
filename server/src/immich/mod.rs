use std::path::Path;
use std::sync::RwLock;

use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{multipart, Body, Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::fs::File;
use tokio_util::io::ReaderStream;

use crate::error::{AppError, AppResult};
use crate::models::{ExifStatus, GlobalStatus, MediaType};

#[derive(Debug, Clone)]
pub struct ImmichServerInfo {
    pub version: String,
    pub uses_visibility_api: bool,
    pub is_v3: bool,
}

#[derive(Debug, Clone)]
pub struct ImmichAssetSummary {
    pub id: String,
    pub raw_sha1: String,
    pub media_type: MediaType,
    pub mime_type: String,
    pub original_filename: String,
    pub file_size: i64,
    pub taken_at: i64,
    pub tz_offset_seconds: Option<i32>,
    pub exif_status: ExifStatus,
    pub global_status: GlobalStatus,
    pub live_photo_video_id: Option<String>,
    pub album_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BulkCheckMatch {
    pub local_id: String,
    pub immich_asset_id: String,
}

#[derive(Debug, Clone)]
pub struct ImmichUploadOutcome {
    pub id: String,
    pub duplicate: bool,
}

pub struct ImmichClient {
    base_url: String,
    http: Client,
    retention_album_name: String,
    retention_album_id: RwLock<Option<String>>,
    album_cache: RwLock<std::collections::HashMap<String, String>>,
    server_info: RwLock<Option<ImmichServerInfo>>,
    album_asset_filter_supported: std::sync::OnceLock<bool>,
}

impl ImmichClient {
    pub fn new(
        base_url: String,
        api_key: String,
        retention_album_name: String,
        retention_album_id: Option<String>,
    ) -> AppResult<Self> {
        let mut headers = HeaderMap::new();
        let val = HeaderValue::from_str(&api_key)
            .map_err(|e| AppError::BadRequest(format!("invalid IMMICH_API_KEY: {e}")))?;
        headers.insert("x-api-key", val);

        let http = Client::builder()
            .default_headers(headers)
            .connect_timeout(std::time::Duration::from_secs(10))
            .read_timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| AppError::Internal(format!("failed to build http client: {e}")))?;

        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
            retention_album_name,
            retention_album_id: RwLock::new(retention_album_id),
            album_cache: RwLock::new(std::collections::HashMap::new()),
            server_info: RwLock::new(None),
            album_asset_filter_supported: std::sync::OnceLock::new(),
        })
    }

    pub fn cached_retention_album_id(&self) -> Option<String> {
        self.retention_album_id.read().ok().and_then(|g| g.clone())
    }

    pub async fn detect_server_info(&self) -> AppResult<ImmichServerInfo> {
        if let Ok(guard) = self.server_info.read()
            && let Some(info) = guard.clone() {
                return Ok(info);
            }

        let url = format!("{}/api/server/version", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("GET /api/server/version failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(AppError::Immich(format!(
                "GET /api/server/version returned {}",
                resp.status()
            )));
        }

        #[derive(Deserialize)]
        struct VerResp {
            major: u32,
            minor: u32,
            patch: u32,
        }
        let v: VerResp = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("parse version failed: {e}")))?;

        // Immich replaced isArchived with AssetVisibility ("archive" | "timeline") in v1.132+ / v2+ / v3+
        let uses_visibility_api = v.major >= 2 || (v.major == 1 && v.minor >= 132);
        let is_v3 = v.major >= 3;
        let info = ImmichServerInfo {
            version: format!("v{}.{}.{}", v.major, v.minor, v.patch),
            uses_visibility_api,
            is_v3,
        };
        if let Ok(mut guard) = self.server_info.write() {
            *guard = Some(info.clone());
        }
        Ok(info)
    }

    pub async fn ensure_retention_album(&self) -> AppResult<String> {
        if let Some(id) = self.cached_retention_album_id() {
            return Ok(id);
        }

        let url = format!("{}/api/albums", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("GET /api/albums failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Immich(format!(
                "GET /api/albums returned {}",
                resp.status()
            )));
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AlbumDto {
            id: String,
            album_name: String,
        }
        let albums: Vec<AlbumDto> = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("parse albums failed: {e}")))?;

        if let Some(found) = albums
            .into_iter()
            .find(|a| a.album_name == self.retention_album_name)
        {
            if let Ok(mut guard) = self.retention_album_id.write() {
                *guard = Some(found.id.clone());
            }
            return Ok(found.id);
        }

        let create_resp = self
            .http
            .post(&url)
            .json(&json!({
                "albumName": self.retention_album_name,
                "description": "Auto-archived local deletions awaiting review (managed by immich-mesh-sync)"
            }))
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("POST /api/albums failed: {e}")))?;

        if !create_resp.status().is_success() {
            let status = create_resp.status();
            let text = create_resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "POST /api/albums returned {status}: {text}"
            )));
        }

        let created: AlbumDto = create_resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("parse created album failed: {e}")))?;
        if let Ok(mut guard) = self.retention_album_id.write() {
            *guard = Some(created.id.clone());
        }
        Ok(created.id)
    }

    pub async fn archive_and_add_to_retention(&self, asset_ids: &[String]) -> AppResult<String> {
        let album_id = self.ensure_retention_album().await?;
        if asset_ids.is_empty() {
            return Ok(album_id);
        }

        let info = self.detect_server_info().await?;
        let update_url = format!("{}/api/assets", self.base_url);
        let payload = if info.uses_visibility_api {
            json!({
                "ids": asset_ids,
                "visibility": "archive"
            })
        } else {
            json!({
                "ids": asset_ids,
                "isArchived": true
            })
        };

        let resp = self
            .http
            .put(&update_url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("PUT /api/assets failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "PUT /api/assets archive failed ({status}): {body}"
            )));
        }

        let album_url = format!("{}/api/albums/{}/assets", self.base_url, album_id);
        let album_resp = self
            .http
            .put(&album_url)
            .json(&json!({ "ids": asset_ids }))
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("PUT /api/albums/{album_id}/assets failed: {e}")))?;

        if !album_resp.status().is_success() {
            let status = album_resp.status();
            let body = album_resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "PUT /api/albums/{album_id}/assets failed ({status}): {body}"
            )));
        }

        Ok(album_id)
    }

    /// Unarchive assets in Immich (restoring back to timeline) and remove them from the retention album.
    pub async fn restore_from_retention(&self, asset_ids: &[String]) -> AppResult<()> {
        if asset_ids.is_empty() {
            return Ok(());
        }
        let info = self.detect_server_info().await?;
        let update_url = format!("{}/api/assets", self.base_url);
        let payload = if info.uses_visibility_api {
            json!({
                "ids": asset_ids,
                "visibility": "timeline"
            })
        } else {
            json!({
                "ids": asset_ids,
                "isArchived": false
            })
        };

        let resp = self
            .http
            .put(&update_url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("PUT /api/assets restore failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "PUT /api/assets restore failed ({status}): {body}"
            )));
        }

        if let Ok(album_id) = self.ensure_retention_album().await {
            let album_url = format!("{}/api/albums/{}/assets", self.base_url, album_id);
            let _ = self
                .http
                .delete(&album_url)
                .json(&json!({ "ids": asset_ids }))
                .send()
                .await;
        }
        Ok(())
    }

    /// Soft-deletes assets into Immich Trash (`force: false`, reversible in Immich Web for 30 days)
    /// and removes them from the retention album. Automatically chunks by 500 IDs per request to
    /// avoid Immich's 10MB Express `PayloadTooLargeError` (Issue #29665).
    pub async fn trash_assets(&self, asset_ids: &[String]) -> AppResult<()> {
        if asset_ids.is_empty() {
            return Ok(());
        }
        let url = format!("{}/api/assets", self.base_url);
        for chunk in asset_ids.chunks(500) {
            let resp = self
                .http
                .delete(&url)
                .json(&json!({
                    "ids": chunk,
                    "force": false
                }))
                .send()
                .await
                .map_err(|e| AppError::Immich(format!("DELETE /api/assets trash failed: {e}")))?;

            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Immich(format!(
                    "DELETE /api/assets trash failed ({status}): {body}"
                )));
            }
        }

        if let Ok(album_id) = self.ensure_retention_album().await {
            let album_url = format!("{}/api/albums/{}/assets", self.base_url, album_id);
            for chunk in asset_ids.chunks(500) {
                let _ = self
                    .http
                    .delete(&album_url)
                    .json(&json!({ "ids": chunk }))
                    .send()
                    .await;
            }
        }
        Ok(())
    }

    /// Restores soft-deleted assets from Immich Trash (`POST /api/trash/restore/assets`) in 500-ID chunks.
    pub async fn restore_from_trash(&self, asset_ids: &[String]) -> AppResult<()> {
        if asset_ids.is_empty() {
            return Ok(());
        }
        let url = format!("{}/api/trash/restore/assets", self.base_url);
        for chunk in asset_ids.chunks(500) {
            let resp = self
                .http
                .post(&url)
                .json(&json!({ "ids": chunk }))
                .send()
                .await
                .map_err(|e| AppError::Immich(format!("POST /api/trash/restore/assets failed: {e}")))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Immich(format!(
                    "POST /api/trash/restore/assets returned {status}: {body}"
                )));
            }
        }
        Ok(())
    }

    /// Adds assets to a specific Immich album in 500-ID chunks (`PUT /api/albums/{album_id}/assets`).
    /// Used before soft-deleting duplicate copies so kept originals inherit all album memberships.
    pub async fn add_assets_to_album(
        &self,
        album_id: &str,
        asset_ids: &[String],
    ) -> AppResult<()> {
        let confirmed = self.add_assets_to_album_per_item(album_id, asset_ids).await?;
        if asset_ids.iter().any(|id| !confirmed.contains(id)) {
            return Err(AppError::Conflict(format!(
                "相册 {album_id} 未确认全部迁移"
            )));
        }
        Ok(())
    }

    /// Adds assets to an album in 500-ID chunks and returns the exact subset of asset IDs
    /// confirmed with `success: true` in Immich's response.
    pub async fn add_assets_to_album_per_item(
        &self,
        album_id: &str,
        asset_ids: &[String],
    ) -> AppResult<std::collections::HashSet<String>> {
        let mut confirmed = std::collections::HashSet::with_capacity(asset_ids.len());
        if asset_ids.is_empty() {
            return Ok(confirmed);
        }
        let url = format!("{}/api/albums/{}/assets", self.base_url, album_id);
        for chunk in asset_ids.chunks(500) {
            let resp = self
                .http
                .put(&url)
                .json(&json!({ "ids": chunk }))
                .send()
                .await
                .map_err(|e| {
                    AppError::Immich(format!("PUT /api/albums/{album_id}/assets failed: {e}"))
                })?;
            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Immich(format!(
                    "PUT /api/albums/{album_id}/assets returned {status}: {body}"
                )));
            }
            let results: Vec<serde_json::Value> = resp
                .json()
                .await
                .map_err(|e| AppError::Immich(format!("相册迁移未确认: {e}")))?;
            for r in &results {
                if r["success"].as_bool() == Some(true)
                    && let Some(id) = r["id"].as_str()
                    && chunk.iter().any(|c| c == id)
                {
                    confirmed.insert(id.to_string());
                }
            }
        }
        Ok(confirmed)
    }

    /// Updates an asset's `dateTimeOriginal` in Immich via `PUT /api/assets/{id}` without
    /// modifying the original file bytes (Immich updates its DB and XMP sidecar).
    pub async fn update_asset_datetime(
        &self,
        asset_id: &str,
        iso_datetime: &str,
    ) -> AppResult<()> {
        let url = format!("{}/api/assets/{}", self.base_url, asset_id);
        let resp = self
            .http
            .put(&url)
            .json(&json!({
                "dateTimeOriginal": iso_datetime
            }))
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("PUT /api/assets/{asset_id} failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "PUT /api/assets/{asset_id} dateTimeOriginal failed ({status}): {body}"
            )));
        }
        Ok(())
    }

    /// Find or create an Immich album by name (cached) and add an asset to it.
    pub async fn ensure_album_and_add_asset(
        &self,
        album_name: &str,
        asset_id: &str,
    ) -> AppResult<()> {
        let trimmed = album_name.trim();
        if trimmed.is_empty() || trimmed == self.retention_album_name {
            return Ok(());
        }

        let cached_id = self
            .album_cache
            .read()
            .ok()
            .and_then(|m| m.get(trimmed).cloned());

        let album_id = if let Some(id) = cached_id {
            id
        } else {
            let url = format!("{}/api/albums", self.base_url);
            let resp = self
                .http
                .get(&url)
                .send()
                .await
                .map_err(|e| AppError::Immich(format!("GET /api/albums failed: {e}")))?;

            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct AlbumDto {
                id: String,
                album_name: String,
            }

            let mut found_id = None;
            if resp.status().is_success()
                && let Ok(albums) = resp.json::<Vec<AlbumDto>>().await {
                    if let Ok(mut cache) = self.album_cache.write() {
                        for a in &albums {
                            cache.insert(a.album_name.clone(), a.id.clone());
                        }
                    }
                    found_id = albums
                        .into_iter()
                        .find(|a| a.album_name == trimmed)
                        .map(|a| a.id);
                }

            if let Some(id) = found_id {
                id
            } else {
                let create_resp = self
                    .http
                    .post(&url)
                    .json(&json!({ "albumName": trimmed }))
                    .send()
                    .await
                    .map_err(|e| AppError::Immich(format!("POST /api/albums failed: {e}")))?;
                if !create_resp.status().is_success() {
                    let status = create_resp.status();
                    let body = create_resp.text().await.unwrap_or_default();
                    return Err(AppError::Immich(format!(
                        "POST /api/albums ({trimmed}) returned {status}: {body}"
                    )));
                }
                let created: AlbumDto = create_resp
                    .json()
                    .await
                    .map_err(|e| AppError::Immich(format!("parse created album failed: {e}")))?;
                if let Ok(mut cache) = self.album_cache.write() {
                    cache.insert(created.album_name.clone(), created.id.clone());
                }
                created.id
            }
        };

        let put_url = format!("{}/api/albums/{}/assets", self.base_url, album_id);
        let put_resp = self
            .http
            .put(&put_url)
            .json(&json!({ "ids": [asset_id] }))
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("PUT /api/albums/{album_id}/assets failed: {e}")))?;
        if !put_resp.status().is_success() {
            let status = put_resp.status();
            let body = put_resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "PUT /api/albums/{album_id}/assets returned {status}: {body}"
            )));
        }
        Ok(())
    }

    /// Build a deterministic `immich_asset_id -> album_name` mapping for all non-retention Immich albums.
    /// Specific albums (e.g. `Screenshots`, custom albums) take priority over generic catch-all albums
    /// (e.g. `Camera`, `Recents`), and smaller albums take priority over larger catch-all albums.
    pub async fn fetch_asset_album_map(
        &self,
    ) -> AppResult<(std::collections::HashMap<String, String>, bool)> {
        let mut complete = true;
        let mut map = std::collections::HashMap::new();
        let url = format!("{}/api/albums", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| AppError::Immich(format!("相册列表不可用: {e}")))?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AlbumListItem {
            id: String,
            album_name: String,
            #[serde(default)]
            asset_count: usize,
        }
        let mut albums: Vec<AlbumListItem> = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("相册列表解析失败: {e}")))?;

        fn is_generic_album(name: &str) -> bool {
            let lower = name.trim().to_lowercase();
            matches!(
                lower.as_str(),
                "camera" | "recents" | "all" | "all photos" | "backup" | "dcim" | "相机" | "最近项目" | "所有照片"
            )
        }

        // Priority order:
        // 1. Specific albums before generic catch-all albums (e.g. Screenshots before Camera)
        // 2. Smaller albums before larger albums (more specific wins)
        // 3. Alphabetical tie-breaker for determinism
        albums.sort_by(|a, b| {
            is_generic_album(&a.album_name)
                .cmp(&is_generic_album(&b.album_name))
                .then_with(|| a.asset_count.cmp(&b.asset_count))
                .then_with(|| a.album_name.cmp(&b.album_name))
        });

        let ret_id = self.cached_retention_album_id();
        let mut album_count = 0usize;
        for album in albums {
            let is_retention = match ret_id.as_deref() {
                Some(rid) => album.id == rid,
                None => album.album_name == self.retention_album_name,
            };
            if is_retention {
                continue;
            }

            let asset_ids = self
                .fetch_album_asset_ids(&album.id, &album.album_name)
                .await;

            if asset_ids
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                != album.asset_count
            {
                complete = false;
                tracing::warn!("相册 {} 成员不完整，保留已有映射", album.id);
            }
            let mut assigned = 0usize;
            let total_in_album = asset_ids.len();
            for aid in asset_ids {
                if let std::collections::hash_map::Entry::Vacant(e) = map.entry(aid) {
                    e.insert(album.album_name.clone());
                    assigned += 1;
                }
            }
            album_count += 1;
            tracing::info!(
                "bootstrap album '{}' (reported={}, fetched={}) assigned {} assets",
                album.album_name,
                album.asset_count,
                total_in_album,
                assigned
            );
        }

        tracing::info!(
            "bootstrap album mapping complete: {} albums, {} total assets mapped",
            album_count,
            map.len()
        );
        Ok((map, complete))
    }

    /// Build a full `immich_asset_id -> Vec<DedupAlbumRef>` mapping containing EVERY non-retention
    /// Immich album an asset belongs to, so Safe Deduplication can preserve multi-album originals
    /// and migrate albums from deleted copies before soft-deletion.
    pub async fn fetch_full_asset_albums_map(
        &self,
    ) -> AppResult<std::collections::HashMap<String, Vec<crate::models::DedupAlbumRef>>> {
        let mut map: std::collections::HashMap<String, Vec<crate::models::DedupAlbumRef>> =
            std::collections::HashMap::new();
        let url = format!("{}/api/albums", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| AppError::Immich(format!("相册列表不可用，停止去重: {e}")))?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AlbumListItem {
            id: String,
            album_name: String,
            asset_count: usize,
        }
        let albums: Vec<AlbumListItem> = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("无法验证相册数量: {e}")))?;
        let ret_id = self.cached_retention_album_id();
        for album in albums {
            let is_retention = match ret_id.as_deref() {
                Some(rid) => album.id == rid,
                None => album.album_name == self.retention_album_name,
            };
            if is_retention {
                continue;
            }
            let asset_ids = self
                .fetch_album_asset_ids(&album.id, &album.album_name)
                .await;
            if asset_ids
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                != album.asset_count
            {
                return Err(AppError::Conflict(format!(
                    "相册 {} 成员不完整，停止去重",
                    album.id
                )));
            }
            let album_ref = crate::models::DedupAlbumRef {
                id: album.id.clone(),
                name: album.album_name.clone(),
            };
            for aid in asset_ids {
                let list = map.entry(aid).or_default();
                if !list.iter().any(|x| x.id == album_ref.id) {
                    list.push(album_ref.clone());
                }
            }
        }
        Ok(map)
    }

    /// Targeted per-asset album membership lookup for small/single-group dedup executions.
    /// Uses `GET /api/albums?assetId={id}` with bounded concurrency (4) after verifying once via
    /// a nil-UUID sentinel probe that the server actually filters by `assetId` (automatically
    /// falling back to [`Self::fetch_full_asset_albums_map`] for bulk runs or mocks/versions that
    /// ignore the query parameter). Fails closed on any HTTP or parse error.
    pub async fn fetch_albums_for_assets(
        &self,
        asset_ids: &[String],
    ) -> AppResult<std::collections::HashMap<String, Vec<crate::models::DedupAlbumRef>>> {
        use futures_util::stream::{self, StreamExt};

        let mut seen = std::collections::HashSet::new();
        let unique_ids: Vec<String> = asset_ids
            .iter()
            .filter(|id| !id.is_empty() && seen.insert((*id).clone()))
            .cloned()
            .collect();
        if unique_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        if unique_ids.len() > 40 {
            return self.fetch_full_asset_albums_map().await;
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AlbumShortItem {
            id: String,
            album_name: String,
        }

        let supported = if let Some(&cached) = self.album_asset_filter_supported.get() {
            cached
        } else {
            let list_url = format!("{}/api/albums", self.base_url);
            let all_resp = self
                .http
                .get(&list_url)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| AppError::Immich(format!("相册列表不可用，停止去重: {e}")))?;
            let all_albums: Vec<AlbumShortItem> = all_resp
                .json()
                .await
                .map_err(|e| AppError::Immich(format!("无法验证相册数量: {e}")))?;
            if all_albums.is_empty() {
                return Ok(std::collections::HashMap::new());
            }

            // Valid-UUIDv4 sentinel probe: Immich v4 requires UUIDv4 for `?assetId=` and returns `[]`,
            // whereas naive mocks or gateways ignoring `?assetId=` return non-empty albums.
            let probe_url = format!("{list_url}?assetId=00000000-0000-4000-8000-000000000001");
            let probe_resp = self.http.get(&probe_url).send().await;
            let ok_filtered = match probe_resp {
                Ok(r) if r.status().is_success() => r
                    .json::<Vec<AlbumShortItem>>()
                    .await
                    .map(|v| v.is_empty())
                    .unwrap_or(false),
                _ => false,
            };
            let _ = self.album_asset_filter_supported.set(ok_filtered);
            ok_filtered
        };

        if !supported {
            return self.fetch_full_asset_albums_map().await;
        }

        let ret_id = self.cached_retention_album_id();
        let ret_name = self.retention_album_name.clone();
        let list_url = format!("{}/api/albums", self.base_url);

        let pairs: Vec<AppResult<(String, Vec<crate::models::DedupAlbumRef>)>> =
            stream::iter(unique_ids)
                .map(|aid| {
                    let http = self.http.clone();
                    let url = list_url.clone();
                    let ret_id = ret_id.clone();
                    let ret_name = ret_name.clone();
                    async move {
                        let mut encoded = String::with_capacity(aid.len());
                        for b in aid.bytes() {
                            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                                encoded.push(b as char);
                            } else {
                                encoded.push_str(&format!("%{b:02X}"));
                            }
                        }
                        let asset_url = format!("{url}?assetId={encoded}");
                        let resp = http
                            .get(&asset_url)
                            .send()
                            .await
                            .and_then(|r| r.error_for_status())
                            .map_err(|e| {
                                AppError::Immich(format!("查询资产 {aid} 所属相册失败: {e}"))
                            })?;
                        let items: Vec<AlbumShortItem> = resp.json().await.map_err(|e| {
                            AppError::Immich(format!("解析资产 {aid} 所属相册失败: {e}"))
                        })?;
                        let mut refs = Vec::new();
                        for alb in items {
                            let is_retention = match ret_id.as_deref() {
                                Some(rid) => alb.id == rid,
                                None => alb.album_name == ret_name,
                            };
                            if is_retention {
                                continue;
                            }
                            if !refs.iter().any(|x: &crate::models::DedupAlbumRef| x.id == alb.id) {
                                refs.push(crate::models::DedupAlbumRef {
                                    id: alb.id,
                                    name: alb.album_name,
                                });
                            }
                        }
                        Ok((aid, refs))
                    }
                })
                .buffer_unordered(4)
                .collect()
                .await;

        let mut map = std::collections::HashMap::with_capacity(pairs.len());
        for res in pairs {
            let (aid, refs) = res?;
            if !refs.is_empty() {
                map.insert(aid, refs);
            }
        }
        Ok(map)
    }

    /// Fetch Immich's native AI duplicate groups via `GET /api/duplicates`.
    /// Gracefully returns an empty list on 404/405 for older Immich versions.
    pub async fn fetch_duplicates(&self) -> AppResult<Vec<ImmichDuplicateGroup>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawDupAsset {
            id: String,
            #[serde(rename = "type", default)]
            asset_type: String,
            #[serde(default)]
            original_file_name: String,
            #[serde(default)]
            file_created_at: Option<String>,
            #[serde(default)]
            local_date_time: Option<String>,
            #[serde(default)]
            is_trashed: Option<bool>,
            #[serde(default)]
            exif_info: Option<ImmichExifDto>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawDupGroup {
            duplicate_id: String,
            #[serde(default)]
            assets: Vec<RawDupAsset>,
        }

        let url = format!("{}/api/duplicates", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("GET /api/duplicates failed: {e}")))?;

        if resp.status() == StatusCode::NOT_FOUND || resp.status() == StatusCode::METHOD_NOT_ALLOWED
        {
            return Ok(Vec::new());
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "GET /api/duplicates returned {status}: {body}"
            )));
        }

        let raw_groups: Vec<RawDupGroup> = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("parse /api/duplicates failed: {e}")))?;

        let mut out = Vec::with_capacity(raw_groups.len());
        for g in raw_groups {
            let mut assets = Vec::with_capacity(g.assets.len());
            for a in g.assets {
                if a.is_trashed.unwrap_or(false) {
                    continue;
                }
                let media_type = MediaType::from_db(&a.asset_type);
                let (taken_at, tz_offset_seconds, exif_status) = resolve_immich_exif_meta(
                    media_type,
                    a.exif_info.as_ref(),
                    a.file_created_at.as_deref(),
                    a.local_date_time.as_deref(),
                    0,
                );
                let file_size = a
                    .exif_info
                    .as_ref()
                    .and_then(|e| e.file_size_in_byte)
                    .unwrap_or(0);
                let width = a
                    .exif_info
                    .as_ref()
                    .and_then(|e| e.exif_image_width)
                    .unwrap_or(0);
                let height = a
                    .exif_info
                    .as_ref()
                    .and_then(|e| e.exif_image_height)
                    .unwrap_or(0);
                assets.push(ImmichDuplicateAsset {
                    id: a.id,
                    original_filename: a.original_file_name,
                    media_type,
                    file_size,
                    width,
                    height,
                    taken_at,
                    tz_offset_seconds,
                    exif_status,
                });
            }
            if assets.len() >= 2 {
                out.push(ImmichDuplicateGroup {
                    duplicate_id: g.duplicate_id,
                    assets,
                });
            }
        }
        Ok(out)
    }

    /// Fetch all asset IDs belonging to an album across Immich v1/v2/v3 (including v3.4+).
    ///
    /// - Strategy 1: Album-scoped timeline (`GET /api/timeline/buckets?albumId={id}` +
    ///   `GET /api/timeline/bucket`), normalizing date-only `YYYY-MM-DD` bucket IDs returned by
    ///   Immich v3.3+/v3.4 to `YYYY-MM-DDT00:00:00.000Z` (with fallback to raw value).
    /// - Strategy 2: Paginated `POST /api/search/metadata` filtered by `albumIds`.
    /// - Strategy 3: Embedded `assets` array on `GET /api/albums/{id}` (Immich v1/v2).
    async fn fetch_album_asset_ids(&self, album_id: &str, album_name: &str) -> Vec<String> {
        // 1. Primary path (Immich v3 & v1.133+/v2): album-scoped timeline buckets
        if let Some(ids) = self
            .fetch_album_asset_ids_via_timeline(album_id, album_name)
            .await
            && !ids.is_empty() {
                return ids;
            }

        // 2. Fallback path: GET /api/albums/{id} embedded `assets` (Immich v1/v2)
        let detail_url = format!("{}/api/albums/{}", self.base_url, album_id);
        if let Ok(r) = self.http.get(&detail_url).send().await
            && r.status().is_success() {
                #[derive(Deserialize)]
                struct AlbumAssetRef {
                    id: String,
                }
                #[derive(Deserialize)]
                struct AlbumDetail {
                    #[serde(default)]
                    assets: Vec<AlbumAssetRef>,
                }
                if let Ok(detail) = r.json::<AlbumDetail>().await
                    && !detail.assets.is_empty() {
                        return detail.assets.into_iter().map(|a| a.id).collect();
                    }
            }

        // 3. Final fallback: POST /api/search/metadata filtered by albumIds
        if let Some(ids) = self
            .fetch_album_asset_ids_via_search(album_id, album_name)
            .await
            && !ids.is_empty() {
                return ids;
            }

        Vec::new()
    }

    async fn fetch_album_asset_ids_via_timeline(
        &self,
        album_id: &str,
        album_name: &str,
    ) -> Option<Vec<String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct BucketMeta {
            time_bucket: String,
        }

        // Try v3 format first (no `size` param), then v1/v2 format (`size=MONTH`).
        let mut use_size_month = false;
        let v3_buckets_url = format!("{}/api/timeline/buckets?albumId={}", self.base_url, album_id);
        let buckets_resp = match self.http.get(&v3_buckets_url).send().await {
            Ok(r) if r.status().is_success() => r,
            first_err => {
                if let Ok(r) = first_err {
                    let st = r.status();
                    let body = r.text().await.unwrap_or_default();
                    tracing::debug!(
                        "GET /api/timeline/buckets?albumId={} ('{}') returned {}: {}, retrying with size=MONTH",
                        album_id,
                        album_name,
                        st,
                        &body[..body.len().min(200)]
                    );
                }
                use_size_month = true;
                let legacy_buckets_url = format!(
                    "{}/api/timeline/buckets?size=MONTH&albumId={}",
                    self.base_url, album_id
                );
                match self.http.get(&legacy_buckets_url).send().await {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        let st = r.status();
                        let body = r.text().await.unwrap_or_default();
                        tracing::warn!(
                            "GET /api/timeline/buckets ('{}') returned {}: {}",
                            album_name,
                            st,
                            &body[..body.len().min(200)]
                        );
                        return None;
                    }
                    Err(e) => {
                        tracing::warn!("GET /api/timeline/buckets ('{}') failed: {e}", album_name);
                        return None;
                    }
                }
            }
        };

        let buckets: Vec<BucketMeta> = match buckets_resp.json().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    "failed to parse album timeline buckets '{}' ({}): {e}",
                    album_name,
                    album_id
                );
                return None;
            }
        };

        if buckets.is_empty() {
            return Some(Vec::new());
        }

        let mut ids = Vec::new();
        for b in buckets {
            let candidates = candidate_time_buckets(&b.time_bucket);
            let mut bucket_ids = Vec::new();
            let mut last_err: Option<String> = None;

            for tb in &candidates {
                let encoded_tb = tb.replace('+', "%2B");
                let bucket_url = if use_size_month {
                    format!(
                        "{}/api/timeline/bucket?size=MONTH&albumId={}&timeBucket={}",
                        self.base_url, album_id, encoded_tb
                    )
                } else {
                    format!(
                        "{}/api/timeline/bucket?albumId={}&timeBucket={}",
                        self.base_url, album_id, encoded_tb
                    )
                };

                match self.http.get(&bucket_url).send().await {
                    Ok(r) if r.status().is_success() => match r.json::<serde_json::Value>().await {
                        Ok(val) => {
                            let extracted = extract_ids_from_bucket_json(&val);
                            if !extracted.is_empty() {
                                bucket_ids = extracted;
                                break;
                            }
                            last_err = Some(format!("200 OK but 0 IDs for timeBucket={tb}"));
                        }
                        Err(e) => {
                            last_err = Some(format!("parse error for timeBucket={tb}: {e}"));
                        }
                    },
                    Ok(r) => {
                        let st = r.status();
                        let body = r.text().await.unwrap_or_default();
                        last_err = Some(format!(
                            "HTTP {st} for timeBucket={tb}: {}",
                            &body[..body.len().min(160)]
                        ));
                    }
                    Err(e) => {
                        last_err = Some(format!("request error for timeBucket={tb}: {e}"));
                    }
                }
            }

            if bucket_ids.is_empty() {
                if let Some(err) = last_err {
                    tracing::warn!(
                        "GET /api/timeline/bucket album='{}' raw_bucket='{}' yielded 0 IDs ({err})",
                        album_name,
                        b.time_bucket
                    );
                }
            } else {
                ids.extend(bucket_ids);
            }
        }

        Some(ids)
    }

    async fn fetch_album_asset_ids_via_search(
        &self,
        album_id: &str,
        album_name: &str,
    ) -> Option<Vec<String>> {
        #[derive(Deserialize)]
        struct SearchIdItem {
            id: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SearchPage {
            #[serde(default)]
            items: Vec<SearchIdItem>,
            #[serde(default)]
            next_page: Option<serde_json::Value>,
        }
        #[derive(Deserialize)]
        struct SearchResp {
            assets: SearchPage,
        }

        let url = format!("{}/api/search/metadata", self.base_url);
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut page: u64 = 1;

        loop {
            let payload = json!({
                "albumIds": [album_id],
                "page": page,
                "size": 1000,
                "withDeleted": false
            });
            let resp = match self.http.post(&url).json(&payload).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => return None,
            };
            let parsed: SearchResp = match resp.json().await {
                Ok(p) => p,
                Err(_) => return None,
            };
            let count = parsed.assets.items.len();
            for item in parsed.assets.items {
                if seen.insert(item.id.clone()) {
                    out.push(item.id);
                }
            }
            let next = parsed.assets.next_page.and_then(|v| match v {
                serde_json::Value::Number(n) => n.as_u64(),
                serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
                _ => None,
            });
            match next {
                Some(np) if np > page && count > 0 && page < 10_000 => page = np,
                _ => break,
            }
        }

        if !out.is_empty() {
            tracing::info!(
                "bootstrap album '{}' resolved {} assets via /api/search/metadata fallback",
                album_name,
                out.len()
            );
        }
        Some(out)
    }

    pub async fn bulk_upload_check(
        &self,
        items: &[(String, String)], // (local_id, sha1_hex)
    ) -> AppResult<Vec<BulkCheckMatch>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        #[derive(Serialize)]
        struct CheckEntry<'a> {
            id: &'a str,
            checksum: &'a str,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct CheckResultItem {
            id: String,
            action: String,
            asset_id: Option<String>,
        }
        #[derive(Deserialize)]
        struct CheckResponse {
            results: Vec<CheckResultItem>,
        }

        let url = format!("{}/api/assets/bulk-upload-check", self.base_url);
        let mut matched = Vec::new();

        for chunk in items.chunks(500) {
            let assets: Vec<CheckEntry<'_>> = chunk
                .iter()
                .map(|(lid, sha)| CheckEntry {
                    id: lid.as_str(),
                    checksum: sha.as_str(),
                })
                .collect();

            let resp = self
                .http
                .post(&url)
                .json(&json!({ "assets": assets }))
                .send()
                .await
                .map_err(|e| AppError::Immich(format!("bulk-upload-check failed: {e}")))?;

            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Immich(format!(
                    "bulk-upload-check returned {status}: {body}"
                )));
            }

            let parsed: CheckResponse = resp
                .json()
                .await
                .map_err(|e| AppError::Immich(format!("parse bulk-upload-check failed: {e}")))?;

            for r in parsed.results {
                if r.action == "reject"
                    && let Some(asset_id) = r.asset_id {
                        matched.push(BulkCheckMatch {
                            local_id: r.id,
                            immich_asset_id: asset_id,
                        });
                    }
            }
        }

        Ok(matched)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upload_asset_file(
        &self,
        file_path: &Path,
        filename: &str,
        mime_type: &str,
        device_id: &str,
        device_asset_id: &str,
        file_created_at: DateTime<Utc>,
        file_modified_at: DateTime<Utc>,
        live_photo_video_id: Option<&str>,
    ) -> AppResult<ImmichUploadOutcome> {
        let file = File::open(file_path).await?;
        let file_len = file.metadata().await?.len();
        let stream = ReaderStream::with_capacity(file, 256 * 1024);
        let body = Body::wrap_stream(stream);

        let file_part = multipart::Part::stream_with_length(body, file_len)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .map_err(|e| AppError::BadRequest(format!("无效文件类型: {e}")))?;

        let is_v3 = self
            .detect_server_info()
            .await
            .map(|i| i.is_v3)
            .unwrap_or(false);

        let mut form = if is_v3 {
            multipart::Form::new()
                .text("filename", filename.to_string())
                .text("fileCreatedAt", file_created_at.to_rfc3339())
                .text("fileModifiedAt", file_modified_at.to_rfc3339())
        } else {
            multipart::Form::new()
                .text("deviceAssetId", device_asset_id.to_string())
                .text("deviceId", device_id.to_string())
                .text("fileCreatedAt", file_created_at.to_rfc3339())
                .text("fileModifiedAt", file_modified_at.to_rfc3339())
        };
        if let Some(lp_vid) = live_photo_video_id
            && !lp_vid.trim().is_empty()
        {
            form = form.text("livePhotoVideoId", lp_vid.trim().to_string());
        }
        let form = form.part("assetData", file_part);

        let url = format!("{}/api/assets", self.base_url);
        let resp = self
            .http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("POST /api/assets failed: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body_text = resp.text().await.unwrap_or_default();
            return Err(AppError::Immich(format!(
                "POST /api/assets failed ({status}): {body_text}"
            )));
        }

        #[derive(Deserialize)]
        struct UploadResp {
            id: String,
            #[serde(default)]
            status: Option<String>,
            #[serde(default)]
            duplicate: Option<bool>,
        }
        let parsed: UploadResp = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("parse upload response failed: {e}")))?;

        let duplicate = parsed.duplicate.unwrap_or(false)
            || parsed.status.as_deref() == Some("duplicate")
            || status == StatusCode::OK;

        Ok(ImmichUploadOutcome {
            id: parsed.id,
            duplicate,
        })
    }

    pub async fn get_asset_info(&self, asset_id: &str) -> AppResult<Option<ImmichAssetSummary>> {
        let url = format!("{}/api/assets/{}", self.base_url, asset_id);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("GET /api/assets/{asset_id} failed: {e}")))?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(AppError::Immich(format!(
                "GET /api/assets/{asset_id} returned {}",
                resp.status()
            )));
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AssetDto {
            id: String,
            #[serde(default)]
            checksum: String,
            #[serde(rename = "type", default)]
            asset_type: String,
            #[serde(default)]
            original_mime_type: Option<String>,
            #[serde(default)]
            original_file_name: String,
            #[serde(default)]
            file_created_at: Option<String>,
            #[serde(default)]
            local_date_time: Option<String>,
            #[serde(default)]
            is_archived: Option<bool>,
            #[serde(default)]
            visibility: Option<String>,
            #[serde(default)]
            is_trashed: Option<bool>,
            #[serde(default)]
            live_photo_video_id: Option<String>,
            #[serde(default)]
            exif_info: Option<ImmichExifDto>,
        }

        let dto: AssetDto = resp
            .json()
            .await
            .map_err(|e| AppError::Immich(format!("parse asset info failed: {e}")))?;

        let raw_sha1 = normalize_immich_checksum(&dto.checksum);
        let media_type = MediaType::from_db(&dto.asset_type);
        let (taken_at, tz_offset_seconds, exif_status) = resolve_immich_exif_meta(
            media_type,
            dto.exif_info.as_ref(),
            dto.file_created_at.as_deref(),
            dto.local_date_time.as_deref(),
            Utc::now().timestamp(),
        );

        let is_archived = dto
            .visibility
            .as_deref()
            .map(|v| v.eq_ignore_ascii_case("archive"))
            .or(dto.is_archived)
            .unwrap_or(false);
        let global_status = if dto.is_trashed.unwrap_or(false) {
            GlobalStatus::Trashed
        } else if is_archived {
            GlobalStatus::ArchivedRetention
        } else {
            GlobalStatus::Active
        };

        let mime_type = dto
            .original_mime_type
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| infer_mime_type(&dto.original_file_name, media_type));

        Ok(Some(ImmichAssetSummary {
            id: dto.id,
            raw_sha1,
            media_type,
            mime_type,
            original_filename: dto.original_file_name,
            file_size: dto
                .exif_info
                .and_then(|e| e.file_size_in_byte)
                .unwrap_or(0),
            taken_at,
            tz_offset_seconds,
            exif_status,
            global_status,
            live_photo_video_id: dto.live_photo_video_id,
            album_name: None,
        }))
    }

    /// Stream original asset bytes directly from Immich.
    pub async fn download_original(&self, asset_id: &str) -> AppResult<Response> {
        let url = format!("{}/api/assets/{}/original", self.base_url, asset_id);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("GET original failed: {e}")))?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!("immich asset {asset_id} not found")));
        }
        if !resp.status().is_success() {
            return Err(AppError::Immich(format!(
                "GET /api/assets/{asset_id}/original returned {}",
                resp.status()
            )));
        }
        Ok(resp)
    }

    /// Stream thumbnail bytes (`thumbnail` or `preview`) directly from Immich for fast gallery previews.
    pub async fn download_thumbnail(&self, asset_id: &str, size: &str) -> AppResult<Response> {
        let clean_size = match size {
            "preview" => "preview",
            _ => "thumbnail",
        };
        let url = format!(
            "{}/api/assets/{}/thumbnail?size={}",
            self.base_url, asset_id, clean_size
        );
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Immich(format!("GET thumbnail failed: {e}")))?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!("immich thumbnail {asset_id} not found")));
        }
        if !resp.status().is_success() {
            return Err(AppError::Immich(format!(
                "GET /api/assets/{asset_id}/thumbnail returned {}",
                resp.status()
            )));
        }
        Ok(resp)
    }

    /// Bootstrap all existing assets from Immich with full metadata (filename, MIME, size, SHA-1, EXIF, album_name).
    /// Uses paginated `POST /api/search/metadata`, falling back to `/api/timeline/buckets` if unsupported.
    pub async fn fetch_all_timeline_assets(&self) -> AppResult<(Vec<ImmichAssetSummary>, bool)> {
        let mut assets = match self.fetch_all_assets_via_search_metadata().await {
            Ok(Some(list)) => list,
            Ok(None) => self.fetch_all_assets_via_timeline_buckets().await?,
            Err(e) => return Err(e),
        };

        let complete = match self.fetch_asset_album_map().await {
            Ok((album_map, complete)) => {
                for a in &mut assets {
                    a.album_name = album_map.get(&a.id).cloned();
                }
                complete
            }
            Err(e) => {
                tracing::warn!("保留原有相册映射: {e}");
                false
            }
        };
        Ok((assets, complete))
    }

    async fn fetch_all_assets_via_search_metadata(
        &self,
    ) -> AppResult<Option<Vec<ImmichAssetSummary>>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SearchAssetItemDto {
            id: String,
            #[serde(default)]
            checksum: String,
            #[serde(rename = "type", default)]
            asset_type: String,
            #[serde(default)]
            original_mime_type: Option<String>,
            #[serde(default)]
            original_file_name: String,
            #[serde(default)]
            file_created_at: Option<String>,
            #[serde(default)]
            local_date_time: Option<String>,
            #[serde(default)]
            is_archived: Option<bool>,
            #[serde(default)]
            visibility: Option<String>,
            #[serde(default)]
            is_trashed: Option<bool>,
            #[serde(default)]
            live_photo_video_id: Option<String>,
            #[serde(default)]
            exif_info: Option<ImmichExifDto>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SearchAssetsPageDto {
            #[serde(default)]
            items: Vec<SearchAssetItemDto>,
            #[serde(default)]
            next_page: Option<serde_json::Value>,
        }
        #[derive(Deserialize)]
        struct SearchMetadataResp {
            assets: SearchAssetsPageDto,
        }

        let info = self.detect_server_info().await?;
        let url = format!("{}/api/search/metadata", self.base_url);
        let mut out = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();

        for is_archive in [false, true] {
            let mut page: u64 = 1;
            loop {
                let payload = if info.uses_visibility_api {
                    json!({
                        "page": page,
                        "size": 1000,
                        "withExif": true,
                        "withDeleted": false,
                        "visibility": if is_archive { "archive" } else { "timeline" }
                    })
                } else {
                    json!({
                        "page": page,
                        "size": 1000,
                        "withExif": true,
                        "withDeleted": false,
                        "isArchived": is_archive
                    })
                };

                let resp = self
                    .http
                    .post(&url)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| AppError::Immich(format!("POST /api/search/metadata failed: {e}")))?;

                if resp.status() == StatusCode::NOT_FOUND
                    || resp.status() == StatusCode::METHOD_NOT_ALLOWED
                {
                    return Ok(None);
                }
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(AppError::Immich(format!(
                        "POST /api/search/metadata returned {status}: {body}"
                    )));
                }

                let parsed: SearchMetadataResp = resp.json().await.map_err(|e| {
                    AppError::Immich(format!("parse /api/search/metadata failed: {e}"))
                })?;

                let item_count = parsed.assets.items.len();
                for dto in parsed.assets.items {
                    if dto.is_trashed.unwrap_or(false) || !seen_ids.insert(dto.id.clone()) {
                        continue;
                    }
                    let raw_sha1 = normalize_immich_checksum(&dto.checksum);
                    let media_type = MediaType::from_db(&dto.asset_type);
                    let (taken_at, tz_offset_seconds, exif_status) = resolve_immich_exif_meta(
                        media_type,
                        dto.exif_info.as_ref(),
                        dto.file_created_at.as_deref(),
                        dto.local_date_time.as_deref(),
                        0,
                    );

                    let archived = dto
                        .visibility
                        .as_deref()
                        .map(|v| v.eq_ignore_ascii_case("archive"))
                        .or(dto.is_archived)
                        .unwrap_or(is_archive);
                    let global_status = if archived {
                        GlobalStatus::ArchivedRetention
                    } else {
                        GlobalStatus::Active
                    };

                    let filename = if dto.original_file_name.trim().is_empty() {
                        format!(
                            "{}.{}",
                            dto.id,
                            if media_type == MediaType::Video { "mp4" } else { "jpg" }
                        )
                    } else {
                        dto.original_file_name
                    };
                    let mime_type = dto
                        .original_mime_type
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| infer_mime_type(&filename, media_type));

                    out.push(ImmichAssetSummary {
                        id: dto.id,
                        raw_sha1,
                        media_type,
                        mime_type,
                        original_filename: filename,
                        file_size: dto
                            .exif_info
                            .and_then(|e| e.file_size_in_byte)
                            .unwrap_or(0),
                        taken_at,
                        tz_offset_seconds,
                        exif_status,
                        global_status,
                        live_photo_video_id: dto.live_photo_video_id,
                        album_name: None,
                    });
                }

                let has_next = parsed.assets.next_page.is_some();
                let next = parsed.assets.next_page.and_then(|v| match v {
                    serde_json::Value::Number(n) => n.as_u64(),
                    serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
                    _ => None,
                });

                match next {
                    Some(next_p) if next_p == page + 1 && item_count > 0 && page < 10_000 => {
                        page = next_p;
                    }
                    None if !has_next => break,
                    _ => return Err(AppError::Immich("对账分页异常，已停止更新".into())),
                }
            }
        }

        Ok(Some(out))
    }

    async fn fetch_all_assets_via_timeline_buckets(&self) -> AppResult<Vec<ImmichAssetSummary>> {
        let mut out = Vec::new();
        for visibility in ["timeline", "archive"] {
            let buckets_url = format!(
                "{}/api/timeline/buckets?visibility={visibility}&isTrashed=false&order=ASC",
                self.base_url
            );
            let resp = self
                .http
                .get(&buckets_url)
                .send()
                .await
                .map_err(|e| AppError::Immich(format!("GET timeline buckets failed: {e}")))?;

            if !resp.status().is_success() {
                return Err(AppError::Immich(format!(
                    "GET timeline buckets ({visibility}) returned {}",
                    resp.status()
                )));
            }

            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct BucketMeta {
                time_bucket: String,
            }
            let buckets: Vec<BucketMeta> = resp
                .json()
                .await
                .map_err(|e| AppError::Immich(format!("parse buckets failed: {e}")))?;

            for b in buckets {
                let bucket_url = format!(
                    "{}/api/timeline/bucket?timeBucket={}&visibility={visibility}&isTrashed=false&order=ASC",
                    self.base_url, b.time_bucket
                );
                let bresp = self
                    .http
                    .get(&bucket_url)
                    .send()
                    .await
                    .map_err(|e| AppError::Immich(format!("GET timeline bucket failed: {e}")))?;
                if !bresp.status().is_success() {
                    return Err(AppError::Immich(format!(
                        "GET timeline bucket {} returned {}",
                        b.time_bucket,
                        bresp.status()
                    )));
                }

                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct ColumnarBucket {
                    id: Vec<String>,
                    #[serde(default)]
                    file_created_at: Vec<String>,
                    #[serde(default)]
                    is_image: Vec<bool>,
                    #[serde(default)]
                    local_offset_hours: Vec<i32>,
                    #[serde(default)]
                    live_photo_video_id: Vec<Option<String>>,
                }

                let col: ColumnarBucket = bresp
                    .json()
                    .await
                    .map_err(|e| AppError::Immich(format!("parse bucket failed: {e}")))?;

                let status = if visibility == "archive" {
                    GlobalStatus::ArchivedRetention
                } else {
                    GlobalStatus::Active
                };

                for idx in 0..col.id.len() {
                    let taken_at = col
                        .file_created_at
                        .get(idx)
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|d| d.timestamp())
                        .unwrap_or(0);
                    let is_img = col.is_image.get(idx).copied().unwrap_or(true);
                    let tz_secs = col.local_offset_hours.get(idx).copied().map(|h| h * 3600);
                    let lp = col.live_photo_video_id.get(idx).cloned().flatten();

                    out.push(ImmichAssetSummary {
                        id: col.id[idx].clone(),
                        raw_sha1: String::new(),
                        media_type: if is_img {
                            MediaType::Image
                        } else {
                            MediaType::Video
                        },
                        mime_type: if is_img {
                            "image/jpeg".to_string()
                        } else {
                            "video/mp4".to_string()
                        },
                        original_filename: format!(
                            "{}.{}",
                            col.id[idx],
                            if is_img { "jpg" } else { "mp4" }
                        ),
                        file_size: 0,
                        taken_at,
                        tz_offset_seconds: tz_secs,
                        exif_status: ExifStatus::Ok,
                        global_status: status,
                        live_photo_video_id: lp,
                        album_name: None,
                    });
                }
            }
        }

        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct ImmichDuplicateAsset {
    pub id: String,
    pub original_filename: String,
    pub media_type: MediaType,
    pub file_size: i64,
    pub width: u32,
    pub height: u32,
    pub taken_at: i64,
    pub tz_offset_seconds: Option<i32>,
    pub exif_status: ExifStatus,
}

#[derive(Debug, Clone)]
pub struct ImmichDuplicateGroup {
    pub duplicate_id: String,
    pub assets: Vec<ImmichDuplicateAsset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImmichExifDto {
    #[serde(default)]
    file_size_in_byte: Option<i64>,
    #[serde(default)]
    exif_image_width: Option<u32>,
    #[serde(default)]
    exif_image_height: Option<u32>,
    #[serde(default)]
    date_time_original: Option<String>,
    #[serde(default)]
    time_zone: Option<String>,
    #[serde(default)]
    make: Option<serde_json::Value>,
    #[serde(default)]
    model: Option<serde_json::Value>,
    #[serde(default)]
    lens_model: Option<serde_json::Value>,
    #[serde(default)]
    exposure_time: Option<serde_json::Value>,
    #[serde(default)]
    f_number: Option<serde_json::Value>,
    #[serde(default)]
    iso: Option<serde_json::Value>,
    #[serde(default)]
    focal_length: Option<serde_json::Value>,
}

fn json_val_non_empty(v: &Option<serde_json::Value>) -> bool {
    match v {
        Some(serde_json::Value::Null) | None => false,
        Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    }
}

impl ImmichExifDto {
    fn has_camera_metadata(&self) -> bool {
        json_val_non_empty(&self.make)
            || json_val_non_empty(&self.model)
            || json_val_non_empty(&self.lens_model)
            || json_val_non_empty(&self.exposure_time)
            || json_val_non_empty(&self.f_number)
            || json_val_non_empty(&self.iso)
            || json_val_non_empty(&self.focal_length)
    }
}

/// Resolve canonical taken_at, explicit timezone offset, and EXIF status from an Immich asset DTO.
///
/// - Handles IANA timezone names (e.g. `Asia/Shanghai`, `Asia/Tokyo`, `America/New_York`) by
///   deriving the exact offset (including DST) from `localDateTime - taken_at`.
/// - Detects `ExifStatus::MissingExif` accurately on modern Immich (which copies `fileCreatedAt`
///   into `exifInfo.dateTimeOriginal` in UTC even when the image has zero camera EXIF tags).
fn resolve_immich_exif_meta(
    media_type: MediaType,
    exif_info: Option<&ImmichExifDto>,
    file_created_at: Option<&str>,
    local_date_time: Option<&str>,
    default_epoch: i64,
) -> (i64, Option<i32>, ExifStatus) {
    let exif_dt_str = exif_info.and_then(|e| e.date_time_original.as_deref());
    let exif_tz_str = exif_info.and_then(|e| e.time_zone.as_deref());
    let exif_parsed = exif_dt_str.and_then(|s| DateTime::parse_from_rfc3339(s).ok());
    let file_created_parsed = file_created_at.and_then(|s| DateTime::parse_from_rfc3339(s).ok());
    let local_parsed = local_date_time.and_then(|s| DateTime::parse_from_rfc3339(s).ok());

    let taken_at = exif_parsed
        .or(file_created_parsed)
        .or(local_parsed)
        .map(|d| d.timestamp())
        .unwrap_or(default_epoch);

    let tz_offset_seconds = parse_immich_tz_offset(
        exif_tz_str,
        exif_dt_str.or(file_created_at),
        local_parsed.map(|d| d.timestamp()),
        taken_at,
    );

    let exif_status = if media_type == MediaType::Image {
        if exif_parsed.is_none() {
            ExifStatus::MissingExif
        } else {
            let has_cam = exif_info.is_some_and(ImmichExifDto::has_camera_metadata);
            let exif_is_z = exif_dt_str
                .map(|s| {
                    let t = s.trim();
                    t.ends_with('Z') || t.ends_with('z')
                })
                .unwrap_or(false);
            let tz_missing_or_utc = tz_offset_seconds.is_none() || tz_offset_seconds == Some(0);
            let same_as_file_created = match (exif_parsed, file_created_parsed) {
                (Some(e), Some(fc)) => (e.timestamp() - fc.timestamp()).abs() <= 1,
                _ => false,
            };
            if !has_cam && exif_is_z && tz_missing_or_utc && same_as_file_created {
                ExifStatus::MissingExif
            } else {
                ExifStatus::Ok
            }
        }
    } else {
        ExifStatus::Ok
    };

    (taken_at, tz_offset_seconds, exif_status)
}

/// Resolve an explicit timezone offset from Immich's `exifInfo.timeZone`, a non-`Z` RFC3339
/// timestamp, or an IANA timezone name combined with Immich's `localDateTime` wall-clock field.
/// Distinguishes explicit `UTC+00:00` (`Some(0)`) from missing/normalized-to-`Z` timezone (`None`).
fn parse_immich_tz_offset(
    time_zone: Option<&str>,
    rfc3339_str: Option<&str>,
    local_dt_epoch: Option<i64>,
    taken_at_epoch: i64,
) -> Option<i32> {
    if let Some(tz) = time_zone
        && let Some(secs) = crate::exifnorm::parse_tz_offset(tz)
    {
        return Some(secs);
    }
    if let Some(raw) = rfc3339_str {
        let trimmed = raw.trim();
        if !trimmed.ends_with('Z')
            && !trimmed.ends_with('z')
            && let Ok(dt) = DateTime::parse_from_rfc3339(trimmed)
        {
            return Some(dt.offset().local_minus_utc());
        }
    }
    // IANA timezone name (e.g. "Asia/Tokyo", "Asia/Shanghai", "America/New_York"):
    // Immich encodes local wall-clock time as UTC in `localDateTime`, so `local - utc` gives the exact offset.
    if let (Some(tz), Some(local_ep)) = (time_zone, local_dt_epoch)
        && !tz.trim().is_empty()
    {
        let diff = local_ep - taken_at_epoch;
        if diff.abs() <= 14 * 3600 && diff % 900 == 0 {
            return Some(diff as i32);
        }
    }
    None
}

fn infer_mime_type(filename: &str, media_type: MediaType) -> String {
    let lower = filename.to_lowercase();
    if lower.ends_with(".png") {
        "image/png".to_string()
    } else if lower.ends_with(".heic") || lower.ends_with(".heif") {
        "image/heic".to_string()
    } else if lower.ends_with(".webp") {
        "image/webp".to_string()
    } else if lower.ends_with(".gif") {
        "image/gif".to_string()
    } else if lower.ends_with(".mov") {
        "video/quicktime".to_string()
    } else if lower.ends_with(".mkv") {
        "video/x-matroska".to_string()
    } else if lower.ends_with(".webm") {
        "video/webm".to_string()
    } else if media_type == MediaType::Video {
        "video/mp4".to_string()
    } else {
        "image/jpeg".to_string()
    }
}

/// Immich v3.3+/v3.4 `GET /api/timeline/buckets` returns date-only IDs (`YYYY-MM-DD`),
/// whereas `GET /api/timeline/bucket` expects a UTC midnight timestamp (`YYYY-MM-DDT00:00:00.000Z`)
/// (passing a bare date can return 400 or empty rows when Postgres TZ != UTC).
/// Return normalized ISO timestamp first, then raw fallback.
fn candidate_time_buckets(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 10 && !trimmed.contains('T') {
        vec![format!("{trimmed}T00:00:00.000Z"), trimmed.to_string()]
    } else if trimmed.len() >= 10 && trimmed.contains('T') {
        vec![trimmed.to_string(), trimmed[..10].to_string()]
    } else {
        vec![trimmed.to_string()]
    }
}

fn extract_ids_from_bucket_json(val: &serde_json::Value) -> Vec<String> {
    if let Some(arr) = val.as_array() {
        // Legacy array of asset objects: [{ "id": "..." }, ...]
        return arr
            .iter()
            .filter_map(|item| item.get("id").and_then(|v| v.as_str()).map(String::from))
            .collect();
    }
    if let Some(id_arr) = val.get("id").and_then(|v| v.as_array()) {
        // Columnar object (Immich v1.133+ / v2 / v3): { "id": ["...", ...] }
        return id_arr
            .iter()
            .filter_map(|id| id.as_str().map(String::from))
            .collect();
    }
    Vec::new()
}

/// Immich returns checksums either as Base64 (20 bytes -> 28 chars) or 40-char Hex.
/// Normalize everything to lowercase 40-char Hex.
pub fn normalize_immich_checksum(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 40 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return trimmed.to_lowercase();
    }
    use base64::Engine;
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed)
        && bytes.len() == 20 {
            return hex::encode(bytes);
        }
    trimmed.to_lowercase()
}

pub(crate) async fn bounded_body(
    mut response: reqwest::Response,
    limit: usize,
) -> AppResult<bytes::Bytes> {
    let too_large = || AppError::BadRequest(format!("转换文件超过 {} MiB", limit / 1024 / 1024));
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large());
    }
    let mut buf = bytes::BytesMut::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| AppError::Immich(e.to_string()))?
    {
        if chunk.len() > limit - buf.len() {
            return Err(too_large());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}
