# Sync Protocol Specification (`v1`)

All endpoints under `/api/v1/*` require:

```http
Authorization: Bearer <SYNC_TOKEN>
```

Request bodies support optional `Content-Encoding: gzip` (recommended for `/api/v1/sync/manifest` when uploading ~100k items; gzip compresses 100k items to ~1.5–2.5 MB).

---

## 1. Health & Admin

### `GET /api/v1/health`
Verifies coordinator health, SQLite availability, Immich reachability, detected Immich version, and retention album readiness.

### `POST /api/v1/admin/bootstrap-immich`
Scans existing Immich assets via `GET /api/timeline/buckets` and `GET /api/timeline/bucket` (both `timeline` and `archive` visibility) and populates/updates the coordinator's SQLite `assets` table so devices can link existing local photos without re-uploading.

---

## 2. Device Registration

### `POST /api/v1/devices/register`
Request:
```json
{
  "device_id": "pixel-9-pro",
  "platform": "android",
  "device_name": "Pixel 9 Pro"
}
```
Response:
```json
{
  "device_id": "pixel-9-pro",
  "platform": "android",
  "last_pull_taken_at": 0,
  "last_pull_asset_id": "",
  "recommended_small_concurrency": 4,
  "recommended_large_concurrency": 1,
  "large_file_threshold_bytes": 52428800
}
```

---

## 3. Core Sync Loop

### Step A — `POST /api/v1/sync/manifest`
Phone submits all local gallery items (lightweight projection only: `local_id`, `file_size`, `modified_at`, `taken_at`).

Request:
```json
{
  "device_id": "pixel-9-pro",
  "available_storage_bytes": 429496729600,
  "items": [
    {
      "local_id": "100004521",
      "file_size": 4123456,
      "modified_at": 1732360000,
      "taken_at": 1732360000
    }
  ]
}
```

Response:
```json
{
  "need_hash_local_ids": ["100004521"],
  "deleted_candidates": [
    {
      "local_id": "100001100",
      "immich_asset_id": "uuid-...",
      "original_filename": "IMG_20261120.jpg",
      "canonical_taken_at": 1732090000
    }
  ],
  "requires_delete_confirm": false,
  "delete_confirm_reason": null,
  "pending_local_cleanup": [
    {
      "local_id": "100000999",
      "immich_asset_id": "uuid-...",
      "original_filename": "IMG_20261118.jpg"
    }
  ],
  "pull_summary": {
    "missing_count": 42,
    "missing_total_bytes": 318291000,
    "storage_sufficient": true
  },
  "restored_from_retention_count": 0
}
```

**Circuit Breaker Rule**:
- If `deleted_candidates.len() > DELETE_CIRCUIT_BREAKER_ABS` (default `50`) OR `deleted_candidates.len() / present_count > DELETE_CIRCUIT_BREAKER_RATIO` (default `0.05`), `requires_delete_confirm` is `true` and the client MUST prompt the user before calling `/api/v1/sync/confirm-deletes`.
- Even when `requires_delete_confirm` is `false`, archival is executed explicitly via `/api/v1/sync/confirm-deletes` so dry-run inspection is always safe.

### Step B — `POST /api/v1/sync/confirm-deletes`
Transitions confirmed deleted assets to `ARCHIVED_RETENTION` in coordinator SQLite, updates Immich (`visibility: "archive"` on modern Immich or `isArchived: true` on legacy versions), and adds them to the configured retention album.

### Step C — `POST /api/v1/sync/check-hashes`
Phone hashes `need_hash_local_ids` in batches (recommended 500/batch) using streaming SHA-1 (256KB buffer) and checks deduplication:
1. Checks coordinator `hash_aliases` (covers both `RAW` and `EXIF_PATCHED` hashes to prevent re-upload loops).
2. Checks Immich `POST /api/assets/bulk-upload-check` for remaining hashes.
3. Automatically creates `device_assets` (`origin = LINKED`) for already-existing assets.
4. Returns `missing_local_ids` that must be uploaded.

### Step D — `POST /api/v1/sync/upload` (`multipart/form-data`)
Fields:
- `device_id` (text)
- `local_id` (text)
- `original_filename` (text)
- `file_size` (text, integer)
- `taken_at` (text, Unix seconds from local gallery)
- `modified_at` (text, Unix seconds)
- `media_type` (text, `"IMAGE"` or `"VIDEO"`)
- `file` (binary file stream)

Server streams upload to a temp file while computing SHA-1, runs `exifnorm` to compute `canonical_taken_at` & `exif_status`, forwards to Immich `POST /api/assets`, and records `assets` + `hash_aliases` + `device_assets`.

### Step E — `GET /api/v1/sync/pull-batch`
Query params: `device_id`, `limit` (default 200, max 1000), optional override `cursor_taken_at` & `cursor_asset_id`.
Returns missing `ACTIVE` assets strictly ordered by `(canonical_taken_at ASC, immich_asset_id ASC)` for deterministic serial gallery insertion.

### Step F — `GET /api/v1/sync/download/{asset_id}`
Streams original file from Immich `GET /api/assets/{id}/original`.
Optional query param `?patch_exif=true`: when the asset is a JPEG with `exif_status == MISSING_EXIF`, losslessly injects an APP1/EXIF header containing `DateTimeOriginal` + `OffsetTimeOriginal` without re-encoding pixels.

### Step G — `POST /api/v1/sync/ack-pulled`
After writing a batch strictly in ascending order into the native gallery, phone acknowledges each created `local_id` and its `local_sha1` (critical if `patch_exif=true` modified the file hash!) and advances the device's `last_pull_taken_at` / `last_pull_asset_id` cursor.

### Step H — `POST /api/v1/sync/ack-cleaned`
Phone confirms removal of `pending_local_cleanup` local files (assets already moved to retention by another device).
