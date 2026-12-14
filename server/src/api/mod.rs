use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::trace::TraceLayer;

use crate::error::{AppError, AppResult};
use crate::exifnorm::{inject_jpeg_exif_lossless, inject_png_exif_lossless};
use crate::immich::bounded_body;
use crate::models::{
    AckCleanedRequest, AckPulledRequest, AdminOverviewResponse, AutoBootstrapStatus,
    CheckHashesRequest, ConfirmDeletesRequest, DeleteDeviceResponse, ExifStatus, HealthResponse,
    ManifestRequest, MediaType, PayloadIndexStatus, PullBatchQuery, RegisterDeviceRequest,
    RegisterDeviceResponse, RestoreRetentionRequest, RestoreRetentionResponse, RetentionListQuery,
    RetentionListResponse, ServerLogsQuery, ServerLogsResponse, SetAutoBootstrapRequest,
    StartPayloadIndexRequest, TrashRetentionRequest, TrashRetentionResponse,
    DEFAULT_PAYLOAD_INDEX_CONCURRENCY,
};
use crate::syncengine::SyncEngine;

const ADMIN_WEB_HTML: &str = include_str!("../web/index.html");

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<SyncEngine>,
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/v1/health", get(handle_health))
        .route("/api/v1/admin/bootstrap-immich", post(handle_bootstrap))
        .route("/api/v1/admin/overview", get(handle_admin_overview))
        .route(
            "/api/v1/admin/auto-bootstrap",
            post(handle_admin_set_auto_bootstrap),
        )
        .route("/api/v1/admin/logs", get(handle_admin_logs))
        .route(
            "/api/v1/admin/devices/{device_id}",
            delete(handle_admin_delete_device),
        )
        .route(
            "/api/v1/admin/index-payload-hashes",
            post(handle_start_payload_index),
        )
        .route(
            "/api/v1/admin/stop-payload-index",
            post(handle_stop_payload_index),
        )
        .route(
            "/api/v1/admin/payload-index-status",
            get(handle_payload_index_status),
        )
        .route("/api/v1/admin/retention", get(handle_admin_retention_list))
        .route(
            "/api/v1/admin/retention/restore",
            post(handle_admin_retention_restore),
        )
        .route(
            "/api/v1/admin/retention/trash",
            post(handle_admin_retention_trash),
        )
        .route("/api/v1/admin/backup", get(handle_admin_backup))
        .route("/api/v1/admin/time-fix/scan", get(handle_time_fix_scan))
        .route("/api/v1/admin/time-fix/apply", post(handle_time_fix_apply))
        .route(
            "/api/v1/admin/time-fix/apply-filtered",
            post(handle_time_fix_apply_filtered),
        )
        .route(
            "/api/v1/admin/time-fix/job-status",
            get(handle_time_fix_job_status),
        )
        .route("/api/v1/admin/time-fix/history", get(handle_time_fix_history))
        .route("/api/v1/admin/time-fix/undo", post(handle_time_fix_undo))
        .route("/api/v1/admin/dedup/ignored", get(handle_ignored_groups).post(handle_set_ignored))
        .route("/api/v1/admin/dedup/control", post(handle_dedup_control))
        .route("/api/v1/admin/dedup/history", get(handle_dedup_history))
        .route("/api/v1/admin/dedup/recovery-check", get(recovery_check))
        .route("/api/v1/admin/dedup/scan", get(handle_dedup_scan))
        .route("/api/v1/admin/dedup/diagnostics", get(handle_dedup_report))
        .route(
            "/api/v1/admin/dedup/verify-sample",
            post(handle_verify_sample),
        )
        .route(
            "/api/v1/admin/dedup/verification",
            get(verification_status).post(verification_control),
        )
        .route(
            "/api/v1/admin/dedup/audit",
            get(audit_status).post(audit_control),
        )
        .route("/api/v1/admin/dedup/preview", post(handle_dedup_preview))
        .route("/api/v1/admin/dedup/execute", post(handle_dedup_execute))
        .route(
            "/api/v1/admin/dedup/job-status",
            get(handle_dedup_job_status),
        )
        .route("/api/v1/devices/register", post(handle_register_device))
        .route(
            "/api/v1/sync/manifest",
            post(handle_manifest).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route(
            "/api/v1/sync/confirm-deletes",
            post(handle_confirm_deletes).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/sync/check-hashes",
            post(handle_check_hashes).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/sync/upload",
            post(handle_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/v1/sync/pull-batch", get(handle_pull_batch))
        .route("/api/v1/sync/download/{asset_id}", get(handle_download))
        .route(
            "/api/v1/sync/live-video/{video_asset_id}",
            get(handle_live_video),
        )
        .route("/api/v1/sync/thumbnail/{asset_id}", get(handle_thumbnail))
        .route("/api/v1/sync/device-timestamps", get(handle_device_timestamps))
        .route(
            "/api/v1/sync/ack-pulled",
            post(handle_ack_pulled).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/sync/ack-cleaned",
            post(handle_ack_cleaned).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            bearer_auth_middleware,
        ));

    Router::new()
        .route("/", get(handle_web_index))
        .route("/healthz", get(handle_healthz))
        .merge(protected)
        .layer(RequestDecompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn handle_web_index() -> Html<&'static str> {
    Html(ADMIN_WEB_HTML)
}

async fn handle_healthz(State(state): State<AppState>) -> AppResult<Json<serde_json::Value>> {
    state.engine.store.ping()?;
    Ok(Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    })))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn bearer_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let cfg = &state.engine.config;
    let path = req.uri().path();
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let admin = constant_time_eq(
        provided.as_bytes(),
        cfg.admin_token
            .as_ref()
            .unwrap_or(&cfg.sync_token)
            .as_bytes(),
    );
    let sync = constant_time_eq(provided.as_bytes(), cfg.sync_token.as_bytes());
    let authorized = if path.starts_with("/api/v1/admin/") {
        admin
    } else {
        sync || (admin
            && (path == "/api/v1/health"
                || path.starts_with("/api/v1/sync/thumbnail/")
                || path.starts_with("/api/v1/sync/download/")))
    };
    if !authorized {
        tracing::warn!(
            "unauthorized API request rejected: {} {}",
            req.method(),
            req.uri().path()
        );
        return Err(AppError::Unauthorized);
    }
    Ok(next.run(req).await)
}

async fn handle_health(State(state): State<AppState>) -> AppResult<Json<HealthResponse>> {
    let store = state.engine.store.clone();
    let tracked_assets = tokio::task::spawn_blocking(move || store.count_assets())
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

    let (immich_reachable, immich_version, immich_uses_visibility_api, retention_album_id) =
        match state.engine.immich.detect_server_info().await {
            Ok(info) => {
                let album_id = state.engine.immich.ensure_retention_album().await.ok();
                (true, Some(info.version), info.uses_visibility_api, album_id)
            }
            Err(_) => (
                false,
                None,
                false,
                state.engine.immich.cached_retention_album_id(),
            ),
        };

    Ok(Json(HealthResponse {
        status: "ok",
        immich_reachable,
        immich_version,
        immich_uses_visibility_api,
        retention_album_id,
        tracked_assets,
    }))
}

async fn handle_bootstrap(
    State(state): State<AppState>,
) -> AppResult<Json<crate::models::BootstrapResponse>> {
    let res = state.engine.bootstrap_from_immich().await?;
    Ok(Json(res))
}

async fn handle_admin_overview(
    State(state): State<AppState>,
) -> AppResult<Json<AdminOverviewResponse>> {
    let res = state.engine.get_admin_overview().await?;
    Ok(Json(res))
}

async fn handle_start_payload_index(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> AppResult<Json<PayloadIndexStatus>> {
    // Lenient parsing: an empty body (legacy `curl -X POST`) or invalid JSON falls back to the
    // low-load default instead of rejecting the request.
    let req: StartPayloadIndexRequest = if body.is_empty() {
        StartPayloadIndexRequest::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let concurrency = req
        .concurrency
        .unwrap_or(DEFAULT_PAYLOAD_INDEX_CONCURRENCY);
    let res = state.engine.start_payload_hash_indexing(concurrency).await?;
    Ok(Json(res))
}

async fn handle_stop_payload_index(
    State(state): State<AppState>,
) -> AppResult<Json<PayloadIndexStatus>> {
    Ok(Json(state.engine.stop_payload_hash_indexing()?))
}

async fn handle_payload_index_status(
    State(state): State<AppState>,
) -> AppResult<Json<PayloadIndexStatus>> {
    Ok(Json(state.engine.get_payload_index_status()))
}

async fn handle_admin_retention_list(
    State(state): State<AppState>,
    Query(query): Query<RetentionListQuery>,
) -> AppResult<Json<RetentionListResponse>> {
    let res = state
        .engine
        .list_retention_assets(query.limit.unwrap_or(48), query.offset.unwrap_or(0))
        .await?;
    Ok(Json(res))
}

async fn handle_admin_retention_restore(
    State(state): State<AppState>,
    Json(req): Json<RestoreRetentionRequest>,
) -> AppResult<Json<RestoreRetentionResponse>> {
    let res = state.engine.restore_retention_assets(req.asset_ids).await?;
    Ok(Json(res))
}

async fn handle_admin_retention_trash(
    State(state): State<AppState>,
    Json(req): Json<TrashRetentionRequest>,
) -> AppResult<Json<TrashRetentionResponse>> {
    let res = state.engine.trash_retention_assets(req.asset_ids).await?;
    Ok(Json(res))
}

async fn handle_admin_backup(State(state): State<AppState>) -> AppResult<Response> {
    use futures_util::StreamExt;
    use tokio_util::io::ReaderStream;

    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let filename = format!("coordinator-backup-{stamp}.db");
    let dir = state.engine.config.temp_dir();
    let store = state.engine.store.clone();
    let snapshot = tokio::task::spawn_blocking(move || -> AppResult<_> {
        std::fs::create_dir_all(&dir)?;
        let snapshot = tempfile::Builder::new().prefix("backup-").tempfile_in(dir)?;
        store.backup_to_file(snapshot.path())?;
        Ok(snapshot)
    })
    .await
    .map_err(|e| AppError::Internal(format!("backup join error: {e}")))??;
    let (file, path) = snapshot.into_parts();
    let size = file.metadata()?.len();
    // The stream owns the private TempPath until EOF or client disconnect.
    let stream = ReaderStream::with_capacity(tokio::fs::File::from_std(file), 128 * 1024)
        .map(move |chunk| {
            let _keep_alive = &path;
            chunk
        });
    tracing::info!("prepared SQLite backup: {filename} ({size} bytes)");
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/vnd.sqlite3"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(resp)
}

async fn handle_time_fix_scan(
    State(state): State<AppState>,
    Query(query): Query<crate::models::TimeFixScanQuery>,
) -> AppResult<Json<crate::models::TimeFixScanResponse>> {
    let res = state.engine.scan_time_fix_candidates(query).await?;
    Ok(Json(res))
}

async fn handle_time_fix_apply(
    State(state): State<AppState>,
    Json(req): Json<crate::models::TimeFixApplyRequest>,
) -> AppResult<Json<crate::models::TimeFixApplyResponse>> {
    let res = state.engine.apply_time_fixes(req).await?;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct HistoryPage {
    offset: Option<usize>,
}

async fn handle_time_fix_history(
    State(state): State<AppState>,
    Query(page): Query<HistoryPage>,
) -> AppResult<Json<crate::models::TimeFixHistoryResponse>> {
    let res = state
        .engine
        .list_time_fix_history(30, page.offset.unwrap_or_default())
        .await?;
    Ok(Json(res))
}

async fn handle_time_fix_undo(
    State(state): State<AppState>,
    Json(req): Json<crate::models::TimeFixUndoRequest>,
) -> AppResult<Json<crate::models::TimeFixUndoResponse>> {
    let res = state.engine.undo_time_fix_batch(&req.batch_id).await?;
    Ok(Json(res))
}

async fn handle_time_fix_apply_filtered(
    State(state): State<AppState>,
    Json(req): Json<crate::models::TimeFixBulkApplyRequest>,
) -> AppResult<Json<crate::models::TimeFixBulkJobStatus>> {
    let res = state.engine.start_time_fix_apply_filtered(req).await?;
    Ok(Json(res))
}

async fn handle_time_fix_job_status(
    State(state): State<AppState>,
) -> AppResult<Json<crate::models::TimeFixBulkJobStatus>> {
    Ok(Json(state.engine.time_fix_bulk_status()))
}

#[derive(Deserialize)]
struct DedupHistoryPage {
    task: Option<i64>,
    before: Option<i64>,
}

async fn handle_dedup_history(
    State(state): State<AppState>,
    Query(query): Query<DedupHistoryPage>,
) -> AppResult<impl IntoResponse> {
    let store = state.engine.store.clone();
    let rows = tokio::task::spawn_blocking(move || {
        store.recovery_page(query.before.unwrap_or(i64::MAX), query.task)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;
    if query.task.is_some() {
        let job = state.engine.dedup_job_status();
        if job.running && rows.iter().any(|row| row["scan_id"].as_str() == job.scan_id.as_deref()) {
            return Err(AppError::Conflict("任务仍在执行，请结束后导出".into()));
        }
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(rows)))
}

#[derive(Deserialize)]
struct RecoveryCheck {
    record: i64,
    #[serde(default)]
    offset: usize,
}

// Only check targets recorded locally. Current state is not proof of who deleted an asset.
async fn recovery_check(
    State(state): State<AppState>,
    Query(query): Query<RecoveryCheck>,
) -> AppResult<impl IntoResponse> {
    let targets = state.engine.store.recovery_targets(query.record)?;
    let mut results = Vec::new();
    for id in targets.iter().skip(query.offset).take(20) {
        let _slot = state.engine.media_slot().await?;
        let status = match state.engine.immich.get_asset_info(id).await {
            Ok(Some(a)) if a.id == *id && a.global_status == crate::models::GlobalStatus::Trashed => "trashed",
            Ok(Some(a)) if a.id == *id => "not_confirmed",
            _ => "unknown",
        };
        results.push(serde_json::json!({"id":id,"status":status}));
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(results)))
}

async fn handle_dedup_scan(
    State(state): State<AppState>,
    Query(query): Query<crate::models::DedupScanQuery>,
) -> AppResult<Json<crate::models::DedupScanResponse>> {
    let res = state.engine.scan_dedup_candidates(query).await?;
    Ok(Json(res))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticScan {
    scan_id: String,
}

async fn handle_dedup_report(
    State(state): State<AppState>,
    Query(query): Query<DiagnosticScan>,
) -> AppResult<impl IntoResponse> {
    let report = state.engine.dedup_report(&query.scan_id)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(report)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerificationControl {
    scan_id: String,
    action: String,
    #[serde(default)]
    count: usize,
}

async fn audit_status(State(state): State<AppState>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(state.engine.audit_status()),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditRequest {
    scan_id: String,
    action: String,
    #[serde(default)]
    count: usize,
    filters: Option<crate::models::DedupFilters>,
    #[serde(default)]
    continuous: bool,
    #[serde(default)]
    delay_ms: u64,
}

async fn audit_control(
    State(state): State<AppState>,
    Json(req): Json<AuditRequest>,
) -> AppResult<Json<serde_json::Value>> {
    state
        .engine
        .control_audit(
            &req.scan_id,
            &req.action,
            req.count,
            req.filters,
            req.continuous,
            req.delay_ms,
        )
        .map(Json)
}

async fn verification_status(
    State(state): State<AppState>,
    Query(query): Query<DiagnosticScan>,
) -> AppResult<impl IntoResponse> {
    let status = state.engine.verification_status(&query.scan_id)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)))
}

async fn verification_control(
    State(state): State<AppState>,
    Json(req): Json<VerificationControl>,
) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(state.engine.control_verification(
        &req.scan_id,
        &req.action,
        req.count,
    )?))
}

async fn handle_verify_sample(
    State(state): State<AppState>,
    Json(req): Json<DiagnosticScan>,
) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(state.engine.verify_dedup_sample(&req.scan_id).await?))
}

#[derive(Deserialize)]
struct IgnoreGroup {
    scan_id: Option<String>,
    group_id: String,
    ignored: bool,
}

async fn handle_set_ignored(
    State(state): State<AppState>,
    Json(req): Json<IgnoreGroup>,
) -> AppResult<StatusCode> {
    state.engine.ignore_dedup_group(req.scan_id.as_deref(), &req.group_id, req.ignored)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_ignored_groups(
    State(state): State<AppState>,
) -> AppResult<Json<std::collections::HashSet<String>>> {
    Ok(Json(state.engine.store.ignored_dedup_groups()?))
}

#[derive(Deserialize)]
struct DedupControl {
    scan_id: String,
    action: String,
}

async fn handle_dedup_control(
    State(state): State<AppState>,
    Json(body): Json<DedupControl>,
) -> AppResult<Json<crate::models::DedupJobStatus>> {
    Ok(Json(
        state.engine.control_dedup(&body.scan_id, &body.action)?,
    ))
}

async fn handle_dedup_preview(
    State(state): State<AppState>,
    Json(req): Json<crate::models::DedupExecuteRequest>,
) -> AppResult<Json<crate::models::DedupPreview>> {
    tokio::task::spawn_blocking(move || state.engine.preview_dedup(req).map(Json))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn handle_dedup_execute(
    State(state): State<AppState>,
    Json(req): Json<crate::models::DedupExecuteRequest>,
) -> AppResult<Json<crate::models::DedupJobStatus>> {
    let res = state.engine.start_dedup_execute(req).await?;
    Ok(Json(res))
}

async fn handle_dedup_job_status(
    State(state): State<AppState>,
) -> AppResult<Json<crate::models::DedupJobStatus>> {
    Ok(Json(state.engine.dedup_job_status()))
}

async fn handle_admin_delete_device(
    State(state): State<AppState>,
    Path(device_id): Path<String>,
) -> AppResult<Json<DeleteDeviceResponse>> {
    let res = state.engine.delete_device(&device_id).await?;
    Ok(Json(res))
}

async fn handle_admin_set_auto_bootstrap(
    State(state): State<AppState>,
    Json(req): Json<SetAutoBootstrapRequest>,
) -> AppResult<Json<AutoBootstrapStatus>> {
    let res = state
        .engine
        .set_auto_bootstrap_interval(req.interval_mins)
        .await?;
    Ok(Json(res))
}

async fn handle_admin_logs(
    State(state): State<AppState>,
    Query(query): Query<ServerLogsQuery>,
) -> AppResult<Json<ServerLogsResponse>> {
    let entries = state.engine.recent_logs(query.limit.unwrap_or(200));
    Ok(Json(ServerLogsResponse { entries }))
}

async fn handle_register_device(
    State(state): State<AppState>,
    Json(req): Json<RegisterDeviceRequest>,
) -> AppResult<Json<RegisterDeviceResponse>> {
    if req.device_id.trim().is_empty() {
        return Err(AppError::BadRequest("device_id cannot be empty".to_string()));
    }
    let store = state.engine.store.clone();
    let rec = tokio::task::spawn_blocking(move || {
        store.register_device(req.device_id.trim(), req.platform, req.device_name.trim())
    })
    .await
    .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

    Ok(Json(RegisterDeviceResponse {
        device_id: rec.device_id,
        platform: rec.platform,
        last_pull_taken_at: rec.last_pull_taken_at,
        last_pull_asset_id: rec.last_pull_asset_id,
        recommended_small_concurrency: 4,
        recommended_large_concurrency: 1,
        large_file_threshold_bytes: 50 * 1024 * 1024,
    }))
}

async fn handle_manifest(
    State(state): State<AppState>,
    Json(req): Json<ManifestRequest>,
) -> AppResult<Json<crate::models::ManifestResponse>> {
    let res = state.engine.process_manifest(req).await?;
    Ok(Json(res))
}

async fn handle_confirm_deletes(
    State(state): State<AppState>,
    Json(req): Json<ConfirmDeletesRequest>,
) -> AppResult<Json<crate::models::ConfirmDeletesResponse>> {
    let res = state.engine.confirm_deletes(req).await?;
    Ok(Json(res))
}

async fn handle_check_hashes(
    State(state): State<AppState>,
    Json(req): Json<CheckHashesRequest>,
) -> AppResult<Json<crate::models::CheckHashesResponse>> {
    let res = state.engine.check_hashes(req).await?;
    Ok(Json(res))
}

async fn handle_upload(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> AppResult<Json<crate::models::UploadResponse>> {
    let temp_dir = state.engine.config.temp_dir();
    tokio::fs::create_dir_all(&temp_dir).await?;

    let mut device_id = String::new();
    let mut local_id = String::new();
    let mut original_filename = String::new();
    let mut mime_type = String::new();
    let mut media_type = MediaType::Image;
    let mut taken_at: i64 = 0;
    let mut modified_at: i64 = 0;
    let mut file_size: i64 = 0;
    let mut raw_sha1 = String::new();
    let mut album_name: Option<String> = None;
    let mut temp_file_guard: Option<tempfile::NamedTempFile> = None;
    let mut quicktime = false;
    let mut live_video_guard: Option<tempfile::NamedTempFile> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("multipart read error: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "device_id" => {
                device_id = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
            }
            "local_id" => {
                local_id = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
            }
            "original_filename" => {
                original_filename = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
            }
            "album_name" => {
                let s = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                let trimmed = s.trim().to_string();
                if !trimmed.is_empty() {
                    album_name = Some(trimmed);
                }
            }
            "media_type" => {
                let s = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                media_type = MediaType::from_db(&s);
            }
            "taken_at" => {
                let s = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                taken_at = s.trim().parse().unwrap_or(0);
            }
            "modified_at" => {
                let s = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                modified_at = s.trim().parse().unwrap_or(0);
            }
            "file" => {
                if original_filename.is_empty()
                    && let Some(fname) = field.file_name() {
                        original_filename = fname.to_string();
                    }
                if mime_type.is_empty()
                    && let Some(ct) = field.content_type() {
                        mime_type = ct.to_string();
                    }

                // Stream chunks directly to temp file while computing SHA-1 with O(1) memory
                let named = tempfile::NamedTempFile::new_in(&temp_dir)?;
                let mut async_file = tokio::fs::File::from_std(named.reopen()?);
                let mut hasher = Sha1::new();
                let mut total: i64 = 0;

                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("file chunk error: {e}")))?
                {
                    hasher.update(&chunk);
                    async_file.write_all(&chunk).await?;
                    total += chunk.len() as i64;
                }
                async_file.flush().await?;

                file_size = total;
                raw_sha1 = hex::encode(hasher.finalize());
                temp_file_guard = Some(named);
            }
            "live_photo_video" => {
                quicktime = field.content_type() == Some("video/quicktime");
                let named = tempfile::NamedTempFile::new_in(&temp_dir)?;
                let mut async_file = tokio::fs::File::from_std(named.reopen()?);
                let mut lv_total: usize = 0;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("live_photo_video chunk error: {e}")))?
                {
                    lv_total += chunk.len();
                    if lv_total > 64 * 1024 * 1024 {
                        return Err(AppError::BadRequest(
                            "live_photo_video exceeds 64 MB limit".to_string(),
                        ));
                    }
                    async_file.write_all(&chunk).await?;
                }
                async_file.flush().await?;
                if lv_total == 0 || live_video_guard.is_some() {
                    return Err(AppError::BadRequest("伴生视频为空或重复".into()));
                }
                live_video_guard = Some(named);
            }
            _ => {}
        }
    }

    if device_id.is_empty() || local_id.is_empty() {
        return Err(AppError::BadRequest(
            "device_id and local_id are required".to_string(),
        ));
    }
    let temp_file =
        temp_file_guard.ok_or_else(|| AppError::BadRequest("missing 'file' part".to_string()))?;
    if original_filename.is_empty() {
        original_filename = format!("{}.bin", raw_sha1);
    }
    if mime_type.is_empty() {
        mime_type = if media_type == MediaType::Video {
            "video/mp4".to_string()
        } else {
            "image/jpeg".to_string()
        };
    }

    let res = state
        .engine
        .ingest_uploaded_file(
            device_id,
            local_id,
            original_filename,
            mime_type,
            media_type,
            taken_at,
            modified_at,
            file_size,
            raw_sha1,
            album_name,
            temp_file.path(),
            live_video_guard.as_ref().map(|f| (f.path(), quicktime)),
        )
        .await?;

    Ok(Json(res))
}

async fn handle_pull_batch(
    State(state): State<AppState>,
    Query(query): Query<PullBatchQuery>,
) -> AppResult<Json<crate::models::PullBatchResponse>> {
    let res = state.engine.pull_batch(query).await?;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
struct DownloadQuery {
    #[serde(default)]
    patch_exif: bool,
    #[serde(default)]
    heic_compat: Option<String>,
}

async fn handle_download(
    State(state): State<AppState>,
    Path(asset_id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> AppResult<Response> {
    let asset_meta = {
        let store = state.engine.store.clone();
        let aid = asset_id.clone();
        tokio::task::spawn_blocking(move || store.get_asset(&aid))
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??
    };

    let upstream = state.engine.immich.download_original(&asset_id).await?;
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));

    // Opt-in full-resolution HEIC -> high-quality JPG compatibility transcode (for iOS 10-bit/4:4:4
    // HEIC screenshots that mobile hardware decoders cannot display).
    if query
        .heic_compat
        .as_deref()
        .map(|v| v.eq_ignore_ascii_case("jpg") || v.eq_ignore_ascii_case("jpeg"))
        .unwrap_or(false)
    {
        if !state.engine.heic_transcode_available() {
            return Ok((
                StatusCode::NOT_IMPLEMENTED,
                "heif-convert is not available on this coordinator",
            )
                .into_response());
        }
        let _slot = state.engine.media_slot().await?;
        let bytes = bounded_body(upstream, 80 * 1024 * 1024).await?;
        let default_tz = state.engine.config.default_tz_offset_seconds;
        let (taken_at, tz_offset) = asset_meta
            .as_ref()
            .map(|m| (m.canonical_taken_at, m.tz_offset_seconds.unwrap_or(default_tz)))
            .unwrap_or((0, default_tz));
        let (jpg_bytes, patched) = state
            .engine
            .transcode_heic_to_jpg_fullres(&bytes, query.patch_exif, taken_at, tz_offset)
            .await?;
        let mut resp = (StatusCode::OK, jpg_bytes).into_response();
        resp.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
        resp.headers_mut()
            .insert("x-heic-transcoded", HeaderValue::from_static("true"));
        resp.headers_mut().insert(
            "x-exif-patched",
            HeaderValue::from_static(if patched { "true" } else { "false" }),
        );
        return Ok(resp);
    }

    // On-demand lossless EXIF injection for non-EXIF JPEG (APP1) and PNG (eXIf chunk) images
    if query.patch_exif
        && let Some(meta) = &asset_meta
    {
        let lower_name = meta.original_filename.to_lowercase();
        let is_jpeg = meta.mime_type.eq_ignore_ascii_case("image/jpeg")
            || lower_name.ends_with(".jpg")
            || lower_name.ends_with(".jpeg");
        let is_png = meta.mime_type.eq_ignore_ascii_case("image/png")
            || lower_name.ends_with(".png");

        if meta.media_type == MediaType::Image
            && meta.exif_status == ExifStatus::MissingExif
            && (is_jpeg || is_png)
            && meta.file_size <= 50 * 1024 * 1024
        {
            let _slot = state.engine.media_slot().await?;
            let bytes = bounded_body(upstream, 50 * 1024 * 1024).await?;
            let tz_offset = meta
                .tz_offset_seconds
                .unwrap_or(state.engine.config.default_tz_offset_seconds);
            let patched = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
                inject_jpeg_exif_lossless(&bytes, meta.canonical_taken_at, tz_offset)
            } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
                inject_png_exif_lossless(&bytes, meta.canonical_taken_at, tz_offset)
            } else {
                None
            };
            if let Some(patched_bytes) = patched {
                let mut resp = (StatusCode::OK, patched_bytes).into_response();
                resp.headers_mut().insert(header::CONTENT_TYPE, content_type);
                resp.headers_mut()
                    .insert("x-exif-patched", HeaderValue::from_static("true"));
                return Ok(resp);
            }
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut().insert(header::CONTENT_TYPE, content_type);
            resp.headers_mut()
                .insert("x-exif-patched", HeaderValue::from_static("false"));
            return Ok(resp);
        }
    }

    // Default zero-copy streaming pass-through (constant memory for multi-GB 4K videos)
    let stream = upstream.bytes_stream();
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(header::CONTENT_TYPE, content_type);
    resp.headers_mut()
        .insert("x-exif-patched", HeaderValue::from_static("false"));
    Ok(resp)
}

/// Downloads a Live Photo companion video from Immich and losslessly remuxes QuickTime `.mov`
/// into a clean, faststart ISO BMFF `.mp4` (zero transcoding, pure Rust ISOBMFF).
async fn handle_live_video(
    State(state): State<AppState>,
    Path(video_asset_id): Path<String>,
) -> AppResult<Response> {
    let upstream = state.engine.immich.download_original(&video_asset_id).await?;
    let _slot = state.engine.media_slot().await?;
    let bytes = bounded_body(upstream, 64 * 1024 * 1024).await?;
    if bytes.is_empty() {
        return Err(AppError::Immich(format!(
            "live video {video_asset_id} returned empty body"
        )));
    }

    let raw_vec = bytes.to_vec();
    let (out_bytes, remux_header) = tokio::task::spawn_blocking(move || {
        match crate::isobmff::remux_to_mp4(&raw_vec) {
            Ok(crate::isobmff::RemuxOutcome::Remuxed(mp4)) => (mp4, "true"),
            Ok(crate::isobmff::RemuxOutcome::Passthrough(mp4)) => (mp4, "passthrough"),
            Err(err) => {
                tracing::warn!("pure-Rust ISOBMFF remux skipped ({err}), returning original bytes");
                (raw_vec, "fallback")
            }
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("join error: {e}")))?;

    let mut resp = (StatusCode::OK, out_bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    resp.headers_mut().insert(
        "x-live-video-remuxed",
        HeaderValue::from_static(remux_header),
    );
    Ok(resp)
}

#[derive(Debug, Deserialize)]
struct ThumbnailQuery {
    size: Option<String>,
}

async fn handle_thumbnail(
    State(state): State<AppState>,
    Path(asset_id): Path<String>,
    Query(query): Query<ThumbnailQuery>,
) -> AppResult<Response> {
    let size = query.size.as_deref().unwrap_or("thumbnail");
    let upstream = state.engine.immich.download_thumbnail(&asset_id, size).await?;
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("image/webp"));

    let stream = upstream.bytes_stream();
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(header::CONTENT_TYPE, content_type);
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(resp)
}

async fn handle_device_timestamps(
    State(state): State<AppState>,
    Query(query): Query<crate::models::DeviceTimestampsQuery>,
) -> AppResult<Json<crate::models::DeviceTimestampsResponse>> {
    let store = state.engine.store.clone();
    let items = tokio::task::spawn_blocking(move || store.list_device_asset_timestamps(&query.device_id))
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;
    Ok(Json(crate::models::DeviceTimestampsResponse { items }))
}

async fn handle_ack_pulled(
    State(state): State<AppState>,
    Json(req): Json<AckPulledRequest>,
) -> AppResult<Json<crate::models::AckPulledResponse>> {
    let res = state.engine.ack_pulled(req).await?;
    Ok(Json(res))
}

async fn handle_ack_cleaned(
    State(state): State<AppState>,
    Json(req): Json<AckCleanedRequest>,
) -> AppResult<Json<crate::models::AckCleanedResponse>> {
    let res = state.engine.ack_cleaned(req).await?;
    Ok(Json(res))
}
