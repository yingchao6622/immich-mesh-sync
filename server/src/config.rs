use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Config {
    pub audit_max_mib: usize,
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

        let admin_token = env::var("ADMIN_TOKEN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if admin_token.as_deref() == Some(sync_token.trim()) {
            return Err("ADMIN_TOKEN must differ from SYNC_TOKEN".into());
        }
        let audit_max_mib = env::var("DEDUP_AUDIT_MAX_MIB")
            .unwrap_or_else(|_| "128".into())
            .parse::<usize>()
            .ok()
            .filter(|v| (1..=512).contains(v))
            .ok_or("DEDUP_AUDIT_MAX_MIB must be between 1 and 512")?;
        Ok(Self {
            audit_max_mib,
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
        })
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("coordinator.db")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }
}
