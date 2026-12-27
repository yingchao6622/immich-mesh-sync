use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Multipart, Path as AxumPath, Query, State};
use axum::http::{header, Request, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use flate2::write::GzEncoder;
use flate2::Compression;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio::net::TcpListener;
use tower::ServiceExt;

use coordinator::api::{build_router, AppState};
use coordinator::config::Config;
use coordinator::immich::ImmichClient;
use coordinator::models::{
    AckCleanedResponse, AckPulledResponse, AssetOrigin, AssetRecord, BootstrapResponse,
    CheckHashesResponse, ConfirmDeletesResponse, DeviceAssetRecord, DeviceAssetState, ExifStatus,
    GlobalStatus, ManifestItem, ManifestRequest, MediaType, PayloadIndexStatus, Platform,
    PullBatchResponse, UploadResponse,
};
use coordinator::store::Store;
use coordinator::syncengine::SyncEngine;

#[derive(Clone)]
struct MockImmichAsset {
    id: String,
    sha1_hex: String,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    created_at_rfc3339: String,
    visibility: String, // "timeline" | "archive"
    is_archived: bool,
    is_trashed: bool,
}

struct MockImmichState {
    major: u32,
    minor: u32,
    patch: u32,
    companions: HashMap<String, String>,
    assets: HashMap<String, MockImmichAsset>,
    albums: HashMap<String, (String, HashSet<String>)>, // album_id -> (name, asset_ids)
    last_update_payload: Option<Value>,
    next_id: usize,
    /// Artificial latency for `/api/assets/{id}/original` (lets tests stop a running indexer).
    download_delay_ms: u64,
}

impl MockImmichState {
    fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
            companions: HashMap::new(),
            assets: HashMap::new(),
            albums: HashMap::new(),
            last_update_payload: None,
            next_id: 1,
            download_delay_ms: 0,
        }
    }
}

async fn start_mock_immich(state: Arc<Mutex<MockImmichState>>) -> String {
    let app = Router::new()
        .route("/api/server/version", get(mock_version))
        .route("/api/albums", get(mock_list_albums).post(mock_create_album))
        .route(
            "/api/albums/{id}/assets",
            put(mock_add_album_assets).delete(mock_remove_album_assets),
        )
        .route(
            "/api/assets",
            post(mock_upload_asset)
                .put(mock_update_assets)
                .delete(mock_delete_assets),
        )
        .route("/api/assets/bulk-upload-check", post(mock_bulk_check))
        .route(
            "/api/assets/{id}",
            get(mock_get_asset).put(mock_update_single_asset),
        )
        .route("/api/assets/{id}/original", get(mock_download_original))
        .route("/api/timeline/buckets", get(mock_timeline_buckets))
        .route("/api/timeline/bucket", get(mock_timeline_bucket))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

async fn mock_version(State(s): State<Arc<Mutex<MockImmichState>>>) -> Json<Value> {
    let st = s.lock().unwrap();
    Json(json!({ "major": st.major, "minor": st.minor, "patch": st.patch }))
}

async fn mock_list_albums(State(s): State<Arc<Mutex<MockImmichState>>>) -> Json<Value> {
    let st = s.lock().unwrap();
    let list: Vec<Value> = st
        .albums
        .iter()
        .map(|(id, (name, _))| json!({ "id": id, "albumName": name }))
        .collect();
    Json(Value::Array(list))
}

async fn mock_create_album(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut st = s.lock().unwrap();
    let name = body["albumName"].as_str().unwrap_or("unnamed").to_string();
    let id = format!("album-{}", st.albums.len() + 1);
    st.albums.insert(id.clone(), (name.clone(), HashSet::new()));
    (
        StatusCode::CREATED,
        Json(json!({ "id": id, "albumName": name })),
    )
}

async fn mock_add_album_assets(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    AxumPath(album_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> StatusCode {
    let mut st = s.lock().unwrap();
    if let Some((_, set)) = st.albums.get_mut(&album_id) {
        if let Some(ids) = body["ids"].as_array() {
            for id in ids {
                if let Some(id_str) = id.as_str() {
                    set.insert(id_str.to_string());
                }
            }
        }
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn mock_upload_asset(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    mut multipart: Multipart,
) -> (StatusCode, Json<Value>) {
    let mut filename = "file.jpg".to_string();
    let mut mime = "image/jpeg".to_string();
    let mut created_at = Utc::now().to_rfc3339();
    let mut companion = None;
    let mut data = Vec::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name().unwrap_or_default() {
            "livePhotoVideoId" => companion = field.text().await.ok(),
            "fileCreatedAt" => {
                created_at = field.text().await.unwrap_or(created_at);
            }
            "assetData" => {
                if let Some(f) = field.file_name() {
                    filename = f.to_string();
                }
                if let Some(ct) = field.content_type() {
                    mime = ct.to_string();
                }
                data = field.bytes().await.unwrap().to_vec();
            }
            _ => {}
        }
    }

    let sha1_hex = hex::encode(Sha1::digest(&data));
    let mut st = s.lock().unwrap();
    if let Some(existing) = st.assets.values().find(|a| a.sha1_hex == sha1_hex) {
        return (
            StatusCode::OK,
            Json(json!({ "id": existing.id, "status": "duplicate", "duplicate": true })),
        );
    }

    let id = format!("immich-asset-{:04}", st.next_id);
    st.next_id += 1;
    if let Some(vid) = companion {
        st.companions.insert(id.clone(), vid);
    }
    st.assets.insert(
        id.clone(),
        MockImmichAsset {
            id: id.clone(),
            sha1_hex,
            bytes: data,
            filename,
            mime_type: mime,
            created_at_rfc3339: created_at,
            visibility: "timeline".to_string(),
            is_archived: false,
            is_trashed: false,
        },
    );

    (
        StatusCode::CREATED,
        Json(json!({ "id": id, "status": "created", "duplicate": false })),
    )
}

async fn mock_update_assets(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    Json(body): Json<Value>,
) -> StatusCode {
    let mut st = s.lock().unwrap();
    st.last_update_payload = Some(body.clone());
    if let Some(ids) = body["ids"].as_array() {
        for id in ids {
            if let Some(id_str) = id.as_str()
                && let Some(asset) = st.assets.get_mut(id_str) {
                    if let Some(vis) = body["visibility"].as_str() {
                        asset.visibility = vis.to_string();
                        asset.is_archived = vis == "archive";
                    }
                    if let Some(arch) = body["isArchived"].as_bool() {
                        asset.is_archived = arch;
                        asset.visibility = if arch { "archive" } else { "timeline" }.to_string();
                    }
                }
        }
    }
    StatusCode::NO_CONTENT
}

async fn mock_bulk_check(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let st = s.lock().unwrap();
    let mut results = Vec::new();
    if let Some(arr) = body["assets"].as_array() {
        for entry in arr {
            let lid = entry["id"].as_str().unwrap_or_default();
            let sha = entry["checksum"].as_str().unwrap_or_default().to_lowercase();
            if let Some(found) = st.assets.values().find(|a| a.sha1_hex == sha) {
                results.push(json!({
                    "id": lid,
                    "action": "reject",
                    "reason": "duplicate",
                    "assetId": found.id
                }));
            } else {
                results.push(json!({
                    "id": lid,
                    "action": "accept"
                }));
            }
        }
    }
    Json(json!({ "results": results }))
}

async fn mock_get_asset(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let st = s.lock().unwrap();
    let a = st.assets.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(json!({
        "id": a.id,
        "livePhotoVideoId": st.companions.get(&id),
        "checksum": a.sha1_hex,
        "type": if a.mime_type.starts_with("video/") { "VIDEO" } else { "IMAGE" },
        "originalMimeType": a.mime_type,
        "originalFileName": a.filename,
        "fileCreatedAt": a.created_at_rfc3339,
        "visibility": a.visibility,
        "isArchived": a.is_archived,
        "isTrashed": a.is_trashed,
        "exifInfo": { "fileSizeInByte": a.bytes.len() }
    })))
}

async fn mock_download_original(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    AxumPath(id): AxumPath<String>,
) -> Result<([(header::HeaderName, String); 1], Vec<u8>), StatusCode> {
    let (delay_ms, mime, bytes) = {
        let st = s.lock().unwrap();
        let a = st.assets.get(&id).ok_or(StatusCode::NOT_FOUND)?;
        (st.download_delay_ms, a.mime_type.clone(), a.bytes.clone())
    };
    if delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    }
    Ok(([(header::CONTENT_TYPE, mime)], bytes))
}

#[derive(Deserialize)]
struct BucketQuery {
    visibility: Option<String>,
}

async fn mock_timeline_buckets(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    Query(q): Query<BucketQuery>,
) -> Json<Value> {
    let st = s.lock().unwrap();
    let vis = q.visibility.unwrap_or_else(|| "timeline".to_string());
    let has_any = st
        .assets
        .values()
        .any(|a| !a.is_trashed && a.visibility == vis);
    if has_any {
        Json(json!([{ "timeBucket": "2025-06-01T00:00:00.000Z" }]))
    } else {
        Json(json!([]))
    }
}

async fn mock_timeline_bucket(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    Query(q): Query<BucketQuery>,
) -> Json<Value> {
    let st = s.lock().unwrap();
    let vis = q.visibility.unwrap_or_else(|| "timeline".to_string());
    let matched: Vec<&MockImmichAsset> = st
        .assets
        .values()
        .filter(|a| !a.is_trashed && a.visibility == vis)
        .collect();
    Json(json!({
        "id": matched.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
        "fileCreatedAt": matched.iter().map(|a| a.created_at_rfc3339.clone()).collect::<Vec<_>>(),
        "isImage": matched.iter().map(|a| !a.mime_type.starts_with("video/")).collect::<Vec<_>>(),
        "localOffsetHours": matched.iter().map(|_| 8).collect::<Vec<_>>(),
        "livePhotoVideoId": matched.iter().map(|_| Value::Null).collect::<Vec<_>>()
    }))
}

async fn mock_remove_album_assets(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    AxumPath(album_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> StatusCode {
    let mut st = s.lock().unwrap();
    if let Some((_, set)) = st.albums.get_mut(&album_id)
        && let Some(ids) = body["ids"].as_array() {
            for id in ids {
                if let Some(id_str) = id.as_str() {
                    set.remove(id_str);
                }
            }
        }
    StatusCode::OK
}

async fn mock_delete_assets(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    Json(body): Json<Value>,
) -> StatusCode {
    let mut st = s.lock().unwrap();
    st.last_update_payload = Some(body.clone());
    let force = body["force"].as_bool().unwrap_or(false);
    if let Some(ids) = body["ids"].as_array() {
        for id in ids {
            if let Some(id_str) = id.as_str() {
                if force {
                    st.assets.remove(id_str);
                } else if let Some(a) = st.assets.get_mut(id_str) {
                    a.is_trashed = true;
                }
            }
        }
    }
    StatusCode::NO_CONTENT
}

fn build_test_app(
    immich_url: String,
    temp_dir: &tempfile::TempDir,
) -> (Router, Arc<SyncEngine>) {
    let cfg = Config {
        bind_addr: "127.0.0.1:0".to_string(),
        data_dir: temp_dir.path().to_path_buf(),
        sync_token: "secret-sync-token".to_string(),
        admin_token: None,
        immich_base_url: immich_url,
        immich_api_key: "test-immich-key".to_string(),
        retention_album_name: "本地已删-待复核".to_string(),
        retention_album_id: None,
        delete_circuit_breaker_abs: 50,
        delete_circuit_breaker_ratio: 0.05,
        default_tz_offset_seconds: 28800,
        auto_bootstrap_interval_mins: 0,
        max_upload_bytes: 32 * 1024 * 1024 * 1024,
    };
    let store = Arc::new(Store::open(&cfg.db_path()).unwrap());
    let immich = Arc::new(
        ImmichClient::new(
            cfg.immich_base_url.clone(),
            cfg.immich_api_key.clone(),
            cfg.retention_album_name.clone(),
            cfg.retention_album_id.clone(),
        )
        .unwrap(),
    );
    let engine = Arc::new(SyncEngine::new(cfg, store, immich));
    let router = build_router(AppState {
        engine: engine.clone(),
    });
    (router, engine)
}

async fn send_json(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, "Bearer secret-sync-token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

fn build_multipart_upload(
    device_id: &str,
    local_id: &str,
    filename: &str,
    taken_at: i64,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    let boundary = "----SyncTestBoundary7MA4YWxkTrZu0gW";
    let mut body = Vec::new();
    for (k, v) in [
        ("device_id", device_id.to_string()),
        ("local_id", local_id.to_string()),
        ("original_filename", filename.to_string()),
        ("media_type", "IMAGE".to_string()),
        ("taken_at", taken_at.to_string()),
        ("modified_at", taken_at.to_string()),
    ] {
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
        )
        .unwrap();
    }
    write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: image/jpeg\r\n\r\n"
    )
    .unwrap();
    body.extend_from_slice(bytes);
    write!(body, "\r\n--{boundary}--\r\n").unwrap();
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[tokio::test]
async fn test_end_to_end_full_mirror_lifecycle() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 1, 0)));
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _) = build_test_app(immich_url, &tmp);

    // 0a. Liveness probe /healthz succeeds without Bearer auth
    let req_hz = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp_hz = app.clone().oneshot(req_hz).await.unwrap();
    assert_eq!(resp_hz.status(), StatusCode::OK);
    let hz_bytes = resp_hz.into_body().collect().await.unwrap().to_bytes();
    let hz_json: Value = serde_json::from_slice(&hz_bytes).unwrap();
    assert_eq!(hz_json["status"], "ok");

    // 0b. Health check detects modern v2.1.0 visibility API
    let req = Request::builder()
        .uri("/api/v1/health")
        .header(header::AUTHORIZATION, "Bearer secret-sync-token")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let health: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(health["immich_reachable"], true);
    assert_eq!(health["immich_uses_visibility_api"], true);

    // 1. Register Device A (Android) and Device B (iOS)
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "android-a", "platform": "android", "device_name": "Pixel 9"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "ios-b", "platform": "ios", "device_name": "iPhone 17"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Device A uploads 2 JPEGs (newer first, older screenshot second, to test ASC pull order!)
    let newer_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02, 0xFF, 0xD9];
    let (ct1, mp1) = build_multipart_upload(
        "android-a",
        "and-local-newer",
        "IMG_20251010_120000.jpg",
        1760068800,
        &newer_jpeg,
    );
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct1)
                .body(Body::from(mp1))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let up1: UploadResponse =
        serde_json::from_slice(&resp1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(up1.exif_status, ExifStatus::MissingExif);

    let older_screenshot = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x02, 0xFF, 0xD9];
    let (ct2, mp2) = build_multipart_upload(
        "android-a",
        "and-local-older",
        "Screenshot_20250615_143022.jpg",
        1750000000,
        &older_screenshot,
    );
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct2)
                .body(Body::from(mp2))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let up2: UploadResponse =
        serde_json::from_slice(&resp2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(up2.canonical_taken_at < up1.canonical_taken_at);

    // 3. Device B pulls full batch -> MUST come back strictly oldest-first (up2 before up1)
    let pull_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/pull-batch?device_id=ios-b&limit=50")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_resp.status(), StatusCode::OK);
    let pulled: PullBatchResponse =
        serde_json::from_slice(&pull_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(pulled.items.len(), 2);
    assert_eq!(pulled.items[0].immich_asset_id, up2.immich_asset_id);
    assert_eq!(pulled.items[1].immich_asset_id, up1.immich_asset_id);
    assert!(!pulled.has_more);

    // 4. Download older screenshot with ?patch_exif=true -> lossless APP1 EXIF injected!
    let dl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/sync/download/{}?patch_exif=true",
                    up2.immich_asset_id
                ))
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    assert_eq!(
        dl_resp.headers().get("x-exif-patched").unwrap(),
        "true"
    );
    let patched_bytes = dl_resp.into_body().collect().await.unwrap().to_bytes();
    let patched_sha1 = hex::encode(Sha1::digest(&patched_bytes));
    assert_ne!(patched_sha1, up2.raw_sha1);

    // Verify injected EXIF is valid and readable
    let mut cur = Cursor::new(patched_bytes.as_ref());
    let parsed_exif = exif::Reader::new().read_from_container(&mut cur).unwrap();
    assert!(parsed_exif
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .is_some());

    // 5. Device B acks both pulled assets (with patched SHA-1 for up2!)
    let (st, ack_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/ack-pulled",
        json!({
            "device_id": "ios-b",
            "items": [
                {
                    "immich_asset_id": up2.immich_asset_id,
                    "local_id": "ios-local-older",
                    "local_sha1": patched_sha1,
                    "file_size": patched_bytes.len(),
                    "modified_at": up2.canonical_taken_at,
                    "exif_patched": true
                },
                {
                    "immich_asset_id": up1.immich_asset_id,
                    "local_id": "ios-local-newer",
                    "local_sha1": up1.raw_sha1,
                    "file_size": newer_jpeg.len(),
                    "modified_at": up1.canonical_taken_at,
                    "exif_patched": false
                }
            ],
            "cursor_taken_at": pulled.next_cursor_taken_at,
            "cursor_asset_id": pulled.next_cursor_asset_id
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ack: AckPulledResponse = serde_json::from_value(ack_val).unwrap();
    assert_eq!(ack.acknowledged, 2);

    // 6. Double-hash anti-loop check: even if patched file appears under a brand-new local_id,
    // check-hashes recognizes EXIF_PATCHED alias and NEVER asks to re-upload!
    let (st, chk_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/check-hashes",
        json!({
            "device_id": "ios-b",
            "items": [{
                "local_id": "ios-local-older-copy",
                "sha1": patched_sha1,
                "file_size": patched_bytes.len(),
                "modified_at": up2.canonical_taken_at
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let chk: CheckHashesResponse = serde_json::from_value(chk_val).unwrap();
    assert!(chk.missing_local_ids.is_empty());
    assert_eq!(chk.linked.len(), 1);
    assert_eq!(chk.linked[0].immich_asset_id, up2.immich_asset_id);

    let (_, duplicate) = send_json(&app, "POST", "/api/v1/sync/manifest", json!({
        "device_id":"ios-b", "scan_complete":true, "items":[
            {"local_id":"ios-local-older","file_size":patched_bytes.len(),"modified_at":0,"taken_at":0},
            {"local_id":"ios-local-newer","file_size":1,"modified_at":0,"taken_at":0}
        ]
    })).await;
    assert_eq!(
        duplicate["deleted_candidates"],
        json!([]),
        "one remaining local copy protects the asset"
    );

    // 7. Device B deletes `ios-local-newer` locally -> manifest reports deleted_candidates
    let (st, m_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({
            "scan_complete": true,
            "device_id": "ios-b",
            "items": [
                {"local_id": "ios-local-older", "file_size": patched_bytes.len(), "modified_at": up2.canonical_taken_at, "taken_at": up2.canonical_taken_at},
                {"local_id": "ios-local-older-copy", "file_size": patched_bytes.len(), "modified_at": up2.canonical_taken_at, "taken_at": up2.canonical_taken_at}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(m_val["deleted_candidates"].as_array().unwrap().len(), 1);
    assert_eq!(
        m_val["deleted_candidates"][0]["immich_asset_id"],
        up1.immich_asset_id
    );

    // Confirm delete -> archives in Immich (visibility="archive") & adds to retention album
    let (st, del_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({
            "device_id": "ios-b",
            "manifest_id": m_val["manifest_id"],
            "local_ids": ["ios-local-newer"]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let del: ConfirmDeletesResponse = serde_json::from_value(del_val).unwrap();
    assert_eq!(del.archived_count, 1);

    {
        let st = mock_state.lock().unwrap();
        assert_eq!(st.assets[&up1.immich_asset_id].visibility, "archive");
        let (_, album_set) = st.albums.get(&del.retention_album_id).unwrap();
        assert!(album_set.contains(&up1.immich_asset_id));
    }

    // 8. Device A syncs while still holding `and-local-newer` -> NO resurrection,
    // coordinator returns it in `pending_local_cleanup`!
    let (st, m_a) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({
            "device_id": "android-a",
            "items": [
                {"local_id": "and-local-newer", "file_size": newer_jpeg.len(), "modified_at": 1760068800, "taken_at": 1760068800},
                {"local_id": "and-local-older", "file_size": older_screenshot.len(), "modified_at": 1750000000, "taken_at": 1750000000}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(m_a["need_hash_local_ids"].as_array().unwrap().is_empty());
    assert_eq!(m_a["pending_local_cleanup"].as_array().unwrap().len(), 1);
    assert_eq!(m_a["pending_local_cleanup"][0]["local_id"], "and-local-newer");

    let (st, clean_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/ack-cleaned",
        json!({
            "device_id": "android-a",
            "local_ids": ["and-local-newer"]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cleaned: AckCleanedResponse = serde_json::from_value(clean_val).unwrap();
    assert_eq!(cleaned.cleaned, 1);

    // 9. User unarchives up1 in Immich Web UI -> coordinator automatically restores it to ACTIVE
    {
        let mut st = mock_state.lock().unwrap();
        let a = st.assets.get_mut(&up1.immich_asset_id).unwrap();
        a.visibility = "timeline".to_string();
        a.is_archived = false;
    }
    let (st, m_restore) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({
            "device_id": "android-a",
            "items": [
                {"local_id": "and-local-older", "file_size": older_screenshot.len(), "modified_at": 1750000000, "taken_at": 1750000000}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(m_restore["restored_from_retention_count"], 1);
    assert_eq!(m_restore["pull_summary"]["missing_count"], 1);
}

#[tokio::test]
async fn test_delete_circuit_breaker_and_gzip_manifest() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 1, 0)));
    let immich_url = start_mock_immich(mock_state).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(immich_url, &tmp);

    engine
        .store
        .register_device("dev-cb", Platform::Android, "CB Phone")
        .unwrap();

    // Seed 100 synced assets
    let now = Utc::now().timestamp();
    let mut assets = Vec::with_capacity(100);
    for i in 0..100 {
        assets.push(AssetRecord {
            immich_asset_id: format!("a-{i:04}"),
            raw_sha1: format!("{i:040x}"),
            media_type: MediaType::Image,
            mime_type: "image/jpeg".to_string(),
            original_filename: format!("IMG_{i:04}.jpg"),
            file_size: 1024,
            canonical_taken_at: 1700000000 + i as i64,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            live_photo_video_id: None,
            album_name: None,
            updated_at: now,
        });
    }
    engine.store.upsert_assets_batch(&assets).unwrap();
    for i in 0..100 {
        engine
            .store
            .upsert_device_asset(&DeviceAssetRecord {
                device_id: "dev-cb".to_string(),
                local_id: format!("loc-{i:04}"),
                immich_asset_id: format!("a-{i:04}"),
                local_sha1: format!("{i:040x}"),
                file_size: 1024,
                modified_at: 1700000000 + i as i64,
                origin: AssetOrigin::LocalCapture,
                state: DeviceAssetState::Present,
                last_seen_at: now,
            })
            .unwrap();
    }

    for body in [
        json!({"device_id":"dev-cb","items":[]}),
        json!({"device_id":"dev-cb","scan_complete":false,"items":[]}),
    ] {
        let (_, incomplete) = send_json(&app, "POST", "/api/v1/sync/manifest", body).await;
        assert_eq!(incomplete["deleted_candidates"], json!([]));
        assert!(incomplete["manifest_id"].is_null());
    }
    // Send GZIP-compressed manifest missing 10 items (10% > 5% threshold) -> must trip circuit breaker
    let kept_items: Vec<Value> = (10..100)
        .map(|i| {
            json!({
                "local_id": format!("loc-{i:04}"),
                "file_size": 1024,
                "modified_at": 1700000000 + i as i64,
                "taken_at": 1700000000 + i as i64
            })
        })
        .collect();
    let raw_json =
        json!({ "device_id": "dev-cb", "scan_complete": true, "items": kept_items }).to_string();
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw_json.as_bytes()).unwrap();
    let gz_bytes = enc.finish().unwrap();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/manifest")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Body::from(gz_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let val: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(val["deleted_candidates"].as_array().unwrap().len(), 10);
    assert_eq!(val["requires_delete_confirm"], true);
    assert!(val["delete_confirm_reason"].as_str().unwrap().contains("10.0%"));

    // Empty manifest (simulated permission revocation) -> MUST also trip circuit breaker
    let (st, empty_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({ "device_id": "dev-cb", "scan_complete": true, "items": [] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(empty_val["requires_delete_confirm"], true);
    let (status, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({"device_id":"dev-cb","manifest_id":val["manifest_id"],"local_ids":["loc-0000"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn test_legacy_immich_v1_archive_compatibility() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(1, 125, 0)));
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _) = build_test_app(immich_url, &tmp);

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "legacy-dev", "platform": "android", "device_name": "Test"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xD9];
    let (ct, mp) = build_multipart_upload("legacy-dev", "loc-1", "a.jpg", 1732360000, &jpeg);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(mp))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (status, preview) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({"device_id":"legacy-dev","scan_complete":true,"items":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(preview["manifest_id"].is_string());
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({"device_id": "legacy-dev", "manifest_id":preview["manifest_id"], "local_ids": ["loc-1"]}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Verify legacy payload used `isArchived: true` instead of `visibility`
    let st = mock_state.lock().unwrap();
    let payload = st.last_update_payload.as_ref().unwrap();
    assert_eq!(payload["isArchived"], true);
    assert!(payload.get("visibility").is_none());
}

#[tokio::test]
async fn test_bootstrap_immich_timeline_buckets() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 2, 0)));
    {
        let mut st = mock_state.lock().unwrap();
        st.assets.insert(
            "boot-1".to_string(),
            MockImmichAsset {
                id: "boot-1".to_string(),
                sha1_hex: "1111111111111111111111111111111111111111".to_string(),
                bytes: vec![1, 2, 3],
                filename: "boot1.jpg".to_string(),
                mime_type: "image/jpeg".to_string(),
                created_at_rfc3339: "2025-06-01T10:00:00Z".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
        st.assets.insert(
            "boot-2".to_string(),
            MockImmichAsset {
                id: "boot-2".to_string(),
                sha1_hex: "2222222222222222222222222222222222222222".to_string(),
                bytes: vec![4, 5, 6],
                filename: "boot2.jpg".to_string(),
                mime_type: "image/jpeg".to_string(),
                created_at_rfc3339: "2025-06-02T10:00:00Z".to_string(),
                visibility: "archive".to_string(),
                is_archived: true,
                is_trashed: false,
            },
        );
    }

    let immich_url = start_mock_immich(mock_state).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _) = build_test_app(immich_url, &tmp);

    let (st, val) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let boot: BootstrapResponse = serde_json::from_value(val).unwrap();
    assert_eq!(boot.imported_or_updated, 2);
    assert_eq!(boot.active_count, 1);
    assert_eq!(boot.archived_count, 1);
}

#[tokio::test]
async fn test_100k_manifest_diff_performance() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 1, 0)));
    let immich_url = start_mock_immich(mock_state).await;
    let tmp = tempfile::tempdir().unwrap();
    let (_app, engine) = build_test_app(immich_url, &tmp);

    engine
        .store
        .register_device("perf-100k", Platform::Android, "1TB Flagship")
        .unwrap();

    // The default CI budget stays at 100k. Run larger, isolated cases with MESH_PERF_COUNT.
    let count: usize = std::env::var("MESH_PERF_COUNT")
        .map(|s| s.parse().expect("invalid MESH_PERF_COUNT"))
        .unwrap_or(100_000);
    assert!(matches!(count, 100_000 | 300_000 | 500_000 | 1_000_000));
    let now = Utc::now().timestamp();
    let assets: Vec<AssetRecord> = (0..count)
        .map(|i| AssetRecord {
            immich_asset_id: format!("id-{i:06}"),
            raw_sha1: format!("{i:040x}"),
            media_type: MediaType::Image,
            mime_type: "image/jpeg".to_string(),
            original_filename: format!("IMG_{i:06}.jpg"),
            file_size: 4_000_000,
            canonical_taken_at: 1600000000 + i as i64,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            live_photo_video_id: None,
            album_name: None,
            updated_at: now,
        })
        .collect();
    let t0 = Instant::now();
    engine.store.upsert_assets_batch(&assets).unwrap();
    eprintln!("seed {count} assets: {:?}", t0.elapsed());

    drop(assets);
    let t1 = Instant::now();
    let ack_items: Vec<coordinator::models::AckPulledItem> = (0..count)
        .map(|i| coordinator::models::AckPulledItem {
            immich_asset_id: format!("id-{i:06}"),
            local_id: format!("loc-{i:06}"),
            local_sha1: format!("{i:040x}"),
            file_size: 4_000_000,
            modified_at: 1600000000 + i as i64,
            exif_patched: false,
        })
        .collect();
    engine
        .store
        .ack_pulled_batch("perf-100k", &ack_items, None, None)
        .unwrap();
    eprintln!("seed {count} device_assets: {:?}", t1.elapsed());

    drop(ack_items);
    // Build manifest: omit 3 items (local deletions) and add 20 new items
    let mut manifest_items: Vec<ManifestItem> = (3..count)
        .map(|i| ManifestItem {
            local_id: format!("loc-{i:06}"),
            file_size: 4_000_000,
            modified_at: 1600000000 + i as i64,
            taken_at: 1600000000 + i as i64,
        })
        .collect();
    for j in 0..20 {
        manifest_items.push(ManifestItem {
            local_id: format!("new-loc-{j:03}"),
            file_size: 3_500_000,
            modified_at: now,
            taken_at: now,
        });
    }

    let start = Instant::now();
    let res = engine
        .process_manifest(ManifestRequest {
            device_id: "perf-100k".to_string(),
            scan_complete: true,
            available_storage_bytes: Some(500_000_000_000),
            items: manifest_items,
        })
        .await
        .unwrap();
    let elapsed = start.elapsed();
    eprintln!("{count}-asset manifest diff completed in {:?}", elapsed);

    assert_eq!(res.need_hash_local_ids.len(), 20);
    assert_eq!(res.deleted_candidates.len(), 3);
    assert!(!res.requires_delete_confirm);
    assert_eq!(res.pull_summary.missing_count, 0);
    assert!(res.pull_summary.storage_sufficient);
    let max_secs = if cfg!(debug_assertions) { 10.0 } else { 3.0 };
    let max_secs = max_secs * (count / 100_000) as f64;
    assert!(
        elapsed.as_secs_f64() < max_secs,
        "{count} manifest diff took too long: {:?} (limit: {}s)",
        elapsed,
        max_secs
    );
}

#[tokio::test]
async fn test_pull_batch_includes_backdated_and_restored_assets() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 1, 0)));
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _) = build_test_app(immich_url, &tmp);

    for (id, platform, name) in [
        ("dev-a", "android", "Android A"),
        ("dev-b", "ios", "iPhone B"),
    ] {
        let (st, _) = send_json(
            &app,
            "POST",
            "/api/v1/devices/register",
            json!({"device_id": id, "platform": platform, "device_name": name}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 1. Device A uploads a 2026 photo; Device B pulls and advances last_pull_taken_at to 2026
    let jpeg_2026 = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02, 0x01, 0xFF, 0xD9];
    let (ct1, mp1) = build_multipart_upload(
        "dev-a",
        "a-2026",
        "IMG_20260110_100000.jpg",
        1768010400,
        &jpeg_2026,
    );
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct1)
                .body(Body::from(mp1))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let up_2026: UploadResponse =
        serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/ack-pulled",
        json!({
            "device_id": "dev-b",
            "items": [{
                "immich_asset_id": up_2026.immich_asset_id,
                "local_id": "b-2026",
                "local_sha1": up_2026.raw_sha1,
                "file_size": jpeg_2026.len(),
                "modified_at": up_2026.canonical_taken_at,
                "exif_patched": false
            }],
            "cursor_taken_at": up_2026.canonical_taken_at,
            "cursor_asset_id": up_2026.immich_asset_id
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Later, Device A uploads an OLDER 2024 photo (canonical_taken_at < dev-b's last_pull_taken_at!)
    let jpeg_2024 = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02, 0x02, 0xFF, 0xD9];
    let (ct2, mp2) = build_multipart_upload(
        "dev-a",
        "a-2024",
        "IMG_20240501_080000.jpg",
        1714521600,
        &jpeg_2024,
    );
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct2)
                .body(Body::from(mp2))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let up_2024: UploadResponse =
        serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(up_2024.canonical_taken_at < up_2026.canonical_taken_at);

    // 3. Device B calls pull-batch without explicit cursor -> MUST receive the 2024 photo!
    let pull_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/pull-batch?device_id=dev-b&limit=50")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_resp.status(), StatusCode::OK);
    let pulled: PullBatchResponse =
        serde_json::from_slice(&pull_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(pulled.items.len(), 1);
    assert_eq!(pulled.items[0].immich_asset_id, up_2024.immich_asset_id);

    // 4. Explicit cursor_taken_at still filters when requested
    let pull_after = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/sync/pull-batch?device_id=dev-b&limit=50&cursor_taken_at={}&cursor_asset_id={}",
                    up_2024.canonical_taken_at, up_2024.immich_asset_id
                ))
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_after.status(), StatusCode::OK);
    let pulled_after: PullBatchResponse =
        serde_json::from_slice(&pull_after.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert!(pulled_after.items.is_empty());
}

#[tokio::test]
async fn test_bootstrap_then_check_hashes_enriches_metadata() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 2, 0)));
    let payload = b"bootstrapped-original-image-bytes".to_vec();
    let sha1_hex = hex::encode(Sha1::digest(&payload));
    {
        let mut st = mock_state.lock().unwrap();
        st.assets.insert(
            "boot-enrich-1".to_string(),
            MockImmichAsset {
                id: "boot-enrich-1".to_string(),
                sha1_hex: sha1_hex.clone(),
                bytes: payload.clone(),
                filename: "Vacation_2025.jpg".to_string(),
                mime_type: "image/jpeg".to_string(),
                created_at_rfc3339: "2025-07-01T10:00:00Z".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
    }

    let immich_url = start_mock_immich(mock_state).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(immich_url, &tmp);

    let (st, _) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    // Before check-hashes, bootstrapped record only has skeleton metadata
    let before = engine.store.get_asset("boot-enrich-1").unwrap().unwrap();
    assert!(before.raw_sha1.is_empty());
    assert_eq!(before.file_size, 0);

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "dev-enrich", "platform": "android", "device_name": "Phone"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // check-hashes matches via Immich bulk-upload-check and enriches coordinator asset + hash_aliases
    let (st, chk_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/check-hashes",
        json!({
            "device_id": "dev-enrich",
            "items": [{
                "local_id": "loc-vac",
                "sha1": sha1_hex,
                "file_size": payload.len(),
                "modified_at": 1751364000
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let chk: CheckHashesResponse = serde_json::from_value(chk_val).unwrap();
    assert!(chk.missing_local_ids.is_empty());
    assert_eq!(chk.linked.len(), 1);

    let after = engine.store.get_asset("boot-enrich-1").unwrap().unwrap();
    assert_eq!(after.raw_sha1, sha1_hex);
    assert_eq!(after.original_filename, "Vacation_2025.jpg");
    assert_eq!(after.file_size, payload.len() as i64);
    assert!(engine
        .store
        .lookup_asset_by_sha1(&sha1_hex)
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn test_bootstrap_immich_search_metadata_full() {
    let app_mock = Router::new()
        .route(
            "/api/server/version",
            get(|| async { Json(json!({ "major": 3, "minor": 0, "patch": 0 })) }),
        )
        .route(
            "/api/albums",
            get(|| async {
                Json(json!([
                    { "id": "alb-cam", "albumName": "Camera", "assetCount": 1000 },
                    { "id": "alb-shot", "albumName": "Screenshots", "assetCount": 20 },
                    { "id": "alb-trip", "albumName": "日本旅行", "assetCount": 50 },
                    { "id": "alb-ret", "albumName": "本地已删-待复核", "assetCount": 1 }
                ]))
            }),
        )
        .route(
            "/api/albums/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                match id.as_str() {
                    "alb-cam" => Json(json!({
                        "id": "alb-cam",
                        "albumName": "Camera",
                        // meta-img-1 is in BOTH Camera and Screenshots -> Screenshots MUST win!
                        "assets": [{ "id": "meta-img-1" }]
                    })),
                    "alb-shot" => Json(json!({
                        "id": "alb-shot",
                        "albumName": "Screenshots",
                        "assets": [{ "id": "meta-img-1" }]
                    })),
                    "alb-trip" => Json(json!({
                        "id": "alb-trip",
                        "albumName": "日本旅行",
                        "assets": [{ "id": "meta-img-2" }]
                    })),
                    _ => Json(json!({
                        "id": id,
                        "albumName": "本地已删-待复核",
                        "assets": [{ "id": "meta-arch-1" }]
                    })),
                }
            }),
        )
        .route(
            "/api/search/metadata",
            post(|Json(body): Json<Value>| async move {
                let vis = body["visibility"].as_str().unwrap_or("timeline");
                let page = body["page"].as_u64().unwrap_or(1);
                if vis == "timeline" && page == 1 {
                    Json(json!({
                        "assets": {
                            "items": [
                                {
                                    "id": "meta-img-1",
                                    "checksum": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/png",
                                    "originalFileName": "Screenshot_20250601.png",
                                    "fileCreatedAt": "2025-06-01T08:00:00Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": { "fileSizeInByte": 234567 }
                                }
                            ],
                            "nextPage": "2"
                        }
                    }))
                } else if vis == "timeline" && page == 2 {
                    Json(json!({
                        "assets": {
                            "items": [
                                {
                                    "id": "meta-img-2",
                                    "checksum": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/jpeg",
                                    "originalFileName": "DSC_0001.jpg",
                                    "fileCreatedAt": "2025-06-02T08:00:00Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": {
                                        "fileSizeInByte": 5432100,
                                        "dateTimeOriginal": "2025-06-02T16:00:00+08:00"
                                    }
                                },
                                {
                                    "id": "meta-img-3-qq-stripped",
                                    "checksum": "dddddddddddddddddddddddddddddddddddddddd",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/jpeg",
                                    "originalFileName": "Image_1335803950478.jpg",
                                    "fileCreatedAt": "2025-07-01T00:30:29.000Z",
                                    "localDateTime": "2025-07-01T00:30:29.000Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": {
                                        "fileSizeInByte": 123456,
                                        "dateTimeOriginal": "2025-07-01T00:30:29.000Z",
                                        "timeZone": "UTC",
                                        "make": null,
                                        "model": null
                                    }
                                },
                                {
                                    "id": "meta-img-4-tokyo-iana",
                                    "checksum": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/jpeg",
                                    "originalFileName": "IMG_20250602_170000.jpg",
                                    "fileCreatedAt": "2025-06-02T08:00:00.000Z",
                                    "localDateTime": "2025-06-02T17:00:00.000Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": {
                                        "fileSizeInByte": 3210000,
                                        "dateTimeOriginal": "2025-06-02T08:00:00.000Z",
                                        "timeZone": "Asia/Tokyo",
                                        "make": "Apple",
                                        "model": "iPhone 16 Pro"
                                    }
                                }
                            ],
                            "nextPage": null
                        }
                    }))
                } else {
                    Json(json!({
                        "assets": {
                            "items": [
                                {
                                    "id": "meta-arch-1",
                                    "checksum": "cccccccccccccccccccccccccccccccccccccccc",
                                    "type": "VIDEO",
                                    "originalMimeType": "video/mp4",
                                    "originalFileName": "VID_20250603.mp4",
                                    "fileCreatedAt": "2025-06-03T08:00:00Z",
                                    "visibility": "archive",
                                    "isTrashed": false,
                                    "exifInfo": { "fileSizeInByte": 98765432 }
                                }
                            ],
                            "nextPage": null
                        }
                    }))
                }
            }),
        )
        .route(
            "/api/assets/{id}/thumbnail",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/webp")],
                    b"FAKE-WEBP-THUMB".to_vec(),
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app_mock).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);

    let (st, val) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let boot: BootstrapResponse = serde_json::from_value(val).unwrap();
    assert_eq!(boot.imported_or_updated, 5);
    assert_eq!(boot.active_count, 4);
    assert_eq!(boot.archived_count, 1);

    let img1 = engine.store.get_asset("meta-img-1").unwrap().unwrap();
    assert_eq!(img1.original_filename, "Screenshot_20250601.png");
    assert_eq!(img1.mime_type, "image/png");
    assert_eq!(img1.file_size, 234567);
    assert_eq!(img1.exif_status, ExifStatus::MissingExif);
    assert!(engine
        .store
        .lookup_asset_by_sha1("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        .unwrap()
        .is_some());

    let img2 = engine.store.get_asset("meta-img-2").unwrap().unwrap();
    assert_eq!(img2.original_filename, "DSC_0001.jpg");
    assert_eq!(img2.file_size, 5432100);
    assert_eq!(img2.exif_status, ExifStatus::Ok);
    assert_eq!(img2.album_name.as_deref(), Some("日本旅行"));

    let img3 = engine.store.get_asset("meta-img-3-qq-stripped").unwrap().unwrap();
    assert_eq!(img3.exif_status, ExifStatus::MissingExif);

    let img4 = engine.store.get_asset("meta-img-4-tokyo-iana").unwrap().unwrap();
    assert_eq!(img4.exif_status, ExifStatus::Ok);
    assert_eq!(img4.tz_offset_seconds, Some(32400));

    let arch1 = engine.store.get_asset("meta-arch-1").unwrap().unwrap();
    assert_eq!(arch1.global_status, GlobalStatus::ArchivedRetention);
    assert_eq!(arch1.media_type, MediaType::Video);
    assert_eq!(arch1.file_size, 98765432);
    // Retention album must NOT be treated as a user cloud album
    assert_eq!(arch1.album_name, None);

    // Verify pull-batch returns cloud album_name to clients
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "alb-phone", "platform": "android", "device_name": "Phone"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pull_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/pull-batch?device_id=alb-phone&limit=50")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_resp.status(), StatusCode::OK);
    let pulled: PullBatchResponse =
        serde_json::from_slice(&pull_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(pulled.items.len(), 4);
    let pulled_img1 = pulled.items.iter().find(|i| i.immich_asset_id == "meta-img-1").unwrap();
    let pulled_img2 = pulled.items.iter().find(|i| i.immich_asset_id == "meta-img-2").unwrap();
    // Specific album Screenshots MUST beat generic catch-all Camera
    assert_eq!(pulled_img1.album_name.as_deref(), Some("Screenshots"));
    assert_eq!(pulled_img2.album_name.as_deref(), Some("日本旅行"));

    // Verify manifest returns per-album pull breakdown
    let (st, m_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({"device_id": "alb-phone", "items": []}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let albums_arr = m_val["pull_summary"]["albums"].as_array().unwrap();
    assert_eq!(albums_arr.len(), 3);
    assert!(albums_arr.iter().all(|a| a["cover_asset_id"].as_str().is_some()));

    // Verify albums_json filters pull-batch to only selected albums
    let filtered_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/pull-batch?device_id=alb-phone&limit=50&albums_json=%5B%22Screenshots%22%5D")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(filtered_resp.status(), StatusCode::OK);
    let filtered: PullBatchResponse =
        serde_json::from_slice(&filtered_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(filtered.items.len(), 1);
    assert_eq!(filtered.items[0].immich_asset_id, "meta-img-1");

    // Verify order=DESC returns newest item first (for gallery preview)
    let desc_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/pull-batch?device_id=alb-phone&limit=50&order=DESC")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(desc_resp.status(), StatusCode::OK);
    let desc_pulled: PullBatchResponse =
        serde_json::from_slice(&desc_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(desc_pulled.items.len(), 4);
    assert_eq!(desc_pulled.items[0].immich_asset_id, "meta-img-3-qq-stripped");
    assert_eq!(desc_pulled.items[3].immich_asset_id, "meta-img-1");

    // Verify thumbnail proxy endpoint streams Immich thumbnail with content-type
    let thumb_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/thumbnail/meta-img-1?size=thumbnail")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(thumb_resp.status(), StatusCode::OK);
    assert_eq!(
        thumb_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/webp"
    );
    let thumb_bytes = thumb_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&thumb_bytes[..], b"FAKE-WEBP-THUMB");
}

#[tokio::test]
async fn test_immich_v3_album_mapping_via_timeline_buckets() {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AlbumTimelineQuery {
        album_id: Option<String>,
        time_bucket: Option<String>,
    }

    // Simulate Immich v3.1.0:
    // - GET /api/albums/{id} returns metadata ONLY (NO embedded `assets` array!)
    // - Album contents come from GET /api/timeline/buckets?albumId=... & GET /api/timeline/bucket?albumId=...&timeBucket=...
    let app_mock = Router::new()
        .route(
            "/api/server/version",
            get(|| async { Json(json!({ "major": 3, "minor": 1, "patch": 0 })) }),
        )
        .route(
            "/api/albums",
            get(|| async {
                Json(json!([
                    { "id": "alb-cam", "albumName": "Camera", "assetCount": 2 },
                    { "id": "alb-ss", "albumName": "Screenshots", "assetCount": 1 },
                    { "id": "alb-wx", "albumName": "WeiXin", "assetCount": 1 }
                ]))
            }),
        )
        .route(
            "/api/albums/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                // Immich v3: NO `assets` key!
                Json(json!({ "id": id, "albumName": "metadata-only" }))
            }),
        )
        .route(
            "/api/timeline/buckets",
            get(|Query(q): Query<AlbumTimelineQuery>| async move {
                // Immich v3.3+/v3.4 returns date-only YYYY-MM-DD bucket IDs
                match q.album_id.as_deref() {
                    Some("alb-cam") => Json(json!([
                        { "timeBucket": "2026-03-01", "count": 2 }
                    ])),
                    Some("alb-ss") => Json(json!([
                        { "timeBucket": "2026-03-01", "count": 1 }
                    ])),
                    Some("alb-wx") => Json(json!([
                        { "timeBucket": "2026-02-01", "count": 1 }
                    ])),
                    _ => Json(json!([])),
                }
            }),
        )
        .route(
            "/api/timeline/bucket",
            get(|Query(q): Query<AlbumTimelineQuery>| async move {
                // Immich v3.4 getTimeBucket requires YYYY-MM-DDT00:00:00.000Z (bare date yields empty on non-UTC TZ)
                match (q.album_id.as_deref(), q.time_bucket.as_deref()) {
                    (Some("alb-cam"), Some("2026-03-01T00:00:00.000Z")) => {
                        Json(json!({ "id": ["v3-shot-1", "v3-cam-1"] }))
                    }
                    (Some("alb-ss"), Some("2026-03-01T00:00:00.000Z")) => {
                        Json(json!({ "id": ["v3-shot-1"] }))
                    }
                    (Some("alb-wx"), Some("2026-02-01T00:00:00.000Z")) => {
                        Json(json!({ "id": ["v3-wx-1"] }))
                    }
                    _ => Json(json!({ "id": [] })),
                }
            }),
        )
        .route(
            "/api/search/metadata",
            post(|Json(body): Json<Value>| async move {
                let vis = body["visibility"].as_str().unwrap_or("timeline");
                if vis == "timeline" {
                    Json(json!({
                        "assets": {
                            "items": [
                                {
                                    "id": "v3-shot-1",
                                    "checksum": "1111111111111111111111111111111111111111",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/png",
                                    "originalFileName": "Screenshot_2026-03-14.png",
                                    "fileCreatedAt": "2026-03-14T10:00:00Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": { "fileSizeInByte": 500000 }
                                },
                                {
                                    "id": "v3-cam-1",
                                    "checksum": "2222222222222222222222222222222222222222",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/jpeg",
                                    "originalFileName": "IMG_20260314.jpg",
                                    "fileCreatedAt": "2026-03-14T11:00:00Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": { "fileSizeInByte": 3000000 }
                                },
                                {
                                    "id": "v3-wx-1",
                                    "checksum": "3333333333333333333333333333333333333333",
                                    "type": "IMAGE",
                                    "originalMimeType": "image/jpeg",
                                    "originalFileName": "mmexport_1.jpg",
                                    "fileCreatedAt": "2026-02-10T10:00:00Z",
                                    "visibility": "timeline",
                                    "isTrashed": false,
                                    "exifInfo": { "fileSizeInByte": 400000 }
                                }
                            ],
                            "nextPage": null
                        }
                    }))
                } else {
                    Json(json!({ "assets": { "items": [], "nextPage": null } }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app_mock).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);

    let (st, val) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let boot: BootstrapResponse = serde_json::from_value(val).unwrap();
    assert_eq!(boot.imported_or_updated, 3);

    // Screenshot belongs to both Camera & Screenshots -> MUST map to Screenshots via timeline buckets!
    assert_eq!(
        engine.store.get_asset("v3-shot-1").unwrap().unwrap().album_name.as_deref(),
        Some("Screenshots")
    );
    assert_eq!(
        engine.store.get_asset("v3-cam-1").unwrap().unwrap().album_name.as_deref(),
        Some("Camera")
    );
    assert_eq!(
        engine.store.get_asset("v3-wx-1").unwrap().unwrap().album_name.as_deref(),
        Some("WeiXin")
    );
}

#[tokio::test]
async fn test_large_harmonyos_manifest_over_2mb_succeeds() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(3, 4, 2)));
    let immich_url = start_mock_immich(mock_state).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _) = build_test_app(immich_url, &tmp);

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({
            "device_id": "harmonyos-large-gallery",
            "platform": "harmonyos",
            "device_name": "HarmonyOS 55k Test"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 25,000 items with HarmonyOS PhotoAccessHelper URIs (~3.8 MB JSON, well above Axum's 2 MB default limit)
    let items: Vec<Value> = (0..25_000)
        .map(|i| {
            json!({
                "local_id": format!("file://media/Photo/{i}/IMG_20261126_{i:06}/IMG_20261126_{i:06}.jpg"),
                "file_size": 3_200_000,
                "modified_at": 1_732_000_000 + i,
                "taken_at": 1_732_000_000 + i
            })
        })
        .collect();

    let payload = json!({
        "device_id": "harmonyos-large-gallery",
        "available_storage_bytes": 125_000_000_000_i64,
        "items": items
    });
    let payload_len = serde_json::to_vec(&payload).unwrap().len();
    assert!(
        payload_len > 3 * 1024 * 1024,
        "test payload should exceed Axum's 2 MB default limit (got {} bytes)",
        payload_len
    );

    let (st, val) = send_json(&app, "POST", "/api/v1/sync/manifest", payload).await;
    assert_eq!(st, StatusCode::OK);
    let resp: coordinator::models::ManifestResponse = serde_json::from_value(val).unwrap();
    assert_eq!(resp.need_hash_local_ids.len(), 25_000);
}

#[tokio::test]
async fn test_payload_sha1_dedup_ghost_pruning_and_web_admin() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(3, 4, 2)));
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(immich_url, &tmp);

    // 1. Web Admin Dashboard HTML at GET /
    let web_resp = app
        .clone()
        .oneshot(Request::builder().method("GET").uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(web_resp.status(), StatusCode::OK);
    let html_bytes = web_resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&html_bytes);
    assert!(html.contains("Immich Mesh Sync"));
    assert!(html.contains("/api/v1/admin/overview"));

    // Register two devices
    for (id, platform, name) in [
        ("iphone-a", "ios", "iPhone Pro"),
        ("android-b", "android", "Old Android"),
    ] {
        let (st, _) = send_json(
            &app,
            "POST",
            "/api/v1/devices/register",
            json!({"device_id": id, "platform": platform, "device_name": name}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 2. Build two copies of the exact same JPEG image: one bare (no EXIF) and one EXIF-injected
    let bare_jpeg = vec![
        0xFF, 0xD8,
        0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01,
        0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0x11, 0x22, 0x33,
        0xFF, 0xD9,
    ];
    let exif_jpeg = coordinator::exifnorm::inject_jpeg_exif_lossless(&bare_jpeg, 1732360000, 28800)
        .expect("inject EXIF");
    assert_ne!(bare_jpeg, exif_jpeg);

    let bare_payload = coordinator::exifnorm::compute_image_payload_sha1(&bare_jpeg).unwrap();
    let exif_payload = coordinator::exifnorm::compute_image_payload_sha1(&exif_jpeg).unwrap();
    assert_eq!(bare_payload, exif_payload);

    // iPhone uploads EXIF-repaired copy
    let (ct, mp) = build_multipart_upload("iphone-a", "ios-1", "IMG_001.jpg", 1732360000, &exif_jpeg);
    let up_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(mp))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    let uploaded: UploadResponse =
        serde_json::from_slice(&up_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!uploaded.duplicate);

    // Old Android checks hashes with bare (EXIF-stripped) raw SHA-1 + matching payload_sha1 -> auto LINKED!
    let bare_raw_sha1 = hex::encode(Sha1::digest(&bare_jpeg));
    assert_ne!(bare_raw_sha1, uploaded.raw_sha1);
    let (st, chk_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/check-hashes",
        json!({
            "device_id": "android-b",
            "items": [{
                "local_id": "img:999",
                "sha1": bare_raw_sha1,
                "payload_sha1": bare_payload,
                "file_size": bare_jpeg.len(),
                "modified_at": 1732360000
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let chk: CheckHashesResponse = serde_json::from_value(chk_val).unwrap();
    assert!(chk.missing_local_ids.is_empty());
    assert_eq!(chk.linked.len(), 1);
    assert_eq!(chk.linked[0].immich_asset_id, uploaded.immich_asset_id);

    // 3. Admin overview reflects stats, payload index coverage & both devices
    let (st, ov_val) = send_json(&app, "GET", "/api/v1/admin/overview", json!(null)).await;
    assert_eq!(st, StatusCode::OK);
    let ov: coordinator::models::AdminOverviewResponse = serde_json::from_value(ov_val).unwrap();
    assert!(ov.immich_reachable);
    assert_eq!(ov.stats.active_count, 1);
    assert_eq!(ov.stats.payload_indexed_count, 1);
    assert_eq!(ov.devices.len(), 2);

    // 4. Ghost pruning: seed an extra asset in coordinator SQLite that no longer exists in Immich,
    //    then run bootstrap-immich -> vanished ghost is automatically pruned to DELETED_PERMANENT!
    engine
        .store
        .upsert_asset(&AssetRecord {
            immich_asset_id: "ghost-merged-dup".to_string(),
            raw_sha1: "deadbeef00000000000000000000000000000000".to_string(),
            media_type: MediaType::Image,
            mime_type: "image/jpeg".to_string(),
            original_filename: "DUP.jpg".to_string(),
            file_size: 1234,
            canonical_taken_at: 1700000000,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            live_photo_video_id: None,
            album_name: None,
            updated_at: 1700000000,
        })
        .unwrap();

    let (st, boot_val) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let boot: BootstrapResponse = serde_json::from_value(boot_val).unwrap();
    assert_eq!(boot.pruned_count, 1);
    assert_eq!(
        engine.store.get_asset("ghost-merged-dup").unwrap().unwrap().global_status,
        GlobalStatus::DeletedPermanent
    );

    // 5. Retention list + restore via Web Admin API
    let (status, preview) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({"device_id":"android-b","scan_complete":true,"items":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(preview["manifest_id"].is_string());
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({ "device_id": "android-b", "manifest_id":preview["manifest_id"], "local_ids": ["img:999"] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, ret_val) = send_json(&app, "GET", "/api/v1/admin/retention?limit=20&offset=0", json!(null)).await;
    assert_eq!(st, StatusCode::OK);
    let ret: coordinator::models::RetentionListResponse = serde_json::from_value(ret_val).unwrap();
    assert_eq!(ret.total, 1);
    assert_eq!(ret.items[0].immich_asset_id, uploaded.immich_asset_id);

    let (st, restore_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/retention/restore",
        json!({ "asset_ids": [uploaded.immich_asset_id] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let restored: coordinator::models::RestoreRetentionResponse =
        serde_json::from_value(restore_val).unwrap();
    assert_eq!(restored.restored_count, 1);
    assert_eq!(
        engine.store.get_asset(&uploaded.immich_asset_id).unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
}

fn seed_mock_jpegs(state: &Arc<Mutex<MockImmichState>>, count: usize) {
    let mut st = state.lock().unwrap();
    for i in 0..count {
        let id = format!("idx-{i:04}");
        // Unique minimal JPEG per asset (scan data differs) so every payload hash is distinct.
        let bytes = vec![
            0xFF, 0xD8,
            0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01,
            0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, (i & 0xFF) as u8, ((i >> 8) & 0xFF) as u8, 0x33,
            0xFF, 0xD9,
        ];
        st.assets.insert(
            id.clone(),
            MockImmichAsset {
                id,
                sha1_hex: hex::encode(Sha1::digest(&bytes)),
                bytes,
                filename: format!("IDX_{i:04}.jpg"),
                mime_type: "image/jpeg".to_string(),
                created_at_rfc3339: "2025-06-01T10:00:00Z".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
    }
}

async fn wait_payload_index_idle(app: &Router) -> PayloadIndexStatus {
    for _ in 0..400 {
        let (st, val) = send_json(app, "GET", "/api/v1/admin/payload-index-status", json!({})).await;
        assert_eq!(st, StatusCode::OK);
        let status: PayloadIndexStatus = serde_json::from_value(val).unwrap();
        if !status.running {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("payload indexer did not become idle in time");
}

#[tokio::test]
async fn test_payload_indexer_concurrency_and_graceful_stop() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 2, 0)));
    seed_mock_jpegs(&mock_state, 12);
    mock_state.lock().unwrap().download_delay_ms = 60;
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _engine) = build_test_app(immich_url, &tmp);

    let (st, _) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);

    // Stop while idle is a harmless no-op.
    let (st, val) = send_json(&app, "POST", "/api/v1/admin/stop-payload-index", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let idle: PayloadIndexStatus = serde_json::from_value(val).unwrap();
    assert!(!idle.running);

    // 1. Start with low-load concurrency 1, then stop shortly after: queued files must be skipped.
    let (st, val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/index-payload-hashes",
        json!({ "concurrency": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let started: PayloadIndexStatus = serde_json::from_value(val).unwrap();
    assert!(started.running);
    assert_eq!(started.concurrency, 1);
    assert_eq!(started.total_candidates, 12);

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let (st, val) = send_json(&app, "POST", "/api/v1/admin/stop-payload-index", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let stopping: PayloadIndexStatus = serde_json::from_value(val).unwrap();
    assert!(stopping.cancelled);

    let stopped = wait_payload_index_idle(&app).await;
    assert!(stopped.cancelled, "run should be reported as manually stopped");
    assert!(stopped.processed >= 1, "in-flight work should finish");
    assert!(
        stopped.processed < stopped.total_candidates,
        "stop must skip queued files (processed {} of {})",
        stopped.processed,
        stopped.total_candidates
    );
    assert_eq!(stopped.indexed, stopped.processed);
    assert!(stopped.message.contains("已手动停止"));

    // 2. Resume incrementally with an out-of-range concurrency (clamped to max 8) via raw JSON.
    let first_done = stopped.indexed;
    let (st, val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/index-payload-hashes",
        json!({ "concurrency": 64 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let resumed: PayloadIndexStatus = serde_json::from_value(val).unwrap();
    assert_eq!(resumed.concurrency, 8);
    assert!(!resumed.cancelled);
    assert_eq!(resumed.total_candidates, 12 - first_done);

    let finished = wait_payload_index_idle(&app).await;
    assert!(!finished.cancelled);
    assert_eq!(finished.indexed, 12 - first_done);
    assert_eq!(finished.failed, 0);

    // 3. Legacy empty-body POST still works and reports everything indexed.
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/admin/index-payload-hashes")
        .header(header::AUTHORIZATION, "Bearer secret-sync-token")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let done: PayloadIndexStatus =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!done.running);
    assert_eq!(done.total_candidates, 0);
    assert_eq!(done.concurrency, 1);
}

#[tokio::test]
async fn test_payload_indexer_duplicate_collision_and_skip_marker() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(2, 2, 0)));
    let bare_jpeg = vec![
        0xFF, 0xD8,
        0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01,
        0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0x55, 0x66, 0x77,
        0xFF, 0xD9,
    ];
    let exif_jpeg = coordinator::exifnorm::inject_jpeg_exif_lossless(&bare_jpeg, 1732360000, 28800)
        .expect("inject EXIF");
    let expected_payload = coordinator::exifnorm::compute_image_payload_sha1(&bare_jpeg).unwrap();
    let disguised_heic = b"0000ftypheicfakebytes".to_vec();

    {
        let mut st = mock_state.lock().unwrap();
        for (id, name, bytes) in [
            ("dup-a", "IMG_A.jpg", bare_jpeg.clone()),
            ("dup-b", "IMG_B.jpg", exif_jpeg.clone()),
            ("fake-jpg", "FAKE.jpg", disguised_heic),
        ] {
            st.assets.insert(
                id.to_string(),
                MockImmichAsset {
                    id: id.to_string(),
                    sha1_hex: hex::encode(Sha1::digest(&bytes)),
                    bytes,
                    filename: name.to_string(),
                    mime_type: "image/jpeg".to_string(),
                    created_at_rfc3339: "2025-06-01T10:00:00Z".to_string(),
                    visibility: "timeline".to_string(),
                    is_archived: false,
                    is_trashed: false,
                },
            );
        }
    }

    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(immich_url, &tmp);

    let (st, _) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);

    // Run 1: indexes both duplicates (same payload_sha1) + marks disguised file skipped.
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/index-payload-hashes",
        json!({ "concurrency": 2 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run1 = wait_payload_index_idle(&app).await;
    assert_eq!(run1.indexed, 2);
    assert_eq!(run1.skipped, 1);
    assert_eq!(run1.failed, 0);

    // Run 2: MUST have 0 remaining candidates (no ping-pong between dup-a & dup-b, no re-download of fake-jpg!)
    let (st, val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/index-payload-hashes",
        json!({ "concurrency": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run2: PayloadIndexStatus = serde_json::from_value(val).unwrap();
    assert!(!run2.running);
    assert_eq!(run2.total_candidates, 0);

    let (st, ov_val) = send_json(&app, "GET", "/api/v1/admin/overview", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ov_val["stats"]["indexable_image_count"], 3);
    assert_eq!(ov_val["stats"]["payload_indexed_count"], 3);

    // Now delete whichever duplicate held the primary slot in Immich & prune via bootstrap:
    // lookup_active_or_archived_by_payload_sha1 must STILL resolve to the surviving duplicate!
    let primary = engine
        .store
        .lookup_active_or_archived_by_payload_sha1(&expected_payload)
        .unwrap()
        .expect("primary payload hit")
        .0;
    let survivor = if primary == "dup-a" { "dup-b" } else { "dup-a" };
    mock_state.lock().unwrap().assets.remove(&primary);
    // Advance at least 1s so updated_at < sync_ts triggers ghost pruning cleanly
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let (st, boot_val) = send_json(&app, "POST", "/api/v1/admin/bootstrap-immich", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(boot_val["pruned_count"], 1);

    let hit_after = engine
        .store
        .lookup_active_or_archived_by_payload_sha1(&expected_payload)
        .unwrap()
        .expect("surviving duplicate should still resolve");
    assert_eq!(hit_after.0, survivor);
    assert_eq!(hit_after.1, GlobalStatus::Active);
}

#[tokio::test]
async fn test_admin_v09_retention_trash_device_delete_autobootstrap_and_logs() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(3, 4, 2)));
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(immich_url, &tmp);

    // 1. Register a device and upload an asset, then move it to retention
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "old-phone", "platform": "android", "device_name": "Old Pixel"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01, 0xFF, 0xD9];
    let (ct, mp) = build_multipart_upload("old-phone", "img:1", "RET_TEST.jpg", 1732360000, &jpeg);
    let up_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(mp))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    let uploaded: UploadResponse =
        serde_json::from_slice(&up_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();

    let (status, preview) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({"device_id":"old-phone","scan_complete":true,"items":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(preview["manifest_id"].is_string());
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({"device_id": "old-phone", "manifest_id":preview["manifest_id"], "local_ids": ["img:1"]}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Soft-trash retention asset via admin API (must send force=false to Immich!)
    let (st, trash_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/retention/trash",
        json!({"asset_ids": [uploaded.immich_asset_id]}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(trash_val["trashed_count"], 1);
    {
        let ms = mock_state.lock().unwrap();
        let last = ms.last_update_payload.as_ref().unwrap();
        assert_eq!(last["force"], false);
        assert!(ms.assets.get(&uploaded.immich_asset_id).unwrap().is_trashed);
    }
    let rec = engine.store.get_asset(&uploaded.immich_asset_id).unwrap().unwrap();
    assert_eq!(rec.global_status, GlobalStatus::Trashed);

    // 3. Configure & persist auto-bootstrap schedule
    let (st, ab_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/auto-bootstrap",
        json!({"interval_mins": 360}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ab_val["interval_mins"], 360);
    assert_eq!(
        engine.store.get_meta("auto_bootstrap_interval_mins").unwrap().as_deref(),
        Some("360")
    );

    // 4. Delete obsolete device record (must NOT touch assets table!)
    let (st, del_val) = send_json(&app, "DELETE", "/api/v1/admin/devices/old-phone", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_val["device_id"], "old-phone");
    assert_eq!(del_val["removed_device_assets"], 1);
    assert!(engine.store.get_device("old-phone").unwrap().is_none());
    assert!(engine.store.get_asset(&uploaded.immich_asset_id).unwrap().is_some());

    // 5. Recent logs endpoint must include the recorded admin operations
    let (st, logs_val) = send_json(&app, "GET", "/api/v1/admin/logs?limit=50", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let entries = logs_val["entries"].as_array().unwrap();
    assert!(entries.len() >= 3, "expected at least 3 log entries, got {}", entries.len());

    // 6. Overview includes auto_bootstrap & heic_transcode_available
    let (st, ov_val) = send_json(&app, "GET", "/api/v1/admin/overview", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ov_val["auto_bootstrap"]["interval_mins"], 360);
    assert!(ov_val["heic_transcode_available"].is_boolean());

    // 7. Download with ?heic_compat=jpg when heif-convert is absent returns 501 gracefully
    if !engine.heic_transcode_available() {
        let dl_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/v1/sync/download/{}?heic_compat=jpg", uploaded.immich_asset_id))
                    .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dl_resp.status(), StatusCode::NOT_IMPLEMENTED);
    }
}

#[tokio::test]
async fn test_live_photo_filtering_remux_and_moving_photo_upload() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(3, 4, 2)));
    let mock_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(mock_url, &tmp);

    // Seed a parent iOS Live Photo still + its companion QuickTime .mov child in SQLite & Mock Immich
    let now = 1_760_000_000i64;
    let build_box = |fourcc: &[u8; 4], payload: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    };
    let build_full_box = |fourcc: &[u8; 4], ver: u8, flags: [u8; 3], body: &[u8]| -> Vec<u8> {
        let mut p = Vec::with_capacity(4 + body.len());
        p.push(ver);
        p.extend_from_slice(&flags);
        p.extend_from_slice(body);
        build_box(fourcc, &p)
    };

    // Minimal valid QuickTime .mov (ftyp=qt  , mdat before moov, vide track)
    let ftyp = build_box(b"ftyp", b"qt  \x20\x05\x03\x00qt  ");
    let frame = b"FAKE_HEVC_LIVE_VIDEO_FRAME";
    let mdat_off = (ftyp.len() + 8) as u32;
    let mdat = build_box(b"mdat", frame);
    let mut hvc1_p = vec![0u8; 78];
    hvc1_p[7] = 1;
    hvc1_p.extend_from_slice(&build_box(b"hvcC", &[1, 2, 3, 4]));
    let stsd = build_full_box(b"stsd", 0, [0, 0, 0], &[&1u32.to_be_bytes()[..], &build_box(b"hvc1", &hvc1_p)].concat());
    let stts = build_full_box(b"stts", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 20]);
    let stsc = build_full_box(b"stsc", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
    let stsz = build_full_box(b"stsz", 0, [0, 0, 0], &[&0u32.to_be_bytes()[..], &1u32.to_be_bytes()[..], &(frame.len() as u32).to_be_bytes()[..]].concat());
    let stco = build_full_box(b"stco", 0, [0, 0, 0], &[&1u32.to_be_bytes()[..], &mdat_off.to_be_bytes()[..]].concat());
    let stbl = build_box(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
    let dinf = build_box(b"dinf", &build_full_box(b"dref", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 0, 0, 12, b'u', b'r', b'l', b' ', 0, 0, 0, 1]));
    let minf = build_box(b"minf", &[build_full_box(b"vmhd", 0, [0, 0, 1], &[0u8; 8]), dinf, stbl].concat());
    let hdlr = build_full_box(b"hdlr", 0, [0, 0, 0], &[b"mhlr".as_slice(), b"vide".as_slice(), &[0u8; 12], b"Video\0"].concat());
    let mdia = build_box(b"mdia", &[build_full_box(b"mdhd", 0, [0, 0, 0], &[0u8; 20]), hdlr, minf].concat());
    let trak = build_box(b"trak", &[build_full_box(b"tkhd", 0, [0, 0, 3], &[0u8; 80]), mdia].concat());
    let moov = build_box(b"moov", &[build_full_box(b"mvhd", 0, [0, 0, 0], &[0u8; 96]), trak].concat());
    let sample_mov = [ftyp, mdat, moov].concat();

    {
        let mut ms = mock_state.lock().unwrap();
        ms.assets.insert(
            "lp-vid-1".to_string(),
            MockImmichAsset {
                id: "lp-vid-1".to_string(),
                sha1_hex: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                bytes: sample_mov,
                mime_type: "video/quicktime".to_string(),
                filename: "IMG_LIVE.MOV".to_string(),
                created_at_rfc3339: "2025-10-09T08:00:00Z".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
    }

    engine
        .store
        .upsert_asset(&AssetRecord {
            immich_asset_id: "lp-img-1".to_string(),
            raw_sha1: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            media_type: MediaType::Image,
            mime_type: "image/jpeg".to_string(),
            original_filename: "IMG_LIVE.JPG".to_string(),
            file_size: 4096,
            canonical_taken_at: now,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            live_photo_video_id: Some("lp-vid-1".to_string()),
            album_name: Some("Camera".to_string()),
            updated_at: now,
        })
        .unwrap();
    engine
        .store
        .upsert_asset(&AssetRecord {
            immich_asset_id: "lp-vid-1".to_string(),
            raw_sha1: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            media_type: MediaType::Video,
            mime_type: "video/quicktime".to_string(),
            original_filename: "IMG_LIVE.MOV".to_string(),
            file_size: 2048,
            canonical_taken_at: now,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            live_photo_video_id: None,
            album_name: Some("Camera".to_string()),
            updated_at: now,
        })
        .unwrap();

    // 1. Register client and verify manifest/pull_batch EXCLUDES standalone child lp-vid-1
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "lp-phone", "platform": "harmonyos", "device_name": "Mate"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, m_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({"device_id": "lp-phone", "items": []}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(m_val["pull_summary"]["missing_count"], 1);

    let pull_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/pull-batch?device_id=lp-phone&limit=50")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_resp.status(), StatusCode::OK);
    let pulled: PullBatchResponse =
        serde_json::from_slice(&pull_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(pulled.items.len(), 1);
    assert_eq!(pulled.items[0].immich_asset_id, "lp-img-1");
    assert_eq!(pulled.items[0].live_photo_video_id.as_deref(), Some("lp-vid-1"));

    // 2. Verify GET /api/v1/sync/live-video/lp-vid-1 remuxes .mov -> faststart mp42 .mp4
    let lv_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/sync/live-video/lp-vid-1")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lv_resp.status(), StatusCode::OK);
    assert_eq!(lv_resp.headers().get(header::CONTENT_TYPE).unwrap(), "video/mp4");
    assert_eq!(lv_resp.headers().get("x-live-video-remuxed").unwrap(), "true");
    let mp4_bytes = lv_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&mp4_bytes[4..12], b"ftypmp42");

    // 3. Verify POST /api/v1/sync/upload with companion `live_photo_video` uploads both & links ID
    let boundary = "----LiveBoundary777";
    let mut mp = Vec::new();
    for (k, v) in [
        ("device_id", "lp-phone"),
        ("local_id", "hm:moving:1"),
        ("original_filename", "HM_MOVING.jpg"),
        ("media_type", "IMAGE"),
        ("taken_at", "1760000100"),
        ("modified_at", "1760000100"),
    ] {
        mp.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"live_photo_video\"; filename=\"HM_MOVING.mp4\"\r\nContent-Type: video/mp4\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(&mp4_bytes);
    mp.extend_from_slice(b"\r\n");
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"HM_MOVING.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xD9]);
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let up_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
                .body(Body::from(mp))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    let up: UploadResponse =
        serde_json::from_slice(&up_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(up.live_photo_video_id.is_some(), "still upload must record linked live_photo_video_id");
}

#[tokio::test]
async fn test_admin_sqlite_backup_and_auth_rejection() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(3, 4, 2)));
    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, _) = build_test_app(immich_url, &tmp);

    // 1. Register a device so the database has verifiable rows.
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({"device_id": "backup-dev-1", "platform": "android", "device_name": "Backup Phone"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Wrong token and missing token must both be rejected with 401.
    for bad_auth in [None, Some("Bearer wrong-token"), Some("Bearer secret-sync-toke")] {
        let mut req_builder = Request::builder().method("GET").uri("/api/v1/admin/backup");
        if let Some(h) = bad_auth {
            req_builder = req_builder.header(header::AUTHORIZATION, h);
        }
        let resp = app
            .clone()
            .oneshot(req_builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // 3. Valid token downloads a consistent standalone SQLite 3 database snapshot.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/admin/backup")
                .header(header::AUTHORIZATION, "Bearer secret-sync-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/vnd.sqlite3")
    );
    let cd = resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cd.contains("coordinator-backup-") && cd.contains(".db"));

    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.starts_with(b"SQLite format 3\0"));
    let dir = tmp.path().join("tmp");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

    // Dropping a download before the first chunk must release the private snapshot.
    let interrupted = app.clone().oneshot(
        Request::builder()
            .method("GET")
            .uri("/api/v1/admin/backup")
            .header(header::AUTHORIZATION, "Bearer secret-sync-token")
            .body(Body::empty()).unwrap(),
    ).await.unwrap();
    assert_eq!(interrupted.status(), StatusCode::OK);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    drop(interrupted);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

    // 4. Write downloaded snapshot to disk and verify it opens cleanly and contains our device.
    let verify_path = tmp.path().join("verified-snapshot.db");
    std::fs::write(&verify_path, &bytes).unwrap();
    let conn = rusqlite::Connection::open(&verify_path).unwrap();
    let dev_name: String = conn
        .query_row(
            "SELECT device_name FROM devices WHERE device_id = 'backup-dev-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dev_name, "Backup Phone");
}

async fn mock_update_single_asset(
    State(s): State<Arc<Mutex<MockImmichState>>>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> StatusCode {
    let mut st = s.lock().unwrap();
    st.last_update_payload = Some(body.clone());
    if let Some(a) = st.assets.get_mut(&id) {
        if let Some(dt) = body["dateTimeOriginal"].as_str() {
            a.created_at_rfc3339 = dt.to_string();
        }
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

#[tokio::test]
async fn test_admin_time_fix_scan_apply_and_undo() {
    let mock_state = Arc::new(Mutex::new(MockImmichState::new(3, 4, 2)));
    {
        let mut st = mock_state.lock().unwrap();
        // 1. WeChat file whose filename ms timestamp is 2021-05-01, but Immich DB has 2025-11-01
        st.assets.insert(
            "tf-wx-1".to_string(),
            MockImmichAsset {
                id: "tf-wx-1".to_string(),
                sha1_hex: "aaa111".to_string(),
                filename: "mmexport1619841600000.jpg".to_string(),
                mime_type: "image/jpeg".to_string(),
                bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
                created_at_rfc3339: "2025-11-01T10:00:00+08:00".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
        // 2. QQ 14-digit compact filename with Live Photo companion video
        st.assets.insert(
            "tf-qq-live".to_string(),
            MockImmichAsset {
                id: "tf-qq-live".to_string(),
                sha1_hex: "bbb222".to_string(),
                filename: "QQ图片20220815143000.jpg".to_string(),
                mime_type: "image/jpeg".to_string(),
                bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
                created_at_rfc3339: "2025-11-01T10:00:00+08:00".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
        st.assets.insert(
            "tf-qq-live-vid".to_string(),
            MockImmichAsset {
                id: "tf-qq-live-vid".to_string(),
                sha1_hex: "ccc333".to_string(),
                filename: "QQ图片20220815143000.mp4".to_string(),
                mime_type: "video/mp4".to_string(),
                bytes: vec![0x00, 0x00, 0x00, 0x18],
                created_at_rfc3339: "2025-11-01T10:00:00+08:00".to_string(),
                visibility: "timeline".to_string(),
                is_archived: false,
                is_trashed: false,
            },
        );
        // 3. Google Pixel UTC photo taken at 12:30+08:00 (04:30 UTC) -> must NOT false-positive
        // 4. Bare 10-digit numeric ID filename -> must NOT parse as epoch
        // 5. Tokyo travel photo with explicit +09:00 EXIF timezone -> must NOT false-positive
        for (id, fname, ts_str) in [
            ("tf-pixel-ok", "PXL_20240501_043000123.jpg", "2024-05-01T12:30:00+08:00"),
            ("tf-id-ok", "1523456789.jpg", "2025-02-01T08:00:00+08:00"),
            ("tf-tokyo-ok", "IMG_20240501_120000.jpg", "2024-05-01T12:00:00+09:00"),
        ] {
            st.assets.insert(
                id.to_string(),
                MockImmichAsset {
                    id: id.to_string(),
                    sha1_hex: format!("sha-{id}"),
                    filename: fname.to_string(),
                    mime_type: "image/jpeg".to_string(),
                    bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
                    created_at_rfc3339: ts_str.to_string(),
                    visibility: "timeline".to_string(),
                    is_archived: false,
                    is_trashed: false,
                },
            );
        }
    }

    let immich_url = start_mock_immich(mock_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(immich_url, &tmp);

    // Seed assets directly into Coordinator SQLite (including live_photo_video_id link)
    let now = Utc::now().timestamp();
    let wrong_ts = 1_761_962_400; // 2025-11-01T10:00:00+08:00
    let vid_real_ts = 1_714_536_000; // 2024-05-01T12:00:00+08:00
    for (id, fname, media, live_vid, exif_st, taken_ts, tz_opt) in [
        ("tf-wx-1", "mmexport1619841600000.jpg", MediaType::Image, None, ExifStatus::MissingExif, wrong_ts, Some(0)),
        (
            "tf-qq-live",
            "QQ图片20220815143000.jpg",
            MediaType::Image,
            Some("tf-qq-live-vid".to_string()),
            ExifStatus::Ok,
            wrong_ts,
            Some(28800),
        ),
        (
            "tf-qq-live-vid",
            "QQ图片20220815143000.mp4",
            MediaType::Video,
            None,
            ExifStatus::Ok,
            wrong_ts + 5,
            Some(28800),
        ),
        (
            "tf-pixel-ok",
            "PXL_20240501_043000123.jpg",
            MediaType::Image,
            None,
            ExifStatus::Ok,
            1_714_537_800,
            Some(28800),
        ),
        (
            "tf-id-ok",
            "1523456789.jpg",
            MediaType::Image,
            None,
            ExifStatus::Ok,
            1_738_368_000,
            Some(28800),
        ),
        (
            "tf-tokyo-ok",
            "IMG_20240501_120000.jpg",
            MediaType::Image,
            None,
            ExifStatus::Ok,
            1_714_532_400,
            Some(32400),
        ),
        // Real-world QQ hex hash & QQ numeric ID MUST NOT match as 13-digit ms timestamps
        ("tf-qq-hex-ok", "-1151253683271aa6.jpg", MediaType::Image, None, ExifStatus::Ok, 1_657_746_057, Some(28800)),
        ("tf-qq-imgid-ok", "Image_1335803950478.jpg", MediaType::Image, None, ExifStatus::Ok, 1_751_329_829, Some(0)),
        // WeChat saved original photo: real earlier 2021 EXIF must NOT be overwritten by 2025 mmexport save time
        ("tf-wx-orig-ok", "mmexport1751329829000.jpg", MediaType::Image, None, ExifStatus::Ok, 1_629_000_000, Some(28800)),
        // Bootstrapped video with +8h shift (stored as Ok by Immich, detected dynamically by scan)
        ("tf-vid-8h", "VID_20240501_120000.mp4", MediaType::Video, None, ExifStatus::Ok, vid_real_ts + 28800, Some(0)),
        // Edited/trimmed video exported later (2025-07-18 filename, earlier 2025-06-26 real recording time):
        // MUST NOT be flagged by default (direction=earlier), only shown if user picks direction=all
        ("tf-vid-edited-ok", "VID_20250718_004501.mp4", MediaType::Video, None, ExifStatus::Ok, 1_750_929_104, Some(0)),
    ] {
        engine
            .store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.to_string(),
                raw_sha1: format!("sha-{id}"),
                media_type: media,
                mime_type: if media == MediaType::Video {
                    "video/mp4".to_string()
                } else {
                    "image/jpeg".to_string()
                },
                original_filename: fname.to_string(),
                file_size: 1024,
                canonical_taken_at: taken_ts,
                tz_offset_seconds: tz_opt,
                exif_status: exif_st,
                global_status: GlobalStatus::Active,
                live_photo_video_id: live_vid,
                album_name: Some("WeChat".to_string()),
                updated_at: now,
            })
            .unwrap();
    }

    // 1. Scan filename mismatches — Pixel UTC, bare IDs, QQ hex/Image_ IDs, Tokyo +09:00, WeChat original photo,
    // and edited video with newer export filename must NOT false-positive by default
    let (st, scan_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&min_delta_secs=3600",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let scan: coordinator::models::TimeFixScanResponse = serde_json::from_value(scan_val).unwrap();
    assert_eq!(scan.summary.total_active, 10, "companion live video should be excluded from list");
    assert_eq!(scan.summary.filename_mismatch, 3);
    assert_eq!(scan.summary.video_tz_shifted, 1);
    assert_eq!(scan.summary.anomaly_union, 3);
    assert_eq!(scan.summary.missing_exif, 1);
    assert_eq!(scan.items.len(), 3);
    assert_eq!(scan.rule_counts.len(), 3);
    assert!(!scan.items.iter().any(|i| i.immich_asset_id == "tf-vid-edited-ok"));

    // Opt-in direction=all includes the edited video with newer filename
    let (st, all_dir_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&min_delta_secs=3600&direction=all",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let all_dir_scan: coordinator::models::TimeFixScanResponse = serde_json::from_value(all_dir_val).unwrap();
    assert_eq!(all_dir_scan.summary.filename_mismatch, 4);
    assert!(all_dir_scan.items.iter().any(|i| i.immich_asset_id == "tf-vid-edited-ok"));

    // Filter by rule query param
    let (st, rule_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&rule=%E5%BE%AE%E4%BF%A1%E6%AF%AB%E7%A7%92%E6%97%B6%E9%97%B4%E6%88%B3",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rule_scan: coordinator::models::TimeFixScanResponse = serde_json::from_value(rule_val).unwrap();
    assert_eq!(rule_scan.total_matched, 1);
    assert_eq!(rule_scan.items[0].immich_asset_id, "tf-wx-1");

    // Verify dynamic video_tz category
    let (st, vtz_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=video_tz",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let vtz_scan: coordinator::models::TimeFixScanResponse = serde_json::from_value(vtz_val).unwrap();
    assert_eq!(vtz_scan.total_matched, 1);
    assert_eq!(vtz_scan.items[0].immich_asset_id, "tf-vid-8h");
    assert_eq!(vtz_scan.items[0].current_tz_offset, 0);
    assert_eq!(vtz_scan.items[0].target_tz_offset, 28800);

    let wx_item = scan
        .items
        .iter()
        .find(|i| i.immich_asset_id == "tf-wx-1")
        .unwrap();
    assert_eq!(wx_item.current_tz_offset, 0);
    assert_eq!(wx_item.target_tz_offset, 28800);
    assert_eq!(wx_item.suggested_taken_at, Some(1_619_841_600));
    assert_eq!(wx_item.suggested_rule.as_deref(), Some("微信毫秒时间戳"));

    let qq_item = scan
        .items
        .iter()
        .find(|i| i.immich_asset_id == "tf-qq-live")
        .unwrap();
    assert!(qq_item.is_live_photo);
    assert_eq!(qq_item.suggested_rule.as_deref(), Some("QQ 文件名时间"));
    let qq_suggested = qq_item.suggested_taken_at.unwrap();

    // 2. Apply batch fix for both assets
    let (st, apply_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/apply",
        json!({
            "items": [
                {
                    "immich_asset_id": "tf-wx-1",
                    "new_taken_at": 1_619_841_600,
                    "new_tz_offset": 28800,
                    "rule_note": "微信毫秒时间戳"
                },
                {
                    "immich_asset_id": "tf-qq-live",
                    "new_taken_at": qq_suggested,
                    "new_tz_offset": 28800,
                    "rule_note": "QQ 文件名时间"
                }
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let apply_res: coordinator::models::TimeFixApplyResponse =
        serde_json::from_value(apply_val).unwrap();
    assert_eq!(apply_res.updated_count, 2);
    assert_eq!(apply_res.companion_updated_count, 1);
    assert_eq!(apply_res.failed_count, 0);

    // Crucial: tf-wx-1 started with MissingExif and Immich PUT only writes DB/XMP, NOT raw image bytes,
    // so MissingExif MUST be preserved so ?patch_exif=true keeps injecting lossless EXIF on pull!
    let updated_wx = engine.store.get_asset_for_time_fix("tf-wx-1").unwrap().unwrap();
    assert_eq!(updated_wx.canonical_taken_at, 1_619_841_600);
    assert_eq!(updated_wx.exif_status, ExifStatus::MissingExif);

    // Verify MockImmich received updated RFC3339 timestamps for both still & companion video
    {
        let st = mock_state.lock().unwrap();
        assert!(st.assets["tf-wx-1"].created_at_rfc3339.starts_with("2021-05-01T"));
        assert!(st.assets["tf-qq-live"].created_at_rfc3339.starts_with("2022-08-15T14:30:00+08:00"));
        assert!(st.assets["tf-qq-live-vid"].created_at_rfc3339.starts_with("2022-08-15T14:30:00+08:00"));
    }

    // 3. Verify history lists the batch
    let (st, hist_val) = send_json(&app, "GET", "/api/v1/admin/time-fix/history", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let hist: coordinator::models::TimeFixHistoryResponse =
        serde_json::from_value(hist_val).unwrap();
    assert_eq!(hist.batches.len(), 1);
    assert_eq!(hist.batches[0].batch_id, apply_res.batch_id);
    assert_eq!(hist.batches[0].item_count, 3);
    assert!(hist.batches[0].reverted_at.is_none());

    // 4. Simulate partial failure during undo: temporarily remove tf-wx-1 from MockImmich
    let removed_wx = mock_state.lock().unwrap().assets.remove("tf-wx-1").unwrap();
    let (st, partial_undo_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/undo",
        json!({ "batch_id": apply_res.batch_id }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let partial_undo: coordinator::models::TimeFixUndoResponse =
        serde_json::from_value(partial_undo_val).unwrap();
    assert_eq!(partial_undo.reverted_count, 2);
    assert_eq!(partial_undo.failed_count, 1);
    assert_eq!(partial_undo.errors.len(), 1);

    // Batch must still appear as un-reverted so user can retry the failed item
    let (st, hist2_val) = send_json(&app, "GET", "/api/v1/admin/time-fix/history", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let hist2: coordinator::models::TimeFixHistoryResponse =
        serde_json::from_value(hist2_val).unwrap();
    assert!(hist2.batches[0].reverted_at.is_none());

    // 5. Re-insert tf-wx-1 and retry undo -> only remaining 1 item reverts, batch marks completed
    mock_state.lock().unwrap().assets.insert("tf-wx-1".to_string(), removed_wx);
    let (st, undo_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/undo",
        json!({ "batch_id": apply_res.batch_id }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let undo_res: coordinator::models::TimeFixUndoResponse =
        serde_json::from_value(undo_val).unwrap();
    assert_eq!(undo_res.reverted_count, 1);
    assert_eq!(undo_res.failed_count, 0);

    let (st, hist3_val) = send_json(&app, "GET", "/api/v1/admin/time-fix/history", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let hist3: coordinator::models::TimeFixHistoryResponse =
        serde_json::from_value(hist3_val).unwrap();
    assert!(hist3.batches[0].reverted_at.is_some());

    let restored_wx = engine.store.get_asset_for_time_fix("tf-wx-1").unwrap().unwrap();
    assert_eq!(restored_wx.canonical_taken_at, wrong_ts);
    assert_eq!(restored_wx.exif_status, ExifStatus::MissingExif);
    {
        let st = mock_state.lock().unwrap();
        assert!(
            st.assets["tf-wx-1"]
                .created_at_rfc3339
                .starts_with("2025-11-01T02:00:00+00:00")
        );
        assert!(
            st.assets["tf-qq-live-vid"]
                .created_at_rfc3339
                .starts_with("2025-11-01T10:00:05+08:00")
        );
    }
}

#[tokio::test]
async fn test_admin_safe_dedup_t1_t2_t3_album_migration_and_bulk_time_fix() {
    use std::sync::Mutex;

    type TrashBatchLog = Arc<Mutex<Vec<(Vec<String>, bool)>>>;
    type AlbumMigLog = Arc<Mutex<Vec<(String, Vec<String>)>>>;
    let trashed_batches: TrashBatchLog = Arc::new(Mutex::new(Vec::new()));
    let migrated_albums: AlbumMigLog = Arc::new(Mutex::new(Vec::new()));
    let updated_times: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

    let tb_c = trashed_batches.clone();
    let fail_migration = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail_handle = fail_migration.clone();
    let ma_c = migrated_albums.clone();
    let ut_c = updated_times.clone();

    let app_mock = Router::new()
        .route("/api/server/version", get(|| async { Json(json!({"major": 3, "minor": 4, "patch": 0})) }))
        .route(
            "/api/albums",
            get(|| async {
                Json(json!([
                    { "id": "alb-trip", "albumName": "Trip", "assetCount": 2 },
                    { "id": "alb-maps", "albumName": "Maps", "assetCount": 1 },
                    { "id": "alb-extra", "albumName": "Extra", "assetCount": 1 }
                ]))
            }),
        )
        .route(
            "/api/albums/{id}",
            get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                let assets = match id.as_str() {
                    "alb-trip" => json!([{"id": "amap-orig"}, {"id": "t1-a"}]),
                    "alb-maps" => json!([{"id": "amap-orig"}]),
                    "alb-extra" => json!([{"id": "t1-b"}]),
                    _ => json!([]),
                };
                Json(json!({ "id": id, "albumName": id, "assets": assets }))
            }),
        )
        .route(
            "/api/albums/{id}/assets",
            put(move |axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>| {
                let ma = ma_c.clone();
                let fail = fail_handle.load(std::sync::atomic::Ordering::Relaxed);
                async move {
                    let ids: Vec<String> = body["ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_string())
                        .collect();
                    if fail {
                        return Json(json!([{"id":"t1-a","success":false,"error":"permission"}]));
                    }
                    ma.lock().unwrap().push((id, ids.clone()));
                    Json(json!(ids.iter().map(|id| json!({"id":id,"success":true})).collect::<Vec<_>>()))
                }
            }),
        )
        .route(
            "/api/duplicates",
            get(|| async {
                Json(json!([
                    // Group 1 (AI FALSE POSITIVE): Hotel screenshots 21s apart -> MUST BE SKIPPED
                    {
                        "duplicateId": "dup-fp-hotel",
                        "assets": [
                            {
                                "id": "fp-hotel-1",
                                "type": "IMAGE",
                                "originalFileName": "Screenshot_20250501-120000_Hotel.jpg",
                                "fileCreatedAt": "2025-05-01T04:00:00Z",
                                "exifInfo": { "fileSizeInByte": 300000, "exifImageWidth": 1080, "exifImageHeight": 2400, "dateTimeOriginal": "2025-05-01T12:00:00+08:00" }
                            },
                            {
                                "id": "fp-hotel-2",
                                "type": "IMAGE",
                                "originalFileName": "Screenshot_20250501-120021_Hotel.jpg",
                                "fileCreatedAt": "2025-05-01T04:00:21Z",
                                "exifInfo": { "fileSizeInByte": 305000, "exifImageWidth": 1080, "exifImageHeight": 2400, "dateTimeOriginal": "2025-05-01T12:00:21+08:00" }
                            }
                        ]
                    },
                    // Group 2 (T2a): Same filename Amap screenshot where original is SMALLER (722 KiB) but in 2 albums,
                    // while copy is LARGER (724 KiB) in 0 albums with broken date -> MUST KEEP amap-orig!
                    {
                        "duplicateId": "dup-amap",
                        "assets": [
                            {
                                "id": "amap-orig",
                                "type": "IMAGE",
                                "originalFileName": "Screenshot_20220227-074408_Amap.jpg",
                                "fileCreatedAt": "2022-02-26T23:44:08Z",
                                "exifInfo": { "fileSizeInByte": 739448, "exifImageWidth": 1080, "exifImageHeight": 2400, "dateTimeOriginal": "2022-02-27T07:44:08+08:00" }
                            },
                            {
                                "id": "amap-copy",
                                "type": "IMAGE",
                                "originalFileName": "Screenshot_20220227-074408_Amap.jpg",
                                "fileCreatedAt": "2022-08-12T10:00:00Z",
                                "exifInfo": { "fileSizeInByte": 742299, "exifImageWidth": 1080, "exifImageHeight": 2400, "dateTimeOriginal": "2022-08-12T18:00:00+08:00" }
                            }
                        ]
                    },
                    // Group 3 (T3): Different filenames, exact same second + exact same resolution
                    {
                        "duplicateId": "dup-t3",
                        "assets": [
                            {
                                "id": "t3-a",
                                "type": "IMAGE",
                                "originalFileName": "IMG_20240101_100000.jpg",
                                "fileCreatedAt": "2024-01-01T02:00:00Z",
                                "exifInfo": { "fileSizeInByte": 4000000, "exifImageWidth": 4000, "exifImageHeight": 3000, "dateTimeOriginal": "2024-01-01T10:00:00+08:00", "make": "Xiaomi" }
                            },
                            {
                                "id": "t3-b",
                                "type": "IMAGE",
                                "originalFileName": "renamed_copy.jpg",
                                "fileCreatedAt": "2024-01-01T02:00:00Z",
                                "exifInfo": { "fileSizeInByte": 2000000, "exifImageWidth": 4000, "exifImageHeight": 3000, "dateTimeOriginal": "2024-01-01T10:00:00+08:00" }
                            }
                        ]
                    }
                ]))
            }),
        )
        .route(
            "/api/assets",
            axum::routing::delete(move |Json(body): Json<Value>| {
                let tb = tb_c.clone();
                async move {
                    let ids: Vec<String> = body["ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_string())
                        .collect();
                    let force = body["force"].as_bool().unwrap_or(true);
                    tb.lock().unwrap().push((ids, force));
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/api/assets/{id}",
            put(move |axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>| {
                let ut = ut_c.clone();
                async move {
                    if let Some(dt) = body["dateTimeOriginal"].as_str() {
                        ut.lock().unwrap().push((id, dt.to_string()));
                    }
                    Json(json!({ "ok": true }))
                }
            }).get(|AxumPath(id): AxumPath<String>| async move {
                Json(json!({"id":id,"visibility":"timeline","isTrashed":false}))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app_mock).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);
    let now = Utc::now().timestamp();

    // Seed T1 pixel-identical pair (t1-a in alb-trip, t1-b in alb-extra -> alb-extra must migrate to t1-a!)
    // Seed T2b global video duplicate (not in Immich /api/duplicates): vid-good (normal 19:30:17) vs vid-bad (+8h shifted)
    let vid_normal = 1_707_478_217; // 2024-02-09 19:30:17 +08:00
    for (id, fname, media, size, psha, taken, tz, es) in [
        ("t1-a", "IMG_20240601_120000.jpg", MediaType::Image, 2_000_000, Some("payload:pixel-sha-identical"), 1_717_214_400, Some(28800), ExifStatus::Ok),
        ("t1-b", "wx_saved_copy.jpg", MediaType::Image, 1_999_500, Some("payload:pixel-sha-identical#t1-b"), 1_717_214_400, Some(28800), ExifStatus::MissingExif),
        ("vid-good", "VID_20240209_192905_DOLBY.mp4", MediaType::Video, 443_000_000, None, vid_normal, Some(28800), ExifStatus::Ok),
        ("vid-bad", "VID_20240209_192905_DOLBY.mp4", MediaType::Video, 443_000_128, None, vid_normal + 28801, Some(0), ExifStatus::Ok),
        ("bulk-tf-1", "VID_20240512_021303.mp4", MediaType::Video, 10_000_000, None, 1_751_330_087, Some(0), ExifStatus::Ok),
    ] {
        engine
            .store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.to_string(),
                raw_sha1: format!("raw-{id}"),
                media_type: media,
                mime_type: if media == MediaType::Video { "video/mp4".to_string() } else { "image/jpeg".to_string() },
                original_filename: fname.to_string(),
                file_size: size,
                canonical_taken_at: taken,
                tz_offset_seconds: tz,
                exif_status: es,
                global_status: GlobalStatus::Active,
                live_photo_video_id: None,
                album_name: None,
                updated_at: now,
            })
            .unwrap();
        if let Some(p) = psha {
            engine
                .store
                .upsert_hash_alias(p, id, coordinator::models::HashAliasKind::ImagePayload, now)
                .unwrap();
        }
    }

    // 1. Scan duplicates
    let (st, scan_val) = send_json(&app, "GET", "/api/v1/admin/dedup/scan?refresh=true", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let scan: coordinator::models::DedupScanResponse = serde_json::from_value(scan_val).unwrap();
    assert_eq!(scan.summary.immich_raw_groups, 3);
    assert_eq!(scan.summary.immich_skipped_false_positive_groups, 1, "hotel screenshots 21s apart must be skipped");
    assert_eq!(scan.summary.t1_groups, 1);
    assert_eq!(scan.summary.t2_groups, 2, "Amap T2a + 423 MiB video T2b");
    assert_eq!(scan.summary.t3_groups, 1);
    assert_eq!(scan.summary.total_groups, 4);

    // Verify anti-largest-file retention on Amap: keeps 722 KiB amap-orig (2 albums), trashes 724 KiB amap-copy!
    let amap_g = scan.items.iter().find(|g| g.keep_asset_id == "amap-orig").expect("must keep amap-orig");
    assert_eq!(amap_g.trash_asset_ids, vec!["amap-copy".to_string()]);

    // Verify 423 MiB video T2b: keeps normal-time vid-good, trashes +8h shifted vid-bad!
    let vid_g = scan.items.iter().find(|g| g.keep_asset_id == "vid-good").expect("must keep vid-good");
    assert_eq!(vid_g.trash_asset_ids, vec!["vid-bad".to_string()]);

    // Verify T1 album migration: keeps t1-a (Ok EXIF + alb-trip), schedules alb-extra migration from t1-b!
    let t1_g = scan.items.iter().find(|g| g.tier == "T1").unwrap();
    assert_eq!(t1_g.keep_asset_id, "t1-a");
    assert_eq!(t1_g.albums_to_migrate.len(), 1);
    assert_eq!(t1_g.albums_to_migrate[0].id, "alb-extra");

    // Unreviewed and stale operations must fail before touching Immich.
    for payload in [
        json!({"apply_all_filtered":true,"tier":"all","scan_id":scan.scan_id}),
        json!({"group_ids":[t1_g.group_id],"scan_id":"old-scan"}),
        json!({"group_ids":[t1_g.group_id],"scan_id":scan.scan_id,"migrate_albums":false}),
    ] {
        let (st, _) = send_json(&app, "POST", "/api/v1/admin/dedup/execute", payload).await;
        assert!(st.is_client_error());
    }
    assert!(trashed_batches.lock().unwrap().is_empty());
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"scan_id":scan.scan_id,"group_ids":[t1_g.group_id]}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(engine.dedup_job_status().migration_failed_count, 1);
    assert_eq!(engine.dedup_job_status().trashed_count, 0);
    assert!(trashed_batches.lock().unwrap().is_empty());
    assert_eq!(
        engine
            .store
            .get_asset("t1-b")
            .unwrap()
            .unwrap()
            .global_status,
        GlobalStatus::Active
    );
    fail_migration.store(false, std::sync::atomic::Ordering::Relaxed);
    // Review each weak match individually. A completed job invalidates its snapshot.
    let mut total = 0;
    for group in &scan.items {
        let (_, fresh) = send_json(
            &app,
            "GET",
            "/api/v1/admin/dedup/scan?refresh=true",
            json!({}),
        )
        .await;
        let (st, _) = send_json(
            &app,
            "POST",
            "/api/v1/admin/dedup/execute",
            json!({"group_ids":[group.group_id],"scan_id":fresh["scan_id"]}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let mut final_dd = coordinator::models::DedupJobStatus::default();
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            let (st, v) = send_json(&app, "GET", "/api/v1/admin/dedup/job-status", json!({})).await;
            assert_eq!(st, StatusCode::OK);
            final_dd = serde_json::from_value(v).unwrap();
            if !final_dd.running && final_dd.finished_at.is_some() {
                break;
            }
        }
        assert!(!final_dd.running);
        assert_eq!(final_dd.failed_count, 0, "{:?}", final_dd.last_error);
        assert_eq!(final_dd.trashed_count, 1);
        total += final_dd.trashed_count;
    }
    assert_eq!(total, 4);
    let (status, records) = send_json(&app, "GET", "/api/v1/admin/dedup/history", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(records.as_array().unwrap().len(), 5);
    assert_eq!(records[4]["state"], "needs_review");
    assert_eq!(records[4]["trashed_count"], 0);
    assert_eq!(records[0]["state"], "completed");
    assert_eq!(records[0]["trashed_count"], 1);

    // Confirm album migration called PUT /api/albums/alb-extra/assets with t1-a
    {
        let ma = migrated_albums.lock().unwrap();
        assert_eq!(ma.len(), 1);
        assert_eq!(ma[0].0, "alb-extra");
        assert_eq!(ma[0].1, vec!["t1-a".to_string()]);
    }
    // Confirm soft-delete used force=false and NEVER touched fp-hotel-1/2
    {
        let tb = trashed_batches.lock().unwrap();
        assert!(!tb.is_empty());
        assert!(tb.iter().all(|(_, force)| !force));
        let all_trashed: Vec<String> = tb.iter().flat_map(|(ids, _)| ids.clone()).collect();
        assert!(all_trashed.contains(&"amap-copy".to_string()));
        assert!(all_trashed.contains(&"vid-bad".to_string()));
        assert!(all_trashed.contains(&"t1-b".to_string()));
        assert!(all_trashed.contains(&"t3-b".to_string()));
        assert!(!all_trashed.contains(&"fp-hotel-1".to_string()));
        assert!(!all_trashed.contains(&"fp-hotel-2".to_string()));
    }

    // 3. Test Time Fix cross-page bulk apply on remaining bulk-tf-1
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/apply-filtered",
        json!({ "category": "filename_mismatch", "min_delta_secs": 3600, "direction": "earlier" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let mut final_tf = coordinator::models::TimeFixBulkJobStatus::default();
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let (st, v) = send_json(&app, "GET", "/api/v1/admin/time-fix/job-status", json!({})).await;
        assert_eq!(st, StatusCode::OK);
        final_tf = serde_json::from_value(v).unwrap();
        if !final_tf.running && final_tf.finished_at.is_some() {
            break;
        }
    }
    assert!(!final_tf.running);
    assert_eq!(final_tf.updated_count, 1);
    assert_eq!(final_tf.failed_count, 0);
    {
        let ut = updated_times.lock().unwrap();
        assert_eq!(ut.len(), 1);
        assert_eq!(ut[0].0, "bulk-tf-1");
        assert!(ut[0].1.starts_with("2024-05-12T02:13:03+08:00"));
    }
}

#[tokio::test]
async fn admin_token_separates_backup_and_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, engine) = build_test_app("http://127.0.0.1:1".into(), &tmp);
    let mut cfg = engine.config.clone();
    cfg.admin_token = Some("admin-only".into());
    let app = build_router(AppState {
        engine: Arc::new(SyncEngine::new(
            cfg,
            engine.store.clone(),
            engine.immich.clone(),
        )),
    });
    let (st, _) = send_json(&app, "GET", "/api/v1/admin/logs", json!({})).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let req = Request::builder()
        .uri("/api/v1/admin/logs")
        .header(header::AUTHORIZATION, "Bearer admin-only")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::OK);
}

#[test]
fn bootstrap_protects_new_assets_and_rolls_back_suspicious_pruning() {
    let store = Store::open_in_memory().unwrap();
    let make = |id: &str, updated_at| AssetRecord {
        immich_asset_id: id.into(),
        raw_sha1: format!("raw-{id}"),
        media_type: MediaType::Image,
        mime_type: "image/jpeg".into(),
        original_filename: format!("{id}.jpg"),
        file_size: 4,
        canonical_taken_at: 1,
        tz_offset_seconds: None,
        exif_status: ExifStatus::Ok,
        global_status: GlobalStatus::Active,
        live_photo_video_id: None,
        album_name: None,
        updated_at,
    };
    store
        .upsert_assets_batch(&[make("old", 1), make("during", 12)])
        .unwrap();
    assert_eq!(
        store
            .upsert_assets_batch_authoritative(&[make("old", 10)], 10)
            .unwrap()
            .1,
        0
    );
    assert_eq!(
        store.get_asset("during").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
    assert!(
        store
            .upsert_assets_batch_authoritative(&[make("partial", 20)], 20)
            .is_err()
    );
    assert!(store.get_asset("partial").unwrap().is_none());
    assert_eq!(
        store.get_asset("old").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
}

#[test]
fn later_history_blocks_undo_even_if_current_time_matches() {
    let store = Store::open_in_memory().unwrap();
    let asset = AssetRecord {
        immich_asset_id: "asset".into(),
        raw_sha1: "raw".into(),
        media_type: MediaType::Image,
        mime_type: "image/jpeg".into(),
        original_filename: "test.jpg".into(),
        file_size: 4,
        canonical_taken_at: 1,
        tz_offset_seconds: Some(0),
        exif_status: ExifStatus::Ok,
        global_status: GlobalStatus::Active,
        live_photo_video_id: None,
        album_name: None,
        updated_at: 1,
    };
    store.upsert_asset(&asset).unwrap();
    for (batch, from, to) in [("a", 1, 2), ("b", 2, 3), ("c", 3, 2)] {
        store
            .apply_asset_time_fix_and_record_history(
                batch,
                "asset",
                "test.jpg",
                from,
                0,
                Some(0),
                ExifStatus::Ok,
                to,
                0,
                ExifStatus::Ok,
                "test",
            )
            .unwrap();
    }
    assert!(
        !store
            .can_undo(&store.get_time_fix_batch_items("a").unwrap()[0])
            .unwrap()
    );
    assert!(
        store
            .can_undo(&store.get_time_fix_batch_items("c").unwrap()[0])
            .unwrap()
    );
    assert_eq!(store.list_time_fix_batches(1, 1).unwrap()[0].batch_id, "b");
}

#[tokio::test]
async fn exact_dedup_requires_current_snapshot_and_preserves_surviving_alias() {
    let mock = Router::new()
        .route("/api/albums", get(|| async { Json(json!([])) }))
        .route("/api/duplicates", get(|| async { Json(json!([])) }))
        .route("/api/assets/{id}", get(|AxumPath(id): AxumPath<String>| async move {
            Json(json!({"id":id,"checksum":"a".repeat(40),"visibility":"timeline","isTrashed":false}))
        }))
        .route("/api/assets", axum::routing::delete(|Json(body): Json<Value>| async move {
            assert_eq!(body, json!({"ids":["a"],"force":false}));
            StatusCode::NO_CONTENT
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(url, &tmp);
    for id in ["a", "b", "c", "d"] {
        let live = id == "c";
        engine
            .store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.into(),
                raw_sha1: if id <= "b" {
                    "a".repeat(40)
                } else {
                    "b".repeat(40)
                },
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("{id}.jpg"),
                file_size: 1000,
                canonical_taken_at: 1_720_000_000,
                tz_offset_seconds: Some(0),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                live_photo_video_id: live.then(|| "companion".into()),
                album_name: None,
                updated_at: 1_720_000_000,
            })
            .unwrap();
    }
    let scan = "/api/v1/admin/dedup/scan?refresh=true";
    let execute = "/api/v1/admin/dedup/execute";
    let (_, old) = send_json(&app, "GET", scan, json!({})).await;
    let (_, new) = send_json(&app, "GET", scan, json!({})).await;
    assert_eq!(new["summary"]["t0_groups"], 2, "{new}");
    assert_ne!(old["scan_id"], new["scan_id"]);
    assert_eq!(old["items"], new["items"]);
    let groups = new["items"].as_array().unwrap();
    let plain = groups.iter().find(|g| g["protected"] == false).unwrap();
    let live = groups.iter().find(|g| g["protected"] == true).unwrap();
    for payload in [
        json!({"scan_id": old["scan_id"],"group_ids":[plain["group_id"]]}),
        json!({"scan_id": new["scan_id"],"group_ids":[live["group_id"]]}),
    ] {
        assert_eq!(
            send_json(&app, "POST", execute, payload).await.0,
            StatusCode::CONFLICT
        );
    }
    // The current-thread runtime keeps the new worker queued until we yield.
    let payload =
        json!({"scan_id":new["scan_id"],"group_ids":[plain["group_id"]],"keep_asset_id":"b"});
    engine
        .start_dedup_execute(serde_json::from_value(payload).unwrap())
        .await
        .unwrap();
    let batch = new["scan_id"].as_str().unwrap();
    assert!(engine.control_dedup("stale", "pause").is_err());
    assert!(engine.control_dedup(batch, "pause").unwrap().paused);
    assert!(!engine.control_dedup(batch, "resume").unwrap().paused);
    assert!(engine.control_dedup(batch, "cancel").unwrap().cancelled);
    assert!(engine.control_dedup(batch, "resume").is_err());
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(engine.dedup_job_status().trashed_count, 0);
    let (_, fresh) = send_json(&app, "GET", scan, json!({})).await;
    let payload =
        json!({"scan_id":fresh["scan_id"],"group_ids":[plain["group_id"]],"keep_asset_id":"b"});
    assert_eq!(
        send_json(&app, "POST", execute, payload).await.0,
        StatusCode::OK
    );
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        engine.dedup_job_status().trashed_count,
        1,
        "{:?}",
        engine.dedup_job_status()
    );
    assert_eq!(
        engine.store.lookup_asset_by_sha1(&"a".repeat(40)).unwrap(),
        Some(("b".into(), GlobalStatus::Active))
    );
    let group = serde_json::from_value(plain.clone()).unwrap();
    engine.store.begin_dedup("interrupted", &group).unwrap();
    drop(app);
    drop(engine);
    let reopened = Store::open(&tmp.path().join("coordinator.db")).unwrap();
    assert_eq!(
        reopened.dedup_history(i64::MAX).unwrap()[0]["state"],
        "needs_review"
    );
}

#[tokio::test]
async fn confirm_deletes_retains_plan_on_transient_immich_failure_for_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let put_attempts = Arc::new(AtomicUsize::new(0));
    let pa = put_attempts.clone();

    let app_mock = Router::new()
        .route(
            "/api/server/version",
            get(|| async { Json(json!({"major": 3, "minor": 4, "patch": 0})) }),
        )
        .route(
            "/api/albums",
            get(|| async {
                Json(json!([{ "id": "ret-alb", "albumName": "MeshSync-待复核留存", "assetCount": 0 }]))
            })
            .post(|| async {
                Json(json!({ "id": "ret-alb", "albumName": "MeshSync-待复核留存" }))
            }),
        )
        .route(
            "/api/albums/{id}/assets",
            put(|| async { Json(json!([{ "id": "a1", "success": true }])) }),
        )
        .route(
            "/api/assets",
            put(move || {
                let pa = pa.clone();
                async move {
                    if pa.fetch_add(1, Ordering::SeqCst) == 0 {
                        (StatusCode::BAD_GATEWAY, Json(json!({ "error": "transient" })))
                    } else {
                        (StatusCode::NO_CONTENT, Json(json!({})))
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app_mock).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);
    let now = Utc::now().timestamp();
    engine
        .store
        .register_device("dev-retry", coordinator::models::Platform::Android, "RetryPhone")
        .unwrap();
    engine
        .store
        .upsert_asset(&AssetRecord {
            immich_asset_id: "a1".into(),
            raw_sha1: "sha-a1".into(),
            media_type: MediaType::Image,
            mime_type: "image/jpeg".into(),
            original_filename: "IMG_1.jpg".into(),
            file_size: 100,
            canonical_taken_at: now - 100,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            live_photo_video_id: None,
            album_name: None,
            updated_at: now,
        })
        .unwrap();
    engine
        .store
        .upsert_device_asset(&coordinator::models::DeviceAssetRecord {
            device_id: "dev-retry".into(),
            local_id: "loc-1".into(),
            immich_asset_id: "a1".into(),
            local_sha1: "sha-a1".into(),
            file_size: 100,
            modified_at: now - 100,
            origin: coordinator::models::AssetOrigin::LocalCapture,
            state: coordinator::models::DeviceAssetState::Present,
            last_seen_at: now,
        })
        .unwrap();

    // Manifest with empty items produces a delete plan for loc-1
    let (st, m_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/manifest",
        json!({ "device_id": "dev-retry", "items": [], "scan_complete": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let manifest_id = m_val["manifest_id"].as_str().unwrap().to_string();

    // First confirm-deletes fails transiently at Immich (502)
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({ "device_id": "dev-retry", "manifest_id": manifest_id, "local_ids": ["loc-1"] }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);

    // Immediate retry with the SAME manifest_id MUST succeed (not 409 stale)
    let (st, ok_val) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({ "device_id": "dev-retry", "manifest_id": manifest_id, "local_ids": ["loc-1"] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ok_val["archived_count"], 1);

    // Third call after completion MUST be rejected as consumed/stale (409)
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/sync/confirm-deletes",
        json!({ "device_id": "dev-retry", "manifest_id": manifest_id, "local_ids": ["loc-1"] }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[test]
fn conditional_retention_status_update_prevents_stale_clobber() {
    let store = Store::open_in_memory().unwrap();
    let now = chrono::Utc::now().timestamp();
    for (id, status) in [
        ("ret-1", GlobalStatus::ArchivedRetention),
        ("ret-2", GlobalStatus::Trashed),
    ] {
        store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.into(),
                raw_sha1: format!("sha-{id}"),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("{id}.jpg"),
                file_size: 128,
                canonical_taken_at: now - 1000,
                tz_offset_seconds: None,
                exif_status: ExifStatus::Ok,
                global_status: status,
                album_name: None,
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
    }

    // ret-1 matches ArchivedRetention + updated_at -> transitions to Active;
    // ret-2 is already Trashed, so a stale probe expecting ArchivedRetention must NOT clobber it;
    // ret-1 with stale updated_at also must NOT match (ABA protection).
    let updated = store
        .set_global_status_from_batch(
            &[
                ("ret-1".into(), GlobalStatus::ArchivedRetention, now),
                ("ret-2".into(), GlobalStatus::ArchivedRetention, now),
            ],
            GlobalStatus::Active,
        )
        .unwrap();
    assert_eq!(updated, 1);
    assert_eq!(
        store.get_asset("ret-1").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
    assert_eq!(
        store.get_asset("ret-2").unwrap().unwrap().global_status,
        GlobalStatus::Trashed
    );
    // Stale ABA probe with old `now` timestamp must not match even if status matches
    let stale_aba = store
        .set_global_status_from_batch(
            &[("ret-1".into(), GlobalStatus::Active, now)],
            GlobalStatus::ArchivedRetention,
        )
        .unwrap();
    assert_eq!(stale_aba, 0);
}

#[tokio::test]
async fn bulk_time_fix_multi_chunk_reuses_single_batch_and_undoes_all() {
    use std::collections::HashMap;
    use std::sync::Mutex;

    let remote_times: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let rt_get = remote_times.clone();
    let rt_put = remote_times.clone();

    let mock_immich = Router::new()
        .route(
            "/api/assets/{id}",
            axum::routing::get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                let rt = rt_get.clone();
                async move {
                    let dt = rt
                        .lock()
                        .unwrap()
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| "2026-01-01T00:00:00Z".into());
                    Json(json!({
                        "id": id,
                        "type": "IMAGE",
                        "originalFileName": format!("IMG_20240512_021303_{id}.jpg"),
                        "fileCreatedAt": dt,
                        "exifInfo": { "dateTimeOriginal": dt },
                        "isArchived": false,
                        "isTrashed": false
                    }))
                }
            })
            .put(
                move |axum::extract::Path(id): axum::extract::Path<String>,
                      Json(body): Json<serde_json::Value>| {
                    let rt = rt_put.clone();
                    async move {
                        if let Some(dt) = body.get("dateTimeOriginal").and_then(|v| v.as_str()) {
                            rt.lock().unwrap().insert(id, dt.to_string());
                        }
                        StatusCode::OK
                    }
                },
            ),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_immich).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);
    let now = chrono::Utc::now().timestamp();
    let total = 250usize; // spans 3 chunks of 100 in start_time_fix_apply_filtered
    let orig_ts = 1_767_225_600i64; // 2026-01-01T00:00:00Z

    for i in 0..total {
        let id = format!("bulk-{i:04}");
        engine
            .store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.clone(),
                raw_sha1: format!("sha-bulk-{i:04}"),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("IMG_20240512_021303_{i:04}.jpg"),
                file_size: 1024,
                canonical_taken_at: orig_ts,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: None,
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
    }

    let (st, start_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/apply-filtered",
        json!({ "category": "filename_mismatch", "min_delta_secs": 3600, "direction": "earlier" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let expected_batch_id = start_val["batch_id"].as_str().unwrap().to_string();

    let mut final_tf = coordinator::models::TimeFixBulkJobStatus::default();
    for _ in 0..200 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let (st, v) = send_json(&app, "GET", "/api/v1/admin/time-fix/job-status", json!({})).await;
        assert_eq!(st, StatusCode::OK);
        final_tf = serde_json::from_value(v).unwrap();
        if !final_tf.running && final_tf.finished_at.is_some() {
            break;
        }
    }
    assert!(!final_tf.running);
    assert_eq!(final_tf.updated_count, total);
    assert_eq!(final_tf.failed_count, 0);

    // All 250 items across 3 chunks MUST share a single batch_id in history
    let (st, hist_val) = send_json(&app, "GET", "/api/v1/admin/time-fix/history", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let batches = hist_val["batches"].as_array().unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0]["batch_id"].as_str().unwrap(), expected_batch_id);
    assert_eq!(batches[0]["item_count"].as_u64().unwrap() as usize, total);

    // Bounded undo reverts all 250 items cleanly in one shot
    let (st, undo_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/undo",
        json!({ "batch_id": expected_batch_id }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(undo_val["reverted_count"].as_u64().unwrap() as usize, total);
    assert_eq!(undo_val["failed_count"].as_u64().unwrap(), 0);
}

#[test]
fn startup_temp_sweep_removes_only_stale_owned_regular_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    let stale_owned = dir.join("mesh-upload-stale.tmp");
    let fresh_owned = dir.join("mesh-live-fresh.tmp");
    let unrelated = dir.join("important-user-file.txt");
    let subdir = dir.join("mesh-upload-dir");
    std::fs::write(&stale_owned, b"12345678").unwrap();
    std::fs::write(&fresh_owned, b"fresh").unwrap();
    std::fs::write(&unrelated, b"keep").unwrap();
    std::fs::create_dir(&subdir).unwrap();
    #[cfg(unix)]
    {
        let sym = dir.join("mesh-upload-symlink");
        std::os::unix::fs::symlink(&unrelated, &sym).unwrap();
    }

    // Backdate stale_owned & unrelated by 2 hours using File::set_modified
    let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    std::fs::File::options()
        .write(true)
        .open(&stale_owned)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&unrelated)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();

    let (count, bytes) = coordinator::config::sweep_abandoned_temp_files(
        dir,
        std::time::Duration::from_secs(3600),
    );
    assert_eq!(count, 1);
    assert_eq!(bytes, 8);
    assert!(!stale_owned.exists());
    assert!(fresh_owned.exists());
    assert!(unrelated.exists());
    assert!(subdir.exists());
}

#[tokio::test]
async fn upload_enforces_metadata_and_file_size_caps() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, engine) = build_test_app("http://127.0.0.1:1".into(), &tmp);
    let mut cfg = engine.config.clone();
    cfg.max_upload_bytes = 32; // 32-byte primary file limit for test
    let app = build_router(AppState {
        engine: Arc::new(SyncEngine::new(
            cfg,
            engine.store.clone(),
            engine.immich.clone(),
        )),
    });

    let auth_hdr = format!("Bearer {}", engine.config.sync_token);
    let post_mp = |body: String| {
        let app = app.clone();
        let auth = auth_hdr.clone();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/sync/upload")
                .header(header::AUTHORIZATION, auth)
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=BOUND")
                .body(Body::from(body))
                .unwrap();
            app.oneshot(req).await.unwrap().status()
        }
    };

    // 1) Oversized device_id (>1 KiB) -> 413 Payload Too Large
    let big_dev = "d".repeat(1500);
    let st = post_mp(format!(
        "--BOUND\r\nContent-Disposition: form-data; name=\"device_id\"\r\n\r\n{big_dev}\r\n--BOUND--\r\n"
    ))
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // 2) Oversized primary file (>32 bytes) -> 413 Payload Too Large
    let big_file = "x".repeat(64);
    let st = post_mp(format!(
        "--BOUND\r\nContent-Disposition: form-data; name=\"device_id\"\r\n\r\nd1\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"local_id\"\r\n\r\nl1\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n{big_file}\r\n--BOUND--\r\n"
    ))
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // 3) Empty primary file (0 bytes) -> 400 Bad Request
    let st = post_mp(
        "--BOUND\r\nContent-Disposition: form-data; name=\"device_id\"\r\n\r\nd1\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"local_id\"\r\n\r\nl1\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n\r\n--BOUND--\r\n"
            .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4) Duplicate primary file -> 400 Bad Request
    let st = post_mp(
        "--BOUND\r\nContent-Disposition: form-data; name=\"device_id\"\r\n\r\nd1\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"local_id\"\r\n\r\nl1\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.jpg\"\r\n\r\nabc\r\n\
         --BOUND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"b.jpg\"\r\n\r\ndef\r\n--BOUND--\r\n"
            .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn dedup_preserves_snapshot_across_ignore_and_single_group_execute_with_targeted_albums() {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AlbumQuery {
        asset_id: Option<String>,
    }

    let full_detail_fetches = Arc::new(AtomicUsize::new(0));
    let targeted_fetches = Arc::new(AtomicUsize::new(0));
    let migrated = Arc::new(std::sync::Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let trashed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    let fd_c = full_detail_fetches.clone();
    let tf_c = targeted_fetches.clone();
    let mig_c = migrated.clone();
    let tr_c = trashed.clone();

    let mock = Router::new()
        .route(
            "/api/albums",
            get(move |axum::extract::Query(q): axum::extract::Query<AlbumQuery>| {
                let tf = tf_c.clone();
                async move {
                    if let Some(aid) = q.asset_id {
                        if aid == "00000000-0000-4000-8000-000000000001" {
                            return Json(json!([]));
                        }
                        tf.fetch_add(1, Ordering::SeqCst);
                        if aid == "g2-copy" {
                            return Json(json!([{ "id": "alb-family", "albumName": "Family", "assetCount": 1 }]));
                        }
                        return Json(json!([]));
                    }
                    Json(json!([
                        { "id": "alb-family", "albumName": "Family", "assetCount": 1 },
                        { "id": "alb-other", "albumName": "Other", "assetCount": 1 }
                    ]))
                }
            }),
        )
        .route(
            "/api/albums/{id}",
            get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                let fd = fd_c.clone();
                async move {
                    fd.fetch_add(1, Ordering::SeqCst);
                    let assets = match id.as_str() {
                        "alb-family" => json!([{ "id": "g2-copy" }]),
                        "alb-other" => json!([{ "id": "unrelated-asset" }]),
                        _ => json!([]),
                    };
                    Json(json!({ "id": id, "albumName": id, "assets": assets }))
                }
            }),
        )
        .route(
            "/api/albums/{id}/assets",
            put(
                move |axum::extract::Path(id): axum::extract::Path<String>,
                      Json(body): Json<serde_json::Value>| {
                    let mig = mig_c.clone();
                    async move {
                        let ids: Vec<String> = body["ids"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap().to_string())
                            .collect();
                        mig.lock().unwrap().push((id, ids.clone()));
                        let out: Vec<_> = ids
                            .into_iter()
                            .map(|aid| json!({ "id": aid, "success": true }))
                            .collect();
                        Json(json!(out))
                    }
                },
            ),
        )
        .route("/api/duplicates", get(|| async { Json(json!([])) }))
        .route(
            "/api/assets/{id}",
            get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                Json(json!({
                    "id": id,
                    "type": "IMAGE",
                    "originalFileName": format!("{id}.jpg"),
                    "visibility": "timeline",
                    "isArchived": false,
                    "isTrashed": false
                }))
            }),
        )
        .route(
            "/api/assets",
            axum::routing::delete(move |Json(body): Json<serde_json::Value>| {
                let tr = tr_c.clone();
                async move {
                    for v in body["ids"].as_array().unwrap() {
                        tr.lock().unwrap().push(v.as_str().unwrap().to_string());
                    }
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(url, &tmp);
    let now = chrono::Utc::now().timestamp();

    // Seed 3 distinct T2 duplicate pairs (same filename + close size, distinct raw_sha1)
    for (idx, (a, b, fname)) in [
        ("g1-keep", "g1-copy", "family_trip_20240101.jpg"),
        ("g2-keep", "g2-copy", "family_trip_20240102.jpg"),
        ("g3-keep", "g3-copy", "family_trip_20240103.jpg"),
    ]
    .into_iter()
    .enumerate()
    {
        for (sub, id) in [a, b].into_iter().enumerate() {
            engine
                .store
                .upsert_asset(&AssetRecord {
                    immich_asset_id: id.into(),
                    raw_sha1: format!("{idx:020}{sub:020}"),
                    media_type: MediaType::Image,
                    mime_type: "image/jpeg".into(),
                    original_filename: fname.into(),
                    file_size: 200_000 + (idx as i64) * 10_000,
                    canonical_taken_at: now - 10_000 + (sub as i64) * 10,
                    tz_offset_seconds: Some(28800),
                    exif_status: if sub == 0 {
                        ExifStatus::Ok
                    } else {
                        ExifStatus::MissingExif
                    },
                    global_status: GlobalStatus::Active,
                    album_name: None,
                    live_photo_video_id: None,
                    updated_at: now,
                })
                .unwrap();
        }
    }

    // 1. Initial scan creates snapshot (1 full album map scan = 2 album detail calls)
    let (st, scan1) = send_json(&app, "GET", "/api/v1/admin/dedup/scan", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let scan_id = scan1["scan_id"].as_str().unwrap().to_string();
    let items1 = scan1["items"].as_array().unwrap();
    assert_eq!(items1.len(), 3);
    assert_eq!(full_detail_fetches.load(Ordering::SeqCst), 2);

    let mut gid_by_keep = HashMap::new();
    for g in items1 {
        let gid = g["group_id"].as_str().unwrap().to_string();
        let has_g1 = g["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["immich_asset_id"] == "g1-keep");
        let has_g2 = g["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["immich_asset_id"] == "g2-keep");
        let has_g3 = g["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["immich_asset_id"] == "g3-keep");
        if has_g1 {
            gid_by_keep.insert("g1", gid);
        } else if has_g2 {
            gid_by_keep.insert("g2", gid);
        } else if has_g3 {
            gid_by_keep.insert("g3", gid);
        }
    }

    // 2. Ignore g1 -> snapshot MUST be preserved (same scan_id, 0 new full album detail fetches!)
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/ignored",
        json!({ "scan_id": scan_id, "group_id": gid_by_keep["g1"], "ignored": true }),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, scan2) = send_json(&app, "GET", "/api/v1/admin/dedup/scan", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(scan2["scan_id"].as_str().unwrap(), scan_id);
    assert_eq!(scan2["items"].as_array().unwrap().len(), 2);
    assert_eq!(full_detail_fetches.load(Ordering::SeqCst), 2);

    // 3. Execute single-group T2 cleanup on g2 (picking g2-keep, migrating alb-family from g2-copy)
    //    Must use targeted `?assetId=` lookups (0 new full `/api/albums/{id}` detail fetches!)
    //    AND preserve `scan_id` so g3 remains immediately actionable!
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({
            "scan_id": scan_id,
            "group_ids": [gid_by_keep["g2"]],
            "apply_all_filtered": false,
            "keep_asset_id": "g2-keep",
            "migrate_albums": true
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let (_, job) = send_json(&app, "GET", "/api/v1/admin/dedup/job-status", json!({})).await;
        if !job["running"].as_bool().unwrap() && job["finished_at"].is_i64() {
            assert_eq!(job["trashed_count"], 1);
            assert_eq!(job["albums_migrated_count"], 1);
            break;
        }
    }

    // Targeted assetId lookups ran for g2-keep & g2-copy; ZERO full album detail refetches!
    assert_eq!(targeted_fetches.load(Ordering::SeqCst), 2);
    assert_eq!(full_detail_fetches.load(Ordering::SeqCst), 2);
    assert_eq!(
        *migrated.lock().unwrap(),
        vec![("alb-family".to_string(), vec!["g2-keep".to_string()])]
    );
    assert_eq!(*trashed.lock().unwrap(), vec!["g2-copy".to_string()]);

    // Remaining group g3 is STILL in the exact same snapshot without rescanning!
    let (st, scan3) = send_json(&app, "GET", "/api/v1/admin/dedup/scan", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(scan3["scan_id"].as_str().unwrap(), scan_id);
    let items3 = scan3["items"].as_array().unwrap();
    assert_eq!(items3.len(), 1);
    assert_eq!(items3[0]["group_id"].as_str().unwrap(), gid_by_keep["g3"]);
    assert_eq!(full_detail_fetches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn bulk_time_fix_supports_pause_resume_and_cancel() {
    let mock_immich = Router::new().route(
        "/api/assets/{id}",
        axum::routing::get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
            Json(json!({
                "id": id,
                "type": "IMAGE",
                "originalFileName": format!("IMG_20240512_021303_{id}.jpg"),
                "fileCreatedAt": "2026-01-01T00:00:00Z",
                "exifInfo": { "dateTimeOriginal": "2026-01-01T00:00:00Z" },
                "isArchived": false,
                "isTrashed": false
            }))
        })
        .put(|| async {
            tokio::time::sleep(std::time::Duration::from_millis(8)).await;
            StatusCode::OK
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, mock_immich).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);
    let now = chrono::Utc::now().timestamp();
    let total = 300usize; // 3 chunks of 100

    for i in 0..total {
        engine
            .store
            .upsert_asset(&AssetRecord {
                immich_asset_id: format!("tfc-{i:04}"),
                raw_sha1: format!("sha-tfc-{i:04}"),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("IMG_20240512_021303_{i:04}.jpg"),
                file_size: 512,
                canonical_taken_at: 1_767_225_600,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: None,
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
    }

    let (st, start_val) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/apply-filtered",
        json!({ "category": "filename_mismatch", "min_delta_secs": 3600, "direction": "earlier" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let batch_id = start_val["batch_id"].as_str().unwrap().to_string();

    // Wait briefly so the spawned task enters chunk 1 (~200ms runtime), then pause -> cancel
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let (st, paused_st) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/control",
        json!({ "batch_id": batch_id, "action": "pause" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(paused_st["paused"], true);

    let (st, cancel_st) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/control",
        json!({ "batch_id": batch_id, "action": "cancel" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cancel_st["cancelled"], true);

    let mut final_tf = coordinator::models::TimeFixBulkJobStatus::default();
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let (_, v) = send_json(&app, "GET", "/api/v1/admin/time-fix/job-status", json!({})).await;
        final_tf = serde_json::from_value(v).unwrap();
        if !final_tf.running && final_tf.finished_at.is_some() {
            break;
        }
    }
    assert!(!final_tf.running);
    assert!(final_tf.cancelled);
    // Must stop after chunk 1 (100 items), never running chunks 2 and 3!
    assert_eq!(final_tf.processed_items, 100);
    assert_eq!(final_tf.updated_count, 100);
}

#[tokio::test]
async fn time_fix_snapshot_caches_across_pages_and_invalidates_on_asset_mutation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let get_calls = Arc::new(AtomicUsize::new(0));
    let put_calls = Arc::new(AtomicUsize::new(0));
    let g_c = get_calls.clone();
    let p_c = put_calls.clone();

    let mock_immich = Router::new().route(
        "/api/assets/{id}",
        axum::routing::get(move |axum::extract::Path(id): axum::extract::Path<String>| {
            let g = g_c.clone();
            async move {
                g.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": id,
                    "type": "IMAGE",
                    "originalFileName": format!("IMG_20240512_021303_{id}.jpg"),
                    "fileCreatedAt": "2026-01-01T00:00:00Z",
                    "exifInfo": { "dateTimeOriginal": "2026-01-01T00:00:00Z" },
                    "isArchived": false,
                    "isTrashed": false
                }))
            }
        })
        .put(move || {
            let p = p_c.clone();
            async move {
                p.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, mock_immich).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(format!("http://{addr}"), &tmp);
    let now = chrono::Utc::now().timestamp();

    for i in 0..5 {
        engine
            .store
            .upsert_asset(&AssetRecord {
                immich_asset_id: format!("snap-{i}"),
                raw_sha1: format!("sha-snap-{i}"),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("IMG_20240512_021303_{i}.jpg"),
                file_size: 1024,
                canonical_taken_at: 1_767_225_600,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: Some("AlbumA".into()),
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
    }

    let gen1 = engine.store.assets_generation();
    assert_eq!(engine.time_fix_snapshot_builds_for_test(), 0);

    // First scan builds the cached snapshot; pagination & filtering reuse the exact same generation
    let (st, p1) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&limit=2&offset=0",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p1["total_matched"], 5);
    assert_eq!(p1["items"].as_array().unwrap().len(), 2);
    assert_eq!(engine.time_fix_snapshot_builds_for_test(), 1);

    let (st, p2) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&limit=2&offset=2",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p2["total_matched"], 5);
    assert_eq!(p2["items"].as_array().unwrap().len(), 2);
    assert_eq!(engine.store.assets_generation(), gen1);
    assert_eq!(engine.time_fix_snapshot_builds_for_test(), 1);

    // Pure device registration must NOT bump assets_generation or invalidate the Time-Fix cache
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/devices/register",
        json!({ "device_id": "dev-cache", "platform": "android", "device_name": "Pixel" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(engine.store.assets_generation(), gen1);
    let (st, _) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&limit=2&offset=0",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(engine.time_fix_snapshot_builds_for_test(), 1);

    // Mutating an asset via time-fix apply MUST bump assets_generation and immediately update scan
    let fixed_id = p1["items"][0]["immich_asset_id"].as_str().unwrap().to_string();
    let suggested = p1["items"][0]["suggested_taken_at"].as_i64().unwrap();
    let (st, apply_res) = send_json(
        &app,
        "POST",
        "/api/v1/admin/time-fix/apply",
        json!({ "items": [{ "immich_asset_id": fixed_id, "new_taken_at": suggested, "new_tz_offset": 28800 }] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(apply_res["updated_count"], 1);
    assert!(engine.store.assets_generation() > gen1);

    let (st, p3) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&limit=10&offset=0",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p3["total_matched"], 4);
    assert_eq!(engine.time_fix_snapshot_builds_for_test(), 2);

    // Status transition (set_global_status_batch) must also invalidate Time-Fix cache immediately
    let gen2 = engine.store.assets_generation();
    engine
        .store
        .set_global_status_batch(&["snap-4".to_string()], GlobalStatus::ArchivedRetention)
        .unwrap();
    assert!(engine.store.assets_generation() > gen2);
    let (st, p4) = send_json(
        &app,
        "GET",
        "/api/v1/admin/time-fix/scan?category=filename_mismatch&limit=10&offset=0",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p4["summary"]["total_active"], 4);
    assert_eq!(engine.time_fix_snapshot_builds_for_test(), 3);
}

#[test]
fn sqlite_reader_connections_serve_reads_concurrently_with_writer_transaction() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("wal_concurrent.db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    let now = chrono::Utc::now().timestamp();

    store
        .upsert_asset(&AssetRecord {
            immich_asset_id: "wal-1".into(),
            raw_sha1: "a".repeat(40),
            media_type: MediaType::Image,
            mime_type: "image/jpeg".into(),
            original_filename: "wal.jpg".into(),
            file_size: 2048,
            canonical_taken_at: now - 100,
            tz_offset_seconds: Some(28800),
            exif_status: ExifStatus::Ok,
            global_status: GlobalStatus::Active,
            album_name: None,
            live_photo_video_id: None,
            updated_at: now,
        })
        .unwrap();
    store
        .upsert_hash_alias(&"b".repeat(40), "wal-1", coordinator::models::HashAliasKind::ImagePayload, now)
        .unwrap();

    let (tx_hold, rx_hold) = std::sync::mpsc::channel::<()>();
    let (tx_done, rx_done) = std::sync::mpsc::channel::<()>();
    let writer_store = Arc::clone(&store);

    let writer_handle = std::thread::spawn(move || {
        writer_store
            .with_writer_tx_for_test(|| {
                tx_hold.send(()).unwrap();
                rx_done
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .expect("reader checks must complete while writer mutex & transaction are held");
            })
            .unwrap();
    });

    rx_hold.recv_timeout(std::time::Duration::from_secs(2)).unwrap();

    // All read paths MUST execute on the read-only WAL pool without waiting on writer mutex!
    store.ping().unwrap();
    assert_eq!(store.count_assets().unwrap(), 1);
    let dedup_rows = store.list_active_assets_for_dedup().unwrap();
    assert_eq!(dedup_rows.len(), 1);
    assert_eq!(dedup_rows[0].payload_sha1.as_deref(), Some(&"b".repeat(40)[..]));

    tx_done.send(()).unwrap();
    writer_handle.join().unwrap();
}

#[tokio::test]
async fn t1_batch_apply_all_skips_protected_live_photos_and_multi_group_selection_succeeds() {
    let trashed: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let delete_calls: Arc<std::sync::atomic::AtomicUsize> =
        Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let trashed_c = trashed.clone();
    let delete_calls_c = delete_calls.clone();

    let mock = Router::new()
        .route("/api/duplicates", get(|| async { Json(json!([])) }))
        .route("/api/albums", get(|| async { Json(json!([])) }))
        .route(
            "/api/assets/{id}",
            get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                let live_vid = if id == "t1-live-a" {
                    Some("live-vid-1")
                } else {
                    None
                };
                let media_type = if id.starts_with("t2-") {
                    "VIDEO"
                } else {
                    "IMAGE"
                };
                Json(json!({
                    "id": id,
                    "originalFileName": format!("{id}.jpg"),
                    "type": media_type,
                    "checksum": format!("chk-{id}"),
                    "fileCreatedAt": "2025-05-01T04:00:00Z",
                    "localDateTime": "2025-05-01T12:00:00+08:00",
                    "isTrashed": false,
                    "isArchived": false,
                    "livePhotoVideoId": live_vid,
                    "exifInfo": { "fileSizeInByte": 500000, "exifImageWidth": 4000, "exifImageHeight": 3000 }
                }))
            }),
        )
        .route(
            "/api/assets",
            axum::routing::delete(move |Json(body): Json<serde_json::Value>| {
                let trashed_c = trashed_c.clone();
                let delete_calls_c = delete_calls_c.clone();
                async move {
                    delete_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert_ne!(
                        body["force"].as_bool(),
                        Some(true),
                        "dedup must NEVER permanently force-delete assets"
                    );
                    if let Some(ids) = body["ids"].as_array() {
                        let mut g = trashed_c.lock().unwrap();
                        for id in ids {
                            if let Some(s) = id.as_str() {
                                g.push(s.to_string());
                            }
                        }
                    }
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(base_url, &tmp);
    let store = engine.store.clone();
    let now = chrono::Utc::now().timestamp();

    let seed_img = |id: &str, raw_char: char, payload_char: char, live_vid: Option<&str>| {
        store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.into(),
                raw_sha1: std::iter::repeat_n(raw_char, 40).collect(),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("{id}.jpg"),
                file_size: 500_000,
                canonical_taken_at: now - 1000,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: None,
                live_photo_video_id: live_vid.map(str::to_string),
                updated_at: now,
            })
            .unwrap();
        let psha: String = std::iter::repeat_n(payload_char, 40).collect();
        store
            .upsert_hash_alias(
                &psha,
                id,
                coordinator::models::HashAliasKind::ImagePayload,
                now,
            )
            .unwrap();
    };
    seed_img("t1-1a", '1', 'a', None);
    seed_img("t1-1b", '2', 'a', None);
    seed_img("t1-2a", '3', 'b', None);
    seed_img("t1-2b", '4', 'b', None);
    seed_img("t1-live-a", '5', 'c', Some("live-vid-1"));
    seed_img("t1-live-b", '6', 'c', None);

    // Seed two T2 same-name video groups for multi-group selection test
    for (id, fname, raw_char) in [
        ("t2-1a", "trip_clip_01.mp4", '7'),
        ("t2-1b", "trip_clip_01.mp4", '8'),
        ("t2-2a", "trip_clip_02.mp4", '9'),
        ("t2-2b", "trip_clip_02.mp4", 'd'),
    ] {
        store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.into(),
                raw_sha1: std::iter::repeat_n(raw_char, 40).collect(),
                media_type: MediaType::Video,
                mime_type: "video/mp4".into(),
                original_filename: fname.into(),
                file_size: 10_000_000,
                canonical_taken_at: now - 500,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: None,
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
    }

    let (st, scan_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/dedup/scan?refresh=true",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let scan: coordinator::models::DedupScanResponse = serde_json::from_value(scan_val).unwrap();
    assert_eq!(scan.summary.t1_groups, 3);
    assert_eq!(scan.summary.t2_groups, 2);

    // 1. apply_all_filtered on "all" must be rejected
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"apply_all_filtered": true, "tier": "all", "scan_id": scan.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Explicit selection of protected Live Photo group must still be rejected
    let live_g = scan.items.iter().find(|g| g.protected).unwrap();
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"group_ids": [live_g.group_id], "scan_id": scan.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 3. Multi-group selection on T2 (2 groups at once) must succeed!
    let t2_ids: Vec<String> = scan
        .items
        .iter()
        .filter(|g| g.tier == "T2")
        .map(|g| g.group_id.clone())
        .collect();
    assert_eq!(t2_ids.len(), 2);
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"group_ids": t2_ids, "scan_id": scan.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(engine.dedup_job_status().trashed_count, 2);
    assert_eq!(engine.dedup_job_status().failed_count, 0);

    // 4. apply_all_filtered on T1 must succeed and skip the protected Live Photo group!
    let (st, scan2_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/dedup/scan?tier=t1",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let scan2: coordinator::models::DedupScanResponse = serde_json::from_value(scan2_val).unwrap();
    assert_eq!(scan2.total_matched, 3);
    assert_eq!(scan2.eligible_matched, 2);
    assert_eq!(scan2.eligible_trash_assets, 2);
    assert_eq!(scan2.eligible_reclaimable_bytes, 1_000_000);
    assert_eq!(scan2.eligible_album_migrations, 0);
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"apply_all_filtered": true, "tier": "t1", "scan_id": scan2.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let final_st = engine.dedup_job_status();
    assert_eq!(final_st.total_groups, 2);
    assert_eq!(final_st.trashed_count, 2);
    assert_eq!(final_st.failed_count, 0);
    // Live Photo assets must remain Active!
    assert_eq!(
        store.get_asset("t1-live-a").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
    assert_eq!(
        store.get_asset("t1-live-b").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
    let mut got_trashed = trashed.lock().unwrap().clone();
    got_trashed.sort();
    assert_eq!(got_trashed, vec!["t1-1b", "t1-2b", "t2-1b", "t2-2b"]);
    // 2 T2 groups batched into 1 DELETE + 2 T1 groups batched into 1 DELETE = 2 HTTP calls total!
    assert_eq!(delete_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn t1_trial_run_caps_groups_and_blocks_mutated_raw_sha1() {
    let mutate_g2 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mutate_g2_c = mutate_g2.clone();
    let trashed: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let trashed_c = trashed.clone();

    let mock = Router::new()
        .route("/api/duplicates", get(|| async { Json(json!([])) }))
        .route("/api/albums", get(|| async { Json(json!([])) }))
        .route(
            "/api/assets/{id}",
            get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                let mutate_g2_c = mutate_g2_c.clone();
                async move {
                    let checksum = match id.as_str() {
                        "tr-1a" => "1".repeat(40),
                        "tr-1b" => "2".repeat(40),
                        "tr-2a" => {
                            if mutate_g2_c.load(std::sync::atomic::Ordering::SeqCst) {
                                "f".repeat(40)
                            } else {
                                "3".repeat(40)
                            }
                        }
                        "tr-2b" => "4".repeat(40),
                        _ => "0".repeat(40),
                    };
                    Json(json!({
                        "id": id,
                        "originalFileName": format!("{id}.jpg"),
                        "type": "IMAGE",
                        "checksum": checksum,
                        "fileCreatedAt": "2025-05-01T04:00:00Z",
                        "localDateTime": "2025-05-01T12:00:00+08:00",
                        "isTrashed": false,
                        "isArchived": false,
                        "exifInfo": { "fileSizeInByte": 500000, "exifImageWidth": 4000, "exifImageHeight": 3000 }
                    }))
                }
            }),
        )
        .route(
            "/api/assets",
            axum::routing::delete(move |Json(body): Json<serde_json::Value>| {
                let trashed_c = trashed_c.clone();
                async move {
                    assert_ne!(body["force"].as_bool(), Some(true));
                    if let Some(ids) = body["ids"].as_array() {
                        let mut g = trashed_c.lock().unwrap();
                        for id in ids {
                            if let Some(s) = id.as_str() {
                                g.push(s.to_string());
                            }
                        }
                    }
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(base_url, &tmp);
    let store = engine.store.clone();
    let now = chrono::Utc::now().timestamp();

    for (id, raw_char, payload_char) in [
        ("tr-1a", '1', 'a'),
        ("tr-1b", '2', 'a'),
        ("tr-2a", '3', 'b'),
        ("tr-2b", '4', 'b'),
    ] {
        store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.into(),
                raw_sha1: std::iter::repeat_n(raw_char, 40).collect(),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("{id}.jpg"),
                file_size: 500_000,
                canonical_taken_at: now - 1000,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: None,
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
        let psha: String = std::iter::repeat_n(payload_char, 40).collect();
        store
            .upsert_hash_alias(
                &psha,
                id,
                coordinator::models::HashAliasKind::ImagePayload,
                now,
            )
            .unwrap();
    }

    let (st, scan_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/dedup/scan?refresh=true&tier=t1",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let scan: coordinator::models::DedupScanResponse = serde_json::from_value(scan_val).unwrap();
    assert_eq!(scan.eligible_matched, 2);

    // 1. Trial run with max_groups=1 executes only 1 group and keeps cache for the remaining group
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"apply_all_filtered": true, "tier": "t1", "max_groups": 1, "scan_id": scan.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(engine.dedup_job_status().total_groups, 1);
    assert_eq!(engine.dedup_job_status().trashed_count, 1);
    assert!(engine.dedup_job_status().started_at.is_some());

    // 2. Simulate tr-2a raw file replacement on Immich after scan -> must be blocked!
    mutate_g2.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, scan2_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/dedup/scan?tier=t1",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let scan2: coordinator::models::DedupScanResponse = serde_json::from_value(scan2_val).unwrap();
    assert_eq!(scan2.eligible_matched, 1);

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"apply_all_filtered": true, "tier": "t1", "scan_id": scan2.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let final_st = engine.dedup_job_status();
    assert_eq!(final_st.trashed_count, 0);
    assert_eq!(final_st.failed_count, 1);
    assert_eq!(
        store.get_asset("tr-2b").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
    assert_eq!(trashed.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn dedup_batch_history_and_one_click_trash_restore_roundtrip() {
    let restored_ids: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let restored_c = restored_ids.clone();

    let mock = Router::new()
        .route("/api/duplicates", get(|| async { Json(json!([])) }))
        .route("/api/albums", get(|| async { Json(json!([])) }))
        .route(
            "/api/assets/{id}",
            get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                let checksum = match id.as_str() {
                    "rb-1a" => "1".repeat(40),
                    "rb-1b" => "2".repeat(40),
                    "rb-2a" => "3".repeat(40),
                    "rb-2b" => "4".repeat(40),
                    _ => "0".repeat(40),
                };
                Json(json!({
                    "id": id,
                    "originalFileName": format!("{id}.jpg"),
                    "type": "IMAGE",
                    "checksum": checksum,
                    "fileCreatedAt": "2025-05-01T04:00:00Z",
                    "localDateTime": "2025-05-01T12:00:00+08:00",
                    "isTrashed": false,
                    "isArchived": false,
                    "exifInfo": { "fileSizeInByte": 500000, "exifImageWidth": 4000, "exifImageHeight": 3000 }
                }))
            }),
        )
        .route("/api/assets", axum::routing::delete(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/api/trash/restore/assets",
            post(move |Json(body): Json<serde_json::Value>| {
                let restored_c = restored_c.clone();
                async move {
                    if let Some(ids) = body["ids"].as_array() {
                        let mut g = restored_c.lock().unwrap();
                        for id in ids {
                            if let Some(s) = id.as_str() {
                                g.push(s.to_string());
                            }
                        }
                    }
                    StatusCode::OK
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let (app, engine) = build_test_app(base_url, &tmp);
    let store = engine.store.clone();
    let now = chrono::Utc::now().timestamp();

    for (id, raw_char, payload_char) in [
        ("rb-1a", '1', 'a'),
        ("rb-1b", '2', 'a'),
        ("rb-2a", '3', 'b'),
        ("rb-2b", '4', 'b'),
    ] {
        store
            .upsert_asset(&AssetRecord {
                immich_asset_id: id.into(),
                raw_sha1: std::iter::repeat_n(raw_char, 40).collect(),
                media_type: MediaType::Image,
                mime_type: "image/jpeg".into(),
                original_filename: format!("{id}.jpg"),
                file_size: 500_000,
                canonical_taken_at: now - 1000,
                tz_offset_seconds: Some(28800),
                exif_status: ExifStatus::Ok,
                global_status: GlobalStatus::Active,
                album_name: None,
                live_photo_video_id: None,
                updated_at: now,
            })
            .unwrap();
        let psha: String = std::iter::repeat_n(payload_char, 40).collect();
        store
            .upsert_hash_alias(
                &psha,
                id,
                coordinator::models::HashAliasKind::ImagePayload,
                now,
            )
            .unwrap();
    }

    let (st, scan_val) = send_json(
        &app,
        "GET",
        "/api/v1/admin/dedup/scan?refresh=true&tier=t1",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let scan: coordinator::models::DedupScanResponse = serde_json::from_value(scan_val).unwrap();
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/execute",
        json!({"apply_all_filtered": true, "tier": "t1", "scan_id": scan.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while engine.dedup_job_status().running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(engine.dedup_job_status().trashed_count, 2);

    // Verify batch history summary
    let (st, batches) = send_json(&app, "GET", "/api/v1/admin/dedup/batches", json!({})).await;
    assert_eq!(st, StatusCode::OK);
    let arr = batches.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["scan_id"], scan.scan_id);
    assert_eq!(arr[0]["group_count"], 2);
    assert_eq!(arr[0]["trashed_count"], 2);

    // One-click restore batch from Immich Trash
    let (st, res) = send_json(
        &app,
        "POST",
        "/api/v1/admin/dedup/restore",
        json!({"scan_id": scan.scan_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["restored_count"], 2);

    let mut got = restored_ids.lock().unwrap().clone();
    got.sort();
    assert_eq!(got, vec!["rb-1b", "rb-2b"]);
    assert_eq!(
        store.get_asset("rb-1b").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
    assert_eq!(
        store.get_asset("rb-2b").unwrap().unwrap().global_status,
        GlobalStatus::Active
    );
}
