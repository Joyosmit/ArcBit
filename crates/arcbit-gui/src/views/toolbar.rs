//! Top command toolbar with quick actions, search, and theme/settings controls.

use crate::bridge::EngineBridge;
use crate::state::{AddMagnetModal, AddTorrentModal, RemoveModal, SettingsModal, UiState};
use crate::theme::Palette;
use arcbit_core::{EngineCommand, EngineSnapshot, FilePriority, TorrentMetainfo};
use egui::{RichText, Ui};

pub fn draw_toolbar(
    ui: &mut Ui,
    ui_state: &mut UiState,
    snap: &EngineSnapshot,
    bridge: &EngineBridge,
    p: &Palette,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        // Brand wordmark
        ui.label(
            RichText::new("ArcBit")
                .strong()
                .size(16.0)
                .color(p.accent),
        );
        ui.separator();

        // Add .torrent file
        if ui
            .button(RichText::new("+ .torrent").color(p.text_primary))
            .on_hover_text("Open a .torrent file (Ctrl+O)")
            .clicked()
        {
            open_torrent_file_picker(ui_state, snap);
        }

        // Add Magnet URI
        if ui
            .button(RichText::new("+ Magnet").color(p.cyan))
            .on_hover_text("Add a magnet:? link (Ctrl+M)")
            .clicked()
        {
            ui_state.add_magnet_modal = Some(AddMagnetModal {
                uri: String::new(),
                save_dir: snap.config.default_save_dir.clone(),
                start_paused: false,
                sequential: false,
                first_last_first: false,
                error: None,
            });
        }

        ui.separator();

        let selected = ui_state.selected;
        if ui
            .add_enabled(selected.is_some(), egui::Button::new("Resume"))
            .clicked()
        {
            if let Some(ih) = selected {
                bridge.send(EngineCommand::Resume(ih));
            }
        }
        if ui
            .add_enabled(selected.is_some(), egui::Button::new("Pause"))
            .clicked()
        {
            if let Some(ih) = selected {
                bridge.send(EngineCommand::Pause(ih));
            }
        }
        if ui
            .add_enabled(selected.is_some(), egui::Button::new("Remove"))
            .clicked()
        {
            if let Some(ih) = selected {
                let name = snap
                    .torrents
                    .iter()
                    .find(|t| t.info_hash == ih)
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| ih.short_hex());
                ui_state.remove_modal = Some(RemoveModal {
                    info_hash: ih,
                    name,
                    delete_files: false,
                });
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Settings button
            if ui.button("Settings").clicked() {
                ui_state.settings_modal = Some(SettingsModal {
                    draft: snap.config.clone(),
                    dl_limit_kib: (snap.config.global_dl_limit / 1024).to_string(),
                    ul_limit_kib: (snap.config.global_ul_limit / 1024).to_string(),
                    port_text: snap.config.listen_port.to_string(),
                    max_peers_text: snap.config.max_peers_per_torrent.to_string(),
                });
            }

            // Theme toggle
            let theme_label = if ui_state.dark_mode { "Light" } else { "Dark" };
            if ui
                .button(theme_label)
                .on_hover_text("Toggle Dark / Light theme")
                .clicked()
            {
                ui_state.dark_mode = !ui_state.dark_mode;
                let mut cfg = snap.config.clone();
                cfg.dark_mode = ui_state.dark_mode;
                bridge.send(EngineCommand::UpdateConfig(cfg));
            }

            // Inspector toggle
            let insp_label = if ui_state.show_inspector {
                "Hide Details"
            } else {
                "Show Details"
            };
            if ui.button(insp_label).clicked() {
                ui_state.show_inspector = !ui_state.show_inspector;
            }

            ui.separator();

            // Search box
            ui.add(
                egui::TextEdit::singleline(&mut ui_state.search_query)
                    .hint_text("Search torrents...")
                    .desired_width(180.0),
            );
        });
    });
}

pub fn open_torrent_file_picker(ui_state: &mut UiState, snap: &EngineSnapshot) {
    if let Some(path) = rfd::FileDialog::new()
        .add_filter("Torrent files", &["torrent"])
        .pick_file()
    {
        open_torrent_from_path(&path, ui_state, snap);
    }
}

pub fn open_torrent_from_path(
    path: &std::path::Path,
    ui_state: &mut UiState,
    snap: &EngineSnapshot,
) {
    match std::fs::read(path) {
        Ok(raw_bytes) => match TorrentMetainfo::from_torrent_bytes(&raw_bytes) {
            Ok(meta) => {
                let file_priorities = vec![FilePriority::Normal; meta.files.len()];
                ui_state.add_torrent_modal = Some(AddTorrentModal {
                    raw_bytes,
                    meta,
                    save_dir: snap.config.default_save_dir.clone(),
                    start_paused: false,
                    sequential: false,
                    first_last_first: false,
                    file_priorities,
                });
            }
            Err(e) => ui_state.toast(format!("Invalid .torrent file: {e}")),
        },
        Err(e) => ui_state.toast(format!("Could not read file: {e}")),
    }
}
