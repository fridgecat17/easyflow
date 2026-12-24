//! 本地日志：写到用户目录，方便排查托盘 / 切换 / 中转问题。
//! Windows：`%LOCALAPPDATA%\easyflow\easyflow.log`
//! macOS：`~/Library/Logs/easyflow.log`
//! 超过约 1 MB 时把旧文件改名为 easyflow.log.old。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1024 * 1024;

static FILE: Mutex<Option<File>> = Mutex::new(None);

/// 日志文件路径，固定在当前用户目录，不跟程序安装位置走。
pub fn log_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(base) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(base).join("easyflow").join("easyflow.log");
        }
        if let Ok(home) = std::env::var("USERPROFILE") {
            return PathBuf::from(home).join("AppData").join("Local").join("easyflow").join("easyflow.log");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Library").join("Logs").join("easyflow.log");
        }
    }
    PathBuf::from("easyflow.log")
}

/// 打开（或创建）日志文件。失败时后续写入会被忽略，不影响主功能。
pub fn init() {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    rotate_if_needed(&path);
    match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => {
            *FILE.lock().unwrap() = Some(f);
            write(&format!("easyflow {} 启动", env!("CARGO_PKG_VERSION")));
        }
        Err(e) => eprintln!("无法写日志 {}：{e}", path.display()),
    }
}

/// 写一行带时间的日志，同时尽量打到 stderr（命令行 / 已接回的控制台）。
pub fn write(msg: &str) {
    let line = format!("{} {msg}", stamp());
    eprintln!("{line}");
    let mut slot = FILE.lock().unwrap();
    let Some(file) = slot.as_mut() else { return };
    let _ = writeln!(file, "{line}");
    let _ = file.flush();
    if file.metadata().map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        *slot = None;
        drop(slot);
        let path = log_path();
        rotate_if_needed(&path);
        if let Ok(f) = OpenOptions::new().create(true).append(true).open(&path) {
            *FILE.lock().unwrap() = Some(f);
        }
    }
}

/// 用系统文本编辑器打开日志；没有文件时先建一个空文件。
pub fn open() -> Result<(), String> {
    let path = log_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("无法创建日志目录：{e}"))?;
    }
    if !path.exists() {
        fs::write(&path, "").map_err(|e| format!("无法创建 {}：{e}", path.display()))?;
    }
    #[cfg(windows)]
    let r = std::process::Command::new("notepad.exe").arg(&path).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-t").arg(&path).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let r: Result<std::process::Child, std::io::Error> = Err(std::io::Error::other("当前系统不支持打开日志"));
    r.map(|_| ()).map_err(|e| format!("无法打开 {}：{e}", path.display()))
}

fn rotate_if_needed(path: &Path) {
    let Ok(meta) = fs::metadata(path) else { return };
    if meta.len() <= MAX_BYTES {
        return;
    }
    let old = path.with_extension("log.old");
    let _ = fs::remove_file(&old);
    let _ = fs::rename(path, old);
}

fn stamp() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            millis: u16,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLocalTime(t: *mut SystemTimeWin);
        }
        let mut t = SystemTimeWin {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            millis: 0,
        };
        unsafe { GetLocalTime(&mut t) };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        )
    }
    #[cfg(target_os = "macos")]
    {
        #[repr(C)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            gmtoff: i64,
            zone: *const i8,
        }
        extern "C" {
            fn time(t: *mut i64) -> i64;
            fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
        }
        unsafe {
            let mut secs = 0i64;
            time(&mut secs);
            let mut tm = std::mem::zeroed::<Tm>();
            if !localtime_r(&secs, &mut tm).is_null() {
                return format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    tm.year + 1900,
                    tm.mon + 1,
                    tm.mday,
                    tm.hour,
                    tm.min,
                    tm.sec
                );
            }
        }
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("{secs}")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("{secs}")
    }
}


#[macro_export]
macro_rules! note {
    ($($arg:tt)*) => {
        $crate::log::write(&format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_looks_like_datetime_on_desktop() {
        let s = stamp();
        #[cfg(any(windows, target_os = "macos"))]
        {
            assert_eq!(s.len(), 19, "{s}");
            assert_eq!(&s[4..5], "-");
            assert_eq!(&s[10..11], " ");
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            assert!(!s.is_empty());
        }
    }

    #[test]
    fn log_path_is_under_user_dir() {
        let p = log_path();
        assert_eq!(p.file_name().unwrap(), "easyflow.log");
        let s = p.to_string_lossy();
        #[cfg(windows)]
        {
            let base = std::env::var("LOCALAPPDATA").or_else(|_| std::env::var("USERPROFILE")).unwrap();
            assert!(s.starts_with(&base), "{s} 应在用户目录 {base} 下");
            assert!(!s.contains("\\dist\\"), "{s} 不应写到程序目录");
        }
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME").unwrap();
            assert!(s.starts_with(&home), "{s}");
            assert!(s.contains("/Library/Logs/"), "{s}");
        }
    }
}
