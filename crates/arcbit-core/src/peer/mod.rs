//! Per-peer async TCP task handling BEP-0003 wire protocol, BEP-0010 extensions,
//! BEP-0009 `ut_metadata`, BEP-0011 `ut_pex`, pipelined downloads, and rate-limited seeding.

use crate::piece::BlockId;
use crate::protocol::{
    ExtensionHandshake, Handshake, MetadataMessage, PeerMessage, PexMessage, LOCAL_EXT_UT_METADATA,
    LOCAL_EXT_UT_PEX, METADATA_PIECE_SIZE,
};
use crate::rate::RateLimiter;
use crate::storage::DiskManager;
use crate::types::{InfoHash, PeerId};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{interval, timeout};

/// Commands sent from `TorrentActor` to a live `PeerTask`.
#[derive(Debug)]
pub enum PeerCommand {
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    Have(u32),
    SendBitfield(Vec<u8>),
    Request(BlockId),
    Cancel(BlockId),
    RequestMetadataPiece(u32),
    SendPex(PexMessage),
    /// Update metadata bytes & disk manager once magnet metadata finishes resolving.
    AttachMetainfo {
        raw_info: Arc<Vec<u8>>,
        disk: DiskManager,
    },
    Disconnect,
}

/// Events sent from `PeerTask` back to `TorrentActor`.
#[derive(Debug)]
pub enum PeerEvent {
    Connected {
        addr: SocketAddr,
        peer_id: PeerId,
        client_name: String,
        supports_extensions: bool,
        cmd_tx: mpsc::UnboundedSender<PeerCommand>,
    },
    ExtensionInfo {
        addr: SocketAddr,
        client_version: Option<String>,
        metadata_size: Option<usize>,
        supports_ut_metadata: bool,
        supports_ut_pex: bool,
    },
    Bitfield {
        addr: SocketAddr,
        raw: Vec<u8>,
    },
    Have {
        addr: SocketAddr,
        index: u32,
    },
    PeerChoked {
        addr: SocketAddr,
        choked: bool,
    },
    PeerInterested {
        addr: SocketAddr,
        interested: bool,
    },
    BlockReceived {
        addr: SocketAddr,
        index: u32,
        begin: u32,
        block: Vec<u8>,
    },
    MetadataPiece {
        addr: SocketAddr,
        piece: u32,
        total_size: usize,
        data: Vec<u8>,
    },
    PexReceived {
        addr: SocketAddr,
        added: Vec<SocketAddr>,
    },
    Uploaded {
        addr: SocketAddr,
        bytes: usize,
    },
    Disconnected {
        addr: SocketAddr,
    },
}

pub struct PeerContext {
    pub info_hash: InfoHash,
    pub own_peer_id: PeerId,
    pub listen_port: u16,
    pub enable_dht: bool,
    pub enable_pex: bool,
    pub raw_info: Option<Arc<Vec<u8>>>,
    pub initial_bitfield: Option<Vec<u8>>,
    pub disk: Option<DiskManager>,
    pub global_dl_limit: Arc<RateLimiter>,
    pub global_ul_limit: Arc<RateLimiter>,
    pub torrent_dl_limit: Arc<RateLimiter>,
    pub torrent_ul_limit: Arc<RateLimiter>,
    pub event_tx: mpsc::UnboundedSender<PeerEvent>,
}

/// Spawn an outgoing TCP peer connection task.
pub fn spawn_outgoing_peer(addr: SocketAddr, ctx: PeerContext) {
    tokio::spawn(async move {
        let Ok(Ok(mut stream)) = timeout(Duration::from_secs(8), TcpStream::connect(addr)).await
        else {
            let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
            return;
        };
        let _ = stream.set_nodelay(true);

        let our_hs = Handshake::new(ctx.info_hash, ctx.own_peer_id, ctx.enable_dht);
        if our_hs.write_to(&mut stream).await.is_err() {
            let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
            return;
        }
        let Ok(Ok(peer_hs)) = timeout(Duration::from_secs(8), Handshake::read_from(&mut stream)).await
        else {
            let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
            return;
        };
        if peer_hs.info_hash != ctx.info_hash || peer_hs.peer_id == ctx.own_peer_id {
            let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
            return;
        }
        run_peer_loop(addr, stream, peer_hs, ctx).await;
    });
}

/// Spawn an incoming TCP peer task (handshake already read by `SessionManager`).
pub fn spawn_incoming_peer(
    addr: SocketAddr,
    mut stream: TcpStream,
    peer_hs: Handshake,
    ctx: PeerContext,
) {
    tokio::spawn(async move {
        let _ = stream.set_nodelay(true);
        let our_hs = Handshake::new(ctx.info_hash, ctx.own_peer_id, ctx.enable_dht);
        if our_hs.write_to(&mut stream).await.is_err() {
            let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
            return;
        }
        run_peer_loop(addr, stream, peer_hs, ctx).await;
    });
}

async fn run_peer_loop(
    addr: SocketAddr,
    stream: TcpStream,
    peer_hs: Handshake,
    mut ctx: PeerContext,
) {
    let (mut reader, mut writer) = stream.into_split();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PeerCommand>();

    let _ = ctx.event_tx.send(PeerEvent::Connected {
        addr,
        peer_id: peer_hs.peer_id,
        client_name: peer_hs.peer_id.client_name(),
        supports_extensions: peer_hs.supports_extensions(),
        cmd_tx: cmd_tx.clone(),
    });

    // Send BEP-0010 Extended Handshake if peer supports it
    if peer_hs.supports_extensions() {
        let ext_hs = ExtensionHandshake::for_arcbit(
            ctx.listen_port,
            ctx.raw_info.as_ref().map(|r| r.len()),
            ctx.enable_pex,
        );
        let msg = PeerMessage::Extended {
            ext_id: 0,
            payload: ext_hs.encode(),
        };
        if msg.write_to(&mut writer).await.is_err() {
            let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
            return;
        }
    }

    // Send our Bitfield if we have any verified pieces
    if let Some(bf) = ctx.initial_bitfield.take() {
        if bf.iter().any(|&b| b != 0) {
            if PeerMessage::Bitfield(bf).write_to(&mut writer).await.is_err() {
                let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
                return;
            }
        }
    }
    let _ = writer.flush().await;

    let mut remote_ut_metadata: Option<u8> = None;
    let mut remote_ut_pex: Option<u8> = None;
    let mut am_choking = true;
    let mut keepalive_tick = interval(Duration::from_secs(90));
    keepalive_tick.tick().await;

    loop {
        tokio::select! {
            read_res = timeout(Duration::from_secs(150), PeerMessage::read_from(&mut reader)) => {
                let Ok(Ok(msg)) = read_res else {
                    break;
                };
                match msg {
                    PeerMessage::KeepAlive => {}
                    PeerMessage::Choke => {
                        let _ = ctx.event_tx.send(PeerEvent::PeerChoked { addr, choked: true });
                    }
                    PeerMessage::Unchoke => {
                        let _ = ctx.event_tx.send(PeerEvent::PeerChoked { addr, choked: false });
                    }
                    PeerMessage::Interested => {
                        let _ = ctx.event_tx.send(PeerEvent::PeerInterested { addr, interested: true });
                    }
                    PeerMessage::NotInterested => {
                        let _ = ctx.event_tx.send(PeerEvent::PeerInterested { addr, interested: false });
                    }
                    PeerMessage::Have(index) => {
                        let _ = ctx.event_tx.send(PeerEvent::Have { addr, index });
                    }
                    PeerMessage::Bitfield(raw) => {
                        let _ = ctx.event_tx.send(PeerEvent::Bitfield { addr, raw });
                    }
                    PeerMessage::Request { index, begin, length } => {
                        if !am_choking && length <= 65_536 {
                            if let Some(ref disk) = ctx.disk {
                                if let Ok(block) = disk.read_block(index, begin, length).await {
                                    ctx.global_ul_limit.acquire(block.len()).await;
                                    ctx.torrent_ul_limit.acquire(block.len()).await;
                                    let len = block.len();
                                    let frame = PeerMessage::Piece { index, begin, block };
                                    if frame.write_to(&mut writer).await.is_err() {
                                        break;
                                    }
                                    let _ = writer.flush().await;
                                    let _ = ctx.event_tx.send(PeerEvent::Uploaded { addr, bytes: len });
                                }
                            }
                        }
                    }
                    PeerMessage::Piece { index, begin, block } => {
                        ctx.global_dl_limit.acquire(block.len()).await;
                        ctx.torrent_dl_limit.acquire(block.len()).await;
                        let _ = ctx.event_tx.send(PeerEvent::BlockReceived { addr, index, begin, block });
                    }
                    PeerMessage::Cancel { .. } | PeerMessage::Port(_) => {}
                    PeerMessage::Extended { ext_id, payload } => {
                        if ext_id == 0 {
                            if let Ok(ext) = ExtensionHandshake::decode(&payload) {
                                remote_ut_metadata = ext.ut_metadata;
                                remote_ut_pex = ext.ut_pex;
                                let _ = ctx.event_tx.send(PeerEvent::ExtensionInfo {
                                    addr,
                                    client_version: ext.client_version,
                                    metadata_size: ext.metadata_size,
                                    supports_ut_metadata: remote_ut_metadata.is_some(),
                                    supports_ut_pex: remote_ut_pex.is_some(),
                                });
                            }
                        } else if ext_id == LOCAL_EXT_UT_METADATA {
                            if let Ok(meta_msg) = MetadataMessage::decode(&payload) {
                                match meta_msg {
                                    MetadataMessage::Request { piece } => {
                                        if let Some(remote_id) = remote_ut_metadata {
                                            let reply = if let Some(ref raw) = ctx.raw_info {
                                                let start = (piece as usize) * METADATA_PIECE_SIZE;
                                                if start < raw.len() {
                                                    let end = (start + METADATA_PIECE_SIZE).min(raw.len());
                                                    MetadataMessage::Data {
                                                        piece,
                                                        total_size: raw.len(),
                                                        data: raw[start..end].to_vec(),
                                                    }
                                                } else {
                                                    MetadataMessage::Reject { piece }
                                                }
                                            } else {
                                                MetadataMessage::Reject { piece }
                                            };
                                            let frame = PeerMessage::Extended {
                                                ext_id: remote_id,
                                                payload: reply.encode(),
                                            };
                                            if frame.write_to(&mut writer).await.is_err() {
                                                break;
                                            }
                                            let _ = writer.flush().await;
                                        }
                                    }
                                    MetadataMessage::Data { piece, total_size, data } => {
                                        let _ = ctx.event_tx.send(PeerEvent::MetadataPiece {
                                            addr,
                                            piece,
                                            total_size,
                                            data,
                                        });
                                    }
                                    MetadataMessage::Reject { .. } => {}
                                }
                            }
                        } else if ext_id == LOCAL_EXT_UT_PEX && ctx.enable_pex {
                            if let Ok(pex) = PexMessage::decode(&payload) {
                                if !pex.added.is_empty() {
                                    let _ = ctx.event_tx.send(PeerEvent::PexReceived {
                                        addr,
                                        added: pex.added,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    PeerCommand::Choke => {
                        am_choking = true;
                        if PeerMessage::Choke.write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::Unchoke => {
                        am_choking = false;
                        if PeerMessage::Unchoke.write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::Interested => {
                        if PeerMessage::Interested.write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::NotInterested => {
                        if PeerMessage::NotInterested.write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::Have(idx) => {
                        if PeerMessage::Have(idx).write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::SendBitfield(raw) => {
                        if PeerMessage::Bitfield(raw).write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::Request(b) => {
                        let msg = PeerMessage::Request {
                            index: b.index,
                            begin: b.begin,
                            length: b.length,
                        };
                        if msg.write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::Cancel(b) => {
                        let msg = PeerMessage::Cancel {
                            index: b.index,
                            begin: b.begin,
                            length: b.length,
                        };
                        if msg.write_to(&mut writer).await.is_err() { break; }
                    }
                    PeerCommand::RequestMetadataPiece(piece) => {
                        if let Some(remote_id) = remote_ut_metadata {
                            let msg = PeerMessage::Extended {
                                ext_id: remote_id,
                                payload: MetadataMessage::Request { piece }.encode(),
                            };
                            if msg.write_to(&mut writer).await.is_err() { break; }
                        }
                    }
                    PeerCommand::SendPex(pex) => {
                        if ctx.enable_pex {
                            if let Some(remote_id) = remote_ut_pex {
                                let msg = PeerMessage::Extended {
                                    ext_id: remote_id,
                                    payload: pex.encode(),
                                };
                                if msg.write_to(&mut writer).await.is_err() { break; }
                            }
                        }
                    }
                    PeerCommand::AttachMetainfo { raw_info, disk } => {
                        ctx.raw_info = Some(raw_info);
                        ctx.disk = Some(disk);
                    }
                    PeerCommand::Disconnect => break,
                }
                if writer.flush().await.is_err() {
                    break;
                }
            }
            _ = keepalive_tick.tick() => {
                if PeerMessage::KeepAlive.write_to(&mut writer).await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
        }
    }

    let _ = ctx.event_tx.send(PeerEvent::Disconnected { addr });
}
