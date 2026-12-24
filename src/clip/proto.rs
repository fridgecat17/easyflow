//! 剪切板同步包的编解码和局域网收发。

use super::{Payload, IO_TIMEOUT, KIND_IMAGE, KIND_TEXT, MAGIC, MAGIC_V1, MAX_BYTES};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;


pub(super) fn encode(group: u64, from_ch: u8, payload: &Payload) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&group.to_be_bytes());
    out.push(from_ch);
    match payload {
        Payload::Text(t) => {
            let b = t.as_bytes();
            if b.len() > MAX_BYTES {
                return Err("文字太长".into());
            }
            out.push(KIND_TEXT);
            out.extend_from_slice(&(b.len() as u32).to_be_bytes());
            out.extend_from_slice(b);
        }
        Payload::Image { width, height, rgba } => {
            if rgba.len() > MAX_BYTES {
                return Err("图片太大".into());
            }
            out.push(KIND_IMAGE);
            out.extend_from_slice(&width.to_be_bytes());
            out.extend_from_slice(&height.to_be_bytes());
            out.extend_from_slice(&(rgba.len() as u32).to_be_bytes());
            out.extend_from_slice(rgba);
        }
    }
    Ok(out)
}

fn decode_body(buf: &[u8], kind_at: usize, from_ch: u8) -> Result<(u8, Payload), String> {
    let kind = *buf.get(kind_at).ok_or("包太短")?;
    match kind {
        KIND_TEXT => {
            if buf.len() < kind_at + 1 + 4 {
                return Err("包太短".into());
            }
            let len = u32::from_be_bytes(buf[kind_at + 1..kind_at + 5].try_into().unwrap()) as usize;
            let start = kind_at + 5;
            if len > MAX_BYTES || start + len != buf.len() {
                return Err("文字长度异常".into());
            }
            let s = std::str::from_utf8(&buf[start..start + len]).map_err(|e| e.to_string())?;
            Ok((from_ch, Payload::Text(s.to_string())))
        }
        KIND_IMAGE => {
            if buf.len() < kind_at + 1 + 12 {
                return Err("图片头太短".into());
            }
            let width = u32::from_be_bytes(buf[kind_at + 1..kind_at + 5].try_into().unwrap());
            let height = u32::from_be_bytes(buf[kind_at + 5..kind_at + 9].try_into().unwrap());
            let len = u32::from_be_bytes(buf[kind_at + 9..kind_at + 13].try_into().unwrap()) as usize;
            let start = kind_at + 13;
            let expect = (width as usize).saturating_mul(height as usize).saturating_mul(4);
            if len != expect || len > MAX_BYTES || start + len != buf.len() {
                return Err("图片尺寸与数据不符".into());
            }
            Ok((from_ch, Payload::Image { width, height, rgba: buf[start..start + len].to_vec() }))
        }
        _ => Err(format!("未知类型 {kind}")),
    }
}

pub(super) fn decode(buf: &[u8], expect_group: u64) -> Result<(u8, Payload), String> {
    if buf.len() < 9 + 8 + 1 + 4 {
        return Err("包太短".into());
    }
    let group = u64::from_be_bytes(buf[9..17].try_into().unwrap());
    if group != expect_group {
        return Err("分组不匹配，已忽略".into());
    }
    if &buf[..9] == MAGIC {
        // v2: magic + group + from_ch + kind + ...
        decode_body(buf, 18, buf[17])
    } else if &buf[..9] == MAGIC_V1 {
        // v1: magic + group + kind + ...（无通道号）
        decode_body(buf, 17, 0)
    } else {
        Err("不是 easyflow 剪切板包（两边请升级到同一版本）".into())
    }
}

pub(super) fn send_payload(addr: SocketAddr, group: u64, from_ch: u8, payload: &Payload) -> Result<(), String> {
    send_payload_timeout(addr, group, from_ch, payload, IO_TIMEOUT)
}

pub(super) fn send_payload_timeout(
    addr: SocketAddr,
    group: u64,
    from_ch: u8,
    payload: &Payload,
    timeout: Duration,
) -> Result<(), String> {
    let bytes = encode(group, from_ch, payload)?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    let _ = stream.set_write_timeout(Some(timeout.max(IO_TIMEOUT)));
    stream.write_all(&bytes).map_err(|e| e.to_string())?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

pub(super) fn recv_packet(stream: &mut TcpStream, expect_group: u64) -> Result<(u8, Payload), String> {
    let mut buf = Vec::new();
    stream.take(MAX_BYTES as u64 + 64).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    decode(&buf, expect_group)
}
