//! Logitech HID++ 2.0：发现设备并发送 ChangeHost (0x1814)。

use hidapi::{HidApi, HidDevice};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

pub static VERBOSE: AtomicBool = AtomicBool::new(false);
fn trace(dir: &str, b: &[u8]) {
    if VERBOSE.load(Ordering::Relaxed) {
        let hex: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
        crate::note!("    {dir} {}", hex.join(" "));
    }
}
use std::time::{Duration, Instant};

const LOGITECH: u16 = 0x046D;
/// 软件 ID（1..15，0 保留给设备通知）
const SWID: u8 = 0x0E;
const F_CHANGE_HOST: u16 = 0x1814;
const F_DEVICE_NAME: u16 = 0x0005;

pub struct Endpoint {
    dev: Rc<HidDevice>,
    /// 设备索引：蓝牙/USB 直连为 0xFF，接收器后面为 1..6
    pub idx: u8,
    feat: u8,
    pub name: String,
    pub nhosts: u8,
    /// 当前通道（0 起始）
    pub cur: u8,
}

enum Reply {
    Ok([u8; 20]),
    Err(#[allow(dead_code)] u8),
    Timeout,
}

fn call(
    dev: &HidDevice,
    idx: u8,
    feat: u8,
    func: u8,
    params: &[u8],
    timeout: Duration,
) -> Result<Reply, String> {
    let mut out = [0u8; 20];
    out[0] = 0x11;
    out[1] = idx;
    out[2] = feat;
    let fnb = (func << 4) | SWID;
    out[3] = fnb;
    out[4..4 + params.len()].copy_from_slice(params);
    trace("->", &out);
    let w = dev.write(&out).map_err(|e| e.to_string())?;
    if VERBOSE.load(Ordering::Relaxed) { crate::note!("    write ok: {w} bytes"); }

    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 64];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Reply::Timeout);
        }
        let n = dev
            .read_timeout(&mut buf, left.as_millis().max(1) as i32)
            .map_err(|e| e.to_string())?;
        if n < 7 {
            continue;
        }
        let r = &buf[..n];
        trace("<-", r);
        if (r[0] != 0x10 && r[0] != 0x11) || r[1] != idx {
            continue;
        }
        if r[2] == feat && r[3] == fnb {
            let mut o = [0u8; 20];
            let m = n.min(20);
            o[..m].copy_from_slice(&r[..m]);
            return Ok(Reply::Ok(o));
        }
        // HID++ 2.0 错误 (0xFF) / HID++ 1.0 错误 (0x8F)
        if (r[2] == 0xFF || r[2] == 0x8F) && r[3] == feat && r[4] == fnb {
            return Ok(Reply::Err(r[5]));
        }
    }
}

/// IRoot.GetFeature：返回 feature 在该设备上的索引（0 = 不支持）
fn feature_index(dev: &HidDevice, idx: u8, id: u16, to: Duration) -> Result<u8, String> {
    // 蓝牙鼠标刚从休眠唤醒时首包可能超时，多试几次
    for _ in 0..5 {
        match call(dev, idx, 0, 0, &id.to_be_bytes(), to.max(Duration::from_millis(250)))? {
            Reply::Ok(r) => return Ok(r[4]),
            Reply::Err(_) => return Ok(0),
            Reply::Timeout => {}
        }
    }
    Ok(0)
}

fn device_name(dev: &HidDevice, idx: u8) -> String {
    let to = Duration::from_millis(300);
    let f = match feature_index(dev, idx, F_DEVICE_NAME, to) {
        Ok(f) if f != 0 => f,
        _ => return String::from("(未知设备)"),
    };
    let count = match call(dev, idx, f, 0, &[], to) {
        Ok(Reply::Ok(r)) => r[4] as usize,
        _ => return String::from("(未知设备)"),
    };
    let mut name = Vec::new();
    while name.len() < count {
        match call(dev, idx, f, 1, &[name.len() as u8], to) {
            Ok(Reply::Ok(r)) => {
                let chunk: Vec<u8> = r[4..20].iter().copied().take_while(|b| *b != 0).collect();
                if chunk.is_empty() {
                    break;
                }
                name.extend(chunk);
            }
            _ => break,
        }
    }
    String::from_utf8_lossy(&name).into_owned()
}

/// 探测某个 HID 集合上的某个设备索引；Err = 该集合不可写（换下一个集合）
fn probe(dev: &Rc<HidDevice>, idx: u8) -> Result<Option<Endpoint>, String> {
    let quick = Duration::from_millis(150);
    let feat = feature_index(dev, idx, F_CHANGE_HOST, quick)?;
    if feat == 0 {
        return Ok(None);
    }
    let (nhosts, cur) = match call(dev, idx, feat, 0, &[], Duration::from_millis(300))? {
        Reply::Ok(r) => (r[4], r[5]),
        _ => return Ok(None),
    };
    Ok(Some(Endpoint {
        dev: dev.clone(),
        idx,
        feat,
        name: device_name(dev, idx),
        nhosts,
        cur,
    }))
}

/// 扫描所有支持 ChangeHost 的罗技设备
pub fn discover(api: &mut HidApi, verbose: bool) -> Vec<Endpoint> {
    let _ = api.refresh_devices();
    let mut found = Vec::new();
    let mut seen: Vec<std::ffi::CString> = Vec::new();

    for info in api.device_list() {
        let page = info.usage_page();
        if info.vendor_id() != LOGITECH || !(page == 0xFF00 || page == 0xFF43) {
            continue;
        }
        let path = info.path().to_owned();
        if seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());

        if verbose {
            crate::note!(
                "[扫描] pid={:04X} page={:04X} usage={:04X} {}",
                info.product_id(),
                page,
                info.usage(),
                path.to_string_lossy()
            );
        }
        let dev = match api.open_path(&path) {
            Ok(d) => Rc::new(d),
            Err(e) => {
                if verbose {
                    crate::note!("  打开失败: {e}");
                }
                continue;
            }
        };
        // 蓝牙直连只有 0xFF；接收器后面是 1..6，最后再试 0xFF（USB 直连）
        let idxs: &[u8] = if page == 0xFF43 {
            &[0xFF]
        } else {
            &[1, 2, 3, 4, 5, 6, 0xFF]
        };
        for &idx in idxs {
            match probe(&dev, idx) {
                Ok(Some(ep)) => found.push(ep),
                Ok(None) => {}
                Err(e) => {
                    if verbose {
                        crate::note!("  跳过该集合: {e}");
                    }
                    break;
                }
            }
        }
    }
    found
}

/// 把设备切到 `target`（1 起始）。成功发出不会有回复（设备已断开）。
/// 返回 (已发送的设备名, 已在目标通道/不支持而跳过的数量)
pub fn switch(eps: &[Endpoint], target: u8, only: &[String]) -> (Vec<String>, usize) {
    let mut sent = Vec::new();
    let mut skipped = 0;
    for ep in eps {
        if !only.is_empty() {
            let n = ep.name.to_lowercase();
            if !only.iter().any(|o| n.contains(&o.to_lowercase())) {
                continue;
            }
        }
        if target == 0 || target > ep.nhosts || ep.cur == target - 1 {
            skipped += 1;
            continue;
        }
        let mut out = [0u8; 20];
        out[0] = 0x11;
        out[1] = ep.idx;
        out[2] = ep.feat;
        out[3] = (1 << 4) | SWID; // function 1 = setCurrentHost
        out[4] = target - 1;
        if ep.dev.write(&out).is_ok() {
            sent.push(ep.name.clone());
        }
    }
    (sent, skipped)
}
