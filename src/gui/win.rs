//! Windows 托盘图标。设置 / 向导窗口在 ui 模块（egui），作为子进程打开。
//! 这里直接调用 Win32，不引入任何依赖。

use crate::clip;
use crate::config;
use crate::watch::Watcher;
use crate::{platform, ui};
use hidapi::HidApi;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

type Hwnd = *mut c_void;

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    proc_: WndProc,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    instance: Hwnd,
    icon: Hwnd,
    cursor: Hwnd,
    background: isize,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: Hwnd,
}

#[repr(C)]
struct NotifyIconData {
    cb_size: u32,
    hwnd: Hwnd,
    uid: u32,
    flags: u32,
    callback_message: u32,
    icon: Hwnd,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u8; 16],
    balloon_icon: Hwnd,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(c: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: isize,
        inst: Hwnd,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn GetMessageW(m: *mut Msg, h: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn DestroyWindow(h: Hwnd) -> i32;
    fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
    fn MessageBoxW(h: Hwnd, text: *const u16, caption: *const u16, flags: u32) -> i32;
    fn CreatePopupMenu() -> Hwnd;
    fn AppendMenuW(menu: Hwnd, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(menu: Hwnd, flags: u32, x: i32, y: i32, r: i32, h: Hwnd, rc: *const Rect) -> i32;
    fn DestroyMenu(menu: Hwnd) -> i32;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn PostMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> i32;
    fn CreateIcon(
        inst: Hwnd,
        w: i32,
        h: i32,
        planes: u8,
        bpp: u8,
        and_bits: *const u8,
        xor_bits: *const u8,
    ) -> Hwnd;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
}
#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(msg: u32, data: *mut NotifyIconData) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Hwnd;
}

const WM_DESTROY: u32 = 0x0002;
const WM_NULL: u32 = 0x0000;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_TRAY: u32 = 0x0401; // WM_USER + 1

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

thread_local! {
    static APP: RefCell<Option<Watcher>> = const { RefCell::new(None) };
    static LAST_PAUSED: Cell<bool> = const { Cell::new(false) };
    static TICKS: Cell<u32> = const { Cell::new(0) };
    static LAST_STAMP: Cell<Option<std::time::SystemTime>> = const { Cell::new(None) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
    static ICON: Cell<usize> = const { Cell::new(0) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

// ---------------------------------------------------------------- 消息框

fn msgbox(text: &str, flags: u32) -> i32 {
    // 0x0004_0000 = MB_TOPMOST
    unsafe { MessageBoxW(null_mut(), w(text).as_ptr(), w("easyflow").as_ptr(), flags | 0x0004_0000) }
}

pub fn error_box(text: &str) {
    msgbox(text, 0x10); // MB_ICONERROR
}

fn info_box(text: &str) {
    msgbox(text, 0x40); // MB_ICONINFORMATION
}

// ---------------------------------------------------------------- 托盘

/// 自己画一个 32x32 的图标：蓝色圆底 + 白色箭头
fn make_icon() -> Hwnd {
    const N: usize = 32;
    let mut xor = vec![0u8; N * N * 4];
    let mut and = [0xFFu8; N * N / 8]; // 1 = 透明
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            if dx * dx + dy * dy > 15.0 * 15.0 {
                continue;
            }
            and[y * 4 + x / 8] &= !(0x80 >> (x % 8));
            let bar = (13..=18).contains(&y) && (6..=24).contains(&x);
            let head = x >= 18 && (y as i32 - 16).abs() as usize <= (26 - x).min(8);
            let (b, g, r) = if bar || head { (255, 255, 255) } else { (0xF0, 0x8C, 0x2D) };
            let i = (y * N + x) * 4;
            xor[i..i + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    unsafe { CreateIcon(GetModuleHandleW(null()), N as i32, N as i32, 1, 32, and.as_ptr(), xor.as_ptr()) }
}

fn tray(hwnd: Hwnd, op: u32, tip: &str) {
    unsafe {
        let mut d: NotifyIconData = zeroed();
        d.cb_size = size_of::<NotifyIconData>() as u32;
        d.hwnd = hwnd;
        d.uid = 1;
        d.flags = 0x7; // NIF_MESSAGE | NIF_ICON | NIF_TIP
        d.callback_message = WM_TRAY;
        d.icon = ICON.with(|i| i.get()) as Hwnd;
        for (i, c) in w(tip).iter().take(127).enumerate() {
            d.tip[i] = *c;
        }
        Shell_NotifyIconW(op, &mut d);
    }
}

/// 托盘气泡通知
fn balloon(hwnd: Hwnd, title: &str, text: &str) {
    unsafe {
        let mut d: NotifyIconData = zeroed();
        d.cb_size = size_of::<NotifyIconData>() as u32;
        d.hwnd = hwnd;
        d.uid = 1;
        d.flags = 0x10; // NIF_INFO
        for (i, c) in w(text).iter().take(255).enumerate() {
            d.info[i] = *c;
        }
        for (i, c) in w(title).iter().take(63).enumerate() {
            d.info_title[i] = *c;
        }
        d.info_flags = 1; // NIIF_INFO
        Shell_NotifyIconW(1, &mut d); // NIM_MODIFY
    }
}

/// 重新读取配置文件并让正在运行的监听立即生效。配置有错时弹窗并保持旧设置。
fn apply_config() {
    match config::load(None) {
        Ok(cfg) => APP.with(|a| {
            if let Ok(mut a) = a.try_borrow_mut() {
                if let Some(watcher) = a.as_mut() {
                    watcher.set_config(cfg);
                }
            }
        }),
        Err(e) => error_box(&format!("配置文件有问题，已保持原来的设置：\n\n{e}")),
    }
}

/// 约每秒调用一次：配置文件被设置窗口（或手动）改过，就自动重新加载。
/// 发现变化后等到下一次再读，避免读到只写了一半的文件。
fn watch_config() {
    let now = config::stamp();
    if now != LAST_STAMP.with(|s| s.replace(now)) {
        PENDING.with(|p| p.set(true));
    } else if PENDING.with(|p| p.replace(false)) {
        apply_config();
    }
}

fn tip() -> &'static str {
    if clip::paused() {
        "easyflow（已暂停）"
    } else {
        "easyflow（运行中）"
    }
}

fn sync_pause_tip(hwnd: Hwnd) {
    let paused = clip::paused();
    if LAST_PAUSED.with(|p| p.replace(paused)) != paused {
        tray(hwnd, 1, tip());
    }
}

unsafe fn show_menu(hwnd: Hwnd) {
    let paused = clip::paused();
    let menu = CreatePopupMenu();
    AppendMenuW(menu, 0x1, 0, w(if paused { "easyflow - 已暂停" } else { "easyflow - 运行中" }).as_ptr());
    AppendMenuW(menu, 0x800, 0, null());
    AppendMenuW(menu, 0, 1, w(if paused { "继续" } else { "暂停" }).as_ptr());
    AppendMenuW(menu, 0, 2, w("设置…").as_ptr());
    AppendMenuW(menu, 0, 10, w("剪切板历史…").as_ptr());
    AppendMenuW(menu, 0, 11, w("打开日志").as_ptr());
    AppendMenuW(menu, 0x800, 0, null());
    AppendMenuW(menu, 0, 4, w("退出").as_ptr());

    let (px, py) = platform::cursor().unwrap_or((0, 0));
    SetForegroundWindow(hwnd);
    // TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD
    let cmd = TrackPopupMenu(menu, 0x2 | 0x20 | 0x100, px, py, 0, hwnd, null());
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    match cmd {
        1 => {
            clip::set_paused(!paused);
            tray(hwnd, 1, tip());
            LAST_PAUSED.with(|p| p.set(!paused));
        }
        2 => {
            if let Err(e) = ui::open_settings() {
                error_box(&e);
            }
        }
        10 => {
            if let Err(e) = ui::open_history() {
                error_box(&e);
            }
        }
        11 => {
            if let Err(e) = crate::log::open() {
                error_box(&e);
            }
        }
        4 => {
            DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe extern "system" fn tray_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_TIMER => {
            if TICKS.with(|t| {
                t.set(t.get().wrapping_add(1));
                t.get() % 25 == 0
            }) {
                watch_config();
            }
            sync_pause_tip(h);
            if !clip::paused() {
                APP.with(|a| {
                    if let Ok(mut a) = a.try_borrow_mut() {
                        if let Some(watcher) = a.as_mut() {
                            watcher.tick();
                        }
                    }
                });
            }
            0
        }
        WM_TRAY => {
            let ev = (lp & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP {
                show_menu(h);
            } else if ev == WM_LBUTTONUP {
                if let Err(e) = ui::open_settings() {
                    error_box(&e);
                }
            }
            0
        }
        WM_DESTROY => {
            tray(h, 2, ""); // NIM_DELETE
            PostQuitMessage(0);
            0
        }
        m if m != 0 && m == TASKBAR_CREATED.with(|t| t.get()) => {
            tray(h, 0, tip()); // 资源管理器重启后重新添加图标
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// 双击 / 开机自启的入口
pub fn run() -> Result<(), String> {
    if !platform::single_instance() {
        info_box("easyflow 已经在运行了，请在屏幕右下角的托盘里找它的图标。");
        return Ok(());
    }
    ICON.with(|i| i.set(make_icon() as usize));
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
    APP.with(|a| *a.borrow_mut() = Some(Watcher::new(cfg, api, false)));

    unsafe {
        let inst = GetModuleHandleW(null());
        let class = w("EasyflowTray");
        RegisterClassExW(&WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: 0,
            proc_: tray_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            instance: inst,
            icon: null_mut(),
            cursor: null_mut(),
            background: 0,
            menu_name: null(),
            class_name: class.as_ptr(),
            icon_sm: null_mut(),
        });
        // 不显示的普通顶层窗口：才能收到 TaskbarCreated 广播
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            w("easyflow").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            0,
            inst,
            null_mut(),
        );
        if hwnd.is_null() {
            return Err("创建托盘窗口失败".into());
        }
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w("TaskbarCreated").as_ptr())));
        tray(hwnd, 0, tip()); // NIM_ADD
        {
            let h = hwnd as usize;
            APP.with(|a| {
                if let Some(watcher) = a.borrow_mut().as_mut() {
                    watcher.notifier = Some(Box::new(move |title, text| balloon(h as Hwnd, title, text)));
                }
            });
        }
        SetTimer(hwnd, 1, 40, null());

        let mut m: Msg = zeroed();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    Ok(())
}

