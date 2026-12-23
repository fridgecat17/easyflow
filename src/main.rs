// Windows 下用 GUI 子系统：双击不会弹出黑色控制台窗口。
// 从终端运行时，platform::attach_console() 会接回父终端，命令行用法不受影响。
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "macos"))]
mod clip;
#[cfg(any(windows, target_os = "macos"))]
mod clip_relay;
mod config;
#[cfg(windows)]
mod gui;
#[cfg(target_os = "macos")]
#[path = "gui_mac.rs"]
mod gui;
mod hidpp;
mod peers;
mod platform;
#[cfg(target_os = "macos")]
mod scroll_mac;
#[cfg(any(windows, target_os = "macos"))]
mod ui;
mod watch;

use config::{Config, Edge};
use hidapi::HidApi;
use std::path::PathBuf;
use watch::{do_switch, Watcher};

const HELP: &str = "\
easyflow - 贴屏幕边缘切换罗技 Easy-Switch 设备（不需要 Logi Options+）

用法:
  easyflow                         双击即可（向导 + 托盘/菜单栏图标）
  easyflow settings                打开设置窗口（Windows / macOS）
  easyflow ui-history              打开剪切板历史
  easyflow setup                   命令行向导（不想用图形界面时）
  easyflow list                    列出支持 Easy-Switch 的设备及其当前通道
  easyflow switch <通道>           立即把所有设备切到指定通道（1/2/3）
  easyflow watch [--hidden]        命令行监听光标，贴边就切换
  easyflow install                 开机自启
  easyflow uninstall               取消开机自启

选项:
  -c, --config <文件>              指定配置文件（默认：程序旁边的 easyflow.toml）
  -v, --verbose                    输出详细诊断信息
";

fn main() {
    platform::attach_console();
    if let Err(e) = run() {
        eprintln!("错误: {e}");
        // Windows 是 GUI 子系统，双击时没有控制台，只能弹框；macOS 只在图形模式下弹框，命令行用法只打印
        #[cfg(windows)]
        gui::error_box(&e);
        #[cfg(target_os = "macos")]
        if matches!(
            std::env::args().nth(1).as_deref(),
            None | Some("tray" | "settings" | "ui-setup" | "ui-settings" | "ui-history")
        ) {
            gui::error_box(&e);
        }
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut cmd = None;
    let mut positional = Vec::new();
    let (mut cfg_path, mut hidden, mut verbose) = (None, false, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => cfg_path = Some(PathBuf::from(args.next().ok_or("--config 需要文件路径")?)),
            "--hidden" => hidden = true,
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(());
            }
            _ if cmd.is_none() => cmd = Some(a),
            _ => positional.push(a),
        }
    }

    hidpp::VERBOSE.store(verbose, std::sync::atomic::Ordering::Relaxed);
    // 设置 / 向导窗口（egui）：自己管理 DPI，所以放在 platform::init() 之前
    #[cfg(any(windows, target_os = "macos"))]
    match cmd.as_deref() {
        Some("settings" | "ui-settings") => return ui::run(ui::Mode::Settings),
        Some("ui-setup") => return ui::run(ui::Mode::Setup),
        Some("ui-history") => return ui::run(ui::Mode::History),
        _ => {}
    }
    platform::init();
    match cmd.as_deref() {
        // 双击 / 开机自启：图形界面
        #[cfg(any(windows, target_os = "macos"))]
        None | Some("tray") => gui::run(),
        Some("setup") => setup(verbose),
        Some("list") => list(verbose),
        Some("switch") => {
            let ch: u8 = positional
                .first()
                .and_then(|s| s.parse().ok())
                .ok_or("用法: easyflow switch <通道号>")?;
            let only = config::load(cfg_path).map(|c| c.only).unwrap_or_default();
            let mut api = HidApi::new().map_err(|e| e.to_string())?;
            do_switch(&mut api, ch, &only, verbose);
            Ok(())
        }
        Some("pos") => {
            println!("光标 {:?}  屏幕范围 {:?}", platform::cursor(), platform::bounds());
            Ok(())
        }
        Some("watch") => watch_cli(config::load(cfg_path)?, hidden, verbose),
        Some("install") => {
            platform::autostart(true)?;
            println!("已设置开机自启（记得把 easyflow.toml 放在程序旁边）");
            Ok(())
        }
        Some("uninstall") => {
            platform::autostart(false)?;
            println!("已取消开机自启");
            Ok(())
        }
        _ => {
            print!("{HELP}");
            Ok(())
        }
    }
}

fn list(verbose: bool) -> Result<(), String> {
    let mut api = HidApi::new().map_err(|e| e.to_string())?;
    let eps = hidpp::discover(&mut api, verbose);
    if eps.is_empty() {
        println!("没有找到支持 Easy-Switch 的罗技设备。");
        println!("提示：鼠标当前必须连在这台电脑上；加 -v 查看扫描细节。");
        #[cfg(target_os = "macos")]
        if platform::hid_access() != 0 {
            println!("提示：还没有“输入监控”权限（系统设置 → 隐私与安全性 → 输入监控），没有它扫不到设备。");
        }
    }
    for ep in &eps {
        println!("{}  当前通道 {}/{}  (设备索引 {:#04X})", ep.name, ep.cur + 1, ep.nhosts, ep.idx);
    }
    Ok(())
}

fn watch_cli(cfg: Config, hidden: bool, verbose: bool) -> Result<(), String> {
    if cfg.edges.is_empty() {
        return Err("配置里没有任何边缘，请在 [edges] 下写如 right = 2".into());
    }
    if !platform::single_instance() {
        return Err("easyflow 已经在运行".into());
    }
    let api = HidApi::new().map_err(|e| e.to_string())?;

    println!("easyflow 监听中。边缘配置:");
    for (e, ch) in &cfg.edges {
        println!("  {} -> 通道 {}", e.name(), ch);
    }
    if hidden {
        platform::hide_console();
    }
    Watcher::new(cfg, api, verbose).run_forever()
}

fn ask(prompt: &str) -> String {
    use std::io::Write;
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    s.trim().to_lowercase()
}

/// 命令行向导：自动读出本机通道号，只问“对面电脑在哪一侧”
fn setup(verbose: bool) -> Result<(), String> {
    println!("== easyflow 配置向导 ==\n正在识别鼠标（请确认它现在连在这台电脑上）...");
    let mut api = HidApi::new().map_err(|e| e.to_string())?;
    let eps = hidpp::discover(&mut api, verbose);
    let Some(ep) = eps.first() else {
        return Err("没有找到支持 Easy-Switch 的罗技设备。请确认鼠标已连接到这台电脑，加 -v 可看详情".into());
    };
    let (me, n) = (ep.cur + 1, ep.nhosts);
    println!("找到: {}（共 {n} 个通道）\n这台电脑 = 通道 {me}\n", ep.name);

    let mut edges: Vec<(Edge, u8)> = Vec::new();
    for ch in (1..=n).filter(|c| *c != me) {
        loop {
            let a = ask(&format!(
                "通道 {ch} 的电脑在这台电脑屏幕的哪一侧？[l]左 [r]右 [t]上 [b]下 [回车]没有这台: "
            ));
            let edge = match a.as_str() {
                "" => break,
                "l" | "left" | "左" => Edge::Left,
                "r" | "right" | "右" => Edge::Right,
                "t" | "top" | "上" => Edge::Top,
                "b" | "bottom" | "下" => Edge::Bottom,
                _ => {
                    println!("  请输入 l / r / t / b 或直接回车");
                    continue;
                }
            };
            if edges.iter().any(|(e, _)| *e == edge) {
                println!("  这一侧已经分配给别的电脑了，换一侧");
                continue;
            }
            edges.push((edge, ch));
            break;
        }
    }
    if edges.is_empty() {
        return Err("没有设置任何一侧，已取消".into());
    }

    let path = config::save(me, &edges)?;
    println!("\n已写入 {}", path.display());

    if ask("开机自动运行？[Y/n]: ") != "n" {
        platform::autostart(true)?;
        println!("已设置开机自启");
        if platform::start_now()? {
            println!("已在后台启动，现在就可以把光标推到屏幕边缘试试");
        }
    } else {
        println!("之后手动运行: easyflow（菜单栏图标）或 easyflow watch（命令行）");
    }
    println!("\n另一台电脑上也运行一次 easyflow setup 即可。");
    Ok(())
}
