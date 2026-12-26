//! ArcBit GPU-light Arc/Linear-inspired Dark & Light themes and semantic widgets.

use arcbit_core::TorrentState;
use egui::{Color32, CornerRadius, Shadow, Stroke, Visuals};

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg_canvas: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub cyan: Color32,
    pub emerald: Color32,
    pub amber: Color32,
    pub rose: Color32,
    pub slate: Color32,
}

pub const DARK_PALETTE: Palette = Palette {
    bg_canvas: Color32::from_rgb(14, 17, 23),
    bg_surface: Color32::from_rgb(21, 26, 35),
    bg_elevated: Color32::from_rgb(29, 36, 48),
    border: Color32::from_rgb(38, 46, 61),
    text_primary: Color32::from_rgb(235, 240, 248),
    text_muted: Color32::from_rgb(142, 154, 174),
    accent: Color32::from_rgb(99, 102, 241),
    cyan: Color32::from_rgb(34, 211, 238),
    emerald: Color32::from_rgb(16, 185, 129),
    amber: Color32::from_rgb(245, 158, 11),
    rose: Color32::from_rgb(244, 63, 94),
    slate: Color32::from_rgb(71, 85, 105),
};

pub const LIGHT_PALETTE: Palette = Palette {
    bg_canvas: Color32::from_rgb(246, 248, 251),
    bg_surface: Color32::from_rgb(255, 255, 255),
    bg_elevated: Color32::from_rgb(238, 242, 247),
    border: Color32::from_rgb(218, 224, 234),
    text_primary: Color32::from_rgb(18, 24, 38),
    text_muted: Color32::from_rgb(100, 116, 139),
    accent: Color32::from_rgb(79, 70, 229),
    cyan: Color32::from_rgb(8, 145, 178),
    emerald: Color32::from_rgb(5, 150, 105),
    amber: Color32::from_rgb(217, 119, 6),
    rose: Color32::from_rgb(225, 29, 72),
    slate: Color32::from_rgb(148, 163, 184),
};

pub fn palette(dark: bool) -> Palette {
    if dark {
        DARK_PALETTE
    } else {
        LIGHT_PALETTE
    }
}

/// Apply ArcBit's flat, crisp, zero-shadow visuals (renders in <1ms on integrated GPUs).
pub fn apply_theme(ctx: &egui::Context, dark: bool) {
    let p = palette(dark);
    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.panel_fill = p.bg_canvas;
    visuals.window_fill = p.bg_surface;
    visuals.extreme_bg_color = p.bg_surface;
    visuals.faint_bg_color = p.bg_elevated;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    // Zero heavy drop shadows for integrated / software GPU smoothness
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.window_corner_radius = CornerRadius::same(6);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
        p.accent.r(),
        p.accent.g(),
        p.accent.b(),
        if dark { 70 } else { 45 },
    );
    visuals.selection.stroke = Stroke::new(1.0, p.accent);

    visuals.widgets.noninteractive.bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(5);

    visuals.widgets.inactive.bg_fill = p.bg_elevated;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);

    visuals.widgets.hovered.bg_fill = p.bg_elevated;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(5);

    ctx.set_visuals(visuals);
}

pub fn state_color(state: &TorrentState, p: &Palette) -> Color32 {
    match state {
        TorrentState::Downloading => p.cyan,
        TorrentState::Seeding => p.emerald,
        TorrentState::FetchingMetadata | TorrentState::Checking { .. } => p.amber,
        TorrentState::Paused => p.slate,
        TorrentState::Error(_) => p.rose,
    }
}

pub fn draw_progress_bar(ui: &mut egui::Ui, progress: f32, color: Color32, p: &Palette) {
    let desired = egui::vec2(ui.available_width().max(64.0), 16.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 4.0, p.bg_elevated);
        let fill_w = (rect.width() * progress.clamp(0.0, 1.0)).max(0.0);
        if fill_w > 0.5 {
            let fill_rect = egui::Rect::from_min_size(rect.min, egui::vec2(fill_w, rect.height()));
            painter.rect_filled(fill_rect, 4.0, color);
        }
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(0.5, p.border),
            egui::StrokeKind::Inside,
        );
        let label = format!("{:.1}%", progress * 100.0);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(11.0),
            p.text_primary,
        );
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "—".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn format_eta(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return "∞".to_string();
    };
    if s == 0 {
        return "Done".to_string();
    }
    let days = s / 86_400;
    let hours = (s % 86_400) / 3600;
    let mins = (s % 3600) / 60;
    let rem = s % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {rem}s")
    } else {
        format!("{rem}s")
    }
}
