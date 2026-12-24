//! 托盘 / 菜单栏。Windows 与 macOS 各一份实现，对外都是 `run` / `error_box`。

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
