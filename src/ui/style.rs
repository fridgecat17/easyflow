//! 设置 / 历史窗口共用的样式和颜色。

use crate::config::Edge;
use eframe::egui::{self, Color32};

pub(super) const EDGES: [(Edge, &str); 4] = [(Edge::Left, "左边"), (Edge::Right, "右边"), (Edge::Top, "上边"), (Edge::Bottom, "下边")];

pub(super) const RED: Color32 = Color32::from_rgb(214, 69, 65);
pub(super) const GREEN: Color32 = Color32::from_rgb(46, 160, 90);

pub(super) fn style(ctx: &egui::Context) {
    ctx.global_style_mut(|s| {
        for f in s.text_styles.values_mut() {
            f.size *= 1.15;
        }
        s.spacing.item_spacing = egui::vec2(10.0, 9.0);
        s.spacing.button_padding = egui::vec2(16.0, 7.0);
    });
}
