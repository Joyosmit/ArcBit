//! `arcbit-core`: Pure-Rust BitTorrent protocol & session engine.

pub mod discovery;
pub mod metainfo;
pub mod peer;
pub mod piece;
pub mod protocol;
pub mod rate;
pub mod session;
pub mod storage;
pub mod torrent;
pub mod tracker;
pub mod types;

pub use discovery::{DhtNode, DhtService, LsdService, NodeId, RoutingTable};
pub use metainfo::{build_torrent_from_path, FileEntry, MagnetLink, TorrentMetainfo};
pub use piece::{BlockId, BlockSubmitOutcome, PieceManager, PieceVisualState};
pub use protocol::{
    Bitfield, ExtensionHandshake, Handshake, MetadataMessage, PeerMessage, PexMessage, BLOCK_SIZE,
};
pub use rate::{RateLimiter, SpeedMeter};
pub use session::persistence::{PersistenceStore, TorrentResumeState};
pub use session::snapshot::{
    AddTorrentOptions, EngineCommand, EngineSnapshot, FileSnapshot, PeerSnapshot, SessionConfig,
    TorrentDetailSnapshot, TorrentSnapshot, TrackerSnapshot,
};
pub use session::{start_session, RepaintCallback, SessionHandle};
pub use storage::DiskManager;
pub use tracker::{AnnounceRequest, AnnounceResponse, TrackerClient, TrackerEvent};
pub use types::{
    ArcBitError, DownloadOrder, FilePriority, InfoHash, PeerId, Result, TorrentState,
};
