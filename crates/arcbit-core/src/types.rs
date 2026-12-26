//! Core BitTorrent domain primitives and error types.

use rand::Rng;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, ArcBitError>;

#[derive(Debug, Error)]
pub enum ArcBitError {
    #[error("bencode error: {0}")]
    Bencode(#[from] arcbit_bencode::BencodeError),
    #[error("invalid metainfo: {0}")]
    InvalidMetainfo(String),
    #[error("invalid magnet link: {0}")]
    InvalidMagnet(String),
    #[error("invalid info hash: {0}")]
    InvalidInfoHash(String),
    #[error("unsafe file path in torrent: {0}")]
    UnsafePath(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("tracker error: {0}")]
    Tracker(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("torrent not found: {0}")]
    NotFound(InfoHash),
}

/// 20-byte SHA-1 BitTorrent v1 InfoHash.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InfoHash(pub [u8; 20]);

impl InfoHash {
    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(40);
        for b in &self.0 {
            use fmt::Write;
            let _ = write!(&mut s, "{:02x}", b);
        }
        s
    }

    pub fn short_hex(&self) -> String {
        self.to_hex()[..12].to_string()
    }

    /// Encode as RFC 4648 Base32 (32 uppercase characters, used in legacy magnet links).
    pub fn to_base32(&self) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut out = String::with_capacity(32);
        let mut buffer: u32 = 0;
        let mut bits: u8 = 0;
        for &byte in &self.0 {
            buffer = (buffer << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                let idx = ((buffer >> bits) & 0x1F) as usize;
                out.push(ALPHABET[idx] as char);
            }
        }
        out
    }

    pub fn from_hex(hex: &str) -> Result<Self> {
        let hex = hex.trim();
        if hex.len() != 40 {
            return Err(ArcBitError::InvalidInfoHash(format!(
                "expected 40 hex chars, got {}",
                hex.len()
            )));
        }
        let mut bytes = [0u8; 20];
        for i in 0..20 {
            bytes[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
                .map_err(|_| ArcBitError::InvalidInfoHash(format!("invalid hex at byte {i}")))?;
        }
        Ok(InfoHash(bytes))
    }

    pub fn from_base32(b32: &str) -> Result<Self> {
        let b32 = b32.trim().to_ascii_uppercase();
        if b32.len() != 32 {
            return Err(ArcBitError::InvalidInfoHash(format!(
                "expected 32 base32 chars, got {}",
                b32.len()
            )));
        }
        let mut out = [0u8; 20];
        let mut buffer: u32 = 0;
        let mut bits: u8 = 0;
        let mut out_idx = 0;
        for ch in b32.bytes() {
            let val: u32 = match ch {
                b'A'..=b'Z' => u32::from(ch - b'A'),
                b'2'..=b'7' => u32::from(ch - b'2') + 26,
                _ => {
                    return Err(ArcBitError::InvalidInfoHash(format!(
                        "invalid base32 char '{}'",
                        ch as char
                    )));
                }
            };
            buffer = (buffer << 5) | val;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                out[out_idx] = ((buffer >> bits) & 0xFF) as u8;
                out_idx += 1;
            }
        }
        Ok(InfoHash(out))
    }

    /// Percent-encode raw 20 bytes for HTTP tracker query strings (BEP-0003).
    pub fn url_encode(&self) -> String {
        percent_encode_bytes(&self.0)
    }
}

impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InfoHash({})", self.to_hex())
    }
}

impl FromStr for InfoHash {
    type Err = ArcBitError;
    fn from_str(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        match trimmed.len() {
            40 => InfoHash::from_hex(trimmed),
            32 => InfoHash::from_base32(trimmed),
            n => Err(ArcBitError::InvalidInfoHash(format!(
                "expected 40-char hex or 32-char base32, got length {n}"
            ))),
        }
    }
}

impl Serialize for InfoHash {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for InfoHash {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        InfoHash::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// 20-byte Peer ID using Azureus-style prefix `-AB0100-` + 12 random alphanumeric bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerId(pub [u8; 20]);

impl PeerId {
    pub fn generate() -> Self {
        const CHARSET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let mut id = [0u8; 20];
        id[..8].copy_from_slice(b"-AB0100-");
        let mut rng = rand::rng();
        for b in &mut id[8..] {
            *b = CHARSET[rng.random_range(0..CHARSET.len())];
        }
        PeerId(id)
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    pub fn url_encode(&self) -> String {
        percent_encode_bytes(&self.0)
    }

    /// Best-effort human-readable client name from an Azureus-style peer ID (`-XX1234-...`).
    pub fn client_name(&self) -> String {
        if self.0[0] == b'-' && self.0[7] == b'-' {
            let code = &self.0[1..3];
            let ver = std::str::from_utf8(&self.0[3..7]).unwrap_or("????");
            let name = match code {
                b"AB" => "ArcBit",
                b"qB" => "qBittorrent",
                b"TR" => "Transmission",
                b"UT" => "uTorrent",
                b"DE" => "Deluge",
                b"LT" | b"lt" => "libtorrent",
                b"AZ" => "Vuze",
                b"BT" => "BitTorrent",
                b"RQ" => "rqbit",
                _ => return format!("{} {}", String::from_utf8_lossy(code), ver),
            };
            format!("{name} {ver}")
        } else {
            "Unknown".to_string()
        }
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", String::from_utf8_lossy(&self.0))
    }
}

/// Per-file download priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
pub enum FilePriority {
    Skip = 0,
    Low = 1,
    #[default]
    Normal = 2,
    High = 3,
}

impl FilePriority {
    pub fn label(self) -> &'static str {
        match self {
            FilePriority::Skip => "Skip",
            FilePriority::Low => "Low",
            FilePriority::Normal => "Normal",
            FilePriority::High => "High",
        }
    }
}

/// Piece selection strategy per torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadOrder {
    RarestFirst,
    Sequential { first_last_first: bool },
}

impl Default for DownloadOrder {
    fn default() -> Self {
        DownloadOrder::RarestFirst
    }
}

/// High-level lifecycle state of a torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TorrentState {
    FetchingMetadata,
    Checking { progress: u8 },
    Downloading,
    Seeding,
    Paused,
    Error(String),
}

impl TorrentState {
    pub fn label(&self) -> &'static str {
        match self {
            TorrentState::FetchingMetadata => "Metadata",
            TorrentState::Checking { .. } => "Checking",
            TorrentState::Downloading => "Downloading",
            TorrentState::Seeding => "Seeding",
            TorrentState::Paused => "Paused",
            TorrentState::Error(_) => "Error",
        }
    }
}

/// Percent-encode arbitrary bytes for BitTorrent HTTP tracker queries per BEP-0003.
pub fn percent_encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use fmt::Write;
            let _ = write!(&mut out, "%{:02X}", b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_hash_hex_and_base32_roundtrip() {
        let raw: [u8; 20] = [
            0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98,
        ];
        let ih = InfoHash(raw);
        assert_eq!(InfoHash::from_str(&ih.to_hex()).unwrap(), ih);
        assert_eq!(InfoHash::from_str(&ih.to_base32()).unwrap(), ih);
    }

    #[test]
    fn peer_id_identifies_arcbit() {
        let pid = PeerId::generate();
        assert!(pid.client_name().starts_with("ArcBit 0100"));
    }
}
