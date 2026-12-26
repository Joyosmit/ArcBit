//! `TorrentActor`: Per-torrent coordinator managing peers, metadata assembly,
//! piece picking, choking/unchoking, trackers, PEX, and telemetry snapshots.

use crate::discovery::{DhtService, LsdService};
use crate::metainfo::{MagnetLink, TorrentMetainfo};
use crate::peer::{spawn_incoming_peer, spawn_outgoing_peer, PeerCommand, PeerContext, PeerEvent};
use crate::piece::{BlockSubmitOutcome, PieceManager};
use crate::protocol::{Bitfield, Handshake, PexMessage, METADATA_PIECE_SIZE};
use crate::rate::{RateLimiter, SpeedMeter};
use crate::session::persistence::TorrentResumeState;
use crate::session::snapshot::{
    FileSnapshot, PeerSnapshot, TorrentDetailSnapshot, TorrentSnapshot, TrackerSnapshot,
};
use crate::storage::DiskManager;
use crate::tracker::{AnnounceRequest, TrackerClient, TrackerEvent};
use crate::types::{DownloadOrder, FilePriority, InfoHash, PeerId, TorrentState};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::interval;

const MAX_PIPELINE_PER_PEER: usize = 32;
const MAX_UNCHOKED_PEERS: usize = 4;

pub enum TorrentCommand {
    Pause,
    Resume,
    SetFilePriority {
        file_index: usize,
        priority: FilePriority,
    },
    SetAllFilePriorities(FilePriority),
    SetDownloadOrder(DownloadOrder),
    SetLimits {
        dl_limit: u64,
        ul_limit: u64,
    },
    ForceReannounce,
    ForceRecheck,
    AddPeers(Vec<SocketAddr>),
    IncomingPeer {
        addr: SocketAddr,
        stream: TcpStream,
        handshake: Handshake,
    },
    GetSnapshot {
        include_detail: bool,
        reply: oneshot::Sender<(TorrentSnapshot, Option<TorrentDetailSnapshot>)>,
    },
    GetResumeState(oneshot::Sender<(TorrentResumeState, Option<Vec<u8>>)>),
    Shutdown {
        delete_files: bool,
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
pub struct TorrentHandle {
    pub info_hash: InfoHash,
    pub cmd_tx: mpsc::UnboundedSender<TorrentCommand>,
}

pub struct TorrentInit {
    pub info_hash: InfoHash,
    pub display_name: String,
    pub metainfo: Option<TorrentMetainfo>,
    pub magnet: Option<MagnetLink>,
    pub save_dir: PathBuf,
    pub start_paused: bool,
    pub order: DownloadOrder,
    pub file_priorities: Vec<FilePriority>,
    pub resume_bitfield: Option<Bitfield>,
    pub initial_downloaded: u64,
    pub initial_uploaded: u64,
    pub dl_limit: u64,
    pub ul_limit: u64,
    pub added_unix: u64,
    pub own_peer_id: PeerId,
    pub listen_port: u16,
    pub max_peers: usize,
    pub enable_dht: bool,
    pub enable_pex: bool,
    pub enable_lsd: bool,
    pub tracker_client: TrackerClient,
    pub dht: Option<DhtService>,
    pub lsd: Option<LsdService>,
    pub global_dl_limit: Arc<RateLimiter>,
    pub global_ul_limit: Arc<RateLimiter>,
}

struct LivePeer {
    cmd_tx: mpsc::UnboundedSender<PeerCommand>,
    client_name: String,
    bitfield: Option<Bitfield>,
    /// Buffered Bitfield/Have messages received before magnet `ut_metadata` resolved.
    pending_bitfield: Option<Vec<u8>>,
    pending_haves: Vec<u32>,
    peer_choking: bool,
    peer_interested: bool,
    am_choking: bool,
    am_interested: bool,
    in_flight: usize,
    supports_ut_metadata: bool,
    supports_ut_pex: bool,
    dl_meter: SpeedMeter,
    ul_meter: SpeedMeter,
}

struct TrackerEntry {
    url: String,
    status: String,
    seeds: u32,
    leechers: u32,
    last_error: Option<String>,
    next_announce: Instant,
}

struct MetadataAssembler {
    total_size: usize,
    num_pieces: usize,
    pieces: HashMap<u32, Vec<u8>>,
    requested: HashSet<u32>,
}

impl MetadataAssembler {
    fn new(total_size: usize) -> Self {
        let num_pieces = total_size.div_ceil(METADATA_PIECE_SIZE);
        Self {
            total_size,
            num_pieces,
            pieces: HashMap::new(),
            requested: HashSet::new(),
        }
    }

    fn next_piece_to_request(&mut self) -> Option<u32> {
        for p in 0..(self.num_pieces as u32) {
            if !self.pieces.contains_key(&p) && !self.requested.contains(&p) {
                self.requested.insert(p);
                return Some(p);
            }
        }
        // Fallback: re-request missing piece
        (0..(self.num_pieces as u32)).find(|p| !self.pieces.contains_key(p))
    }

    fn insert(&mut self, piece: u32, data: Vec<u8>) -> Option<Vec<u8>> {
        if (piece as usize) >= self.num_pieces {
            return None;
        }
        self.pieces.insert(piece, data);
        if self.pieces.len() == self.num_pieces {
            let mut full = Vec::with_capacity(self.total_size);
            for p in 0..(self.num_pieces as u32) {
                if let Some(chunk) = self.pieces.get(&p) {
                    full.extend_from_slice(chunk);
                }
            }
            full.truncate(self.total_size);
            Some(full)
        } else {
            None
        }
    }
}

pub fn spawn_torrent_actor(init: TorrentInit) -> TorrentHandle {
    let info_hash = init.info_hash;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut actor = TorrentActor::new(init);
        actor.run(cmd_rx).await;
    });
    TorrentHandle { info_hash, cmd_tx }
}

struct TorrentActor {
    info_hash: InfoHash,
    name: String,
    state: TorrentState,
    metainfo: Option<TorrentMetainfo>,
    raw_info_arc: Option<Arc<Vec<u8>>>,
    magnet_uri: Option<String>,
    save_dir: PathBuf,
    order: DownloadOrder,
    file_priorities: Vec<FilePriority>,
    piece_mgr: Option<PieceManager>,
    disk: Option<DiskManager>,
    metadata_asm: Option<MetadataAssembler>,

    own_peer_id: PeerId,
    listen_port: u16,
    max_peers: usize,
    enable_dht: bool,
    enable_pex: bool,
    enable_lsd: bool,
    added_unix: u64,
    hash_fails: u32,

    tracker_client: TrackerClient,
    trackers: Vec<TrackerEntry>,
    dht: Option<DhtService>,
    lsd: Option<LsdService>,

    global_dl_limit: Arc<RateLimiter>,
    global_ul_limit: Arc<RateLimiter>,
    torrent_dl_limit: Arc<RateLimiter>,
    torrent_ul_limit: Arc<RateLimiter>,

    dl_meter: SpeedMeter,
    ul_meter: SpeedMeter,

    peers: HashMap<SocketAddr, LivePeer>,
    connecting: HashSet<SocketAddr>,
    known_peers: HashSet<SocketAddr>,
    last_pex_peers: HashSet<SocketAddr>,
    peer_strikes: HashMap<SocketAddr, u8>,
    banned_peers: HashSet<SocketAddr>,

    peer_event_tx: mpsc::UnboundedSender<PeerEvent>,
    peer_event_rx: mpsc::UnboundedReceiver<PeerEvent>,
    tracker_result_tx: mpsc::UnboundedSender<(usize, crate::Result<crate::AnnounceResponse>)>,
    tracker_result_rx: mpsc::UnboundedReceiver<(usize, crate::Result<crate::AnnounceResponse>)>,
    optimistic_tick: u32,
}

impl TorrentActor {
    fn new(init: TorrentInit) -> Self {
        let (peer_event_tx, peer_event_rx) = mpsc::unbounded_channel();
        let (tracker_result_tx, tracker_result_rx) = mpsc::unbounded_channel();

        let mut trackers = Vec::new();
        if let Some(ref meta) = init.metainfo {
            for tier in &meta.announce_tiers {
                for u in tier {
                    trackers.push(TrackerEntry {
                        url: u.clone(),
                        status: "Pending".into(),
                        seeds: 0,
                        leechers: 0,
                        last_error: None,
                        next_announce: Instant::now(),
                    });
                }
            }
        } else if let Some(ref m) = init.magnet {
            for u in &m.trackers {
                trackers.push(TrackerEntry {
                    url: u.clone(),
                    status: "Pending".into(),
                    seeds: 0,
                    leechers: 0,
                    last_error: None,
                    next_announce: Instant::now(),
                });
            }
        }

        let mut known_peers = HashSet::new();
        if let Some(ref m) = init.magnet {
            for &addr in &m.peer_hints {
                known_peers.insert(addr);
            }
        }

        let mut dl_meter = SpeedMeter::new(Duration::from_secs(3));
        dl_meter.set_initial_total(init.initial_downloaded);
        let mut ul_meter = SpeedMeter::new(Duration::from_secs(3));
        ul_meter.set_initial_total(init.initial_uploaded);

        let mut actor = Self {
            info_hash: init.info_hash,
            name: init.display_name,
            state: if init.start_paused {
                TorrentState::Paused
            } else if init.metainfo.is_some() {
                TorrentState::Downloading
            } else {
                TorrentState::FetchingMetadata
            },
            metainfo: None,
            raw_info_arc: None,
            magnet_uri: init.magnet.as_ref().map(|m| {
                let mut u = format!("magnet:?xt=urn:btih:{}", m.info_hash.to_hex());
                if let Some(ref dn) = m.display_name {
                    u.push_str("&dn=");
                    u.push_str(
                        &url::form_urlencoded::byte_serialize(dn.as_bytes()).collect::<String>(),
                    );
                }
                u
            }),
            save_dir: init.save_dir,
            order: init.order,
            file_priorities: init.file_priorities,
            piece_mgr: None,
            disk: None,
            metadata_asm: None,
            own_peer_id: init.own_peer_id,
            listen_port: init.listen_port,
            max_peers: init.max_peers,
            enable_dht: init.enable_dht,
            enable_pex: init.enable_pex,
            enable_lsd: init.enable_lsd,
            added_unix: if init.added_unix > 0 {
                init.added_unix
            } else {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            },
            hash_fails: 0,
            tracker_client: init.tracker_client,
            trackers,
            dht: init.dht,
            lsd: init.lsd,
            global_dl_limit: init.global_dl_limit,
            global_ul_limit: init.global_ul_limit,
            torrent_dl_limit: Arc::new(RateLimiter::new(init.dl_limit)),
            torrent_ul_limit: Arc::new(RateLimiter::new(init.ul_limit)),
            dl_meter,
            ul_meter,
            peers: HashMap::new(),
            connecting: HashSet::new(),
            known_peers,
            last_pex_peers: HashSet::new(),
            peer_strikes: HashMap::new(),
            banned_peers: HashSet::new(),
            peer_event_tx,
            peer_event_rx,
            tracker_result_tx,
            tracker_result_rx,
            optimistic_tick: 0,
        };

        if let Some(meta) = init.metainfo {
            actor.attach_metainfo(meta, init.resume_bitfield);
        }
        actor
    }

    fn is_private(&self) -> bool {
        self.metainfo.as_ref().map(|m| m.private).unwrap_or(false)
    }

    fn attach_metainfo(&mut self, meta: TorrentMetainfo, resume_bf: Option<Bitfield>) {
        self.name = meta.name.clone();
        self.magnet_uri = Some(meta.to_magnet_uri());
        if self.file_priorities.len() != meta.files.len() {
            self.file_priorities = vec![FilePriority::Normal; meta.files.len()];
        }
        let mut pm = PieceManager::new(&meta, &self.file_priorities, self.order);
        if let Some(bf) = resume_bf {
            pm.set_verified_bitfield(bf);
        }
        let disk = DiskManager::new(&meta, self.save_dir.clone(), self.file_priorities.clone());
        let raw_info = Arc::new(meta.raw_info.clone());

        if self.state != TorrentState::Paused {
            self.state = if pm.is_wanted_complete() {
                TorrentState::Seeding
            } else {
                TorrentState::Downloading
            };
        }

        // Notify any already-connected peers (e.g. peers that gave us magnet metadata!)
        let num_pieces = meta.num_pieces();
        let our_bf_bytes = pm.verified_bitfield().as_bytes().to_vec();
        let has_any_piece = pm.verified_bitfield().count_ones() > 0;
        for peer in self.peers.values_mut() {
            let _ = peer.cmd_tx.send(PeerCommand::AttachMetainfo {
                raw_info: raw_info.clone(),
                disk: disk.clone(),
            });
            if has_any_piece {
                let _ = peer
                    .cmd_tx
                    .send(PeerCommand::SendBitfield(our_bf_bytes.clone()));
            }
            // Replay any Bitfield / Have messages received before metadata arrived!
            if let Some(raw_bf) = peer.pending_bitfield.take() {
                if let Some(bf) = Bitfield::from_wire(raw_bf, num_pieces) {
                    peer.bitfield = Some(bf);
                }
            }
            if !peer.pending_haves.is_empty() {
                let bf = peer
                    .bitfield
                    .get_or_insert_with(|| Bitfield::empty(num_pieces));
                for idx in peer.pending_haves.drain(..) {
                    bf.set(idx as usize);
                }
            }
            if let Some(ref pbf) = peer.bitfield {
                pm.add_peer_bitfield(pbf);
                if pm.is_interested_in(pbf) && !peer.am_interested {
                    peer.am_interested = true;
                    let _ = peer.cmd_tx.send(PeerCommand::Interested);
                }
            }
        }

        self.raw_info_arc = Some(raw_info);
        self.piece_mgr = Some(pm);
        self.disk = Some(disk);
        self.metainfo = Some(meta);
        self.metadata_asm = None;
    }

    async fn run(&mut self, mut cmd_rx: mpsc::UnboundedReceiver<TorrentCommand>) {
        // Initial disk verification if we have metainfo but no fast-resume bitfield yet
        if self.metainfo.is_some()
            && self
                .piece_mgr
                .as_ref()
                .map(|pm| pm.verified_bitfield().count_ones() == 0)
                .unwrap_or(false)
        {
            self.run_disk_recheck().await;
        }

        if self.state != TorrentState::Paused {
            self.trigger_trackers(TrackerEvent::Started);
            self.trigger_dht_and_lsd().await;
            self.connect_known_peers();
        }

        let mut main_tick = interval(Duration::from_secs(1));
        let mut choke_tick = interval(Duration::from_secs(10));
        let mut discovery_tick = interval(Duration::from_secs(45));
        let mut pex_tick = interval(Duration::from_secs(60));
        choke_tick.tick().await;
        discovery_tick.tick().await;
        pex_tick.tick().await;

        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        TorrentCommand::Pause => self.pause(),
                        TorrentCommand::Resume => self.resume().await,
                        TorrentCommand::SetFilePriority { file_index, priority } => {
                            if file_index < self.file_priorities.len() {
                                self.file_priorities[file_index] = priority;
                                self.apply_priority_changes();
                            }
                        }
                        TorrentCommand::SetAllFilePriorities(priority) => {
                            self.file_priorities.fill(priority);
                            self.apply_priority_changes();
                        }
                        TorrentCommand::SetDownloadOrder(order) => {
                            self.order = order;
                            if let Some(ref mut pm) = self.piece_mgr {
                                pm.order = order;
                            }
                        }
                        TorrentCommand::SetLimits { dl_limit, ul_limit } => {
                            self.torrent_dl_limit.set_limit(dl_limit);
                            self.torrent_ul_limit.set_limit(ul_limit);
                        }
                        TorrentCommand::ForceReannounce => {
                            for t in &mut self.trackers {
                                t.next_announce = Instant::now();
                            }
                            if self.state != TorrentState::Paused {
                                self.trigger_trackers(TrackerEvent::None);
                                self.trigger_dht_and_lsd().await;
                            }
                        }
                        TorrentCommand::ForceRecheck => {
                            self.run_disk_recheck().await;
                        }
                        TorrentCommand::AddPeers(addrs) => {
                            for a in addrs {
                                self.known_peers.insert(a);
                            }
                            if self.state != TorrentState::Paused {
                                self.connect_known_peers();
                            }
                        }
                        TorrentCommand::IncomingPeer { addr, stream, handshake } => {
                            self.accept_incoming_peer(addr, stream, handshake);
                        }
                        TorrentCommand::GetSnapshot { include_detail, reply } => {
                            let summary = self.build_summary();
                            let detail = if include_detail {
                                Some(self.build_detail())
                            } else {
                                None
                            };
                            let _ = reply.send((summary, detail));
                        }
                        TorrentCommand::GetResumeState(reply) => {
                            let _ = reply.send(self.build_resume_state());
                        }
                        TorrentCommand::Shutdown { delete_files, reply } => {
                            self.disconnect_all_peers();
                            if delete_files {
                                if let Some(ref disk) = self.disk {
                                    let _ = disk.delete_all_files().await;
                                }
                            }
                            let _ = reply.send(());
                            break;
                        }
                    }
                }
                Some(ev) = self.peer_event_rx.recv() => {
                    self.handle_peer_event(ev).await;
                }
                Some((idx, res)) = self.tracker_result_rx.recv() => {
                    self.handle_tracker_result(idx, res);
                }
                _ = main_tick.tick() => {
                    if self.state != TorrentState::Paused {
                        self.trigger_due_trackers();
                        self.connect_known_peers();
                        self.fill_all_peer_pipelines();
                    }
                }
                _ = choke_tick.tick() => {
                    if self.state != TorrentState::Paused {
                        self.rebalance_unchokes();
                    }
                }
                _ = discovery_tick.tick() => {
                    if self.state != TorrentState::Paused {
                        self.trigger_dht_and_lsd().await;
                    }
                }
                _ = pex_tick.tick() => {
                    if self.state != TorrentState::Paused && self.enable_pex && !self.is_private() {
                        self.broadcast_pex();
                    }
                }
            }
        }
    }

    fn pause(&mut self) {
        self.state = TorrentState::Paused;
        self.disconnect_all_peers();
        self.trigger_trackers(TrackerEvent::Stopped);
    }

    async fn resume(&mut self) {
        self.state = match (&self.metainfo, &self.piece_mgr) {
            (None, _) => TorrentState::FetchingMetadata,
            (Some(_), Some(pm)) if pm.is_wanted_complete() => TorrentState::Seeding,
            _ => TorrentState::Downloading,
        };
        for t in &mut self.trackers {
            t.next_announce = Instant::now();
        }
        self.trigger_trackers(TrackerEvent::Started);
        self.trigger_dht_and_lsd().await;
        self.connect_known_peers();
    }

    fn apply_priority_changes(&mut self) {
        if let (Some(ref meta), Some(ref mut pm), Some(ref disk)) =
            (&self.metainfo, &mut self.piece_mgr, &self.disk)
        {
            pm.recompute_priorities(meta, &self.file_priorities);
            disk.update_priorities(self.file_priorities.clone());
            if self.state != TorrentState::Paused {
                self.state = if pm.is_wanted_complete() {
                    TorrentState::Seeding
                } else {
                    TorrentState::Downloading
                };
            }
            // Refresh interest for all peers
            for peer in self.peers.values_mut() {
                if let Some(ref pbf) = peer.bitfield {
                    let want = pm.is_interested_in(pbf);
                    if want && !peer.am_interested {
                        peer.am_interested = true;
                        let _ = peer.cmd_tx.send(PeerCommand::Interested);
                    } else if !want && peer.am_interested {
                        peer.am_interested = false;
                        let _ = peer.cmd_tx.send(PeerCommand::NotInterested);
                    }
                }
            }
            self.fill_all_peer_pipelines();
        }
    }

    async fn run_disk_recheck(&mut self) {
        let Some(ref disk) = self.disk else {
            return;
        };
        let prev_paused = self.state == TorrentState::Paused;
        self.state = TorrentState::Checking { progress: 0 };
        if let Ok(verified) = disk.verify_existing_data(|_| {}).await {
            if let Some(ref mut pm) = self.piece_mgr {
                pm.set_verified_bitfield(verified);
                self.state = if prev_paused {
                    TorrentState::Paused
                } else if pm.is_wanted_complete() {
                    TorrentState::Seeding
                } else {
                    TorrentState::Downloading
                };
            }
        }
    }

    fn disconnect_all_peers(&mut self) {
        for peer in self.peers.values() {
            let _ = peer.cmd_tx.send(PeerCommand::Disconnect);
        }
        self.peers.clear();
        self.connecting.clear();
    }

    fn build_peer_context(&self) -> PeerContext {
        PeerContext {
            info_hash: self.info_hash,
            own_peer_id: self.own_peer_id,
            listen_port: self.listen_port,
            enable_dht: self.enable_dht && !self.is_private(),
            enable_pex: self.enable_pex && !self.is_private(),
            raw_info: self.raw_info_arc.clone(),
            initial_bitfield: self
                .piece_mgr
                .as_ref()
                .map(|pm| pm.verified_bitfield().as_bytes().to_vec()),
            disk: self.disk.clone(),
            global_dl_limit: self.global_dl_limit.clone(),
            global_ul_limit: self.global_ul_limit.clone(),
            torrent_dl_limit: self.torrent_dl_limit.clone(),
            torrent_ul_limit: self.torrent_ul_limit.clone(),
            event_tx: self.peer_event_tx.clone(),
        }
    }

    fn connect_known_peers(&mut self) {
        let mut to_connect = Vec::new();
        for &addr in &self.known_peers {
            if self.peers.len() + self.connecting.len() + to_connect.len() >= self.max_peers {
                break;
            }
            if addr.port() == self.listen_port && addr.ip().is_loopback() {
                continue;
            }
            if !self.peers.contains_key(&addr)
                && !self.connecting.contains(&addr)
                && !self.banned_peers.contains(&addr)
            {
                to_connect.push(addr);
            }
        }
        for addr in to_connect {
            self.connecting.insert(addr);
            spawn_outgoing_peer(addr, self.build_peer_context());
        }
    }

    fn accept_incoming_peer(&mut self, addr: SocketAddr, stream: TcpStream, handshake: Handshake) {
        if self.state == TorrentState::Paused
            || self.peers.len() >= self.max_peers
            || self.peers.contains_key(&addr)
            || self.banned_peers.contains(&addr)
        {
            return;
        }
        self.connecting.insert(addr);
        spawn_incoming_peer(addr, stream, handshake, self.build_peer_context());
    }

    async fn handle_peer_event(&mut self, ev: PeerEvent) {
        match ev {
            PeerEvent::Connected {
                addr,
                client_name,
                cmd_tx,
                ..
            } => {
                self.connecting.remove(&addr);
                self.peers.insert(
                    addr,
                    LivePeer {
                        cmd_tx,
                        client_name,
                        bitfield: None,
                        pending_bitfield: None,
                        pending_haves: Vec::new(),
                        peer_choking: true,
                        peer_interested: false,
                        am_choking: true,
                        am_interested: false,
                        in_flight: 0,
                        supports_ut_metadata: false,
                        supports_ut_pex: false,
                        dl_meter: SpeedMeter::new(Duration::from_secs(3)),
                        ul_meter: SpeedMeter::new(Duration::from_secs(3)),
                    },
                );
            }
            PeerEvent::ExtensionInfo {
                addr,
                client_version,
                metadata_size,
                supports_ut_metadata,
                supports_ut_pex,
            } => {
                if let Some(peer) = self.peers.get_mut(&addr) {
                    if let Some(v) = client_version {
                        peer.client_name = v;
                    }
                    peer.supports_ut_metadata = supports_ut_metadata;
                    peer.supports_ut_pex = supports_ut_pex;
                }
                if self.metainfo.is_none() && supports_ut_metadata {
                    if let Some(sz) = metadata_size {
                        if sz > 0 && sz <= 16 * 1024 * 1024 {
                            let asm = self
                                .metadata_asm
                                .get_or_insert_with(|| MetadataAssembler::new(sz));
                            if let Some(peer) = self.peers.get(&addr) {
                                for _ in 0..4 {
                                    if let Some(piece) = asm.next_piece_to_request() {
                                        let _ = peer
                                            .cmd_tx
                                            .send(PeerCommand::RequestMetadataPiece(piece));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            PeerEvent::MetadataPiece {
                addr,
                piece,
                total_size,
                data,
            } => {
                if self.metainfo.is_some() {
                    return;
                }
                let asm = self
                    .metadata_asm
                    .get_or_insert_with(|| MetadataAssembler::new(total_size.max(data.len())));
                if let Some(full_raw_info) = asm.insert(piece, data) {
                    let tiers: Vec<Vec<String>> = self
                        .trackers
                        .iter()
                        .map(|t| vec![t.url.clone()])
                        .collect();
                    match TorrentMetainfo::from_info_bytes(
                        full_raw_info,
                        Some(self.info_hash),
                        tiers,
                    ) {
                        Ok(meta) => {
                            self.attach_metainfo(meta, None);
                            self.fill_all_peer_pipelines();
                        }
                        Err(_) => {
                            // Hash mismatch on metadata -> reset assembler and retry
                            self.metadata_asm = None;
                        }
                    }
                } else if let Some(next_p) = asm.next_piece_to_request() {
                    if let Some(peer) = self.peers.get(&addr) {
                        let _ = peer.cmd_tx.send(PeerCommand::RequestMetadataPiece(next_p));
                    }
                }
            }
            PeerEvent::Bitfield { addr, raw } => {
                let Some(num_pieces) = self.metainfo.as_ref().map(|m| m.num_pieces()) else {
                    if let Some(peer) = self.peers.get_mut(&addr) {
                        peer.pending_bitfield = Some(raw);
                    }
                    return;
                };
                if let Some(bf) = Bitfield::from_wire(raw, num_pieces) {
                    if let (Some(peer), Some(ref mut pm)) =
                        (self.peers.get_mut(&addr), &mut self.piece_mgr)
                    {
                        if let Some(old) = peer.bitfield.take() {
                            pm.remove_peer_bitfield(&old);
                        }
                        pm.add_peer_bitfield(&bf);
                        let want = pm.is_interested_in(&bf);
                        peer.bitfield = Some(bf);
                        if want && !peer.am_interested {
                            peer.am_interested = true;
                            let _ = peer.cmd_tx.send(PeerCommand::Interested);
                        }
                    }
                    self.fill_peer_pipeline(addr);
                }
            }
            PeerEvent::Have { addr, index } => {
                let Some(num_pieces) = self.metainfo.as_ref().map(|m| m.num_pieces()) else {
                    if let Some(peer) = self.peers.get_mut(&addr) {
                        peer.pending_haves.push(index);
                    }
                    return;
                };
                if let (Some(peer), Some(ref mut pm)) =
                    (self.peers.get_mut(&addr), &mut self.piece_mgr)
                {
                    let bf = peer
                        .bitfield
                        .get_or_insert_with(|| Bitfield::empty(num_pieces));
                    if bf.set(index as usize) {
                        pm.add_peer_have(index as usize);
                    }
                    if pm.is_interested_in(bf) && !peer.am_interested {
                        peer.am_interested = true;
                        let _ = peer.cmd_tx.send(PeerCommand::Interested);
                    }
                }
                self.fill_peer_pipeline(addr);
            }
            PeerEvent::PeerChoked { addr, choked } => {
                if let Some(peer) = self.peers.get_mut(&addr) {
                    peer.peer_choking = choked;
                    if choked {
                        peer.in_flight = 0;
                        if let Some(ref mut pm) = self.piece_mgr {
                            pm.clear_peer_requests(addr);
                        }
                    }
                }
                if !choked {
                    self.fill_peer_pipeline(addr);
                }
            }
            PeerEvent::PeerInterested { addr, interested } => {
                let current_unchoked = self.peers.values().filter(|p| !p.am_choking).count();
                if let Some(peer) = self.peers.get_mut(&addr) {
                    peer.peer_interested = interested;
                    // Immediately unchoke if we have free upload slots (snappy peer startup!)
                    if interested && peer.am_choking && current_unchoked < MAX_UNCHOKED_PEERS {
                        peer.am_choking = false;
                        let _ = peer.cmd_tx.send(PeerCommand::Unchoke);
                    }
                }
            }
            PeerEvent::BlockReceived {
                addr,
                index,
                begin,
                block,
            } => {
                let block_len = block.len() as u64;
                self.dl_meter.record(block_len);
                if let Some(peer) = self.peers.get_mut(&addr) {
                    peer.in_flight = peer.in_flight.saturating_sub(1);
                    peer.dl_meter.record(block_len);
                }
                let outcome = match self.piece_mgr {
                    Some(ref mut pm) => pm.submit_block(addr, index, begin, &block),
                    None => BlockSubmitOutcome::Ignored,
                };
                match outcome {
                    BlockSubmitOutcome::InProgress { cancel_peers } => {
                        self.send_cancels(cancel_peers, index, begin, block.len() as u32);
                    }
                    BlockSubmitOutcome::PieceVerified {
                        index,
                        data,
                        cancel_peers,
                    } => {
                        self.send_cancels(cancel_peers, index, begin, block.len() as u32);
                        if let Some(ref disk) = self.disk {
                            if let Err(e) = disk.write_piece(index, data).await {
                                self.state = TorrentState::Error(format!("Disk write error: {e}"));
                                return;
                            }
                        }
                        // Broadcast Have(index) to all peers
                        for peer in self.peers.values() {
                            let _ = peer.cmd_tx.send(PeerCommand::Have(index));
                        }
                        if self
                            .piece_mgr
                            .as_ref()
                            .map(|pm| pm.is_wanted_complete())
                            .unwrap_or(false)
                        {
                            self.state = TorrentState::Seeding;
                            self.trigger_trackers(TrackerEvent::Completed);
                            for peer in self.peers.values_mut() {
                                if peer.am_interested {
                                    peer.am_interested = false;
                                    let _ = peer.cmd_tx.send(PeerCommand::NotInterested);
                                }
                            }
                        }
                    }
                    BlockSubmitOutcome::HashMismatch {
                        contributors, ..
                    } => {
                        self.hash_fails += 1;
                        if contributors.len() == 1 {
                            let offender = contributors[0];
                            let strikes = self.peer_strikes.entry(offender).or_insert(0);
                            *strikes += 1;
                            if *strikes >= 3 {
                                self.banned_peers.insert(offender);
                                if let Some(p) = self.peers.remove(&offender) {
                                    let _ = p.cmd_tx.send(PeerCommand::Disconnect);
                                }
                            }
                        }
                    }
                    BlockSubmitOutcome::Ignored => {}
                }
                self.fill_peer_pipeline(addr);
            }
            PeerEvent::PexReceived { added, .. } => {
                if self.enable_pex && !self.is_private() {
                    for a in added {
                        self.known_peers.insert(a);
                    }
                    self.connect_known_peers();
                }
            }
            PeerEvent::Uploaded { addr, bytes } => {
                self.ul_meter.record(bytes as u64);
                if let Some(peer) = self.peers.get_mut(&addr) {
                    peer.ul_meter.record(bytes as u64);
                }
            }
            PeerEvent::Disconnected { addr } => {
                self.connecting.remove(&addr);
                if let Some(peer) = self.peers.remove(&addr) {
                    if let Some(ref mut pm) = self.piece_mgr {
                        pm.clear_peer_requests(addr);
                        if let Some(bf) = peer.bitfield {
                            pm.remove_peer_bitfield(&bf);
                        }
                    }
                }
            }
        }
    }

    fn send_cancels(&self, peers: Vec<SocketAddr>, index: u32, begin: u32, length: u32) {
        let block_id = crate::piece::BlockId {
            index,
            begin,
            length,
        };
        for p in peers {
            if let Some(peer) = self.peers.get(&p) {
                let _ = peer.cmd_tx.send(PeerCommand::Cancel(block_id));
            }
        }
    }

    fn fill_all_peer_pipelines(&mut self) {
        let addrs: Vec<SocketAddr> = self.peers.keys().copied().collect();
        for addr in addrs {
            self.fill_peer_pipeline(addr);
        }
    }

    fn fill_peer_pipeline(&mut self, addr: SocketAddr) {
        if self.state != TorrentState::Downloading {
            return;
        }
        let Some(ref mut pm) = self.piece_mgr else {
            return;
        };
        let Some(peer) = self.peers.get_mut(&addr) else {
            return;
        };
        if peer.peer_choking || peer.in_flight >= MAX_PIPELINE_PER_PEER {
            return;
        }
        let Some(ref bf) = peer.bitfield else {
            return;
        };
        let slots = MAX_PIPELINE_PER_PEER - peer.in_flight;
        let blocks = pm.pick_blocks_for_peer(addr, bf, slots);
        for b in blocks {
            if peer.cmd_tx.send(PeerCommand::Request(b)).is_ok() {
                peer.in_flight += 1;
            }
        }
    }

    /// Standard BEP-0003 choking algorithm: top N by DL/UL rate + 1 optimistic unchoke every 30s.
    fn rebalance_unchokes(&mut self) {
        self.optimistic_tick += 1;
        let mut interested: Vec<(SocketAddr, u64)> = self
            .peers
            .iter_mut()
            .filter(|(_, p)| p.peer_interested)
            .map(|(&addr, p)| {
                let score = if self.state == TorrentState::Seeding {
                    p.ul_meter.bytes_per_sec()
                } else {
                    p.dl_meter.bytes_per_sec()
                };
                (addr, score)
            })
            .collect();
        interested.sort_by(|a, b| b.1.cmp(&a.1));

        let mut unchoke_set: HashSet<SocketAddr> = interested
            .iter()
            .take(MAX_UNCHOKED_PEERS)
            .map(|(a, _)| *a)
            .collect();

        // Optimistic unchoke from remaining interested peers
        if interested.len() > MAX_UNCHOKED_PEERS && self.optimistic_tick.is_multiple_of(3) {
            let idx = (self.optimistic_tick as usize) % (interested.len() - MAX_UNCHOKED_PEERS);
            unchoke_set.insert(interested[MAX_UNCHOKED_PEERS + idx].0);
        }

        for (&addr, peer) in &mut self.peers {
            let should_unchoke = unchoke_set.contains(&addr);
            if should_unchoke && peer.am_choking {
                peer.am_choking = false;
                let _ = peer.cmd_tx.send(PeerCommand::Unchoke);
            } else if !should_unchoke && !peer.am_choking {
                peer.am_choking = true;
                let _ = peer.cmd_tx.send(PeerCommand::Choke);
            }
        }
    }

    fn broadcast_pex(&mut self) {
        let current: HashSet<SocketAddr> = self.peers.keys().copied().collect();
        let added: Vec<SocketAddr> = current
            .difference(&self.last_pex_peers)
            .take(50)
            .copied()
            .collect();
        let dropped: Vec<SocketAddr> = self
            .last_pex_peers
            .difference(&current)
            .take(50)
            .copied()
            .collect();
        if added.is_empty() && dropped.is_empty() {
            return;
        }
        self.last_pex_peers = current;
        let msg = PexMessage { added, dropped };
        for peer in self.peers.values() {
            if peer.supports_ut_pex {
                let _ = peer.cmd_tx.send(PeerCommand::SendPex(msg.clone()));
            }
        }
    }

    fn trigger_due_trackers(&mut self) {
        let now = Instant::now();
        let due: Vec<usize> = self
            .trackers
            .iter()
            .enumerate()
            .filter(|(_, t)| now >= t.next_announce)
            .map(|(i, _)| i)
            .collect();
        for idx in due {
            self.announce_tracker(idx, TrackerEvent::None);
        }
    }

    fn trigger_trackers(&mut self, event: TrackerEvent) {
        for idx in 0..self.trackers.len() {
            self.announce_tracker(idx, event);
        }
    }

    fn announce_tracker(&mut self, idx: usize, event: TrackerEvent) {
        let Some(t) = self.trackers.get_mut(idx) else {
            return;
        };
        t.status = "Updating...".into();
        t.next_announce = Instant::now() + Duration::from_secs(60);
        let url = t.url.clone();

        let (done, total) = self
            .piece_mgr
            .as_ref()
            .map(|pm| pm.wanted_bytes_done())
            .unwrap_or((0, 1));
        let req = AnnounceRequest {
            info_hash: self.info_hash,
            peer_id: self.own_peer_id,
            port: self.listen_port,
            uploaded: self.ul_meter.total(),
            downloaded: self.dl_meter.total(),
            left: total.saturating_sub(done),
            event,
            numwant: 80,
            key: 0xAB01_0001,
        };
        let client = self.tracker_client.clone();
        let tx = self.tracker_result_tx.clone();
        tokio::spawn(async move {
            let res = client.announce(&url, &req).await;
            let _ = tx.send((idx, res));
        });
    }

    fn handle_tracker_result(
        &mut self,
        idx: usize,
        res: crate::Result<crate::AnnounceResponse>,
    ) {
        let Some(t) = self.trackers.get_mut(idx) else {
            return;
        };
        match res {
            Ok(resp) => {
                t.status = "Working".into();
                t.seeds = resp.seeders;
                t.leechers = resp.leechers;
                t.last_error = None;
                t.next_announce = Instant::now() + Duration::from_secs(u64::from(resp.interval));
                for p in resp.peers {
                    self.known_peers.insert(p);
                }
                if self.state != TorrentState::Paused {
                    self.connect_known_peers();
                }
            }
            Err(e) => {
                t.status = "Error".into();
                t.last_error = Some(e.to_string());
                t.next_announce = Instant::now() + Duration::from_secs(120);
            }
        }
    }

    async fn trigger_dht_and_lsd(&self) {
        if self.is_private() {
            return;
        }
        if self.enable_dht {
            if let Some(ref dht) = self.dht {
                dht.lookup_peers(self.info_hash, self.listen_port).await;
            }
        }
        if self.enable_lsd {
            if let Some(ref lsd) = self.lsd {
                lsd.announce(self.info_hash, self.listen_port).await;
            }
        }
    }

    fn build_summary(&mut self) -> TorrentSnapshot {
        let total_size = self.metainfo.as_ref().map(|m| m.total_length).unwrap_or(0);
        let (wanted_done, wanted_size) = self
            .piece_mgr
            .as_ref()
            .map(|pm| pm.wanted_bytes_done())
            .unwrap_or((0, 0));
        let progress = if wanted_size > 0 {
            (wanted_done as f32 / wanted_size as f32).clamp(0.0, 1.0)
        } else if self.state == TorrentState::Seeding {
            1.0
        } else {
            0.0
        };
        let dl_speed = self.dl_meter.bytes_per_sec();
        let ul_speed = self.ul_meter.bytes_per_sec();
        let remaining = wanted_size.saturating_sub(wanted_done);
        let eta_secs = if remaining == 0 {
            Some(0)
        } else if dl_speed > 0 {
            Some(remaining / dl_speed)
        } else {
            None
        };
        let downloaded = self.dl_meter.total();
        let uploaded = self.ul_meter.total();
        let ratio = if downloaded > 0 {
            uploaded as f32 / downloaded as f32
        } else if wanted_done > 0 {
            uploaded as f32 / wanted_done as f32
        } else {
            0.0
        };
        let connected_seeds = self
            .peers
            .values()
            .filter(|p| p.bitfield.as_ref().map(|b| b.is_complete()).unwrap_or(false))
            .count();
        let tracker_seeds = self.trackers.iter().map(|t| t.seeds).max().unwrap_or(0);
        let tracker_leechers = self.trackers.iter().map(|t| t.leechers).max().unwrap_or(0);

        TorrentSnapshot {
            info_hash: self.info_hash,
            name: self.name.clone(),
            state: self.state.clone(),
            total_size,
            wanted_size,
            wanted_done,
            progress,
            dl_speed,
            ul_speed,
            downloaded,
            uploaded,
            ratio,
            eta_secs,
            connected_peers: self.peers.len(),
            connected_seeds,
            tracker_seeds,
            tracker_leechers,
            order: self.order,
            private: self.is_private(),
            added_unix: self.added_unix,
            save_dir: self.save_dir.clone(),
            dl_limit: self.torrent_dl_limit.limit(),
            ul_limit: self.torrent_ul_limit.limit(),
        }
    }

    fn build_detail(&mut self) -> TorrentDetailSnapshot {
        let files = match (&self.metainfo, &self.piece_mgr, &self.disk) {
            (Some(meta), Some(pm), Some(disk)) => {
                let done_per_file = disk.file_verified_bytes(pm.verified_bitfield());
                meta.files
                    .iter()
                    .enumerate()
                    .map(|(idx, f)| {
                        let done = done_per_file.get(idx).copied().unwrap_or(0);
                        let prog = if f.length > 0 {
                            (done as f32 / f.length as f32).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        FileSnapshot {
                            index: idx,
                            path: f.path.to_string_lossy().replace('\\', "/"),
                            length: f.length,
                            done,
                            progress: prog,
                            priority: self
                                .file_priorities
                                .get(idx)
                                .copied()
                                .unwrap_or(FilePriority::Normal),
                        }
                    })
                    .collect()
            }
            _ => Vec::new(),
        };

        let peers: Vec<PeerSnapshot> = self
            .peers
            .iter_mut()
            .map(|(addr, p)| {
                let mut flags = String::new();
                if p.am_interested {
                    flags.push(if p.peer_choking { 'd' } else { 'D' });
                }
                if p.peer_interested {
                    flags.push(if p.am_choking { 'u' } else { 'U' });
                }
                if p.supports_ut_pex {
                    flags.push('P');
                }
                if p.supports_ut_metadata {
                    flags.push('E');
                }
                let prog = p
                    .bitfield
                    .as_ref()
                    .map(|bf| {
                        if bf.is_empty() {
                            0.0
                        } else {
                            bf.count_ones() as f32 / bf.len() as f32
                        }
                    })
                    .unwrap_or(0.0);
                PeerSnapshot {
                    addr: addr.to_string(),
                    client: p.client_name.clone(),
                    flags,
                    progress: prog,
                    dl_speed: p.dl_meter.bytes_per_sec(),
                    ul_speed: p.ul_meter.bytes_per_sec(),
                    downloaded: p.dl_meter.total(),
                    uploaded: p.ul_meter.total(),
                }
            })
            .collect();

        let trackers = self
            .trackers
            .iter()
            .map(|t| TrackerSnapshot {
                url: t.url.clone(),
                status: t.status.clone(),
                seeds: t.seeds,
                leechers: t.leechers,
                last_error: t.last_error.clone(),
            })
            .collect();

        TorrentDetailSnapshot {
            info_hash: self.info_hash,
            magnet_uri: self
                .magnet_uri
                .clone()
                .unwrap_or_else(|| format!("magnet:?xt=urn:btih:{}", self.info_hash.to_hex())),
            comment: self.metainfo.as_ref().and_then(|m| m.comment.clone()),
            created_by: self.metainfo.as_ref().and_then(|m| m.created_by.clone()),
            piece_length: self.metainfo.as_ref().map(|m| m.piece_length).unwrap_or(0),
            num_pieces: self.metainfo.as_ref().map(|m| m.num_pieces()).unwrap_or(0),
            verified_pieces: self
                .piece_mgr
                .as_ref()
                .map(|pm| pm.verified_bitfield().count_ones())
                .unwrap_or(0),
            hash_fails: self.hash_fails,
            piece_states: self
                .piece_mgr
                .as_ref()
                .map(|pm| pm.piece_visual_states())
                .unwrap_or_default(),
            availability: self
                .piece_mgr
                .as_ref()
                .map(|pm| pm.availability().to_vec())
                .unwrap_or_default(),
            files,
            peers,
            trackers,
        }
    }

    fn build_resume_state(&self) -> (TorrentResumeState, Option<Vec<u8>>) {
        let resume = TorrentResumeState {
            info_hash: self.info_hash,
            name: self.name.clone(),
            save_dir: self.save_dir.clone(),
            paused: self.state == TorrentState::Paused,
            order: self.order,
            file_priorities: self.file_priorities.clone(),
            verified_bitfield: self
                .piece_mgr
                .as_ref()
                .map(|pm| pm.verified_bitfield().clone()),
            downloaded: self.dl_meter.total(),
            uploaded: self.ul_meter.total(),
            dl_limit: self.torrent_dl_limit.limit(),
            ul_limit: self.torrent_ul_limit.limit(),
            added_unix: self.added_unix,
            trackers: self.trackers.iter().map(|t| t.url.clone()).collect(),
            magnet_uri: self.magnet_uri.clone(),
        };
        let raw_torrent = self.metainfo.as_ref().map(|m| m.to_torrent_bytes());
        (resume, raw_torrent)
    }
}
