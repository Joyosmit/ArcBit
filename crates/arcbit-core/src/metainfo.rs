//! `.torrent` metainfo parser (BEP-0003/0012/0027), Magnet URI parser (BEP-0009),
//! and `.torrent` builder utility.

use crate::types::{ArcBitError, InfoHash, Result};
use arcbit_bencode::{decode, decode_capturing_key, encode, BencodeValue};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

/// A single file inside a torrent, mapped to its contiguous offset in the piece byte stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative sanitized path inside the save directory.
    pub path: PathBuf,
    /// File size in bytes.
    pub length: u64,
    /// Start offset in the concatenated torrent byte stream.
    pub offset: u64,
}

/// Parsed BitTorrent v1 metainfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentMetainfo {
    pub info_hash: InfoHash,
    /// Exact raw bencoded `info` dictionary bytes (used for BEP-0009 `ut_metadata` serving!).
    pub raw_info: Vec<u8>,
    pub name: String,
    pub piece_length: u32,
    pub piece_hashes: Vec<[u8; 20]>,
    pub total_length: u64,
    pub files: Vec<FileEntry>,
    pub is_multi_file: bool,
    /// Tiered tracker URLs (BEP-0012).
    pub announce_tiers: Vec<Vec<String>>,
    /// BEP-0027 private flag: disables DHT, PEX, and LSD when true.
    pub private: bool,
    pub comment: Option<String>,
    pub created_by: Option<String>,
    pub creation_date: Option<i64>,
}

impl TorrentMetainfo {
    /// Parse a full `.torrent` file from bytes, preserving exact raw `info` bytes for `info_hash`.
    pub fn from_torrent_bytes(data: &[u8]) -> Result<Self> {
        let decoded = decode_capturing_key(data, b"info")?;
        let root = decoded
            .value
            .as_dict()
            .ok_or_else(|| ArcBitError::InvalidMetainfo("root must be a dictionary".into()))?;

        let info_span = decoded
            .target_span
            .ok_or_else(|| ArcBitError::InvalidMetainfo("missing `info` dictionary".into()))?;
        let raw_info = data[info_span].to_vec();
        let info_val = root
            .get(b"info".as_slice())
            .ok_or_else(|| ArcBitError::InvalidMetainfo("missing `info` dictionary".into()))?;

        let mut announce_tiers: Vec<Vec<String>> = Vec::new();
        if let Some(tiers) = root.get(b"announce-list".as_slice()).and_then(|v| v.as_list()) {
            for tier in tiers {
                if let Some(urls) = tier.as_list() {
                    let parsed: Vec<String> = urls
                        .iter()
                        .filter_map(|u| u.as_str().map(str::to_string))
                        .collect();
                    if !parsed.is_empty() {
                        announce_tiers.push(parsed);
                    }
                }
            }
        }
        if let Some(primary) = root.get(b"announce".as_slice()).and_then(|v| v.as_str()) {
            let already_present = announce_tiers
                .iter()
                .any(|t| t.iter().any(|u| u == primary));
            if !already_present {
                announce_tiers.insert(0, vec![primary.to_string()]);
            }
        }

        let comment = root
            .get(b"comment".as_slice())
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let created_by = root
            .get(b"created by".as_slice())
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let creation_date = root
            .get(b"creation date".as_slice())
            .and_then(|v| v.as_int());

        Self::from_raw_info_and_meta(
            raw_info,
            info_val,
            announce_tiers,
            comment,
            created_by,
            creation_date,
        )
    }

    /// Parse metainfo directly from raw BEP-0009 `ut_metadata` `info` dictionary bytes.
    pub fn from_info_bytes(
        raw_info: Vec<u8>,
        expected_hash: Option<InfoHash>,
        announce_tiers: Vec<Vec<String>>,
    ) -> Result<Self> {
        let computed = sha1_hash(&raw_info);
        if let Some(expected) = expected_hash {
            if computed != expected {
                return Err(ArcBitError::InvalidMetainfo(format!(
                    "metadata SHA-1 mismatch: expected {expected}, got {computed}"
                )));
            }
        }
        let info_val = decode(&raw_info)?;
        Self::from_raw_info_and_meta(raw_info, &info_val, announce_tiers, None, None, None)
    }

    fn from_raw_info_and_meta(
        raw_info: Vec<u8>,
        info_val: &BencodeValue,
        announce_tiers: Vec<Vec<String>>,
        comment: Option<String>,
        created_by: Option<String>,
        creation_date: Option<i64>,
    ) -> Result<Self> {
        let info_hash = sha1_hash(&raw_info);
        let info = info_val
            .as_dict()
            .ok_or_else(|| ArcBitError::InvalidMetainfo("`info` must be a dictionary".into()))?;

        let name = info
            .get(b"name".as_slice())
            .and_then(|v| v.as_str())
            .ok_or_else(|| ArcBitError::InvalidMetainfo("missing `info.name`".into()))?
            .to_string();
        let safe_name = sanitize_component(&name)?;

        let piece_length_i64 = info
            .get(b"piece length".as_slice())
            .and_then(|v| v.as_int())
            .ok_or_else(|| ArcBitError::InvalidMetainfo("missing `info.piece length`".into()))?;
        if piece_length_i64 <= 0 || piece_length_i64 > i64::from(u32::MAX) {
            return Err(ArcBitError::InvalidMetainfo(format!(
                "invalid piece length: {piece_length_i64}"
            )));
        }
        let piece_length = piece_length_i64 as u32;

        let pieces_raw = info
            .get(b"pieces".as_slice())
            .and_then(|v| v.as_bytes())
            .ok_or_else(|| ArcBitError::InvalidMetainfo("missing `info.pieces`".into()))?;
        if pieces_raw.is_empty() || pieces_raw.len() % 20 != 0 {
            return Err(ArcBitError::InvalidMetainfo(format!(
                "invalid `info.pieces` byte length: {}",
                pieces_raw.len()
            )));
        }
        let piece_hashes: Vec<[u8; 20]> = pieces_raw
            .chunks_exact(20)
            .map(|c| {
                let mut h = [0u8; 20];
                h.copy_from_slice(c);
                h
            })
            .collect();

        let private = info
            .get(b"private".as_slice())
            .and_then(|v| v.as_int())
            .unwrap_or(0)
            == 1;

        let (files, total_length, is_multi_file) =
            if let Some(file_list) = info.get(b"files".as_slice()).and_then(|v| v.as_list()) {
                let mut entries = Vec::with_capacity(file_list.len());
                let mut offset: u64 = 0;
                for item in file_list {
                    let fdict = item.as_dict().ok_or_else(|| {
                        ArcBitError::InvalidMetainfo("file entry must be a dict".into())
                    })?;
                    let len = fdict
                        .get(b"length".as_slice())
                        .and_then(|v| v.as_int())
                        .ok_or_else(|| {
                            ArcBitError::InvalidMetainfo("missing file `length`".into())
                        })?;
                    if len < 0 {
                        return Err(ArcBitError::InvalidMetainfo("negative file length".into()));
                    }
                    let path_parts = fdict
                        .get(b"path".as_slice())
                        .and_then(|v| v.as_list())
                        .ok_or_else(|| {
                            ArcBitError::InvalidMetainfo("missing file `path`".into())
                        })?;
                    if path_parts.is_empty() {
                        return Err(ArcBitError::InvalidMetainfo("empty file path".into()));
                    }
                    let mut rel_path = PathBuf::from(&safe_name);
                    for part in path_parts {
                        let seg = part.as_str().ok_or_else(|| {
                            ArcBitError::InvalidMetainfo("non-UTF8 file path segment".into())
                        })?;
                        rel_path.push(sanitize_component(seg)?);
                    }
                    let ulen = len as u64;
                    entries.push(FileEntry {
                        path: rel_path,
                        length: ulen,
                        offset,
                    });
                    offset = offset.checked_add(ulen).ok_or_else(|| {
                        ArcBitError::InvalidMetainfo("torrent total size overflow".into())
                    })?;
                }
                (entries, offset, true)
            } else {
                let len = info
                    .get(b"length".as_slice())
                    .and_then(|v| v.as_int())
                    .ok_or_else(|| {
                        ArcBitError::InvalidMetainfo("missing `info.length` or `info.files`".into())
                    })?;
                if len < 0 {
                    return Err(ArcBitError::InvalidMetainfo("negative torrent length".into()));
                }
                let ulen = len as u64;
                (
                    vec![FileEntry {
                        path: PathBuf::from(&safe_name),
                        length: ulen,
                        offset: 0,
                    }],
                    ulen,
                    false,
                )
            };

        let expected_pieces = if total_length == 0 {
            0
        } else {
            total_length.div_ceil(u64::from(piece_length)) as usize
        };
        if expected_pieces > 0 && piece_hashes.len() != expected_pieces {
            return Err(ArcBitError::InvalidMetainfo(format!(
                "piece count mismatch: expected {expected_pieces}, found {}",
                piece_hashes.len()
            )));
        }

        Ok(TorrentMetainfo {
            info_hash,
            raw_info,
            name: safe_name,
            piece_length,
            piece_hashes,
            total_length,
            files,
            is_multi_file,
            announce_tiers,
            private,
            comment,
            created_by,
            creation_date,
        })
    }

    pub fn num_pieces(&self) -> usize {
        self.piece_hashes.len()
    }

    /// Exact byte length of piece `index` (last piece may be shorter).
    pub fn piece_size(&self, index: u32) -> u32 {
        let idx = u64::from(index);
        let pl = u64::from(self.piece_length);
        let start = idx * pl;
        let remaining = self.total_length.saturating_sub(start);
        remaining.min(pl) as u32
    }

    /// Generate a shareable BEP-0009 magnet URI for this torrent.
    pub fn to_magnet_uri(&self) -> String {
        let mut uri = format!(
            "magnet:?xt=urn:btih:{}&dn={}",
            self.info_hash.to_hex(),
            url::form_urlencoded::byte_serialize(self.name.as_bytes()).collect::<String>()
        );
        for tier in &self.announce_tiers {
            for tr in tier {
                uri.push_str("&tr=");
                uri.push_str(
                    &url::form_urlencoded::byte_serialize(tr.as_bytes()).collect::<String>(),
                );
            }
        }
        uri
    }

    /// Re-serialize a full `.torrent` file (preserving exact `raw_info` bytes).
    pub fn to_torrent_bytes(&self) -> Vec<u8> {
        let mut root = BTreeMap::new();
        if let Some(first) = self.announce_tiers.first().and_then(|t| t.first()) {
            root.insert(b"announce".to_vec(), BencodeValue::str_bytes(first));
        }
        if !self.announce_tiers.is_empty() {
            let tiers = self
                .announce_tiers
                .iter()
                .map(|tier| {
                    BencodeValue::List(tier.iter().map(|u| BencodeValue::str_bytes(u)).collect())
                })
                .collect();
            root.insert(b"announce-list".to_vec(), BencodeValue::List(tiers));
        }
        if let Some(ref c) = self.comment {
            root.insert(b"comment".to_vec(), BencodeValue::str_bytes(c));
        }
        if let Some(ref cb) = self.created_by {
            root.insert(b"created by".to_vec(), BencodeValue::str_bytes(cb));
        }
        if let Some(cd) = self.creation_date {
            root.insert(b"creation date".to_vec(), BencodeValue::Int(cd));
        }
        // Decode raw_info so we can embed it; note that for canonical raw_info this is exact,
        // and we also splice raw_info directly for non-canonical preservation.
        let mut out = Vec::new();
        out.push(b'd');
        // Insert keys in sorted order, splicing exact `raw_info` at `b"info"`.
        let mut keys: Vec<Vec<u8>> = root.keys().cloned().collect();
        keys.push(b"info".to_vec());
        keys.sort();
        for k in keys {
            out.extend_from_slice(k.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(&k);
            if k == b"info" {
                out.extend_from_slice(&self.raw_info);
            } else if let Some(v) = root.get(&k) {
                arcbit_bencode::encode_into(v, &mut out);
            }
        }
        out.push(b'e');
        out
    }
}

/// Parsed BEP-0009 Magnet URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MagnetLink {
    pub info_hash: InfoHash,
    pub display_name: Option<String>,
    pub trackers: Vec<String>,
    pub peer_hints: Vec<SocketAddr>,
}

impl MagnetLink {
    pub fn parse(uri: &str) -> Result<Self> {
        let trimmed = uri.trim();
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ArcBitError::InvalidMagnet(format!("malformed URL: {e}")))?;
        if parsed.scheme() != "magnet" {
            return Err(ArcBitError::InvalidMagnet(format!(
                "expected `magnet:` scheme, got `{}`",
                parsed.scheme()
            )));
        }

        let mut info_hash: Option<InfoHash> = None;
        let mut display_name: Option<String> = None;
        let mut trackers: Vec<String> = Vec::new();
        let mut peer_hints: Vec<SocketAddr> = Vec::new();

        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "xt" => {
                    if let Some(hash_str) = v.strip_prefix("urn:btih:") {
                        info_hash = Some(InfoHash::from_str(hash_str)?);
                    }
                }
                "dn" => {
                    if !v.is_empty() {
                        display_name = Some(v.into_owned());
                    }
                }
                "tr" => {
                    if !v.is_empty() && !trackers.iter().any(|t| t == v.as_ref()) {
                        trackers.push(v.into_owned());
                    }
                }
                "x.pe" => {
                    if let Ok(addr) = v.parse::<SocketAddr>() {
                        peer_hints.push(addr);
                    }
                }
                _ => {}
            }
        }

        let info_hash = info_hash.ok_or_else(|| {
            ArcBitError::InvalidMagnet("missing `xt=urn:btih:...` parameter".into())
        })?;

        Ok(MagnetLink {
            info_hash,
            display_name,
            trackers,
            peer_hints,
        })
    }
}

/// Build a valid `.torrent` file (bytes + parsed `TorrentMetainfo`) from a file or directory on disk.
pub fn build_torrent_from_path(
    root: &Path,
    piece_length: u32,
    trackers: Vec<String>,
    private: bool,
) -> Result<(Vec<u8>, TorrentMetainfo)> {
    if piece_length == 0 {
        return Err(ArcBitError::InvalidMetainfo(
            "piece_length must be > 0".into(),
        ));
    }
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ArcBitError::InvalidMetainfo("invalid root path name".into()))?
        .to_string();

    let mut info = BTreeMap::new();
    info.insert(b"name".to_vec(), BencodeValue::str_bytes(&name));
    info.insert(
        b"piece length".to_vec(),
        BencodeValue::Int(i64::from(piece_length)),
    );
    if private {
        info.insert(b"private".to_vec(), BencodeValue::Int(1));
    }

    let mut concatenated = Vec::new();
    if root.is_file() {
        let data = std::fs::read(root)?;
        info.insert(b"length".to_vec(), BencodeValue::Int(data.len() as i64));
        concatenated = data;
    } else if root.is_dir() {
        let mut rel_files = Vec::new();
        collect_files_recursive(root, root, &mut rel_files)?;
        rel_files.sort();
        if rel_files.is_empty() {
            return Err(ArcBitError::InvalidMetainfo(
                "directory contains no files".into(),
            ));
        }
        let mut bencode_files = Vec::with_capacity(rel_files.len());
        for rel in rel_files {
            let full = root.join(&rel);
            let data = std::fs::read(&full)?;
            let mut fdict = BTreeMap::new();
            fdict.insert(b"length".to_vec(), BencodeValue::Int(data.len() as i64));
            let path_parts: Vec<BencodeValue> = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => s.to_str().map(BencodeValue::str_bytes),
                    _ => None,
                })
                .collect();
            fdict.insert(b"path".to_vec(), BencodeValue::List(path_parts));
            bencode_files.push(BencodeValue::Dict(fdict));
            concatenated.extend_from_slice(&data);
        }
        info.insert(b"files".to_vec(), BencodeValue::List(bencode_files));
    } else {
        return Err(ArcBitError::InvalidMetainfo(format!(
            "path does not exist: {}",
            root.display()
        )));
    }

    let mut pieces_bytes = Vec::new();
    for chunk in concatenated.chunks(piece_length as usize) {
        let digest = Sha1::digest(chunk);
        pieces_bytes.extend_from_slice(&digest);
    }
    info.insert(b"pieces".to_vec(), BencodeValue::Bytes(pieces_bytes));

    let mut top = BTreeMap::new();
    if let Some(first) = trackers.first() {
        top.insert(b"announce".to_vec(), BencodeValue::str_bytes(first));
    }
    if !trackers.is_empty() {
        let tiers = trackers
            .iter()
            .map(|u| BencodeValue::List(vec![BencodeValue::str_bytes(u)]))
            .collect();
        top.insert(b"announce-list".to_vec(), BencodeValue::List(tiers));
    }
    top.insert(
        b"created by".to_vec(),
        BencodeValue::str_bytes("ArcBit 0.1.0"),
    );
    top.insert(b"info".to_vec(), BencodeValue::Dict(info));

    let raw_torrent = encode(&BencodeValue::Dict(top));
    let meta = TorrentMetainfo::from_torrent_bytes(&raw_torrent)?;
    Ok((raw_torrent, meta))
}

fn collect_files_recursive(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(base, &path, out)?;
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                out.push(rel.to_path_buf());
            }
        }
    }
    Ok(())
}

/// Reject any path traversal component (`..`, `/`, `\`, drive prefixes, null bytes).
fn sanitize_component(segment: &str) -> Result<String> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains('\0')
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains(':')
    {
        return Err(ArcBitError::UnsafePath(segment.to_string()));
    }
    Ok(segment.to_string())
}

pub fn sha1_hash(data: &[u8]) -> InfoHash {
    let digest = Sha1::digest(data);
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest);
    InfoHash(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_base32_magnets() {
        let raw = [0xABu8; 20];
        let ih = InfoHash(raw);
        let hex_uri = format!(
            "magnet:?xt=urn:btih:{}&dn=Ubuntu+ISO&tr=http%3A%2F%2Ftracker.example.com%2Fannounce&x.pe=127.0.0.1:6881",
            ih.to_hex()
        );
        let m1 = MagnetLink::parse(&hex_uri).unwrap();
        assert_eq!(m1.info_hash, ih);
        assert_eq!(m1.display_name.as_deref(), Some("Ubuntu ISO"));
        assert_eq!(m1.trackers, vec!["http://tracker.example.com/announce"]);
        assert_eq!(m1.peer_hints.len(), 1);

        let b32_uri = format!("magnet:?xt=urn:btih:{}", ih.to_base32());
        let m2 = MagnetLink::parse(&b32_uri).unwrap();
        assert_eq!(m2.info_hash, ih);
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(sanitize_component("..").is_err());
        assert!(sanitize_component("a/b").is_err());
        assert!(sanitize_component("C:evil").is_err());
        assert!(sanitize_component("safe_file.iso").is_ok());
    }
}
