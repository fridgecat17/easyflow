//! macOS：光标、屏幕、权限、单实例、开机自启。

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
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFStringCreateWithCString(alloc: *const c_void, cstr: *const i8, enc: u32) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFBooleanGetValue(b: *const c_void) -> u8;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFBooleanGetTypeID() -> usize;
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

/// 当前是否处于锁屏状态（读取 `CGSSessionScreenIsLocked`）
pub fn is_locked() -> bool {
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    unsafe {
        let dict = CGSessionCopyCurrentDictionary();
        if dict.is_null() {
            return false;
        }
        let key = CFStringCreateWithCString(
            std::ptr::null(),
            b"CGSSessionScreenIsLocked\0".as_ptr() as *const i8,
            K_CF_STRING_ENCODING_UTF8,
        );
        let locked = if key.is_null() {
            false
        } else {
            let val = CFDictionaryGetValue(dict, key);
            CFRelease(key);
            !val.is_null() && CFGetTypeID(val) == CFBooleanGetTypeID() && CFBooleanGetValue(val) != 0
        };
        CFRelease(dict);
        locked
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

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDCheckAccess(request: u32) -> u32;
    fn IOHIDRequestAccess(request: u32) -> u8;
}
extern "C" {
    fn flock(fd: i32, op: i32) -> i32;
}

/// “输入监控”权限：0 = 已授权，1 = 被拒绝，2 = 还没问过。
/// 打开罗技 HID 设备需要这个权限，否则 hidapi 什么都扫不到。
pub fn hid_access() -> u32 {
    unsafe { IOHIDCheckAccess(1) } // kIOHIDRequestTypeListenEvent
}

/// 还没授权时弹出系统的授权提示（已授权 / 已拒绝时不会重复弹）
pub fn request_hid_access() {
    if hid_access() != 0 {
        unsafe { IOHIDRequestAccess(1) };
    }
}

/// 返回 false 表示已有实例在运行（用 flock，进程退出时系统自动释放）
pub fn single_instance() -> bool {
    use std::os::fd::AsRawFd;
    let path = std::env::temp_dir().join("easyflow.lock");
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path) else {
        return true;
    };
    let ok = unsafe { flock(f.as_raw_fd(), 2 | 4) } == 0; // LOCK_EX | LOCK_NB
    if ok {
        std::mem::forget(f); // 一直持有到进程结束
    }
    ok
}

pub fn hide_console() {}

/// 弹出系统通知（不阻塞）
pub fn notify(title: &str, text: &str) {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ");
    let script = format!("display notification \"{}\" with title \"{}\"", esc(text), esc(title));
    if let Ok(mut child) = std::process::Command::new("osascript").args(["-e", &script]).spawn() {
        std::thread::spawn(move || {
            let _ = child.wait(); // 回收子进程，避免僵尸进程
        });
    }
}

fn plist_path() -> Result<String, String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    Ok(format!("{home}/Library/LaunchAgents/com.easyflow.plist"))
}

/// 在后台启动菜单栏程序；返回是否由本函数启动
pub fn start_now() -> Result<bool, String> {
    let plist = plist_path()?;
    if std::path::Path::new(&plist).exists() {
        // 交给 launchd 启动：脱离当前终端，关掉终端也不会退出
        let _ = std::process::Command::new("launchctl").args(["load", "-w", &plist]).status();
        return Ok(true);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe).arg("tray").spawn().map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn autostart_enabled() -> bool {
    plist_path().map(|p| std::path::Path::new(&p).exists()).unwrap_or(false)
}

/// 只增删 LaunchAgent 文件，下次登录生效；不会在这里立刻再启动一个实例。
pub fn autostart(enable: bool) -> Result<(), String> {
    use std::process::Command;
    let plist = plist_path()?;
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = exe.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\"><dict>\n\
<key>Label</key><string>com.easyflow</string>\n\
<key>ProgramArguments</key><array><string>{exe}</string><string>tray</string></array>\n\
<key>RunAtLoad</key><true/>\n\
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
<key>ProcessType</key><string>Interactive</string>\n\
<key>LimitLoadToSessionType</key><string>Aqua</string>\n\
</dict></plist>\n"
        );
        if let Some(dir) = std::path::Path::new(&plist).parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&plist, body).map_err(|e| e.to_string())?;
    } else {
        // 如果当前进程就是 launchd 启动的，unload 会把自己杀掉，所以跳过
        if std::env::var("XPC_SERVICE_NAME").as_deref() != Ok("com.easyflow") {
            let _ = Command::new("launchctl").args(["unload", "-w", &plist]).output();
        }
        let _ = std::fs::remove_file(&plist);
    }
    Ok(())
}
