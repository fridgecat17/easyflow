//! macOS：只反转“鼠标滚轮”的滚动方向，触控板不受影响。
//!
//! 原理：用事件拦截（CGEventTap）截住滚动事件。触控板 / Magic Mouse 的滚动事件是
//! “连续”的（isContinuous = 1），普通滚轮鼠标是逐格的（isContinuous = 0），
//! 只对后者取反。需要“辅助功能”权限，因为要修改事件。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

type CFRef = *mut c_void;
type TapCallback = extern "C" fn(proxy: CFRef, ty: u32, event: CFRef, user: CFRef) -> CFRef;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: TapCallback, user: CFRef) -> CFRef;
    fn CGEventTapEnable(tap: CFRef, enable: bool);
    fn CGEventGetIntegerValueField(e: CFRef, field: u32) -> i64;
    fn CGEventSetIntegerValueField(e: CFRef, field: u32, v: i64);
    fn CGEventGetDoubleValueField(e: CFRef, field: u32) -> f64;
    fn CGEventSetDoubleValueField(e: CFRef, field: u32, v: f64);
    fn AXIsProcessTrustedWithOptions(opts: CFRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFRef;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: CFRef, port: CFRef, order: isize) -> CFRef;
    fn CFRunLoopGetMain() -> CFRef;
    fn CFRunLoopAddSource(rl: CFRef, src: CFRef, mode: CFRef);
    fn CFDictionaryCreate(
        alloc: CFRef,
        keys: *const CFRef,
        values: *const CFRef,
        n: isize,
        key_cb: *const c_void,
        val_cb: *const c_void,
    ) -> CFRef;
    fn CFRelease(cf: *const c_void);
    static kCFRunLoopCommonModes: CFRef;
    static kCFBooleanTrue: CFRef;
    static kCFTypeDictionaryKeyCallBacks: [u8; 0];
    static kCFTypeDictionaryValueCallBacks: [u8; 0];
}

const SCROLL_WHEEL: u32 = 22; // kCGEventScrollWheel
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER: u32 = 0xFFFF_FFFF;

const IS_CONTINUOUS: u32 = 88;
const DELTA_AXIS_1: u32 = 11;
const FIXED_DELTA_AXIS_1: u32 = 93;
const POINT_DELTA_AXIS_1: u32 = 96;

/// 是否反转（回调里读）
static REVERSE: AtomicBool = AtomicBool::new(false);
/// 用户是否想要这个功能（权限还没给时，定时重试创建）
static WANT: AtomicBool = AtomicBool::new(false);
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

extern "C" fn callback(_proxy: CFRef, ty: u32, event: CFRef, _user: CFRef) -> CFRef {
    if ty == TAP_DISABLED_BY_TIMEOUT || ty == TAP_DISABLED_BY_USER {
        let tap = TAP.load(Ordering::Relaxed);
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
        return event;
    }
    if ty == SCROLL_WHEEL && REVERSE.load(Ordering::Relaxed) {
        unsafe {
            // 只处理滚轮（逐格）；触控板 / Magic Mouse 是连续滚动，原样放行
            if CGEventGetIntegerValueField(event, IS_CONTINUOUS) == 0 {
                // 必须先把三个原始值都读出来：改“行”增量时，系统会自动重算像素增量，
                // 如果边改边读，会把重算后的值又取反一次，等于没改
                let line = CGEventGetIntegerValueField(event, DELTA_AXIS_1);
                let point = CGEventGetIntegerValueField(event, POINT_DELTA_AXIS_1);
                let fixed = CGEventGetDoubleValueField(event, FIXED_DELTA_AXIS_1);
                CGEventSetIntegerValueField(event, DELTA_AXIS_1, -line);
                // 再把像素增量写回“原值的相反数”，保持平滑滚动的幅度，三者方向一致
                CGEventSetIntegerValueField(event, POINT_DELTA_AXIS_1, -point);
                CGEventSetDoubleValueField(event, FIXED_DELTA_AXIS_1, -fixed);
            }
        }
    }
    event
}

/// 是否已获得“辅助功能”权限；`prompt` 为 true 时顺便弹出系统授权提示
pub fn trusted(prompt: bool) -> bool {
    unsafe {
        if !prompt {
            return AXIsProcessTrustedWithOptions(std::ptr::null_mut());
        }
        let keys = [kAXTrustedCheckOptionPrompt];
        let vals = [kCFBooleanTrue];
        let d = CFDictionaryCreate(
            std::ptr::null_mut(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            kCFTypeDictionaryKeyCallBacks.as_ptr() as *const c_void,
            kCFTypeDictionaryValueCallBacks.as_ptr() as *const c_void,
        );
        let ok = AXIsProcessTrustedWithOptions(d);
        CFRelease(d);
        ok
    }
}

fn create_tap() -> bool {
    if !TAP.load(Ordering::Relaxed).is_null() {
        return true;
    }
    unsafe {
        // kCGSessionEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault（可修改事件）
        let tap = CGEventTapCreate(1, 0, 0, 1u64 << SCROLL_WHEEL, callback, std::ptr::null_mut());
        if tap.is_null() {
            return false;
        }
        let src = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        TAP.store(tap, Ordering::Relaxed);
        true
    }
}

/// 开 / 关“鼠标滚轮反转”。返回 false 表示开启失败（通常是没有辅助功能权限）。
/// 开启时若没权限，会弹出系统授权提示。
pub fn set_reverse(on: bool) -> bool {
    WANT.store(on, Ordering::Relaxed);
    if !on {
        REVERSE.store(false, Ordering::Relaxed);
        return true;
    }
    trusted(true);
    let ok = create_tap();
    REVERSE.store(ok, Ordering::Relaxed);
    ok
}

/// 授权前开启失败的话，每隔一会儿重试一次（用户授权后无需重启）
pub fn retry() {
    if WANT.load(Ordering::Relaxed) && !REVERSE.load(Ordering::Relaxed) && trusted(false) && create_tap() {
        REVERSE.store(true, Ordering::Relaxed);
    }
}
