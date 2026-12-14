# Sync Protocol Specification (`v1`)

All `/api/v1/*` requests use `Authorization: Bearer <token>`. Mobile clients use `SYNC_TOKEN`. The dashboard at `GET /` and all `/api/v1/admin/*` routes use `ADMIN_TOKEN`. When it is blank, the coordinator accepts `SYNC_TOKEN` for administration. A configured `ADMIN_TOKEN` must differ from `SYNC_TOKEN`. Administrators can also access health, thumbnails and downloads. The dashboard keeps its token in session storage. Use HTTPS outside a trusted network.

`GET /healthz` provides a lightweight unauthenticated liveness probe (`{ "status": "ok", "version": "..." }`) used by Docker `HEALTHCHECK` (`coordinator --healthcheck`).

Request bodies support optional `Content-Encoding: gzip` (recommended for `/api/v1/sync/manifest` when uploading ~100k items; gzip compresses 100k items to ~1.5–2.5 MB, max body limit 64 MB).

---

## 1. Health & Admin

### `GET /healthz` *(No Auth)*
Verifies Coordinator HTTP server and SQLite database liveness (`SELECT 1`) without exposing private configuration or library counts.

### `GET /api/v1/health`
Verifies coordinator health, SQLite availability, Immich reachability, detected Immich version, `visibility` API support, retention album readiness, and tracked asset count.

### `GET /api/v1/admin/overview`
Returns coordinator version, Immich connectivity, `heic_transcode_available`, asset counts (`active_count`, `archived_retention_count`, `deleted_permanent_count`, `indexable_image_count`, `payload_indexed_count`, `live_photo_pair_count`), registered device summaries, current background payload-index status, and `auto_bootstrap` scheduler status.

### `POST /api/v1/admin/bootstrap-immich`
Imports timeline and archive metadata, preferring `POST /api/search/metadata` with a timeline fallback. Missing records older than the scan start are checked individually. A missing detail response (404) permits marking a stale entry `DELETED_PERMANENT`. A trashed result stays `TRASHED`. Unexpected omissions, invalid pagination or an empty listing over an existing library stop the import. More than 50 missing entries or more than one missing entry exceeding 5% of the tracked active and archived population can also stop the import. Partial album results preserve existing assignments. Returns `{ imported_or_updated, active_count, archived_count, pruned_count }`.

### `POST /api/v1/admin/auto-bootstrap`
Configures the periodic background Auto-Bootstrap scheduler (persisted in SQLite `coordinator_meta`, initialized from `AUTO_BOOTSTRAP_INTERVAL_MINS`).
- Request: `{ "interval_mins": 0 | 60 | 360 | 1440 }` (`0` disables; non-zero clamped to `5..=10080`).
- Response: `{ interval_mins, running, last_run_at, last_summary }`.

### `POST /api/v1/admin/index-payload-hashes`
Starts an incremental background worker that downloads unindexed active JPEG/PNG assets from Immich and records their metadata-stripped `IMAGE_PAYLOAD` SHA-1 aliases.
- Optional JSON body: `{ "concurrency": 1 | 2 | 4 }` (default `1` for low NAS load, clamped to `1..=8`). Empty body is accepted.
- Already-indexed assets and unparseable/disguised files (`IMAGE_PAYLOAD_SKIP`) are skipped on subsequent runs.

### `POST /api/v1/admin/stop-payload-index`
Requests a cooperative stop of the running payload indexer. In-flight files finish cleanly; written index entries are preserved so the next run resumes incrementally.

### `GET /api/v1/admin/payload-index-status`
Returns `{ running, total_candidates, processed, indexed, skipped, failed, last_started_at, last_finished_at, message, concurrency, cancelled }`.

### `GET /api/v1/admin/retention?limit=48&offset=0`
Returns paginated assets currently in `ARCHIVED_RETENTION` (`{ total, items }`, including `is_live_photo`).

### `POST /api/v1/admin/retention/restore`
Request: `{ "asset_ids": ["uuid-..."] }`. Unarchives the specified assets in Immich (restoring back to timeline), removes them from the retention album, and transitions their coordinator status back to `ACTIVE`.

### `POST /api/v1/admin/retention/trash`
Request body `{ "asset_ids": ["uuid-..."] }`. Requests soft deletion of retained assets with `force: false` and marks them `TRASHED`. Returns `{ trashed_count }`. Recovery and expiry depend on Immich settings. Each manifest rotates through up to 32 retained or trashed records to detect restoration or removal.

### `DELETE /api/v1/admin/devices/{device_id}`
Removes an obsolete device record and its `device_assets` mappings from coordinator SQLite without touching global `assets` or Immich media. Returns `{ device_id, removed_device_assets }`.

### `GET /api/v1/admin/logs?limit=200`
Returns the latest in-memory ring-buffer coordinator server logs (`{ entries: [{ ts, level, message }] }`, max 300 buffered entries).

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
`platform` is one of `"android"`, `"harmonyos"`, `"ios"`.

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
  "scan_complete": true,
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
  "manifest_id": "manifest-example",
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
    "storage_sufficient": true,
    "albums": [
      {
        "album_name": "Camera",
        "missing_count": 30,
        "missing_bytes": 240000000,
        "cover_asset_id": "uuid-..."
      }
    ]
  },
  "restored_from_retention_count": 0
}
```

Set `scan_complete` only after verifying full permission and a successful inventory. Unavailable media, missing volumes, partial permission or unreadable rows must disable deletion propagation. Missing or false defaults to no deletion candidates. Another present local copy of the same asset suppresses a candidate. `manifest_id` is nullable when there are no candidates.

**Circuit Breaker Rule**
- If `deleted_candidates.len() > DELETE_CIRCUIT_BREAKER_ABS` (default `50`) OR `deleted_candidates.len() / present_count > DELETE_CIRCUIT_BREAKER_RATIO` (default `0.05`), `requires_delete_confirm` is `true` and the client MUST prompt the user before calling `/api/v1/sync/confirm-deletes`.
- Even when `requires_delete_confirm` is `false`, archival is executed explicitly via `/api/v1/sync/confirm-deletes` so dry-run inspection is always safe.

### Step B — `POST /api/v1/sync/confirm-deletes`
Send `{"device_id":"pixel-9-pro","manifest_id":"manifest-example","local_ids":["100001100"]}`. The one-use plan expires in 15 minutes, on a new device scan or on restart. Supply the exact candidate set without duplicates. Refresh the manifest after rejection or an ambiguous response. Never retry against a different plan without a fresh review.

Transitions confirmed deleted assets to `ARCHIVED_RETENTION` in coordinator SQLite, updates Immich (`visibility: "archive"` on modern Immich or `isArchived: true` on legacy versions), and adds them to the configured retention album.

### Step C — `POST /api/v1/sync/check-hashes`
Phone hashes `need_hash_local_ids` in batches (recommended 200–500/batch). For JPEG/PNG images, clients also compute the optional metadata-stripped `payload_sha1` (skipping JPEG `APP0..APP15`/`COM` segments and PNG `eXIf`/`tEXt`/`iTXt`/`zTXt`/`tIME`/`pHYs` chunks).
1. Checks coordinator `hash_aliases` (`RAW`, `EXIF_PATCHED`, and `IMAGE_PAYLOAD`).
2. Checks Immich `POST /api/assets/bulk-upload-check` for remaining raw hashes.
3. Automatically creates `device_assets` (`origin = LINKED`) for already-existing assets.
4. Returns `{ linked, missing_local_ids }`.

### Step D — `POST /api/v1/sync/upload` (`multipart/form-data`)
Fields:
- `device_id` (text)
- `local_id` (text)
- `original_filename` (text)
- `taken_at` (text, Unix seconds from local gallery)
- `modified_at` (text, Unix seconds)
- `media_type` (text, `"IMAGE"` or `"VIDEO"`)
- `album_name` (text, optional; adds asset to matching Immich album)
- `file` (binary file stream)
- `live_photo_video` (binary MP4 or QuickTime stream, optional, used by iOS Live Photos and HarmonyOS `MOVING_PHOTO` uploads — server uploads the companion video to Immich first and links `livePhotoVideoId` on the still image)

Server streams upload to a temp file while computing SHA-1, checks both raw SHA-1 and `payload_sha1` aliases for dedup, runs `exifnorm` to compute `canonical_taken_at` & `exif_status`, forwards to Immich `POST /api/assets`, and records `assets` + `hash_aliases` (including `IMAGE_PAYLOAD`) + `device_assets`.

### Step E — `GET /api/v1/sync/pull-batch`
Query params:
- `device_id` (required)
- `limit` (default `200`, max `1000`)
- `cursor_taken_at` & `cursor_asset_id` (optional pagination cursor)
- `albums_json` (optional JSON array of album names / `null` for unassigned)
- `order` (`"ASC"` default for pull writes, `"DESC"` for newest-first preview browsing)

Returns missing `ACTIVE` assets strictly ordered by `(canonical_taken_at, immich_asset_id)`, automatically excluding standalone child `.mov` videos that are paired to an active parent Live Photo (`live_photo_video_id`). Each item includes `tz_offset_seconds` (resolved with coordinator default TZ for older clients), optional `explicit_tz_offset_seconds` (`null` when EXIF carried no timezone, or an integer such as `0` for explicit `UTC+00:00`), and optional `live_photo_video_id`.

### Step F — `GET /api/v1/sync/download/{asset_id}`, `GET /api/v1/sync/live-video/{video_asset_id}` & `GET /api/v1/sync/thumbnail/{asset_id}`
- `download/{asset_id}` streams the original file from Immich `GET /api/assets/{id}/original`.
  - Optional `?patch_exif=true`: when the asset is a JPEG or PNG with `exif_status == MISSING_EXIF`, losslessly injects EXIF `DateTimeOriginal` + `OffsetTimeOriginal` without re-encoding pixels (indicated by response header `X-Exif-Patched: true`).
  - Optional `?heic_compat=jpg` (opt-in full-resolution compatibility transcode): converts an undecodable HEIC/HEIF asset to a full-resolution Q95 JPEG using container-bundled `heif-convert` (bounded to 2 concurrent transcodes, preserves EXIF or injects `canonical_taken_at` when `patch_exif=true`, returns `X-Heic-Transcoded: true` and `501 Not Implemented` if `heif-convert` is not installed). Clients only invoke this fallback when their local 64×64 HEIC decode probe fails.
- `live-video/{video_asset_id}` fetches a paired Live Photo companion video from Immich and runs the coordinator's pure-Rust zero-transcode ISOBMFF remuxer (`QuickTime .mov` → faststart ISO BMFF `mp42` `.mp4`, stripping Apple `meta`/`mebx`/`tmcd` tracks and normalizing QuickTime `mp4a` V1/V2 → ISO V0 `esds`), returning `video/mp4` with `X-Live-Video-Remuxed: true|passthrough|fallback`. HarmonyOS writes it as native `PhotoSubtype.MOVING_PHOTO` (`IMAGE_RESOURCE` + `VIDEO_RESOURCE`); Android synthesizes a standard Android Motion Photo 1.0 `*_MP.jpg` (`GCamera:MotionPhoto` + `Container:Directory` XMP + appended MP4).
- `thumbnail/{asset_id}?size=thumbnail|preview` proxies Immich thumbnails with private 24h caching for preview grids & lightboxes.

### Step G — `GET /api/v1/sync/device-timestamps?device_id=...`
Returns `{ items }` mapping a device's `PRESENT` local assets to their authoritative `canonical_taken_at` and latest cloud `album_name`, used by both the Android timestamp-repair tool and the Android/HarmonyOS on-demand cloud album reconciliation tool.

### Step H — `POST /api/v1/sync/ack-pulled`
After writing a batch strictly in ascending order into the native gallery, phone acknowledges each created `local_id` and its `local_sha1` (critical if `patch_exif=true`, HEIC rescue, or Motion Photo assembly modified the file hash) and advances the device's `last_pull_taken_at` / `last_pull_asset_id` cursor.

### Step I — `POST /api/v1/sync/ack-cleaned`
Phone confirms removal of `pending_local_cleanup` local files (assets already moved to retention by another device).

## Administrative review

- `GET /api/v1/admin/dedup/scan?refresh=true` creates a shared 15-minute snapshot. Subsequent pages use `offset`, `limit`, `tier`, `media_type` and `q`. A new scan replaces the snapshot. Stable group IDs describe the tier and sorted membership. The summary contains library-wide rule counts, scan duration and indexed asset count. Each page reports cache reuse, the filtered group count, protected count and candidate bytes.
- Scan accepts `priority`, a permutation of `time,exif,resolution,albums` (default order). Repeat it on each page. Changing it replaces the shared snapshot. The summary returns `priority` and `conflict_groups`. Each group includes `metadata_complete` and `conflicts` (field labels only). Each item carries `time_confidence`, `exif_fields` and `reason_code`.
- The scan and filtered execution endpoints share optional filters. Combine `rule` (`original`, `payload`, `immich_name`, `library_name`, `similar`), `time` (`shift8h` for a group span of 28,800 ± 60 seconds, `same` or `anomaly`), `albums` (`migrate`, `no_migration` or `none`) and `protection` (`selectable`, `protected` for live photos, or `conflict` for known conflicts). The page count `conflict_matched` excludes live groups already counted in `protected_matched`. Album filters use the snapshot keep plan. A time difference alone never authorizes a deletion.
- `GET /api/v1/admin/dedup/diagnostics?scan_id=…` returns the current unfiltered snapshot report (`mesh-dedup-v4`). The report excludes user-supplied names, identifiers, paths, queries, hash values and raw errors. `summary.immich_no_new_candidates` counts Immich input groups that yielded no additional candidate, including groups whose members were already assigned. The scan endpoint retains its legacy field name for compatibility. Request timings in `cache_lookup_us`, `filter_us` and `handler_us` are microseconds. `scan_ms` is the original snapshot build time.
- `POST /api/v1/admin/dedup/verify-sample` accepts only `{"scan_id":"…"}` and compares up to three server-selected T1 pairs against indexed original and payload SHA-1 values. The 1-based `verification_pair` links to an anonymous sample. Reads are sequential, capped at 16 MiB and 12 seconds per item, using the shared media semaphore. A second simultaneous request or an invalidated snapshot returns 409. No asset, hash or review state is changed. Both endpoints require admin authorization. See [diagnostic export](dedup-diagnostics.md).
- GET /api/v1/admin/dedup/verification?scan_id=… reads a shared verification checkpoint. POST to the same path with scan_id, action (start, pause or resume) and count (1–100 for start, bounded by batch_limit). Starting replaces the previous checkpoint. Resume requires a fresh snapshot matching the saved target fingerprint. Results include signed segment_delta and metadata_accounts_for_delta. No segment content is exported. The synchronous verify-sample endpoint remains limited to three pairs.
- Scan filter group_size accepts regular (2–9 members) and large (10+). Large T1 groups require single-group submission.
- `POST /api/v1/admin/dedup/preview` accepts the execution request body. With `apply_all_filtered`, preview supports every tier. It reads the snapshot without issuing Immich calls or creating a job. Counts for copies, bytes and migrations exclude live and known conflicting groups. Pending metadata still requires execution-time checks. The `executable` flag reflects snapshot eligibility only. The scan field `filter_cache_hit` signals reuse of the last filter's positions and totals within a snapshot.
- `POST /api/v1/admin/dedup/execute` accepts `{"scan_id":"…","group_ids":["…"],"keep_asset_id":"…","migrate_albums":true}`. The optional `keep_asset_id` applies to a single group. Filtered execution supports T0 and explicit grade A batches. To submit individual decisions together, send `group_ids` plus `reviewed_keeps` mapping group IDs to the explicitly confirmed keep asset IDs. Outside filtered grade A execution, every T1–T3 group requires a valid decision including single-group requests. T0 can use the default or an explicit keep. Unknown groups, non-member choices, stale snapshots and combining these decisions with filtered execution are rejected. Live pairs and known metadata conflicts block cleanup. Before migrating albums or trashing assets in each group, the worker rechecks favorite status, description, GPS and tag IDs using asset details. Conflicting or incomplete groups fail without changing Immich. Only album membership is migrated.
- `GET /api/v1/admin/dedup/audit` reports batch progress and scan phase. POST accepts `scan_id`, `action` (start, retry or pause) and `count` (1–500 for start/retry). The job selects pending or failed non-live T1 groups across the snapshot, invalidates it and persists per-group checks. Scan again after completion. Start continues pending work. No originals are changed.
- Filter by `grade` (S, A, B, C, X) or `evidence` (pending, failed, id, anomaly, rewrite, trusted, conflict, uncertain). For A, send `{"scan_id":"…","grade":"A","apply_all_filtered":true,"batch_size":10}` to preview. Submit the identical scope and returned single-use `preview_id` to execute. The server binds the ordered batch to the snapshot. The size is 1–100. S accepts the same size option. Every T1 group requires fresh original and payload checks before writes. Three or more failed groups at a failure rate of at least 10% stop the rest.
- `GET /api/v1/admin/time-fix/scan?category=original` uses verified T1 evidence in the current snapshot. The EXIF original timestamp must have an explicit offset, agree with a non-export filename within 60 seconds and differ from the index by more than 60 seconds. Filtered apply requires `plan_id`. The UI also requests a fresh remote checksum and timestamp check for individual original-time updates via `require_remote_check`.
- `GET /api/v1/admin/dedup/ignored` lists ignored IDs. POST `{"group_id":"…","scan_id":"…","ignored":true}` to the same path to exclude a group across sessions. Send `ignored: false` to restore it. Either change invalidates the snapshot.
- `GET /api/v1/admin/dedup/job-status` reports progress. Send `{"scan_id":"…","action":"pause"}` to `POST /api/v1/admin/dedup/control`. Actions `pause`, `resume` and `cancel` take effect between groups. A five-minute pause stops remaining work. Completed work remains in effect.
- `GET /api/v1/admin/dedup/history` returns up to 50 records, newest first. Use `before=<last_id>` for older records. `planned_ids` is the intended set. Check `needs_review` and interrupted operations in Immich before acting. No automatic replay occurs after restart.
- `GET /api/v1/admin/time-fix/scan?category=shift8h` matches filename timestamp differences of 28,800 ± 60 seconds in either direction, excluding recognized export times. All time scans return cross-page counts `earlier`, `later`, `companions` and a `plan_id` for eligible changes. Send that value with the same filters to `POST /api/v1/admin/time-fix/apply-filtered`. It is required for shift8h and supported for older categories. A changed plan returns 409. More than 200,000 matches require narrower filters. Individual apply items can include `expected_taken_at` to skip stale index entries. These checks cover the coordinator index. Refresh the index after external edits.
- `GET /api/v1/admin/time-fix/history?offset=0` returns 30 batch summaries. `POST /api/v1/admin/time-fix/undo` takes `{"batch_id":"…"}`. The coordinator checks later edits and current timestamps before reverting each item. Partial results require review.
- `GET /api/v1/admin/backup` returns a SQLite snapshot containing private metadata. It does not include Immich media.
