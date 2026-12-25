//! 设置页和首次向导。

use super::history::HistoryPanel;
use super::host::take_settings_tab;
use super::style::{card, sidebar_frame, ACCENT, EDGES, GREEN, HOVER, MUTED, RED, TEXT};
use super::Mode;
use crate::clip;
use crate::config::{self, Edge};
use crate::{hidpp, peers, platform};
use eframe::egui::{self, Color32, RichText};
use hidapi::HidApi;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Lan,
    History,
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

pub(super) struct App {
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
    /// 提示出现的时间；成功提示过几秒会自己消失
    status_at: Option<Instant>,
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
    settings_tab: SettingsTab,
    /// 托盘是否暂停；None = 还没问到
    paused: Option<bool>,
    history: HistoryPanel,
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
    let path = config::active_path().ok_or("还没有配置文件，请先完成设置向导")?;
    #[cfg(windows)]
    let r = Command::new("notepad.exe").arg(&path).spawn();
    #[cfg(target_os = "macos")]
    let r = Command::new("open").arg("-t").arg(&path).spawn(); // -t：用文本编辑器，而不是按 .toml 关联的程序
    r.map(|_| ()).map_err(|e| format!("无法打开 {}：{e}", path.display()))
}

impl App {
    pub(super) fn new(mode: Mode) -> App {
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
            status_at: None,
            discover_secs: 30,
            discovering: false,
            discover_left: 0,
            peer_list: Vec::new(),
            last_peer_poll: Instant::now() - Duration::from_secs(60),
            was_discovering: false,
            relay: None,
            settings_tab: SettingsTab::General,
            paused: None,
            history: HistoryPanel::new(),
        };
        app.apply_tab_request();
        app.poll_peers(true);
        app.poll_pause();
        app
    }

    fn apply_tab_request(&mut self) {
        let Some(tab) = take_settings_tab() else { return };
        self.settings_tab = match tab.as_str() {
            "lan" => SettingsTab::Lan,
            "history" => SettingsTab::History,
            _ => SettingsTab::General,
        };
        if self.settings_tab != SettingsTab::History {
            self.history.close_preview();
        }
        self.screen = Screen::Settings;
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
        self.poll_pause();
        if self.was_discovering && !self.discovering {
            let n = self.peer_list.iter().filter(|p| p.online || p.channel != 0).count();
            let _ = self.persist_found_hosts();
            self.set_status(
                false,
                if n == 0 {
                    "查找结束，没有找到同组设备。".into()
                } else {
                    format!("查找结束，列表里有 {n} 台。")
                },
            );
        }
        self.was_discovering = self.discovering;
    }

    fn poll_pause(&mut self) {
        self.paused = clip::api_paused().ok();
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

    /// 列表上显示的通道号。局域网没学到时，若能从中继对上唯一对面，就用中继上的通道。
    fn peer_shown_channel(&self, p: &peers::FoundPeer, relay_peers: &[u8]) -> u8 {
        if p.channel != 0 {
            return p.channel;
        }
        if self.peer_on_relay(p, relay_peers) && relay_peers.len() == 1 {
            return relay_peers[0];
        }
        0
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
        } else if self.relay_peer_channels().is_empty() {
            ("中继：已连接，对方未上线".to_string(), Color32::from_rgb(180, 140, 40))
        } else {
            ("中继：已连接".to_string(), GREEN)
        };
        ui.label(RichText::new(text).color(color));
    }

    /// 在线状态统一放在局域网页底部：中继连接 + 各通道是否在线
    fn ui_online_status(&self, ui: &mut egui::Ui) {
        ui.label(RichText::new("在线状态").strong());
        self.relay_status_line(ui);

        let relay_peers = self.relay_peer_channels();
        let relay_locked: Vec<u8> = self.relay.as_ref().map(|r| r.locked.clone()).unwrap_or_default();
        let mut listed = Vec::new();
        if self.peer_list.is_empty() && relay_peers.is_empty() {
            ui.label(RichText::new("还没有设备。两边填相同分组名后点「查找设备」。").weak());
        } else {
            for p in &self.peer_list {
                let shown = self.peer_shown_channel(p, &relay_peers);
                if shown != 0 {
                    listed.push(shown);
                }
                let ch = if shown == 0 {
                    "通道未知".into()
                } else {
                    format!("通道 {shown}")
                };
                let name = p.host.as_deref().unwrap_or("");
                let relay_hit = self.peer_on_relay(p, &relay_peers);
                let is_relay_locked = relay_hit && shown != 0 && relay_locked.contains(&shown);
                let is_locked = if p.online { p.locked } else { is_relay_locked };
                // 局域网 IP 只在心跳还在时才是对方当前地址；中继在线时旁边的旧地址会误导
                let lan_tag = if p.locked { "局域网在线（已锁屏）" } else { "局域网在线" };
                let relay_tag = if is_relay_locked { "中继在线（已锁屏）" } else { "中继在线" };
                let mut line = if p.online {
                    if name.is_empty() {
                        format!("{ch}  ·  {}  ·  {lan_tag}", p.ip)
                    } else {
                        format!("{ch}  ·  {}  ·  {}  ·  {lan_tag}", p.ip, name)
                    }
                } else if relay_hit {
                    format!("{ch}  ·  {relay_tag}")
                } else if name.is_empty() {
                    format!("{ch}  ·  {}  ·  离线", p.ip)
                } else {
                    format!("{ch}  ·  {}  ·  {}  ·  离线", p.ip, name)
                };
                if shown == 0 && relay_hit {
                    line.push_str("  ·  已对上中继");
                }
                let color = if (p.online || relay_hit) && is_locked {
                    Color32::from_rgb(200, 140, 40)
                } else if p.online || relay_hit {
                    GREEN
                } else {
                    Color32::from_rgb(140, 140, 140)
                };
                ui.label(RichText::new(line).color(color));
            }
            for ch in &relay_peers {
                if listed.contains(ch) {
                    continue;
                }
                let locked = relay_locked.contains(ch);
                let tag = if locked { "中继在线（已锁屏）" } else { "中继在线" };
                let color = if locked { Color32::from_rgb(200, 140, 40) } else { GREEN };
                ui.label(RichText::new(format!("通道 {ch}  ·  {tag}")).color(color));
            }
        }
        ui.ctx().request_repaint_after(Duration::from_millis(500));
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
                self.clear_status();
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

    fn set_status(&mut self, is_err: bool, text: String) {
        self.status = Some((is_err, text));
        self.status_at = Some(Instant::now());
    }

    fn clear_status(&mut self) {
        self.status = None;
        self.status_at = None;
    }

    /// 成功提示约 3 秒后消失；错误留到下一次操作。查找进行中的提示等到查找结束再换。
    fn expire_status(&mut self, ctx: &egui::Context) {
        let keep = match &self.status {
            Some((true, _)) => true,
            Some((false, text)) if text.starts_with("正在查找") => true,
            Some((false, _)) => false,
            None => return,
        };
        if keep {
            return;
        }
        let Some(at) = self.status_at else { return };
        let ttl = Duration::from_secs(3);
        if at.elapsed() >= ttl {
            self.clear_status();
        } else {
            ctx.request_repaint_after(ttl.saturating_sub(at.elapsed()));
        }
    }

    fn status_line(&self, ui: &mut egui::Ui) {
        if let Some((is_err, text)) = &self.status {
            ui.add(egui::Label::new(RichText::new(text).color(if *is_err { RED } else { GREEN })).truncate());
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
                        self.clear_status();
                        if self.mode == Mode::Setup {
                            self.screen = Screen::Done;
                        } else {
                            let (form, _) = load_form();
                            self.form = form;
                            self.set_status(false, "已更新。".into());
                            self.screen = Screen::Settings;
                        }
                    }
                    Err(e) => self.set_status(true, e),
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
        ui.label(format!("已在{place}运行。贴边即可切换；左键点图标打开设置，右键打开菜单。"));
        ui.add_space(14.0);
        if ui.button("完成").clicked() {
            Self::close(ui.ctx());
        }
    }

    fn ui_settings_nav(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("easyflow").size(18.0).strong().color(TEXT));
        });
        ui.add_space(16.0);

        if nav_item(ui, self.settings_tab == SettingsTab::General, "通用") {
            self.settings_tab = SettingsTab::General;
            self.history.close_preview();
        }
        if nav_item(ui, self.settings_tab == SettingsTab::Lan, "局域网") {
            self.settings_tab = SettingsTab::Lan;
            self.history.close_preview();
        }
        if nav_item(ui, self.settings_tab == SettingsTab::History, "剪切板") {
            self.settings_tab = SettingsTab::History;
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            ui.add_space(4.0);
            match self.paused {
                Some(true) => {
                    ui.label(RichText::new("已暂停").color(Color32::from_rgb(180, 140, 40)));
                }
                Some(false) => {
                    ui.label(RichText::new("运行中").color(GREEN));
                }
                None => {
                    ui.label(RichText::new("状态未知").color(MUTED));
                }
            }
            ui.separator();
        });
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let title = match self.settings_tab {
            SettingsTab::General => "通用",
            SettingsTab::Lan => "局域网",
            SettingsTab::History => "剪切板",
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(22.0).strong().color(TEXT));
        });
        ui.add_space(10.0);

        let preview = self.settings_tab == SettingsTab::History && self.history.showing_preview();
        let footer_h = if preview { 0.0 } else { 56.0 };
        let body_h = (ui.available_height() - footer_h).max(80.0);
        ui.allocate_ui(egui::vec2(ui.available_width(), body_h), |ui| {
            if self.settings_tab == SettingsTab::History {
                self.history.show(ui);
            } else {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    match self.settings_tab {
                        SettingsTab::General => self.ui_settings_general(ui),
                        SettingsTab::Lan => self.ui_settings_lan(ui),
                        SettingsTab::History => {}
                    }
                });
            }
        });
        ui.ctx().request_repaint_after(Duration::from_millis(500));

        if preview {
            return;
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.set_min_height(ui.spacing().interact_size.y);
            if self.settings_tab != SettingsTab::History && ui.button("保存").clicked() {
                match self.save_settings() {
                    Ok(()) => self.set_status(false, "已保存。".into()),
                    Err(e) => self.set_status(true, e),
                }
            }
            if ui.button("打开配置文件").clicked() {
                if let Err(e) = open_config_file() {
                    self.set_status(true, e);
                }
            }
            if ui.button("打开日志").clicked() {
                if let Err(e) = crate::log::open() {
                    self.set_status(true, e);
                }
            }
            self.status_line(ui);
        });
    }

    fn ui_settings_general(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("运行状态").strong());
            match self.paused {
                Some(true) => {
                    ui.label(RichText::new("已暂停，贴边不会切换。").color(Color32::from_rgb(180, 140, 40)));
                }
                Some(false) => {
                    ui.label(RichText::new("运行中，贴边会切换。").color(GREEN));
                }
                None => {
                    ui.label(RichText::new("状态未知（需托盘 / 菜单栏在运行）").weak());
                }
            }
            ui.horizontal(|ui| {
                let can = self.paused.is_some();
                let paused = self.paused.unwrap_or(false);
                if ui.add_enabled(can, egui::Button::new(if paused { "继续" } else { "暂停" })).clicked() {
                    match clip::api_set_paused(!paused) {
                        Ok(()) => {
                            self.paused = Some(!paused);
                            self.set_status(false, if paused { "已继续。".into() } else { "已暂停。".into() });
                        }
                        Err(e) => self.set_status(true, e),
                    }
                }
            });
        });
        ui.add_space(10.0);
        card().show(ui, |ui| {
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
                self.clear_status();
                self.start_scan(ui.ctx());
            }
        });
        ui.add_space(10.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.checkbox(&mut self.form.autostart, "开机自动运行");
            #[cfg(target_os = "macos")]
            ui.checkbox(&mut self.form.reverse, "反转鼠标滚轮（需辅助功能权限）");
        });
    }

    fn ui_settings_lan(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("在线检查需同一局域网；剪切板无法互 ping 时可配中转。直连不加密。").weak());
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
                    ui.set_min_height(ui.spacing().interact_size.y);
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
                                self.set_status(false, format!("正在查找，约 {} 秒…", self.discover_secs));
                            }
                            Err(e) => self.set_status(true, e),
                        }
                    }
                    if ui.button("清除").clicked() {
                        match peers::api_clear() {
                            Ok(()) => {
                                let _ = config::set_peer_options(&self.form.group, &[]);
                                self.peer_list.clear();
                                self.set_status(false, "已清除已保存的设备。".into());
                            }
                            Err(e) => self.set_status(true, e),
                        }
                    }
                });
                if self.discovering {
                    ui.label(RichText::new(format!("查找中… 还剩约 {} 秒", self.discover_left.max(1))).color(GREEN));
                    ui.ctx().request_repaint_after(Duration::from_millis(400));
                }
            });
        });
        if self.form.peer_check || self.form.clipboard_sync {
            ui.add_space(10.0);
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.ui_online_status(ui);
            });
        }
    }
}

fn nav_item(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
    let fill = if selected {
        ACCENT
    } else if resp.hovered() {
        HOVER
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    ui.painter().text(
        rect.left_center() + egui::vec2(14.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(15.0),
        if selected { Color32::WHITE } else { TEXT },
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.add_space(4.0);
    resp.clicked()
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if matches!(self.screen, Screen::Scan) && self.scan.is_none() {
            self.start_scan(ui.ctx());
        }
        self.poll_scan();
        self.expire_status(ui.ctx());
        if self.mode != Mode::Setup {
            self.apply_tab_request();
        }

        if matches!(self.screen, Screen::Settings) {
            self.poll_peers(false);
            egui::Panel::left("settings-nav")
                .exact_size(176.0)
                .resizable(false)
                .show_separator_line(false)
                .frame(sidebar_frame())
                .show(ui, |ui| self.ui_settings_nav(ui));
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(super::style::BG).inner_margin(egui::Margin::symmetric(18, 16)))
                .show(ui, |ui| self.ui_settings(ui));
            return;
        }

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // 各界面的按钮可能会改 self.screen，所以先复制一份再分派
                match self.screen.clone() {
                    Screen::Scan => self.ui_scan(ui),
                    Screen::NotFound(msg) => self.ui_not_found(ui, &msg),
                    Screen::Assign => self.ui_assign(ui),
                    Screen::Done => self.ui_done(ui),
                    Screen::Settings => {}
                }
            });
        });
    }
}
