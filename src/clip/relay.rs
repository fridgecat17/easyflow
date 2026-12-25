//! 经 SSH 本地转发连接本机中转：局域网直连失败时同步剪切板。

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

const MAGIC: &str = "EASYRELAY1";
const KIND_CLIP: u8 = 1;
const KIND_PING: u8 = 2;
const KIND_PRESENCE: u8 = 3;
const MAX_FRAME: usize = 8 * 1024 * 1024 + 64;
const PING_INTERVAL: Duration = Duration::from_secs(30);
const LOCK_POLL_INTERVAL: Duration = Duration::from_secs(2);
const FLAG_LOCKED: u8 = 0x01;

pub struct RelayLink {
    stop: AtomicBool,
    ssh: Mutex<Option<Child>>,
    stream: Mutex<Option<TcpStream>>,
    /// 握手成功且读循环还在
    connected: AtomicBool,
    /// 当前房间里的通道号（含本机）
    channels: Mutex<Vec<u8>>,
    /// 当前房间里处于锁屏状态的通道号
    locked_channels: Mutex<Vec<u8>>,
    /// 上次已经写过的中转失败原因；相同原因不重复写
    fail_logged: Mutex<Option<String>>,
}

impl RelayLink {
    pub fn start(
        ssh_host: String,
        token: String,
        port: u16,
        group: String,
        channel: u8,
        on_clip: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    ) -> Arc<Self> {
        let link = Arc::new(Self {
            stop: AtomicBool::new(false),
            ssh: Mutex::new(None),
            stream: Mutex::new(None),
            connected: AtomicBool::new(false),
            channels: Mutex::new(Vec::new()),
            locked_channels: Mutex::new(Vec::new()),
            fail_logged: Mutex::new(None),
        });
        let c = link.clone();
        thread::spawn(move || c.run(ssh_host, token, port, group, channel, on_clip));
        link
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.mark_down();
        if let Some(mut child) = self.ssh.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn channels(&self) -> Vec<u8> {
        self.channels.lock().unwrap().clone()
    }

    pub fn locked_channels(&self) -> Vec<u8> {
        self.locked_channels.lock().unwrap().clone()
    }

    fn mark_down(&self) {
        self.connected.store(false, Ordering::Relaxed);
        self.channels.lock().unwrap().clear();
        self.locked_channels.lock().unwrap().clear();
        if let Some(s) = self.stream.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    pub fn send_clip(&self, packet: &[u8]) -> Result<(), String> {
        let mut slot = self.stream.lock().unwrap();
        let Some(stream) = slot.as_mut() else {
            return Err("中转未连接".into());
        };
        write_frame(stream, KIND_CLIP, packet)
    }

    fn run(
        &self,
        ssh_host: String,
        token: String,
        port: u16,
        group: String,
        channel: u8,
        on_clip: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    ) {
        while !self.stop.load(Ordering::Relaxed) {
            if let Err(e) = self.session(&ssh_host, &token, port, &group, channel, &on_clip) {
                if !self.stop.load(Ordering::Relaxed) {
                    self.note_session_fail(&e);
                }
            }
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_secs(3));
        }
    }

    fn session(
        &self,
        ssh_host: &str,
        token: &str,
        port: u16,
        group: &str,
        channel: u8,
        on_clip: &Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    ) -> Result<(), String> {
        self.ensure_ssh(ssh_host, port)?;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(90)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
        handshake(&mut stream, token, group, channel)?;
        let reader = stream.try_clone().map_err(|e| e.to_string())?;
        *self.stream.lock().unwrap() = Some(stream);
        self.connected.store(true, Ordering::Relaxed);
        self.note_session_ok();
        self.channels.lock().unwrap().clear();
        self.locked_channels.lock().unwrap().clear();

        // 连接建立后立刻上报一次当前锁屏状态
        let initial_locked = crate::platform::is_locked();
        if let Some(s) = self.stream.lock().unwrap().as_mut() {
            let _ = write_frame(s, KIND_PING, &[if initial_locked { FLAG_LOCKED } else { 0 }]);
        }

        let mut reader = reader;
        let result = thread::scope(|s| {
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            s.spawn(move || {
                let mut last_locked = initial_locked;
                let mut last_ping = std::time::Instant::now();
                loop {
                    match stop_rx.recv_timeout(LOCK_POLL_INTERVAL) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if self.stop.load(Ordering::Relaxed) {
                                break;
                            }
                            let locked = crate::platform::is_locked();
                            if locked == last_locked && last_ping.elapsed() < PING_INTERVAL {
                                continue;
                            }
                            let payload = [if locked { FLAG_LOCKED } else { 0 }];
                            let res = match self.stream.lock().unwrap().as_mut() {
                                Some(stream) => write_frame(stream, KIND_PING, &payload),
                                None => break,
                            };
                            if res.is_err() {
                                self.mark_down();
                                break;
                            }
                            last_locked = locked;
                            last_ping = std::time::Instant::now();
                        }
                    }
                }
            });
            let r = loop {
                if self.stop.load(Ordering::Relaxed) {
                    break Ok(());
                }
                match read_frame(&mut reader) {
                    Ok((KIND_PING, _)) => {}
                    Ok((KIND_CLIP, payload)) => on_clip(payload),
                    Ok((KIND_PRESENCE, payload)) => {
                        let (chans, locked) = parse_presence(&payload);
                        *self.channels.lock().unwrap() = chans;
                        *self.locked_channels.lock().unwrap() = locked;
                    }
                    Ok(_) => break Err("未知中转帧".into()),
                    Err(e) => break Err(e),
                }
            };
            drop(stop_tx);
            r
        });
        self.mark_down();
        result
    }

    fn ensure_ssh(&self, ssh_host: &str, port: u16) -> Result<(), String> {
        {
            let mut slot = self.ssh.lock().unwrap();
            if let Some(child) = slot.as_mut() {
                match child.try_wait() {
                    Ok(None) => return Ok(()),
                    _ => {
                        *slot = None;
                    }
                }
            }
        }
        let spec = format!("127.0.0.1:{port}:127.0.0.1:{port}");
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-N",
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
            "-L",
            &spec,
            ssh_host,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let child = cmd.spawn().map_err(|e| format!("无法启动 ssh: {e}"))?;
        *self.ssh.lock().unwrap() = Some(child);
        // 不要对中转端口做探测连接：会占住服务端握手。等 ssh 把转发拉起来即可。
        thread::sleep(Duration::from_millis(800));
        let mut slot = self.ssh.lock().unwrap();
        if let Some(child) = slot.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                *slot = None;
                return Err(format!("ssh 已退出（{status}），请确认本机可密钥登录中转主机"));
            }
        }
        let _ = port;
        Ok(())
    }

    fn note_session_fail(&self, err: &str) {
        let mut slot = self.fail_logged.lock().unwrap();
        if !retry_log_changed(slot.as_deref(), err) {
            return;
        }
        *slot = Some(err.to_string());
        drop(slot);
        crate::note!("剪切板中转断开，将重试: {err}");
    }

    fn note_session_ok(&self) {
        let mut slot = self.fail_logged.lock().unwrap();
        if slot.take().is_some() {
            drop(slot);
            crate::note!("剪切板中转已重新连上");
        }
    }
}

fn retry_log_changed(last: Option<&str>, err: &str) -> bool {
    last != Some(err)
}

fn handshake(stream: &mut TcpStream, token: &str, group: &str, channel: u8) -> Result<(), String> {
    write!(stream, "{MAGIC}\n{token}\n{group}\n{channel}\n").map_err(|e| e.to_string())?;
    // 按字节读到换行，避免 BufReader 把紧随其后的在场帧吞掉
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        stream.read_exact(&mut b).map_err(|e| e.to_string())?;
        if b[0] == b'\n' {
            break;
        }
        if line.len() >= 512 {
            return Err("中转握手响应太长".into());
        }
        line.push(b[0]);
    }
    let text = String::from_utf8_lossy(&line);
    let text = text.trim_end_matches('\r');
    if text == "OK" {
        Ok(())
    } else {
        Err(format!("中转拒绝: {text}"))
    }
}

fn write_frame(stream: &mut TcpStream, kind: u8, payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_FRAME {
        return Err("中转帧太大".into());
    }
    let mut hdr = [0u8; 5];
    hdr[0] = kind;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    stream.write_all(&hdr).map_err(|e| e.to_string())?;
    stream.write_all(payload).map_err(|e| e.to_string())?;
    Ok(())
}

fn read_frame(stream: &mut TcpStream) -> Result<(u8, Vec<u8>), String> {
    let mut hdr = [0u8; 5];
    stream.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    let kind = hdr[0];
    let n = u32::from_be_bytes(hdr[1..5].try_into().unwrap()) as usize;
    if n > MAX_FRAME {
        return Err("中转帧太大".into());
    }
    let mut payload = vec![0u8; n];
    if n > 0 {
        stream.read_exact(&mut payload).map_err(|e| e.to_string())?;
    }
    Ok((kind, payload))
}

/// 解析在场列表：`"1,2:locked"` -> `(online: [1, 2], locked: [2])`
fn parse_presence(payload: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let Ok(text) = std::str::from_utf8(payload) else {
        return (Vec::new(), Vec::new());
    };
    let mut online = Vec::new();
    let mut locked = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        let (ch_str, is_locked) = match part.split_once(':') {
            Some((c, tag)) => (c.trim(), tag.trim() == "locked"),
            None => (part, false),
        };
        if let Ok(n) = ch_str.parse::<u8>() {
            if n != 0 && !online.contains(&n) {
                online.push(n);
            }
            if n != 0 && is_locked && !locked.contains(&n) {
                locked.push(n);
            }
        }
    }
    (online, locked)
}

#[cfg(test)]
mod tests {
    use super::{parse_presence, retry_log_changed};

    #[test]
    fn parse_presence_channels() {
        assert_eq!(parse_presence(b"1,2"), (vec![1, 2], Vec::<u8>::new()));
        assert_eq!(parse_presence(b"2, 1, 2"), (vec![2, 1], Vec::<u8>::new()));
        assert_eq!(parse_presence(b"1,2:locked"), (vec![1, 2], vec![2]));
        assert_eq!(parse_presence(b"1:locked, 2, 1:locked"), (vec![1, 2], vec![1]));
        assert_eq!(parse_presence(b"?"), (Vec::<u8>::new(), Vec::<u8>::new()));
        assert_eq!(parse_presence(b""), (Vec::<u8>::new(), Vec::<u8>::new()));
    }

    #[test]
    fn same_retry_error_is_logged_once() {
        assert!(retry_log_changed(None, "Connection refused"));
        assert!(!retry_log_changed(Some("Connection refused"), "Connection refused"));
        assert!(retry_log_changed(Some("Connection refused"), "failed to fill whole buffer"));
    }
}
