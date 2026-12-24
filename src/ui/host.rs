//! 托盘 / 菜单栏这一侧：拉起设置 / 向导窗口，并保证同类面板只开一个。
//! 剪切板历史是设置窗口里的一个 tab；菜单打开历史时写入跳转请求，已开着的窗口也会切过去。

use crate::config;
use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Mutex;

// ---------------------------------------------------------------- 托盘 / 菜单栏进程这一侧：打开窗口

thread_local! {
    static SETTINGS_CHILD: RefCell<Option<Child>> = const { RefCell::new(None) };
}

fn tab_request_path() -> PathBuf {
    std::env::temp_dir().join("easyflow-ui-tab")
}

/// 请求设置窗口切到某个 tab：`general` / `lan` / `history`
pub fn request_settings_tab(tab: &str) {
    let _ = fs::write(tab_request_path(), tab);
}

/// 取出并清除跳转请求。设置窗口启动时和运行中都会读。
pub fn take_settings_tab() -> Option<String> {
    let path = tab_request_path();
    let tab = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let tab = tab.trim().to_string();
    if tab.is_empty() {
        None
    } else {
        Some(tab)
    }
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

pub(super) fn hold_ui_lock(kind: &str) -> bool {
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

pub(super) fn focus_existing(arg: &str, title: &str) {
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

pub(super) const SETTINGS_TITLE: &str = "easyflow";

/// 打开设置窗口；已打开则提到前台
pub fn open_settings() -> Result<(), String> {
    request_settings_tab("general");
    ensure_child(&SETTINGS_CHILD, "ui-settings", SETTINGS_TITLE)
}

/// 打开设置窗口并切到剪切板历史 tab；窗口已开着也会跳过去
pub fn open_history() -> Result<(), String> {
    request_settings_tab("history");
    ensure_child(&SETTINGS_CHILD, "ui-settings", SETTINGS_TITLE)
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
