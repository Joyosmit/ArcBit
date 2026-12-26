//! Local Service Discovery (BEP-0014) over IPv4 UDP multicast `239.192.152.143:6771`.

use crate::types::InfoHash;
use rand::Rng;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::str::FromStr;
use std::sync::Arc;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub const LSD_MULTICAST_IP: Ipv4Addr = Ipv4Addr::new(239, 192, 152, 143);
pub const LSD_PORT: u16 = 6771;

#[derive(Clone)]
pub struct LsdService {
    socket: Arc<UdpSocket>,
    cookie: String,
    target: SocketAddrV4,
}

impl LsdService {
    pub fn start() -> std::io::Result<(Self, mpsc::UnboundedReceiver<(InfoHash, SocketAddr)>)> {
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        sock.set_reuse_address(true)?;
        sock.set_nonblocking(true)?;
        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, LSD_PORT);
        // If port 6771 is already bound without SO_REUSEPORT on Windows, fallback to ephemeral
        if sock.bind(&bind_addr.into()).is_err() {
            let fallback = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
            sock.bind(&fallback.into())?;
        }
        let _ = sock.join_multicast_v4(&LSD_MULTICAST_IP, &Ipv4Addr::UNSPECIFIED);
        let _ = sock.set_multicast_loop_v4(true);

        let std_sock: std::net::UdpSocket = sock.into();
        let udp = Arc::new(UdpSocket::from_std(std_sock)?);
        let cookie = format!("ab{:08x}", rand::rng().random::<u32>());
        let target = SocketAddrV4::new(LSD_MULTICAST_IP, LSD_PORT);
        let (tx, rx) = mpsc::unbounded_channel();

        let svc = Self {
            socket: udp,
            cookie,
            target,
        };

        let recv_svc = svc.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, from)) = recv_svc.socket.recv_from(&mut buf).await else {
                    break;
                };
                if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                    if let Some((ih, port)) = parse_lsd_announcement(text, &recv_svc.cookie) {
                        let _ = tx.send((ih, SocketAddr::new(from.ip(), port)));
                    }
                }
            }
        });

        Ok((svc, rx))
    }

    pub async fn announce(&self, info_hash: InfoHash, listen_port: u16) {
        let msg = format!(
            "BT-SEARCH * HTTP/1.1\r\nHost: {LSD_MULTICAST_IP}:{LSD_PORT}\r\nPort: {listen_port}\r\nInfohash: {}\r\ncookie: {}\r\n\r\n",
            info_hash.to_hex(),
            self.cookie
        );
        let _ = self.socket.send_to(msg.as_bytes(), self.target).await;
    }
}

fn parse_lsd_announcement(text: &str, own_cookie: &str) -> Option<(InfoHash, u16)> {
    if !text.starts_with("BT-SEARCH") {
        return None;
    }
    let mut port: Option<u16> = None;
    let mut ih: Option<InfoHash> = None;
    for line in text.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "port" => port = val.parse::<u16>().ok(),
                "infohash" => ih = InfoHash::from_str(val).ok(),
                "cookie" if val == own_cookie => return None,
                _ => {}
            }
        }
    }
    match (ih, port) {
        (Some(h), Some(p)) if p > 0 => Some((h, p)),
        _ => None,
    }
}
