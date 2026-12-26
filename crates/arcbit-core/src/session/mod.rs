//! `SessionManager`: Top-level BitTorrent engine orchestrator, incoming TCP listener,
//! DHT/LSD router, persistence manager, and immutable UI snapshot publisher.

pub mod persistence;
pub mod snapshot;

use crate::discovery::{DhtService, LsdService};
use crate::metainfo::{MagnetLink, TorrentMetainfo};
use crate::protocol::Handshake;
use crate::rate::RateLimiter;
use crate::session::persistence::PersistenceStore;
use crate::session::snapshot::{
    AddTorrentOptions, EngineCommand, EngineSnapshot, SessionConfig, TorrentDetailSnapshot,
    TorrentSnapshot,
};
use crate::torrent::{spawn_torrent_actor, TorrentCommand, TorrentHandle, TorrentInit};
use crate::tracker::TrackerClient;
use crate::types::{InfoHash, PeerId, Result};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{interval, timeout};

pub type RepaintCallback = Arc<dyn Fn() + Send + Sync>;

/// Public handle to a running `SessionManager`.
#[derive(Clone)]
pub struct SessionHandle {
    cmd_tx: mpsc::UnboundedSender<EngineCommand>,
    snapshot_rx: watch::Receiver<Arc<EngineSnapshot>>,
    listen_port: u16,
}

impl SessionHandle {
    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn snapshot(&self) -> Arc<EngineSnapshot> {
        self.snapshot_rx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<EngineSnapshot>> {
        self.snapshot_rx.clone()
    }

    pub fn listen_port(&self) -> u16 {
        self.listen_port
    }

    pub async fn shutdown(&self) {
        let _ = self.cmd_tx.send(EngineCommand::Shutdown);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Start a new `SessionManager` with optional custom data directory and UI repaint callback.
pub async fn start_session(
    data_dir: Option<PathBuf>,
    override_config: Option<SessionConfig>,
    repaint: Option<RepaintCallback>,
) -> Result<SessionHandle> {
    let store = match data_dir {
        Some(dir) => PersistenceStore::new(dir),
        None => PersistenceStore::default_os_store(),
    };
    let config = override_config.unwrap_or_else(|| store.load_config());

    // Bind TCP listener on configured host & port (fallback to ephemeral if busy)
    let bind_host = config.bind_host.as_str();
    let listener = match TcpListener::bind((bind_host, config.listen_port)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind((bind_host, 0)).await?,
    };
    let listen_port = listener.local_addr()?.port();

    let (dht, dht_rx) = if config.enable_dht {
        match DhtService::start("0.0.0.0:0", config.enable_dht_bootstrap).await {
            Ok((svc, rx)) => (Some(svc), Some(rx)),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    let (lsd, lsd_rx) = if config.enable_lsd {
        match LsdService::start() {
            Ok((svc, rx)) => (Some(svc), Some(rx)),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let initial_snapshot = Arc::new(EngineSnapshot {
        listen_port,
        config: config.clone(),
        global_dl_limit: config.global_dl_limit,
        global_ul_limit: config.global_ul_limit,
        ..Default::default()
    });
    let (snapshot_tx, snapshot_rx) = watch::channel(initial_snapshot);

    let mut mgr = SessionManager {
        own_peer_id: PeerId::generate(),
        listen_port,
        config: config.clone(),
        store,
        tracker_client: TrackerClient::new(),
        dht,
        lsd,
        global_dl_limit: Arc::new(RateLimiter::new(config.global_dl_limit)),
        global_ul_limit: Arc::new(RateLimiter::new(config.global_ul_limit)),
        torrents: HashMap::new(),
        selected_torrent: None,
        snapshot_tx,
        repaint,
    };

    // Restore persisted torrents from fast-resume state
    mgr.restore_persisted_torrents();

    // Spawn incoming TCP connection acceptor
    let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, addr)) = listener.accept().await else {
                break;
            };
            let tx = incoming_tx.clone();
            tokio::spawn(async move {
                if let Ok(Ok(hs)) = timeout(Duration::from_secs(6), Handshake::read_from(&mut stream)).await {
                    let _ = tx.send((addr, stream, hs));
                }
            });
        }
    });

    tokio::spawn(async move {
        mgr.run(cmd_rx, incoming_rx, dht_rx, lsd_rx).await;
    });

    Ok(SessionHandle {
        cmd_tx,
        snapshot_rx,
        listen_port,
    })
}

struct SessionManager {
    own_peer_id: PeerId,
    listen_port: u16,
    config: SessionConfig,
    store: PersistenceStore,
    tracker_client: TrackerClient,
    dht: Option<DhtService>,
    lsd: Option<LsdService>,
    global_dl_limit: Arc<RateLimiter>,
    global_ul_limit: Arc<RateLimiter>,
    torrents: HashMap<InfoHash, TorrentHandle>,
    selected_torrent: Option<InfoHash>,
    snapshot_tx: watch::Sender<Arc<EngineSnapshot>>,
    repaint: Option<RepaintCallback>,
}

impl SessionManager {
    fn restore_persisted_torrents(&mut self) {
        let resumes = self.store.load_all_resumes();
        for r in resumes {
            if self.torrents.contains_key(&r.info_hash) {
                continue;
            }
            let metainfo = self
                .store
                .load_torrent_bytes(r.info_hash)
                .and_then(|b| TorrentMetainfo::from_torrent_bytes(&b).ok());
            let magnet = r
                .magnet_uri
                .as_deref()
                .and_then(|u| MagnetLink::parse(u).ok());
            if metainfo.is_none() && magnet.is_none() {
                continue;
            }
            let handle = spawn_torrent_actor(TorrentInit {
                info_hash: r.info_hash,
                display_name: r.name,
                metainfo,
                magnet,
                save_dir: r.save_dir,
                start_paused: r.paused,
                order: r.order,
                file_priorities: r.file_priorities,
                resume_bitfield: r.verified_bitfield,
                initial_downloaded: r.downloaded,
                initial_uploaded: r.uploaded,
                dl_limit: r.dl_limit,
                ul_limit: r.ul_limit,
                added_unix: r.added_unix,
                own_peer_id: self.own_peer_id,
                listen_port: self.listen_port,
                max_peers: self.config.max_peers_per_torrent,
                enable_dht: self.config.enable_dht,
                enable_pex: self.config.enable_pex,
                enable_lsd: self.config.enable_lsd,
                tracker_client: self.tracker_client.clone(),
                dht: self.dht.clone(),
                lsd: self.lsd.clone(),
                global_dl_limit: self.global_dl_limit.clone(),
                global_ul_limit: self.global_ul_limit.clone(),
            });
            self.torrents.insert(r.info_hash, handle);
        }
    }

    async fn run(
        &mut self,
        mut cmd_rx: mpsc::UnboundedReceiver<EngineCommand>,
        mut incoming_rx: mpsc::UnboundedReceiver<(SocketAddr, tokio::net::TcpStream, Handshake)>,
        mut dht_rx: Option<mpsc::UnboundedReceiver<(InfoHash, Vec<SocketAddr>)>>,
        mut lsd_rx: Option<mpsc::UnboundedReceiver<(InfoHash, SocketAddr)>>,
    ) {
        // Publish telemetry at 4 Hz (250ms) — super friendly to integrated GPUs!
        let mut telemetry_tick = interval(Duration::from_millis(250));
        let mut persist_tick = interval(Duration::from_secs(15));
        persist_tick.tick().await;

        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        EngineCommand::AddTorrentBytes { bytes, options } => {
                            self.add_torrent_bytes(&bytes, options);
                            self.publish_snapshot().await;
                        }
                        EngineCommand::AddMagnet { uri, options } => {
                            self.add_magnet(&uri, options);
                            self.publish_snapshot().await;
                        }
                        EngineCommand::Pause(ih) => {
                            if let Some(h) = self.torrents.get(&ih) {
                                let _ = h.cmd_tx.send(TorrentCommand::Pause);
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::Resume(ih) => {
                            if let Some(h) = self.torrents.get(&ih) {
                                let _ = h.cmd_tx.send(TorrentCommand::Resume);
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::Remove { info_hash, delete_files } => {
                            if let Some(h) = self.torrents.remove(&info_hash) {
                                let (tx, rx) = oneshot::channel();
                                let _ = h.cmd_tx.send(TorrentCommand::Shutdown { delete_files, reply: tx });
                                let _ = timeout(Duration::from_secs(3), rx).await;
                                self.store.delete_resume(info_hash);
                                if self.selected_torrent == Some(info_hash) {
                                    self.selected_torrent = None;
                                }
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::SetFilePriority { info_hash, file_index, priority } => {
                            if let Some(h) = self.torrents.get(&info_hash) {
                                let _ = h.cmd_tx.send(TorrentCommand::SetFilePriority { file_index, priority });
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::SetAllFilePriorities { info_hash, priority } => {
                            if let Some(h) = self.torrents.get(&info_hash) {
                                let _ = h.cmd_tx.send(TorrentCommand::SetAllFilePriorities(priority));
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::SetDownloadOrder { info_hash, order } => {
                            if let Some(h) = self.torrents.get(&info_hash) {
                                let _ = h.cmd_tx.send(TorrentCommand::SetDownloadOrder(order));
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::SetTorrentLimits { info_hash, dl_limit, ul_limit } => {
                            if let Some(h) = self.torrents.get(&info_hash) {
                                let _ = h.cmd_tx.send(TorrentCommand::SetLimits { dl_limit, ul_limit });
                            }
                            self.publish_snapshot().await;
                        }
                        EngineCommand::SetGlobalLimits { dl_limit, ul_limit } => {
                            self.config.global_dl_limit = dl_limit;
                            self.config.global_ul_limit = ul_limit;
                            self.global_dl_limit.set_limit(dl_limit);
                            self.global_ul_limit.set_limit(ul_limit);
                            let _ = self.store.save_config(&self.config);
                            self.publish_snapshot().await;
                        }
                        EngineCommand::ForceReannounce(ih) => {
                            if let Some(h) = self.torrents.get(&ih) {
                                let _ = h.cmd_tx.send(TorrentCommand::ForceReannounce);
                            }
                        }
                        EngineCommand::ForceRecheck(ih) => {
                            if let Some(h) = self.torrents.get(&ih) {
                                let _ = h.cmd_tx.send(TorrentCommand::ForceRecheck);
                            }
                        }
                        EngineCommand::AddPeers { info_hash, peers } => {
                            if let Some(h) = self.torrents.get(&info_hash) {
                                let _ = h.cmd_tx.send(TorrentCommand::AddPeers(peers));
                            }
                        }
                        EngineCommand::SelectTorrent(ih) => {
                            self.selected_torrent = ih;
                            self.publish_snapshot().await;
                        }
                        EngineCommand::UpdateConfig(cfg) => {
                            self.global_dl_limit.set_limit(cfg.global_dl_limit);
                            self.global_ul_limit.set_limit(cfg.global_ul_limit);
                            self.config = cfg;
                            let _ = self.store.save_config(&self.config);
                            self.publish_snapshot().await;
                        }
                        EngineCommand::Shutdown => {
                            self.persist_all_torrents().await;
                            let _ = self.store.save_config(&self.config);
                            for h in self.torrents.values() {
                                let (tx, rx) = oneshot::channel();
                                let _ = h.cmd_tx.send(TorrentCommand::Shutdown { delete_files: false, reply: tx });
                                let _ = timeout(Duration::from_secs(2), rx).await;
                            }
                            break;
                        }
                    }
                }
                Some((addr, stream, hs)) = incoming_rx.recv() => {
                    if let Some(h) = self.torrents.get(&hs.info_hash) {
                        let _ = h.cmd_tx.send(TorrentCommand::IncomingPeer { addr, stream, handshake: hs });
                    }
                }
                Some((ih, peers)) = async {
                    match dht_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(h) = self.torrents.get(&ih) {
                        let _ = h.cmd_tx.send(TorrentCommand::AddPeers(peers));
                    }
                }
                Some((ih, peer)) = async {
                    match lsd_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(h) = self.torrents.get(&ih) {
                        let _ = h.cmd_tx.send(TorrentCommand::AddPeers(vec![peer]));
                    }
                }
                _ = telemetry_tick.tick() => {
                    self.publish_snapshot().await;
                }
                _ = persist_tick.tick() => {
                    self.persist_all_torrents().await;
                }
            }
        }
    }

    fn add_torrent_bytes(&mut self, bytes: &[u8], options: AddTorrentOptions) {
        let Ok(meta) = TorrentMetainfo::from_torrent_bytes(bytes) else {
            return;
        };
        if self.torrents.contains_key(&meta.info_hash) {
            return;
        }
        let _ = self.store.save_torrent_bytes(meta.info_hash, bytes);
        let ih = meta.info_hash;
        let name = meta.name.clone();
        let handle = spawn_torrent_actor(TorrentInit {
            info_hash: ih,
            display_name: name,
            metainfo: Some(meta),
            magnet: None,
            save_dir: options.save_dir,
            start_paused: options.start_paused,
            order: options.order,
            file_priorities: options.file_priorities,
            resume_bitfield: None,
            initial_downloaded: 0,
            initial_uploaded: 0,
            dl_limit: 0,
            ul_limit: 0,
            added_unix: 0,
            own_peer_id: self.own_peer_id,
            listen_port: self.listen_port,
            max_peers: self.config.max_peers_per_torrent,
            enable_dht: self.config.enable_dht,
            enable_pex: self.config.enable_pex,
            enable_lsd: self.config.enable_lsd,
            tracker_client: self.tracker_client.clone(),
            dht: self.dht.clone(),
            lsd: self.lsd.clone(),
            global_dl_limit: self.global_dl_limit.clone(),
            global_ul_limit: self.global_ul_limit.clone(),
        });
        self.torrents.insert(ih, handle);
        if self.selected_torrent.is_none() {
            self.selected_torrent = Some(ih);
        }
    }

    fn add_magnet(&mut self, uri: &str, options: AddTorrentOptions) {
        let Ok(magnet) = MagnetLink::parse(uri) else {
            return;
        };
        if self.torrents.contains_key(&magnet.info_hash) {
            return;
        }
        let ih = magnet.info_hash;
        let name = magnet
            .display_name
            .clone()
            .unwrap_or_else(|| format!("Magnet {}", ih.short_hex()));
        let handle = spawn_torrent_actor(TorrentInit {
            info_hash: ih,
            display_name: name,
            metainfo: None,
            magnet: Some(magnet),
            save_dir: options.save_dir,
            start_paused: options.start_paused,
            order: options.order,
            file_priorities: options.file_priorities,
            resume_bitfield: None,
            initial_downloaded: 0,
            initial_uploaded: 0,
            dl_limit: 0,
            ul_limit: 0,
            added_unix: 0,
            own_peer_id: self.own_peer_id,
            listen_port: self.listen_port,
            max_peers: self.config.max_peers_per_torrent,
            enable_dht: self.config.enable_dht,
            enable_pex: self.config.enable_pex,
            enable_lsd: self.config.enable_lsd,
            tracker_client: self.tracker_client.clone(),
            dht: self.dht.clone(),
            lsd: self.lsd.clone(),
            global_dl_limit: self.global_dl_limit.clone(),
            global_ul_limit: self.global_ul_limit.clone(),
        });
        self.torrents.insert(ih, handle);
        if self.selected_torrent.is_none() {
            self.selected_torrent = Some(ih);
        }
    }

    async fn publish_snapshot(&self) {
        let mut torrents: Vec<TorrentSnapshot> = Vec::with_capacity(self.torrents.len());
        let mut selected_detail: Option<TorrentDetailSnapshot> = None;

        for (&ih, handle) in &self.torrents {
            let include_detail = self.selected_torrent == Some(ih);
            let (tx, rx) = oneshot::channel();
            if handle
                .cmd_tx
                .send(TorrentCommand::GetSnapshot {
                    include_detail,
                    reply: tx,
                })
                .is_ok()
            {
                if let Ok(Ok((summary, detail))) = timeout(Duration::from_millis(200), rx).await {
                    torrents.push(summary);
                    if detail.is_some() {
                        selected_detail = detail;
                    }
                }
            }
        }

        torrents.sort_by_key(|t| t.added_unix);
        let total_dl_speed: u64 = torrents.iter().map(|t| t.dl_speed).sum();
        let total_ul_speed: u64 = torrents.iter().map(|t| t.ul_speed).sum();
        let total_downloaded: u64 = torrents.iter().map(|t| t.downloaded).sum();
        let total_uploaded: u64 = torrents.iter().map(|t| t.uploaded).sum();
        let total_peers: usize = torrents.iter().map(|t| t.connected_peers).sum();
        let has_active = torrents
            .iter()
            .any(|t| !matches!(t.state, crate::TorrentState::Paused | crate::TorrentState::Error(_)));

        let snap = Arc::new(EngineSnapshot {
            listen_port: self.listen_port,
            dht_nodes: self.dht.as_ref().map(|d| d.node_count()).unwrap_or(0),
            total_dl_speed,
            total_ul_speed,
            total_downloaded,
            total_uploaded,
            total_peers,
            global_dl_limit: self.global_dl_limit.limit(),
            global_ul_limit: self.global_ul_limit.limit(),
            config: self.config.clone(),
            torrents,
            selected_detail,
        });

        let _ = self.snapshot_tx.send(snap);
        // Only wake up the GUI repaint when there is active activity (0 FPS when idle!)
        if has_active {
            if let Some(ref cb) = self.repaint {
                cb();
            }
        }
    }

    async fn persist_all_torrents(&self) {
        for handle in self.torrents.values() {
            let (tx, rx) = oneshot::channel();
            if handle.cmd_tx.send(TorrentCommand::GetResumeState(tx)).is_ok() {
                if let Ok(Ok((resume, raw_torrent))) = timeout(Duration::from_millis(300), rx).await {
                    let _ = self.store.save_resume(&resume);
                    if let Some(raw) = raw_torrent {
                        let _ = self.store.save_torrent_bytes(resume.info_hash, &raw);
                    }
                }
            }
        }
    }
}
