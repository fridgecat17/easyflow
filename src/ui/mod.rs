//! 设置 / 向导窗口（egui），Windows 和 macOS 用同一套界面。
//!
//! 窗口跑在 easyflow 自己的子进程里（`easyflow ui-setup` / `ui-settings`）：
//! 托盘 / 菜单栏进程继续用各自的原生代码，互不干扰；设置写入配置文件后自动生效，
//! 剪切板历史是设置里的一个 tab，通过本机端口向托盘进程查询。
//! `ui-history` 仍可用，会打开设置并跳到该 tab。

mod history;
mod host;
mod settings;
mod style;

pub use host::{open_history, open_settings, run_setup_and_wait};

use crate::config;
use eframe::egui;
use host::{focus_existing, hold_ui_lock, request_settings_tab, SETTINGS_TITLE};
use settings::App;
use style::style;

// ---------------------------------------------------------------- 窗口这一侧

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 第一次运行的向导：完成后显示“设置完成”，然后关闭
    Setup,
    /// 日常设置页
    Settings,
    /// 剪切板历史（打开设置并跳到该 tab）
    History,
}

pub fn run(mode: Mode) -> Result<(), String> {
    if mode == Mode::History {
        request_settings_tab("history");
    }
    // 还没有配置（或配置里没有任何边）时，设置页没有意义，先走向导
    let configured = config::load(None).map(|c| !c.edges.is_empty()).unwrap_or(false);
    let mode = if configured {
        if mode == Mode::History { Mode::Settings } else { mode }
    } else {
        Mode::Setup
    };

    let title = if mode == Mode::Setup {
        "easyflow 设置向导"
    } else {
        SETTINGS_TITLE
    };
    let kind = if mode == Mode::Setup { "setup" } else { "settings" };
    // 已有同名面板：提到前台后自己退出，避免点一次开一个
    if !hold_ui_lock(kind) {
        focus_existing(if mode == Mode::Setup { "ui-setup" } else { "ui-settings" }, title);
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([820.0, 640.0])
            .with_min_inner_size([680.0, 500.0])
            .with_title(title),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(mode)))
        }),
    )
    .map_err(|e| format!("无法打开窗口：{e}"))
}
