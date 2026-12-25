//! 光标贴边监听：命令行 `watch` 和托盘 / 菜单栏模式共用。

use crate::config::{Config, Edge};
use crate::peers::Peers;
use crate::{hidpp, platform};
#[cfg(any(windows, target_os = "macos"))]
use crate::clip::{self, ClipHub};
use hidapi::HidApi;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 发现设备并切换到指定通道，返回结果说明
fn switch_msg(api: &mut HidApi, ch: u8, only: &[String], verbose: bool) -> String {
    let eps = hidpp::discover(api, verbose);
    let (sent, skipped) = hidpp::switch(&eps, ch, only);
    if sent.is_empty() {
        if eps.is_empty() {
            "没有找到设备（鼠标可能不在这台电脑上）".into()
        } else if skipped > 0 {
            format!("设备已在通道 {ch}，或没有这个通道，无需切换")
        } else {
            "没有匹配 only 过滤条件的设备".into()
        }
    } else {
        format!("已切换到通道 {ch}: {}", sent.join(", "))
    }
}

/// 发现设备并切换到指定通道，打印结果
pub fn do_switch(api: &mut HidApi, ch: u8, only: &[String], verbose: bool) {
    crate::note!("{}", switch_msg(api, ch, only, verbose));
}

/// 光标是否贴在某条已配置的边缘上
fn zone(cfg: &Config, x: i32, y: i32) -> Option<(Edge, u8)> {
    let b = platform::bounds();
    let m = cfg.margin;
    cfg.edges.iter().copied().find(|(e, _)| match e {
        Edge::Left => x <= b.l + m,
        Edge::Right => x >= b.r - 1 - m,
        Edge::Top => y <= b.t + m,
        Edge::Bottom => y >= b.b - 1 - m,
    })
}

/// 弹出系统提示（标题, 内容）。图形界面模式由界面层提供；命令行模式只打印。
pub type Notifier = Box<dyn Fn(&str, &str)>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TargetState {
    Ready,
    Offline,
    Locked,
}

pub struct Watcher {
    pub cfg: Config,
    pub api: HidApi,
    /// 弹出系统提示（标题, 内容）。图形界面模式由界面层提供；命令行模式只打印。
    #[allow(dead_code)]
    pub notifier: Option<Notifier>,
    verbose: bool,
    /// 触发后必须先离开边缘才会再次触发
    armed: bool,
    held: Option<(Edge, Instant)>,
    quiet_until: Instant,
    first: bool,
    /// 局域网心跳；None = 没开启，或端口被占用（此时不做在线检查，直接放行）
    peers: Option<Arc<Peers>>,
    /// 本机剪切板历史（始终开）；局域网同步按配置开关
    #[cfg(any(windows, target_os = "macos"))]
    clip: Option<Arc<ClipHub>>,
    /// 对方没响应时，开始等待强制切换的时刻
    force_since: Option<Instant>,
    last_probe: Instant,
}

impl Watcher {
    pub fn new(cfg: Config, api: HidApi, verbose: bool) -> Watcher {
        let mut w = Watcher {
            cfg,
            api,
            notifier: None,
            verbose,
            armed: true,
            held: None,
            quiet_until: Instant::now(),
            first: true,
            peers: None,
            #[cfg(any(windows, target_os = "macos"))]
            clip: None,
            force_since: None,
            last_probe: Instant::now() - Duration::from_secs(60),
        };
        w.sync_peers();
        w
    }

    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
        self.held = None;
        self.first = true;
        self.force_since = None;
        self.sync_peers();
    }

    /// 按配置启动 / 停止心跳与剪切板监听，并同步自己的通道号
    fn sync_peers(&mut self) {
        // 在线检查或剪切板同步都需要心跳：用来发现“通道 N 在哪个 IP”
        let need_peers = self.cfg.peer_check || self.cfg.clipboard_sync;
        if !need_peers {
            if let Some(p) = self.peers.take() {
                p.stop();
            }
        } else {
            if self.peers.is_none() {
                #[cfg(windows)]
                platform::ensure_lan_firewall();
                self.peers = Peers::start();
                if self.peers.is_none() {
                    crate::note!("无法监听心跳端口，在线检查 / 剪切板同步可能不可用");
                }
            }
            if let Some(p) = &self.peers {
                p.configure(&self.cfg.peer_group, &self.cfg.peer_hosts);
                if let Some(ch) = self.cfg.self_channel {
                    p.set_self(ch);
                }
            }
        }

        #[cfg(any(windows, target_os = "macos"))]
        {
            // 本机历史始终开；只有 clipboard_sync 才监听局域网端口
            if self.clip.is_none() {
                self.clip = ClipHub::start();
                if self.clip.is_none() {
                    crate::note!("无法启动本机剪切板历史（端口 {} 可能被占用）", clip::API_PORT);
                }
            }
            if let Some(c) = &self.clip {
                c.set_group(&self.cfg.peer_group);
                c.set_lan_sync(self.cfg.clipboard_sync);
                if let Some(ch) = self.cfg.self_channel {
                    c.set_self(ch);
                } else if let Some(p) = &self.peers {
                    let ch = p.self_channel();
                    if ch != 0 {
                        c.set_self(ch);
                    }
                }
                c.set_relay(
                    self.cfg.clipboard_sync,
                    &self.cfg.clip_relay_ssh,
                    &self.cfg.clip_relay_token,
                    self.cfg.clip_relay_port,
                );
            }
        }
    }

    #[allow(dead_code)]
    fn say(&self, text: &str) {
        crate::note!("{text}");
        if let Some(n) = &self.notifier {
            n("easyflow", text);
        }
    }

    /// 目标通道的电脑是否可以切过去（优先局域网心跳，离线时参考中继在场状态）
    fn target_state(&self, ch: u8) -> TargetState {
        if !self.cfg.peer_check {
            return TargetState::Ready;
        }
        let Some(p) = &self.peers else {
            return TargetState::Ready;
        };
        if p.is_online(ch) {
            return if p.is_locked(ch) {
                TargetState::Locked
            } else {
                TargetState::Ready
            };
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(c) = &self.clip {
            let (online, locked) = c.relay_channel_state(ch);
            if online {
                return if locked {
                    TargetState::Locked
                } else {
                    TargetState::Ready
                };
            }
        }
        TargetState::Offline
    }

    /// 配置里没写 self_channel 时，从鼠标当前所在的通道自动识别（此时鼠标一定连在这台电脑上）
    fn learn_self_channel(&mut self) {
        let Some(p) = &self.peers else { return };
        if p.self_channel() != 0 || self.last_probe.elapsed() < Duration::from_secs(5) {
            return;
        }
        self.last_probe = Instant::now();
        if let Some(ep) = hidpp::discover(&mut self.api, false).first() {
            let ch = ep.cur + 1;
            p.set_self(ch);
            #[cfg(any(windows, target_os = "macos"))]
            if let Some(c) = &self.clip {
                c.set_self(ch);
            }
        }
    }

    /// 每 ~40ms 调用一次
    pub fn tick(&mut self) {
        self.learn_self_channel();
        let hit = platform::cursor().and_then(|(x, y)| zone(&self.cfg, x, y));
        if let Some((edge, ch, forced)) = self.step(hit, Instant::now()) {
            let how = if forced { "（强制）" } else { "" };
            self.push_clipboard(ch);
            let result = switch_msg(&mut self.api, ch, &self.cfg.only, self.verbose);
            crate::note!("光标贴住 {} 边{how} -> {result}", edge.name());
        }
    }

    /// 切换前把本机剪切板推给目标通道（不阻塞切换）
    fn push_clipboard(&self, ch: u8) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if !self.cfg.clipboard_sync {
                return;
            }
            let Some(peers) = &self.peers else { return };
            let ips = peers.clipboard_ips(ch);
            let relay = !self.cfg.clip_relay_ssh.is_empty() && !self.cfg.clip_relay_token.is_empty();
            if ips.is_empty() && !relay {
                crate::note!(
                    "剪切板同步：还不知道通道 {ch} 的地址（对面需开 easyflow；对方地址请填局域网 IP，主机名在 Windows 上经常解析失败）"
                );
                return;
            }
            let group = self.cfg.peer_group.clone();
            let from = self.cfg.self_channel.unwrap_or_else(|| peers.self_channel());
            let Some(hub) = self.clip.clone() else { return };
            if from != 0 {
                hub.set_self(from);
            }
            std::thread::spawn(move || {
                hub.push_clipboard_now(&ips, &group, from);
            });
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = ch;
        }
    }

    /// 状态机：给定光标所在的边缘和当前时间，决定要不要切换。
    /// 返回 Some((边, 通道, 是否强制)) 表示应当立刻切换（由调用方执行）。
    fn step(&mut self, hit: Option<(Edge, u8)>, now: Instant) -> Option<(Edge, u8, bool)> {
        if self.first {
            self.armed = hit.is_none(); // 启动时若已在边缘，先要求离开
            self.first = false;
        }
        let Some((edge, ch)) = hit else {
            self.armed = true;
            self.held = None;
                self.force_since = None;
            return None;
        };
        if !self.armed || now < self.quiet_until {
            return None;
        }
        let since = match self.held {
            Some((e, since)) if e == edge => since,
            _ => {
                self.held = Some((edge, now));
                return None;
            }
        };
        if now.saturating_duration_since(since) < self.cfg.dwell {
            return None;
        }

        let mut forced = false;
        let state = self.target_state(ch);
        if state != TargetState::Ready {
            if !self.cfg.force_switch {
                let msg = match state {
                    TargetState::Locked => format!("通道 {ch} 的电脑已锁屏，已取消切换。"),
                    TargetState::Offline => format!(
                        "通道 {ch} 的电脑没有响应（可能睡眠、关机或没运行 easyflow），已取消切换。"
                    ),
                    TargetState::Ready => unreachable!(),
                };
                crate::note!("{msg}");
                self.armed = false; // 离开边缘前不再重复记录
                self.held = None;
                self.quiet_until = now + self.cfg.cooldown;
                return None;
            }
            // 对方没响应或已锁屏：不弹窗，继续贴住边缘到时间就强制切换
            let hold = self.cfg.force_hold;
            let wait_since = *self.force_since.get_or_insert(now);
            if now.saturating_duration_since(wait_since) < hold {
                return None;
            }
            forced = true;
        }

        self.armed = false;
        self.held = None;
        self.force_since = None;
        self.quiet_until = now + self.cfg.cooldown;
        Some((edge, ch, forced))
    }

    pub fn run_forever(&mut self) -> ! {
        loop {
            std::thread::sleep(Duration::from_millis(40));
            self.tick();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::net::UdpSocket;
    use std::rc::Rc;

    const LEFT: Option<(Edge, u8)> = Some((Edge::Left, 1));
    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// 光标在边缘外启动的监听
    fn watcher(toml: &str) -> (Watcher, Rc<RefCell<Vec<String>>>) {
        let (mut w, log) = watcher_raw(toml);
        w.step(None, Instant::now());
        (w, log)
    }

    fn watcher_raw(toml: &str) -> (Watcher, Rc<RefCell<Vec<String>>>) {
        let mut cfg = Config::parse(&format!("{toml}\n[edges]\nleft = 1\n")).unwrap();
        cfg.peer_check = false; // 不要启动真实端口；下面按需注入测试用的 Peers
        let mut w = Watcher::new(cfg, HidApi::new().expect("hidapi"), false);
        w.quiet_until = Instant::now() - Duration::from_secs(60); // 测试里的时间由用例自己控制
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        w.notifier = Some(Box::new(move |_, text| l.borrow_mut().push(text.to_string())));
        (w, log)
    }

    fn with_peers(w: &mut Watcher, port: u16) {
        w.cfg.peer_check = true;
        w.peers = Some(Peers::start_on(port).expect("bind"));
    }

    // HidApi 在一个进程里只能存在一个，所以整个状态机放在同一个测试里按顺序跑
    #[test]
    fn state_machine() {
        let t0 = Instant::now();

        // 0. 启动时光标已经贴在边缘：必须先离开，否则一开机就误切
        let (mut w, _) = watcher_raw("");
        assert_eq!(w.step(LEFT, t0), None);
        assert_eq!(w.step(LEFT, t0 + MS(300)), None);
        assert_eq!(w.step(LEFT, t0 + MS(5000)), None, "没离开过，不触发");
        assert_eq!(w.step(None, t0 + MS(5100)), None);
        assert_eq!(w.step(LEFT, t0 + MS(5200)), None);
        assert_eq!(w.step(LEFT, t0 + MS(5500)), Some((Edge::Left, 1, false)), "离开再回来才触发");
        drop(w);

        // 1. 不检查对方在线：停够 dwell 就切
        let (mut w, log) = watcher("");
        assert_eq!(w.step(LEFT, t0), None);
        assert_eq!(w.step(LEFT, t0 + MS(100)), None, "没到 dwell");
        assert_eq!(w.step(LEFT, t0 + MS(300)), Some((Edge::Left, 1, false)));
        assert!(log.borrow().is_empty());
        assert_eq!(w.step(LEFT, t0 + MS(400)), None, "切完要先离开边缘");
        drop(w);

        // 2. 对方不在线 + 开启强制（默认不额外等待）：和普通切换一样，不弹窗，停够 dwell 就切
        let (mut w, log) = watcher("");
        with_peers(&mut w, 47720);
        assert_eq!(w.step(LEFT, t0), None);
        assert_eq!(w.step(LEFT, t0 + MS(100)), None, "没到 dwell");
        assert_eq!(w.step(LEFT, t0 + MS(300)), Some((Edge::Left, 1, true)));
        assert!(log.borrow().is_empty(), "强制切换不弹窗");
        drop(w);

        // 3. 配了额外等待（force_hold_ms = 500）时，等待期间离开边缘：计时作废，回来要重新等
        let (mut w, _) = watcher("force_hold_ms = 500");
        with_peers(&mut w, 47721);
        w.step(LEFT, t0);
        w.step(LEFT, t0 + MS(300));
        assert_eq!(w.step(None, t0 + MS(2000)), None);
        assert_eq!(w.step(LEFT, t0 + MS(2100)), None);
        assert_eq!(w.step(LEFT, t0 + MS(2400)), None);
        assert_eq!(w.step(LEFT, t0 + MS(2800)), None, "离开过，计时要重新开始");
        assert_eq!(w.step(LEFT, t0 + MS(5500)), Some((Edge::Left, 1, true)));
        drop(w);

        // 4. 对方不在线 + 关闭强制：静默取消，不弹窗，永远切不过去
        let (mut w, log) = watcher("force_switch = false");
        with_peers(&mut w, 47722);
        w.step(LEFT, t0);
        assert_eq!(w.step(LEFT, t0 + MS(300)), None);
        assert!(log.borrow().is_empty(), "静默取消不应弹窗");
        assert_eq!(w.step(LEFT, t0 + MS(10_000)), None, "贴再久也不切");
        // 离开再回来，仍然静默不切
        assert_eq!(w.step(None, t0 + MS(11_000)), None);
        w.step(LEFT, t0 + MS(12_000));
        assert_eq!(w.step(LEFT, t0 + MS(12_300)), None);
        assert!(log.borrow().is_empty());
        drop(w);

        // 5. 对方在线（收到了心跳）：正常切，不提示
        let (mut w, log) = watcher("");
        with_peers(&mut w, 47723);
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut pkt = b"EASYFLOW2".to_vec();
        pkt.extend_from_slice(&crate::peers::group_hash("").to_be_bytes());
        pkt.push(1);
        pkt.extend_from_slice(&7u64.to_be_bytes());
        sender.send_to(&pkt, "127.0.0.1:47723").unwrap();
        std::thread::sleep(MS(900));
        w.step(LEFT, t0);
        assert_eq!(w.step(LEFT, t0 + MS(300)), Some((Edge::Left, 1, false)));
        assert!(log.borrow().is_empty());
        drop(w);

        // 6. 等待强制期间，对方上线了：立刻正常切换（不再等满 3 秒）
        let (mut w, _) = watcher("force_hold_ms = 3000");
        with_peers(&mut w, 47724);
        w.step(LEFT, t0);
        assert_eq!(w.step(LEFT, t0 + MS(300)), None);
        sender.send_to(&pkt, "127.0.0.1:47724").unwrap();
        std::thread::sleep(MS(900));
        assert_eq!(w.step(LEFT, t0 + MS(1300)), Some((Edge::Left, 1, false)));
        drop(w);

        // 7. 心跳端口起不来（peers = None）：不做检查，直接放行
        let (mut w, _) = watcher("");
        w.cfg.peer_check = true;
        w.peers = None;
        w.step(LEFT, t0);
        assert_eq!(w.step(LEFT, t0 + MS(300)), Some((Edge::Left, 1, false)));
        drop(w);

        // 8. 对方在线但已锁屏 + 关闭强制：静默取消切换
        let (mut w, log) = watcher("force_switch = false");
        with_peers(&mut w, 47725);
        let mut locked_pkt = pkt.clone();
        locked_pkt.push(0x01); // FLAG_LOCKED
        sender.send_to(&locked_pkt, "127.0.0.1:47725").unwrap();
        std::thread::sleep(MS(900));
        w.step(LEFT, t0);
        assert_eq!(w.step(LEFT, t0 + MS(300)), None);
        assert!(log.borrow().is_empty(), "锁屏拦截应静默，不弹窗");
        // 对方解锁后（不再带 FLAG_LOCKED）：立刻恢复正常切换
        let mut unlocked_pkt = pkt.clone();
        unlocked_pkt.push(0x00);
        sender.send_to(&unlocked_pkt, "127.0.0.1:47725").unwrap();
        std::thread::sleep(MS(900));
        assert_eq!(w.step(None, t0 + MS(400)), None);
        w.step(LEFT, t0 + MS(2000));
        assert_eq!(w.step(LEFT, t0 + MS(2300)), Some((Edge::Left, 1, false)));
    }
}
