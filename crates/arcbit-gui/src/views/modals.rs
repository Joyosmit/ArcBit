//! Modal dialogs: Add .torrent (w/ selective file list), Add Magnet, Settings, and Remove Confirm.

use crate::bridge::EngineBridge;
use crate::state::{make_download_order, UiState};
use crate::theme::{format_bytes, Palette};
use arcbit_core::{AddTorrentOptions, EngineCommand, FilePriority, MagnetLink};
use egui::{Context, RichText};

pub fn draw_modals(ctx: &Context, ui_state: &mut UiState, bridge: &EngineBridge, p: &Palette) {
    draw_add_torrent_modal(ctx, ui_state, bridge, p);
    draw_add_magnet_modal(ctx, ui_state, bridge, p);
    draw_settings_modal(ctx, ui_state, bridge, p);
    draw_remove_modal(ctx, ui_state, bridge, p);
}

fn draw_add_torrent_modal(
    ctx: &Context,
    ui_state: &mut UiState,
    bridge: &EngineBridge,
    p: &Palette,
) {
    let mut close = false;
    let mut submit = false;

    if let Some(ref mut modal) = ui_state.add_torrent_modal {
        egui::Window::new("Add Torrent")
            .collapsible(false)
            .resizable(true)
            .default_width(540.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(&modal.meta.name).strong().size(15.0));
                ui.label(
                    RichText::new(format!(
                        "Total size: {} • {} files • {} pieces",
                        format_bytes(modal.meta.total_length),
                        modal.meta.files.len(),
                        modal.meta.num_pieces()
                    ))
                    .size(12.0)
                    .color(p.text_muted),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label("Save to:");
                    let mut dir_str = modal.save_dir.to_string_lossy().to_string();
                    if ui
                        .add(egui::TextEdit::singleline(&mut dir_str).desired_width(340.0))
                        .changed()
                    {
                        modal.save_dir = std::path::PathBuf::from(dir_str);
                    }
                    if ui.button("Browse...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            modal.save_dir = folder;
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.checkbox(&mut modal.start_paused, "Start paused");
                    ui.checkbox(&mut modal.sequential, "Sequential download");
                    if modal.sequential {
                        ui.checkbox(&mut modal.first_last_first, "First & last piece first");
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new("Select files to download:").strong());

                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .show(ui, |ui| {
                        for (idx, file) in modal.meta.files.iter().enumerate() {
                            let mut wanted = modal.file_priorities[idx] != FilePriority::Skip;
                            let label = format!(
                                "{} ({})",
                                file.path.to_string_lossy().replace('\\', "/"),
                                format_bytes(file.length)
                            );
                            if ui.checkbox(&mut wanted, label).changed() {
                                modal.file_priorities[idx] = if wanted {
                                    FilePriority::Normal
                                } else {
                                    FilePriority::Skip
                                };
                            }
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Add Torrent").strong().color(p.cyan))
                            .clicked()
                        {
                            submit = true;
                        }
                    });
                });
            });
    }

    if submit {
        if let Some(modal) = ui_state.add_torrent_modal.take() {
            let name = modal.meta.name.clone();
            bridge.send(EngineCommand::AddTorrentBytes {
                bytes: modal.raw_bytes,
                options: AddTorrentOptions {
                    save_dir: modal.save_dir,
                    start_paused: modal.start_paused,
                    order: make_download_order(modal.sequential, modal.first_last_first),
                    file_priorities: modal.file_priorities,
                },
            });
            ui_state.toast(format!("Added {name}"));
        }
    } else if close {
        ui_state.add_torrent_modal = None;
    }
}

fn draw_add_magnet_modal(
    ctx: &Context,
    ui_state: &mut UiState,
    bridge: &EngineBridge,
    p: &Palette,
) {
    let mut close = false;
    let mut submit = false;

    if let Some(ref mut modal) = ui_state.add_magnet_modal {
        egui::Window::new("Add Magnet Link")
            .collapsible(false)
            .resizable(false)
            .default_width(500.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label("Magnet URI:");
                ui.add(
                    egui::TextEdit::multiline(&mut modal.uri)
                        .hint_text("magnet:?xt=urn:btih:...")
                        .desired_rows(3)
                        .desired_width(470.0),
                );
                if let Some(ref err) = modal.error {
                    ui.label(RichText::new(err).color(p.rose));
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Save to:");
                    let mut dir_str = modal.save_dir.to_string_lossy().to_string();
                    if ui
                        .add(egui::TextEdit::singleline(&mut dir_str).desired_width(320.0))
                        .changed()
                    {
                        modal.save_dir = std::path::PathBuf::from(dir_str);
                    }
                    if ui.button("Browse...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            modal.save_dir = folder;
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.checkbox(&mut modal.start_paused, "Start paused");
                    ui.checkbox(&mut modal.sequential, "Sequential download");
                    if modal.sequential {
                        ui.checkbox(&mut modal.first_last_first, "First & last piece first");
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Add Magnet").strong().color(p.cyan))
                            .clicked()
                        {
                            match MagnetLink::parse(&modal.uri) {
                                Ok(_) => submit = true,
                                Err(e) => modal.error = Some(e.to_string()),
                            }
                        }
                    });
                });
            });
    }

    if submit {
        if let Some(modal) = ui_state.add_magnet_modal.take() {
            bridge.send(EngineCommand::AddMagnet {
                uri: modal.uri,
                options: AddTorrentOptions {
                    save_dir: modal.save_dir,
                    start_paused: modal.start_paused,
                    order: make_download_order(modal.sequential, modal.first_last_first),
                    file_priorities: vec![],
                },
            });
            ui_state.toast("Added magnet link");
        }
    } else if close {
        ui_state.add_magnet_modal = None;
    }
}

fn draw_settings_modal(
    ctx: &Context,
    ui_state: &mut UiState,
    bridge: &EngineBridge,
    p: &Palette,
) {
    let mut close = false;
    let mut save = false;

    if let Some(ref mut modal) = ui_state.settings_modal {
        egui::Window::new("ArcBit Settings")
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Default Save Dir:");
                        ui.horizontal(|ui| {
                            let mut s = modal.draft.default_save_dir.to_string_lossy().to_string();
                            if ui
                                .add(egui::TextEdit::singleline(&mut s).desired_width(230.0))
                                .changed()
                            {
                                modal.draft.default_save_dir = std::path::PathBuf::from(s);
                            }
                            if ui.button("Browse").clicked() {
                                if let Some(f) = rfd::FileDialog::new().pick_folder() {
                                    modal.draft.default_save_dir = f;
                                }
                            }
                        });
                        ui.end_row();

                        ui.label("Listening Port:");
                        ui.add(egui::TextEdit::singleline(&mut modal.port_text).desired_width(80.0));
                        ui.end_row();

                        ui.label("Global Down Limit (KiB/s, 0=∞):");
                        ui.add(
                            egui::TextEdit::singleline(&mut modal.dl_limit_kib).desired_width(90.0),
                        );
                        ui.end_row();

                        ui.label("Global Up Limit (KiB/s, 0=∞):");
                        ui.add(
                            egui::TextEdit::singleline(&mut modal.ul_limit_kib).desired_width(90.0),
                        );
                        ui.end_row();

                        ui.label("Max Peers per Torrent:");
                        ui.add(
                            egui::TextEdit::singleline(&mut modal.max_peers_text)
                                .desired_width(80.0),
                        );
                        ui.end_row();
                    });

                ui.add_space(8.0);
                ui.checkbox(&mut modal.draft.enable_dht, "Enable Mainline DHT (BEP-0005)");
                ui.checkbox(&mut modal.draft.enable_pex, "Enable Peer Exchange / PEX (BEP-0011)");
                ui.checkbox(&mut modal.draft.enable_lsd, "Enable Local Service Discovery (BEP-0014)");
                ui.checkbox(&mut modal.draft.dark_mode, "Dark Theme");

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Save Settings").strong().color(p.emerald))
                            .clicked()
                        {
                            save = true;
                        }
                    });
                });
            });
    }

    if save {
        if let Some(mut modal) = ui_state.settings_modal.take() {
            modal.draft.listen_port = modal.port_text.trim().parse().unwrap_or(6881);
            modal.draft.global_dl_limit =
                modal.dl_limit_kib.trim().parse::<u64>().unwrap_or(0) * 1024;
            modal.draft.global_ul_limit =
                modal.ul_limit_kib.trim().parse::<u64>().unwrap_or(0) * 1024;
            modal.draft.max_peers_per_torrent =
                modal.max_peers_text.trim().parse::<usize>().unwrap_or(80).clamp(10, 500);
            ui_state.dark_mode = modal.draft.dark_mode;
            bridge.send(EngineCommand::UpdateConfig(modal.draft));
            ui_state.toast("Settings saved");
        }
    } else if close {
        ui_state.settings_modal = None;
    }
}

fn draw_remove_modal(ctx: &Context, ui_state: &mut UiState, bridge: &EngineBridge, p: &Palette) {
    let mut close = false;
    let mut confirm = false;

    if let Some(ref mut modal) = ui_state.remove_modal {
        egui::Window::new("Remove Torrent")
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("Remove \"{}\" from ArcBit?", modal.name));
                ui.add_space(6.0);
                ui.checkbox(
                    &mut modal.delete_files,
                    RichText::new("Also permanently delete downloaded files on disk").color(p.rose),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Remove").strong().color(p.rose))
                            .clicked()
                        {
                            confirm = true;
                        }
                    });
                });
            });
    }

    if confirm {
        if let Some(modal) = ui_state.remove_modal.take() {
            bridge.send(EngineCommand::Remove {
                info_hash: modal.info_hash,
                delete_files: modal.delete_files,
            });
            if ui_state.selected == Some(modal.info_hash) {
                ui_state.selected = None;
            }
            ui_state.toast(format!("Removed {}", modal.name));
        }
    } else if close {
        ui_state.remove_modal = None;
    }
}
