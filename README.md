# ArcBit

**ArcBit** is a fast, ad-free, ultra-lightweight, cross-platform (**Windows, macOS, Linux**) BitTorrent client written entirely in **Rust**.

Built from the ground up with a custom pure-Rust async BitTorrent engine and a native GPU-light desktop GUI (`eframe`/`egui`) — zero Electron/WebView overhead, zero ads, zero telemetry, and smooth performance even on PCs without a dedicated GPU.

---

## Features

### Custom Pure-Rust BitTorrent Engine (`arcbit-bencode` + `arcbit-core`)
- **`.torrent` & Magnet Links (BEP-0009)**: Full v1 `.torrent` parsing with byte-exact raw `info_hash` preservation (even for non-canonical torrents) + Hex & Base32 Magnet URI parsing and `ut_metadata` exchange.
- **Full Peer Discovery Suite**:
  - HTTP / HTTPS Trackers (BEP-0003, BEP-0012 multi-tracker tiers, BEP-0023 compact IPv4/IPv6 peers, pure-Rust `rustls` TLS — zero OpenSSL dependency).
  - UDP Trackers (BEP-0015 `connect` + `announce` with backoff).
  - Mainline DHT (BEP-0005 Kademlia 160-bit routing table + KRPC UDP node).
  - Peer Exchange / PEX (BEP-0011 `ut_pex`).
  - Local Service Discovery / LSD (BEP-0014 IPv4 multicast `239.192.152.143:6771`).
  - Private Torrent enforcement (BEP-0027 — automatically disables DHT, PEX, and LSD).
- **Smart Piece Picking & Fast Pipelined Transfers**:
  - Rarest-First (with random bootstrap for the first 4 pieces), Sequential Download, optional **First & Last Piece First** (great for media preview), and automatic **Endgame Mode** with duplicate-block `Cancel` messages.
  - Pipelined 16 KiB block requests (up to 32 concurrent blocks/peer) and BEP-0003 Tit-for-Tat + Optimistic Unchoke seeding.
- **Selective File Downloads & Safe Multi-File Storage**:
  - Per-file priorities (`Skip`, `Low`, `Normal`, `High`).
  - Boundary-spanning skipped slices stored in a lightweight `.arcbit.parts` sidecar file — skipped files are never created on disk while full SHA-1 verification and seeding keep working.
  - Strict path-traversal sanitization (`..`, absolute/drive prefixes rejected).
- **Rate Limiting & Fast-Resume Persistence**:
  - Hierarchical async token-bucket **Global** and **Per-Torrent** download/upload limits.
  - Automatic fast-resume persistence (`config.json` + `state/<info_hash>.json`) in OS-standard app data directories.

### GPU-Light Native Desktop UI (`arcbit-gui`)
- **Power-User Hybrid Layout**: Arc/Linear-inspired Dark & Light themes paired with a collapsible status sidebar, virtualized sortable torrent table, and resizable 6-tab bottom inspector (**General**, **Pieces Heatmap**, **Files**, **Peers**, **Trackers**, **Live Speed Graph**).
- **Built for Integrated / Non-GPU PCs**:
  - Uses lightweight `glow` OpenGL with automatic software fallback (`HardwareAcceleration::Preferred`), zero MSAA/depth/stencil buffers, and flat zero-shadow surfaces.
  - Event-driven repainting: **0 FPS (0% CPU/GPU) when idle**, capped at **4 Hz** during active transfers.
  - Downsampled piece-heatmap rendering (`<= 256` cells regardless of torrent size).
- **Desktop Ergonomics**: Drag-and-drop `.torrent` files, native file/folder pickers, right-click context menus, CLI `.torrent` / `magnet:` launch argument support, and keyboard shortcuts (`Ctrl+O`, `Ctrl+M`, `Space`).

---

## Architecture

```
ArcBit/
├── crates/
│   ├── arcbit-bencode/   # Strict Bencode codec with raw `info` span capture & decode_prefix
│   ├── arcbit-core/      # Custom async BitTorrent engine (Tokio, trackers, DHT, LSD, PEX, storage, rate limiter)
│   └── arcbit-gui/       # Pure-Rust native desktop app (eframe / egui / egui_extras / egui_plot)
└── .github/workflows/    # Cross-platform CI for Windows, macOS, and Linux
```

---

## Building & Running

### Prerequisites
- Rust `1.88+` (`rustup`)
- On **Linux (Ubuntu/Debian)** only:
  ```bash
  sudo apt-get install -y libgtk-3-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev pkg-config
  ```

### Run ArcBit
```bash
cargo run --release -p arcbit-gui
```

You can also pass a `.torrent` file path or `magnet:` URI directly:
```bash
cargo run --release -p arcbit-gui -- path/to/file.torrent
```

### Run All Unit & End-to-End Tests
```bash
cargo test --workspace
```

---

## License

MIT
