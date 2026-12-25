//! 历史窗口 / 设置窗口访问托盘进程的本机 API。

use super::{API_PORT, MAX_BYTES};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

// ---- 历史窗口客户端（子进程）----

#[derive(Clone)]
pub struct HistItem {
    pub id: u64,
    pub source: String,
    pub kind: String,
    pub preview: String,
}

/// 设置窗口用来显示中继是否连上、对面通道是否在房间里
#[derive(Clone, Debug, Default)]
pub struct RelayStatus {
    pub configured: bool,
    pub connected: bool,
    pub self_ch: u8,
    pub channels: Vec<u8>,
    pub locked: Vec<u8>,
}

fn api_line(cmd: &str) -> Result<String, String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(1))
        .map_err(|_| "连不上托盘（请确认托盘 / 菜单栏在运行）".to_string())?;
    stream.write_all(cmd.as_bytes()).map_err(|e| e.to_string())?;
    if !cmd.ends_with('\n') {
        stream.write_all(b"\n").map_err(|e| e.to_string())?;
    }
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).map_err(|e| e.to_string())?;
    let head = head.trim_end().to_string();
    if let Some(e) = head.strip_prefix("ERR ") {
        return Err(e.to_string());
    }
    if !head.starts_with("OK") {
        return Err(head);
    }
    Ok(head)
}

/// 托盘是否已暂停贴边切换
pub fn api_paused() -> Result<bool, String> {
    let head = api_line("PAUSED")?;
    Ok(head.split_whitespace().nth(1) == Some("1"))
}

/// 设置暂停 / 继续。立即生效，不用点保存。
pub fn api_set_paused(on: bool) -> Result<(), String> {
    let _ = api_line(if on { "PAUSE 1" } else { "PAUSE 0" })?;
    Ok(())
}

/// 向托盘进程要中继状态。
pub fn api_relay() -> Result<RelayStatus, String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(1))
        .map_err(|_| "连不上剪切板服务（请确认托盘 / 菜单栏在运行）".to_string())?;
    stream.write_all(b"RELAY\n").map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).map_err(|e| e.to_string())?;
    let head = head.trim_end();
    if head != "OK" {
        return Err(head.strip_prefix("ERR ").unwrap_or(head).to_string());
    }
    let mut st = RelayStatus::default();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Some(v) = line.strip_prefix("configured ") {
            st.configured = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("connected ") {
            st.connected = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("self ") {
            st.self_ch = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("channels") {
            for part in v.trim().split(',') {
                if let Ok(n) = part.trim().parse::<u8>() {
                    if n != 0 && !st.channels.contains(&n) {
                        st.channels.push(n);
                    }
                }
            }
        } else if let Some(v) = line.strip_prefix("locked") {
            for part in v.trim().split(',') {
                if let Ok(n) = part.trim().parse::<u8>() {
                    if n != 0 && !st.locked.contains(&n) {
                        st.locked.push(n);
                    }
                }
            }
        }
    }
    Ok(st)
}

/// 向正在运行的托盘进程要历史列表
pub fn api_list() -> Result<Vec<HistItem>, String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(1))
        .map_err(|_| "连不上历史服务（请确认托盘 / 菜单栏在运行）".to_string())?;
    stream.write_all(b"LIST\n").map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).map_err(|e| e.to_string())?;
    let head = head.trim_end();
    let n: usize = head
        .strip_prefix("OK ")
        .ok_or_else(|| format!("历史服务异常：{head}"))?
        .parse()
        .map_err(|e| format!("{e}"))?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        let parts: Vec<&str> = line.trim_end().splitn(4, '\t').collect();
        if parts.len() != 4 {
            continue;
        }
        out.push(HistItem {
            id: parts[0].parse().unwrap_or(0),
            source: parts[1].to_string(),
            kind: parts[2].to_string(),
            preview: parts[3].to_string(),
        });
    }
    Ok(out)
}

pub fn api_paste(id: u64) -> Result<(), String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(1))
        .map_err(|_| "无法连接剪切板历史".to_string())?;
    write!(stream, "PASTE {id}\n").map_err(|e| e.to_string())?;
    let mut resp = String::new();
    BufReader::new(stream).read_line(&mut resp).map_err(|e| e.to_string())?;
    let resp = resp.trim_end();
    if resp == "OK" {
        Ok(())
    } else {
        Err(resp.strip_prefix("ERR ").unwrap_or(resp).to_string())
    }
}

/// 拉取完整文字（或图片尺寸说明），供历史窗口悬停显示
pub fn api_text(id: u64) -> Result<String, String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(2))
        .map_err(|_| "无法连接剪切板历史".to_string())?;
    write!(stream, "TEXT {id}\n").map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).map_err(|e| e.to_string())?;
    let head = head.trim_end();
    if let Some(rest) = head.strip_prefix("OK ") {
        let n: usize = rest.parse().map_err(|e| format!("{e}"))?;
        if n > MAX_BYTES {
            return Err("内容过大".into());
        }
        let mut buf = vec![0u8; n];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        String::from_utf8(buf).map_err(|e| e.to_string())
    } else {
        Err(head.strip_prefix("ERR ").unwrap_or(head).to_string())
    }
}

/// 拉取图片缩略图：(宽, 高, RGBA)
pub fn api_thumb(id: u64) -> Result<(u32, u32, Vec<u8>), String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(2))
        .map_err(|_| "无法连接剪切板历史".to_string())?;
    write!(stream, "THUMB {id}\n").map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).map_err(|e| e.to_string())?;
    let head = head.trim_end();
    if let Some(rest) = head.strip_prefix("OK ") {
        let mut parts = rest.split_whitespace();
        let w: u32 = parts.next().ok_or("缩略图头不完整")?.parse().map_err(|e| format!("{e}"))?;
        let h: u32 = parts.next().ok_or("缩略图头不完整")?.parse().map_err(|e| format!("{e}"))?;
        let n: usize = parts.next().ok_or("缩略图头不完整")?.parse().map_err(|e| format!("{e}"))?;
        if n > MAX_BYTES || n != (w as usize).saturating_mul(h as usize).saturating_mul(4) {
            return Err("缩略图尺寸异常".into());
        }
        let mut rgba = vec![0u8; n];
        reader.read_exact(&mut rgba).map_err(|e| e.to_string())?;
        Ok((w, h, rgba))
    } else {
        Err(head.strip_prefix("ERR ").unwrap_or(head).to_string())
    }
}

/// 拉取预览原图（最长边不超过 2048）：(宽, 高, RGBA)
pub fn api_image(id: u64) -> Result<(u32, u32, Vec<u8>), String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_secs(5))
        .map_err(|_| "无法连接剪切板历史".to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));
    write!(stream, "IMAGE {id}\n").map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).map_err(|e| e.to_string())?;
    let head = head.trim_end();
    if let Some(rest) = head.strip_prefix("OK ") {
        let mut parts = rest.split_whitespace();
        let w: u32 = parts.next().ok_or("预览图头不完整")?.parse().map_err(|e| format!("{e}"))?;
        let h: u32 = parts.next().ok_or("预览图头不完整")?.parse().map_err(|e| format!("{e}"))?;
        let n: usize = parts.next().ok_or("预览图头不完整")?.parse().map_err(|e| format!("{e}"))?;
        if n > MAX_BYTES || n != (w as usize).saturating_mul(h as usize).saturating_mul(4) {
            return Err("预览图尺寸异常".into());
        }
        let mut rgba = vec![0u8; n];
        reader.read_exact(&mut rgba).map_err(|e| e.to_string())?;
        Ok((w, h, rgba))
    } else {
        Err(head.strip_prefix("ERR ").unwrap_or(head).to_string())
    }
}
