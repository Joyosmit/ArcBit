//! Compact bottom status bar showing port, DHT nodes, peer count, global speeds, and toasts.

use crate::state::UiState;
use crate::theme::{format_speed, Palette};
use arcbit_core::EngineSnapshot;
use egui::{RichText, Ui};

pub fn draw_status_bar(ui: &mut Ui, ui_state: &mut UiState, snap: &EngineSnapshot, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Port: {}", snap.listen_port))
                .size(11.5)
                .color(p.text_muted),
        );
        ui.separator();
        ui.label(
            RichText::new(format!("DHT: {} nodes", snap.dht_nodes))
                .size(11.5)
                .color(if snap.dht_nodes > 0 { p.emerald } else { p.text_muted }),
        );
        ui.separator();
        ui.label(
            RichText::new(format!("Peers: {}", snap.total_peers))
                .size(11.5)
                .color(p.text_muted),
        );

        // Temporary toast notification
        if let Some((ref msg, ts)) = ui_state.toast_message {
            if ts.elapsed().as_secs() < 4 {
                ui.separator();
                ui.label(RichText::new(msg).size(11.5).color(p.amber));
            } else {
                ui_state.toast_message = None;
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("ArcBit v0.1.0").size(11.0).color(p.text_muted));
            ui.separator();

            let ul_cap = if snap.global_ul_limit > 0 {
                format!(" [cap {}]", format_speed(snap.global_ul_limit))
            } else {
                String::new()
            };
            ui.label(
                RichText::new(format!("↑ {}{}", format_speed(snap.total_ul_speed), ul_cap))
                    .size(12.0)
                    .strong()
                    .color(p.emerald),
            );
            ui.separator();

            let dl_cap = if snap.global_dl_limit > 0 {
                format!(" [cap {}]", format_speed(snap.global_dl_limit))
            } else {
                String::new()
            };
            ui.label(
                RichText::new(format!("↓ {}{}", format_speed(snap.total_dl_speed), dl_cap))
                    .size(12.0)
                    .strong()
                    .color(p.cyan),
            );
        });
    });
}
