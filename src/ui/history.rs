//! 剪切板历史窗口。

use super::host::open_settings;
use super::style::{GREEN, RED};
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

pub(super) struct HistoryApp {
    items: Vec<clip::HistItem>,
    /// 图片缩略图纹理，按历史 id 缓存
    thumbs: HashMap<u64, TextureHandle>,
    /// 悬停全文缓存
    tips: HashMap<u64, String>,
    /// 点击缩略图后的大图预览
    preview: Option<ImagePreview>,
    error: Option<String>,
    status: Option<(bool, String)>,
    last_fetch: Instant,
}

impl HistoryApp {
    pub(super) fn new() -> Self {
        let mut s = Self {
            items: Vec::new(),
            thumbs: HashMap::new(),
            tips: HashMap::new(),
            preview: None,
            error: None,
            status: None,
            last_fetch: Instant::now() - Duration::from_secs(60),
        };
        s.refresh();
        s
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
            }
            Err(e) => {
                self.items.clear();
                self.thumbs.clear();
                self.tips.clear();
                self.preview = None;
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

    fn tip_for(&mut self, id: u64, fallback: &str) -> String {
        if let Some(t) = self.tips.get(&id) {
            return t.clone();
        }
        let t = clip::api_text(id).unwrap_or_else(|_| fallback.to_string());
        // 过长时 tooltip 仍可读，截一段并标明还有更多
        let tip = if t.chars().count() > 4000 {
            let mut s: String = t.chars().take(4000).collect();
            s.push_str("\n…");
            s
        } else {
            t
        };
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
}

impl eframe::App for HistoryApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 约每秒刷新一次，本机新复制的也会出现
        if self.last_fetch.elapsed() >= Duration::from_secs(1) {
            self.refresh();
        }
        self.ensure_thumbs(ui.ctx());
        ui.ctx().request_repaint_after(Duration::from_millis(500));

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.preview = None;
        }

        if self.preview.is_some() {
            self.show_preview(ui);
            return;
        }

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("剪切板历史");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button("设置…").clicked() {
                        if let Err(e) = open_settings() {
                            self.status = Some((true, e));
                        }
                    }
                    if ui.button("刷新").clicked() {
                        self.refresh();
                    }
                });
            });
            ui.label(RichText::new("记本机复制；开同步也会记对面发来的。约 40 条，退出清空。").weak());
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
            let items = self.items.clone();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for it in &items {
                    let thumb = self.thumbs.get(&it.id).cloned();
                    let row = egui::Frame::group(ui.style()).inner_margin(egui::Margin::symmetric(10, 8));
                    row.show(ui, |ui| {
                        // 三列定宽，类似 CSS grid：缩略图 | 文字(弹性) | 按钮
                        // 用 allocate_ui 按像素切好，不再靠嵌套 horizontal / right_to_left 猜剩余宽度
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
                                        // truncate 单行；完整内容放自定义悬停层（不用 Label 自带 tip）
                                        let resp = ui.add(
                                            egui::Label::new(RichText::new(&title).strong())
                                                .truncate()
                                                .sense(egui::Sense::hover()),
                                        );
                                        if resp.hovered() {
                                            let tip = self.tip_for(it.id, &title);
                                            resp.show_tooltip_ui(|ui| {
                                                ui.set_max_width(420.0);
                                                ui.label(tip);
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
                            // 只占固定宽高槽位，按钮本身不拉伸（centered_and_justified 会把子控件拉满）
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
            if let Some(id) = paste_id {
                self.status = Some(match clip::api_paste(id) {
                    Ok(()) => (false, "已复制。".into()),
                    Err(e) => (true, e),
                });
                self.refresh();
            }
        });
    }
}

impl HistoryApp {
    fn show_preview(&mut self, ui: &mut egui::Ui) {
        let mut paste = false;
        let mut close = false;
        let mut reset_view = false;
        let id = self.preview.as_ref().map(|p| p.id).unwrap_or(0);
        let px = self.preview.as_ref().map(|p| (p.px_w, p.px_h)).unwrap_or((0, 0));

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("图片预览");
                ui.label(RichText::new(format!("{}×{}", px.0, px.1)).weak());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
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
        });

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
}
