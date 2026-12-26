//! BEP-0010 Extension Protocol, BEP-0009 `ut_metadata`, and BEP-0011 `ut_pex`.

use crate::types::{ArcBitError, Result};
use arcbit_bencode::{decode, decode_prefix, encode, BencodeValue};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

/// Local extension IDs advertised by ArcBit in our BEP-0010 handshake.
pub const LOCAL_EXT_UT_METADATA: u8 = 1;
pub const LOCAL_EXT_UT_PEX: u8 = 2;
pub const METADATA_PIECE_SIZE: usize = 16 * 1024;

/// BEP-0010 Extended Handshake (`ext_id == 0`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionHandshake {
    pub ut_metadata: Option<u8>,
    pub ut_pex: Option<u8>,
    pub metadata_size: Option<usize>,
    pub client_version: Option<String>,
    pub listen_port: Option<u16>,
    pub reqq: Option<u32>,
}

impl ExtensionHandshake {
    pub fn for_arcbit(listen_port: u16, metadata_size: Option<usize>, enable_pex: bool) -> Self {
        Self {
            ut_metadata: Some(LOCAL_EXT_UT_METADATA),
            ut_pex: if enable_pex {
                Some(LOCAL_EXT_UT_PEX)
            } else {
                None
            },
            metadata_size,
            client_version: Some("ArcBit 0.1.0".to_string()),
            listen_port: Some(listen_port),
            reqq: Some(128),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut m = BTreeMap::new();
        if let Some(id) = self.ut_metadata {
            m.insert(b"ut_metadata".to_vec(), BencodeValue::Int(i64::from(id)));
        }
        if let Some(id) = self.ut_pex {
            m.insert(b"ut_pex".to_vec(), BencodeValue::Int(i64::from(id)));
        }
        let mut root = BTreeMap::new();
        root.insert(b"m".to_vec(), BencodeValue::Dict(m));
        if let Some(sz) = self.metadata_size {
            root.insert(b"metadata_size".to_vec(), BencodeValue::Int(sz as i64));
        }
        if let Some(ref v) = self.client_version {
            root.insert(b"v".to_vec(), BencodeValue::str_bytes(v));
        }
        if let Some(p) = self.listen_port {
            root.insert(b"p".to_vec(), BencodeValue::Int(i64::from(p)));
        }
        if let Some(reqq) = self.reqq {
            root.insert(b"reqq".to_vec(), BencodeValue::Int(i64::from(reqq)));
        }
        encode(&BencodeValue::Dict(root))
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let val = decode(payload)?;
        let m = val.dict_get(b"m").and_then(|v| v.as_dict());
        let ut_metadata = m
            .and_then(|d| d.get(b"ut_metadata".as_slice()))
            .and_then(|v| v.as_int())
            .and_then(|i| u8::try_from(i).ok())
            .filter(|&id| id > 0);
        let ut_pex = m
            .and_then(|d| d.get(b"ut_pex".as_slice()))
            .and_then(|v| v.as_int())
            .and_then(|i| u8::try_from(i).ok())
            .filter(|&id| id > 0);
        let metadata_size = val
            .dict_get(b"metadata_size")
            .and_then(|v| v.as_int())
            .and_then(|i| usize::try_from(i).ok());
        let client_version = val
            .dict_get(b"v")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let listen_port = val
            .dict_get(b"p")
            .and_then(|v| v.as_int())
            .and_then(|i| u16::try_from(i).ok());
        let reqq = val
            .dict_get(b"reqq")
            .and_then(|v| v.as_int())
            .and_then(|i| u32::try_from(i).ok());

        Ok(Self {
            ut_metadata,
            ut_pex,
            metadata_size,
            client_version,
            listen_port,
            reqq,
        })
    }
}

/// BEP-0009 `ut_metadata` message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataMessage {
    Request {
        piece: u32,
    },
    Data {
        piece: u32,
        total_size: usize,
        data: Vec<u8>,
    },
    Reject {
        piece: u32,
    },
}

impl MetadataMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut dict = BTreeMap::new();
        match self {
            MetadataMessage::Request { piece } => {
                dict.insert(b"msg_type".to_vec(), BencodeValue::Int(0));
                dict.insert(b"piece".to_vec(), BencodeValue::Int(i64::from(*piece)));
                encode(&BencodeValue::Dict(dict))
            }
            MetadataMessage::Data {
                piece,
                total_size,
                data,
            } => {
                dict.insert(b"msg_type".to_vec(), BencodeValue::Int(1));
                dict.insert(b"piece".to_vec(), BencodeValue::Int(i64::from(*piece)));
                dict.insert(
                    b"total_size".to_vec(),
                    BencodeValue::Int(*total_size as i64),
                );
                let mut out = encode(&BencodeValue::Dict(dict));
                out.extend_from_slice(data);
                out
            }
            MetadataMessage::Reject { piece } => {
                dict.insert(b"msg_type".to_vec(), BencodeValue::Int(2));
                dict.insert(b"piece".to_vec(), BencodeValue::Int(i64::from(*piece)));
                encode(&BencodeValue::Dict(dict))
            }
        }
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let (header, consumed) = decode_prefix(payload)?;
        let msg_type = header
            .dict_get(b"msg_type")
            .and_then(|v| v.as_int())
            .ok_or_else(|| ArcBitError::Protocol("ut_metadata missing msg_type".into()))?;
        let piece = header
            .dict_get(b"piece")
            .and_then(|v| v.as_int())
            .and_then(|i| u32::try_from(i).ok())
            .ok_or_else(|| ArcBitError::Protocol("ut_metadata missing piece".into()))?;

        match msg_type {
            0 => Ok(MetadataMessage::Request { piece }),
            1 => {
                let total_size = header
                    .dict_get(b"total_size")
                    .and_then(|v| v.as_int())
                    .and_then(|i| usize::try_from(i).ok())
                    .unwrap_or(0);
                Ok(MetadataMessage::Data {
                    piece,
                    total_size,
                    data: payload[consumed..].to_vec(),
                })
            }
            2 => Ok(MetadataMessage::Reject { piece }),
            other => Err(ArcBitError::Protocol(format!(
                "unknown ut_metadata msg_type {other}"
            ))),
        }
    }
}

/// BEP-0011 `ut_pex` peer exchange payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PexMessage {
    pub added: Vec<SocketAddr>,
    pub dropped: Vec<SocketAddr>,
}

impl PexMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut dict = BTreeMap::new();
        let (added4, added6) = encode_compact_peers(&self.added);
        let (dropped4, dropped6) = encode_compact_peers(&self.dropped);
        if !added4.is_empty() {
            let flags = vec![0u8; added4.len() / 6];
            dict.insert(b"added".to_vec(), BencodeValue::Bytes(added4));
            dict.insert(b"added.f".to_vec(), BencodeValue::Bytes(flags));
        }
        if !added6.is_empty() {
            let flags = vec![0u8; added6.len() / 18];
            dict.insert(b"added6".to_vec(), BencodeValue::Bytes(added6));
            dict.insert(b"added6.f".to_vec(), BencodeValue::Bytes(flags));
        }
        if !dropped4.is_empty() {
            dict.insert(b"dropped".to_vec(), BencodeValue::Bytes(dropped4));
        }
        if !dropped6.is_empty() {
            dict.insert(b"dropped6".to_vec(), BencodeValue::Bytes(dropped6));
        }
        encode(&BencodeValue::Dict(dict))
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let val = decode(payload)?;
        let mut added = Vec::new();
        if let Some(b) = val.dict_get(b"added").and_then(|v| v.as_bytes()) {
            added.extend(decode_compact_ipv4_peers(b));
        }
        if let Some(b) = val.dict_get(b"added6").and_then(|v| v.as_bytes()) {
            added.extend(decode_compact_ipv6_peers(b));
        }
        let mut dropped = Vec::new();
        if let Some(b) = val.dict_get(b"dropped").and_then(|v| v.as_bytes()) {
            dropped.extend(decode_compact_ipv4_peers(b));
        }
        if let Some(b) = val.dict_get(b"dropped6").and_then(|v| v.as_bytes()) {
            dropped.extend(decode_compact_ipv6_peers(b));
        }
        Ok(Self { added, dropped })
    }
}

pub fn encode_compact_peers(addrs: &[SocketAddr]) -> (Vec<u8>, Vec<u8>) {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in addrs {
        match addr {
            SocketAddr::V4(a) => {
                v4.extend_from_slice(&a.ip().octets());
                v4.extend_from_slice(&a.port().to_be_bytes());
            }
            SocketAddr::V6(a) => {
                v6.extend_from_slice(&a.ip().octets());
                v6.extend_from_slice(&a.port().to_be_bytes());
            }
        }
    }
    (v4, v6)
}

pub fn decode_compact_ipv4_peers(data: &[u8]) -> Vec<SocketAddr> {
    data.chunks_exact(6)
        .filter_map(|c| {
            let ip = Ipv4Addr::new(c[0], c[1], c[2], c[3]);
            let port = u16::from_be_bytes([c[4], c[5]]);
            if port == 0 {
                None
            } else {
                Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
            }
        })
        .collect()
}

pub fn decode_compact_ipv6_peers(data: &[u8]) -> Vec<SocketAddr> {
    data.chunks_exact(18)
        .filter_map(|c| {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&c[0..16]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([c[16], c[17]]);
            if port == 0 {
                None
            } else {
                Some(SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0)))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_handshake_and_metadata_roundtrip() {
        let hs = ExtensionHandshake::for_arcbit(6881, Some(32768), true);
        let decoded = ExtensionHandshake::decode(&hs.encode()).unwrap();
        assert_eq!(decoded, hs);

        let data_msg = MetadataMessage::Data {
            piece: 0,
            total_size: 4,
            data: vec![0xDE, 0xAD, 0xBE, 0xEF],
        };
        assert_eq!(
            MetadataMessage::decode(&data_msg.encode()).unwrap(),
            data_msg
        );

        let pex = PexMessage {
            added: vec!["127.0.0.1:6881".parse().unwrap()],
            dropped: vec!["192.168.1.5:51413".parse().unwrap()],
        };
        assert_eq!(PexMessage::decode(&pex.encode()).unwrap(), pex);
    }
}
