mod config;
mod hidpp;
mod platform;

use config::{Config, Edge};
use hidapi::HidApi;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const HELP: &str = "\
easyflow - 贴屏幕边缘切换罗技 Easy-Switch 设备（不需要 Logi Options+）

用法:
  easyflow setup                   交互式向导：自动识别设备并生成配置（推荐首次使用）
  easyflow list                    列出支持 Easy-Switch 的设备及其当前通道
  easyflow switch <通道>           立即把所有设备切到指定通道（1/2/3）
  easyflow watch [--hidden]        监听光标，贴边就切换（--hidden：隐藏控制台窗口）
  easyflow install                 开机自启
  easyflow uninstall               取消开机自启

选项:
  -c, --config <文件>              指定配置文件（默认：程序旁边的 easyflow.toml）
  -v, --verbose                    输出详细诊断信息
";

fn main() {
    if let Err(e) = run() {
        eprintln!("错误: {e}");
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
    platform::init();
    match cmd.as_deref() {
        Some("setup") => setup(verbose),
        Some("list") => list(verbose),
        Some("switch") => {
            let ch: u8 = positional
                .first()
                .and_then(|s| s.parse().ok())
                .ok_or("用法: easyflow switch <通道号>")?;
            let only = match load_config(cfg_path) {
                Ok(c) => c.only,
                Err(_) => Vec::new(),
            };
            let mut api = HidApi::new().map_err(|e| e.to_string())?;
            do_switch(&mut api, ch, &only, verbose);
            Ok(())
        }
        Some("pos") => {
            println!("光标 {:?}  屏幕范围 {:?}", platform::cursor(), platform::bounds());
            Ok(())
        }
        Some("watch") => watch(load_config(cfg_path)?, hidden, verbose),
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

fn load_config(explicit: Option<PathBuf>) -> Result<Config, String> {
    let mut candidates = Vec::new();
    if let Some(p) = explicit {
        candidates.push(p);
    } else {
        if let Ok(exe) = std::env::current_exe() {
            candidates.push(exe.with_file_name("easyflow.toml"));
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            candidates.push(PathBuf::from(home).join(".config").join("easyflow.toml"));
        }
    }
    for p in &candidates {
        if let Ok(text) = std::fs::read_to_string(p) {
            return Config::parse(&text).map_err(|e| format!("{}: {e}", p.display()));
        }
    }
    Err(format!(
        "找不到配置文件，已查找: {}\n可参考 easyflow.example.toml",
        candidates.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
    ))
}

fn list(verbose: bool) -> Result<(), String> {
    let mut api = HidApi::new().map_err(|e| e.to_string())?;
    let eps = hidpp::discover(&mut api, verbose);
    if eps.is_empty() {
        println!("没有找到支持 Easy-Switch 的罗技设备。");
        println!("提示：鼠标当前必须连在这台电脑上；加 -v 查看扫描细节。");
    }
    for ep in &eps {
        println!("{}  当前通道 {}/{}  (设备索引 {:#04X})", ep.name, ep.cur + 1, ep.nhosts, ep.idx);
    }
    Ok(())
}

fn do_switch(api: &mut HidApi, ch: u8, only: &[String], verbose: bool) {
    let eps = hidpp::discover(api, verbose);
    let (sent, skipped) = hidpp::switch(&eps, ch, only);
    if sent.is_empty() {
        if eps.is_empty() {
            println!("没有找到设备（鼠标可能不在这台电脑上）");
        } else if skipped > 0 {
            println!("设备已在通道 {ch}，或没有这个通道，无需切换");
        } else {
            println!("没有匹配 only 过滤条件的设备");
        }
    } else {
        println!("已切换到通道 {ch}: {}", sent.join(", "));
    }
}

fn watch(cfg: Config, hidden: bool, verbose: bool) -> Result<(), String> {
    if cfg.edges.is_empty() {
        return Err("配置里没有任何边缘，请在 [edges] 下写如 right = 2".into());
    }
    if !platform::single_instance() {
        return Err("easyflow 已经在运行".into());
    }
    let mut api = HidApi::new().map_err(|e| e.to_string())?;

    println!("easyflow 监听中。边缘配置:");
    for (e, ch) in &cfg.edges {
        println!("  {} -> 通道 {}", e.name(), ch);
    }
    if hidden {
        platform::hide_console();
    }

    let mut armed = true; // 触发后必须先离开边缘才会再次触发
    let mut held: Option<(Edge, Instant)> = None;
    let mut quiet_until = Instant::now();
    let mut first = true;

    loop {
        std::thread::sleep(Duration::from_millis(40));
        let hit = platform::cursor().and_then(|(x, y)| zone(&cfg, x, y));

        if first {
            armed = hit.is_none(); // 启动时若已在边缘，先要求离开
            first = false;
        }
        let Some((edge, ch)) = hit else {
            armed = true;
            held = None;
            continue;
        };
        if !armed || Instant::now() < quiet_until {
            continue;
        }
        match held {
            Some((e, since)) if e == edge => {
                if since.elapsed() >= cfg.dwell {
                    println!("光标贴住 {} 边 -> 切换到通道 {ch}", edge.name());
                    do_switch(&mut api, ch, &cfg.only, verbose);
                    armed = false;
                    held = None;
                    quiet_until = Instant::now() + cfg.cooldown;
                }
            }
            _ => held = Some((edge, Instant::now())),
        }
    }
}

/// 光标是否贴在某条已配置的边缘上
fn zone(cfg: &Config, x: i32, y: i32) -> Option<(Edge, u8)> {
    let b = platform::bounds();
    let m = cfg.margin;
    cfg.edges.iter().copied().find(|(e, _)| match e {
        Edge::Left => x <= b.l + m,
        Edge::Right => x >= b.r - 1 - m,
        Edge::Top => y <= b.t + m,
        Edge::Bottom => y >= b.b - 1 - m,
    })
}

fn ask(prompt: &str) -> String {
    use std::io::Write;
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    s.trim().to_lowercase()
}

/// 交互式向导：自动读出本机通道号，只问“对面电脑在哪一侧”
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

    let mut text = format!("# 由 easyflow setup 生成。这台电脑 = 通道 {me}\n[edges]\n");
    for (e, ch) in &edges {
        text.push_str(&format!("{} = {ch}\n", e.name()));
    }
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("easyflow.toml");
    if path.exists() {
        let _ = std::fs::rename(&path, path.with_extension("toml.bak"));
        println!("\n（旧配置已备份为 easyflow.toml.bak）");
    }
    std::fs::write(&path, &text).map_err(|e| e.to_string())?;
    println!("\n已写入 {}\n{text}", path.display());

    if ask("开机自动运行？[Y/n]: ") != "n" {
        platform::autostart(true)?;
        println!("已设置开机自启");
        if platform::start_now()? {
            println!("已在后台启动，现在就可以把光标推到屏幕边缘试试");
        }
    } else {
        println!("之后手动运行: easyflow watch");
    }
    println!("\n另一台电脑上也运行一次 easyflow setup 即可。");
    Ok(())
}