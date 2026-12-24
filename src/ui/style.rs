//! 设置 / 历史窗口共用的样式和颜色。

use crate::config::Edge;
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Stroke, Visuals};

pub(super) const EDGES: [(Edge, &str); 4] = [(Edge::Left, "左边"), (Edge::Right, "右边"), (Edge::Top, "上边"), (Edge::Bottom, "下边")];

pub(super) const RED: Color32 = Color32::from_rgb(214, 69, 65);
pub(super) const GREEN: Color32 = Color32::from_rgb(46, 160, 90);
pub(super) const ACCENT: Color32 = Color32::from_rgb(61, 111, 216);
pub(super) const BG: Color32 = Color32::from_rgb(18, 20, 26);
pub(super) const SIDEBAR: Color32 = Color32::from_rgb(28, 31, 38);
pub(super) const CARD: Color32 = Color32::from_rgb(36, 40, 50);
pub(super) const HOVER: Color32 = Color32::from_rgb(42, 46, 56);
pub(super) const TEXT: Color32 = Color32::from_rgb(232, 234, 238);
pub(super) const MUTED: Color32 = Color32::from_rgb(154, 160, 172);

pub(super) fn style(ctx: &egui::Context) {
    ctx.global_style_mut(|s| {
        for f in s.text_styles.values_mut() {
            f.size *= 1.12;
        }
        s.spacing.item_spacing = egui::vec2(10.0, 8.0);
        s.spacing.button_padding = egui::vec2(14.0, 7.0);
        s.spacing.interact_size.y = 32.0;
        s.spacing.window_margin = Margin::same(0);
    });

    let mut v = Visuals::dark();
    v.dark_mode = true;
    v.override_text_color = Some(TEXT);
    v.weak_text_color = Some(MUTED);
    v.panel_fill = BG;
    v.window_fill = BG;
    v.extreme_bg_color = Color32::from_rgb(22, 24, 30);
    v.faint_bg_color = CARD;
    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.inactive.bg_fill = Color32::from_rgb(48, 52, 64);
    v.widgets.hovered.bg_fill = Color32::from_rgb(58, 64, 78);
    v.widgets.active.bg_fill = ACCENT;
    v.widgets.open.bg_fill = Color32::from_rgb(48, 52, 64);
    v.selection.bg_fill = ACCENT;
    v.window_stroke = Stroke::NONE;
    ctx.set_visuals(v);
}

pub(super) fn card() -> Frame {
    Frame::new()
        .fill(CARD)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
}

pub(super) fn sidebar_frame() -> Frame {
    Frame::new()
        .fill(SIDEBAR)
        .inner_margin(Margin::symmetric(12, 14))
}
