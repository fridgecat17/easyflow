//! macOS 零终端界面：向导对话框 + 菜单栏图标。
//! 通过 Objective-C 运行时直接调用 AppKit，不引入任何依赖，保持体积很小。
//! 功能与 Windows 版（gui.rs）一致。

use crate::config::{self, Edge};
use crate::watch::Watcher;
use crate::{hidpp, platform, scroll_mac as scroll};
use hidapi::HidApi;
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::transmute;
use std::ptr::null_mut;

type Id = *mut c_void;
type Sel = *mut c_void;

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_addMethod(cls: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> i8;
}
#[link(name = "AppKit", kind = "framework")]
extern "C" {}
#[link(name = "Foundation", kind = "framework")]
extern "C" {
    static NSRunLoopCommonModes: Id;
}

fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}

fn sel(name: &CStr) -> Sel {
    unsafe { sel_registerName(name.as_ptr()) }
}

/// 类型安全地调用 objc_msgSend（必须按真实签名转换函数指针，否则 arm64 上参数会错位）
macro_rules! send {
    ($ret:ty; $obj:expr, $sel:expr $(, $arg:expr => $t:ty)*) => {{
        let f: unsafe extern "C" fn(Id, Sel $(, $t)*) -> $ret =
            transmute(objc_msgSend as unsafe extern "C" fn());
        f($obj, sel($sel) $(, $arg)*)
    }};
}

fn nsstring(s: &str) -> Id {
    let c = CString::new(s.replace('\0', "")).unwrap();
    unsafe { send!(Id; class(c"NSString"), c"stringWithUTF8String:", c.as_ptr() => *const c_char) }
}

thread_local! {
    static APP: RefCell<Option<Watcher>> = const { RefCell::new(None) };
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    static STATUS_ITEM: Cell<usize> = const { Cell::new(0) };
    static TICKS: Cell<u32> = const { Cell::new(0) };
    static LAST_MISSING: Cell<u8> = const { Cell::new(0) };
    static DELEGATE: Cell<usize> = const { Cell::new(0) };
}

const SCROLL_HELP: &str = "要反转鼠标滚轮方向吗？\n\n选“是”：滚轮向上滚 = 页面向上滚（和 Windows 一样）。\n触控板不受影响，仍然是自然滚动。\n\n需要授予“辅助功能”权限。";

/// 需要“辅助功能”权限，没给时提示怎么开
fn scroll_permission_hint() {
    info_box("还不能反转滚轮：easyflow 还没有“辅助功能”权限。\n\n请在 系统设置 → 隐私与安全性 → 辅助功能 里勾选 easyflow。授权后会自动生效，不用重启。");
}

// ---------------------------------------------------------------- 对话框

fn activate() {
    unsafe {
        let app = send!(Id; class(c"NSApplication"), c"sharedApplication");
        send!((); app, c"activateIgnoringOtherApps:", 1i8 => i8);
    }
}

/// 弹出一个带若干按钮的对话框，返回被点击按钮的序号
fn alert(title: &str, text: &str, buttons: &[&str], style: isize) -> usize {
    unsafe {
        activate();
        let a = send!(Id; send!(Id; class(c"NSAlert"), c"alloc"), c"init");
        send!((); a, c"setMessageText:", nsstring(title) => Id);
        send!((); a, c"setInformativeText:", nsstring(text) => Id);
        send!((); a, c"setAlertStyle:", style => isize);
        for b in buttons {
            send!(Id; a, c"addButtonWithTitle:", nsstring(b) => Id);
        }
        let win = send!(Id; a, c"window");
        send!((); win, c"setLevel:", 3isize => isize); // NSFloatingWindowLevel
        let r = send!(isize; a, c"runModal");
        send!((); a, c"release");
        (r - 1000).max(0) as usize // NSAlertFirstButtonReturn = 1000
    }
}

pub fn error_box(text: &str) {
    alert("easyflow", text, &["好"], 2); // NSAlertStyleCritical
}

fn info_box(text: &str) {
    alert("easyflow", text, &["好"], 1);
}

fn yes_no(text: &str) -> bool {
    alert("easyflow", text, &["是", "否"], 1) == 0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// 带若干输入框的对话框：每项是（说明文字，初始内容）。点“保存”返回各输入框的内容，点“取消”返回 None
fn input_dialog(title: &str, intro: &str, fields: &[(&str, &str)]) -> Option<Vec<String>> {
    unsafe {
        activate();
        let a = send!(Id; send!(Id; class(c"NSAlert"), c"alloc"), c"init");
        send!((); a, c"setMessageText:", nsstring(title) => Id);
        send!((); a, c"setInformativeText:", nsstring(intro) => Id);
        send!((); a, c"setAlertStyle:", 1isize => isize);
        send!(Id; a, c"addButtonWithTitle:", nsstring("保存") => Id);
        send!(Id; a, c"addButtonWithTitle:", nsstring("取消") => Id);

        let (width, label_h, field_h, gap) = (420.0, 34.0, 24.0, 10.0);
        let total = fields.len() as f64 * (label_h + field_h + gap);
        let view = send!(Id; send!(Id; class(c"NSView"), c"alloc"),
            c"initWithFrame:", CGRect { x: 0.0, y: 0.0, w: width, h: total } => CGRect);
        let mut inputs: Vec<Id> = Vec::new();
        let mut y = total;
        for (label, value) in fields {
            y -= label_h;
            let l = send!(Id; class(c"NSTextField"), c"wrappingLabelWithString:", nsstring(label) => Id);
            send!((); l, c"setFrame:", CGRect { x: 0.0, y, w: width, h: label_h } => CGRect);
            send!((); view, c"addSubview:", l => Id);
            y -= field_h;
            let f = send!(Id; send!(Id; class(c"NSTextField"), c"alloc"),
                c"initWithFrame:", CGRect { x: 0.0, y, w: width, h: field_h } => CGRect);
            send!((); f, c"setStringValue:", nsstring(value) => Id);
            send!((); view, c"addSubview:", f => Id);
            inputs.push(f);
            y -= gap;
        }
        send!((); a, c"setAccessoryView:", view => Id);
        send!((); a, c"layout");
        let win = send!(Id; a, c"window");
        send!((); win, c"setLevel:", 3isize => isize); // NSFloatingWindowLevel
        if let Some(first) = inputs.first() {
            send!((); win, c"setInitialFirstResponder:", *first => Id);
        }
        let r = send!(isize; a, c"runModal");
        let out = (r == 1000).then(|| {
            inputs
                .iter()
                .map(|f| {
                    let s = send!(Id; *f, c"stringValue");
                    let c = send!(*const c_char; s, c"UTF8String");
                    CStr::from_ptr(c).to_string_lossy().into_owned()
                })
                .collect::<Vec<_>>()
        });
        for f in inputs {
            send!((); f, c"release");
        }
        send!((); view, c"release");
        send!((); a, c"release");
        out
    }
}

/// 弹出带若干选项的窗口，返回所选序号；点“取消”返回 None
fn choose(title: &str, text: &str, options: &[&str]) -> Option<usize> {
    // NSAlert 把第一个按钮放在最右边，所以倒着加，视觉上从左到右才是 options 的顺序
    let mut all: Vec<&str> = vec!["取消"];
    all.extend(options.iter().rev());
    match alert(title, text, &all, 1) {
        0 => None,
        i => Some(options.len() - i),
    }
}

// ---------------------------------------------------------------- 向导

/// 图形向导。返回 Ok(true) 表示已保存配置；Ok(false) 表示用户取消
fn wizard(api: &mut HidApi) -> Result<bool, String> {
    let eps = hidpp::discover(api, false);
    let Some(ep) = eps.first() else {
        let mut msg = String::from(
            "没有找到支持 Easy-Switch 的罗技鼠标。\n\n请确认鼠标现在连在这台电脑上（蓝牙或接收器），然后再试一次。",
        );
        if platform::hid_access() != 0 {
            msg.push_str(
                "\n\n另外：easyflow 还没有“输入监控”权限。请在 系统设置 → 隐私与安全性 → 输入监控 里勾选它（或运行它的终端），然后重新打开 easyflow。",
            );
        }
        error_box(&msg);
        return Ok(false);
    };
    let (me, n, name) = (ep.cur + 1, ep.nhosts, ep.name.clone());

    let mut edges: Vec<(Edge, u8)> = Vec::new();
    for ch in (1..=n).filter(|c| *c != me) {
        loop {
            let text = format!("已找到：{name}\n这台电脑 = 通道 {me}\n\n通道 {ch} 的电脑，放在这台电脑屏幕的哪一边？");
            let sel = choose("easyflow 设置", &text, &["左边", "右边", "上边", "下边", "没有这台"]);
            let edge = match sel {
                None => return Ok(false),
                Some(4) => break,
                Some(0) => Edge::Left,
                Some(1) => Edge::Right,
                Some(2) => Edge::Top,
                _ => Edge::Bottom,
            };
            if edges.iter().any(|(e, _)| *e == edge) {
                info_box("这一边已经分配给别的电脑了，请换一边。");
                continue;
            }
            edges.push((edge, ch));
            break;
        }
    }
    if edges.is_empty() {
        info_box("没有设置任何一边，已取消。");
        return Ok(false);
    }
    let first_run = config::load(None).map(|c| c.edges.is_empty()).unwrap_or(true);
    config::save(me, &edges)?;
    if first_run && yes_no(SCROLL_HELP) {
        config::set_flag("reverse_mouse_scroll", true)?;
    }
    if !platform::autostart_enabled() && yes_no("开机时自动运行 easyflow？") {
        platform::autostart(true)?;
    }
    Ok(true)
}

// ---------------------------------------------------------------- 菜单栏

fn status_symbol() -> &'static CStr {
    if PAUSED.with(|p| p.get()) {
        c"pause.circle"
    } else if missing_permissions() != 0 {
        c"exclamationmark.triangle"
    } else {
        c"computermouse"
    }
}

/// 缺少哪些权限：bit0 = 输入监控（没有它扫不到鼠标），bit1 = 辅助功能（只有开了滚轮反转才需要）
fn missing_permissions() -> u8 {
    let mut m = 0;
    if platform::hid_access() != 0 {
        m |= 1;
    }
    if config::load(None).map(|c| c.reverse_scroll).unwrap_or(false) && !scroll::trusted(false) {
        m |= 2;
    }
    m
}

fn open_privacy(page: &str) {
    let _ = std::process::Command::new("open")
        .arg(format!("x-apple.systempreferences:com.apple.preference.security?{page}"))
        .status();
}

/// 往 menu 里加一项；action 为 None 时显示为灰色
unsafe fn add_item(menu: Id, delegate: Id, title: &str, action: Option<&CStr>, checked: bool) {
    let it = send!(Id; send!(Id; class(c"NSMenuItem"), c"alloc"),
        c"initWithTitle:action:keyEquivalent:",
        nsstring(title) => Id,
        action.map_or(null_mut(), sel) => Sel,
        nsstring("") => Id);
    if action.is_some() {
        send!((); it, c"setTarget:", delegate => Id);
    }
    if checked {
        send!((); it, c"setState:", 1isize => isize); // NSControlStateValueOn
    }
    send!((); menu, c"addItem:", it => Id);
    send!((); it, c"release");
}

unsafe fn add_separator(menu: Id) {
    let it = send!(Id; class(c"NSMenuItem"), c"separatorItem");
    send!((); menu, c"addItem:", it => Id);
}

/// 把菜单项填进 menu（每次展开菜单前都会重新填，所以状态总是最新的）
unsafe fn fill_menu(menu: Id, delegate: Id) {
    let paused = PAUSED.with(|p| p.get());
    let add = |title: &str, action: Option<&CStr>, checked: bool| add_item(menu, delegate, title, action, checked);
    add(if paused { "easyflow - 已暂停" } else { "easyflow - 运行中" }, None, false);
    let missing = missing_permissions();
    if missing & 1 != 0 {
        add("⚠️ 缺少“输入监控”权限，无法切换鼠标（点此设置）", Some(c"openInputMonitoring:"), false);
    }
    if missing & 2 != 0 {
        add("⚠️ 缺少“辅助功能”权限，滚轮反转未生效（点此设置）", Some(c"openAccessibility:"), false);
    }
    add_separator(menu);
    add(if paused { "继续" } else { "暂停" }, Some(c"togglePause:"), false);
    add("重新配置…", Some(c"reconfigure:"), false);
    let reverse = config::load(None).map(|c| c.reverse_scroll).unwrap_or(false);
    add("反转滚轮方向", Some(c"toggleScroll:"), reverse);
    add("开机自动运行", Some(c"toggleAutostart:"), platform::autostart_enabled());

    // 高级设置子菜单（和 Windows 托盘一致）
    let cfg = config::load(None).ok();
    let peer = cfg.as_ref().map(|c| c.peer_check).unwrap_or(false);
    let force = cfg.as_ref().map(|c| c.force_switch).unwrap_or(true);
    let adv = send!(Id; send!(Id; class(c"NSMenu"), c"alloc"), c"initWithTitle:", nsstring("高级设置") => Id);
    add_item(adv, delegate, "检查对方是否在线（睡眠 / 关机保护）", Some(c"togglePeer:"), peer);
    // 没开在线检查时，“强制切换”没有意义：不挂动作，菜单项显示为灰色
    add_item(adv, delegate, "对方没响应时，按住边缘强制切换", if peer { Some(c"toggleForce:") } else { None }, force);
    add_item(adv, delegate, "分组名 / 对方地址…", Some(c"peerSettings:"), false);
    add_separator(adv);
    add_item(adv, delegate, "打开配置文件", Some(c"openConfig:"), false);
    add_item(adv, delegate, "重新加载配置", Some(c"reloadConfig:"), false);
    let adv_item = send!(Id; send!(Id; class(c"NSMenuItem"), c"alloc"),
        c"initWithTitle:action:keyEquivalent:", nsstring("高级设置") => Id, null_mut() => Sel, nsstring("") => Id);
    send!((); adv_item, c"setSubmenu:", adv => Id);
    send!((); menu, c"addItem:", adv_item => Id);
    send!((); adv_item, c"release");
    send!((); adv, c"release");

    add_separator(menu);
    add("退出", Some(c"quit:"), false);
}

/// 按当前状态（暂停 / 权限）更新图标，并生成菜单
unsafe fn refresh(delegate: Id) {
    let item = STATUS_ITEM.with(|i| i.get()) as Id;
    let paused = PAUSED.with(|p| p.get());

    let button = send!(Id; item, c"button");
    let img = send!(Id; class(c"NSImage"), c"imageWithSystemSymbolName:accessibilityDescription:",
        nsstring(status_symbol().to_str().unwrap()) => Id, nsstring("easyflow") => Id);
    if img.is_null() {
        send!((); button, c"setTitle:", nsstring(if paused { "⏸" } else { "⇄" }) => Id);
    } else {
        send!((); img, c"setTemplate:", 1i8 => i8);
        send!((); button, c"setImage:", img => Id);
    }

    let menu = send!(Id; send!(Id; class(c"NSMenu"), c"alloc"), c"init");
    send!((); menu, c"setDelegate:", delegate => Id); // 展开前触发 menuNeedsUpdate:
    fill_menu(menu, delegate);

    send!((); item, c"setMenu:", menu => Id);
    send!((); menu, c"release");
}

extern "C" fn on_tick(_this: Id, _cmd: Sel, _timer: Id) {
    // 约每 2 秒：滚轮反转在授权前开启失败的话，授权后自动补上
    if TICKS.with(|t| {
        t.set(t.get().wrapping_add(1));
        t.get() % 50 == 0
    }) {
        scroll::retry();
        let m = missing_permissions();
        if LAST_MISSING.with(|l| l.replace(m)) != m {
            // 授权状态变了：刷新图标
            let d = DELEGATE.with(|d| d.get()) as Id;
            if !d.is_null() {
                unsafe { refresh(d) };
            }
        }
    }
    if PAUSED.with(|p| p.get()) {
        return;
    }
    APP.with(|a| {
        if let Ok(mut a) = a.try_borrow_mut() {
            if let Some(watcher) = a.as_mut() {
                watcher.tick();
            }
        }
    });
}

extern "C" fn on_toggle_pause(this: Id, _cmd: Sel, _sender: Id) {
    PAUSED.with(|p| p.set(!p.get()));
    unsafe { refresh(this) };
}

extern "C" fn on_reconfigure(this: Id, _cmd: Sel, _sender: Id) {
    // 把 Watcher 暂时取出来：向导里要用它的 HidApi，同时避免定时器重入
    let Some(mut watcher) = APP.with(|a| a.borrow_mut().take()) else { return };
    match wizard(&mut watcher.api) {
        Ok(true) => match config::load(None) {
            Ok(cfg) => {
                watcher.set_config(cfg);
                info_box("设置已更新，立即生效。");
            }
            Err(e) => error_box(&e),
        },
        Ok(false) => {}
        Err(e) => error_box(&e),
    }
    APP.with(|a| *a.borrow_mut() = Some(watcher));
    unsafe { refresh(this) };
}

extern "C" fn on_toggle_scroll(this: Id, _cmd: Sel, _sender: Id) {
    let on = !config::load(None).map(|c| c.reverse_scroll).unwrap_or(false);
    if let Err(e) = config::set_flag("reverse_mouse_scroll", on) {
        error_box(&e);
    } else if !scroll::set_reverse(on) {
        scroll_permission_hint(); // 配置已保存为开启，授权后会自动生效
    }
    unsafe { refresh(this) };
}

extern "C" fn on_toggle_force(this: Id, _cmd: Sel, _sender: Id) {
    let on = !config::load(None).map(|c| c.force_switch).unwrap_or(true);
    match config::set_flag("force_switch", on) {
        Ok(()) => reload_config(),
        Err(e) => error_box(&e),
    }
    unsafe { refresh(this) };
}

extern "C" fn on_toggle_peer(this: Id, _cmd: Sel, _sender: Id) {
    let on = !config::load(None).map(|c| c.peer_check).unwrap_or(false);
    match config::set_flag("peer_check", on) {
        Ok(()) => reload_config(),
        Err(e) => error_box(&e),
    }
    unsafe { refresh(this) };
}

extern "C" fn on_peer_settings(this: Id, _cmd: Sel, _sender: Id) {
    let cfg = match config::load(None) {
        Ok(c) => c,
        Err(e) => return error_box(&e),
    };
    let intro = "这两项只在开启“检查对方是否在线”后才有作用，而且每台电脑都要填一样的。\n在家里或自己的小局域网里通常不用填，留空即可；在公司、宿舍等共用网络里，建议填一个自己取的分组名，避免和别人的 easyflow 串线。";
    let hosts_now = cfg.peer_hosts.join(", ");
    let Some(v) = input_dialog(
        "在线检查设置",
        intro,
        &[
            ("分组名（只是标签，不是密码，也不加密）：", &cfg.peer_group),
            ("对方电脑的地址（IP 或主机名，可填多个，用逗号或空格隔开；留空 = 在局域网广播）：", &hosts_now),
        ],
    ) else {
        return;
    };
    let hosts = match config::parse_hosts(&v[1]) {
        Ok(h) => h,
        Err(e) => return error_box(&e),
    };
    match config::set_peer_options(&v[0], &hosts) {
        Ok(()) => reload_config(),
        Err(e) => error_box(&e),
    }
    unsafe { refresh(this) };
}

extern "C" fn on_open_config(_this: Id, _cmd: Sel, _sender: Id) {
    match config::active_path() {
        // -t：用默认的文本编辑器打开，而不是按 .toml 关联的其它程序
        Some(p) => {
            if let Err(e) = std::process::Command::new("open").arg("-t").arg(&p).status() {
                error_box(&format!("无法打开 {}：{e}", p.display()));
            }
        }
        None => error_box("找不到配置文件，请先完成设置。"),
    }
}

extern "C" fn on_reload_config(this: Id, _cmd: Sel, _sender: Id) {
    match config::load(None) {
        Ok(_) => {
            reload_config();
            info_box("配置已重新加载，立即生效。");
        }
        Err(e) => error_box(&format!("配置文件有问题，已保持原来的设置：\n\n{e}")),
    }
    unsafe { refresh(this) };
}

/// 配置文件被改动后，让正在运行的监听立即生效
fn reload_config() {
    if let Ok(cfg) = config::load(None) {
        APP.with(|a| {
            if let Ok(mut a) = a.try_borrow_mut() {
                if let Some(w) = a.as_mut() {
                    w.set_config(cfg);
                }
            }
        });
    }
}

extern "C" fn on_toggle_autostart(this: Id, _cmd: Sel, _sender: Id) {
    if let Err(e) = platform::autostart(!platform::autostart_enabled()) {
        error_box(&e);
    }
    unsafe { refresh(this) };
}

extern "C" fn on_menu_needs_update(this: Id, _cmd: Sel, menu: Id) {
    unsafe {
        send!((); menu, c"removeAllItems");
        fill_menu(menu, this);
    }
}

extern "C" fn on_open_input_monitoring(_this: Id, _cmd: Sel, _sender: Id) {
    platform::request_hid_access(); // 还没问过的话，先弹系统授权提示
    open_privacy("Privacy_ListenEvent");
}

extern "C" fn on_open_accessibility(_this: Id, _cmd: Sel, _sender: Id) {
    scroll::trusted(true);
    open_privacy("Privacy_Accessibility");
}

extern "C" fn on_quit(_this: Id, _cmd: Sel, _sender: Id) {
    unsafe {
        let app = send!(Id; class(c"NSApplication"), c"sharedApplication");
        send!((); app, c"terminate:", null_mut() => Id);
    }
}

/// 运行时创建一个 NSObject 子类，作为菜单动作和定时器的目标
unsafe fn make_delegate() -> Id {
    let cls = objc_allocateClassPair(class(c"NSObject"), c"EasyflowDelegate".as_ptr(), 0);
    let methods: [(&CStr, *const c_void); 14] = [
        (c"tick:", on_tick as *const c_void),
        (c"togglePause:", on_toggle_pause as *const c_void),
        (c"reconfigure:", on_reconfigure as *const c_void),
        (c"toggleScroll:", on_toggle_scroll as *const c_void),
        (c"toggleForce:", on_toggle_force as *const c_void),
        (c"togglePeer:", on_toggle_peer as *const c_void),
        (c"peerSettings:", on_peer_settings as *const c_void),
        (c"openConfig:", on_open_config as *const c_void),
        (c"reloadConfig:", on_reload_config as *const c_void),
        (c"toggleAutostart:", on_toggle_autostart as *const c_void),
        (c"quit:", on_quit as *const c_void),
        (c"menuNeedsUpdate:", on_menu_needs_update as *const c_void),
        (c"openInputMonitoring:", on_open_input_monitoring as *const c_void),
        (c"openAccessibility:", on_open_accessibility as *const c_void),
    ];
    for (name, imp) in methods {
        class_addMethod(cls, sel(name), imp, c"v@:@".as_ptr());
    }
    objc_registerClassPair(cls);
    send!(Id; send!(Id; cls, c"alloc"), c"init")
}

/// 双击 / 开机自启的入口
pub fn run() -> Result<(), String> {
    unsafe {
        let app = send!(Id; class(c"NSApplication"), c"sharedApplication");
        // Accessory：只有菜单栏图标，没有 Dock 图标
        send!(i8; app, c"setActivationPolicy:", 1isize => isize);

        if !platform::single_instance() {
            info_box("easyflow 已经在运行了，请在屏幕顶部菜单栏里找它的图标。");
            return Ok(());
        }
        // 让系统弹出“输入监控”授权提示（已授权则什么都不做）
        platform::request_hid_access();
        // 关闭 App Nap：否则菜单栏程序闲置一会儿后，定时器会被系统大幅拉长
        send!(Id; send!(Id; class(c"NSProcessInfo"), c"processInfo"),
            c"beginActivityWithOptions:reason:", 0x00EF_FFFFu64 => u64, nsstring("easyflow cursor watching") => Id);

        let mut api = HidApi::new().map_err(|e| e.to_string())?;
        let first_run;
        let cfg = match config::load(None) {
            Ok(c) if !c.edges.is_empty() => {
                first_run = false;
                c
            }
            _ => {
                first_run = true;
                if !wizard(&mut api)? {
                    return Ok(());
                }
                config::load(None)?
            }
        };
        let reverse_scroll = cfg.reverse_scroll;
        let mut watcher = Watcher::new(cfg, api, false);
        watcher.notifier = Some(Box::new(|title, text| platform::notify(title, text)));
        APP.with(|a| *a.borrow_mut() = Some(watcher));
        if reverse_scroll {
            scroll::set_reverse(true); // 没权限时会弹系统授权提示，授权后由 tick 自动补上
        }

        let delegate = make_delegate();
        DELEGATE.with(|d| d.set(delegate as usize));
        LAST_MISSING.with(|l| l.set(missing_permissions()));
        let bar = send!(Id; class(c"NSStatusBar"), c"systemStatusBar");
        let item = send!(Id; bar, c"statusItemWithLength:", -1.0f64 => f64); // NSVariableStatusItemLength
        send!(Id; item, c"retain");
        STATUS_ITEM.with(|i| i.set(item as usize));
        refresh(delegate);

        let timer = send!(Id; class(c"NSTimer"), c"timerWithTimeInterval:target:selector:userInfo:repeats:",
            0.04f64 => f64, delegate => Id, sel(c"tick:") => Sel, null_mut() => Id, 1i8 => i8);
        let run_loop = send!(Id; class(c"NSRunLoop"), c"mainRunLoop");
        // CommonModes：菜单展开时定时器也不会停
        send!((); run_loop, c"addTimer:forMode:", timer => Id, NSRunLoopCommonModes => Id);

        if first_run {
            info_box("设置完成！\n\neasyflow 会在屏幕顶部的菜单栏里运行。\n把光标推到你设置的屏幕边缘，停留一下，鼠标就会切换到对应的电脑。");
        }
        send!((); app, c"run");
    }
    Ok(())
}
