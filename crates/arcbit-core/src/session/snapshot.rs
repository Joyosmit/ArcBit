//! Immutable UI telemetry snapshots, session configuration, and engine commands.

use crate::piece::PieceVisualState;
use crate::types::{DownloadOrder, FilePriority, InfoHash, TorrentState};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn default_bind_host() -> String {
    "0.0.0.0".to_string()
}

/// Global ArcBit settings persisted to `config.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub default_save_dir: PathBuf,
    #[serde(default = "default_bind_host")]
    pub bind_host: String,
    pub listen_port: u16,
    /// Global download limit in bytes/sec (`0` = unlimited).
    pub global_dl_limit: u64,
    /// Global upload limit in bytes/sec (`0` = unlimited).
    pub global_ul_limit: u64,
    pub max_peers_per_torrent: usize,
    pub enable_dht: bool,
    pub enable_dht_bootstrap: bool,
    pub enable_pex: bool,
    pub enable_lsd: bool,
    pub dark_mode: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        let dl_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(PathBuf::from))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        Self {
            default_save_dir: dl_dir,
            bind_host: default_bind_host(),
            listen_port: 6881,
            global_dl_limit: 0,
            global_ul_limit: 0,
            max_peers_per_torrent: 80,
            enable_dht: true,
            enable_dht_bootstrap: true,
            enable_pex: true,
            enable_lsd: true,
            dark_mode: true,
        }
    }
}

/// Options when adding a new `.torrent` or magnet link.
#[derive(Debug, Clone)]
pub struct AddTorrentOptions {
    pub save_dir: PathBuf,
    pub start_paused: bool,
    pub order: DownloadOrder,
    pub file_priorities: Vec<FilePriority>,
}

/// Commands dispatched from UI / API to `SessionManager`.
#[derive(Debug)]
pub enum EngineCommand {
    AddTorrentBytes {
        bytes: Vec<u8>,
        options: AddTorrentOptions,
    },
    AddMagnet {
        uri: String,
        options: AddTorrentOptions,
    },
    Pause(InfoHash),
    Resume(InfoHash),
    Remove {
        info_hash: InfoHash,
        delete_files: bool,
    },
    SetFilePriority {
        info_hash: InfoHash,
        file_index: usize,
        priority: FilePriority,
    },
    SetAllFilePriorities {
        info_hash: InfoHash,
        priority: FilePriority,
    },
    SetDownloadOrder {
        info_hash: InfoHash,
        order: DownloadOrder,
    },
    SetTorrentLimits {
        info_hash: InfoHash,
        dl_limit: u64,
        ul_limit: u64,
    },
    SetGlobalLimits {
        dl_limit: u64,
        ul_limit: u64,
    },
    ForceReannounce(InfoHash),
    ForceRecheck(InfoHash),
    AddPeers {
        info_hash: InfoHash,
        peers: Vec<std::net::SocketAddr>,
    },
    SelectTorrent(Option<InfoHash>),
    UpdateConfig(SessionConfig),
    Shutdown,
}

/// Top-level immutable telemetry snapshot published to the UI at ~4 Hz.
#[derive(Debug, Clone, Default)]
pub struct EngineSnapshot {
    pub listen_port: u16,
    pub dht_nodes: usize,
    pub total_dl_speed: u64,
    pub total_ul_speed: u64,
    pub total_downloaded: u64,
    pub total_uploaded: u64,
    pub total_peers: usize,
    pub global_dl_limit: u64,
    pub global_ul_limit: u64,
    pub config: SessionConfig,
    pub torrents: Vec<TorrentSnapshot>,
    pub selected_detail: Option<TorrentDetailSnapshot>,
}

/// Lightweight summary row for the torrent table.
#[derive(Debug, Clone)]
pub struct TorrentSnapshot {
    pub info_hash: InfoHash,
    pub name: String,
    pub state: TorrentState,
    pub total_size: u64,
    pub wanted_size: u64,
    pub wanted_done: u64,
    pub progress: f32,
    pub dl_speed: u64,
    pub ul_speed: u64,
    pub downloaded: u64,
    pub uploaded: u64,
    pub ratio: f32,
    pub eta_secs: Option<u64>,
    pub connected_peers: usize,
    pub connected_seeds: usize,
    pub tracker_seeds: u32,
    pub tracker_leechers: u32,
    pub order: DownloadOrder,
    pub private: bool,
    pub added_unix: u64,
    pub save_dir: PathBuf,
    pub dl_limit: u64,
    pub ul_limit: u64,
}

/// Rich detail snapshot for the currently selected torrent's bottom inspector.
#[derive(Debug, Clone)]
pub struct TorrentDetailSnapshot {
    pub info_hash: InfoHash,
    pub magnet_uri: String,
    pub comment: Option<String>,
    pub created_by: Option<String>,
    pub piece_length: u32,
    pub num_pieces: usize,
    pub verified_pieces: usize,
    pub hash_fails: u32,
    pub piece_states: Vec<PieceVisualState>,
    pub availability: Vec<u16>,
    pub files: Vec<FileSnapshot>,
    pub peers: Vec<PeerSnapshot>,
    pub trackers: Vec<TrackerSnapshot>,
}

#[derive(Debug, Clone)]
pub struct FileSnapshot {
    pub index: usize,
    pub path: String,
    pub length: u64,
    pub done: u64,
    pub progress: f32,
    pub priority: FilePriority,
}

#[derive(Debug, Clone)]
pub struct PeerSnapshot {
    pub addr: String,
    pub client: String,
    pub flags: String,
    pub progress: f32,
    pub dl_speed: u64,
    pub ul_speed: u64,
    pub downloaded: u64,
    pub uploaded: u64,
}

#[derive(Debug, Clone)]
pub struct TrackerSnapshot {
    pub url: String,
    pub status: String,
    pub seeds: u32,
    pub leechers: u32,
    pub last_error: Option<String>,
}
