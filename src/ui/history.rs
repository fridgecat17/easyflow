//! 设置窗口里的剪切板历史 tab。

use super::style::{card, GREEN, RED};
use crate::clip;
use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::time::{Duration, Instant};

struct ImagePreview {
    id: u64,
    tex: TextureHandle,
    px_w: u32,
    px_h: u32,
    /// 1.0 = 适应窗口
    zoom: f32,
    pan: egui::Vec2,
}

struct TextPreview {
    id: u64,
    text: String,
}

pub(super) struct HistoryPanel {
    items: Vec<clip::HistItem>,
    /// 图片缩略图纹理，按历史 id 缓存
    thumbs: HashMap<u64, TextureHandle>,
    /// 悬停摘要缓存
    tips: HashMap<u64, String>,
    /// 点击缩略图后的大图预览
    preview: Option<ImagePreview>,
    /// 点击文字条目后的全文预览
    text_preview: Option<TextPreview>,
    error: Option<String>,
    status: Option<(bool, String)>,
    last_fetch: Instant,
}

impl HistoryPanel {
    pub(super) fn new() -> Self {
        let mut s = Self {
            items: Vec::new(),
            thumbs: HashMap::new(),
            tips: HashMap::new(),
            preview: None,
            text_preview: None,
            error: None,
            status: None,
            last_fetch: Instant::now() - Duration::from_secs(60),
        };
        s.refresh();
        s
    }

    pub(super) fn showing_preview(&self) -> bool {
        self.preview.is_some() || self.text_preview.is_some()
    }

    pub(super) fn close_preview(&mut self) {
        self.preview = None;
        self.text_preview = None;
        self.status = None;
    }

    fn refresh(&mut self) {
        match clip::api_list() {
            Ok(items) => {
                self.items = items;
                self.error = None;
                let keep: std::collections::HashSet<u64> = self.items.iter().map(|i| i.id).collect();
                self.thumbs.retain(|id, _| keep.contains(id));
                self.tips.retain(|id, _| keep.contains(id));
                if self.preview.as_ref().is_some_and(|p| !keep.contains(&p.id)) {
                    self.preview = None;
                }
                if self.text_preview.as_ref().is_some_and(|p| !keep.contains(&p.id)) {
                    self.text_preview = None;
                }
            }
            Err(e) => {
                self.items.clear();
                self.thumbs.clear();
                self.tips.clear();
                self.preview = None;
                self.text_preview = None;
                self.error = Some(e);
            }
        }
        self.last_fetch = Instant::now();
    }

    fn open_preview(&mut self, ctx: &egui::Context, id: u64) {
        match clip::api_image(id) {
            Ok((w, h, rgba)) => {
                let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                let tex = ctx.load_texture(format!("hist-preview-{id}"), img, TextureOptions::LINEAR);
                self.preview = Some(ImagePreview {
                    id,
                    tex,
                    px_w: w,
                    px_h: h,
                    zoom: 1.0,
                    pan: egui::Vec2::ZERO,
                });
                self.status = None;
            }
            Err(e) => self.status = Some((true, e)),
        }
    }

    fn open_text_preview(&mut self, id: u64, fallback: &str) {
        let text = clip::api_text(id).unwrap_or_else(|_| fallback.to_string());
        self.text_preview = Some(TextPreview { id, text });
        self.preview = None;
        self.status = None;
    }

    fn tip_for(&mut self, id: u64, fallback: &str) -> String {
        if let Some(t) = self.tips.get(&id) {
            return t.clone();
        }
        let t = clip::api_text(id).unwrap_or_else(|_| fallback.to_string());
        let tip = truncate_tooltip(&t);
        self.tips.insert(id, tip.clone());
        tip
    }

    fn ensure_thumbs(&mut self, ctx: &egui::Context) {
        for it in &self.items {
            if it.kind != "图片" || self.thumbs.contains_key(&it.id) {
                continue;
            }
            if let Ok((w, h, rgba)) = clip::api_thumb(it.id) {
                let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                let tex = ctx.load_texture(format!("hist-{}", it.id), img, TextureOptions::LINEAR);
                self.thumbs.insert(it.id, tex);
            }
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        // 约每秒刷新一次，本机新复制的也会出现
        if self.last_fetch.elapsed() >= Duration::from_secs(1) {
            self.refresh();
        }
        self.ensure_thumbs(ui.ctx());
        ui.ctx().request_repaint_after(Duration::from_millis(500));

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.preview = None;
            self.text_preview = None;
        }

        if self.preview.is_some() {
            self.show_preview(ui);
            return;
        }
        if self.text_preview.is_some() {
            self.show_text_preview(ui);
            return;
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new("记本机复制；开同步也会记对面发来的。约 40 条，退出清空。").weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("刷新").clicked() {
                    self.refresh();
                }
            });
        });
        if let Some(err) = &self.error {
            ui.add_space(6.0);
            ui.label(RichText::new(err).color(RED));
            return;
        }
        if let Some((is_err, text)) = &self.status {
            ui.label(RichText::new(text).color(if *is_err { RED } else { GREEN }));
        }
        ui.add_space(4.0);
        if self.items.is_empty() {
            ui.label("暂无记录。");
            return;
        }

        let mut paste_id = None;
        let mut preview_id = None;
        let mut text_preview_id: Option<(u64, String)> = None;
        let items = self.items.clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for it in &items {
                let thumb = self.thumbs.get(&it.id).cloned();
                let row = card().inner_margin(egui::Margin::symmetric(10, 8));
                row.show(ui, |ui| {
                    // 三列定宽，类似 CSS grid：缩略图 | 文字(弹性) | 按钮
                    const THUMB: f32 = 56.0;
                    const BTN_W: f32 = 80.0;
                    const ROW_H: f32 = 56.0;
                    let gap = ui.spacing().item_spacing.x;
                    let total = ui.available_width();
                    let thumb_w = if thumb.is_some() { THUMB + gap } else { 0.0 };
                    let text_w = (total - thumb_w - BTN_W - gap).max(48.0);

                    ui.horizontal(|ui| {
                        ui.set_min_height(ROW_H);
                        if let Some(tex) = thumb {
                            ui.allocate_ui(egui::vec2(THUMB, ROW_H), |ui| {
                                ui.centered_and_justified(|ui| {
                                    let resp = ui.add(
                                        egui::Image::new((tex.id(), egui::vec2(THUMB, THUMB)))
                                            .fit_to_exact_size(egui::vec2(THUMB, THUMB))
                                            .sense(egui::Sense::click()),
                                    );
                                    if resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if resp.clicked() {
                                        preview_id = Some(it.id);
                                    }
                                    resp.on_hover_text("点击预览放大");
                                });
                            });
                        }
                        ui.allocate_ui_with_layout(
                            egui::vec2(text_w, ROW_H),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(text_w);
                                    let title = if it.kind == "图片" {
                                        format!("图片 {}", it.preview)
                                    } else {
                                        it.preview.clone()
                                    };
                                    let is_image = it.kind == "图片";
                                    let resp = ui.add(
                                        egui::Label::new(RichText::new(&title).strong())
                                            .truncate()
                                            .show_tooltip_when_elided(false)
                                            .sense(if is_image {
                                                egui::Sense::hover()
                                            } else {
                                                egui::Sense::click()
                                            }),
                                    );
                                    if !is_image && resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if !is_image && resp.clicked() {
                                        text_preview_id = Some((it.id, title.clone()));
                                    }
                                    if resp.hovered() {
                                        let tip = self.tip_for(it.id, &title);
                                        resp.show_tooltip_ui(|ui| {
                                            ui.set_max_width(420.0);
                                            ui.add(egui::Label::new(tip).wrap());
                                        });
                                    }
                                    ui.label(
                                        RichText::new(format!("{} · {}", it.source, it.kind))
                                            .small()
                                            .weak(),
                                    );
                                });
                            },
                        );
                        ui.allocate_ui(egui::vec2(BTN_W, ROW_H), |ui| {
                            let btn = egui::Button::new("复制");
                            let size = egui::vec2(BTN_W, 28.0);
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(BTN_W, ROW_H), egui::Sense::hover());
                            let btn_rect = egui::Rect::from_center_size(rect.center(), size);
                            if ui.put(btn_rect, btn).clicked() {
                                paste_id = Some(it.id);
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }
        });
        if let Some(id) = preview_id {
            self.open_preview(ui.ctx(), id);
        }
        if let Some((id, fallback)) = text_preview_id {
            self.open_text_preview(id, &fallback);
        }
        if let Some(id) = paste_id {
            self.status = Some(match clip::api_paste(id) {
                Ok(()) => (false, "已复制。".into()),
                Err(e) => (true, e),
            });
            self.refresh();
        }
    }

    fn show_preview(&mut self, ui: &mut egui::Ui) {
        let mut paste = false;
        let mut close = false;
        let mut reset_view = false;
        let id = self.preview.as_ref().map(|p| p.id).unwrap_or(0);
        let px = self.preview.as_ref().map(|p| (p.px_w, p.px_h)).unwrap_or((0, 0));

        ui.horizontal(|ui| {
            ui.label(RichText::new("图片预览").strong());
            ui.label(RichText::new(format!("{}×{}", px.0, px.1)).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("返回").clicked() {
                    close = true;
                }
                if ui.button("复制").clicked() {
                    paste = true;
                }
                if ui.button("适应窗口").clicked() {
                    reset_view = true;
                }
            });
        });
        ui.label(RichText::new("滚轮缩放，拖动平移；Esc 或「返回」回到列表。").weak());
        if let Some((is_err, text)) = &self.status {
            ui.label(RichText::new(text).color(if *is_err { RED } else { GREEN }));
        }
        ui.add_space(4.0);

        let Some(preview) = self.preview.as_mut() else { return };
        if reset_view {
            preview.zoom = 1.0;
            preview.pan = egui::Vec2::ZERO;
        }

        let view = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(view, egui::Sense::click_and_drag());
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if resp.hovered() && scroll.abs() > 0.1 {
            let factor = (1.0 + scroll * 0.002).clamp(0.85, 1.2);
            preview.zoom = (preview.zoom * factor).clamp(0.25, 8.0);
        }
        if resp.dragged() {
            preview.pan += resp.drag_delta();
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_gray(28));

        let iw = preview.px_w.max(1) as f32;
        let ih = preview.px_h.max(1) as f32;
        let fit = (rect.width() / iw).min(rect.height() / ih).max(0.01);
        let size = egui::vec2(iw * fit * preview.zoom, ih * fit * preview.zoom);
        let img_rect = egui::Rect::from_center_size(rect.center() + preview.pan, size);
        painter.image(
            preview.tex.id(),
            img_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        if resp.hovered() {
            ui.ctx().set_cursor_icon(if resp.dragged() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            });
        }

        if paste && id != 0 {
            self.status = Some(match clip::api_paste(id) {
                Ok(()) => (false, "已复制。".into()),
                Err(e) => (true, e),
            });
        }
        if close {
            self.preview = None;
            self.status = None;
        }
    }
    fn show_text_preview(&mut self, ui: &mut egui::Ui) {
        let mut paste = false;
        let mut close = false;
        let id = self.text_preview.as_ref().map(|p| p.id).unwrap_or(0);
        let char_count = self
            .text_preview
            .as_ref()
            .map(|p| p.text.chars().count())
            .unwrap_or(0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("全文预览").strong());
            ui.label(RichText::new(format!("{char_count} 字符")).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("返回").clicked() {
                    close = true;
                }
                if ui.button("复制").clicked() {
                    paste = true;
                }
            });
        });
        ui.label(RichText::new("可滚动查看并选中全部内容；Esc 或「返回」回到列表。").weak());
        if let Some((is_err, text)) = &self.status {
            ui.label(RichText::new(text).color(if *is_err { RED } else { GREEN }));
        }
        ui.add_space(4.0);

        let Some(preview) = self.text_preview.as_ref() else { return };
        card()
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(&preview.text).wrap().selectable(true));
                    });
            });

        if paste && id != 0 {
            self.status = Some(match clip::api_paste(id) {
                Ok(()) => (false, "已复制。".into()),
                Err(e) => (true, e),
            });
        }
        if close {
            self.text_preview = None;
            self.status = None;
        }
    }
}

/// 悬停 tooltip 限制行数和字数，避免撑出窗口导致鼠标下方反复闪烁；完整内容点击条目查看。
fn truncate_tooltip(text: &str) -> String {
    const MAX_LINES: usize = 12;
    const MAX_CHARS: usize = 600;
    let mut lines = Vec::new();
    let mut chars = 0;
    let mut truncated = false;
    for (i, line) in text.lines().enumerate() {
        if i >= MAX_LINES {
            truncated = true;
            break;
        }
        let line_chars = line.chars().count();
        if chars + line_chars > MAX_CHARS {
            let remain = MAX_CHARS.saturating_sub(chars);
            let s: String = line.chars().take(remain).collect();
            lines.push(s);
            truncated = true;
            break;
        }
        lines.push(line.to_string());
        chars += line_chars + 1;
    }
    let mut out = lines.join("\n");
    if truncated {
        out.push_str("\n…（点击条目查看全部）");
    }
    out
}
