//! 局域网心跳：让每台电脑的 easyflow 互相“报平安”。
//!
//! 切换前检查目标通道的电脑最近有没有报过平安：睡眠 / 关机 / 没运行 easyflow 的电脑不会发，
//! 就不要把鼠标切过去（否则鼠标会停在一个没人接的通道上）。
//!
//! 只发送“我是通道 N”，不传输任何输入内容。默认向局域网广播；
//! 配置了 `peer_hosts` 就只发给这些地址，不再广播。`peer_group` 用来避免和同网段
//! 其他 easyflow 用户串线（它只是个分组标签，不是密码，也不加密）。

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PORT: u16 = 47653;
const MAGIC: &[u8; 9] = b"EASYFLOW2";
/// 包长度：魔数 9 + 分组 8 + 通道 1 + 实例号 8
const LEN: usize = 26;
/// 发送间隔
const BEAT: Duration = Duration::from_secs(2);
/// 超过这么久没收到心跳，就认为对方不在线（容忍丢 2 个包）
const ALIVE: Duration = Duration::from_secs(6);
/// 主机名解析结果的缓存时间
const RESOLVE: Duration = Duration::from_secs(30);

struct Settings {
    group: u64,
    /// 为空 = 广播
    hosts: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        // 默认就是“空分组名”，和 configure("", ..) 的结果一致
        Settings { group: fnv1a(""), hosts: Vec::new() }
    }
}

pub struct Peers {
    port: u16,
    me: AtomicU8,
    seen: Mutex<[Option<Instant>; 10]>,
    /// 最近一次收到该通道心跳时的来源地址（用来发剪切板）
    addrs: Mutex<[Option<SocketAddr>; 10]>,
    settings: Mutex<Settings>,
    /// 置位后收发线程退出，端口随之释放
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
    /// 开始收发心跳。端口被占用等情况返回 None（此时调用方应放行切换，而不是卡死）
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
            seen: Mutex::new([None; 10]),
            addrs: Mutex::new([None; 10]),
            settings: Mutex::new(Settings::default()),
            stopped: AtomicBool::new(false),
        });
        let p = peers.clone();
        std::thread::spawn(move || p.run(sock, instance_id()));
        Some(peers)
    }

    /// 停止收发心跳并释放端口（最多等一个读超时，约 0.5 秒）。之后需要重新 `start()`。
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// 设置分组名和对方地址（`host` 或 `host:端口`；为空则广播）。可随时调用，立即生效。
    pub fn configure(&self, group: &str, hosts: &[String]) {
        let mut s = self.settings.lock().unwrap();
        s.group = fnv1a(group);
        s.hosts = hosts.to_vec();
        // 分组变了，之前收到的心跳和地址作废
        *self.seen.lock().unwrap() = [None; 10];
        *self.addrs.lock().unwrap() = [None; 10];
    }

    /// 设置这台电脑自己的通道号（1~9）
    pub fn set_self(&self, ch: u8) {
        self.me.store(ch, Ordering::Relaxed);
    }

    /// 这台电脑的通道号；0 = 还不知道
    pub fn self_channel(&self) -> u8 {
        self.me.load(Ordering::Relaxed)
    }

    /// 通道 `ch` 的电脑最近是否报过平安
    pub fn is_online(&self, ch: u8) -> bool {
        let seen = self.seen.lock().unwrap();
        seen.get(ch as usize).copied().flatten().is_some_and(|t| t.elapsed() < ALIVE)
    }

    /// 通道 `ch` 最近一次心跳的来源地址（剪切板同步用来连对方）
    pub fn addr_of(&self, ch: u8) -> Option<SocketAddr> {
        self.addrs.lock().unwrap().get(ch as usize).copied().flatten()
    }

    /// 要发送到的地址：配置了对方地址就只发给它们，否则广播
    fn destinations(&self, cache: &mut (Instant, Vec<String>, Vec<SocketAddr>)) -> Vec<SocketAddr> {
        let hosts = self.settings.lock().unwrap().hosts.clone();
        if hosts.is_empty() {
            return vec![SocketAddr::from(([255, 255, 255, 255], self.port))];
        }
        if cache.1 != hosts || cache.0.elapsed() >= RESOLVE {
            let mut addrs = Vec::new();
            for h in &hosts {
                let spec = if h.contains(':') { h.clone() } else { format!("{h}:{}", self.port) };
                match spec.to_socket_addrs() {
                    Ok(it) => addrs.extend(it.filter(|a| a.is_ipv4())),
                    Err(e) => eprintln!("无法解析对方地址 `{h}`: {e}"),
                }
            }
            if addrs.is_empty() && !hosts.is_empty() {
                eprintln!("对方地址都解析失败，心跳发不出去；可改成 IP，或把对方地址留空改用广播");
            }
            *cache = (Instant::now(), hosts, addrs);
        }
        cache.2.clone()
    }

    fn run(&self, sock: UdpSocket, id: u64) {
        let mut last = Instant::now() - BEAT;
        let mut warned = false;
        let mut buf = [0u8; 64];
        let mut cache = (Instant::now() - RESOLVE, Vec::new(), Vec::new());
        while !self.stopped.load(Ordering::Relaxed) {
            let me = self.me.load(Ordering::Relaxed);
            if me != 0 && last.elapsed() >= BEAT {
                last = Instant::now();
                let group = self.settings.lock().unwrap().group;
                let mut pkt = Vec::with_capacity(LEN);
                pkt.extend_from_slice(MAGIC);
                pkt.extend_from_slice(&group.to_be_bytes());
                pkt.push(me);
                pkt.extend_from_slice(&id.to_be_bytes());
                for dest in self.destinations(&mut cache) {
                    if let Err(e) = sock.send_to(&pkt, dest) {
                        if !warned {
                            warned = true;
                            eprintln!("发送心跳失败（对方将认为这台电脑不在线）: {e}");
                        }
                    }
                }
            }
            // 读超时 500ms，同时起到节拍器的作用
            if let Ok((n, src)) = sock.recv_from(&mut buf) {
                if n == LEN && &buf[..9] == MAGIC {
                    let group = u64::from_be_bytes(buf[9..17].try_into().unwrap());
                    let ch = buf[17];
                    let from = u64::from_be_bytes(buf[18..26].try_into().unwrap());
                    // 广播会被自己收到，按实例号过滤；分组不同的忽略
                    if from != id && group == self.settings.lock().unwrap().group && (1..=9).contains(&ch) {
                        self.seen.lock().unwrap()[ch as usize] = Some(Instant::now());
                        self.addrs.lock().unwrap()[ch as usize] = Some(src);
                    }
                }
            }
        }
    }
}

fn instance_id() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ ((std::process::id() as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15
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

    // 各测试用不同的端口，避免互相冲突，也避开正在运行的 easyflow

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
        assert_eq!(addr.ip(), std::net::IpAddr::from([127, 0, 0, 1]));
        assert!(peers.addr_of(2).is_none());

        // 垃圾数据 / 非法通道号不能影响状态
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

        // 改分组后，旧状态作废
        peers.configure("other", &[]);
        assert!(!peers.is_online(3));
    }

    #[test]
    fn sends_only_to_configured_hosts_with_own_channel() {
        let listener = UdpSocket::bind("127.0.0.1:47713").unwrap();
        let peers = Peers::start_on(47712).expect("bind");
        peers.configure("g", &["127.0.0.1:47713".to_string()]);

        // 没设置自己的通道号时不应发送
        let mut buf = [0u8; 64];
        listener.set_read_timeout(Some(Duration::from_millis(1500))).unwrap();
        assert!(listener.recv_from(&mut buf).is_err());

        peers.set_self(2);
        listener.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let (n, _) = listener.recv_from(&mut buf).expect("应收到心跳");
        assert_eq!(n, LEN);
        assert_eq!(&buf[..9], MAGIC);
        assert_eq!(&buf[9..17], &fnv1a("g").to_be_bytes());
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
        let mut cache = (Instant::now() - RESOLVE, Vec::new(), Vec::new());
        let dests = peers.destinations(&mut cache);
        assert!(dests.iter().all(|a| a.port() == 47715 && a.is_ipv4()));
        assert!(!dests.is_empty());
    }
}
