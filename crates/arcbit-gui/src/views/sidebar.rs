//! Left sidebar with status filter counts and compact session metrics.

use crate::state::{SidebarFilter, UiState};
use crate::theme::{format_bytes, Palette};
use arcbit_core::EngineSnapshot;
use egui::{RichText, Ui};

pub fn draw_sidebar(ui: &mut Ui, ui_state: &mut UiState, snap: &EngineSnapshot, p: &Palette) {
    ui.add_space(6.0);
    ui.label(
        RichText::new("TRANSFERS")
            .size(11.0)
            .strong()
            .color(p.text_muted),
    );
    ui.add_space(4.0);

    let items = [
        (SidebarFilter::All, "All", p.text_primary),
        (SidebarFilter::Downloading, "Downloading", p.cyan),
        (SidebarFilter::Seeding, "Seeding", p.emerald),
        (SidebarFilter::Completed, "Completed", p.emerald),
        (SidebarFilter::Active, "Active", p.accent),
        (SidebarFilter::Paused, "Paused", p.slate),
        (SidebarFilter::Error, "Errored", p.rose),
    ];

    for (filter, label, dot_color) in items {
        let count = snap.torrents.iter().filter(|t| filter.matches(t)).count();
        let selected = ui_state.filter == filter;
        let text = format!("{label} ({count})");
        let resp = ui.selectable_label(
            selected,
            RichText::new(text).color(if selected { p.text_primary } else { dot_color }),
        );
        if resp.clicked() {
            ui_state.filter = filter;
        }
    }

    ui.add_space(16.0);
    ui.separator();
    ui.add_space(8.0);

    ui.label(
        RichText::new("SESSION TOTALS")
            .size(11.0)
            .strong()
            .color(p.text_muted),
    );
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Down:").size(12.0).color(p.text_muted));
        ui.label(
            RichText::new(format_bytes(snap.total_downloaded))
                .size(12.0)
                .color(p.cyan),
        );
    });
    ui.horizontal(|ui| {
        ui.label(RichText::new("Up:").size(12.0).color(p.text_muted));
        ui.label(
            RichText::new(format_bytes(snap.total_uploaded))
                .size(12.0)
                .color(p.emerald),
        );
    });
    let ratio = if snap.total_downloaded > 0 {
        snap.total_uploaded as f64 / snap.total_downloaded as f64
    } else {
        0.0
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new("Ratio:").size(12.0).color(p.text_muted));
        ui.label(
            RichText::new(format!("{ratio:.2}"))
                .size(12.0)
                .color(p.text_primary),
        );
    });
}
