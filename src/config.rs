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
    /// 对方电脑的地址（IP 或主机名，可带 :端口）。非空时心跳只发给它们，不再广播
    pub peer_hosts: Vec<String>,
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

/// 按顺序查找并解析配置文件：显式路径，或 程序旁边 / ~/.config
pub fn load(explicit: Option<PathBuf>) -> Result<Config, String> {
    let candidates = candidates(explicit);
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

fn candidates(explicit: Option<PathBuf>) -> Vec<PathBuf> {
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
    candidates
}

/// 把向导的结果写成配置文件（放在程序旁边，旧文件备份为 .bak）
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
    }
    text.push_str("[edges]\n");
    for (e, ch) in edges {
        text.push_str(&format!("{} = {ch}\n", e.name()));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // 放在 macOS 的 .app 包里时不能往包内写（会破坏签名），改放 ~/.config
    let path = if exe.to_string_lossy().contains(".app/Contents/") {
        let home = std::env::var("HOME").map_err(|e| e.to_string())?;
        let dir = PathBuf::from(home).join(".config");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        dir.join("easyflow.toml")
    } else {
        exe.with_file_name("easyflow.toml")
    };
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

/// 修改现有配置文件里的某个开关（其余内容原样保留）
#[cfg(any(windows, target_os = "macos"))]
pub fn set_flag(key: &str, on: bool) -> Result<(), String> {
    let path = candidates(None)
        .into_iter()
        .find(|p| p.exists())
        .ok_or("找不到配置文件，请先完成设置")?;
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|l| l.split('=').next().map(str::trim) != Some(key))
        .collect();
    // 顶层配置项必须写在任何 [段] 之前：插到第一个 [ 之前，没有段就放最后
    let at = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
    let line = format!("{key} = {on}");
    lines.insert(at, &line);
    std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_peer_check_off_and_force_on() {
        let c = Config::parse("[edges]\nleft = 1\n").unwrap();
        assert!(!c.peer_check, "在线检查默认关闭：不开端口、不发包");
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
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::parse("peer_check = yes\n").is_err());
        assert!(Config::parse("self_channel = 0\n").is_err());
        assert!(Config::parse("self_channel = 10\n").is_err());
    }
}
