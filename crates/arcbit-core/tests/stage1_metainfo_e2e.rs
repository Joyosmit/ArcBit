//! Stage 1 E2E Verification: `.torrent` creation, exact non-canonical `info_hash` preservation,
//! single-file & multi-file metainfo parsing, Magnet URI hex/Base32 round-trip, and security checks.

use arcbit_core::{build_torrent_from_path, MagnetLink, TorrentMetainfo};
use sha1::{Digest, Sha1};
use std::fs;
use tempfile::tempdir;

#[test]
fn e2e_multi_file_torrent_build_parse_and_magnet_roundtrip() {
    let dir = tempdir().unwrap();
    let payload_dir = dir.path().join("ArcBitTestRelease");
    fs::create_dir_all(payload_dir.join("sub")).unwrap();

    let f1 = vec![0x11u8; 40_000];
    let f2 = vec![0x22u8; 15_000];
    let f3 = vec![0x33u8; 70_000];
    fs::write(payload_dir.join("a_first.bin"), &f1).unwrap();
    fs::write(payload_dir.join("b_mid.bin"), &f2).unwrap();
    fs::write(payload_dir.join("sub").join("c_last.bin"), &f3).unwrap();

    let trackers = vec![
        "http://127.0.0.1:8080/announce".to_string(),
        "udp://127.0.0.1:6969/announce".to_string(),
    ];
    let (raw_bytes, built) =
        build_torrent_from_path(&payload_dir, 32_768, trackers.clone(), false).unwrap();

    // Re-parse from disk bytes
    let torrent_path = dir.path().join("release.torrent");
    fs::write(&torrent_path, &raw_bytes).unwrap();
    let parsed = TorrentMetainfo::from_torrent_bytes(&fs::read(&torrent_path).unwrap()).unwrap();

    assert_eq!(parsed.info_hash, built.info_hash);
    assert_eq!(parsed.name, "ArcBitTestRelease");
    assert!(parsed.is_multi_file);
    assert_eq!(parsed.total_length, 125_000);
    assert_eq!(parsed.files.len(), 3);
    assert_eq!(parsed.files[0].offset, 0);
    assert_eq!(parsed.files[1].offset, 40_000);
    assert_eq!(parsed.files[2].offset, 55_000);
    assert_eq!(parsed.num_pieces(), 4); // ceil(125_000 / 32_768) = 4
    assert_eq!(parsed.piece_size(3), 125_000 - 3 * 32_768);

    // Re-parse from raw BEP-0009 `ut_metadata` info bytes
    let from_info = TorrentMetainfo::from_info_bytes(
        parsed.raw_info.clone(),
        Some(parsed.info_hash),
        parsed.announce_tiers.clone(),
    )
    .unwrap();
    assert_eq!(from_info.info_hash, parsed.info_hash);
    assert_eq!(from_info.files, parsed.files);

    // Magnet round-trip
    let magnet_uri = parsed.to_magnet_uri();
    let magnet = MagnetLink::parse(&magnet_uri).unwrap();
    assert_eq!(magnet.info_hash, parsed.info_hash);
    assert_eq!(magnet.display_name.as_deref(), Some("ArcBitTestRelease"));
    assert_eq!(magnet.trackers, trackers);
}

#[test]
fn e2e_preserves_exact_info_hash_for_non_canonical_torrent() {
    // Construct a `.torrent` whose `info` dictionary has unsorted keys (`pieces` before `name`),
    // mimicking real-world non-canonical torrent generators.
    let piece_hash = [0xAAu8; 20];
    let mut raw_info = Vec::new();
    raw_info.extend_from_slice(b"d6:pieces20:");
    raw_info.extend_from_slice(&piece_hash);
    raw_info.extend_from_slice(b"12:piece lengthi16384e6:lengthi1024e4:name8:test.bine");

    let expected_digest = Sha1::digest(&raw_info);

    let mut raw_torrent = Vec::new();
    raw_torrent.extend_from_slice(b"d8:announce19:http://localhost/an4:info");
    raw_torrent.extend_from_slice(&raw_info);
    raw_torrent.push(b'e');

    let parsed = TorrentMetainfo::from_torrent_bytes(&raw_torrent).unwrap();
    assert_eq!(parsed.info_hash.as_bytes().as_slice(), expected_digest.as_slice());

    // Ensure re-serializing preserves exact raw_info bytes and info_hash
    let reserialized = parsed.to_torrent_bytes();
    let reparsed = TorrentMetainfo::from_torrent_bytes(&reserialized).unwrap();
    assert_eq!(reparsed.info_hash, parsed.info_hash);
}

#[test]
fn e2e_rejects_malicious_path_traversal_torrent() {
    let piece_hash = [0x55u8; 20];
    let mut raw_info = Vec::new();
    raw_info.extend_from_slice(b"d5:filesld6:lengthi10e4:pathl2:..8:evil.txteee");
    raw_info.extend_from_slice(b"4:name4:evil12:piece lengthi16384e6:pieces20:");
    raw_info.extend_from_slice(&piece_hash);
    raw_info.push(b'e');

    let mut raw_torrent = Vec::new();
    raw_torrent.extend_from_slice(b"d4:info");
    raw_torrent.extend_from_slice(&raw_info);
    raw_torrent.push(b'e');

    let err = TorrentMetainfo::from_torrent_bytes(&raw_torrent).unwrap_err();
    assert!(err.to_string().contains("unsafe file path"));
}
