//! 设置窗口通过本机控制端口查找设备、拉列表。

use super::{FoundPeer, CTRL_PORT};
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

// ---- 设置窗口客户端 ----

fn ctrl_cmd(cmd: &str) -> Result<String, String> {
    let mut stream = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], CTRL_PORT)),
        Duration::from_secs(1),
    )
    .map_err(|_| "无法连接托盘（请先开启在线检查或同步剪切板）".to_string())?;
    write!(stream, "{cmd}\n").map_err(|e| e.to_string())?;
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
    let parts: Vec<&str> = head.split_whitespace().collect();
    // LIST / HOSTS: OK <n> 后跟 n 行
    if parts.len() == 2 {
        if let Ok(n) = parts[1].parse::<usize>() {
            let mut body = String::new();
            for _ in 0..n {
                let mut line = String::new();
                reader.read_line(&mut line).map_err(|e| e.to_string())?;
                body.push_str(&line);
            }
            return Ok(body);
        }
    }
    Ok(head)
}

pub fn api_discover(secs: u64) -> Result<(), String> {
    let _ = ctrl_cmd(&format!("DISCOVER {secs}"))?;
    Ok(())
}

pub fn api_clear() -> Result<(), String> {
    let _ = ctrl_cmd("CLEAR")?;
    Ok(())
}

pub fn api_status() -> Result<(bool, u64), String> {
    let resp = ctrl_cmd("STATUS")?;
    // "OK discovering 12\n" or stored in rest
    let line = resp.lines().next().unwrap_or(&resp);
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() >= 3 && parts[1] == "discovering" {
        Ok((true, parts[2].parse().unwrap_or(0)))
    } else {
        Ok((false, 0))
    }
}

pub fn api_list() -> Result<Vec<FoundPeer>, String> {
    let body = ctrl_cmd("LIST")?;
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with("OK ") {
            continue;
        }
        let mut p = line.split('\t');
        let ch: u8 = p.next().unwrap_or("0").parse().unwrap_or(0);
        let ip: IpAddr = p.next().ok_or("列表不完整")?.parse().map_err(|e| format!("{e}"))?;
        let host = p.next().filter(|s| !s.is_empty()).map(str::to_string);
        let online = p.next() == Some("1");
        let locked = p.next() == Some("1");
        out.push(FoundPeer { channel: ch, ip, host, online, locked });
    }
    Ok(out)
}

pub fn api_hosts_to_save() -> Result<Vec<String>, String> {
    let body = ctrl_cmd("HOSTS")?;
    Ok(body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("OK "))
        .map(str::to_string)
        .collect())
}
