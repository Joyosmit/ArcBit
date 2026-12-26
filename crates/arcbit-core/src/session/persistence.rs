//! Fast-resume state and configuration persistence (`config.json` & `state/<info_hash>.json`).

use crate::protocol::Bitfield;
use crate::session::snapshot::SessionConfig;
use crate::types::{DownloadOrder, FilePriority, InfoHash, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Persisted fast-resume record for a single torrent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentResumeState {
    pub info_hash: InfoHash,
    pub name: String,
    pub save_dir: PathBuf,
    pub paused: bool,
    pub order: DownloadOrder,
    pub file_priorities: Vec<FilePriority>,
    pub verified_bitfield: Option<Bitfield>,
    pub downloaded: u64,
    pub uploaded: u64,
    pub dl_limit: u64,
    pub ul_limit: u64,
    pub added_unix: u64,
    pub trackers: Vec<String>,
    pub magnet_uri: Option<String>,
}

pub struct PersistenceStore {
    root_dir: PathBuf,
}

impl PersistenceStore {
    pub fn default_os_store() -> Self {
        let root = directories::ProjectDirs::from("com", "ArcBit", "ArcBit")
            .map(|p| p.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".arcbit_data"));
        Self::new(root)
    }

    pub fn new(root_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(root_dir.join("state"));
        Self { root_dir }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn load_config(&self) -> SessionConfig {
        let path = self.root_dir.join("config.json");
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, cfg: &SessionConfig) -> Result<()> {
        fs::create_dir_all(&self.root_dir)?;
        let path = self.root_dir.join("config.json");
        let json = serde_json::to_string_pretty(cfg)
            .map_err(|e| crate::types::ArcBitError::Storage(e.to_string()))?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn save_torrent_bytes(&self, info_hash: InfoHash, raw_torrent: &[u8]) -> Result<()> {
        let state_dir = self.root_dir.join("state");
        fs::create_dir_all(&state_dir)?;
        fs::write(state_dir.join(format!("{}.torrent", info_hash.to_hex())), raw_torrent)?;
        Ok(())
    }

    pub fn load_torrent_bytes(&self, info_hash: InfoHash) -> Option<Vec<u8>> {
        let path = self
            .root_dir
            .join("state")
            .join(format!("{}.torrent", info_hash.to_hex()));
        fs::read(path).ok()
    }

    pub fn save_resume(&self, resume: &TorrentResumeState) -> Result<()> {
        let state_dir = self.root_dir.join("state");
        fs::create_dir_all(&state_dir)?;
        let path = state_dir.join(format!("{}.json", resume.info_hash.to_hex()));
        let json = serde_json::to_string_pretty(resume)
            .map_err(|e| crate::types::ArcBitError::Storage(e.to_string()))?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn load_all_resumes(&self) -> Vec<TorrentResumeState> {
        let state_dir = self.root_dir.join("state");
        let Ok(entries) = fs::read_dir(state_dir) else {
            return Vec::new();
        };
        let mut list = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(text) = fs::read_to_string(&path) {
                    if let Ok(state) = serde_json::from_str::<TorrentResumeState>(&text) {
                        list.push(state);
                    }
                }
            }
        }
        list.sort_by_key(|r| r.added_unix);
        list
    }

    pub fn delete_resume(&self, info_hash: InfoHash) {
        let state_dir = self.root_dir.join("state");
        let _ = fs::remove_file(state_dir.join(format!("{}.json", info_hash.to_hex())));
        let _ = fs::remove_file(state_dir.join(format!("{}.torrent", info_hash.to_hex())));
    }
}
