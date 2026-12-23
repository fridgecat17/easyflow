//! 设置 / 向导 / 剪切板历史窗口（egui），Windows 和 macOS 用同一套界面。
//!
//! 窗口跑在 easyflow 自己的子进程里（`easyflow ui-setup` / `ui-settings` / `ui-history`）：
//! 托盘 / 菜单栏进程继续用各自的原生代码，互不干扰；设置写入配置文件后自动生效，
//! 剪切板历史则通过本机端口向托盘进程查询。

use crate::clip;
use crate::config::{self, Edge};
use crate::{hidpp, peers, platform};
use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use hidapi::HidApi;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- 托盘 / 菜单栏进程这一侧：打开窗口

thread_local! {
    static SETTINGS_CHILD: RefCell<Option<Child>> = const { RefCell::new(None) };
    static HISTORY_CHILD: RefCell<Option<Child>> = const { RefCell::new(None) };
}

/// 面板进程自己持有的单实例锁（进程退出时自动释放）
static UI_LOCK: Mutex<Option<File>> = Mutex::new(None);

fn spawn(arg: &str) -> Result<Child, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    allow_foreground(u32::MAX); // ASFW_ANY：允许新窗口抢前台
    Command::new(exe).arg(arg).spawn().map_err(|e| format!("无法打开窗口：{e}"))
}

fn ui_lock_path(kind: &str) -> PathBuf {
    std::env::temp_dir().join(format!("easyflow-ui-{kind}.lock"))
}

/// 尝试独占面板锁；拿到则由调用方一直拿着（放到 UI_LOCK 里），拿不到说明已有实例
fn try_acquire_ui_lock(kind: &str) -> Option<File> {
    #[cfg(unix)]
    {
        extern "C" {
            fn flock(fd: i32, op: i32) -> i32;
        }
        use std::os::fd::AsRawFd;
        let f = OpenOptions::new().create(true).truncate(false).write(true).open(ui_lock_path(kind)).ok()?;
        if unsafe { flock(f.as_raw_fd(), 2 | 4) } != 0 {
            // LOCK_EX | LOCK_NB
            return None;
        }
        Some(f)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // share_mode(0) = 不与其它进程共享，已有实例打开时会失败
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .share_mode(0)
            .open(ui_lock_path(kind))
            .ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = kind;
        Some(File::create(ui_lock_path("dummy")).ok()?)
    }
}

fn ui_already_open(kind: &str) -> bool {
    try_acquire_ui_lock(kind).is_none()
}

fn hold_ui_lock(kind: &str) -> bool {
    let Some(f) = try_acquire_ui_lock(kind) else {
        return false;
    };
    *UI_LOCK.lock().unwrap() = Some(f);
    true
}

/// 按命令行参数找已在跑的面板进程（丢了 Child 句柄时也能找到）
fn find_ui_pid(arg: &str) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("pgrep").args(["-f", &format!("MacOS/easyflow {arg}")]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let me = std::process::id();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .find(|&pid| pid != me)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = arg;
        None
    }
}

fn focus_existing(arg: &str, title: &str) {
    if let Some(pid) = find_ui_pid(arg) {
        focus_window(pid, title);
    }
    let _ = focus_window_by_title(title);
}

/// 已在运行则把窗口拉到前台；否则新开一个。全局同一类面板只允许一个。
fn ensure_child(
    slot: &'static std::thread::LocalKey<RefCell<Option<Child>>>,
    arg: &str,
    title: &str,
) -> Result<(), String> {
    let kind = match arg {
        "ui-settings" => "settings",
        "ui-history" => "history",
        "ui-setup" => "setup",
        other => other,
    };
    slot.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(child) = c.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                focus_window(child.id(), title);
                return Ok(());
            }
        }
        // 锁还在 = 别的进程已经开着（本进程丢了 Child、或是从另一个面板点开的）
        if ui_already_open(kind) {
            focus_existing(arg, title);
            return Ok(());
        }
        if focus_window_by_title(title) {
            return Ok(());
        }
        *c = Some(spawn(arg)?);
        Ok(())
    })
}

const SETTINGS_TITLE: &str = "easyflow 设置";
const HISTORY_TITLE: &str = "easyflow 剪切板历史";

/// 打开设置窗口；已打开则提到前台
pub fn open_settings() -> Result<(), String> {
    ensure_child(&SETTINGS_CHILD, "ui-settings", SETTINGS_TITLE)
}

/// 打开剪切板历史；已打开则提到前台
pub fn open_history() -> Result<(), String> {
    ensure_child(&HISTORY_CHILD, "ui-history", HISTORY_TITLE)
}

#[cfg(windows)]
fn allow_foreground(pid: u32) {
    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(pid: u32) -> i32;
    }
    unsafe { AllowSetForegroundWindow(pid) };
}

/// 把已打开的设置 / 历史窗口提到最前（避免埋在别的窗口下面）
fn focus_window(pid: u32, _title: &str) {
    #[cfg(windows)]
    {
        if let Some((hwnd, _)) = find_hwnd(Some(pid), None) {
            bring_hwnd(hwnd, pid);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"System Events\" to set frontmost of first process whose unix id is {pid} to true"
        );
        let _ = Command::new("osascript").args(["-e", &script]).status();
    }
}

/// 按窗口标题找已打开的设置 / 历史（跨进程，面板之间互开时用）
fn focus_window_by_title(title: &str) -> bool {
    #[cfg(windows)]
    {
        if let Some((hwnd, pid)) = find_hwnd(None, Some(title)) {
            bring_hwnd(hwnd, pid);
            return true;
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        // 注意：AppleScript 即便 `return false`，osascript 的退出码仍是 0。
        // 必须看 stdout，否则会误判“窗口已存在”而不再启动子进程，面板就打不开。
        let esc = title.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "tell application \"System Events\"\n\
               try\n\
                 repeat with p in (every process whose name is \"easyflow\")\n\
                   try\n\
                     set w to first window of p whose name is \"{esc}\"\n\
                     set frontmost of p to true\n\
                     perform action \"AXRaise\" of w\n\
                     return true\n\
                   end try\n\
                 end repeat\n\
               end try\n\
               return false\n\
             end tell"
        );
        let Ok(out) = Command::new("osascript").args(["-e", &script]).output() else {
            return false;
        };
        out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = title;
        false
    }
}

#[cfg(windows)]
fn find_hwnd(pid: Option<u32>, title: Option<&str>) -> Option<(*mut std::ffi::c_void, u32)> {
    type Hwnd = *mut std::ffi::c_void;
    struct Find {
        pid: Option<u32>,
        title: Option<Vec<u16>>,
        hwnd: Hwnd,
        found_pid: u32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: Option<unsafe extern "system" fn(Hwnd, isize) -> i32>, p: isize) -> i32;
        fn GetWindowThreadProcessId(h: Hwnd, pid: *mut u32) -> u32;
        fn IsWindowVisible(h: Hwnd) -> i32;
        fn GetWindow(h: Hwnd, cmd: u32) -> Hwnd;
        fn GetWindowTextW(h: Hwnd, buf: *mut u16, n: i32) -> i32;
    }
    unsafe extern "system" fn each(h: Hwnd, p: isize) -> i32 {
        let find = &mut *(p as *mut Find);
        if IsWindowVisible(h) == 0 || !GetWindow(h, 4).is_null() {
            return 1;
        }
        let mut wpid = 0u32;
        GetWindowThreadProcessId(h, &mut wpid);
        if let Some(want) = find.pid {
            if wpid != want {
                return 1;
            }
        }
        if let Some(want) = &find.title {
            let mut buf = vec![0u16; 512];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            if n <= 0 || buf[..n as usize] != want[..] {
                return 1;
            }
        }
        find.hwnd = h;
        find.found_pid = wpid;
        0
    }
    let title_w = title.map(|t| t.encode_utf16().collect::<Vec<u16>>());
    let mut find = Find {
        pid,
        title: title_w,
        hwnd: std::ptr::null_mut(),
        found_pid: 0,
    };
    unsafe {
        EnumWindows(Some(each), &mut find as *mut _ as isize);
    }
    if find.hwnd.is_null() {
        None
    } else {
        Some((find.hwnd, find.found_pid))
    }
}

#[cfg(windows)]
fn bring_hwnd(hwnd: *mut std::ffi::c_void, pid: u32) {
    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(h: *mut std::ffi::c_void, cmd: i32) -> i32;
        fn SetForegroundWindow(h: *mut std::ffi::c_void) -> i32;
    }
    unsafe {
        allow_foreground(pid);
        ShowWindow(hwnd, 9); // SW_RESTORE
        SetForegroundWindow(hwnd);
    }
}

/// 第一次运行：打开向导窗口并等它关闭。返回配置是否已经可用（用户中途关掉则为 false）
pub fn run_setup_and_wait() -> Result<bool, String> {
    spawn("ui-setup")?.wait().map_err(|e| e.to_string())?;
    Ok(config::load(None).map(|c| !c.edges.is_empty()).unwrap_or(false))
}

// ---------------------------------------------------------------- 窗口这一侧

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 第一次运行的向导：完成后显示“设置完成”，然后关闭
    Setup,
    /// 日常设置页
    Settings,
    /// 剪切板历史（点选一条写回系统剪切板）
    History,
}

const EDGES: [(Edge, &str); 4] = [(Edge::Left, "左边"), (Edge::Right, "右边"), (Edge::Top, "上边"), (Edge::Bottom, "下边")];

const RED: Color32 = Color32::from_rgb(214, 69, 65);
const GREEN: Color32 = Color32::from_rgb(46, 160, 90);

pub fn run(mode: Mode) -> Result<(), String> {
    if mode == Mode::History {
        return run_history();
    }
    // 还没有配置（或配置里没有任何边）时，设置页没有意义，先走向导
    let configured = config::load(None).map(|c| !c.edges.is_empty()).unwrap_or(false);
    let mode = if configured { mode } else { Mode::Setup };

    let title = if mode == Mode::Setup {
        "easyflow 设置向导"
    } else {
        SETTINGS_TITLE
    };
    let kind = if mode == Mode::Setup { "setup" } else { "settings" };
    // 已有同名面板：提到前台后自己退出，避免点一次开一个
    if !hold_ui_lock(kind) {
        focus_existing(if mode == Mode::Setup { "ui-setup" } else { "ui-settings" }, title);
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([580.0, 660.0])
            .with_min_inner_size([480.0, 420.0])
            .with_title(title),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(mode)))
        }),
    )
    .map_err(|e| format!("无法打开窗口：{e}"))
}

fn run_history() -> Result<(), String> {
    if !hold_ui_lock("history") {
        focus_existing("ui-history", HISTORY_TITLE);
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 560.0])
            .with_min_inner_size([400.0, 360.0])
            .with_title(HISTORY_TITLE),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        HISTORY_TITLE,
        options,
        Box::new(|cc| {
            style(&cc.egui_ctx);
            Ok(Box::new(HistoryApp::new()))
        }),
    )
    .map_err(|e| format!("无法打开窗口：{e}"))
}

struct ImagePreview {
    id: u64,
    tex: TextureHandle,
    px_w: u32,
    px_h: u32,
    /// 1.0 = 适应窗口
    zoom: f32,
    pan: egui::Vec2,
}

struct HistoryApp {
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
    fn new() -> Self {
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

fn style(ctx: &egui::Context) {
    ctx.global_style_mut(|s| {
        for f in s.text_styles.values_mut() {
            f.size *= 1.15;
        }
        s.spacing.item_spacing = egui::vec2(10.0, 9.0);
        s.spacing.button_padding = egui::vec2(16.0, 7.0);
    });
}

struct Found {
    name: String,
    /// 这台电脑是通道几（1 起始）
    me: u8,
    /// 鼠标一共有几个通道
    n: u8,
}

#[derive(Clone)]
enum Screen {
    /// 正在识别鼠标
    Scan,
    NotFound(String),
    /// 给其它通道的电脑选边
    Assign,
    /// 向导完成
    Done,
    Settings,
}

struct Form {
    autostart: bool,
    #[cfg(target_os = "macos")]
    reverse: bool,
    peer_check: bool,
    force_switch: bool,
    clipboard_sync: bool,
    group: String,
}

struct App {
    mode: Mode,
    screen: Screen,
    scan: Option<Receiver<Result<Found, String>>>,
    found: Option<Found>,
    /// （通道号，放在哪一边；None = 没有这台）
    slots: Vec<(u8, Option<Edge>)>,
    // 向导里的附加选项（只在第一次设置时问）
    wiz_autostart: bool,
    #[cfg(target_os = "macos")]
    wiz_reverse: bool,
    form: Form,
    /// 开机自启动当前的真实状态（保存时和表单比较，避免无谓地改注册表 / LaunchAgent）
    autostart_now: bool,
    /// （是不是错误, 文字）
    status: Option<(bool, String)>,
    /// 查找设备时长（秒）
    discover_secs: u32,
    discovering: bool,
    discover_left: u64,
    peer_list: Vec<peers::FoundPeer>,
    last_peer_poll: Instant,
    /// 上次是否在查找中；用于查找结束时自动写入找到的地址
    was_discovering: bool,
    /// 中继在线状态；None = 还没问到（旧进程或服务未起来）
    relay: Option<clip::RelayStatus>,
}

fn load_form() -> (Form, Option<String>) {
    let autostart = platform::autostart_enabled();
    match config::load(None) {
        Ok(c) => (
            Form {
                autostart,
                #[cfg(target_os = "macos")]
                reverse: c.reverse_scroll,
                peer_check: c.peer_check,
                force_switch: c.force_switch,
                clipboard_sync: c.clipboard_sync,
                group: c.peer_group,
            },
            None,
        ),
        Err(e) => (
            Form {
                autostart,
                #[cfg(target_os = "macos")]
                reverse: false,
                peer_check: false,
                force_switch: true,
                clipboard_sync: false,
                group: String::new(),
            },
            Some(e),
        ),
    }
}

fn scan() -> Result<Found, String> {
    let mut api = HidApi::new().map_err(|e| e.to_string())?;
    let eps = hidpp::discover(&mut api, false);
    let Some(ep) = eps.first() else {
        #[allow(unused_mut)]
        let mut msg = String::from("没有找到支持 Easy-Switch 的罗技鼠标。\n\n请确认鼠标现在连在这台电脑上（蓝牙或接收器），然后重试。");
        #[cfg(target_os = "macos")]
        if platform::hid_access() != 0 {
            msg.push_str(
                "\n\n另外：easyflow 还没有“输入监控”权限。请在 系统设置 → 隐私与安全性 → 输入监控 里勾选它，然后重新打开 easyflow。",
            );
        }
        return Err(msg);
    };
    Ok(Found { name: ep.name.clone(), me: ep.cur + 1, n: ep.nhosts })
}

/// 用系统默认的文本编辑器打开配置文件
fn open_config_file() -> Result<(), String> {
    let path = config::active_path().ok_or("找不到配置文件")?;
    #[cfg(windows)]
    let r = Command::new("notepad.exe").arg(&path).spawn();
    #[cfg(target_os = "macos")]
    let r = Command::new("open").arg("-t").arg(&path).spawn(); // -t：用文本编辑器，而不是按 .toml 关联的程序
    r.map(|_| ()).map_err(|e| format!("无法打开 {}：{e}", path.display()))
}

impl App {
    fn new(mode: Mode) -> App {
        let (form, err) = load_form();
        let autostart_now = form.autostart;
        let mut app = App {
            mode,
            screen: if mode == Mode::Setup { Screen::Scan } else { Screen::Settings },
            scan: None,
            found: None,
            slots: Vec::new(),
            wiz_autostart: true,
            #[cfg(target_os = "macos")]
            wiz_reverse: form.reverse,
            form,
            autostart_now,
            status: err.map(|e| (true, e)),
            discover_secs: 30,
            discovering: false,
            discover_left: 0,
            peer_list: Vec::new(),
            last_peer_poll: Instant::now() - Duration::from_secs(60),
            was_discovering: false,
            relay: None,
        };
        app.poll_peers(true);
        app
    }

    /// 刷新同组设备列表；查找结束后把地址写入配置
    fn poll_peers(&mut self, force: bool) {
        if !force && self.last_peer_poll.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.last_peer_poll = Instant::now();
        if let Ok((on, left)) = peers::api_status() {
            self.discovering = on;
            self.discover_left = left;
        }
        if let Ok(list) = peers::api_list() {
            self.peer_list = list;
        }
        self.relay = clip::api_relay().ok();
        if self.was_discovering && !self.discovering {
            let n = self.peer_list.iter().filter(|p| p.online || p.channel != 0).count();
            let _ = self.persist_found_hosts();
            self.status = Some((
                false,
                if n == 0 {
                    "查找结束，没有找到同组设备。".into()
                } else {
                    format!("查找结束，列表里有 {n} 台。")
                },
            ));
        }
        self.was_discovering = self.discovering;
    }

    fn relay_peer_channels(&self) -> Vec<u8> {
        let Some(st) = &self.relay else { return Vec::new() };
        if !st.connected {
            return Vec::new();
        }
        st.channels.iter().copied().filter(|c| *c != 0 && *c != st.self_ch).collect()
    }

    fn peer_on_relay(&self, p: &peers::FoundPeer, relay_peers: &[u8]) -> bool {
        if relay_peers.is_empty() {
            return false;
        }
        if p.channel != 0 {
            return relay_peers.contains(&p.channel);
        }
        // 局域网没学到通道号时：列表里只有这一台、中继上也只有一台对面，就标成中继在线
        self.peer_list.len() == 1 && relay_peers.len() == 1
    }

    fn relay_status_line(&self, ui: &mut egui::Ui) {
        if !self.form.clipboard_sync {
            return;
        }
        let Some(st) = &self.relay else {
            ui.label(RichText::new("中继：状态未知（需菜单栏程序在运行）").weak());
            return;
        };
        if !st.configured {
            return;
        }
        let (text, color) = if !st.connected {
            ("中继：未连接".to_string(), Color32::from_rgb(140, 140, 140))
        } else {
            let peers = self.relay_peer_channels();
            if peers.is_empty() {
                ("中继：已连接，对方未上线".to_string(), Color32::from_rgb(180, 140, 40))
            } else {
                let names: Vec<String> = peers.iter().map(|c| format!("通道 {c}")).collect();
                (format!("中继：已连接，{} 在线", names.join("、")), GREEN)
            }
        };
        ui.label(RichText::new(text).color(color));
    }

    fn persist_found_hosts(&mut self) -> Result<(), String> {
        let hosts = peers::api_hosts_to_save().unwrap_or_default();
        config::set_peer_options(&self.form.group, &hosts)?;
        Ok(())
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(scan());
            ctx.request_repaint();
        });
        self.scan = Some(rx);
        self.screen = Screen::Scan;
    }

    fn poll_scan(&mut self) {
        let Some(rx) = &self.scan else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.scan = None;
        match result {
            Ok(found) => {
                // 重新设置时，把现有的选择预先填上
                let old = config::load(None).map(|c| c.edges).unwrap_or_default();
                self.slots = (1..=found.n)
                    .filter(|c| *c != found.me)
                    .map(|ch| (ch, old.iter().find(|(_, c)| *c == ch).map(|(e, _)| *e)))
                    .collect();
                self.found = Some(found);
                self.status = None;
                self.screen = Screen::Assign;
            }
            Err(msg) => self.screen = Screen::NotFound(msg),
        }
    }

    fn close(ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// 从向导返回：向导模式直接关窗，设置页模式回到设置页
    fn leave_wizard(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Setup {
            Self::close(ctx);
        } else {
            self.screen = Screen::Settings;
        }
    }

    fn save_wizard(&mut self) -> Result<(), String> {
        let found = self.found.as_ref().ok_or("还没有识别到鼠标")?;
        let edges: Vec<(Edge, u8)> = self.slots.iter().filter_map(|(ch, e)| e.map(|e| (e, *ch))).collect();
        if edges.is_empty() {
            return Err("请至少给一台电脑选一个边".into());
        }
        config::save(found.me, &edges)?;
        if self.mode == Mode::Setup {
            #[cfg(target_os = "macos")]
            config::set_flag("reverse_mouse_scroll", self.wiz_reverse)?;
            if self.wiz_autostart != platform::autostart_enabled() {
                platform::autostart(self.wiz_autostart)?;
            }
        }
        Ok(())
    }

    fn save_settings(&mut self) -> Result<(), String> {
        let f = &self.form;
        config::set_flag("peer_check", f.peer_check)?;
        config::set_flag("force_switch", f.force_switch)?;
        config::set_flag("clipboard_sync", f.clipboard_sync)?;
        // 对方地址由「查找设备」写入；这里只同步分组名，并保留已找到的列表
        let hosts = peers::api_hosts_to_save().unwrap_or_else(|_| {
            config::load(None).map(|c| c.peer_hosts).unwrap_or_default()
        });
        config::set_peer_options(&f.group, &hosts)?;
        #[cfg(target_os = "macos")]
        config::set_flag("reverse_mouse_scroll", f.reverse)?;
        if f.autostart != self.autostart_now {
            platform::autostart(f.autostart)?;
            self.autostart_now = f.autostart;
        }
        Ok(())
    }

    fn status_line(&self, ui: &mut egui::Ui) {
        if let Some((is_err, text)) = &self.status {
            ui.label(RichText::new(text).color(if *is_err { RED } else { GREEN }));
        }
    }

    // ------------------------------------------------------------ 各个界面

    fn ui_scan(&mut self, ui: &mut egui::Ui) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.spinner();
            ui.add_space(12.0);
            ui.heading("正在识别鼠标…");
            ui.label("请确认鼠标现在连在这台电脑上（蓝牙或接收器）。");
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }

    fn ui_not_found(&mut self, ui: &mut egui::Ui, msg: &str) {
        ui.heading("没有找到鼠标");
        ui.add_space(6.0);
        ui.label(msg);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("重试").clicked() {
                self.start_scan(ui.ctx());
            }
            let back = if self.mode == Mode::Setup { "关闭" } else { "返回" };
            if ui.button(back).clicked() {
                self.leave_wizard(ui.ctx());
            }
        });
    }

    fn ui_assign(&mut self, ui: &mut egui::Ui) {
        ui.heading("设置屏幕边缘");
        ui.add_space(4.0);
        if let Some(f) = &self.found {
            ui.label(format!("已找到：{}", f.name));
            ui.label(RichText::new(format!("这台电脑 = 通道 {}", f.me)).strong());
        }
        ui.separator();
        ui.label("其它电脑相对本机在屏幕的哪一边：");
        ui.add_space(2.0);

        for i in 0..self.slots.len() {
            let taken: Vec<Edge> = self
                .slots
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .filter_map(|(_, (_, e))| *e)
                .collect();
            let ch = self.slots[i].0;
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(format!("通道 {ch}")).strong());
                ui.horizontal_wrapped(|ui| {
                    for (edge, label) in EDGES {
                        let selected = self.slots[i].1 == Some(edge);
                        // 已经分给别的电脑的那一边不能再选
                        if ui.add_enabled(!taken.contains(&edge), egui::RadioButton::new(selected, label)).clicked() {
                            self.slots[i].1 = Some(edge);
                        }
                    }
                    if ui.add(egui::RadioButton::new(self.slots[i].1.is_none(), "没有这台")).clicked() {
                        self.slots[i].1 = None;
                    }
                });
            });
        }

        if self.mode == Mode::Setup {
            ui.separator();
            ui.checkbox(&mut self.wiz_autostart, "开机自动运行");
            #[cfg(target_os = "macos")]
            {
                ui.checkbox(&mut self.wiz_reverse, "反转鼠标滚轮（触控板不变，需辅助功能权限）");
            }
        }

        ui.add_space(6.0);
        self.status_line(ui);
        let any = self.slots.iter().any(|(_, e)| e.is_some());
        ui.horizontal(|ui| {
            if ui.add_enabled(any, egui::Button::new("保存")).clicked() {
                match self.save_wizard() {
                    Ok(()) => {
                        self.status = None;
                        if self.mode == Mode::Setup {
                            self.screen = Screen::Done;
                        } else {
                            let (form, _) = load_form();
                            self.form = form;
                            self.status = Some((false, "已更新。".into()));
                            self.screen = Screen::Settings;
                        }
                    }
                    Err(e) => self.status = Some((true, e)),
                }
            }
            let back = if self.mode == Mode::Setup { "取消" } else { "返回" };
            if ui.button(back).clicked() {
                self.leave_wizard(ui.ctx());
            }
        });
        if !any && !self.slots.is_empty() {
            ui.label(RichText::new("至少要给一台电脑选一个边。").weak());
        }
        if self.slots.is_empty() {
            ui.label(RichText::new("这个鼠标只有一个通道，没有其它电脑可设置。").weak());
        }
    }

    fn ui_done(&mut self, ui: &mut egui::Ui) {
        ui.add_space(30.0);
        ui.heading("设置完成！");
        ui.add_space(8.0);
        #[cfg(windows)]
        let place = "屏幕右下角的托盘（可能收在“^”里）";
        #[cfg(target_os = "macos")]
        let place = "屏幕顶部的菜单栏";
        ui.label(format!("已在{place}运行。贴边即可切换；改设置点图标里的「设置…」。"));
        ui.add_space(14.0);
        if ui.button("完成").clicked() {
            Self::close(ui.ctx());
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("easyflow 设置");
        ui.add_space(2.0);

        // ---- 屏幕边缘
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("屏幕边缘").strong());
            match config::load(None) {
                Ok(c) => {
                    if let Some(me) = c.self_channel {
                        ui.label(format!("这台电脑 = 通道 {me}"));
                    }
                    for (edge, ch) in &c.edges {
                        let name = EDGES.iter().find(|(e, _)| e == edge).map_or("", |(_, n)| *n);
                        ui.label(format!("光标推到屏幕{name} → 切换到通道 {ch}"));
                    }
                }
                Err(e) => {
                    ui.label(RichText::new(e).color(RED));
                }
            }
            if ui.button("修改边缘…").clicked() {
                self.status = None;
                self.start_scan(ui.ctx());
            }
        });

        // ---- 通用
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("通用").strong());
            ui.checkbox(&mut self.form.autostart, "开机自动运行");
            #[cfg(target_os = "macos")]
            ui.checkbox(&mut self.form.reverse, "反转鼠标滚轮（需辅助功能权限）");
        });

        // ---- 局域网：在线检查 + 剪切板
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("局域网").strong());
            ui.label(RichText::new("在线检查需同一局域网；剪切板无法互 ping 时可配中转。直连不加密。").weak());
            self.relay_status_line(ui);
            ui.checkbox(&mut self.form.peer_check, "在线检查（睡眠 / 关机保护）");
            ui.add_enabled_ui(self.form.peer_check, |ui| {
                ui.checkbox(&mut self.form.force_switch, "对面没响应时允许强制切换");
            });
            ui.checkbox(&mut self.form.clipboard_sync, "同步剪切板");
            ui.add_enabled_ui(self.form.peer_check || self.form.clipboard_sync, |ui| {
                ui.label("分组名");
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.group)
                        .hint_text("同组才互通")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);
                ui.label(RichText::new("同组设备（查找时广播，平时只往已找到的地址发）").weak());
                ui.horizontal(|ui| {
                    ui.label("查找");
                    ui.add(
                        egui::DragValue::new(&mut self.discover_secs)
                            .range(5..=120)
                            .suffix(" 秒")
                            .speed(1),
                    );
                    let can = !self.discovering;
                    if ui.add_enabled(can, egui::Button::new("查找设备")).clicked() {
                        // 先保存分组，对面要用同一个才能被收到
                        let _ = config::set_peer_options(
                            &self.form.group,
                            &peers::api_hosts_to_save().unwrap_or_default(),
                        );
                        match peers::api_discover(self.discover_secs as u64) {
                            Ok(()) => {
                                self.was_discovering = true;
                                self.discovering = true;
                                self.discover_left = self.discover_secs as u64;
                                self.status = Some((false, format!("正在查找，约 {} 秒…", self.discover_secs)));
                            }
                            Err(e) => self.status = Some((true, e)),
                        }
                    }
                    if ui.button("清除").clicked() {
                        match peers::api_clear() {
                            Ok(()) => {
                                let _ = config::set_peer_options(&self.form.group, &[]);
                                self.peer_list.clear();
                                self.status = Some((false, "已清除已保存的设备。".into()));
                            }
                            Err(e) => self.status = Some((true, e)),
                        }
                    }
                });
                if self.discovering {
                    ui.label(RichText::new(format!("查找中… 还剩约 {} 秒", self.discover_left.max(1))).color(GREEN));
                    ui.ctx().request_repaint_after(Duration::from_millis(400));
                }
                if self.peer_list.is_empty() {
                    ui.label(RichText::new("还没有设备。两边填相同分组名后点「查找设备」。").weak());
                } else {
                    let relay_peers = self.relay_peer_channels();
                    for p in &self.peer_list {
                        let ch = if p.channel == 0 {
                            "—".into()
                        } else {
                            format!("通道 {}", p.channel)
                        };
                        let name = p.host.as_deref().unwrap_or("");
                        let mut line = if name.is_empty() {
                            format!("{ch}  ·  {}", p.ip)
                        } else {
                            format!("{ch}  ·  {}  ·  {}", p.ip, name)
                        };
                        let relay_hit = self.peer_on_relay(p, &relay_peers);
                        if !p.online && relay_hit {
                            line.push_str("  ·  中继在线");
                        }
                        let color = if p.online || relay_hit { GREEN } else { Color32::from_rgb(140, 140, 140) };
                        ui.label(RichText::new(line).color(color));
                    }
                }
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            });
        });

        ui.add_space(4.0);
        self.status_line(ui);
        ui.horizontal(|ui| {
            if ui.button("保存").clicked() {
                self.status = Some(match self.save_settings() {
                    Ok(()) => (false, "已保存。".into()),
                    Err(e) => (true, e),
                });
            }
            if ui.button("剪切板历史…").clicked() {
                if let Err(e) = open_history() {
                    self.status = Some((true, e));
                }
            }
            if ui.button("关闭").clicked() {
                Self::close(ui.ctx());
            }
            if ui.button("打开配置文件").clicked() {
                if let Err(e) = open_config_file() {
                    self.status = Some((true, e));
                }
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if matches!(self.screen, Screen::Scan) && self.scan.is_none() {
            self.start_scan(ui.ctx());
        }
        self.poll_scan();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // 各界面的按钮可能会改 self.screen，所以先复制一份再分派
                match self.screen.clone() {
                    Screen::Scan => self.ui_scan(ui),
                    Screen::NotFound(msg) => self.ui_not_found(ui, &msg),
                    Screen::Assign => self.ui_assign(ui),
                    Screen::Done => self.ui_done(ui),
                    Screen::Settings => {
                        self.poll_peers(false);
                        self.ui_settings(ui);
                    }
                }
            });
        });
    }
}
