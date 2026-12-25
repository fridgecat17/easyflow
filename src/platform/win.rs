//! Windows：光标、屏幕、单实例、控制台、开机自启、防火墙。

use super::Rect;
use std::ffi::c_void;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[link(name = "user32")]
extern "system" {
    fn GetCursorPos(p: *mut Point) -> i32;
    fn GetSystemMetrics(i: i32) -> i32;
    fn SetProcessDPIAware() -> i32;
    fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
    fn CloseDesktop(desk: *mut c_void) -> i32;
    fn GetUserObjectInformationW(
        obj: *mut c_void,
        index: i32,
        info: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn FreeConsole() -> i32;
    fn AttachConsole(pid: u32) -> i32;
    fn GetStdHandle(n: u32) -> *mut c_void;
    fn SetStdHandle(n: u32, h: *mut c_void) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        sa: *const c_void,
        disp: u32,
        flags: u32,
        tmpl: *mut c_void,
    ) -> *mut c_void;
    fn CreateMutexW(attr: *const c_void, owner: i32, name: *const u16) -> *mut c_void;
    fn GetLastError() -> u32;
}

/// GUI 子系统的程序默认没有控制台。若是从终端启动，则接回父终端，
/// 这样 `easyflow list` 之类的命令行用法仍能输出；被重定向的句柄保持不动。
pub fn attach_console() {
    unsafe {
        let bad = |h: *mut c_void| h.is_null() || h as isize == -1;
        let std_in = GetStdHandle(-10i32 as u32);
        let std_out = GetStdHandle(-11i32 as u32);
        let std_err = GetStdHandle(-12i32 as u32);
        if !bad(std_in) && !bad(std_out) && !bad(std_err) {
            return;
        }
        if AttachConsole(0xFFFF_FFFF) == 0 {
            return; // 没有父控制台（双击启动）
        }
        let open = |name: &str| {
            let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            CreateFileW(w.as_ptr(), 0xC000_0000, 3, std::ptr::null(), 3, 0, std::ptr::null_mut())
        };
        if bad(std_in) {
            let h = open("CONIN$");
            if !bad(h) {
                SetStdHandle(-10i32 as u32, h);
            }
        }
        if bad(std_out) {
            let h = open("CONOUT$");
            if !bad(h) {
                SetStdHandle(-11i32 as u32, h);
            }
        }
        if bad(std_err) {
            let h = open("CONOUT$");
            if !bad(h) {
                SetStdHandle(-12i32 as u32, h);
            }
        }
    }
}

pub fn init() {
    // 保证光标坐标与屏幕范围都是物理像素，避免缩放导致贴边判断偏差
    unsafe { SetProcessDPIAware() };
}

pub fn cursor() -> Option<(i32, i32)> {
    let mut p = Point { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut p) } != 0 {
        Some((p.x, p.y))
    } else {
        None // 锁屏 / UAC 安全桌面时会失败
    }
}

/// 当前是否处于锁屏 / 安全桌面（输入桌面不是 `Default`）
pub fn is_locked() -> bool {
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const UOI_NAME: i32 = 2;
    unsafe {
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk.is_null() {
            // 锁屏/安全桌面下无权限打开输入桌面时通常会返回 NULL
            return GetCursorPos(&mut Point { x: 0, y: 0 }) == 0;
        }
        let mut buf = [0u16; 64];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            desk,
            UOI_NAME,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(desk);
        if ok == 0 {
            return false;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..len]);
        !name.eq_ignore_ascii_case("Default")
    }
}

pub fn bounds() -> Rect {
    unsafe {
        let l = GetSystemMetrics(76);
        let t = GetSystemMetrics(77);
        Rect {
            l,
            t,
            r: l + GetSystemMetrics(78),
            b: t + GetSystemMetrics(79),
        }
    }
}

/// 返回 false 表示已有实例在运行
pub fn single_instance() -> bool {
    let name: Vec<u16> = "Local\\easyflow\0".encode_utf16().collect();
    unsafe {
        CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        GetLastError() != 183 // ERROR_ALREADY_EXISTS
    }
}

pub fn hide_console() {
    unsafe { FreeConsole() };
}

/// 在后台启动一个监听进程；返回是否由本函数启动（false = 系统会自行启动）
pub fn start_now() -> Result<bool, String> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .arg("tray")
        .creation_flags(0x0000_0008 | 0x0800_0000) // DETACHED_PROCESS | CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn autostart_enabled() -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "easyflow"])
        .creation_flags(0x0800_0000)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn autostart(enable: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new("reg");
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if enable {
        cmd.args(["add", KEY, "/v", "easyflow", "/t", "REG_SZ", "/f", "/d"])
            .arg(format!("\"{}\" tray", exe.display()));
    } else {
        cmd.args(["delete", KEY, "/v", "easyflow", "/f"]);
    }
    let st = cmd.output().map_err(|e| e.to_string())?;
    if st.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&st.stderr).trim().to_string())
    }
}

/// 放行本程序入站（心跳 UDP / 剪切板 TCP）。无管理员权限时可能失败，失败就忽略。
pub fn ensure_lan_firewall() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.to_string_lossy().replace('/', "\\");
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", "name=easyflow"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let out = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=easyflow",
            "dir=in",
            "action=allow",
            &format!("program={exe}"),
            "enable=yes",
            "profile=any",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if out.map(|o| !o.status.success()).unwrap_or(true) {
        crate::note!(
            "未能自动添加防火墙规则。若 Mac 能看到本机、本机看不到 Mac，请在 Windows 防火墙里允许 easyflow，或放行 UDP 47653 / TCP 47654。"
        );
    }
}
