//! 本机剪切板读写、内容指纹、历史预览文字和缩略图缩放。

use super::{Payload, MAX_BYTES};
use arboard::{Clipboard, ImageData};

/// 最近邻缩小 RGBA，最长边不超过 `max_side`
pub(super) fn downscale_rgba(width: u32, height: u32, rgba: &[u8], max_side: u32) -> (u32, u32, Vec<u8>) {
    let long = width.max(height).max(1);
    let scale = (max_side as f32 / long as f32).min(1.0);
    let tw = ((width as f32 * scale).round() as u32).max(1);
    let th = ((height as f32 * scale).round() as u32).max(1);
    if tw == width && th == height {
        return (width, height, rgba.to_vec());
    }
    let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
    for y in 0..th {
        for x in 0..tw {
            let sx = (x as u64 * width as u64 / tw as u64) as u32;
            let sy = (y as u64 * height as u64 / th as u64) as u32;
            let si = ((sy * width + sx) * 4) as usize;
            let di = ((y * tw + x) * 4) as usize;
            if si + 4 <= rgba.len() {
                out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
            }
        }
    }
    (tw, th, out)
}

// ---- 编解码 / 读写 ----

pub(super) fn preview_text(t: &str) -> String {
    let flat: String = t.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    let flat = flat.trim();
    let mut out: String = flat.chars().take(80).collect();
    if flat.chars().count() > 80 {
        out.push('…');
    }
    out.replace('\t', " ")
}

pub(super) fn fingerprint(p: &Payload) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, b: u8| {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    match p {
        Payload::Text(t) => {
            feed(&mut h, 1);
            for b in t.as_bytes() {
                feed(&mut h, *b);
            }
        }
        Payload::Image { width, height, rgba } => {
            feed(&mut h, 2);
            for b in width.to_le_bytes() {
                feed(&mut h, b);
            }
            for b in height.to_le_bytes() {
                feed(&mut h, b);
            }
            // 大图只抽样，避免每次全量哈希
            let step = (rgba.len() / 4096).max(1);
            for (i, b) in rgba.iter().enumerate() {
                if i % step == 0 {
                    feed(&mut h, *b);
                }
            }
            feed(&mut h, (rgba.len() as u8).wrapping_add((rgba.len() >> 8) as u8));
        }
    }
    h
}

pub(super) fn read_local() -> Result<Option<Payload>, String> {
    let mut cb = Clipboard::new().map_err(|e| e.to_string())?;
    if let Ok(img) = cb.get_image() {
        let needed = (img.width as usize).saturating_mul(img.height as usize).saturating_mul(4);
        if needed == 0 {
            return Ok(None);
        }
        if needed > MAX_BYTES || img.bytes.len() < needed {
            return Err(format!("图片太大或数据不完整（约 {} 字节，上限 {MAX_BYTES}）", img.bytes.len()));
        }
        return Ok(Some(Payload::Image {
            width: img.width as u32,
            height: img.height as u32,
            rgba: img.bytes[..needed].to_vec(),
        }));
    }
    match cb.get_text() {
        Ok(t) if !t.is_empty() => {
            if t.len() > MAX_BYTES {
                return Err(format!("文字太长（{} 字节，上限 {MAX_BYTES}）", t.len()));
            }
            Ok(Some(Payload::Text(t)))
        }
        _ => Ok(None),
    }
}

pub(super) fn write_local(payload: &Payload) -> Result<(), String> {
    let mut cb = Clipboard::new().map_err(|e| e.to_string())?;
    match payload {
        Payload::Text(t) => cb.set_text(t.clone()).map_err(|e| e.to_string()),
        Payload::Image { width, height, rgba } => cb
            .set_image(ImageData {
                width: *width as usize,
                height: *height as usize,
                bytes: rgba.clone().into(),
            })
            .map_err(|e| e.to_string()),
    }
}