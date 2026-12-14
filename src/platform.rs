//! 平台相关：光标位置、屏幕范围、单实例、隐藏控制台、开机自启。

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    /// 右/下为开区间
    pub r: i32,
    pub b: i32,
}

#[cfg(windows)]
pub use win::*;
#[cfg(target_os = "macos")]
pub use mac::*;

#[cfg(windows)]
mod win {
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
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Rect;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(e: *mut c_void) -> CGPoint;
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(d: u32) -> CGRect;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub fn init() {}

    pub fn attach_console() {}

    pub fn cursor() -> Option<(i32, i32)> {
        unsafe {
            let e = CGEventCreate(std::ptr::null());
            if e.is_null() {
                return None;
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            Some((p.x.round() as i32, p.y.round() as i32))
        }
    }

    pub fn bounds() -> Rect {
        unsafe {
            let mut ids = [0u32; 16];
            let mut n = 0u32;
            CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n);
            let mut r = Rect { l: i32::MAX, t: i32::MAX, r: i32::MIN, b: i32::MIN };
            for &d in &ids[..n as usize] {
                let b = CGDisplayBounds(d);
                r.l = r.l.min(b.origin.x as i32);
                r.t = r.t.min(b.origin.y as i32);
                r.r = r.r.max((b.origin.x + b.size.width) as i32);
                r.b = r.b.max((b.origin.y + b.size.height) as i32);
            }
            if n == 0 {
                Rect { l: 0, t: 0, r: 1, b: 1 }
            } else {
                r
            }
        }
    }

    pub fn single_instance() -> bool {
        true
    }

    pub fn hide_console() {}

    /// launchctl load 已经会立刻启动
    pub fn start_now() -> Result<bool, String> {
        Ok(true)
    }

    pub fn autostart(enable: bool) -> Result<(), String> {
        use std::process::Command;
        let home = std::env::var("HOME").map_err(|e| e.to_string())?;
        let plist = format!("{home}/Library/LaunchAgents/com.easyflow.plist");
        if enable {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\"><dict>\n\
<key>Label</key><string>com.easyflow</string>\n\
<key>ProgramArguments</key><array><string>{}</string><string>watch</string></array>\n\
<key>RunAtLoad</key><true/>\n\
<key>KeepAlive</key><true/>\n\
</dict></plist>\n",
                exe.display()
            );
            std::fs::write(&plist, body).map_err(|e| e.to_string())?;
            Command::new("launchctl").args(["load", "-w", &plist]).status().map_err(|e| e.to_string())?;
        } else {
            let _ = Command::new("launchctl").args(["unload", "-w", &plist]).status();
            let _ = std::fs::remove_file(&plist);
        }
        Ok(())
    }
}
