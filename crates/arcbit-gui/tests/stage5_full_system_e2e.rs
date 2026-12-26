//! Stage 5 Full-System E2E Verification:
//! Connects a real headless `ArcBitApp` (GUI + EngineBridge + SessionManager) as a Leecher
//! to a live Seeder `SessionHandle` via an in-process HTTP tracker, applies global speed limits,
//! renders live GUI frames across all inspector tabs while actively downloading, and verifies
//! byte-for-byte file integrity upon reaching `Seeding`.

use arcbit_bencode::{encode, BencodeValue};
use arcbit_core::protocol::encode_compact_peers;
use arcbit_core::{
    build_torrent_from_path, start_session, AddTorrentOptions, DownloadOrder, EngineCommand,
    FilePriority, SessionConfig, TorrentState,
};
use arcbit_gui::state::InspectorTab;
use arcbit_gui::ArcBitApp;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_tracker() -> String {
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
                if let Some(line) = req.lines().next() {
                    if let Some(path) = line.split_whitespace().nth(1) {
                        if let Some(q) = path.split_once('?').map(|(_, q)| q) {
                            for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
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

#[test]
fn e2e_live_gui_downloads_from_seeder_and_renders_telemetry() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let tracker_url = rt.block_on(spawn_tracker());

    // Build payload
    let seeder_dir = tempdir().unwrap();
    let payload_dir = seeder_dir.path().join("ArcBitStage5");
    fs::create_dir_all(&payload_dir).unwrap();
    let content_a: Vec<u8> = (0..96_000).map(|i| ((i * 5) % 251) as u8).collect();
    let content_b: Vec<u8> = (0..64_000).map(|i| ((i * 11) % 251) as u8).collect();
    fs::write(payload_dir.join("part_a.bin"), &content_a).unwrap();
    fs::write(payload_dir.join("part_b.bin"), &content_b).unwrap();

    let (raw_torrent, meta) =
        build_torrent_from_path(&payload_dir, 32_768, vec![tracker_url], false).unwrap();

    // Start Seeder
    let seeder_data = tempdir().unwrap();
    let seeder_cfg = SessionConfig {
        default_save_dir: seeder_dir.path().to_path_buf(),
        bind_host: "127.0.0.1".into(),
        listen_port: 0,
        global_dl_limit: 0,
        global_ul_limit: 0,
        max_peers_per_torrent: 16,
        enable_dht: false,
        enable_dht_bootstrap: false,
        enable_pex: true,
        enable_lsd: false,
        dark_mode: true,
    };
    let seeder = rt
        .block_on(start_session(
            Some(seeder_data.path().to_path_buf()),
            Some(seeder_cfg),
            None,
        ))
        .unwrap();
    seeder.send(EngineCommand::AddTorrentBytes {
        bytes: raw_torrent.clone(),
        options: AddTorrentOptions {
            save_dir: seeder_dir.path().to_path_buf(),
            start_paused: false,
            order: DownloadOrder::RarestFirst,
            file_priorities: vec![FilePriority::Normal; 2],
        },
    });
    // Wait for seeder verification
    for _ in 0..50 {
        if seeder
            .snapshot()
            .torrents
            .iter()
            .any(|t| t.info_hash == meta.info_hash && t.state == TorrentState::Seeding)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Boot real ArcBitApp as Leecher with a global download cap (512 KiB/s)
    let leecher_dl = tempdir().unwrap();
    let leecher_data = tempdir().unwrap();
    let leecher_cfg = SessionConfig {
        default_save_dir: leecher_dl.path().to_path_buf(),
        bind_host: "127.0.0.1".into(),
        listen_port: 0,
        global_dl_limit: 512 * 1024,
        global_ul_limit: 0,
        max_peers_per_torrent: 16,
        enable_dht: false,
        enable_dht_bootstrap: false,
        enable_pex: true,
        enable_lsd: false,
        dark_mode: true,
    };

    let ctx = egui::Context::default();
    let mut app = ArcBitApp::new(
        &ctx,
        Some(leecher_data.path().to_path_buf()),
        Some(leecher_cfg),
        None,
    );

    // Add via Magnet URI to test full metadata + download + UI loop!
    app.bridge.send(EngineCommand::AddMagnet {
        uri: meta.to_magnet_uri(),
        options: AddTorrentOptions {
            save_dir: leecher_dl.path().to_path_buf(),
            start_paused: false,
            order: DownloadOrder::Sequential {
                first_last_first: true,
            },
            file_priorities: vec![],
        },
    });
    app.ui.selected = Some(meta.info_hash);
    app.bridge
        .send(EngineCommand::SelectTorrent(Some(meta.info_hash)));

    let tabs = [
        InspectorTab::General,
        InspectorTab::Pieces,
        InspectorTab::Files,
        InspectorTab::Peers,
        InspectorTab::Trackers,
        InspectorTab::Speed,
    ];
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut reached_seeding = false;
    let mut frame_idx = 0usize;

    while Instant::now() < deadline {
        app.ui.inspector_tab = tabs[frame_idx % tabs.len()];
        let out = ctx.run(egui::RawInput::default(), |ctx| app.render_frame(ctx));
        assert!(!out.shapes.is_empty());
        frame_idx += 1;

        let snap = app.bridge.snapshot();
        if let Some(t) = snap.torrents.iter().find(|t| t.info_hash == meta.info_hash) {
            if t.state == TorrentState::Seeding {
                reached_seeding = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }

    assert!(
        reached_seeding,
        "Live GUI leecher did not reach Seeding in time; snap={:?}",
        app.bridge.snapshot().torrents
    );

    // Verify exact byte-for-byte downloaded files
    assert_eq!(
        fs::read(leecher_dl.path().join("ArcBitStage5/part_a.bin")).unwrap(),
        content_a
    );
    assert_eq!(
        fs::read(leecher_dl.path().join("ArcBitStage5/part_b.bin")).unwrap(),
        content_b
    );

    // Verify final inspector detail snapshot reports 100% verified pieces
    let final_snap = app.bridge.snapshot();
    let detail = final_snap.selected_detail.as_ref().unwrap();
    assert_eq!(detail.verified_pieces, detail.num_pieces);
    assert_eq!(detail.files.len(), 2);

    app.bridge.shutdown();
    rt.block_on(seeder.shutdown());
}
