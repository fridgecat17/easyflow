//! 本机剪切板历史 + 可选的局域网同步（文字 / 图片）。
//!
//! - 托盘运行期间始终记录本机复制（约 40 条，重启清空）；历史窗口走本机 [`API_PORT`]
//! - 开启 `clipboard_sync` 后才监听 / 发送局域网同步（端口 [`PORT`]）；可另配 SSH 中转

mod api;
mod local;
mod proto;
mod relay;

pub use api::{api_image, api_list, api_paste, api_paused, api_relay, api_set_paused, api_text, api_thumb, HistItem, RelayStatus};

use relay::RelayLink;
use crate::peers;
use local::{downscale_rgba, fingerprint, preview_text, read_local, write_local};
use proto::{decode, encode, recv_packet, send_payload, send_payload_timeout};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 剪切板同步 TCP（局域网，仅开启同步时占用）
pub const PORT: u16 = 47654;
/// 历史窗口本机 API（只绑 127.0.0.1）
pub const API_PORT: u16 = 47655;

/// 托盘 / 菜单栏是否暂停贴边切换。设置窗口通过本机 API 读写。
static PAUSED: AtomicBool = AtomicBool::new(false);

pub fn paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

pub fn set_paused(on: bool) {
    PAUSED.store(on, Ordering::Relaxed);
}

pub(super) const MAGIC: &[u8; 9] = b"EASYCLIP2";
/// 旧版协议（无通道号）；接收时仍识别，避免一边升级后同步全断
pub(super) const MAGIC_V1: &[u8; 9] = b"EASYCLIP1";
pub(super) const KIND_TEXT: u8 = 1;
pub(super) const KIND_IMAGE: u8 = 2;
pub(super) const MAX_BYTES: usize = 8 * 1024 * 1024;
const HIST_MAX: usize = 40;
pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_secs(1);

pub struct ClipHub {
    group: AtomicU64,
    /// 这台电脑自己的通道号（发给对面时带上，历史里显示“通道 N”）
    self_ch: AtomicU8,
    stopped: AtomicBool,
    /// 局域网接收线程的停止开关；None = 当前没在同步
    lan_stop: Mutex<Option<Arc<AtomicBool>>>,
    /// SSH 中转；None = 未配置或未开启同步
    relay: Mutex<Option<Arc<RelayLink>>>,
    /// 当前中转配置指纹，避免反复重连
    relay_key: Mutex<String>,
    history: Mutex<History>,
    /// 上次已经记入历史的内容指纹，避免重复
    last_fp: AtomicU64,
    /// 刚由我们写入系统剪切板的内容：本地轮询时跳过一次，避免把“对面同步来的”再标成本机
    ignore_fp: AtomicU64,
}

struct History {
    next_id: u64,
    entries: VecDeque<Entry>,
}

struct Entry {
    id: u64,
    /// 0 = 本机；1..=9 = 来自该通道
    from_ch: u8,
    payload: Payload,
}

#[derive(Clone)]
pub(super) enum Payload {
    Text(String),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

impl ClipHub {
    /// 开始本机历史（API + 轮询）。局域网同步需再调 [`Self::set_lan_sync`]。
    pub fn start() -> Option<Arc<ClipHub>> {
        let api = TcpListener::bind(("127.0.0.1", API_PORT)).ok()?;
        let hub = Arc::new(ClipHub {
            group: AtomicU64::new(peers::group_hash("")),
            self_ch: AtomicU8::new(0),
            stopped: AtomicBool::new(false),
            lan_stop: Mutex::new(None),
            relay: Mutex::new(None),
            relay_key: Mutex::new(String::new()),
            history: Mutex::new(History { next_id: 1, entries: VecDeque::new() }),
            last_fp: AtomicU64::new(0),
            ignore_fp: AtomicU64::new(0),
        });
        let b = hub.clone();
        std::thread::spawn(move || b.serve_api(api));
        let c = hub.clone();
        std::thread::spawn(move || c.poll_local());
        Some(hub)
    }

    pub fn stop(self: &Arc<Self>) {
        self.stopped.store(true, Ordering::Relaxed);
        self.set_lan_sync(false);
        self.stop_relay();
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], API_PORT)), Duration::from_millis(200));
    }

    pub fn set_group(&self, group: &str) {
        self.group.store(peers::group_hash(group), Ordering::Relaxed);
    }

    pub fn set_self(&self, ch: u8) {
        self.self_ch.store(ch, Ordering::Relaxed);
    }

    /// 打开 / 关闭局域网接收。关闭后释放 [`PORT`]，不再对外监听。
    pub fn set_lan_sync(self: &Arc<Self>, on: bool) {
        let mut slot = self.lan_stop.lock().unwrap();
        if on {
            if slot.is_some() {
                return;
            }
            let Ok(listener) = TcpListener::bind(("0.0.0.0", PORT)) else {
                eprintln!("无法监听剪切板端口 {PORT}，局域网同步接收不可用");
                return;
            };
            let stop = Arc::new(AtomicBool::new(false));
            *slot = Some(stop.clone());
            drop(slot);
            let hub = Arc::clone(self);
            std::thread::spawn(move || hub.serve_lan(listener, stop));
        } else if let Some(stop) = slot.take() {
            stop.store(true, Ordering::Relaxed);
            drop(slot);
            let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], PORT)), Duration::from_millis(200));
        }
    }

    fn stop_relay(&self) {
        if let Some(r) = self.relay.lock().unwrap().take() {
            r.stop();
        }
        self.relay_key.lock().unwrap().clear();
    }

    /// 开启 / 关闭 SSH 中转。ssh 或 token 为空则关闭。
    pub fn set_relay(self: &Arc<Self>, on: bool, ssh: &str, token: &str, port: u16) {
        let ssh = ssh.trim();
        let token = token.trim();
        if !on || ssh.is_empty() || token.is_empty() {
            self.stop_relay();
            return;
        }
        let key = format!(
            "{ssh}|{token}|{port}|{}|{:016x}",
            self.self_ch.load(Ordering::Relaxed),
            self.group.load(Ordering::Relaxed)
        );
        {
            let cur = self.relay_key.lock().unwrap();
            if *cur == key && self.relay.lock().unwrap().is_some() {
                return;
            }
        }
        self.stop_relay();
        let group = {
            // group_hash 存在 AtomicU64；中转房间用配置原文更直观，这里用十六进制分组哈希
            format!("{:016x}", self.group.load(Ordering::Relaxed))
        };
        let ch = self.self_ch.load(Ordering::Relaxed);
        let hub = Arc::clone(self);
        let link = RelayLink::start(
            ssh.to_string(),
            token.to_string(),
            port,
            group,
            ch,
            Arc::new(move |packet| hub.ingest_packet(&packet)),
        );
        *self.relay.lock().unwrap() = Some(link);
        *self.relay_key.lock().unwrap() = key;
    }

    fn ingest_packet(&self, packet: &[u8]) {
        match decode(packet, self.group.load(Ordering::Relaxed)) {
            Ok((from_ch, payload)) => {
                if let Err(e) = self.apply_remote(from_ch, &payload) {
                    eprintln!("写入剪切板失败: {e}");
                }
            }
            Err(e) => eprintln!("接收中转剪切板失败: {e}"),
        }
    }

    /// 先尝试局域网直连；全部失败且中转可用时改走中转。
    pub fn push_clipboard_now(&self, ips: &[IpAddr], group: &str, from_ch: u8) {
        let Ok(Some(payload)) = read_local() else { return };
        let g = peers::group_hash(group);
        let relay_on = self.relay.lock().unwrap().is_some();
        let lan_timeout = if relay_on { Duration::from_millis(700) } else { IO_TIMEOUT };
        let mut lan_ok = false;
        for ip in ips {
            let addr = SocketAddr::new(*ip, PORT);
            match send_payload_timeout(addr, g, from_ch, &payload, lan_timeout) {
                Ok(()) => lan_ok = true,
                Err(e) => eprintln!("发送剪切板到 {addr} 失败: {e}"),
            }
        }
        if lan_ok {
            return;
        }
        let Ok(packet) = encode(g, from_ch, &payload) else { return };
        let relay = self.relay.lock().unwrap().clone();
        if let Some(r) = relay {
            if let Err(e) = r.send_clip(&packet) {
                eprintln!("经中转发送剪切板失败: {e}");
            }
        } else if ips.is_empty() {
            eprintln!("剪切板同步：还不知道对方地址，且未配置中转");
        }
    }

    fn serve_lan(&self, listener: TcpListener, stop: Arc<AtomicBool>) {
        while !self.stopped.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else { continue };
            if self.stopped.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                break;
            }
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            match recv_packet(&mut stream, self.group.load(Ordering::Relaxed)) {
                Ok((from_ch, payload)) => {
                    if let Err(e) = self.apply_remote(from_ch, &payload) {
                        eprintln!("写入剪切板失败: {e}");
                    }
                }
                Err(e) => eprintln!("接收剪切板失败: {e}"),
            }
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn serve_api(&self, listener: TcpListener) {
        while !self.stopped.load(Ordering::Relaxed) {
            let Ok((stream, _)) = listener.accept() else { continue };
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            if let Err(e) = self.handle_api(stream) {
                eprintln!("剪切板历史 API: {e}");
            }
        }
    }

    fn handle_api(&self, mut stream: TcpStream) -> Result<(), String> {
        let mut line = String::new();
        BufReader::new(stream.try_clone().map_err(|e| e.to_string())?).read_line(&mut line).map_err(|e| e.to_string())?;
        let cmd = line.trim_end();
        if cmd == "LIST" {
            let lines = self.list_lines();
            let mut out = format!("OK {}\n", lines.len());
            for l in lines {
                out.push_str(&l);
                out.push('\n');
            }
            stream.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        } else if let Some(id) = cmd.strip_prefix("PASTE ") {
            let id: u64 = id.trim().parse().map_err(|_| "PASTE 需要数字 id".to_string())?;
            match self.paste_id(id) {
                Ok(()) => stream.write_all(b"OK\n").map_err(|e| e.to_string())?,
                Err(e) => {
                    let msg = format!("ERR {e}\n");
                    stream.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
                }
            }
        } else if let Some(id) = cmd.strip_prefix("THUMB ") {
            // 历史窗口要缩略图：先一行头，再跟 RGBA 原始像素
            let id: u64 = id.trim().parse().map_err(|_| "THUMB 需要数字 id".to_string())?;
            match self.thumb_id(id) {
                Ok((w, h, rgba)) => {
                    let head = format!("OK {w} {h} {}\n", rgba.len());
                    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
                    stream.write_all(&rgba).map_err(|e| e.to_string())?;
                }
                Err(e) => {
                    let msg = format!("ERR {e}\n");
                    stream.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
                }
            }
        } else if let Some(id) = cmd.strip_prefix("IMAGE ") {
            // 预览放大：原图（或最长边限制后的预览图），格式同 THUMB
            let id: u64 = id.trim().parse().map_err(|_| "IMAGE 需要数字 id".to_string())?;
            match self.image_id(id) {
                Ok((w, h, rgba)) => {
                    let head = format!("OK {w} {h} {}\n", rgba.len());
                    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
                    stream.write_all(&rgba).map_err(|e| e.to_string())?;
                }
                Err(e) => {
                    let msg = format!("ERR {e}\n");
                    stream.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
                }
            }
        } else if let Some(id) = cmd.strip_prefix("TEXT ") {
            // 悬停看全文：OK <字节数>\n 再跟 UTF-8
            let id: u64 = id.trim().parse().map_err(|_| "TEXT 需要数字 id".to_string())?;
            match self.text_id(id) {
                Ok(text) => {
                    let bytes = text.as_bytes();
                    let head = format!("OK {}\n", bytes.len());
                    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
                    stream.write_all(bytes).map_err(|e| e.to_string())?;
                }
                Err(e) => {
                    let msg = format!("ERR {e}\n");
                    stream.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
                }
            }
        } else if cmd == "RELAY" {
            stream.write_all(self.relay_status_text().as_bytes()).map_err(|e| e.to_string())?;
        } else if cmd == "PAUSED" {
            let n = if paused() { 1 } else { 0 };
            stream.write_all(format!("OK {n}\n").as_bytes()).map_err(|e| e.to_string())?;
        } else if let Some(v) = cmd.strip_prefix("PAUSE ") {
            match v.trim() {
                "0" => set_paused(false),
                "1" => set_paused(true),
                _ => {
                    stream.write_all(b"ERR PAUSE needs 0 or 1\n").map_err(|e| e.to_string())?;
                    let _ = stream.shutdown(Shutdown::Both);
                    return Ok(());
                }
            }
            stream.write_all(b"OK\n").map_err(|e| e.to_string())?;
        } else {
            stream.write_all(b"ERR unknown\n").map_err(|e| e.to_string())?;
        }
        let _ = stream.shutdown(Shutdown::Both);
        Ok(())
    }

    fn relay_status_text(&self) -> String {
        let self_ch = self.self_ch.load(Ordering::Relaxed);
        let relay = self.relay.lock().unwrap().clone();
        match relay {
            None => format!("OK\nconfigured 0\nconnected 0\nself {self_ch}\nchannels\n"),
            Some(r) => {
                let chans: Vec<String> = r.channels().into_iter().map(|c| c.to_string()).collect();
                format!(
                    "OK\nconfigured 1\nconnected {}\nself {self_ch}\nchannels {}\n",
                    if r.connected() { 1 } else { 0 },
                    chans.join(",")
                )
            }
        }
    }

    fn list_lines(&self) -> Vec<String> {
        let h = self.history.lock().unwrap();
        h.entries
            .iter()
            .rev()
            .map(|e| {
                let src = match e.from_ch {
                    0 => "本机".to_string(),
                    255 => "对面".to_string(),
                    n => format!("通道 {n}"),
                };
                let (kind, preview) = match &e.payload {
                    Payload::Text(t) => ("文字", preview_text(t)),
                    Payload::Image { width, height, .. } => ("图片", format!("{width}×{height}")),
                };
                // 用 TAB 分隔；预览里的换行 / TAB 换成空格，方便一行解析
                format!("{}\t{src}\t{kind}\t{preview}", e.id)
            })
            .collect()
    }

    fn paste_id(&self, id: u64) -> Result<(), String> {
        let payload = {
            let h = self.history.lock().unwrap();
            h.entries.iter().find(|e| e.id == id).map(|e| e.payload.clone()).ok_or("找不到这条记录")?
        };
        write_local(&payload)?;
        self.ignore_fp.store(fingerprint(&payload), Ordering::Relaxed);
        self.last_fp.store(fingerprint(&payload), Ordering::Relaxed);
        Ok(())
    }

    /// 生成最长边约 120px 的 RGBA 缩略图，供历史窗口显示
    fn thumb_id(&self, id: u64) -> Result<(u32, u32, Vec<u8>), String> {
        let h = self.history.lock().unwrap();
        let e = h.entries.iter().find(|e| e.id == id).ok_or("找不到这条记录")?;
        match &e.payload {
            Payload::Image { width, height, rgba } => Ok(downscale_rgba(*width, *height, rgba, 120)),
            Payload::Text(_) => Err("不是图片".into()),
        }
    }

    /// 预览用图：尽量给原图；超长边超过 2048 时缩小，避免纹理过大
    fn image_id(&self, id: u64) -> Result<(u32, u32, Vec<u8>), String> {
        let h = self.history.lock().unwrap();
        let e = h.entries.iter().find(|e| e.id == id).ok_or("找不到这条记录")?;
        match &e.payload {
            Payload::Image { width, height, rgba } => Ok(downscale_rgba(*width, *height, rgba, 2048)),
            Payload::Text(_) => Err("不是图片".into()),
        }
    }

    fn text_id(&self, id: u64) -> Result<String, String> {
        let h = self.history.lock().unwrap();
        let e = h.entries.iter().find(|e| e.id == id).ok_or("找不到这条记录")?;
        match &e.payload {
            Payload::Text(t) => Ok(t.clone()),
            Payload::Image { width, height, .. } => Ok(format!("图片 {width}×{height}")),
        }
    }

    fn apply_remote(&self, from_ch: u8, payload: &Payload) -> Result<(), String> {
        write_local(payload)?;
        let fp = fingerprint(payload);
        self.ignore_fp.store(fp, Ordering::Relaxed);
        self.last_fp.store(fp, Ordering::Relaxed);
        // 历史里 0=本机；对面没带通道号时记 255，显示为「对面」
        let tag = if (1..=9).contains(&from_ch) { from_ch } else { 255 };
        self.push_history(tag, payload.clone());
        Ok(())
    }

    fn push_history(&self, from_ch: u8, payload: Payload) {
        let fp = fingerprint(&payload);
        let mut h = self.history.lock().unwrap();
        // 按内容去重：已有相同内容则删掉旧的，再插到最新
        h.entries.retain(|e| fingerprint(&e.payload) != fp);
        let id = h.next_id;
        h.next_id = h.next_id.wrapping_add(1).max(1);
        h.entries.push_back(Entry { id, from_ch, payload });
        while h.entries.len() > HIST_MAX {
            h.entries.pop_front();
        }
    }

    fn poll_local(&self) {
        while !self.stopped.load(Ordering::Relaxed) {
            std::thread::sleep(POLL);
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            let Ok(Some(payload)) = read_local() else { continue };
            let fp = fingerprint(&payload);
            if fp == self.ignore_fp.swap(0, Ordering::Relaxed) {
                self.last_fp.store(fp, Ordering::Relaxed);
                continue;
            }
            if fp == self.last_fp.load(Ordering::Relaxed) {
                continue;
            }
            self.last_fp.store(fp, Ordering::Relaxed);
            self.push_history(0, payload);
        }
    }
}

/// 读取本机剪切板并推到对方；`from_ch` 是自己的通道号（0 = 未知，对面会显示成通道 1 兜底？发 0 时对面当未知）
/// 对面协议里 from_ch=0 表示“未标明”，历史里显示「对面」。
pub fn push_to(ip: IpAddr, group: &str, from_ch: u8) {
    match read_local() {
        Ok(Some(payload)) => {
            let addr = SocketAddr::new(ip, PORT);
            if let Err(e) = send_payload(addr, peers::group_hash(group), from_ch, &payload) {
                eprintln!("发送剪切板到 {addr} 失败: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("读取本机剪切板失败: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_text_and_image_with_channel() {
        let g = peers::group_hash("desk");
        let text = encode(g, 2, &Payload::Text("你好 clipboard".into())).unwrap();
        let (ch, p) = decode(&text, g).unwrap();
        assert_eq!(ch, 2);
        match p {
            Payload::Text(s) => assert_eq!(s, "你好 clipboard"),
            _ => panic!("expected text"),
        }
        assert!(decode(&text, peers::group_hash("other")).is_err());

        // 旧版 EASYCLIP1 仍能收（无通道号 → 0）
        let mut v1 = MAGIC_V1.to_vec();
        v1.extend_from_slice(&g.to_be_bytes());
        v1.push(KIND_TEXT);
        let body = "old".as_bytes();
        v1.extend_from_slice(&(body.len() as u32).to_be_bytes());
        v1.extend_from_slice(body);
        let (ch, p) = decode(&v1, g).unwrap();
        assert_eq!(ch, 0);
        match p {
            Payload::Text(s) => assert_eq!(s, "old"),
            _ => panic!("expected text"),
        }

        let rgba = vec![1u8, 2, 3, 255, 4, 5, 6, 255];
        let img = encode(g, 1, &Payload::Image { width: 2, height: 1, rgba }).unwrap();
        let (ch, p) = decode(&img, g).unwrap();
        assert_eq!(ch, 1);
        match p {
            Payload::Image { width, height, rgba } => {
                assert_eq!((width, height), (2, 1));
                assert_eq!(rgba, vec![1, 2, 3, 255, 4, 5, 6, 255]);
            }
            _ => panic!("expected image"),
        }
    }

    #[test]
    fn history_dedup_and_cap() {
        let hub = ClipHub {
            group: AtomicU64::new(0),
            self_ch: AtomicU8::new(1),
            stopped: AtomicBool::new(false),
            lan_stop: Mutex::new(None),
            relay: Mutex::new(None),
            relay_key: Mutex::new(String::new()),
            history: Mutex::new(History { next_id: 1, entries: VecDeque::new() }),
            last_fp: AtomicU64::new(0),
            ignore_fp: AtomicU64::new(0),
        };
        hub.push_history(0, Payload::Text("a".into()));
        hub.push_history(0, Payload::Text("a".into())); // 同内容去重
        assert_eq!(hub.history.lock().unwrap().entries.len(), 1);
        hub.push_history(2, Payload::Text("a".into())); // 同内容换来源：仍一条，来源更新
        {
            let h = hub.history.lock().unwrap();
            assert_eq!(h.entries.len(), 1);
            assert_eq!(h.entries.back().unwrap().from_ch, 2);
        }
        hub.push_history(0, Payload::Text("b".into()));
        hub.push_history(0, Payload::Text("a".into())); // a 再出现：提到最新，仍不重复
        {
            let h = hub.history.lock().unwrap();
            assert_eq!(h.entries.len(), 2);
            assert_eq!(h.entries.back().unwrap().from_ch, 0);
            match &h.entries.back().unwrap().payload {
                Payload::Text(t) => assert_eq!(t, "a"),
                _ => panic!("expected text"),
            }
        }
        for i in 0..50 {
            hub.push_history(0, Payload::Text(format!("x{i}")));
        }
        assert_eq!(hub.history.lock().unwrap().entries.len(), HIST_MAX);
    }

    #[test]
    fn rejects_truncated_or_oversized() {
        let g = 0u64;
        assert!(decode(b"short", g).is_err());
    }

    #[test]
    fn downscale_keeps_aspect() {
        let rgba = vec![255u8; 40 * 20 * 4];
        let (w, h, out) = downscale_rgba(40, 20, &rgba, 10);
        assert_eq!((w, h), (10, 5));
        assert_eq!(out.len(), 10 * 5 * 4);
    }
}
