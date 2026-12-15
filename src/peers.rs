//! 局域网心跳：同组设备互报通道，供在线检查与剪切板寻址。
//!
//! - **平时**：只向已记下的同组地址发心跳（不广播）
//! - **查找设备**：限时广播，收集同组通道 → IP；结束后写入配置，之后只往这些地址发
//! - `peer_group` 过滤串线（标签不是密码）
//!
//! 设置窗口通过本机 [`CTRL_PORT`] 触发查找 / 拉列表。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PORT: u16 = 47653;
/// 设置窗口本机控制（只绑 127.0.0.1）
pub const CTRL_PORT: u16 = 47656;
const MAGIC: &[u8; 9] = b"EASYFLOW2";
/// 包长度：魔数 9 + 分组 8 + 通道 1 + 实例号 8
const LEN: usize = 26;
const BEAT: Duration = Duration::from_secs(2);
const ALIVE: Duration = Duration::from_secs(6);
const RESOLVE: Duration = Duration::from_secs(30);
const REPLY_GAP: Duration = Duration::from_secs(1);

struct Settings {
    group: u64,
    /// 已保存的对方地址（查找得到的 IP，或旧配置里的主机名）
    hosts: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { group: fnv1a(""), hosts: Vec::new() }
    }
}

#[derive(Clone, Debug)]
pub struct FoundPeer {
    pub channel: u8,
    pub ip: IpAddr,
    /// 若配置里有主机名且能解析到该 IP，带上名字
    pub host: Option<String>,
    pub online: bool,
}

struct Slot {
    seen: Option<Instant>,
    addr: Option<SocketAddr>,
    host: Option<String>,
}

impl Default for Slot {
    fn default() -> Self {
        Slot { seen: None, addr: None, host: None }
    }
}

pub struct Peers {
    port: u16,
    me: AtomicU8,
    slots: Mutex<[Slot; 10]>,
    settings: Mutex<Settings>,
    /// 查找截止时间；None = 平时模式（不广播）
    discover_until: Mutex<Option<Instant>>,
    /// 查找期间新见到的 IP（合并进 hosts，供结束后保存）
    discovered: Mutex<Vec<IpAddr>>,
    last_reply: Mutex<HashMap<IpAddr, Instant>>,
    stopped: AtomicBool,
}

pub fn group_hash(s: &str) -> u64 {
    fnv1a(s)
}

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl Peers {
    pub fn start() -> Option<Arc<Peers>> {
        Self::start_on(PORT)
    }

    pub(crate) fn start_on(port: u16) -> Option<Arc<Peers>> {
        let sock = UdpSocket::bind(("0.0.0.0", port)).ok()?;
        sock.set_broadcast(true).ok()?;
        sock.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
        let peers = Arc::new(Peers {
            port,
            me: AtomicU8::new(0),
            slots: Mutex::new(std::array::from_fn(|_| Slot::default())),
            settings: Mutex::new(Settings::default()),
            discover_until: Mutex::new(None),
            discovered: Mutex::new(Vec::new()),
            last_reply: Mutex::new(HashMap::new()),
            stopped: AtomicBool::new(false),
        });
        let p = peers.clone();
        std::thread::spawn(move || p.run(sock, instance_id()));
        // 控制口绑不上不致命（设置里查找会报错）
        if let Ok(api) = TcpListener::bind(("127.0.0.1", CTRL_PORT)) {
            let c = peers.clone();
            std::thread::spawn(move || c.serve_ctrl(api));
        } else {
            eprintln!("无法监听本机端口 {CTRL_PORT}，设置里「查找设备」不可用");
        }
        Some(peers)
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], CTRL_PORT)),
            Duration::from_millis(200),
        );
    }

    pub fn configure(&self, group: &str, hosts: &[String]) {
        let mut s = self.settings.lock().unwrap();
        let new_group = fnv1a(group);
        let group_changed = s.group != new_group;
        s.group = new_group;
        let mut merged = hosts.to_vec();
        // 配置重载时保留当前仍在线的同组 IP，避免查找结果被空 peer_hosts 冲掉
        if !group_changed {
            for slot in self.slots.lock().unwrap().iter() {
                if let Some(a) = slot.addr {
                    if slot.seen.is_some_and(|t| t.elapsed() < ALIVE) {
                        let ip = a.ip().to_string();
                        if !merged.iter().any(|h| h == &ip || parse_ip_only(h) == Some(a.ip())) {
                            merged.push(ip);
                        }
                    }
                }
            }
        }
        s.hosts = merged;
        if group_changed {
            *self.slots.lock().unwrap() = std::array::from_fn(|_| Slot::default());
            self.discovered.lock().unwrap().clear();
            *self.discover_until.lock().unwrap() = None;
        }
    }

    pub fn set_self(&self, ch: u8) {
        self.me.store(ch, Ordering::Relaxed);
    }

    pub fn self_channel(&self) -> u8 {
        self.me.load(Ordering::Relaxed)
    }

    pub fn is_online(&self, ch: u8) -> bool {
        let slots = self.slots.lock().unwrap();
        slots.get(ch as usize).is_some_and(|s| s.seen.is_some_and(|t| t.elapsed() < ALIVE))
    }

    pub fn addr_of(&self, ch: u8) -> Option<SocketAddr> {
        self.slots.lock().unwrap().get(ch as usize).and_then(|s| s.addr)
    }

    /// 剪切板目标：该通道最近心跳 IP；否则已保存的对方地址
    pub fn clipboard_ips(&self, ch: u8) -> Vec<IpAddr> {
        if let Some(a) = self.addr_of(ch) {
            return vec![a.ip()];
        }
        let hosts = self.settings.lock().unwrap().hosts.clone();
        let mut ips = Vec::new();
        for h in &hosts {
            for a in resolve_host(h, self.port) {
                let ip = a.ip();
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
        ips
    }

    /// 开始查找：限时广播，收集同组设备
    pub fn start_discover(&self, secs: u64) {
        let secs = secs.clamp(5, 120);
        *self.discover_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(secs));
    }

    pub fn discover_remaining(&self) -> Option<Duration> {
        let mut slot = self.discover_until.lock().unwrap();
        let until = (*slot)?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            *slot = None;
            None
        } else {
            Some(left)
        }
    }

    pub fn clear_known(&self) {
        self.settings.lock().unwrap().hosts.clear();
        self.discovered.lock().unwrap().clear();
        *self.slots.lock().unwrap() = std::array::from_fn(|_| Slot::default());
    }

    /// 当前同组可见设备 + 已保存但仍离线的地址
    pub fn list_peers(&self) -> Vec<FoundPeer> {
        let mut out = Vec::new();
        let slots = self.slots.lock().unwrap();
        for ch in 1..=9u8 {
            let s = &slots[ch as usize];
            let Some(addr) = s.addr else { continue };
            let online = s.seen.is_some_and(|t| t.elapsed() < ALIVE);
            if !online && s.seen.is_none() {
                continue;
            }
            // 过期也仍展示最近一次，方便列表里看到
            out.push(FoundPeer {
                channel: ch,
                ip: addr.ip(),
                host: s.host.clone(),
                online,
            });
        }
        drop(slots);

        let hosts = self.settings.lock().unwrap().hosts.clone();
        for h in hosts {
            for a in resolve_host(&h, self.port) {
                let ip = a.ip();
                if out.iter().any(|p| p.ip == ip) {
                    continue;
                }
                out.push(FoundPeer {
                    channel: 0,
                    ip,
                    host: host_label(&h),
                    online: false,
                });
            }
        }
        out.sort_by_key(|p| (p.channel == 0, p.channel, p.ip.to_string()));
        out
    }

    /// 已保存 + 本次查找新发现的地址字符串（供写入 peer_hosts）
    pub fn hosts_to_save(&self) -> Vec<String> {
        let mut ips: Vec<IpAddr> = self.settings.lock().unwrap().hosts.iter().filter_map(|h| parse_ip_only(h)).collect();
        for ip in self.discovered.lock().unwrap().iter() {
            if !ips.contains(ip) {
                ips.push(*ip);
            }
        }
        for s in self.slots.lock().unwrap().iter() {
            if let Some(a) = s.addr {
                if s.seen.is_some_and(|t| t.elapsed() < ALIVE) && !ips.contains(&a.ip()) {
                    ips.push(a.ip());
                }
            }
        }
        ips.into_iter().map(|ip| ip.to_string()).collect()
    }

    fn discovering(&self) -> bool {
        self.discover_remaining().is_some()
    }

    /// 平时：只发已保存地址；查找中：广播（并附带已保存，加快连通）
    fn destinations(&self, cache: &mut (Instant, Vec<String>, Vec<SocketAddr>)) -> Vec<SocketAddr> {
        let hosts = self.settings.lock().unwrap().hosts.clone();
        if cache.1 != hosts || cache.0.elapsed() >= RESOLVE {
            let mut addrs = Vec::new();
            for h in &hosts {
                addrs.extend(resolve_host(h, self.port));
            }
            *cache = (Instant::now(), hosts, addrs);
        }
        let mut dests = cache.2.clone();
        if self.discovering() {
            let bcast = SocketAddr::from(([255, 255, 255, 255], self.port));
            if !dests.contains(&bcast) {
                dests.push(bcast);
            }
        }
        dests
    }

    fn run(&self, sock: UdpSocket, id: u64) {
        let mut last = Instant::now() - BEAT;
        let mut warned = false;
        let mut buf = [0u8; 64];
        let mut cache = (Instant::now() - RESOLVE, Vec::new(), Vec::new());
        while !self.stopped.load(Ordering::Relaxed) {
            let _ = self.discover_remaining(); // 到期清掉查找状态
            let me = self.me.load(Ordering::Relaxed);
            if me != 0 && last.elapsed() >= BEAT {
                last = Instant::now();
                let dests = self.destinations(&mut cache);
                if !dests.is_empty() {
                    let pkt = self.make_packet(id, me);
                    for dest in dests {
                        if let Err(e) = sock.send_to(&pkt, dest) {
                            if !warned {
                                warned = true;
                                eprintln!("发送心跳失败（对方将认为这台电脑不在线）: {e}");
                            }
                        }
                    }
                }
            }
            if let Ok((n, src)) = sock.recv_from(&mut buf) {
                if n == LEN && &buf[..9] == MAGIC {
                    let group = u64::from_be_bytes(buf[9..17].try_into().unwrap());
                    let ch = buf[17];
                    let from = u64::from_be_bytes(buf[18..26].try_into().unwrap());
                    let my_group = self.settings.lock().unwrap().group;
                    if from != id && group == my_group && (1..=9).contains(&ch) {
                        self.note_peer(ch, src);
                        // 被查到时单播回一声，对方查找中就能记下我们的 IP
                        self.maybe_reply(&sock, id, src);
                    }
                }
            }
        }
    }

    fn make_packet(&self, id: u64, me: u8) -> Vec<u8> {
        let group = self.settings.lock().unwrap().group;
        let mut pkt = Vec::with_capacity(LEN);
        pkt.extend_from_slice(MAGIC);
        pkt.extend_from_slice(&group.to_be_bytes());
        pkt.push(me);
        pkt.extend_from_slice(&id.to_be_bytes());
        pkt
    }

    fn note_peer(&self, ch: u8, src: SocketAddr) {
        let host = {
            let hosts = self.settings.lock().unwrap().hosts.clone();
            hosts.into_iter().find(|h| resolve_host(h, self.port).iter().any(|a| a.ip() == src.ip())).and_then(|h| host_label(&h))
        };
        {
            let mut slots = self.slots.lock().unwrap();
            let s = &mut slots[ch as usize];
            s.seen = Some(Instant::now());
            s.addr = Some(src);
            if host.is_some() {
                s.host = host;
            }
        }
        // 只要见到同组心跳就记下来并回连：对方在查找时我们也能被找到并持续发
        let ip = src.ip();
        if self.discovering() {
            let mut d = self.discovered.lock().unwrap();
            if !d.contains(&ip) {
                d.push(ip);
            }
        }
        let mut s = self.settings.lock().unwrap();
        let ip_s = ip.to_string();
        if !s.hosts.iter().any(|h| h == &ip_s || parse_ip_only(h) == Some(ip)) {
            s.hosts.push(ip_s);
        }
    }

    fn maybe_reply(&self, sock: &UdpSocket, id: u64, src: SocketAddr) {
        let me = self.me.load(Ordering::Relaxed);
        if me == 0 {
            return;
        }
        let ip = src.ip();
        {
            let mut last = self.last_reply.lock().unwrap();
            if last.get(&ip).is_some_and(|t| t.elapsed() < REPLY_GAP) {
                return;
            }
            last.insert(ip, Instant::now());
        }
        let pkt = self.make_packet(id, me);
        let _ = sock.send_to(&pkt, src);
    }

    fn serve_ctrl(&self, listener: TcpListener) {
        while !self.stopped.load(Ordering::Relaxed) {
            let Ok((stream, _)) = listener.accept() else { continue };
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let _ = self.handle_ctrl(stream);
        }
    }

    fn handle_ctrl(&self, mut stream: TcpStream) -> Result<(), String> {
        let mut line = String::new();
        BufReader::new(stream.try_clone().map_err(|e| e.to_string())?).read_line(&mut line).map_err(|e| e.to_string())?;
        let cmd = line.trim_end();
        if cmd == "LIST" {
            let peers = self.list_peers();
            let mut out = format!("OK {}\n", peers.len());
            for p in peers {
                let host = p.host.as_deref().unwrap_or("");
                let on = if p.online { "1" } else { "0" };
                out.push_str(&format!("{}\t{}\t{}\t{}\n", p.channel, p.ip, host, on));
            }
            stream.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        } else if let Some(rest) = cmd.strip_prefix("DISCOVER ") {
            let secs: u64 = rest.trim().parse().map_err(|_| "DISCOVER 需要秒数".to_string())?;
            self.start_discover(secs);
            stream.write_all(b"OK\n").map_err(|e| e.to_string())?;
        } else if cmd == "STATUS" {
            match self.discover_remaining() {
                Some(d) => {
                    let msg = format!("OK discovering {}\n", d.as_secs().max(1));
                    stream.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
                }
                None => stream.write_all(b"OK idle 0\n").map_err(|e| e.to_string())?,
            }
        } else if cmd == "HOSTS" {
            // 应写入配置的地址列表
            let hosts = self.hosts_to_save();
            let mut out = format!("OK {}\n", hosts.len());
            for h in hosts {
                out.push_str(&h);
                out.push('\n');
            }
            stream.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        } else if cmd == "CLEAR" {
            self.clear_known();
            stream.write_all(b"OK\n").map_err(|e| e.to_string())?;
        } else {
            stream.write_all(b"ERR unknown\n").map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn host_label(h: &str) -> Option<String> {
    let h = h.trim();
    if h.is_empty() || parse_ip_only(h).is_some() {
        None
    } else {
        Some(h.split(':').next().unwrap_or(h).to_string())
    }
}

fn parse_ip_only(h: &str) -> Option<IpAddr> {
    let h = h.trim();
    let name = match h.rsplit_once(':') {
        Some((n, p)) if p.parse::<u16>().is_ok() && !n.contains(']') => n,
        _ => h,
    };
    name.parse().ok()
}

fn instance_id() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ ((std::process::id() as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15
}

fn resolve_host(host: &str, default_port: u16) -> Vec<SocketAddr> {
    let host = host.trim();
    if host.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut try_one = |spec: String| {
        if let Ok(it) = spec.to_socket_addrs() {
            for a in it.filter(|a| a.is_ipv4()) {
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
    };

    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !n.is_empty() && p.parse::<u16>().is_ok() && !n.contains(']') => {
            (n.to_string(), p.to_string())
        }
        _ => (host.to_string(), default_port.to_string()),
    };

    let mut names = vec![name.clone()];
    if name.contains(' ') {
        names.push(name.replace(' ', "-"));
        names.push(name.replace(' ', ""));
    }
    if !name.contains('.') {
        let base = names.clone();
        for n in base {
            names.push(format!("{n}.local"));
        }
    }
    names.sort();
    names.dedup();
    for n in names {
        try_one(format!("{n}:{port}"));
    }
    out
}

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
        out.push(FoundPeer { channel: ch, ip, host, online });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(group: &str, ch: u8, id: u64) -> Vec<u8> {
        let mut p = MAGIC.to_vec();
        p.extend_from_slice(&fnv1a(group).to_be_bytes());
        p.push(ch);
        p.extend_from_slice(&id.to_be_bytes());
        p
    }

    #[test]
    fn receives_heartbeat_and_expires() {
        let peers = Peers::start_on(47710).expect("bind");
        assert!(!peers.is_online(1));

        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(&packet("", 1, 12345), "127.0.0.1:47710").unwrap();
        std::thread::sleep(Duration::from_millis(900));
        assert!(peers.is_online(1), "收到心跳后应在线");
        assert!(!peers.is_online(2), "没收到的通道应离线");
        let addr = peers.addr_of(1).expect("应记下对方地址");
        assert_eq!(addr.ip(), IpAddr::from([127, 0, 0, 1]));
        assert!(peers.addr_of(2).is_none());

        sender.send_to(b"garbage", "127.0.0.1:47710").unwrap();
        sender.send_to(&packet("", 0, 1), "127.0.0.1:47710").unwrap();
        sender.send_to(&packet("", 9, 1), "127.0.0.1:47710").unwrap();
        std::thread::sleep(Duration::from_millis(900));
        assert!(!peers.is_online(0));
        assert!(peers.is_online(9));

        std::thread::sleep(ALIVE);
        assert!(!peers.is_online(1), "超时后应离线");
    }

    #[test]
    fn ignores_other_groups() {
        let peers = Peers::start_on(47714).expect("bind");
        peers.configure("my-office", &[]);
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();

        sender.send_to(&packet("colleague", 1, 1), "127.0.0.1:47714").unwrap();
        sender.send_to(&packet("", 2, 1), "127.0.0.1:47714").unwrap();
        sender.send_to(&packet("my-office", 3, 1), "127.0.0.1:47714").unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        assert!(!peers.is_online(1), "别的分组不能串线");
        assert!(!peers.is_online(2), "没设分组的也不是同一组");
        assert!(peers.is_online(3), "同一分组应在线");

        peers.configure("other", &[]);
        assert!(!peers.is_online(3));
    }

    #[test]
    fn resolve_host_accepts_ip() {
        let addrs = resolve_host("127.0.0.1", 47653);
        assert!(addrs.iter().any(|a| a.ip().is_loopback() && a.port() == 47653));
        assert!(resolve_host("127.0.0.1:47777", 47653).iter().any(|a| a.port() == 47777));
    }

    #[test]
    fn without_known_hosts_does_not_broadcast_until_discover() {
        let peers = Peers::start_on(47712).expect("bind");
        peers.configure("g", &[]);
        let mut cache = (Instant::now() - RESOLVE, Vec::new(), Vec::new());
        assert!(peers.destinations(&mut cache).is_empty(), "平时无已知设备不应广播");
        peers.start_discover(30);
        let dests = peers.destinations(&mut cache);
        assert!(
            dests.iter().any(|a| a == &SocketAddr::from(([255, 255, 255, 255], 47712))),
            "查找中应带广播"
        );
    }

    #[test]
    fn sends_to_known_host_when_not_discovering() {
        let listener = UdpSocket::bind("127.0.0.1:47718").unwrap();
        let peers = Peers::start_on(47717).expect("bind");
        peers.configure("g", &["127.0.0.1:47718".to_string()]);
        peers.set_self(2);
        listener.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut buf = [0u8; 64];
        let (n, _) = listener.recv_from(&mut buf).expect("应发给已知地址");
        assert_eq!(n, LEN);
        assert_eq!(buf[17], 2);
    }

    #[test]
    fn stop_releases_the_port() {
        let peers = Peers::start_on(47716).expect("bind");
        assert!(Peers::start_on(47716).is_none(), "运行期间端口被占用");
        peers.stop();
        std::thread::sleep(Duration::from_millis(1200));
        let again = Peers::start_on(47716).expect("停止后端口应已释放，可以重新启动");
        again.stop();
    }

    #[test]
    fn hostname_without_port_uses_default_port() {
        let peers = Peers::start_on(47715).expect("bind");
        peers.configure("", &["localhost".to_string()]);
        peers.start_discover(5); // 无已知解析时查找会带广播；有 localhost 则有单播
        let mut cache = (Instant::now() - RESOLVE, Vec::new(), Vec::new());
        let dests = peers.destinations(&mut cache);
        assert!(dests.iter().any(|a| a.port() == 47715 && a.is_ipv4()));
    }
}
