//! 光标贴边监听：命令行 `watch` 和托盘模式共用。

use crate::config::{Config, Edge};
use crate::{hidpp, platform};
use hidapi::HidApi;
use std::time::{Duration, Instant};

/// 发现设备并切换到指定通道，打印结果
pub fn do_switch(api: &mut HidApi, ch: u8, only: &[String], verbose: bool) {
    let eps = hidpp::discover(api, verbose);
    let (sent, skipped) = hidpp::switch(&eps, ch, only);
    if sent.is_empty() {
        if eps.is_empty() {
            println!("没有找到设备（鼠标可能不在这台电脑上）");
        } else if skipped > 0 {
            println!("设备已在通道 {ch}，或没有这个通道，无需切换");
        } else {
            println!("没有匹配 only 过滤条件的设备");
        }
    } else {
        println!("已切换到通道 {ch}: {}", sent.join(", "));
    }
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

pub struct Watcher {
    pub cfg: Config,
    pub api: HidApi,
    verbose: bool,
    /// 触发后必须先离开边缘才会再次触发
    armed: bool,
    held: Option<(Edge, Instant)>,
    quiet_until: Instant,
    first: bool,
}

impl Watcher {
    pub fn new(cfg: Config, api: HidApi, verbose: bool) -> Watcher {
        Watcher {
            cfg,
            api,
            verbose,
            armed: true,
            held: None,
            quiet_until: Instant::now(),
            first: true,
        }
    }

    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
        self.held = None;
        self.first = true;
    }

    /// 每 ~40ms 调用一次
    pub fn tick(&mut self) {
        let hit = platform::cursor().and_then(|(x, y)| zone(&self.cfg, x, y));

        if self.first {
            self.armed = hit.is_none(); // 启动时若已在边缘，先要求离开
            self.first = false;
        }
        let Some((edge, ch)) = hit else {
            self.armed = true;
            self.held = None;
            return;
        };
        if !self.armed || Instant::now() < self.quiet_until {
            return;
        }
        match self.held {
            Some((e, since)) if e == edge => {
                if since.elapsed() >= self.cfg.dwell {
                    println!("光标贴住 {} 边 -> 切换到通道 {ch}", edge.name());
                    do_switch(&mut self.api, ch, &self.cfg.only, self.verbose);
                    self.armed = false;
                    self.held = None;
                    self.quiet_until = Instant::now() + self.cfg.cooldown;
                }
            }
            _ => self.held = Some((edge, Instant::now())),
        }
    }

    pub fn run_forever(&mut self) -> ! {
        loop {
            std::thread::sleep(Duration::from_millis(40));
            self.tick();
        }
    }
}
