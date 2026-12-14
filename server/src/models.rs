use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MediaType {
    Image,
    Video,
}

impl MediaType {
    pub fn as_str(&self) -> &'static str {
        match self {
            MediaType::Image => "IMAGE",
            MediaType::Video => "VIDEO",
        }
    }

    pub fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("VIDEO") {
            MediaType::Video
        } else {
            MediaType::Image
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExifStatus {
    Ok,
    MissingExif,
    VideoTzShifted,
}

impl ExifStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExifStatus::Ok => "OK",
            ExifStatus::MissingExif => "MISSING_EXIF",
            ExifStatus::VideoTzShifted => "VIDEO_TZ_SHIFTED",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "MISSING_EXIF" => ExifStatus::MissingExif,
            "VIDEO_TZ_SHIFTED" => ExifStatus::VideoTzShifted,
            _ => ExifStatus::Ok,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GlobalStatus {
    Active,
    ArchivedRetention,
    Trashed,
    DeletedPermanent,
}

impl GlobalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            GlobalStatus::Active => "ACTIVE",
            GlobalStatus::ArchivedRetention => "ARCHIVED_RETENTION",
            GlobalStatus::Trashed => "TRASHED",
            GlobalStatus::DeletedPermanent => "DELETED_PERMANENT",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "ARCHIVED_RETENTION" => GlobalStatus::ArchivedRetention,
            "TRASHED" => GlobalStatus::Trashed,
            "DELETED_PERMANENT" => GlobalStatus::DeletedPermanent,
            _ => GlobalStatus::Active,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AssetOrigin {
    LocalCapture,
    Pulled,
    Linked,
}

impl AssetOrigin {
    pub fn as_str(&self) -> &'static str {
        match self {
            AssetOrigin::LocalCapture => "LOCAL_CAPTURE",
            AssetOrigin::Pulled => "PULLED",
            AssetOrigin::Linked => "LINKED",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "PULLED" => AssetOrigin::Pulled,
            "LINKED" => AssetOrigin::Linked,
            _ => AssetOrigin::LocalCapture,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeviceAssetState {
    Present,
    RemovedByUser,
    CleanedRetention,
}

impl DeviceAssetState {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeviceAssetState::Present => "PRESENT",
            DeviceAssetState::RemovedByUser => "REMOVED_BY_USER",
            DeviceAssetState::CleanedRetention => "CLEANED_RETENTION",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "REMOVED_BY_USER" => DeviceAssetState::RemovedByUser,
            "CLEANED_RETENTION" => DeviceAssetState::CleanedRetention,
            _ => DeviceAssetState::Present,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Ios,
    Android,
    Harmonyos,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Ios => "ios",
            Platform::Android => "android",
            Platform::Harmonyos => "harmonyos",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "ios" => Platform::Ios,
            "harmonyos" => Platform::Harmonyos,
            _ => Platform::Android,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAliasKind {
    Raw,
    ExifPatched,
    ImagePayload,
}

impl HashAliasKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            HashAliasKind::Raw => "RAW",
            HashAliasKind::ExifPatched => "EXIF_PATCHED",
            HashAliasKind::ImagePayload => "IMAGE_PAYLOAD",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetRecord {
    pub immich_asset_id: String,
    pub raw_sha1: String,
    pub media_type: MediaType,
    pub mime_type: String,
    pub original_filename: String,
    pub file_size: i64,
    pub canonical_taken_at: i64,
    /// Explicit EXIF/Immich timezone offset (`Some(0)` = explicit UTC+00:00, `None` = unknown).
    pub tz_offset_seconds: Option<i32>,
    pub exif_status: ExifStatus,
    pub global_status: GlobalStatus,
    pub live_photo_video_id: Option<String>,
    pub album_name: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: String,
    pub platform: Platform,
    pub device_name: String,
    pub last_pull_taken_at: i64,
    pub last_pull_asset_id: String,
    pub last_sync_at: i64,
}

#[derive(Debug, Clone)]
pub struct DeviceAssetRecord {
    pub device_id: String,
    pub local_id: String,
    pub immich_asset_id: String,
    pub local_sha1: String,
    pub file_size: i64,
    pub modified_at: i64,
    pub origin: AssetOrigin,
    pub state: DeviceAssetState,
    pub last_seen_at: i64,
}

// --- API Request / Response DTOs ---

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub immich_reachable: bool,
    pub immich_version: Option<String>,
    pub immich_uses_visibility_api: bool,
    pub retention_album_id: Option<String>,
    pub tracked_assets: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub imported_or_updated: usize,
    pub active_count: usize,
    pub archived_count: usize,
    #[serde(default)]
    pub pruned_count: usize,
}

#[derive(Debug, Deserialize)]
pub struct RegisterDeviceRequest {
    pub device_id: String,
    pub platform: Platform,
    pub device_name: String,
}

#[derive(Debug, Serialize)]
pub struct RegisterDeviceResponse {
    pub device_id: String,
    pub platform: Platform,
    pub last_pull_taken_at: i64,
    pub last_pull_asset_id: String,
    pub recommended_small_concurrency: usize,
    pub recommended_large_concurrency: usize,
    pub large_file_threshold_bytes: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestItem {
    pub local_id: String,
    pub file_size: i64,
    pub modified_at: i64,
    pub taken_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct ManifestRequest {
    #[serde(default)]
    pub scan_complete: bool,
    pub device_id: String,
    pub available_storage_bytes: Option<i64>,
    pub items: Vec<ManifestItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedCandidate {
    pub local_id: String,
    pub immich_asset_id: String,
    pub original_filename: String,
    pub canonical_taken_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingLocalCleanup {
    pub local_id: String,
    pub immich_asset_id: String,
    pub original_filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullAlbumSummary {
    pub album_name: Option<String>,
    pub missing_count: i64,
    pub missing_bytes: i64,
    #[serde(default)]
    pub cover_asset_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullSummary {
    pub missing_count: i64,
    pub missing_total_bytes: i64,
    pub storage_sufficient: bool,
    #[serde(default)]
    pub albums: Vec<PullAlbumSummary>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ManifestResponse {
    pub manifest_id: Option<String>,
    pub need_hash_local_ids: Vec<String>,
    pub deleted_candidates: Vec<DeletedCandidate>,
    pub requires_delete_confirm: bool,
    pub delete_confirm_reason: Option<String>,
    pub pending_local_cleanup: Vec<PendingLocalCleanup>,
    pub pull_summary: PullSummary,
    pub restored_from_retention_count: usize,
}

#[derive(Debug, Deserialize)]
pub struct ConfirmDeletesRequest {
    pub manifest_id: Option<String>,
    pub device_id: String,
    pub local_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConfirmDeletesResponse {
    pub archived_count: usize,
    pub retention_album_id: String,
}

#[derive(Debug, Deserialize)]
pub struct HashCheckItem {
    pub local_id: String,
    pub sha1: String,
    #[serde(default)]
    pub payload_sha1: Option<String>,
    pub file_size: i64,
    pub modified_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct CheckHashesRequest {
    pub device_id: String,
    pub items: Vec<HashCheckItem>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LinkedItem {
    pub local_id: String,
    pub immich_asset_id: String,
    pub global_status: GlobalStatus,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CheckHashesResponse {
    pub linked: Vec<LinkedItem>,
    pub missing_local_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UploadResponse {
    pub immich_asset_id: String,
    pub raw_sha1: String,
    pub canonical_taken_at: i64,
    pub tz_offset_seconds: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_tz_offset_seconds: Option<i32>,
    pub exif_status: ExifStatus,
    pub duplicate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_photo_video_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PullBatchQuery {
    pub device_id: String,
    pub limit: Option<usize>,
    pub cursor_taken_at: Option<i64>,
    pub cursor_asset_id: Option<String>,
    pub albums_json: Option<String>,
    pub order: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PullAssetItem {
    pub immich_asset_id: String,
    pub raw_sha1: String,
    pub media_type: MediaType,
    pub mime_type: String,
    pub original_filename: String,
    pub file_size: i64,
    pub canonical_taken_at: i64,
    pub tz_offset_seconds: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_tz_offset_seconds: Option<i32>,
    pub exif_status: ExifStatus,
    #[serde(default)]
    pub album_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_photo_video_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PullBatchResponse {
    pub items: Vec<PullAssetItem>,
    pub next_cursor_taken_at: i64,
    pub next_cursor_asset_id: String,
    pub has_more: bool,
}

#[derive(Debug, Deserialize)]
pub struct AckPulledItem {
    pub immich_asset_id: String,
    pub local_id: String,
    pub local_sha1: String,
    pub file_size: i64,
    pub modified_at: i64,
    #[serde(default)]
    pub exif_patched: bool,
}

#[derive(Debug, Deserialize)]
pub struct AckPulledRequest {
    pub device_id: String,
    pub items: Vec<AckPulledItem>,
    pub cursor_taken_at: Option<i64>,
    pub cursor_asset_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AckPulledResponse {
    pub acknowledged: usize,
    pub last_pull_taken_at: i64,
    pub last_pull_asset_id: String,
}

#[derive(Debug, Deserialize)]
pub struct AckCleanedRequest {
    pub device_id: String,
    pub local_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AckCleanedResponse {
    pub cleaned: usize,
}

#[derive(Debug, Deserialize)]
pub struct DeviceTimestampsQuery {
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceTimestampItem {
    pub local_id: String,
    pub immich_asset_id: String,
    pub local_sha1: String,
    pub file_size: i64,
    pub canonical_taken_at: i64,
    pub media_type: MediaType,
    pub mime_type: String,
    pub original_filename: String,
    #[serde(default)]
    pub album_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeviceTimestampsResponse {
    pub items: Vec<DeviceTimestampItem>,
}

// --- Web Admin Dashboard & Payload Index DTOs ---

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PayloadIndexStatus {
    pub running: bool,
    pub total_candidates: usize,
    pub processed: usize,
    pub indexed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub last_started_at: Option<i64>,
    pub last_finished_at: Option<i64>,
    pub message: String,
    /// Number of parallel download/hash workers used by the current/last run.
    #[serde(default)]
    pub concurrency: usize,
    /// True while a stop has been requested or when the last run ended due to a manual stop.
    #[serde(default)]
    pub cancelled: bool,
}

/// Optional JSON body for `POST /api/v1/admin/index-payload-hashes`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartPayloadIndexRequest {
    pub concurrency: Option<usize>,
}

/// Default low-load worker count for the background payload indexer (friendly to NAS CPUs/disks).
pub const DEFAULT_PAYLOAD_INDEX_CONCURRENCY: usize = 1;
/// Upper bound for the background payload indexer worker count.
pub const MAX_PAYLOAD_INDEX_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminDeviceSummary {
    pub device_id: String,
    pub platform: Platform,
    pub device_name: String,
    pub present_count: i64,
    pub last_pull_taken_at: i64,
    pub last_sync_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAssetStats {
    pub trashed_count: i64,
    pub untracked_companions: i64,
    pub active_bytes: i64,
    pub missing_checksums: i64,
    pub skipped_images: i64,
    pub active_count: i64,
    pub archived_retention_count: i64,
    pub deleted_permanent_count: i64,
    pub indexable_image_count: i64,
    pub payload_indexed_count: i64,
    #[serde(default)]
    pub live_photo_pair_count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoBootstrapStatus {
    pub interval_mins: u64,
    pub running: bool,
    pub last_run_at: Option<i64>,
    pub last_summary: String,
}

#[derive(Debug, Deserialize)]
pub struct SetAutoBootstrapRequest {
    pub interval_mins: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AdminOverviewResponse {
    pub separate_admin: bool,
    pub version: String,
    pub immich_base_url: String,
    pub immich_reachable: bool,
    pub immich_version: Option<String>,
    pub retention_album_name: String,
    pub retention_album_id: Option<String>,
    pub stats: AdminAssetStats,
    pub devices: Vec<AdminDeviceSummary>,
    pub payload_index: PayloadIndexStatus,
    #[serde(default)]
    pub auto_bootstrap: AutoBootstrapStatus,
    #[serde(default)]
    pub heic_transcode_available: bool,
}

#[derive(Debug, Deserialize)]
pub struct RetentionListQuery {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionAssetItem {
    pub immich_asset_id: String,
    pub original_filename: String,
    pub media_type: MediaType,
    pub mime_type: String,
    pub file_size: i64,
    pub canonical_taken_at: i64,
    pub album_name: Option<String>,
    pub updated_at: i64,
    #[serde(default)]
    pub is_live_photo: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RetentionListResponse {
    pub total: i64,
    pub items: Vec<RetentionAssetItem>,
}

#[derive(Debug, Deserialize)]
pub struct RestoreRetentionRequest {
    pub asset_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RestoreRetentionResponse {
    pub restored_count: usize,
}

#[derive(Debug, Deserialize)]
pub struct TrashRetentionRequest {
    pub asset_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TrashRetentionResponse {
    pub trashed_count: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteDeviceResponse {
    pub device_id: String,
    pub removed_device_assets: usize,
}

#[derive(Debug, Deserialize)]
pub struct ServerLogsQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ServerLogsResponse {
    pub entries: Vec<crate::logbuf::ServerLogEntry>,
}

#[derive(Debug, Deserialize)]
pub struct TimeFixScanQuery {
    /// Filter category: `filename_mismatch` (default), `suspicious`, `missing_exif`, `video_tz`, or `all`
    pub category: Option<String>,
    /// Minimum absolute delta in seconds for `filename_mismatch` (default: 3600)
    pub min_delta_secs: Option<i64>,
    /// Direction filter for `filename_mismatch`: `earlier` (default: filename earlier than DB time,
    /// suspicious DB date, or exact ±default_tz shift) or `all` (include filename newer than DB time).
    pub direction: Option<String>,
    pub album: Option<String>,
    pub media_type: Option<String>,
    pub rule: Option<String>,
    pub q: Option<String>,
    pub date_from: Option<i64>,
    pub date_to: Option<i64>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct TimeFixScanSummary {
    pub total_active: usize,
    pub filename_mismatch: usize,
    pub suspicious_date: usize,
    pub missing_exif: usize,
    pub video_tz_shifted: usize,
    #[serde(default)]
    pub shift_8h: usize,
    #[serde(default)]
    pub anomaly_union: usize,
    pub default_tz_offset_seconds: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeFixRuleCount {
    pub rule: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeFixCandidate {
    pub immich_asset_id: String,
    pub original_filename: String,
    pub media_type: MediaType,
    pub album_name: Option<String>,
    pub is_live_photo: bool,
    pub live_photo_video_id: Option<String>,
    pub exif_status: ExifStatus,
    pub current_taken_at: i64,
    pub current_tz_offset: i32,
    #[serde(default)]
    pub target_tz_offset: i32,
    pub suggested_taken_at: Option<i64>,
    pub suggested_rule: Option<String>,
    pub delta_seconds: Option<i64>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TimeFixScanResponse {
    pub plan_id: String,
    pub earlier: usize,
    pub later: usize,
    pub companions: usize,
    pub summary: TimeFixScanSummary,
    pub albums: Vec<String>,
    #[serde(default)]
    pub rule_counts: Vec<TimeFixRuleCount>,
    pub total_matched: usize,
    pub items: Vec<TimeFixCandidate>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TimeFixApplyItem {
    #[serde(default)]
    pub require_remote_check: bool,
    pub expected_taken_at: Option<i64>,
    pub immich_asset_id: String,
    pub new_taken_at: i64,
    pub new_tz_offset: Option<i32>,
    pub rule_note: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TimeFixApplyRequest {
    pub items: Vec<TimeFixApplyItem>,
    pub batch_note: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TimeFixApplyResponse {
    pub batch_id: String,
    pub updated_count: usize,
    pub companion_updated_count: usize,
    pub failed_count: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeFixBatchSummary {
    pub batch_id: String,
    pub item_count: usize,
    pub rule_note: String,
    pub sample_filename: String,
    pub created_at: i64,
    pub reverted_at: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TimeFixHistoryResponse {
    pub batches: Vec<TimeFixBatchSummary>,
}

#[derive(Debug, Deserialize)]
pub struct TimeFixUndoRequest {
    pub batch_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TimeFixUndoResponse {
    pub batch_id: String,
    pub reverted_count: usize,
    pub failed_count: usize,
    pub errors: Vec<String>,
}

/// Bulk-apply suggested filename timestamps across all pages matching the current filter.
#[derive(Debug, Clone, Deserialize)]
pub struct TimeFixBulkApplyRequest {
    pub plan_id: Option<String>,
    pub category: Option<String>,
    pub min_delta_secs: Option<i64>,
    pub direction: Option<String>,
    pub album: Option<String>,
    pub media_type: Option<String>,
    pub rule: Option<String>,
    pub q: Option<String>,
    pub date_from: Option<i64>,
    pub date_to: Option<i64>,
    pub batch_note: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct TimeFixBulkJobStatus {
    pub running: bool,
    pub batch_id: Option<String>,
    pub total_items: usize,
    pub processed_items: usize,
    pub updated_count: usize,
    pub companion_updated_count: usize,
    pub failed_count: usize,
    pub last_error: Option<String>,
    pub finished_at: Option<i64>,
}

// ============================================================================
// Safe Deduplication Workbench Models (T1 / T2 / T3 + Album Migration)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DedupAlbumRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupRule {
    Original,
    Payload,
    ImmichName,
    LibraryName,
    Similar,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupTime {
    Shift8h,
    Anomaly,
    Same,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupAlbumFilter {
    Migrate,
    NoMigration,
    None,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupProtection {
    Conflict,
    Selectable,
    Protected,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupSize {
    Large,
    Regular,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DedupFilters {
    pub grade: Option<String>,
    pub evidence: Option<String>,
    pub tier: Option<String>,
    pub media_type: Option<String>,
    pub q: Option<String>,
    pub rule: Option<DedupRule>,
    pub time: Option<DedupTime>,
    pub albums: Option<DedupAlbumFilter>,
    pub protection: Option<DedupProtection>,
    pub group_size: Option<DedupSize>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DedupScanQuery {
    pub priority: Option<String>,
    #[serde(flatten)]
    pub filters: DedupFilters,
    /// If `true`, re-fetches `GET /api/duplicates` and full album map from Immich
    pub refresh: Option<bool>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DedupScanSummary {
    #[serde(default)]
    pub audit_max_mib: usize,
    #[serde(default)]
    pub retryable_over_limit: usize,
    pub grades: std::collections::BTreeMap<String, usize>,
    pub audits: std::collections::BTreeMap<String, usize>,
    pub reused_sources: bool,
    pub priority: String,
    pub conflict_groups: usize,
    pub scanned_at: i64,
    pub immich_raw_groups: usize,
    pub immich_skipped_false_positive_groups: usize,
    pub total_groups: usize,
    pub total_trash_candidates: usize,
    pub reclaimable_bytes: i64,
    pub rule_counts: std::collections::BTreeMap<DedupRule, usize>,
    pub indexed_assets: usize,
    pub scan_ms: u64,
    pub t0_groups: usize,
    pub t1_groups: usize,
    pub large_t1_groups: usize,
    pub t2_groups: usize,
    pub t3_groups: usize,
    pub default_tz_offset_seconds: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DedupAssetItem {
    #[serde(skip)]
    pub(crate) expected: Option<(String, String)>,
    pub evidence: Option<OriginalEvidence>,
    pub time_confidence: u8,
    pub exif_fields: u8,
    pub reason_code: String,
    pub immich_asset_id: String,
    pub original_filename: String,
    pub media_type: MediaType,
    pub file_size: i64,
    pub width: u32,
    pub height: u32,
    pub taken_at: i64,
    pub tz_offset_seconds: i32,
    pub exif_status: ExifStatus,
    pub albums: Vec<DedupAlbumRef>,
    pub has_time_anomaly: bool,
    pub keep: bool,
    pub decision_reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OriginalEvidence {
    #[serde(default)]
    pub xmp_categories: Vec<String>,
    pub xmp_bytes: usize,
    pub original_time: Option<i64>,
    pub offset: Option<i32>,
    pub filename_time: Option<i64>,
    pub confidence: String,
    pub camera_fields: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OriginalAudit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exceeded_mib: Option<usize>,
    pub status: String,
    pub differences: Vec<String>,
    pub members: Vec<OriginalEvidence>,
    pub padding_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DedupGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_reason: Option<String>,
    #[serde(default)]
    pub retry_limit: bool,
    pub grade: String,
    pub audit: String,
    pub differences: Vec<String>,
    pub conflicts: Vec<String>,
    pub metadata_complete: bool,
    pub protected: bool,
    pub group_id: String,
    /// `T1` (pixel SHA-1), `T2` (exact filename + size / Immich group), `T3` (AI + exact second + resolution)
    pub tier: String,
    pub rule: DedupRule,
    pub time_span_seconds: u64,
    pub match_reason: String,
    pub media_type: MediaType,
    pub keep_asset_id: String,
    pub trash_asset_ids: Vec<String>,
    pub reclaimable_bytes: i64,
    pub albums_to_migrate: Vec<DedupAlbumRef>,
    pub items: Vec<DedupAssetItem>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DedupScanResponse {
    pub filter_cache_hit: bool,
    pub scan_id: String,
    pub summary: DedupScanSummary,
    pub cache_hit: bool,
    pub cache_lookup_us: u64,
    pub filter_us: u64,
    pub handler_us: u64,
    pub protected_matched: usize,
    pub conflict_matched: usize,
    pub isolated_matched: usize,
    pub matched_bytes: i64,
    pub total_matched: usize,
    pub items: Vec<DedupGroup>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DedupExecuteRequest {
    pub preview_id: Option<String>,
    pub batch_size: Option<usize>,
    pub keep_asset_id: Option<String>,
    pub scan_id: Option<String>,
    /// Specific group IDs to execute (when `apply_all_filtered` is false)
    #[serde(default)]
    pub group_ids: Vec<String>,
    /// Apply to the same filters as the preview. Only available for T0.
    #[serde(default)]
    pub apply_all_filtered: bool,
    #[serde(flatten)]
    pub filters: DedupFilters,
    /// Explicit keep decision for each individually reviewed candidate.
    #[serde(default)]
    pub reviewed_keeps: std::collections::HashMap<String, String>,
    /// Migrate albums from trashed copies to kept asset before soft-deleting (default: true)
    #[serde(default = "default_true")]
    pub migrate_albums: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DedupPreview {
    pub preview_id: Option<String>,
    pub scope_total: usize,
    pub isolated: usize,
    pub matched: usize,
    pub protected: usize,
    pub conflicts: usize,
    pub pending_metadata: usize,
    pub needs_review: usize,
    pub large_groups: usize,
    pub shift_8h: usize,
    pub copies: usize,
    pub bytes: i64,
    pub migrations: usize,
    pub tiers: std::collections::BTreeMap<String, usize>,
    pub executable: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DedupJobStatus {
    #[serde(default)]
    pub failure_reasons: std::collections::BTreeMap<String, usize>,
    pub scan_id: Option<String>,
    pub paused: bool,
    pub cancelled: bool,
    #[serde(default)]
    pub migration_failed_count: usize,
    pub running: bool,
    pub total_groups: usize,
    pub processed_groups: usize,
    pub total_trash_assets: usize,
    pub trashed_count: usize,
    pub albums_migrated_count: usize,
    pub failed_count: usize,
    pub last_error: Option<String>,
    pub finished_at: Option<i64>,
}


