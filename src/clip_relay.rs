//! 经 SSH 本地转发连接本机中转：局域网直连失败时同步剪切板。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MAGIC: &str = "EASYRELAY1";
const KIND_CLIP: u8 = 1;
const KIND_PING: u8 = 2;
const MAX_FRAME: usize = 8 * 1024 * 1024 + 64;

pub struct RelayLink {
    stop: AtomicBool,
    ssh: Mutex<Option<Child>>,
    stream: Mutex<Option<TcpStream>>,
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
        });
        let c = link.clone();
        thread::spawn(move || c.run(ssh_host, token, port, group, channel, on_clip));
        link
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(s) = self.stream.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if let Some(mut child) = self.ssh.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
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
                    eprintln!("剪切板中转断开，将重试: {e}");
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

        let mut reader = reader;
        while !self.stop.load(Ordering::Relaxed) {
            match read_frame(&mut reader) {
                Ok((KIND_PING, _)) => {
                    if let Some(s) = self.stream.lock().unwrap().as_mut() {
                        let _ = write_frame(s, KIND_PING, b"");
                    }
                }
                Ok((KIND_CLIP, payload)) => on_clip(payload),
                Ok(_) => return Err("未知中转帧".into()),
                Err(e) => {
                    *self.stream.lock().unwrap() = None;
                    return Err(e);
                }
            }
        }
        Ok(())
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
}

fn handshake(stream: &mut TcpStream, token: &str, group: &str, channel: u8) -> Result<(), String> {
    write!(stream, "{MAGIC}\n{token}\n{group}\n{channel}\n").map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    if line.trim_end() == "OK" {
        Ok(())
    } else {
        Err(format!("中转拒绝: {}", line.trim_end()))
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
