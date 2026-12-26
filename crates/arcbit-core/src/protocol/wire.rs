//! BEP-0003 Peer Wire Protocol Handshake and length-prefixed message codec.

use crate::types::{ArcBitError, InfoHash, PeerId, Result};
use bytes::{BufMut, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_STRING: &[u8; 19] = b"BitTorrent protocol";
pub const HANDSHAKE_LEN: usize = 68;
/// Guard against maliciously huge frames (max 4 MiB).
pub const MAX_MESSAGE_LEN: u32 = 4 * 1024 * 1024;
/// Standard BitTorrent block size (16 KiB).
pub const BLOCK_SIZE: u32 = 16 * 1024;

/// 68-byte BitTorrent Handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    pub reserved: [u8; 8],
    pub info_hash: InfoHash,
    pub peer_id: PeerId,
}

impl Handshake {
    /// Construct a handshake advertising BEP-0010 Extension Protocol and BEP-0005 DHT support.
    pub fn new(info_hash: InfoHash, peer_id: PeerId, enable_dht: bool) -> Self {
        let mut reserved = [0u8; 8];
        reserved[5] |= 0x10; // BEP-0010 Extension Protocol
        if enable_dht {
            reserved[7] |= 0x01; // BEP-0005 DHT
        }
        Self {
            reserved,
            info_hash,
            peer_id,
        }
    }

    pub fn supports_extensions(&self) -> bool {
        (self.reserved[5] & 0x10) != 0
    }

    pub fn supports_dht(&self) -> bool {
        (self.reserved[7] & 0x01) != 0
    }

    pub fn to_bytes(&self) -> [u8; HANDSHAKE_LEN] {
        let mut buf = [0u8; HANDSHAKE_LEN];
        buf[0] = 19;
        buf[1..20].copy_from_slice(PROTOCOL_STRING);
        buf[20..28].copy_from_slice(&self.reserved);
        buf[28..48].copy_from_slice(self.info_hash.as_bytes());
        buf[48..68].copy_from_slice(self.peer_id.as_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8; HANDSHAKE_LEN]) -> Result<Self> {
        if buf[0] != 19 || &buf[1..20] != PROTOCOL_STRING {
            return Err(ArcBitError::Protocol("invalid BitTorrent handshake header".into()));
        }
        let mut reserved = [0u8; 8];
        reserved.copy_from_slice(&buf[20..28]);
        let mut ih = [0u8; 20];
        ih.copy_from_slice(&buf[28..48]);
        let mut pid = [0u8; 20];
        pid.copy_from_slice(&buf[48..68]);
        Ok(Self {
            reserved,
            info_hash: InfoHash(ih),
            peer_id: PeerId(pid),
        })
    }

    pub async fn write_to<W: AsyncWrite + Unpin>(&self, w: &mut W) -> Result<()> {
        w.write_all(&self.to_bytes()).await?;
        w.flush().await?;
        Ok(())
    }

    pub async fn read_from<R: AsyncRead + Unpin>(r: &mut R) -> Result<Self> {
        let mut buf = [0u8; HANDSHAKE_LEN];
        r.read_exact(&mut buf).await?;
        Self::from_bytes(&buf)
    }
}

/// BitTorrent Peer Wire Protocol message (BEP-0003 + BEP-0005 Port + BEP-0010 Extended).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerMessage {
    KeepAlive,
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    Have(u32),
    Bitfield(Vec<u8>),
    Request {
        index: u32,
        begin: u32,
        length: u32,
    },
    Piece {
        index: u32,
        begin: u32,
        block: Vec<u8>,
    },
    Cancel {
        index: u32,
        begin: u32,
        length: u32,
    },
    Port(u16),
    Extended {
        ext_id: u8,
        payload: Vec<u8>,
    },
}

impl PeerMessage {
    pub fn encode(&self) -> BytesMut {
        let mut buf = BytesMut::new();
        match self {
            PeerMessage::KeepAlive => {
                buf.put_u32(0);
            }
            PeerMessage::Choke => {
                buf.put_u32(1);
                buf.put_u8(0);
            }
            PeerMessage::Unchoke => {
                buf.put_u32(1);
                buf.put_u8(1);
            }
            PeerMessage::Interested => {
                buf.put_u32(1);
                buf.put_u8(2);
            }
            PeerMessage::NotInterested => {
                buf.put_u32(1);
                buf.put_u8(3);
            }
            PeerMessage::Have(idx) => {
                buf.put_u32(5);
                buf.put_u8(4);
                buf.put_u32(*idx);
            }
            PeerMessage::Bitfield(bits) => {
                buf.put_u32((1 + bits.len()) as u32);
                buf.put_u8(5);
                buf.put_slice(bits);
            }
            PeerMessage::Request {
                index,
                begin,
                length,
            } => {
                buf.put_u32(13);
                buf.put_u8(6);
                buf.put_u32(*index);
                buf.put_u32(*begin);
                buf.put_u32(*length);
            }
            PeerMessage::Piece {
                index,
                begin,
                block,
            } => {
                buf.put_u32((9 + block.len()) as u32);
                buf.put_u8(7);
                buf.put_u32(*index);
                buf.put_u32(*begin);
                buf.put_slice(block);
            }
            PeerMessage::Cancel {
                index,
                begin,
                length,
            } => {
                buf.put_u32(13);
                buf.put_u8(8);
                buf.put_u32(*index);
                buf.put_u32(*begin);
                buf.put_u32(*length);
            }
            PeerMessage::Port(port) => {
                buf.put_u32(3);
                buf.put_u8(9);
                buf.put_u16(*port);
            }
            PeerMessage::Extended { ext_id, payload } => {
                buf.put_u32((2 + payload.len()) as u32);
                buf.put_u8(20);
                buf.put_u8(*ext_id);
                buf.put_slice(payload);
            }
        }
        buf
    }

    pub async fn write_to<W: AsyncWrite + Unpin>(&self, w: &mut W) -> Result<()> {
        let encoded = self.encode();
        w.write_all(&encoded).await?;
        Ok(())
    }

    pub async fn read_from<R: AsyncRead + Unpin>(r: &mut R) -> Result<Self> {
        let len = r.read_u32().await?;
        if len == 0 {
            return Ok(PeerMessage::KeepAlive);
        }
        if len > MAX_MESSAGE_LEN {
            return Err(ArcBitError::Protocol(format!(
                "message too large: {len} bytes"
            )));
        }
        let id = r.read_u8().await?;
        let body_len = (len - 1) as usize;
        let mut body = vec![0u8; body_len];
        if body_len > 0 {
            r.read_exact(&mut body).await?;
        }

        match id {
            0 => Ok(PeerMessage::Choke),
            1 => Ok(PeerMessage::Unchoke),
            2 => Ok(PeerMessage::Interested),
            3 => Ok(PeerMessage::NotInterested),
            4 => {
                if body.len() != 4 {
                    return Err(ArcBitError::Protocol("invalid Have length".into()));
                }
                Ok(PeerMessage::Have(u32::from_be_bytes(
                    body[0..4].try_into().unwrap(),
                )))
            }
            5 => Ok(PeerMessage::Bitfield(body)),
            6 => {
                if body.len() != 12 {
                    return Err(ArcBitError::Protocol("invalid Request length".into()));
                }
                Ok(PeerMessage::Request {
                    index: u32::from_be_bytes(body[0..4].try_into().unwrap()),
                    begin: u32::from_be_bytes(body[4..8].try_into().unwrap()),
                    length: u32::from_be_bytes(body[8..12].try_into().unwrap()),
                })
            }
            7 => {
                if body.len() < 8 {
                    return Err(ArcBitError::Protocol("invalid Piece length".into()));
                }
                Ok(PeerMessage::Piece {
                    index: u32::from_be_bytes(body[0..4].try_into().unwrap()),
                    begin: u32::from_be_bytes(body[4..8].try_into().unwrap()),
                    block: body[8..].to_vec(),
                })
            }
            8 => {
                if body.len() != 12 {
                    return Err(ArcBitError::Protocol("invalid Cancel length".into()));
                }
                Ok(PeerMessage::Cancel {
                    index: u32::from_be_bytes(body[0..4].try_into().unwrap()),
                    begin: u32::from_be_bytes(body[4..8].try_into().unwrap()),
                    length: u32::from_be_bytes(body[8..12].try_into().unwrap()),
                })
            }
            9 => {
                if body.len() != 2 {
                    return Err(ArcBitError::Protocol("invalid Port length".into()));
                }
                Ok(PeerMessage::Port(u16::from_be_bytes([body[0], body[1]])))
            }
            20 => {
                if body.is_empty() {
                    return Err(ArcBitError::Protocol("empty Extended message".into()));
                }
                Ok(PeerMessage::Extended {
                    ext_id: body[0],
                    payload: body[1..].to_vec(),
                })
            }
            other => Err(ArcBitError::Protocol(format!(
                "unknown peer message id {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn handshake_and_messages_roundtrip() {
        let hs = Handshake::new(InfoHash([7u8; 20]), PeerId::generate(), true);
        assert!(hs.supports_extensions());
        assert!(hs.supports_dht());
        let parsed = Handshake::from_bytes(&hs.to_bytes()).unwrap();
        assert_eq!(parsed, hs);

        let msgs = vec![
            PeerMessage::KeepAlive,
            PeerMessage::Choke,
            PeerMessage::Unchoke,
            PeerMessage::Interested,
            PeerMessage::NotInterested,
            PeerMessage::Have(42),
            PeerMessage::Bitfield(vec![0b1010_0000]),
            PeerMessage::Request {
                index: 1,
                begin: 16384,
                length: 16384,
            },
            PeerMessage::Piece {
                index: 1,
                begin: 0,
                block: vec![1, 2, 3, 4],
            },
            PeerMessage::Cancel {
                index: 1,
                begin: 0,
                length: 16384,
            },
            PeerMessage::Port(6881),
            PeerMessage::Extended {
                ext_id: 0,
                payload: b"d1:md11:ut_metadatai1eee".to_vec(),
            },
        ];

        let mut wire = Vec::new();
        for m in &msgs {
            m.write_to(&mut wire).await.unwrap();
        }
        let mut cursor = Cursor::new(wire);
        for expected in msgs {
            let decoded = PeerMessage::read_from(&mut cursor).await.unwrap();
            assert_eq!(decoded, expected);
        }
    }
}
