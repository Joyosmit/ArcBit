//! Mainline DHT (BEP-0005): Kademlia 160-bit routing table + KRPC UDP node.

use crate::protocol::{decode_compact_ipv4_peers, encode_compact_peers};
use crate::types::InfoHash;
use arcbit_bencode::{decode, encode, BencodeValue};
use rand::Rng;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::mpsc;

pub const K_BUCKET_SIZE: usize = 8;

pub const DEFAULT_BOOTSTRAP_NODES: &[(&str, u16)] = &[
    ("router.bittorrent.com", 6881),
    ("dht.transmissionbt.com", 6881),
    ("router.utorrent.com", 6881),
];

/// 160-bit Kademlia Node ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub [u8; 20]);

impl NodeId {
    pub fn random() -> Self {
        let mut id = [0u8; 20];
        rand::rng().fill(&mut id);
        Self(id)
    }

    pub fn from_slice(s: &[u8]) -> Option<Self> {
        if s.len() != 20 {
            return None;
        }
        let mut id = [0u8; 20];
        id.copy_from_slice(s);
        Some(Self(id))
    }

    /// XOR distance between two 160-bit IDs.
    pub fn xor_distance(&self, other: &[u8; 20]) -> [u8; 20] {
        let mut out = [0u8; 20];
        for i in 0..20 {
            out[i] = self.0[i] ^ other[i];
        }
        out
    }

    /// Bucket index `0..160` (highest differing bit, `None` if identical).
    pub fn bucket_index(&self, other: &NodeId) -> Option<usize> {
        let dist = self.xor_distance(&other.0);
        for (byte_idx, &b) in dist.iter().enumerate() {
            if b != 0 {
                let lz = b.leading_zeros() as usize;
                return Some(159 - (byte_idx * 8 + lz));
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct DhtNode {
    pub id: NodeId,
    pub addr: SocketAddr,
    pub last_seen: Instant,
}

/// Kademlia Routing Table with 160 k-buckets (`k = 8`).
pub struct RoutingTable {
    pub own_id: NodeId,
    buckets: Vec<Vec<DhtNode>>,
}

impl RoutingTable {
    pub fn new(own_id: NodeId) -> Self {
        Self {
            own_id,
            buckets: (0..160).map(|_| Vec::new()).collect(),
        }
    }

    pub fn insert(&mut self, id: NodeId, addr: SocketAddr) {
        let Some(idx) = self.own_id.bucket_index(&id) else {
            return;
        };
        let bucket = &mut self.buckets[idx];
        if let Some(pos) = bucket.iter().position(|n| n.id == id || n.addr == addr) {
            bucket.remove(pos);
            bucket.push(DhtNode {
                id,
                addr,
                last_seen: Instant::now(),
            });
        } else if bucket.len() < K_BUCKET_SIZE {
            bucket.push(DhtNode {
                id,
                addr,
                last_seen: Instant::now(),
            });
        } else {
            // Replace oldest node if stale (> 15 min)
            if bucket[0].last_seen.elapsed() > Duration::from_secs(900) {
                bucket.remove(0);
                bucket.push(DhtNode {
                    id,
                    addr,
                    last_seen: Instant::now(),
                });
            }
        }
    }

    pub fn closest(&self, target: &[u8; 20], count: usize) -> Vec<DhtNode> {
        let mut all: Vec<DhtNode> = self.buckets.iter().flatten().cloned().collect();
        all.sort_by_key(|n| n.id.xor_distance(target));
        all.truncate(count);
        all
    }

    pub fn len(&self) -> usize {
        self.buckets.iter().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub fn encode_compact_nodes(nodes: &[DhtNode]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nodes.len() * 26);
    for n in nodes {
        if let SocketAddr::V4(v4) = n.addr {
            out.extend_from_slice(&n.id.0);
            out.extend_from_slice(&v4.ip().octets());
            out.extend_from_slice(&v4.port().to_be_bytes());
        }
    }
    out
}

pub fn decode_compact_nodes(data: &[u8]) -> Vec<(NodeId, SocketAddr)> {
    data.chunks_exact(26)
        .filter_map(|c| {
            let id = NodeId::from_slice(&c[0..20])?;
            let ip = Ipv4Addr::new(c[20], c[21], c[22], c[23]);
            let port = u16::from_be_bytes([c[24], c[25]]);
            if port == 0 {
                None
            } else {
                Some((id, SocketAddr::V4(SocketAddrV4::new(ip, port))))
            }
        })
        .collect()
}

type PendingLookups = HashMap<Vec<u8>, (InfoHash, u16)>;

/// Handle to the running Mainline DHT UDP service.
#[derive(Clone)]
pub struct DhtService {
    socket: Arc<UdpSocket>,
    table: Arc<Mutex<RoutingTable>>,
    own_id: NodeId,
    /// Announced peers stored locally (when other nodes call `announce_peer` on us).
    peer_store: Arc<Mutex<HashMap<InfoHash, HashSet<SocketAddr>>>>,
    /// Per-info_hash discovered peers channel.
    peer_tx: mpsc::UnboundedSender<(InfoHash, Vec<SocketAddr>)>,
    /// Outstanding `get_peers` transaction -> `(info_hash, announce_port)`.
    pending_lookups: Arc<Mutex<PendingLookups>>,
}

impl DhtService {
    /// Start a Mainline DHT node on `bind_addr` (use `"0.0.0.0:0"` for ephemeral port).
    /// Returns `(DhtService, discovered_peers_rx)`.
    pub async fn start(
        bind_addr: &str,
        bootstrap: bool,
    ) -> std::io::Result<(Self, mpsc::UnboundedReceiver<(InfoHash, Vec<SocketAddr>)>)> {
        let socket = Arc::new(UdpSocket::bind(bind_addr).await?);
        let own_id = NodeId::random();
        let (peer_tx, peer_rx) = mpsc::unbounded_channel();

        let svc = Self {
            socket,
            table: Arc::new(Mutex::new(RoutingTable::new(own_id))),
            own_id,
            peer_store: Arc::new(Mutex::new(HashMap::new())),
            peer_tx,
            pending_lookups: Arc::new(Mutex::new(HashMap::new())),
        };

        // Spawn UDP receiver loop
        let recv_svc = svc.clone();
        tokio::spawn(async move {
            recv_svc.recv_loop().await;
        });

        // Bootstrap asynchronously if enabled
        if bootstrap {
            let boot_svc = svc.clone();
            tokio::spawn(async move {
                boot_svc.bootstrap_public().await;
            });
        }

        Ok((svc, peer_rx))
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn node_count(&self) -> usize {
        self.table.lock().map(|t| t.len()).unwrap_or(0)
    }

    pub fn add_node(&self, id: NodeId, addr: SocketAddr) {
        if let Ok(mut t) = self.table.lock() {
            t.insert(id, addr);
        }
    }

    async fn bootstrap_public(&self) {
        for &(host, port) in DEFAULT_BOOTSTRAP_NODES {
            if let Ok(addrs) = lookup_host((host, port)).await {
                if let Some(addr) = addrs.into_iter().find(|a| a.is_ipv4()) {
                    let _ = self.send_find_node(addr, self.own_id.0).await;
                }
            }
        }
    }

    /// Ping a DHT node (useful for bootstrapping against a known/local node).
    pub async fn send_ping(&self, addr: SocketAddr) -> std::io::Result<()> {
        let tx = random_tx();
        let mut a = BTreeMap::new();
        a.insert(b"id".to_vec(), BencodeValue::Bytes(self.own_id.0.to_vec()));
        let msg = build_krpc_query(tx, "ping", a);
        let _ = self.socket.send_to(&msg, addr).await?;
        Ok(())
    }

    pub async fn send_find_node(&self, addr: SocketAddr, target: [u8; 20]) -> std::io::Result<()> {
        let tx = random_tx();
        let mut a = BTreeMap::new();
        a.insert(b"id".to_vec(), BencodeValue::Bytes(self.own_id.0.to_vec()));
        a.insert(b"target".to_vec(), BencodeValue::Bytes(target.to_vec()));
        let msg = build_krpc_query(tx, "find_node", a);
        let _ = self.socket.send_to(&msg, addr).await?;
        Ok(())
    }

    /// Trigger a `get_peers` lookup across closest known DHT nodes (and announce our port).
    pub async fn lookup_peers(&self, info_hash: InfoHash, announce_port: u16) {
        let targets: Vec<SocketAddr> = self
            .table
            .lock()
            .map(|t| {
                t.closest(info_hash.as_bytes(), 8)
                    .into_iter()
                    .map(|n| n.addr)
                    .collect()
            })
            .unwrap_or_default();

        for addr in targets {
            let _ = self.send_get_peers(addr, info_hash, announce_port).await;
        }
    }

    pub async fn send_get_peers(
        &self,
        addr: SocketAddr,
        info_hash: InfoHash,
        announce_port: u16,
    ) -> std::io::Result<()> {
        let tx = random_tx();
        if let Ok(mut pending) = self.pending_lookups.lock() {
            if pending.len() > 2048 {
                pending.clear();
            }
            pending.insert(tx.clone(), (info_hash, announce_port));
        }
        let mut a = BTreeMap::new();
        a.insert(b"id".to_vec(), BencodeValue::Bytes(self.own_id.0.to_vec()));
        a.insert(
            b"info_hash".to_vec(),
            BencodeValue::Bytes(info_hash.as_bytes().to_vec()),
        );
        let msg = build_krpc_query(tx, "get_peers", a);
        let _ = self.socket.send_to(&msg, addr).await?;
        Ok(())
    }

    async fn send_announce_peer(
        &self,
        addr: SocketAddr,
        info_hash: InfoHash,
        port: u16,
        token: Vec<u8>,
    ) {
        let tx = random_tx();
        let mut a = BTreeMap::new();
        a.insert(b"id".to_vec(), BencodeValue::Bytes(self.own_id.0.to_vec()));
        a.insert(
            b"info_hash".to_vec(),
            BencodeValue::Bytes(info_hash.as_bytes().to_vec()),
        );
        a.insert(b"port".to_vec(), BencodeValue::Int(i64::from(port)));
        a.insert(b"token".to_vec(), BencodeValue::Bytes(token));
        let msg = build_krpc_query(tx, "announce_peer", a);
        let _ = self.socket.send_to(&msg, addr).await;
    }

    async fn recv_loop(&self) {
        let mut buf = vec![0u8; 4096];
        loop {
            let Ok((n, from)) = self.socket.recv_from(&mut buf).await else {
                continue;
            };
            let Ok(val) = decode(&buf[..n]) else {
                continue;
            };
            let Some(y) = val.dict_get(b"y").and_then(|v| v.as_str()) else {
                continue;
            };
            let tx = val
                .dict_get(b"t")
                .and_then(|v| v.as_bytes())
                .unwrap_or_default()
                .to_vec();

            match y {
                "q" => self.handle_query(from, tx, &val).await,
                "r" => self.handle_response(from, tx, &val).await,
                _ => {}
            }
        }
    }

    async fn handle_query(&self, from: SocketAddr, tx: Vec<u8>, val: &BencodeValue) {
        let Some(q) = val.dict_get(b"q").and_then(|v| v.as_str()) else {
            return;
        };
        let Some(a) = val.dict_get(b"a") else {
            return;
        };
        if let Some(id_bytes) = a.dict_get(b"id").and_then(|v| v.as_bytes()) {
            if let Some(nid) = NodeId::from_slice(id_bytes) {
                self.add_node(nid, from);
            }
        }

        let mut r = BTreeMap::new();
        r.insert(b"id".to_vec(), BencodeValue::Bytes(self.own_id.0.to_vec()));

        match q {
            "ping" => {}
            "find_node" => {
                if let Some(target) = a
                    .dict_get(b"target")
                    .and_then(|v| v.as_bytes())
                    .and_then(|b| <[u8; 20]>::try_from(b).ok())
                {
                    let nodes = self
                        .table
                        .lock()
                        .map(|t| t.closest(&target, 8))
                        .unwrap_or_default();
                    r.insert(
                        b"nodes".to_vec(),
                        BencodeValue::Bytes(encode_compact_nodes(&nodes)),
                    );
                }
            }
            "get_peers" => {
                if let Some(ih_bytes) = a
                    .dict_get(b"info_hash")
                    .and_then(|v| v.as_bytes())
                    .and_then(|b| <[u8; 20]>::try_from(b).ok())
                {
                    let ih = InfoHash(ih_bytes);
                    r.insert(b"token".to_vec(), BencodeValue::str_bytes("arcbit-tok"));
                    let known_peers: Vec<SocketAddr> = self
                        .peer_store
                        .lock()
                        .ok()
                        .and_then(|s| s.get(&ih).map(|set| set.iter().copied().collect()))
                        .unwrap_or_default();
                    if !known_peers.is_empty() {
                        let values: Vec<BencodeValue> = known_peers
                            .iter()
                            .filter_map(|addr| {
                                let (v4, _) = encode_compact_peers(&[*addr]);
                                if v4.len() == 6 {
                                    Some(BencodeValue::Bytes(v4))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        r.insert(b"values".to_vec(), BencodeValue::List(values));
                    } else {
                        let nodes = self
                            .table
                            .lock()
                            .map(|t| t.closest(&ih_bytes, 8))
                            .unwrap_or_default();
                        r.insert(
                            b"nodes".to_vec(),
                            BencodeValue::Bytes(encode_compact_nodes(&nodes)),
                        );
                    }
                }
            }
            "announce_peer" => {
                if let Some(ih_bytes) = a
                    .dict_get(b"info_hash")
                    .and_then(|v| v.as_bytes())
                    .and_then(|b| <[u8; 20]>::try_from(b).ok())
                {
                    let ih = InfoHash(ih_bytes);
                    let implied = a
                        .dict_get(b"implied_port")
                        .and_then(|v| v.as_int())
                        .unwrap_or(0)
                        != 0;
                    let port = if implied {
                        from.port()
                    } else {
                        a.dict_get(b"port")
                            .and_then(|v| v.as_int())
                            .and_then(|p| u16::try_from(p).ok())
                            .unwrap_or(from.port())
                    };
                    if port > 0 {
                        let peer_addr = SocketAddr::new(from.ip(), port);
                        if let Ok(mut store) = self.peer_store.lock() {
                            store.entry(ih).or_default().insert(peer_addr);
                        }
                    }
                }
            }
            _ => return,
        }

        let mut root = BTreeMap::new();
        root.insert(b"t".to_vec(), BencodeValue::Bytes(tx));
        root.insert(b"y".to_vec(), BencodeValue::str_bytes("r"));
        root.insert(b"r".to_vec(), BencodeValue::Dict(r));
        let _ = self
            .socket
            .send_to(&encode(&BencodeValue::Dict(root)), from)
            .await;
    }

    async fn handle_response(&self, from: SocketAddr, tx: Vec<u8>, val: &BencodeValue) {
        let Some(r) = val.dict_get(b"r") else {
            return;
        };
        if let Some(id_bytes) = r.dict_get(b"id").and_then(|v| v.as_bytes()) {
            if let Some(nid) = NodeId::from_slice(id_bytes) {
                self.add_node(nid, from);
            }
        }

        if let Some(nodes_bytes) = r.dict_get(b"nodes").and_then(|v| v.as_bytes()) {
            for (nid, addr) in decode_compact_nodes(nodes_bytes) {
                self.add_node(nid, addr);
            }
        }

        let lookup = self
            .pending_lookups
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&tx));

        if let Some((info_hash, announce_port)) = lookup {
            // If peer returned values, notify session!
            if let Some(values) = r.dict_get(b"values").and_then(|v| v.as_list()) {
                let mut found = Vec::new();
                for item in values {
                    if let Some(b) = item.as_bytes() {
                        found.extend(decode_compact_ipv4_peers(b));
                    }
                }
                if !found.is_empty() {
                    let _ = self.peer_tx.send((info_hash, found));
                }
            }
            // Announce ourselves if node provided a token and we have a listen port
            if announce_port > 0 {
                if let Some(tok) = r.dict_get(b"token").and_then(|v| v.as_bytes()) {
                    self.send_announce_peer(from, info_hash, announce_port, tok.to_vec())
                        .await;
                }
            }
        }
    }
}

fn random_tx() -> Vec<u8> {
    let mut tx = [0u8; 2];
    rand::rng().fill(&mut tx);
    tx.to_vec()
}

fn build_krpc_query(tx: Vec<u8>, method: &str, args: BTreeMap<Vec<u8>, BencodeValue>) -> Vec<u8> {
    let mut root = BTreeMap::new();
    root.insert(b"t".to_vec(), BencodeValue::Bytes(tx));
    root.insert(b"y".to_vec(), BencodeValue::str_bytes("q"));
    root.insert(b"q".to_vec(), BencodeValue::str_bytes(method));
    root.insert(b"a".to_vec(), BencodeValue::Dict(args));
    encode(&BencodeValue::Dict(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kademlia_routing_table_and_compact_nodes() {
        let own = NodeId([0u8; 20]);
        let mut rt = RoutingTable::new(own);
        let n1 = NodeId([0x80; 20]);
        let n2 = NodeId([0x01; 20]);
        rt.insert(n1, "127.0.0.1:6881".parse().unwrap());
        rt.insert(n2, "127.0.0.1:6882".parse().unwrap());
        assert_eq!(rt.len(), 2);

        let closest = rt.closest(&[0x01; 20], 2);
        assert_eq!(closest[0].id, n2);

        let compact = encode_compact_nodes(&closest);
        let decoded = decode_compact_nodes(&compact);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].0, n2);
    }

    #[tokio::test]
    async fn local_dht_two_node_announce_and_get_peers() {
        let (node_a, _rx_a) = DhtService::start("127.0.0.1:0", false).await.unwrap();
        let (node_b, mut rx_b) = DhtService::start("127.0.0.1:0", false).await.unwrap();
        let addr_a = node_a.local_addr().unwrap();

        let ih = InfoHash([0x42; 20]);
        // Node B queries Node A and announces port 55555
        node_b.send_ping(addr_a).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        node_b.send_get_peers(addr_a, ih, 55555).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Now Node B queries again and should receive its own announced peer from Node A!
        node_b.send_get_peers(addr_a, ih, 0).await.unwrap();
        let (found_ih, peers) = tokio::time::timeout(Duration::from_secs(2), rx_b.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found_ih, ih);
        assert!(peers.iter().any(|p| p.port() == 55555));
    }
}
