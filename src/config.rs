//! Runtime configuration from the environment and an optional `KEY=VALUE` env file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct Config {
    /// Base directory: holds `site` symlink, `releases/`, lock file.
    pub root: PathBuf,
    pub db: PathBuf,
    /// Static assets copied into every release (favicon, Vite build, manifest…).
    pub public: PathBuf,
    pub telegram_token: Option<String>,
    pub telegram_chat: Option<String>,
}

pub fn parse_env_file(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(v);
            m.insert(k.trim().to_string(), v.to_string());
        }
    }
    m
}

impl Config {
    /// Process environment wins over the env file (`--config` or `$F1GEN_CONFIG`).
    pub fn load(file: Option<&Path>) -> Result<Self> {
        let file = file
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("F1GEN_CONFIG").map(PathBuf::from));
        let from_file = match &file {
            Some(f) => parse_env_file(
                &std::fs::read_to_string(f).with_context(|| format!("read {}", f.display()))?,
            ),
            None => HashMap::new(),
        };
        let get = |k: &str| {
            std::env::var(k)
                .ok()
                .or_else(|| from_file.get(k).cloned())
                .filter(|v| !v.is_empty())
        };
        let root = PathBuf::from(get("F1_ROOT").unwrap_or_else(|| ".".into()));
        Ok(Self {
            db: get("F1_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("data/f1.sqlite")),
            public: get("F1_PUBLIC")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("public")),
            telegram_token: get("TELEGRAM_BOT_TOKEN"),
            telegram_chat: get("TELEGRAM_CHAT_ID"),
            root,
        })
    }
}
