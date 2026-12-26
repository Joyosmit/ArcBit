//! Resizable bottom tabbed inspector: General, Pieces Heatmap, Files, Peers, Trackers, Speed Graph.

use crate::bridge::EngineBridge;
use crate::state::{downsample_pieces, InspectorTab, UiState};
use crate::theme::{draw_progress_bar, format_bytes, format_eta, format_speed, Palette};
use arcbit_core::{
    DownloadOrder, EngineCommand, EngineSnapshot, FilePriority, PieceVisualState,
    TorrentDetailSnapshot, TorrentSnapshot,
};
use egui::{Color32, RichText, Stroke, Ui};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Line, Plot, PlotPoints};

pub fn draw_inspector(
    ui: &mut Ui,
    ui_state: &mut UiState,
    snap: &EngineSnapshot,
    bridge: &EngineBridge,
    p: &Palette,
) {
    // Tab strip
    ui.horizontal(|ui| {
        let tabs = [
            (InspectorTab::General, "General"),
            (InspectorTab::Pieces, "Pieces"),
            (InspectorTab::Files, "Files"),
            (InspectorTab::Peers, "Peers"),
            (InspectorTab::Trackers, "Trackers"),
            (InspectorTab::Speed, "Speed"),
        ];
        for (tab, label) in tabs {
            if ui
                .selectable_label(ui_state.inspector_tab == tab, RichText::new(label).strong())
                .clicked()
            {
                ui_state.inspector_tab = tab;
            }
        }
    });
    ui.separator();

    // Speed tab can always render global speed even when no torrent is selected
    if ui_state.inspector_tab == InspectorTab::Speed {
        draw_speed_tab(ui, ui_state, p);
        return;
    }

    let Some(sel_hash) = ui_state.selected else {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Select a torrent above to inspect its details.")
                    .color(p.text_muted),
            );
        });
        return;
    };

    let Some(summary) = snap.torrents.iter().find(|t| t.info_hash == sel_hash) else {
        return;
    };
    let detail = snap
        .selected_detail
        .as_ref()
        .filter(|d| d.info_hash == sel_hash);

    match ui_state.inspector_tab {
        InspectorTab::General => draw_general_tab(ui, ui_state, summary, detail, bridge, p),
        InspectorTab::Pieces => draw_pieces_tab(ui, detail, p),
        InspectorTab::Files => draw_files_tab(ui, summary, detail, bridge, p),
        InspectorTab::Peers => draw_peers_tab(ui, detail, p),
        InspectorTab::Trackers => draw_trackers_tab(ui, summary, detail, bridge, p),
        InspectorTab::Speed => unreachable!(),
    }
}

fn draw_general_tab(
    ui: &mut Ui,
    ui_state: &mut UiState,
    t: &TorrentSnapshot,
    detail: Option<&TorrentDetailSnapshot>,
    bridge: &EngineBridge,
    p: &Palette,
) {
    if ui_state.last_limit_draft_hash != Some(t.info_hash) {
        ui_state.last_limit_draft_hash = Some(t.info_hash);
        ui_state.torrent_dl_limit_kib = (t.dl_limit / 1024).to_string();
        ui_state.torrent_ul_limit_kib = (t.ul_limit / 1024).to_string();
    }

    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Grid::new("general_grid")
            .num_columns(4)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Downloaded:").color(p.text_muted));
                ui.label(format!(
                    "{} ({} verified)",
                    format_bytes(t.downloaded),
                    format_bytes(t.wanted_done)
                ));
                ui.label(RichText::new("Uploaded:").color(p.text_muted));
                ui.label(format!("{} (Ratio {:.2})", format_bytes(t.uploaded), t.ratio));
                ui.end_row();

                ui.label(RichText::new("Down Speed:").color(p.text_muted));
                ui.label(RichText::new(format_speed(t.dl_speed)).color(p.cyan));
                ui.label(RichText::new("Up Speed:").color(p.text_muted));
                ui.label(RichText::new(format_speed(t.ul_speed)).color(p.emerald));
                ui.end_row();

                ui.label(RichText::new("ETA:").color(p.text_muted));
                ui.label(format_eta(t.eta_secs));
                ui.label(RichText::new("Pieces:").color(p.text_muted));
                if let Some(d) = detail {
                    ui.label(format!(
                        "{} / {} × {} (hashfails: {})",
                        d.verified_pieces,
                        d.num_pieces,
                        format_bytes(u64::from(d.piece_length)),
                        d.hash_fails
                    ));
                } else {
                    ui.label("—");
                }
                ui.end_row();

                ui.label(RichText::new("Save Path:").color(p.text_muted));
                ui.label(t.save_dir.to_string_lossy().as_ref());
                ui.label(RichText::new("InfoHash:").color(p.text_muted));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.info_hash.to_hex()).monospace().size(11.0));
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(t.info_hash.to_hex());
                        ui_state.toast("InfoHash copied");
                    }
                });
                ui.end_row();
            });

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Per-Torrent Limits (KiB/s, 0 = ∞):").color(p.text_muted));
            ui.label("DL:");
            ui.add(
                egui::TextEdit::singleline(&mut ui_state.torrent_dl_limit_kib).desired_width(60.0),
            );
            ui.label("UL:");
            ui.add(
                egui::TextEdit::singleline(&mut ui_state.torrent_ul_limit_kib).desired_width(60.0),
            );
            if ui.button("Apply").clicked() {
                let dl = ui_state
                    .torrent_dl_limit_kib
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0)
                    * 1024;
                let ul = ui_state
                    .torrent_ul_limit_kib
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0)
                    * 1024;
                bridge.send(EngineCommand::SetTorrentLimits {
                    info_hash: t.info_hash,
                    dl_limit: dl,
                    ul_limit: ul,
                });
                ui_state.toast("Updated torrent speed limits");
            }

            ui.separator();
            let mut seq = matches!(t.order, DownloadOrder::Sequential { .. });
            if ui.checkbox(&mut seq, "Sequential").changed() {
                bridge.send(EngineCommand::SetDownloadOrder {
                    info_hash: t.info_hash,
                    order: if seq {
                        DownloadOrder::Sequential {
                            first_last_first: true,
                        }
                    } else {
                        DownloadOrder::RarestFirst
                    },
                });
            }
        });
    });
}

fn draw_pieces_tab(ui: &mut Ui, detail: Option<&TorrentDetailSnapshot>, p: &Palette) {
    let Some(d) = detail else {
        ui.label(RichText::new("Waiting for metadata...").color(p.text_muted));
        return;
    };
    if d.piece_states.is_empty() {
        ui.label(RichText::new("No piece map available yet.").color(p.text_muted));
        return;
    }

    // Legend
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!(
            "Pieces: {} / {} verified",
            d.verified_pieces, d.num_pieces
        )));
        ui.separator();
        legend_dot(ui, p.emerald, "Verified");
        legend_dot(ui, p.cyan, "Downloading");
        legend_dot(ui, p.bg_elevated, "Missing");
        legend_dot(ui, p.slate, "Skipped");
    });
    ui.add_space(6.0);

    // Downsample to at most 256 cells so even huge torrents draw in <0.1 ms on integrated GPUs!
    let cells = downsample_pieces(&d.piece_states, 256);
    let desired = egui::vec2(ui.available_width().max(200.0), 42.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 4.0, p.bg_surface);
        let n = cells.len();
        let cell_w = rect.width() / (n as f32);
        for (i, state) in cells.iter().enumerate() {
            let color = match state {
                PieceVisualState::Verified => p.emerald,
                PieceVisualState::InProgress => p.cyan,
                PieceVisualState::Missing => p.bg_elevated,
                PieceVisualState::Skipped => p.slate,
            };
            let x0 = rect.left() + (i as f32) * cell_w;
            let x1 = (x0 + cell_w - 0.5).max(x0 + 1.0);
            let r = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top() + 2.0),
                egui::pos2(x1.min(rect.right()), rect.bottom() - 2.0),
            );
            painter.rect_filled(r, 1.0, color);
        }
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, p.border),
            egui::StrokeKind::Inside,
        );
    }

    // Availability bar
    if !d.availability.is_empty() {
        ui.add_space(6.0);
        let min_avail = d.availability.iter().copied().min().unwrap_or(0);
        let max_avail = d.availability.iter().copied().max().unwrap_or(0);
        ui.label(
            RichText::new(format!(
                "Swarm Piece Availability: min {min_avail} copies, max {max_avail} copies"
            ))
            .size(12.0)
            .color(p.text_muted),
        );
    }
}

fn legend_dot(ui: &mut Ui, color: Color32, label: &str) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 2.0, color);
    ui.label(RichText::new(label).size(11.5));
}

fn draw_files_tab(
    ui: &mut Ui,
    t: &TorrentSnapshot,
    detail: Option<&TorrentDetailSnapshot>,
    bridge: &EngineBridge,
    p: &Palette,
) {
    let Some(d) = detail else {
        ui.label(RichText::new("Metadata not resolved yet.").color(p.text_muted));
        return;
    };

    ui.horizontal(|ui| {
        if ui.small_button("Select All (Normal)").clicked() {
            bridge.send(EngineCommand::SetAllFilePriorities {
                info_hash: t.info_hash,
                priority: FilePriority::Normal,
            });
        }
        if ui.small_button("Skip All").clicked() {
            bridge.send(EngineCommand::SetAllFilePriorities {
                info_hash: t.info_hash,
                priority: FilePriority::Skip,
            });
        }
    });
    ui.add_space(4.0);

    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .column(Column::remainder().at_least(200.0))
        .column(Column::initial(90.0))
        .column(Column::initial(120.0))
        .column(Column::initial(110.0))
        .header(22.0, |mut h| {
            h.col(|ui| { ui.label(RichText::new("File").strong().color(p.text_muted)); });
            h.col(|ui| { ui.label(RichText::new("Size").strong().color(p.text_muted)); });
            h.col(|ui| { ui.label(RichText::new("Progress").strong().color(p.text_muted)); });
            h.col(|ui| { ui.label(RichText::new("Priority").strong().color(p.text_muted)); });
        })
        .body(|body| {
            body.rows(26.0, d.files.len(), |mut row| {
                let f = &d.files[row.index()];
                row.col(|ui| {
                    ui.label(&f.path);
                });
                row.col(|ui| {
                    ui.label(format_bytes(f.length));
                });
                row.col(|ui| {
                    let bar_col = if f.priority == FilePriority::Skip {
                        p.slate
                    } else if f.progress >= 0.9999 {
                        p.emerald
                    } else {
                        p.cyan
                    };
                    draw_progress_bar(ui, f.progress, bar_col, p);
                });
                row.col(|ui| {
                    let mut prio = f.priority;
                    egui::ComboBox::from_id_salt(("file_prio", f.index))
                        .selected_text(prio.label())
                        .width(85.0)
                        .show_ui(ui, |ui| {
                            for opt in [
                                FilePriority::Skip,
                                FilePriority::Low,
                                FilePriority::Normal,
                                FilePriority::High,
                            ] {
                                if ui.selectable_value(&mut prio, opt, opt.label()).changed() {
                                    bridge.send(EngineCommand::SetFilePriority {
                                        info_hash: t.info_hash,
                                        file_index: f.index,
                                        priority: prio,
                                    });
                                }
                            }
                        });
                });
            });
        });
}

fn draw_peers_tab(ui: &mut Ui, detail: Option<&TorrentDetailSnapshot>, p: &Palette) {
    let Some(d) = detail else {
        return;
    };
    if d.peers.is_empty() {
        ui.label(RichText::new("No connected peers.").color(p.text_muted));
        return;
    }

    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .column(Column::initial(160.0))
        .column(Column::initial(140.0))
        .column(Column::initial(65.0))
        .column(Column::initial(95.0))
        .column(Column::initial(95.0))
        .column(Column::initial(95.0))
        .column(Column::remainder())
        .header(22.0, |mut h| {
            for title in ["Address", "Client", "Flags", "Progress", "Down", "Up", "Transferred"] {
                h.col(|ui| {
                    ui.label(RichText::new(title).strong().color(p.text_muted));
                });
            }
        })
        .body(|body| {
            body.rows(22.0, d.peers.len(), |mut row| {
                let peer = &d.peers[row.index()];
                row.col(|ui| { ui.label(RichText::new(&peer.addr).monospace()); });
                row.col(|ui| { ui.label(&peer.client); });
                row.col(|ui| { ui.label(RichText::new(&peer.flags).monospace()); });
                row.col(|ui| { ui.label(format!("{:.1}%", peer.progress * 100.0)); });
                row.col(|ui| { ui.label(RichText::new(format_speed(peer.dl_speed)).color(p.cyan)); });
                row.col(|ui| { ui.label(RichText::new(format_speed(peer.ul_speed)).color(p.emerald)); });
                row.col(|ui| {
                    ui.label(format!(
                        "↓ {} / ↑ {}",
                        format_bytes(peer.downloaded),
                        format_bytes(peer.uploaded)
                    ));
                });
            });
        });
}

fn draw_trackers_tab(
    ui: &mut Ui,
    t: &TorrentSnapshot,
    detail: Option<&TorrentDetailSnapshot>,
    bridge: &EngineBridge,
    p: &Palette,
) {
    let Some(d) = detail else {
        return;
    };
    ui.horizontal(|ui| {
        if ui.small_button("Force Reannounce").clicked() {
            bridge.send(EngineCommand::ForceReannounce(t.info_hash));
        }
    });
    ui.add_space(4.0);

    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .column(Column::remainder().at_least(220.0))
        .column(Column::initial(95.0))
        .column(Column::initial(65.0))
        .column(Column::initial(75.0))
        .column(Column::initial(220.0))
        .header(22.0, |mut h| {
            for title in ["Tracker URL", "Status", "Seeds", "Leechers", "Message"] {
                h.col(|ui| {
                    ui.label(RichText::new(title).strong().color(p.text_muted));
                });
            }
        })
        .body(|body| {
            body.rows(22.0, d.trackers.len(), |mut row| {
                let tr = &d.trackers[row.index()];
                row.col(|ui| { ui.label(&tr.url); });
                row.col(|ui| {
                    let c = if tr.status == "Working" {
                        p.emerald
                    } else if tr.status == "Error" {
                        p.rose
                    } else {
                        p.amber
                    };
                    ui.label(RichText::new(&tr.status).color(c));
                });
                row.col(|ui| { ui.label(tr.seeds.to_string()); });
                row.col(|ui| { ui.label(tr.leechers.to_string()); });
                row.col(|ui| {
                    ui.label(tr.last_error.as_deref().unwrap_or("—"));
                });
            });
        });
}

fn draw_speed_tab(ui: &mut Ui, ui_state: &UiState, p: &Palette) {
    let dl_points: PlotPoints<'_> = ui_state
        .speed_history
        .iter()
        .map(|&(t, dl, _)| [t, dl])
        .collect();
    let ul_points: PlotPoints<'_> = ui_state
        .speed_history
        .iter()
        .map(|&(t, _, ul)| [t, ul])
        .collect();

    let dl_line = Line::new("Download (KiB/s)", dl_points)
        .color(p.cyan)
        .fill(0.0);
    let ul_line = Line::new("Upload (KiB/s)", ul_points)
        .color(p.emerald)
        .fill(0.0);

    Plot::new("arcbit_speed_plot")
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .show_axes([false, true])
        .y_axis_label("KiB/s")
        .include_y(0.0)
        .show(ui, |plot_ui| {
            plot_ui.line(dl_line);
            plot_ui.line(ul_line);
        });
}
