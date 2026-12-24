//! 极简配置解析（TOML 子集），避免引入 serde/toml 增大体积。
//!
//! 支持：注释、`[edges]` 段、整数、字符串数组。

use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn name(self) -> &'static str {
        match self {
            Edge::Left => "left",
            Edge::Right => "right",
            Edge::Top => "top",
            Edge::Bottom => "bottom",
        }
    }
}

pub struct Config {
    /// 边缘 -> 目标通道（1 起始）
    pub edges: Vec<(Edge, u8)>,
    pub dwell: Duration,
    pub cooldown: Duration,
    pub margin: i32,
    /// 设备名过滤；空 = 全部
    pub only: Vec<String>,
    /// macOS：只反转鼠标滚轮方向（与 Windows 一致），触控板不变
    pub reverse_scroll: bool,
    /// 这台电脑自己的通道号；None = 运行时从鼠标当前所在通道自动识别
    pub self_channel: Option<u8>,
    /// 切换前检查目标电脑是否在线（局域网心跳）。默认关闭；
    /// 要用就在每台电脑上都打开，否则没打开的那台会被其他电脑当成不在线。
    pub peer_check: bool,
    /// 目标电脑没响应时，是否允许贴住边缘不动一段时间后强制切换
    pub force_switch: bool,
    /// 强制切换需要贴边的时长
    pub force_hold: Duration,
    /// 心跳分组名：只和同名分组的 easyflow 互相识别，避免和同网段其他人串线
    pub peer_group: String,
    /// 已找到的同组设备地址（设置里「查找设备」写入）。平时心跳只发给它们
    pub peer_hosts: Vec<String>,
    /// 贴边时同步剪切板（文字 / 图片）。默认关；两边都要开
    pub clipboard_sync: bool,
    /// SSH 中转主机（~/.ssh/config 的 Host，或 user@host）。空 = 不走中转
    pub clip_relay_ssh: String,
    /// 中转口令，须与服务器 token 一致；只放本机配置
    pub clip_relay_token: String,
    /// 中转端口（服务器与本机 SSH 转发共用）
    pub clip_relay_port: u16,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut cfg = Config {
            edges: Vec::new(),
            dwell: Duration::from_millis(250),
            cooldown: Duration::from_millis(1000),
            margin: 2,
            only: Vec::new(),
            reverse_scroll: false,
            self_channel: None,
            peer_check: false,
            force_switch: true,
            force_hold: Duration::from_millis(0),
            peer_group: String::new(),
            peer_hosts: Vec::new(),
            clipboard_sync: false,
            clip_relay_ssh: String::new(),
            clip_relay_token: String::new(),
            clip_relay_port: 47657,
        };
        let mut section = String::new();

        for (i, raw) in text.lines().enumerate() {
            let ln = i + 1;
            let line = strip_comment(raw).trim().to_string();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                let name = rest
                    .strip_suffix(']')
                    .ok_or_else(|| format!("第 {ln} 行：段名缺少 ]"))?;
                section = name.trim().to_string();
                if section != "edges" {
                    return Err(format!("第 {ln} 行：未知段 [{section}]（只支持 [edges]）"));
                }
                continue;
            }
            let (k, v) = line
                .split_once('=')
                .ok_or_else(|| format!("第 {ln} 行：应为 key = value"))?;
            let (k, v) = (k.trim(), v.trim());

            if section == "edges" {
                let edge = match k {
                    "left" => Edge::Left,
                    "right" => Edge::Right,
                    "top" => Edge::Top,
                    "bottom" => Edge::Bottom,
                    _ => return Err(format!("第 {ln} 行：未知边缘 `{k}`（left/right/top/bottom）")),
                };
                let ch: u8 = v
                    .parse()
                    .map_err(|_| format!("第 {ln} 行：通道号必须是整数"))?;
                if !(1..=9).contains(&ch) {
                    return Err(format!("第 {ln} 行：通道号应在 1~9 之间"));
                }
                cfg.edges.retain(|(e, _)| *e != edge);
                cfg.edges.push((edge, ch));
            } else {
                match k {
                    "dwell_ms" => cfg.dwell = Duration::from_millis(num(v, ln)?),
                    "cooldown_ms" => cfg.cooldown = Duration::from_millis(num(v, ln)?),
                    "edge_margin" => cfg.margin = num(v, ln)? as i32,
                    "only" => cfg.only = str_array(v, ln)?,
                    "reverse_mouse_scroll" => cfg.reverse_scroll = boolean(v, ln)?,
                    "peer_check" => cfg.peer_check = boolean(v, ln)?,
                    "force_switch" => cfg.force_switch = boolean(v, ln)?,
                    "force_hold_ms" => cfg.force_hold = Duration::from_millis(num(v, ln)?),
                    "peer_group" => cfg.peer_group = string(v, ln)?,
                    "peer_hosts" => cfg.peer_hosts = str_array(v, ln)?,
                    "clipboard_sync" => cfg.clipboard_sync = boolean(v, ln)?,
                    "clip_relay_ssh" => cfg.clip_relay_ssh = string(v, ln)?,
                    "clip_relay_token" => cfg.clip_relay_token = string(v, ln)?,
                    "clip_relay_port" => {
                        let p = num(v, ln)?;
                        if p == 0 || p > 65535 {
                            return Err(format!("第 {ln} 行：clip_relay_port 无效"));
                        }
                        cfg.clip_relay_port = p as u16;
                    }
                    "self_channel" => {
                        let ch = num(v, ln)?;
                        if !(1..=9).contains(&ch) {
                            return Err(format!("第 {ln} 行：通道号应在 1~9 之间"));
                        }
                        cfg.self_channel = Some(ch as u8);
                    }
                    _ => return Err(format!("第 {ln} 行：未知配置项 `{k}`")),
                }
            }
        }
        Ok(cfg)
    }
}

/// 默认配置文件：用户目录，不跟程序安装位置走。
/// Windows：`%LOCALAPPDATA%\easyflow\easyflow.toml`
/// macOS：`~/.config/easyflow.toml`
pub fn default_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(base) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(base).join("easyflow").join("easyflow.toml");
        }
        if let Ok(home) = std::env::var("USERPROFILE") {
            return PathBuf::from(home).join("AppData").join("Local").join("easyflow").join("easyflow.toml");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            return PathBuf::from(home).join(".config").join("easyflow.toml");
        }
    }
    PathBuf::from("easyflow.toml")
}

/// 旧版可能把配置放在程序旁边，或 `%USERPROFILE%\.config`。用户目录还没有时拷过来。
fn migrate_legacy() {
    let dest = default_path();
    if dest.exists() {
        return;
    }
    let mut legacy = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        legacy.push(exe.with_file_name("easyflow.toml"));
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        legacy.push(PathBuf::from(home).join(".config").join("easyflow.toml"));
    }
    for src in legacy {
        if src == dest || !src.exists() {
            continue;
        }
        if let Some(dir) = dest.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::copy(&src, &dest);
        return;
    }
}

/// 准备用户目录：建目录，并把旧位置的配置迁过来。第一次运行由向导写出配置文件。
pub fn prepare() {
    if let Some(dir) = default_path().parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    migrate_legacy();
}

/// 解析配置文件：显式 `-c` 路径，否则用户目录（必要时从旧位置迁移）
pub fn load(explicit: Option<PathBuf>) -> Result<Config, String> {
    let custom = explicit.is_some();
    let path = if let Some(p) = explicit {
        p
    } else {
        prepare();
        default_path()
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Config::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(_) if custom => Err(format!("找不到配置文件: {}", path.display())),
        Err(_) => Err(format!("找不到配置文件: {}（第一次运行请先完成设置向导）", path.display())),
    }
}

/// 把向导的结果写成配置文件（用户目录，旧文件备份为 .bak）
pub fn save(me: u8, edges: &[(Edge, u8)]) -> Result<PathBuf, String> {
    let mut text = format!("# 由 easyflow setup 生成。这台电脑 = 通道 {me}\n");
    text.push_str(&format!("self_channel = {me}\n"));
    // 重新配置时保留已有的开关设置
    if let Ok(old) = load(None) {
        if old.reverse_scroll {
            text.push_str("reverse_mouse_scroll = true\n");
        }
        if old.peer_check {
            text.push_str("peer_check = true\n");
        }
        if old.clipboard_sync {
            text.push_str("clipboard_sync = true\n");
        }
        if !old.force_switch {
            text.push_str("force_switch = false\n");
        }
        if !old.peer_group.is_empty() {
            text.push_str(&format!("peer_group = \"{}\"\n", old.peer_group));
        }
        if !old.peer_hosts.is_empty() {
            let hosts: Vec<String> = old.peer_hosts.iter().map(|h| format!("\"{h}\"")).collect();
            text.push_str(&format!("peer_hosts = [{}]\n", hosts.join(", ")));
        }
        if !old.clip_relay_ssh.is_empty() {
            text.push_str(&format!("clip_relay_ssh = \"{}\"\n", old.clip_relay_ssh));
        }
        if !old.clip_relay_token.is_empty() {
            text.push_str(&format!("clip_relay_token = \"{}\"\n", old.clip_relay_token));
        }
        if old.clip_relay_port != 47657 {
            text.push_str(&format!("clip_relay_port = {}\n", old.clip_relay_port));
        }
    }
    text.push_str("[edges]\n");
    for (e, ch) in edges {
        text.push_str(&format!("{} = {ch}\n", e.name()));
    }
    let path = default_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if path.exists() {
        let _ = std::fs::rename(&path, path.with_extension("toml.bak"));
    }
    std::fs::write(&path, &text).map_err(|e| e.to_string())?;
    Ok(path)
}

fn string(v: &str, ln: usize) -> Result<String, String> {
    v.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::to_string)
        .ok_or_else(|| format!("第 {ln} 行：字符串需要用双引号包起来"))
}

fn boolean(v: &str, ln: usize) -> Result<bool, String> {
    match v {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("第 {ln} 行：应为 true 或 false")),
    }
}

fn num(v: &str, ln: usize) -> Result<u64, String> {
    v.parse().map_err(|_| format!("第 {ln} 行：需要非负整数"))
}

fn str_array(v: &str, ln: usize) -> Result<Vec<String>, String> {
    let inner = v
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| format!("第 {ln} 行：应为 [\"a\", \"b\"] 形式"))?;
    let mut out = Vec::new();
    for part in inner.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let s = p
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .ok_or_else(|| format!("第 {ln} 行：数组元素需要用双引号包起来"))?;
        out.push(s.to_string());
    }
    Ok(out)
}

/// 去掉 `#` 注释（忽略引号内的 #）
fn strip_comment(s: &str) -> &str {
    let mut in_str = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => return &s[..i],
            _ => {}
        }
    }
    s
}

/// 正在使用的配置文件路径（用户目录；必要时先从旧位置迁移）
#[cfg(any(windows, target_os = "macos"))]
pub fn active_path() -> Option<PathBuf> {
    prepare();
    let path = default_path();
    path.exists().then_some(path)
}

/// 配置文件的最后修改时间：托盘 / 菜单栏程序靠它发现“设置窗口或手动改过了配置”
#[cfg(any(windows, target_os = "macos"))]
pub fn stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(active_path()?).ok()?.modified().ok()
}

/// 在配置文本里设置 / 删除一个顶层配置项，其余内容原样保留。
/// `value` 为 None 表示删除这一项（恢复默认）。
fn edit_line(text: &str, key: &str, value: Option<&str>) -> String {
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|l| l.split('=').next().map(str::trim) != Some(key))
        .collect();
    let line;
    if let Some(v) = value {
        // 顶层配置项必须写在任何 [段] 之前：插到第一个 [ 之前，没有段就放最后
        let at = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
        line = format!("{key} = {v}");
        lines.insert(at, &line);
    }
    lines.join("\n") + "\n"
}

/// 修改现有配置文件里的一项（`value` 是写进文件的原始文本，None = 删除）
#[cfg(any(windows, target_os = "macos"))]
fn set_value(key: &str, value: Option<&str>) -> Result<(), String> {
    let path = active_path().ok_or("找不到配置文件，请先完成设置")?;
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    std::fs::write(&path, edit_line(&text, key, value)).map_err(|e| e.to_string())
}

/// 修改现有配置文件里的某个开关（其余内容原样保留）
#[cfg(any(windows, target_os = "macos"))]
pub fn set_flag(key: &str, on: bool) -> Result<(), String> {
    set_value(key, Some(if on { "true" } else { "false" }))
}

/// 保存分组名和对方地址；留空 = 删除这一项，恢复默认（空分组 / 广播）
#[cfg(any(windows, target_os = "macos"))]
pub fn set_peer_options(group: &str, hosts: &[String]) -> Result<(), String> {
    let group = group.trim();
    if group.contains(['"', '\n', '\r']) {
        return Err("分组名不能包含双引号或换行".into());
    }
    if let Some(h) = hosts.iter().find(|h| h.contains(['"', '#', '[', ']', '=', '\n', '\r'])) {
        return Err(format!("地址 `{h}` 含有不允许的字符"));
    }
    set_value("peer_group", (!group.is_empty()).then(|| format!("\"{group}\"")).as_deref())?;
    let list = hosts.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
    set_value("peer_hosts", (!hosts.is_empty()).then(|| format!("[{list}]")).as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_path_is_under_user_dir() {
        let p = default_path();
        assert_eq!(p.file_name().unwrap(), "easyflow.toml");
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
            assert_eq!(p, PathBuf::from(home).join(".config").join("easyflow.toml"));
        }
    }

    #[test]
    fn defaults_peer_check_off_and_force_on() {
        let c = Config::parse("[edges]\nleft = 1\n").unwrap();
        assert!(!c.peer_check, "在线检查默认关闭：不开端口、不发包");
        assert!(!c.clipboard_sync, "剪切板同步默认关闭");
        assert!(c.force_switch && !c.reverse_scroll);
        assert_eq!(c.self_channel, None);
        assert_eq!(c.force_hold, Duration::from_millis(0));
    }

    #[test]
    fn parses_new_keys() {
        let c = Config::parse(
            "self_channel = 2\npeer_check = true\nforce_switch = false\nforce_hold_ms = 5000\n[edges]\nleft = 1\n",
        )
        .unwrap();
        assert_eq!(c.self_channel, Some(2));
        assert!(c.peer_check && !c.force_switch);
        assert_eq!(c.force_hold, Duration::from_millis(5000));
    }

    #[test]
    fn parses_peer_group_and_hosts() {
        let c = Config::parse("peer_group = \"office-a\"\npeer_hosts = [\"192.168.1.5\", \"win-pc.local:47653\"]\n").unwrap();
        assert_eq!(c.peer_group, "office-a");
        assert_eq!(c.peer_hosts, vec!["192.168.1.5", "win-pc.local:47653"]);
        assert!(Config::parse("peer_group = office\n").is_err());
        let d = Config::parse("").unwrap();
        assert!(d.peer_group.is_empty() && d.peer_hosts.is_empty());
        assert!(d.clip_relay_ssh.is_empty() && d.clip_relay_token.is_empty());
        assert_eq!(d.clip_relay_port, 47657);
        let r = Config::parse("clip_relay_ssh = \"my-vps\"\nclip_relay_token = \"abc\"\nclip_relay_port = 47657\n").unwrap();
        assert_eq!(r.clip_relay_ssh, "my-vps");
        assert_eq!(r.clip_relay_token, "abc");
    }

    #[test]
    fn edit_line_sets_replaces_and_removes() {
        let base = "# 注释\nself_channel = 1\n[edges]\nright = 2\n";
        // 新增：必须落在 [edges] 之前，否则会被当成 edges 段里的项
        let a = edit_line(base, "peer_check", Some("true"));
        assert!(a.find("peer_check").unwrap() < a.find("[edges]").unwrap());
        let c = Config::parse(&a).unwrap();
        assert!(c.peer_check);
        assert_eq!(c.edges, vec![(Edge::Right, 2)]);
        // 替换：不会重复
        let b = edit_line(&a, "peer_check", Some("false"));
        assert_eq!(b.matches("peer_check").count(), 1);
        assert!(!Config::parse(&b).unwrap().peer_check);
        // 删除：恢复默认，其它内容不动
        let d = edit_line(&a, "peer_check", None);
        assert!(!d.contains("peer_check") && d.contains("# 注释") && d.contains("right = 2"));
        // 没有任何段时放在最后
        assert!(edit_line("self_channel = 1\n", "force_switch", Some("false")).ends_with("force_switch = false\n"));
    }

    #[test]
    fn peer_options_round_trip_through_the_file_format() {
        let hosts = vec![
            "192.168.1.5".to_string(),
            "win-pc.local:47653".to_string(),
            "MacBook Pro".to_string(),
        ];
        let list = hosts.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
        let text = edit_line("[edges]\nright = 2\n", "peer_group", Some("\"我的 办公桌\""));
        let text = edit_line(&text, "peer_hosts", Some(&format!("[{list}]")));
        let c = Config::parse(&text).unwrap();
        assert_eq!(c.peer_group, "我的 办公桌");
        assert_eq!(c.peer_hosts, hosts);
        assert_eq!(c.edges, vec![(Edge::Right, 2)]);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::parse("peer_check = yes\n").is_err());
        assert!(Config::parse("self_channel = 0\n").is_err());
        assert!(Config::parse("self_channel = 10\n").is_err());
    }
}
