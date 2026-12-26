//! Stage 3 Full Localhost Swarm E2E Verification:
//! - Scenario A: `.torrent` full multi-file download + seeding via local HTTP tracker.
//! - Scenario B: Magnet link (BEP-0009 `ut_metadata`) + Sequential (`first_last_first`) download.
//! - Scenario C: Selective file download (`FilePriority::Skip`) with `.arcbit.parts` boundary file.
//! - Scenario D: Fast-resume persistence across clean Session restart.

use arcbit_bencode::{encode, BencodeValue};
use arcbit_core::protocol::encode_compact_peers;
use arcbit_core::{
    build_torrent_from_path, start_session, AddTorrentOptions, DownloadOrder, EngineCommand,
    FilePriority, InfoHash, SessionConfig, TorrentState,
};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// In-process real HTTP tracker storing announced peers per port on 127.0.0.1.
async fn spawn_local_http_tracker() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let peers: Arc<Mutex<HashSet<SocketAddr>>> = Arc::new(Mutex::new(HashSet::new()));

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let peers = peers.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                if let Some(first_line) = req.lines().next() {
                    if let Some(path) = first_line.split_whitespace().nth(1) {
                        if let Some(query) = path.split_once('?').map(|(_, q)| q) {
                            for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
                                if k == "port" {
                                    if let Ok(port) = v.parse::<u16>() {
                                        if port > 0 {
                                            peers
                                                .lock()
                                                .unwrap()
                                                .insert(SocketAddr::from(([127, 0, 0, 1], port)));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let list: Vec<SocketAddr> = peers.lock().unwrap().iter().copied().collect();
                let (compact4, _) = encode_compact_peers(&list);
                let mut dict = BTreeMap::new();
                dict.insert(b"interval".to_vec(), BencodeValue::Int(15));
                dict.insert(b"complete".to_vec(), BencodeValue::Int(1));
                dict.insert(b"incomplete".to_vec(), BencodeValue::Int(1));
                dict.insert(b"peers".to_vec(), BencodeValue::Bytes(compact4));
                let body = encode(&BencodeValue::Dict(dict));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    format!("http://{addr}/announce")
}

fn test_config(save_dir: std::path::PathBuf) -> SessionConfig {
    SessionConfig {
        default_save_dir: save_dir,
        bind_host: "127.0.0.1".to_string(),
        listen_port: 0, // ephemeral OS port
        global_dl_limit: 0,
        global_ul_limit: 0,
        max_peers_per_torrent: 32,
        enable_dht: false,
        enable_dht_bootstrap: false,
        enable_pex: true,
        enable_lsd: false,
        dark_mode: true,
    }
}

async fn wait_for_seeding(
    session: &arcbit_core::SessionHandle,
    info_hash: InfoHash,
    max_secs: u64,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(max_secs);
    while tokio::time::Instant::now() < deadline {
        let snap = session.snapshot();
        if let Some(t) = snap.torrents.iter().find(|t| t.info_hash == info_hash) {
            if t.state == TorrentState::Seeding {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let snap = session.snapshot();
    panic!(
        "Timed out waiting for {info_hash} to reach Seeding; snapshot={:?}",
        snap.torrents
    );
}

#[tokio::test]
async fn e2e_full_swarm_torrent_magnet_selective_and_fast_resume() {
    let tracker_url = spawn_local_http_tracker().await;

    // Create 3-file payload (~220 KiB across 7 pieces of 32 KiB)
    let seeder_root = tempdir().unwrap();
    let payload_dir = seeder_root.path().join("ArcBitPayload");
    fs::create_dir_all(payload_dir.join("docs")).unwrap();

    let f0: Vec<u8> = (0..80_000).map(|i| (i % 251) as u8).collect();
    let f1: Vec<u8> = (0..30_000).map(|i| ((i * 3) % 251) as u8).collect();
    let f2: Vec<u8> = (0..110_000).map(|i| ((i * 7) % 251) as u8).collect();
    fs::write(payload_dir.join("0_alpha.bin"), &f0).unwrap();
    fs::write(payload_dir.join("1_skip_me.bin"), &f1).unwrap();
    fs::write(payload_dir.join("docs").join("2_omega.bin"), &f2).unwrap();

    let (raw_torrent, meta) =
        build_torrent_from_path(&payload_dir, 32_768, vec![tracker_url.clone()], false).unwrap();

    // Start Seeder Session A
    let seeder_data = tempdir().unwrap();
    let seeder = start_session(
        Some(seeder_data.path().to_path_buf()),
        Some(test_config(seeder_root.path().to_path_buf())),
        None,
    )
    .await
    .unwrap();
    seeder.send(EngineCommand::AddTorrentBytes {
        bytes: raw_torrent.clone(),
        options: AddTorrentOptions {
            save_dir: seeder_root.path().to_path_buf(),
            start_paused: false,
            order: DownloadOrder::RarestFirst,
            file_priorities: vec![FilePriority::Normal; 3],
        },
    });
    wait_for_seeding(&seeder, meta.info_hash, 10).await;

    // ------------------------------------------------------------------
    // Scenario A: Leecher B downloads via `.torrent` + local HTTP tracker
    // ------------------------------------------------------------------
    let leecher_b_dl = tempdir().unwrap();
    let leecher_b_data = tempdir().unwrap();
    let leecher_b = start_session(
        Some(leecher_b_data.path().to_path_buf()),
        Some(test_config(leecher_b_dl.path().to_path_buf())),
        None,
    )
    .await
    .unwrap();
    leecher_b.send(EngineCommand::AddTorrentBytes {
        bytes: raw_torrent.clone(),
        options: AddTorrentOptions {
            save_dir: leecher_b_dl.path().to_path_buf(),
            start_paused: false,
            order: DownloadOrder::RarestFirst,
            file_priorities: vec![FilePriority::Normal; 3],
        },
    });
    wait_for_seeding(&leecher_b, meta.info_hash, 15).await;

    assert_eq!(
        fs::read(leecher_b_dl.path().join("ArcBitPayload/0_alpha.bin")).unwrap(),
        f0
    );
    assert_eq!(
        fs::read(leecher_b_dl.path().join("ArcBitPayload/1_skip_me.bin")).unwrap(),
        f1
    );
    assert_eq!(
        fs::read(leecher_b_dl.path().join("ArcBitPayload/docs/2_omega.bin")).unwrap(),
        f2
    );

    // ------------------------------------------------------------------
    // Scenario B: Leecher C downloads via Magnet Link (BEP-0009) + Sequential
    // ------------------------------------------------------------------
    let leecher_c_dl = tempdir().unwrap();
    let leecher_c_data = tempdir().unwrap();
    let leecher_c = start_session(
        Some(leecher_c_data.path().to_path_buf()),
        Some(test_config(leecher_c_dl.path().to_path_buf())),
        None,
    )
    .await
    .unwrap();
    leecher_c.send(EngineCommand::AddMagnet {
        uri: meta.to_magnet_uri(),
        options: AddTorrentOptions {
            save_dir: leecher_c_dl.path().to_path_buf(),
            start_paused: false,
            order: DownloadOrder::Sequential {
                first_last_first: true,
            },
            file_priorities: vec![],
        },
    });
    wait_for_seeding(&leecher_c, meta.info_hash, 15).await;

    assert_eq!(
        fs::read(leecher_c_dl.path().join("ArcBitPayload/0_alpha.bin")).unwrap(),
        f0
    );
    assert_eq!(
        fs::read(leecher_c_dl.path().join("ArcBitPayload/docs/2_omega.bin")).unwrap(),
        f2
    );

    // ------------------------------------------------------------------
    // Scenario C: Leecher D skips file #1 (`1_skip_me.bin`) via FilePriority::Skip
    // ------------------------------------------------------------------
    let leecher_d_dl = tempdir().unwrap();
    let leecher_d_data = tempdir().unwrap();
    let leecher_d = start_session(
        Some(leecher_d_data.path().to_path_buf()),
        Some(test_config(leecher_d_dl.path().to_path_buf())),
        None,
    )
    .await
    .unwrap();
    leecher_d.send(EngineCommand::AddTorrentBytes {
        bytes: raw_torrent.clone(),
        options: AddTorrentOptions {
            save_dir: leecher_d_dl.path().to_path_buf(),
            start_paused: false,
            order: DownloadOrder::RarestFirst,
            file_priorities: vec![
                FilePriority::High,
                FilePriority::Skip,
                FilePriority::Normal,
            ],
        },
    });
    wait_for_seeding(&leecher_d, meta.info_hash, 15).await;

    assert_eq!(
        fs::read(leecher_d_dl.path().join("ArcBitPayload/0_alpha.bin")).unwrap(),
        f0
    );
    assert!(
        !leecher_d_dl
            .path()
            .join("ArcBitPayload/1_skip_me.bin")
            .exists(),
        "Skipped file must NOT be created on disk!"
    );
    assert_eq!(
        fs::read(leecher_d_dl.path().join("ArcBitPayload/docs/2_omega.bin")).unwrap(),
        f2
    );

    // ------------------------------------------------------------------
    // Scenario D: Fast-Resume Persistence across clean Session restart
    // ------------------------------------------------------------------
    leecher_b.shutdown().await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    let leecher_b_restarted = start_session(
        Some(leecher_b_data.path().to_path_buf()),
        Some(test_config(leecher_b_dl.path().to_path_buf())),
        None,
    )
    .await
    .unwrap();
    wait_for_seeding(&leecher_b_restarted, meta.info_hash, 5).await;
    let snap = leecher_b_restarted.snapshot();
    let restored = snap
        .torrents
        .iter()
        .find(|t| t.info_hash == meta.info_hash)
        .unwrap();
    assert!((restored.progress - 1.0).abs() < 0.001);

    seeder.shutdown().await;
    leecher_c.shutdown().await;
    leecher_d.shutdown().await;
    leecher_b_restarted.shutdown().await;
}
