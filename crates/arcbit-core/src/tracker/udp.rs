//! BEP-0015 UDP Tracker Protocol (`connect` + `announce` with retry backoff).

use crate::protocol::decode_compact_ipv4_peers;
use crate::tracker::{AnnounceRequest, AnnounceResponse, TrackerEvent};
use crate::types::{ArcBitError, Result};
use bytes::{BufMut, BytesMut};
use rand::Rng;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::{lookup_host, UdpSocket};
use tokio::time::timeout;

const PROTOCOL_ID: u64 = 0x417_2710_1980;
const ACTION_CONNECT: u32 = 0;
const ACTION_ANNOUNCE: u32 = 1;
const ACTION_ERROR: u32 = 3;

pub async fn announce_udp(tracker_url: &str, req: &AnnounceRequest) -> Result<AnnounceResponse> {
    let parsed = url::Url::parse(tracker_url)
        .map_err(|e| ArcBitError::Tracker(format!("invalid UDP tracker URL: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| ArcBitError::Tracker("UDP tracker missing host".into()))?;
    let port = parsed.port().unwrap_or(80);

    let remote: SocketAddr = lookup_host((host, port))
        .await
        .map_err(|e| ArcBitError::Tracker(format!("DNS lookup failed for {host}:{port}: {e}")))?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| ArcBitError::Tracker(format!("no IPv4 address for {host}:{port}")))?;

    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.connect(remote).await?;

    // Step 1: BEP-0015 Connect handshake
    let conn_id = udp_connect(&socket).await?;

    // Step 2: BEP-0015 Announce
    let tx_id: u32 = rand::rng().random();
    let event_code: u32 = match req.event {
        TrackerEvent::None => 0,
        TrackerEvent::Completed => 1,
        TrackerEvent::Started => 2,
        TrackerEvent::Stopped => 3,
    };

    let mut buf = BytesMut::with_capacity(98);
    buf.put_u64(conn_id);
    buf.put_u32(ACTION_ANNOUNCE);
    buf.put_u32(tx_id);
    buf.put_slice(req.info_hash.as_bytes());
    buf.put_slice(req.peer_id.as_bytes());
    buf.put_u64(req.downloaded);
    buf.put_u64(req.left);
    buf.put_u64(req.uploaded);
    buf.put_u32(event_code);
    buf.put_u32(0); // IP address (0 = default)
    buf.put_u32(req.key);
    buf.put_i32(req.numwant as i32);
    buf.put_u16(req.port);

    let resp = send_recv_with_retry(&socket, &buf, tx_id, 2).await?;
    if resp.len() < 20 {
        return Err(ArcBitError::Tracker(format!(
            "UDP announce response too short ({} bytes)",
            resp.len()
        )));
    }
    let action = u32::from_be_bytes(resp[0..4].try_into().unwrap());
    if action == ACTION_ERROR {
        let msg = String::from_utf8_lossy(&resp[8..]);
        return Err(ArcBitError::Tracker(format!("UDP tracker error: {msg}")));
    }
    if action != ACTION_ANNOUNCE {
        return Err(ArcBitError::Tracker(format!(
            "unexpected UDP announce action {action}"
        )));
    }

    let interval = u32::from_be_bytes(resp[8..12].try_into().unwrap()).clamp(15, 7200);
    let leechers = u32::from_be_bytes(resp[12..16].try_into().unwrap());
    let seeders = u32::from_be_bytes(resp[16..20].try_into().unwrap());
    let peers = decode_compact_ipv4_peers(&resp[20..]);

    Ok(AnnounceResponse {
        interval,
        seeders,
        leechers,
        peers,
    })
}

async fn udp_connect(socket: &UdpSocket) -> Result<u64> {
    let tx_id: u32 = rand::rng().random();
    let mut req = BytesMut::with_capacity(16);
    req.put_u64(PROTOCOL_ID);
    req.put_u32(ACTION_CONNECT);
    req.put_u32(tx_id);

    let resp = send_recv_with_retry(socket, &req, tx_id, 2).await?;
    if resp.len() < 16 {
        return Err(ArcBitError::Tracker("UDP connect response too short".into()));
    }
    let action = u32::from_be_bytes(resp[0..4].try_into().unwrap());
    if action != ACTION_CONNECT {
        return Err(ArcBitError::Tracker(format!(
            "unexpected UDP connect action {action}"
        )));
    }
    let conn_id = u64::from_be_bytes(resp[8..16].try_into().unwrap());
    Ok(conn_id)
}

async fn send_recv_with_retry(
    socket: &UdpSocket,
    payload: &[u8],
    expected_tx: u32,
    max_retries: u32,
) -> Result<Vec<u8>> {
    let mut recv_buf = vec![0u8; 4096];
    for attempt in 0..=max_retries {
        socket.send(payload).await?;
        let wait = Duration::from_secs(4u64 * (1 << attempt));
        match timeout(wait, socket.recv(&mut recv_buf)).await {
            Ok(Ok(n)) if n >= 8 => {
                let tx = u32::from_be_bytes(recv_buf[4..8].try_into().unwrap());
                if tx == expected_tx {
                    return Ok(recv_buf[..n].to_vec());
                }
            }
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => return Err(ArcBitError::Tracker(format!("UDP recv error: {e}"))),
            Err(_) => continue,
        }
    }
    Err(ArcBitError::Tracker("UDP tracker request timed out".into()))
}
