//! `arcbit-core`: Pure-Rust BitTorrent protocol & session engine.

pub mod metainfo;
pub mod piece;
pub mod protocol;
pub mod rate;
pub mod storage;
pub mod tracker;
pub mod types;

pub use metainfo::{build_torrent_from_path, FileEntry, MagnetLink, TorrentMetainfo};
pub use piece::{BlockId, BlockSubmitOutcome, PieceManager, PieceVisualState};
pub use protocol::{
    Bitfield, ExtensionHandshake, Handshake, MetadataMessage, PeerMessage, PexMessage, BLOCK_SIZE,
};
pub use rate::{RateLimiter, SpeedMeter};
pub use storage::DiskManager;
pub use tracker::{AnnounceRequest, AnnounceResponse, TrackerClient, TrackerEvent};
pub use types::{
    ArcBitError, DownloadOrder, FilePriority, InfoHash, PeerId, Result, TorrentState,
};
