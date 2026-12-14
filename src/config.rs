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
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut cfg = Config {
            edges: Vec::new(),
            dwell: Duration::from_millis(250),
            cooldown: Duration::from_millis(1000),
            margin: 2,
            only: Vec::new(),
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
                    _ => return Err(format!("第 {ln} 行：未知配置项 `{k}`")),
                }
            }
        }
        Ok(cfg)
    }
}

/// 按顺序查找并解析配置文件：显式路径，或 程序旁边 / ~/.config
pub fn load(explicit: Option<PathBuf>) -> Result<Config, String> {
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

/// 把向导的结果写成配置文件（放在程序旁边，旧文件备份为 .bak）
pub fn save(me: u8, edges: &[(Edge, u8)]) -> Result<PathBuf, String> {
    let mut text = format!("# 由 easyflow setup 生成。这台电脑 = 通道 {me}\n[edges]\n");
    for (e, ch) in edges {
        text.push_str(&format!("{} = {ch}\n", e.name()));
    }
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("easyflow.toml");
    if path.exists() {
        let _ = std::fs::rename(&path, path.with_extension("toml.bak"));
    }
    std::fs::write(&path, &text).map_err(|e| e.to_string())?;
    Ok(path)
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
