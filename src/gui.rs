//! Windows 零终端界面：向导窗口 + 托盘图标。
//! 直接调用 Win32，不引入任何依赖，保持体积很小。

use crate::config::{self, Edge};
use crate::watch::Watcher;
use crate::{hidpp, platform};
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
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
    fn MessageBoxW(h: Hwnd, text: *const u16, caption: *const u16, flags: u32) -> i32;
    fn CreatePopupMenu() -> Hwnd;
    fn AppendMenuW(menu: Hwnd, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(menu: Hwnd, flags: u32, x: i32, y: i32, r: i32, h: Hwnd, rc: *const Rect) -> i32;
    fn DestroyMenu(menu: Hwnd) -> i32;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn PostMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> i32;
    fn SendMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn LoadCursorW(inst: Hwnd, name: *const u16) -> Hwnd;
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
    fn AdjustWindowRectEx(rc: *mut Rect, style: u32, menu: i32, ex: u32) -> i32;
    fn GetSystemMetrics(i: i32) -> i32;
    fn GetDpiForSystem() -> u32;
    fn GetWindowTextW(h: Hwnd, buf: *mut u16, max: i32) -> i32;
    fn GetWindowTextLengthW(h: Hwnd) -> i32;
    fn SetFocus(h: Hwnd) -> Hwnd;
    fn IsDialogMessageW(h: Hwnd, m: *const Msg) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
    fn CreateFontW(
        h: i32,
        w: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> Hwnd;
    fn DeleteObject(o: Hwnd) -> i32;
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
const WM_CLOSE: u32 = 0x0010;
const WM_NULL: u32 = 0x0000;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_SETFONT: u32 = 0x0030;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_TRAY: u32 = 0x0401; // WM_USER + 1

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

thread_local! {
    static APP: RefCell<Option<Watcher>> = const { RefCell::new(None) };
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    static CHOICE: Cell<Option<usize>> = const { Cell::new(None) };
    static INPUT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static EDITS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static DONE: Cell<bool> = const { Cell::new(false) };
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

fn yes_no(text: &str) -> bool {
    msgbox(text, 0x24) == 6 // MB_YESNO | MB_ICONQUESTION, IDYES
}

// ---------------------------------------------------------------- 选择窗口

unsafe extern "system" fn choose_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_COMMAND => {
            let id = (wp & 0xFFFF) as i32;
            if id >= 1000 {
                CHOICE.with(|c| c.set(Some((id - 1000) as usize)));
                DestroyWindow(h);
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(h);
            0
        }
        WM_DESTROY => {
            DONE.with(|d| d.set(true));
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// 弹出一个带若干按钮的小窗口，返回被点击按钮的序号；关闭窗口返回 None
fn choose(title: &str, text: &str, options: &[&str]) -> Option<usize> {
    unsafe {
        let inst = GetModuleHandleW(null());
        let class = w("EasyflowChoose");
        RegisterClassExW(&WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: 0,
            proc_: choose_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            instance: inst,
            icon: ICON.with(|i| i.get()) as Hwnd,
            cursor: LoadCursorW(null_mut(), 32512 as *const u16),
            background: 16, // COLOR_BTNFACE + 1
            menu_name: null(),
            class_name: class.as_ptr(),
            icon_sm: ICON.with(|i| i.get()) as Hwnd,
        });

        let dpi = GetDpiForSystem().max(96) as i32;
        let s = |v: i32| v * dpi / 96;
        let n = options.len() as i32;
        let (btn_w, btn_h, gap, margin) = (s(96), s(32), s(8), s(18));
        let client_w = (n * btn_w + (n - 1) * gap + 2 * margin).max(s(400));
        let client_h = s(170);

        let style = 0x00C0_0000 | 0x0008_0000; // WS_CAPTION | WS_SYSMENU
        let mut rc = Rect { left: 0, top: 0, right: client_w, bottom: client_h };
        AdjustWindowRectEx(&mut rc, style, 0, 0);
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let x = (GetSystemMetrics(0) - ww) / 2;
        let y = (GetSystemMetrics(1) - wh) / 3;

        let hwnd = CreateWindowExW(
            0x0000_0008, // WS_EX_TOPMOST
            class.as_ptr(),
            w(title).as_ptr(),
            style,
            x,
            y,
            ww,
            wh,
            null_mut(),
            0,
            inst,
            null_mut(),
        );
        if hwnd.is_null() {
            return None;
        }
        let font = CreateFontW(
            -(11 * dpi / 72),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            w("Microsoft YaHei UI").as_ptr(),
        );

        let label = CreateWindowExW(
            0,
            w("STATIC").as_ptr(),
            w(text).as_ptr(),
            0x5000_0000, // WS_CHILD | WS_VISIBLE
            margin,
            margin,
            client_w - 2 * margin,
            client_h - btn_h - 3 * margin,
            hwnd,
            0,
            inst,
            null_mut(),
        );
        SendMessageW(label, WM_SETFONT, font as usize, 1);
        for (i, text) in options.iter().enumerate() {
            let b = CreateWindowExW(
                0,
                w("BUTTON").as_ptr(),
                w(text).as_ptr(),
                0x5001_0000, // WS_CHILD | WS_VISIBLE | WS_TABSTOP
                margin + i as i32 * (btn_w + gap),
                client_h - btn_h - margin,
                btn_w,
                btn_h,
                hwnd,
                1000 + i as isize,
                inst,
                null_mut(),
            );
            SendMessageW(b, WM_SETFONT, font as usize, 1);
        }

        ShowWindow(hwnd, 5);
        SetForegroundWindow(hwnd);
        DONE.with(|d| d.set(false));
        CHOICE.with(|c| c.set(None));
        let mut m: Msg = zeroed();
        while !DONE.with(|d| d.get()) && GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        DeleteObject(font);
        CHOICE.with(|c| c.take())
    }
}

// ---------------------------------------------------------------- 输入窗口

fn window_text(h: Hwnd) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h).max(0);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, buf.as_mut_ptr(), n + 1).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

unsafe extern "system" fn input_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_COMMAND => {
            match (wp & 0xFFFF) as i32 {
                1 => {
                    // 保存（也是回车键的默认按钮）
                    let vals = EDITS.with(|e| e.borrow().iter().map(|&eh| window_text(eh as Hwnd)).collect());
                    INPUT.with(|i| *i.borrow_mut() = Some(vals));
                    DestroyWindow(h);
                }
                2 => {
                    DestroyWindow(h); // 取消（Esc 键）
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(h);
            0
        }
        WM_DESTROY => {
            DONE.with(|d| d.set(true));
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// 弹出一个带若干单行输入框的窗口。`fields` 是（说明文字, 初始内容）。
/// 点“保存”返回各输入框的文字；取消或关闭窗口返回 None。
fn input_dialog(title: &str, intro: &str, fields: &[(&str, &str)]) -> Option<Vec<String>> {
    unsafe {
        let inst = GetModuleHandleW(null());
        let class = w("EasyflowInput");
        RegisterClassExW(&WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: 0,
            proc_: input_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            instance: inst,
            icon: ICON.with(|i| i.get()) as Hwnd,
            cursor: LoadCursorW(null_mut(), 32512 as *const u16),
            background: 16, // COLOR_BTNFACE + 1
            menu_name: null(),
            class_name: class.as_ptr(),
            icon_sm: ICON.with(|i| i.get()) as Hwnd,
        });

        let dpi = GetDpiForSystem().max(96) as i32;
        let s = |v: i32| v * dpi / 96;
        let (margin, btn_w, btn_h, gap) = (s(18), s(90), s(32), s(8));
        let (intro_h, label_h, edit_h) = (s(66), s(22), s(28));
        let client_w = s(560);
        let n = fields.len() as i32;
        let client_h = margin + intro_h + n * (label_h + edit_h + s(12)) + btn_h + margin;

        let style = 0x00C0_0000 | 0x0008_0000; // WS_CAPTION | WS_SYSMENU
        let mut rc = Rect { left: 0, top: 0, right: client_w, bottom: client_h };
        AdjustWindowRectEx(&mut rc, style, 0, 0);
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let hwnd = CreateWindowExW(
            0x0000_0008, // WS_EX_TOPMOST
            class.as_ptr(),
            w(title).as_ptr(),
            style,
            (GetSystemMetrics(0) - ww) / 2,
            (GetSystemMetrics(1) - wh) / 3,
            ww,
            wh,
            null_mut(),
            0,
            inst,
            null_mut(),
        );
        if hwnd.is_null() {
            return None;
        }
        let font = CreateFontW(
            -(11 * dpi / 72),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            w("Microsoft YaHei UI").as_ptr(),
        );
        let child = |class: &str, text: &str, style: u32, ex: u32, x: i32, y: i32, cw: i32, ch: i32, id: isize| {
            let c = CreateWindowExW(
                ex,
                w(class).as_ptr(),
                w(text).as_ptr(),
                style,
                x,
                y,
                cw,
                ch,
                hwnd,
                id,
                inst,
                null_mut(),
            );
            SendMessageW(c, WM_SETFONT, font as usize, 1);
            c
        };

        child("STATIC", intro, 0x5000_0000, 0, margin, margin, client_w - 2 * margin, intro_h, 0);
        EDITS.with(|e| e.borrow_mut().clear());
        let mut y = margin + intro_h;
        for (label, initial) in fields {
            child("STATIC", label, 0x5000_0000, 0, margin, y, client_w - 2 * margin, label_h, 0);
            // WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL，带凹陷边框
            let edit = child("EDIT", initial, 0x5001_0080, 0x0000_0200, margin, y + label_h, client_w - 2 * margin, edit_h, 0);
            EDITS.with(|e| e.borrow_mut().push(edit as usize));
            y += label_h + edit_h + s(12);
        }
        let by = client_h - btn_h - margin;
        // BS_DEFPUSHBUTTON = 1：回车即“保存”；取消的 id 是 2（Esc）
        child("BUTTON", "保存", 0x5001_0001, 0, client_w - margin - 2 * btn_w - gap, by, btn_w, btn_h, 1);
        child("BUTTON", "取消", 0x5001_0000, 0, client_w - margin - btn_w, by, btn_w, btn_h, 2);

        ShowWindow(hwnd, 5);
        SetForegroundWindow(hwnd);
        if let Some(&first) = EDITS.with(|e| e.borrow().first().copied()).as_ref() {
            SetFocus(first as Hwnd);
        }
        DONE.with(|d| d.set(false));
        INPUT.with(|i| *i.borrow_mut() = None);
        let mut m: Msg = zeroed();
        while !DONE.with(|d| d.get()) && GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            // 让 Tab 切换输入框、回车 / Esc 触发按钮
            if IsDialogMessageW(hwnd, &m) == 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        DeleteObject(font);
        INPUT.with(|i| i.borrow_mut().take())
    }
}

// ---------------------------------------------------------------- 向导

/// 图形向导。返回 Ok(true) 表示已保存配置；Ok(false) 表示用户取消
fn wizard(api: &mut HidApi) -> Result<bool, String> {
    let eps = hidpp::discover(api, false);
    let Some(ep) = eps.first() else {
        error_box(
            "没有找到支持 Easy-Switch 的罗技鼠标。\n\n请确认鼠标现在连在这台电脑上（蓝牙或接收器），然后再试一次。",
        );
        return Ok(false);
    };
    let (me, n, name) = (ep.cur + 1, ep.nhosts, ep.name.clone());

    let mut edges: Vec<(Edge, u8)> = Vec::new();
    for ch in (1..=n).filter(|c| *c != me) {
        loop {
            let text = format!(
                "已找到：{name}\r\n这台电脑 = 通道 {me}\r\n\r\n通道 {ch} 的电脑，放在这台电脑屏幕的哪一边？"
            );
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
    config::save(me, &edges)?;
    if !platform::autostart_enabled() && yes_no("开机时自动运行 easyflow？") {
        platform::autostart(true)?;
    }
    Ok(true)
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
fn apply_config() -> bool {
    match config::load(None) {
        Ok(cfg) => {
            APP.with(|a| {
                if let Ok(mut a) = a.try_borrow_mut() {
                    if let Some(watcher) = a.as_mut() {
                        watcher.set_config(cfg);
                    }
                }
            });
            true
        }
        Err(e) => {
            error_box(&format!("配置文件有问题，已保持原来的设置：\n\n{e}"));
            false
        }
    }
}

/// 翻转配置里的一个布尔开关并立即生效；`default` 是配置里没写这一项时的默认值
fn toggle_flag(key: &str, default: bool, read: fn(&config::Config) -> bool) {
    let on = !config::load(None).map(|c| read(&c)).unwrap_or(default);
    match config::set_flag(key, on) {
        Ok(()) => {
            apply_config();
        }
        Err(e) => error_box(&e),
    }
}

/// 在线检查的分组名和对方地址
fn peer_settings() {
    let cfg = match config::load(None) {
        Ok(c) => c,
        Err(e) => return error_box(&e),
    };
    let intro = "这两项只在开启“检查对方是否在线”后才有作用，而且每台电脑都要填一样的。\r\n\
                 在家里或自己的小局域网里通常不用填，留空即可；在公司、宿舍等共用网络里，建议填一个自己取的分组名，避免和别人的 easyflow 串线。";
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
        Ok(()) => {
            apply_config();
        }
        Err(e) => error_box(&e),
    }
}

/// 用记事本打开配置文件
fn open_config() {
    match config::active_path() {
        Some(p) => {
            if let Err(e) = std::process::Command::new("notepad.exe").arg(&p).spawn() {
                error_box(&format!("无法打开 {}：{e}", p.display()));
            }
        }
        None => error_box("找不到配置文件，请先完成设置。"),
    }
}

fn tip() -> &'static str {
    if PAUSED.with(|p| p.get()) {
        "easyflow（已暂停）"
    } else {
        "easyflow（运行中）"
    }
}

unsafe fn show_menu(hwnd: Hwnd) {
    let paused = PAUSED.with(|p| p.get());
    let menu = CreatePopupMenu();
    AppendMenuW(menu, 0x1, 0, w(if paused { "easyflow - 已暂停" } else { "easyflow - 运行中" }).as_ptr());
    AppendMenuW(menu, 0x800, 0, null());
    AppendMenuW(menu, 0, 1, w(if paused { "继续" } else { "暂停" }).as_ptr());
    AppendMenuW(menu, 0, 2, w("重新配置…").as_ptr());
    let cfg = config::load(None).ok();
    let peer_on = cfg.as_ref().map(|c| c.peer_check).unwrap_or(false);
    let force_on = cfg.as_ref().map(|c| c.force_switch).unwrap_or(true);
    let flag = |on: bool| if on { 0x8 } else { 0 }; // MF_CHECKED
    let auto = if platform::autostart_enabled() { 0x8 } else { 0 };
    AppendMenuW(menu, auto, 3, w("开机自动运行").as_ptr());

    // 高级设置子菜单
    let adv = CreatePopupMenu();
    AppendMenuW(adv, flag(peer_on), 6, w("检查对方是否在线（睡眠 / 关机保护）").as_ptr());
    // 没开在线检查时，“强制切换”没有意义，置灰
    let force_flags = flag(force_on) | if peer_on { 0 } else { 0x1 }; // MF_GRAYED
    AppendMenuW(adv, force_flags, 5, w("对方没响应时，按住边缘强制切换").as_ptr());
    AppendMenuW(adv, 0, 7, w("分组名 / 对方地址…").as_ptr());
    AppendMenuW(adv, 0x800, 0, null());
    AppendMenuW(adv, 0, 8, w("打开配置文件").as_ptr());
    AppendMenuW(adv, 0, 9, w("重新加载配置").as_ptr());
    AppendMenuW(menu, 0x10, adv as usize, w("高级设置").as_ptr()); // MF_POPUP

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
            PAUSED.with(|p| p.set(!paused));
            tray(hwnd, 1, tip());
        }
        2 => reconfigure(),
        5 => toggle_flag("force_switch", true, |c| c.force_switch),
        6 => toggle_flag("peer_check", false, |c| c.peer_check),
        7 => peer_settings(),
        8 => open_config(),
        9 => {
            if apply_config() {
                info_box("配置已重新加载，立即生效。");
            }
        }
        3 => {
            if let Err(e) = platform::autostart(!platform::autostart_enabled()) {
                error_box(&e);
            }
        }
        4 => {
            DestroyWindow(hwnd);
        }
        _ => {}
    }
}

fn reconfigure() {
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
}

unsafe extern "system" fn tray_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_TIMER => {
            if !PAUSED.with(|p| p.get()) {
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
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP {
                show_menu(h);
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

        if first_run {
            info_box("设置完成！\n\neasyflow 会在屏幕右下角的托盘里运行。\n把光标推到你设置的屏幕边缘，停留一下，鼠标就会切换到对应的电脑。");
        }

        let mut m: Msg = zeroed();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> Hwnd;
        fn FindWindowExW(parent: Hwnd, after: Hwnd, class: *const u16, title: *const u16) -> Hwnd;
        fn SetWindowTextW(h: Hwnd, text: *const u16) -> i32;
    }

    /// 另起一个线程，像用户一样：等窗口出现 -> 填输入框 -> 点按钮
    fn drive(fill: Vec<&'static str>, button: &'static str) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || unsafe {
            let mut win = null_mut();
            for _ in 0..100 {
                win = FindWindowW(w("EasyflowInput").as_ptr(), null());
                if !win.is_null() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(!win.is_null(), "输入窗口没有出现");
            // 窗口先出现、控件后创建：轮询等按钮建好
            let mut b = null_mut();
            for _ in 0..100 {
                b = FindWindowExW(win, null_mut(), w("BUTTON").as_ptr(), w(button).as_ptr());
                if !b.is_null() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(!b.is_null(), "找不到按钮 {button}");
            let mut edit = null_mut();
            for text in fill {
                edit = FindWindowExW(win, edit, w("EDIT").as_ptr(), null());
                assert!(!edit.is_null(), "输入框数量不对");
                SetWindowTextW(edit, w(text).as_ptr());
            }
            SendMessageW(b, 0x00F5, 0, 0); // BM_CLICK
        })
    }

    // 两个用例共用同一个窗口类名，放在一个测试里按顺序跑，避免并行时互相找错窗口
    #[test]
    fn input_dialog_save_and_cancel() {
        let fields = [("分组名", "old-group"), ("对方地址", "")];

        // 点“保存”：返回各输入框当前的文字（包含中文）
        let h = drive(vec!["我的 办公桌", "192.168.1.5, pc.local"], "保存");
        let got = input_dialog("测试", "说明文字", &fields);
        h.join().unwrap();
        assert_eq!(got, Some(vec!["我的 办公桌".to_string(), "192.168.1.5, pc.local".to_string()]));

        // 不改动直接保存：应原样返回初始内容
        let h = drive(vec![], "保存");
        let got = input_dialog("测试", "说明文字", &fields);
        h.join().unwrap();
        assert_eq!(got, Some(vec!["old-group".to_string(), String::new()]));

        // 点“取消”：即使填了内容也返回 None
        let h = drive(vec!["x", "y"], "取消");
        let got = input_dialog("测试", "说明文字", &fields);
        h.join().unwrap();
        assert_eq!(got, None);
    }
}
