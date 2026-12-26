//! Unified HTTP/HTTPS & UDP (BEP-0015) Tracker client.

pub mod http;
pub mod udp;

use crate::types::{ArcBitError, InfoHash, PeerId, Result};
use std::net::SocketAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerEvent {
    None,
    Started,
    Completed,
    Stopped,
}

#[derive(Debug, Clone)]
pub struct AnnounceRequest {
    pub info_hash: InfoHash,
    pub peer_id: PeerId,
    pub port: u16,
    pub uploaded: u64,
    pub downloaded: u64,
    pub left: u64,
    pub event: TrackerEvent,
    pub numwant: u32,
    pub key: u32,
}

#[derive(Debug, Clone)]
pub struct AnnounceResponse {
    pub interval: u32,
    pub seeders: u32,
    pub leechers: u32,
    pub peers: Vec<SocketAddr>,
}

#[derive(Clone)]
pub struct TrackerClient {
    http: reqwest::Client,
}

impl Default for TrackerClient {
    fn default() -> Self {
        Self::new()
    }
}

impl TrackerClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent("ArcBit/0.1.0")
            .build()
            .expect("reqwest client build");
        Self { http }
    }

    pub async fn announce(&self, url: &str, req: &AnnounceRequest) -> Result<AnnounceResponse> {
        if url.starts_with("http://") || url.starts_with("https://") {
            http::announce_http(&self.http, url, req).await
        } else if url.starts_with("udp://") {
            udp::announce_udp(url, req).await
        } else {
            Err(ArcBitError::Tracker(format!(
                "unsupported tracker scheme: {url}"
            )))
        }
    }
}
