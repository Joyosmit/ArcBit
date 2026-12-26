//! Virtualized, sortable multi-column torrent table with right-click context menus.

use crate::bridge::EngineBridge;
use crate::state::{RemoveModal, SortColumn, UiState};
use crate::theme::{draw_progress_bar, format_bytes, format_eta, format_speed, state_color, Palette};
use arcbit_core::{DownloadOrder, EngineCommand, EngineSnapshot, TorrentState};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

pub fn draw_torrent_table(
    ui: &mut Ui,
    ui_state: &mut UiState,
    snap: &EngineSnapshot,
    bridge: &EngineBridge,
    p: &Palette,
) {
    let rows = ui_state.filtered_and_sorted(&snap.torrents);

    if rows.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.label(
                    RichText::new("No torrents here yet")
                        .size(16.0)
                        .strong()
                        .color(p.text_muted),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Drag & drop a .torrent file anywhere, or click + .torrent / + Magnet above.",
                    )
                    .size(12.5)
                    .color(p.text_muted),
                );
            });
        });
        return;
    }

    let mut next_selected = ui_state.selected;
    let mut sort_clicked: Option<SortColumn> = None;
    let mut remove_request: Option<(arcbit_core::InfoHash, String)> = None;
    let mut copied_magnet = false;

    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::remainder().at_least(180.0)) // Name
        .column(Column::initial(85.0).at_least(65.0)) // Size
        .column(Column::initial(120.0).at_least(90.0)) // Progress
        .column(Column::initial(90.0).at_least(70.0)) // Status
        .column(Column::initial(70.0).at_least(50.0)) // Seeds
        .column(Column::initial(70.0).at_least(50.0)) // Peers
        .column(Column::initial(95.0).at_least(75.0)) // Down
        .column(Column::initial(95.0).at_least(75.0)) // Up
        .column(Column::initial(75.0).at_least(60.0)) // ETA
        .column(Column::initial(55.0).at_least(45.0)) // Ratio
        .header(24.0, |mut header| {
            let cols = [
                ("Name", SortColumn::Name),
                ("Size", SortColumn::Size),
                ("Progress", SortColumn::Progress),
                ("Status", SortColumn::Status),
                ("Seeds", SortColumn::Seeds),
                ("Peers", SortColumn::Peers),
                ("Down Speed", SortColumn::DownSpeed),
                ("Up Speed", SortColumn::UpSpeed),
                ("ETA", SortColumn::Eta),
                ("Ratio", SortColumn::Ratio),
            ];
            for (title, col) in cols {
                header.col(|ui| {
                    let arrow = if ui_state.sort_col == col {
                        if ui_state.sort_asc { " ▲" } else { " ▼" }
                    } else {
                        ""
                    };
                    if ui
                        .add(
                            egui::Label::new(
                                RichText::new(format!("{title}{arrow}"))
                                    .size(12.0)
                                    .strong()
                                    .color(p.text_muted),
                            )
                            .sense(egui::Sense::click()),
                        )
                        .clicked()
                    {
                        sort_clicked = Some(col);
                    }
                });
            }
        })
        .body(|body| {
            body.rows(28.0, rows.len(), |mut row| {
                let t = rows[row.index()];
                let is_sel = ui_state.selected == Some(t.info_hash);
                row.set_selected(is_sel);
                let col_color = state_color(&t.state, p);

                row.col(|ui| {
                    ui.label(
                        RichText::new(&t.name)
                            .color(p.text_primary)
                            .strong(),
                    );
                });
                row.col(|ui| {
                    ui.label(format_bytes(t.total_size));
                });
                row.col(|ui| {
                    draw_progress_bar(ui, t.progress, col_color, p);
                });
                row.col(|ui| {
                    ui.label(RichText::new(t.state.label()).color(col_color).strong());
                });
                row.col(|ui| {
                    ui.label(format!("{} ({})", t.connected_seeds, t.tracker_seeds));
                });
                row.col(|ui| {
                    ui.label(format!("{} ({})", t.connected_peers, t.tracker_leechers));
                });
                row.col(|ui| {
                    ui.label(RichText::new(format_speed(t.dl_speed)).color(p.cyan));
                });
                row.col(|ui| {
                    ui.label(RichText::new(format_speed(t.ul_speed)).color(p.emerald));
                });
                row.col(|ui| {
                    ui.label(format_eta(t.eta_secs));
                });
                row.col(|ui| {
                    ui.label(format!("{:.2}", t.ratio));
                });

                let resp = row.response();
                if resp.clicked() {
                    next_selected = Some(t.info_hash);
                }
                resp.context_menu(|ui| {
                    if t.state == TorrentState::Paused {
                        if ui.button("Resume").clicked() {
                            bridge.send(EngineCommand::Resume(t.info_hash));
                            ui.close();
                        }
                    } else if ui.button("Pause").clicked() {
                        bridge.send(EngineCommand::Pause(t.info_hash));
                        ui.close();
                    }
                    ui.separator();

                    let is_seq = matches!(t.order, DownloadOrder::Sequential { .. });
                    let mut seq_checked = is_seq;
                    if ui.checkbox(&mut seq_checked, "Sequential Download").changed() {
                        let new_order = if seq_checked {
                            DownloadOrder::Sequential {
                                first_last_first: false,
                            }
                        } else {
                            DownloadOrder::RarestFirst
                        };
                        bridge.send(EngineCommand::SetDownloadOrder {
                            info_hash: t.info_hash,
                            order: new_order,
                        });
                    }
                    let mut fl_checked =
                        matches!(t.order, DownloadOrder::Sequential { first_last_first: true });
                    if ui
                        .checkbox(&mut fl_checked, "First & Last Piece First")
                        .changed()
                    {
                        let new_order = if fl_checked {
                            DownloadOrder::Sequential {
                                first_last_first: true,
                            }
                        } else {
                            DownloadOrder::Sequential {
                                first_last_first: false,
                            }
                        };
                        bridge.send(EngineCommand::SetDownloadOrder {
                            info_hash: t.info_hash,
                            order: new_order,
                        });
                    }
                    ui.separator();

                    if ui.button("Force Reannounce").clicked() {
                        bridge.send(EngineCommand::ForceReannounce(t.info_hash));
                        ui.close();
                    }
                    if ui.button("Force Recheck").clicked() {
                        bridge.send(EngineCommand::ForceRecheck(t.info_hash));
                        ui.close();
                    }
                    if ui.button("Copy Magnet Link").clicked() {
                        let magnet = format!(
                            "magnet:?xt=urn:btih:{}",
                            t.info_hash.to_hex()
                        );
                        ui.ctx().copy_text(magnet);
                        copied_magnet = true;
                        ui.close();
                    }
                    if ui.button("Open Containing Folder").clicked() {
                        let _ = open::that(&t.save_dir);
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .button(RichText::new("Remove...").color(p.rose))
                        .clicked()
                    {
                        remove_request = Some((t.info_hash, t.name.clone()));
                        ui.close();
                    }
                });
            });
        });

    if let Some(col) = sort_clicked {
        ui_state.toggle_sort(col);
    }
    if next_selected != ui_state.selected {
        ui_state.selected = next_selected;
        bridge.send(EngineCommand::SelectTorrent(next_selected));
    }
    if let Some((ih, name)) = remove_request {
        ui_state.remove_modal = Some(RemoveModal {
            info_hash: ih,
            name,
            delete_files: false,
        });
    }
    if copied_magnet {
        ui_state.toast("Magnet link copied to clipboard");
    }
}
