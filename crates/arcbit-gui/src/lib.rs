//! `arcbit-gui`: Pure Native Rust Power-User Hybrid BitTorrent Desktop UI (`eframe`/`egui`).
//!
//! Optimized for smooth operation even on PCs without a dedicated GPU:
//! - Uses `eframe` with lightweight `glow` + software rendering fallback (`HardwareAcceleration::Preferred`).
//! - Event-driven repainting: 0 FPS when idle, <= 4 Hz when torrents are active.
//! - Flat zero-shadow surfaces, virtualized torrent tables, and <=256-cell downsampled piece heatmaps.

pub mod bridge;
pub mod state;
pub mod theme;
pub mod views;

use crate::bridge::EngineBridge;
use crate::state::{AddMagnetModal, UiState};
use crate::theme::{apply_theme, palette};
use arcbit_core::{EngineCommand, SessionConfig};
use std::path::PathBuf;
use std::sync::Arc;

pub struct ArcBitApp {
    pub bridge: EngineBridge,
    pub ui: UiState,
    applied_dark_mode: Option<bool>,
}

impl ArcBitApp {
    pub fn new(
        ctx: &egui::Context,
        data_dir: Option<PathBuf>,
        override_config: Option<SessionConfig>,
        initial_arg: Option<String>,
    ) -> Self {
        let repaint_ctx = ctx.clone();
        let repaint = Arc::new(move || {
            repaint_ctx.request_repaint();
        });
        let bridge = EngineBridge::start(data_dir, override_config, Some(repaint));
        let snap = bridge.snapshot();
        let mut ui = UiState::new(snap.config.dark_mode);

        // Handle optional CLI `.torrent` path or `magnet:` URI passed at launch
        if let Some(arg) = initial_arg {
            if arg.starts_with("magnet:") {
                ui.add_magnet_modal = Some(AddMagnetModal {
                    uri: arg,
                    save_dir: snap.config.default_save_dir.clone(),
                    start_paused: false,
                    sequential: false,
                    first_last_first: false,
                    error: None,
                });
            } else {
                let path = PathBuf::from(&arg);
                if path.exists() {
                    views::toolbar::open_torrent_from_path(&path, &mut ui, &snap);
                }
            }
        }

        apply_theme(ctx, ui.dark_mode);
        Self {
            bridge,
            ui,
            applied_dark_mode: Some(snap.config.dark_mode),
        }
    }

    /// Render one complete frame of ArcBit (also callable headlessly in E2E tests).
    pub fn render_frame(&mut self, ctx: &egui::Context) {
        if self.applied_dark_mode != Some(self.ui.dark_mode) {
            apply_theme(ctx, self.ui.dark_mode);
            self.applied_dark_mode = Some(self.ui.dark_mode);
        }

        let snap = self.bridge.snapshot();
        self.ui
            .record_speed_sample(snap.total_dl_speed, snap.total_ul_speed);
        let p = palette(self.ui.dark_mode);

        // Keyboard shortcuts (Ctrl+O add .torrent, Ctrl+M add magnet, Space pause/resume)
        self.handle_shortcuts(ctx, &snap);

        // Drag-and-drop `.torrent` files anywhere onto the window
        self.handle_dropped_files(ctx, &snap);

        // Top toolbar
        egui::TopBottomPanel::top("arcbit_toolbar")
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .fill(p.bg_surface)
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ctx, |ui| {
                views::toolbar::draw_toolbar(ui, &mut self.ui, &snap, &self.bridge, &p);
            });

        // Bottom status bar
        egui::TopBottomPanel::bottom("arcbit_status_bar")
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .fill(p.bg_surface)
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(ctx, |ui| {
                views::status_bar::draw_status_bar(ui, &mut self.ui, &snap, &p);
            });

        // Left sidebar
        egui::SidePanel::left("arcbit_sidebar")
            .resizable(true)
            .default_width(175.0)
            .min_width(140.0)
            .max_width(260.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .fill(p.bg_surface)
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ctx, |ui| {
                views::sidebar::draw_sidebar(ui, &mut self.ui, &snap, &p);
            });

        // Resizable bottom tabbed inspector
        if self.ui.show_inspector {
            egui::TopBottomPanel::bottom("arcbit_inspector")
                .resizable(true)
                .default_height(225.0)
                .min_height(130.0)
                .max_height(460.0)
                .frame(
                    egui::Frame::side_top_panel(&ctx.style())
                        .fill(p.bg_surface)
                        .inner_margin(egui::Margin::symmetric(10, 6)),
                )
                .show(ctx, |ui| {
                    views::inspector::draw_inspector(ui, &mut self.ui, &snap, &self.bridge, &p);
                });
        }

        // Main virtualized torrent table
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .fill(p.bg_canvas)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ctx, |ui| {
                views::torrent_table::draw_torrent_table(
                    ui,
                    &mut self.ui,
                    &snap,
                    &self.bridge,
                    &p,
                );
            });

        // Modals
        views::modals::draw_modals(ctx, &mut self.ui, &self.bridge, &p);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, snap: &arcbit_core::EngineSnapshot) {
        // Don't hijack typing in text boxes
        if ctx.wants_keyboard_input() {
            return;
        }
        let open_torrent = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::O));
        let open_magnet = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::M));
        let toggle_pause = ctx.input(|i| i.key_pressed(egui::Key::Space));

        if open_torrent {
            views::toolbar::open_torrent_file_picker(&mut self.ui, snap);
        } else if open_magnet {
            self.ui.add_magnet_modal = Some(AddMagnetModal {
                uri: String::new(),
                save_dir: snap.config.default_save_dir.clone(),
                start_paused: false,
                sequential: false,
                first_last_first: false,
                error: None,
            });
        } else if toggle_pause {
            if let Some(ih) = self.ui.selected {
                if let Some(t) = snap.torrents.iter().find(|t| t.info_hash == ih) {
                    if t.state == arcbit_core::TorrentState::Paused {
                        self.bridge.send(EngineCommand::Resume(ih));
                    } else {
                        self.bridge.send(EngineCommand::Pause(ih));
                    }
                }
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context, snap: &arcbit_core::EngineSnapshot) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        for path in dropped {
            if path.extension().and_then(|e| e.to_str()) == Some("torrent") {
                views::toolbar::open_torrent_from_path(&path, &mut self.ui, snap);
                break;
            }
        }
    }
}

impl eframe::App for ArcBitApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.render_frame(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.bridge.shutdown();
    }
}
