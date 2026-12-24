//! macOS 菜单栏图标。设置 / 向导窗口在 ui 模块（egui），作为子进程打开。
//! 这里通过 Objective-C 运行时直接调用 AppKit，不引入任何依赖。
//! 功能与 Windows 版（win.rs）一致。

use crate::clip;
use crate::config;
use crate::watch::Watcher;
use crate::platform::scroll;
use crate::{platform, ui};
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
    static LAST_PAUSED: Cell<bool> = const { Cell::new(false) };
    static STATUS_ITEM: Cell<usize> = const { Cell::new(0) };
    static TICKS: Cell<u32> = const { Cell::new(0) };
    static LAST_MISSING: Cell<u8> = const { Cell::new(0) };
    static DELEGATE: Cell<usize> = const { Cell::new(0) };
    static LAST_STAMP: Cell<Option<std::time::SystemTime>> = const { Cell::new(None) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
    /// 当前已经应用的“反转滚轮”设置，用来判断配置里这一项有没有变
    static LAST_REVERSE: Cell<bool> = const { Cell::new(false) };
}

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

// ---------------------------------------------------------------- 菜单栏

fn status_symbol() -> &'static CStr {
    if clip::paused() {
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
    let paused = clip::paused();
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
    add("设置…", Some(c"openSettings:"), false);
    add("剪切板历史…", Some(c"openHistory:"), false);
    add("打开日志", Some(c"openLog:"), false);

    add_separator(menu);
    add("退出", Some(c"quit:"), false);
}

/// 按当前状态（暂停 / 权限）更新图标
unsafe fn refresh(_delegate: Id) {
    let item = STATUS_ITEM.with(|i| i.get()) as Id;
    let paused = clip::paused();

    let button = send!(Id; item, c"button");
    let img = send!(Id; class(c"NSImage"), c"imageWithSystemSymbolName:accessibilityDescription:",
        nsstring(status_symbol().to_str().unwrap()) => Id, nsstring("easyflow") => Id);
    if img.is_null() {
        send!((); button, c"setTitle:", nsstring(if paused { "⏸" } else { "⇄" }) => Id);
    } else {
        send!((); img, c"setTemplate:", 1i8 => i8);
        send!((); button, c"setImage:", img => Id);
    }
    LAST_PAUSED.with(|p| p.set(paused));
}

/// 右键弹出菜单。左键打开设置，所以不能把菜单绑在 status item 上。
unsafe fn popup_menu(delegate: Id) {
    let item = STATUS_ITEM.with(|i| i.get()) as Id;
    let menu = send!(Id; send!(Id; class(c"NSMenu"), c"alloc"), c"init");
    send!((); menu, c"setDelegate:", delegate => Id);
    fill_menu(menu, delegate);
    send!((); item, c"popUpStatusItemMenu:", menu => Id);
    send!((); menu, c"release");
}

extern "C" fn on_tick(_this: Id, _cmd: Sel, _timer: Id) {
    // 约每 2 秒：滚轮反转在授权前开启失败的话，授权后自动补上
    // 约每秒检查一次配置文件有没有被设置窗口改过
    if TICKS.with(|t| t.get()) % 25 == 24 {
        watch_config();
    }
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
    let paused = clip::paused();
    if LAST_PAUSED.with(|p| p.replace(paused)) != paused {
        let d = DELEGATE.with(|d| d.get()) as Id;
        if !d.is_null() {
            unsafe { refresh(d) };
        }
    }
    if paused {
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
    clip::set_paused(!clip::paused());
    unsafe { refresh(this) };
}

extern "C" fn on_status_click(this: Id, _cmd: Sel, _sender: Id) {
    unsafe {
        let app = send!(Id; class(c"NSApplication"), c"sharedApplication");
        let event = send!(Id; app, c"currentEvent");
        let ty = if event.is_null() { 2 } else { send!(isize; event, c"type") };
        let flags = if event.is_null() { 0 } else { send!(u64; event, c"modifierFlags") };
        // 4 = 右键抬起；左键 + Control 也当右键
        let menu = ty == 4 || (ty == 2 && flags & (1 << 18) != 0);
        if menu {
            popup_menu(this);
        } else if let Err(e) = ui::open_settings() {
            error_box(&e);
        }
    }
}

extern "C" fn on_open_settings(_this: Id, _cmd: Sel, _sender: Id) {
    if let Err(e) = ui::open_settings() {
        error_box(&e);
    }
}

extern "C" fn on_open_history(_this: Id, _cmd: Sel, _sender: Id) {
    if let Err(e) = ui::open_history() {
        error_box(&e);
    }
}

extern "C" fn on_open_log(_this: Id, _cmd: Sel, _sender: Id) {
    if let Err(e) = crate::log::open() {
        error_box(&e);
    }
}

/// 配置文件被设置窗口（或手动）改动后，让正在运行的监听立即生效。配置有错时弹窗并保持旧设置。
fn reload_config() {
    let cfg = match config::load(None) {
        Ok(c) => c,
        Err(e) => return error_box(&format!("配置文件有问题，已保持原来的设置：\n\n{e}")),
    };
    // 滚轮反转开关变了：立即开 / 关。没有“辅助功能”权限时提示一次，授权后由 tick 自动补上
    let reverse = cfg.reverse_scroll;
    if LAST_REVERSE.with(|r| r.replace(reverse)) != reverse && !scroll::set_reverse(reverse) && reverse {
        scroll_permission_hint();
    }
    APP.with(|a| {
        if let Ok(mut a) = a.try_borrow_mut() {
            if let Some(w) = a.as_mut() {
                w.set_config(cfg);
            }
        }
    });
    let d = DELEGATE.with(|d| d.get()) as Id;
    if !d.is_null() {
        unsafe { refresh(d) };
    }
}

/// 约每秒调用一次：配置文件变了就自动重新加载。
/// 发现变化后等到下一次再读，避免读到只写了一半的文件。
fn watch_config() {
    let now = config::stamp();
    if now != LAST_STAMP.with(|s| s.replace(now)) {
        PENDING.with(|p| p.set(true));
    } else if PENDING.with(|p| p.replace(false)) {
        reload_config();
    }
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
    let methods: [(&CStr, *const c_void); 10] = [
        (c"tick:", on_tick as *const c_void),
        (c"togglePause:", on_toggle_pause as *const c_void),
        (c"openSettings:", on_open_settings as *const c_void),
        (c"openHistory:", on_open_history as *const c_void),
        (c"openLog:", on_open_log as *const c_void),
        (c"quit:", on_quit as *const c_void),
        (c"menuNeedsUpdate:", on_menu_needs_update as *const c_void),
        (c"openInputMonitoring:", on_open_input_monitoring as *const c_void),
        (c"openAccessibility:", on_open_accessibility as *const c_void),
        (c"statusClick:", on_status_click as *const c_void),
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

        let api = HidApi::new().map_err(|e| e.to_string())?;
        let cfg = match config::load(None) {
            Ok(c) if !c.edges.is_empty() => c,
            _ => {
                // 第一次运行：打开向导窗口并等它关闭；没保存就直接退出
                if !ui::run_setup_and_wait()? {
                    return Ok(());
                }
                config::load(None)?
            }
        };
        LAST_STAMP.with(|s| s.set(config::stamp()));
        let reverse_scroll = cfg.reverse_scroll;
        LAST_REVERSE.with(|r| r.set(reverse_scroll));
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
        let button = send!(Id; item, c"button");
        send!((); button, c"setTarget:", delegate => Id);
        send!((); button, c"setAction:", sel(c"statusClick:") => Sel);
        // 左键抬起 | 右键抬起
        send!((); button, c"sendActionOn:", 20isize => isize);
        refresh(delegate);

        let timer = send!(Id; class(c"NSTimer"), c"timerWithTimeInterval:target:selector:userInfo:repeats:",
            0.04f64 => f64, delegate => Id, sel(c"tick:") => Sel, null_mut() => Id, 1i8 => i8);
        let run_loop = send!(Id; class(c"NSRunLoop"), c"mainRunLoop");
        // CommonModes：菜单展开时定时器也不会停
        send!((); run_loop, c"addTimer:forMode:", timer => Id, NSRunLoopCommonModes => Id);

        send!((); app, c"run");
    }
    Ok(())
}
