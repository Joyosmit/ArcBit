//! HTTP / HTTPS Tracker Announce client (BEP-0003 & BEP-0023 compact peers).

use crate::protocol::{decode_compact_ipv4_peers, decode_compact_ipv6_peers};
use crate::tracker::{AnnounceRequest, AnnounceResponse, TrackerEvent};
use crate::types::{ArcBitError, Result};
use arcbit_bencode::decode;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub async fn announce_http(
    client: &reqwest::Client,
    tracker_url: &str,
    req: &AnnounceRequest,
) -> Result<AnnounceResponse> {
    let sep = if tracker_url.contains('?') { '&' } else { '?' };
    let mut url = format!(
        "{tracker_url}{sep}info_hash={}&peer_id={}&port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant={}",
        req.info_hash.url_encode(),
        req.peer_id.url_encode(),
        req.port,
        req.uploaded,
        req.downloaded,
        req.left,
        req.numwant
    );
    match req.event {
        TrackerEvent::Started => url.push_str("&event=started"),
        TrackerEvent::Completed => url.push_str("&event=completed"),
        TrackerEvent::Stopped => url.push_str("&event=stopped"),
        TrackerEvent::None => {}
    }

    let resp = client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| ArcBitError::Tracker(format!("HTTP announce failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(ArcBitError::Tracker(format!(
            "HTTP tracker returned status {}",
            resp.status()
        )));
    }

    let body = resp
        .bytes()
        .await
        .map_err(|e| ArcBitError::Tracker(format!("failed reading tracker body: {e}")))?;

    let val = decode(&body)?;
    if let Some(reason) = val.dict_get(b"failure reason").and_then(|v| v.as_str()) {
        return Err(ArcBitError::Tracker(reason.to_string()));
    }

    let interval = val
        .dict_get(b"interval")
        .and_then(|v| v.as_int())
        .unwrap_or(1800)
        .clamp(15, 7200) as u32;
    let seeders = val
        .dict_get(b"complete")
        .and_then(|v| v.as_int())
        .unwrap_or(0)
        .max(0) as u32;
    let leechers = val
        .dict_get(b"incomplete")
        .and_then(|v| v.as_int())
        .unwrap_or(0)
        .max(0) as u32;

    let mut peers = Vec::new();
    if let Some(p_val) = val.dict_get(b"peers") {
        if let Some(compact) = p_val.as_bytes() {
            peers.extend(decode_compact_ipv4_peers(compact));
        } else if let Some(list) = p_val.as_list() {
            for item in list {
                let ip_str = item.dict_get(b"ip").and_then(|v| v.as_str());
                let port = item
                    .dict_get(b"port")
                    .and_then(|v| v.as_int())
                    .and_then(|p| u16::try_from(p).ok());
                if let (Some(ip_s), Some(p)) = (ip_str, port) {
                    if let Ok(ip) = ip_s.parse::<IpAddr>() {
                        peers.push(SocketAddr::new(ip, p));
                    }
                }
            }
        }
    }
    if let Some(compact6) = val.dict_get(b"peers6").and_then(|v| v.as_bytes()) {
        peers.extend(decode_compact_ipv6_peers(compact6));
    }

    Ok(AnnounceResponse {
        interval,
        seeders,
        leechers,
        peers,
    })
}
