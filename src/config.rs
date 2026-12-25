use std::{net::SocketAddr, path::PathBuf};

use serde::Deserialize;

const MB: i64 = 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub public_url: String,
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    #[serde(default = "default_site_name")]
    pub site_name: String,
    #[serde(default = "default_quota")]
    default_quota_mb: u32,
    #[serde(default = "default_max_file")]
    max_file_mb: u32,
    #[serde(default = "default_min_free")]
    min_free_mb: u32,
    #[serde(default = "default_chunk")]
    chunk_mb: u32,
}

fn default_site_name() -> String {
    "sharkdrop".into()
}
fn default_quota() -> u32 {
    20 * 1024
}
fn default_max_file() -> u32 {
    20 * 1024
}
fn default_min_free() -> u32 {
    10 * 1024
}
fn default_chunk() -> u32 {
    32
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        config.public_url = config.public_url.trim_end_matches('/').to_string();
        let host = config
            .public_url
            .strip_prefix("https://")
            .or_else(|| config.public_url.strip_prefix("http://"))
            .ok_or("public_url は http:// か https:// で始めてください")?;
        // The value is compared with the browser's Origin header, which never has a path.
        if host.is_empty() || host.contains('/') {
            return Err("public_url にパスは付けられません".into());
        }
        if config.chunk_mb == 0 {
            return Err("chunk_mb は1以上にしてください".into());
        }
        Ok(config)
    }

    pub fn is_https(&self) -> bool {
        self.public_url.starts_with("https://")
    }
    pub fn default_quota(&self) -> i64 {
        i64::from(self.default_quota_mb) * MB
    }
    pub fn max_file(&self) -> i64 {
        i64::from(self.max_file_mb) * MB
    }
    pub fn min_free(&self) -> i64 {
        i64::from(self.min_free_mb) * MB
    }
    pub fn chunk(&self) -> i64 {
        i64::from(self.chunk_mb) * MB
    }
}
