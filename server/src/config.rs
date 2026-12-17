use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    pub data_dir: PathBuf,
    pub sync_token: String,
    pub admin_token: Option<String>,
    pub immich_base_url: String,
    pub immich_api_key: String,
    pub retention_album_name: String,
    pub retention_album_id: Option<String>,
    pub delete_circuit_breaker_abs: usize,
    pub delete_circuit_breaker_ratio: f64,
    pub default_tz_offset_seconds: i32,
    pub auto_bootstrap_interval_mins: u64,
    pub max_upload_bytes: u64,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8090".to_string());
        let data_dir = PathBuf::from(env::var("DATA_DIR").unwrap_or_else(|_| "./data".to_string()));
        let sync_token = env::var("SYNC_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "SYNC_TOKEN environment variable must be set".to_string())?;
        let immich_base_url = env::var("IMMICH_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "IMMICH_BASE_URL environment variable must be set".to_string())?
            .trim_end_matches('/')
            .to_string();
        let immich_api_key = env::var("IMMICH_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "IMMICH_API_KEY environment variable must be set".to_string())?;

        let retention_album_name = env::var("RETENTION_ALBUM_NAME")
            .unwrap_or_else(|_| "本地已删-待复核".to_string());
        let retention_album_id = env::var("RETENTION_ALBUM_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let delete_circuit_breaker_abs = env::var("DELETE_CIRCUIT_BREAKER_ABS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(50);
        let delete_circuit_breaker_ratio = env::var("DELETE_CIRCUIT_BREAKER_RATIO")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.05);
        let default_tz_offset_seconds = env::var("DEFAULT_TZ_OFFSET_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(28800);
        let auto_bootstrap_interval_mins = env::var("AUTO_BOOTSTRAP_INTERVAL_MINS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let max_upload_bytes = match env::var("MAX_UPLOAD_BYTES") {
            Ok(value) => value
                .trim()
                .parse::<u64>()
                .map_err(|_| "MAX_UPLOAD_BYTES must be a positive integer".to_string())?,
            Err(env::VarError::NotPresent) => 32 * 1024 * 1024 * 1024,
            Err(env::VarError::NotUnicode(_)) => {
                return Err("MAX_UPLOAD_BYTES must be valid Unicode".into());
            }
        };
        if max_upload_bytes == 0 {
            return Err("MAX_UPLOAD_BYTES must be greater than zero".into());
        }

        let admin_token = env::var("ADMIN_TOKEN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if admin_token.as_deref() == Some(sync_token.trim()) {
            return Err("ADMIN_TOKEN must differ from SYNC_TOKEN".into());
        }
        Ok(Self {
            bind_addr,
            data_dir,
            sync_token,
            admin_token,
            immich_base_url,
            immich_api_key,
            retention_album_name,
            retention_album_id,
            delete_circuit_breaker_abs,
            delete_circuit_breaker_ratio,
            default_tz_offset_seconds,
            auto_bootstrap_interval_mins,
            max_upload_bytes,
        })
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("coordinator.db")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }
}

pub fn sweep_abandoned_temp_files(
    temp_dir: &std::path::Path,
    max_age: std::time::Duration,
) -> (usize, u64) {
    const PREFIXES: [&str; 3] = ["mesh-upload-", "mesh-live-", "mesh-backup-"];

    let Some(cutoff) = std::time::SystemTime::now().checked_sub(max_age) else {
        return (0, 0);
    };
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return (0, 0);
    };

    let mut removed_count = 0usize;
    let mut reclaimed_bytes = 0u64;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let filename = entry.file_name();
        let Some(name) = filename.to_str() else {
            continue;
        };
        if !PREFIXES.iter().any(|prefix| name.starts_with(*prefix)) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if modified >= cutoff {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed_count = removed_count.saturating_add(1);
            reclaimed_bytes = reclaimed_bytes.saturating_add(metadata.len());
        }
    }
    (removed_count, reclaimed_bytes)
}
