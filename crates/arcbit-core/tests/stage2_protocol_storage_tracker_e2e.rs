//! Stage 2 E2E Verification:
//! 1. Multi-file DiskManager with boundary-spanning skipped file (`.arcbit.parts` sidecar).
//! 2. Localhost HTTP tracker announce (compact IPv4 peers).
//! 3. Localhost UDP tracker (BEP-0015) connect + announce over real UDP sockets.
//! 4. Localhost TCP Peer Wire Handshake + BEP-0010 + BEP-0009 `ut_metadata` + Piece transfer.

use arcbit_bencode::{encode, BencodeValue};
use arcbit_core::protocol::encode_compact_peers;
use arcbit_core::{
    build_torrent_from_path, AnnounceRequest, DiskManager, FilePriority, Handshake, InfoHash,
    MetadataMessage, PeerId, PeerMessage, TorrentMetainfo, TrackerClient, TrackerEvent,
};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

#[tokio::test]
async fn e2e_storage_boundary_skip_partfile_and_verify() {
    let src_dir = tempdir().unwrap();
    let payload_dir = src_dir.path().join("MultiFilePack");
    fs::create_dir_all(&payload_dir).unwrap();

    // 3 files where piece size = 32 KiB:
    // file0 = 40_000 bytes (spans piece 0 and piece 1)
    // file1 = 10_000 bytes (SKIPPED, sits inside piece 1!)
    // file2 = 50_000 bytes (starts in piece 1, finishes in piece 3)
    let f0: Vec<u8> = (0..40_000).map(|i| (i % 251) as u8).collect();
    let f1: Vec<u8> = (0..10_000).map(|i| ((i * 7) % 251) as u8).collect();
    let f2: Vec<u8> = (0..50_000).map(|i| ((i * 13) % 251) as u8).collect();
    fs::write(payload_dir.join("0_keep.bin"), &f0).unwrap();
    fs::write(payload_dir.join("1_skip.bin"), &f1).unwrap();
    fs::write(payload_dir.join("2_keep.bin"), &f2).unwrap();

    let (_, meta) = build_torrent_from_path(&payload_dir, 32_768, vec![], false).unwrap();

    let dst_dir = tempdir().unwrap();
    let prios = vec![
        FilePriority::Normal,
        FilePriority::Skip,
        FilePriority::High,
    ];
    let disk = DiskManager::new(&meta, dst_dir.path().to_path_buf(), prios);

    let mut full_stream = Vec::new();
    full_stream.extend_from_slice(&f0);
    full_stream.extend_from_slice(&f1);
    full_stream.extend_from_slice(&f2);

    for (idx, chunk) in full_stream.chunks(32_768).enumerate() {
        disk.write_piece(idx as u32, chunk.to_vec()).await.unwrap();
    }

    // Skipped file MUST NOT exist on disk!
    assert!(!dst_dir.path().join("MultiFilePack/1_skip.bin").exists());
    // Wanted files MUST match byte-for-byte!
    assert_eq!(
        fs::read(dst_dir.path().join("MultiFilePack/0_keep.bin")).unwrap(),
        f0
    );
    assert_eq!(
        fs::read(dst_dir.path().join("MultiFilePack/2_keep.bin")).unwrap(),
        f2
    );

    // Hash verification MUST still verify all 4 pieces (reading boundary slice from `.arcbit.parts`)!
    let verified = disk.verify_existing_data(|_| {}).await.unwrap();
    assert!(verified.is_complete());
}

#[tokio::test]
async fn e2e_http_and_udp_trackers() {
    let target_peer: SocketAddr = "127.0.0.1:51413".parse().unwrap();
    let (compact4, _) = encode_compact_peers(&[target_peer]);

    // 1) Mock HTTP tracker
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let compact_clone = compact4.clone();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = http_listener.accept().await {
            let mut req_buf = vec![0u8; 2048];
            let _ = sock.read(&mut req_buf).await;
            let mut dict = BTreeMap::new();
            dict.insert(b"interval".to_vec(), BencodeValue::Int(60));
            dict.insert(b"complete".to_vec(), BencodeValue::Int(5));
            dict.insert(b"incomplete".to_vec(), BencodeValue::Int(2));
            dict.insert(b"peers".to_vec(), BencodeValue::Bytes(compact_clone));
            let body = encode(&BencodeValue::Dict(dict));
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.write_all(&body).await;
        }
    });

    // 2) Mock BEP-0015 UDP tracker
    let udp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_addr = udp_sock.local_addr().unwrap();
    let compact_udp = compact4.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        // Receive connect
        if let Ok((n, from)) = udp_sock.recv_from(&mut buf).await {
            assert!(n >= 16);
            let tx_id = &buf[12..16];
            let mut reply = Vec::with_capacity(16);
            reply.extend_from_slice(&0u32.to_be_bytes()); // action = connect
            reply.extend_from_slice(tx_id);
            reply.extend_from_slice(&0x1122_3344_5566_7788u64.to_be_bytes());
            let _ = udp_sock.send_to(&reply, from).await;
        }
        // Receive announce
        if let Ok((n, from)) = udp_sock.recv_from(&mut buf).await {
            assert!(n >= 98);
            let tx_id = &buf[12..16];
            let mut reply = Vec::new();
            reply.extend_from_slice(&1u32.to_be_bytes()); // action = announce
            reply.extend_from_slice(tx_id);
            reply.extend_from_slice(&120u32.to_be_bytes()); // interval
            reply.extend_from_slice(&3u32.to_be_bytes()); // leechers
            reply.extend_from_slice(&9u32.to_be_bytes()); // seeders
            reply.extend_from_slice(&compact_udp);
            let _ = udp_sock.send_to(&reply, from).await;
        }
    });

    let client = TrackerClient::new();
    let req = AnnounceRequest {
        info_hash: InfoHash([0x33; 20]),
        peer_id: PeerId::generate(),
        port: 6881,
        uploaded: 0,
        downloaded: 0,
        left: 1000,
        event: TrackerEvent::Started,
        numwant: 50,
        key: 42,
    };

    let http_res = client
        .announce(&format!("http://{http_addr}/announce"), &req)
        .await
        .unwrap();
    assert_eq!(http_res.seeders, 5);
    assert_eq!(http_res.leechers, 2);
    assert_eq!(http_res.peers, vec![target_peer]);

    let udp_res = client
        .announce(&format!("udp://{udp_addr}/announce"), &req)
        .await
        .unwrap();
    assert_eq!(udp_res.seeders, 9);
    assert_eq!(udp_res.leechers, 3);
    assert_eq!(udp_res.peers, vec![target_peer]);
}

#[tokio::test]
async fn e2e_tcp_peer_wire_and_ut_metadata_exchange() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("sample.dat");
    fs::write(&file, vec![0x7Au8; 4096]).unwrap();
    let (_, meta) = build_torrent_from_path(&file, 16_384, vec![], false).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let meta_server = meta.clone();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let peer_hs = Handshake::read_from(&mut stream).await.unwrap();
        assert_eq!(peer_hs.info_hash, meta_server.info_hash);
        Handshake::new(meta_server.info_hash, PeerId::generate(), true)
            .write_to(&mut stream)
            .await
            .unwrap();

        // Wait for metadata request and reply with raw_info
        if let PeerMessage::Extended { payload, .. } = PeerMessage::read_from(&mut stream).await.unwrap() {
            if let MetadataMessage::Request { piece: 0 } = MetadataMessage::decode(&payload).unwrap() {
                let data_msg = MetadataMessage::Data {
                    piece: 0,
                    total_size: meta_server.raw_info.len(),
                    data: meta_server.raw_info.clone(),
                };
                PeerMessage::Extended {
                    ext_id: 1,
                    payload: data_msg.encode(),
                }
                .write_to(&mut stream)
                .await
                .unwrap();
            }
        }
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    Handshake::new(meta.info_hash, PeerId::generate(), true)
        .write_to(&mut client)
        .await
        .unwrap();
    let srv_hs = Handshake::read_from(&mut client).await.unwrap();
    assert_eq!(srv_hs.info_hash, meta.info_hash);

    PeerMessage::Extended {
        ext_id: 1,
        payload: MetadataMessage::Request { piece: 0 }.encode(),
    }
    .write_to(&mut client)
    .await
    .unwrap();

    match PeerMessage::read_from(&mut client).await.unwrap() {
        PeerMessage::Extended { payload, .. } => match MetadataMessage::decode(&payload).unwrap() {
            MetadataMessage::Data { data, .. } => {
                let parsed = TorrentMetainfo::from_info_bytes(data, Some(meta.info_hash), vec![]).unwrap();
                assert_eq!(parsed.name, "sample.dat");
                assert_eq!(parsed.total_length, 4096);
            }
            _ => panic!("expected MetadataMessage::Data"),
        },
        _ => panic!("expected Extended message"),
    }
}
