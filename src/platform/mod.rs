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
mod win;
#[cfg(windows)]
pub use win::*;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;

/// macOS：只反转鼠标滚轮
#[cfg(target_os = "macos")]
pub mod scroll;
