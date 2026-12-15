//! Desktop snapshots and change notifications. Only the run loop reads geometry.
use crate::layout::{Desktop, Display, MAX_DISPLAYS};
use crate::mac::{CGDisplayBounds, Handle};
use std::ffi::c_char;
use std::io;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

#[repr(C)]
struct Size {
    width: f64,
    height: f64,
}

type Callback = extern "C" fn(u32, u32, Handle);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayScreenSize(id: u32) -> Size;
    fn CGDisplayRotation(id: u32) -> f64;
    fn CGDisplayMirrorsDisplay(id: u32) -> u32;
    fn CGDisplayIsBuiltin(id: u32) -> u32;
    fn CGDisplayVendorNumber(id: u32) -> u32;
    fn CGDisplayModelNumber(id: u32) -> u32;
    fn CGDisplayRegisterReconfigurationCallback(callback: Callback, data: Handle) -> i32;
    fn CGDisplayRemoveReconfigurationCallback(callback: Callback, data: Handle) -> i32;
}

// The single run loop owns the registration. A late callback never dereferences
// the endpoint or a pointer to a previously dropped registration.
static CHANGED: AtomicBool = AtomicBool::new(false);
static REGISTERED: AtomicBool = AtomicBool::new(false);

extern "C" fn reconfigured(_: u32, flags: u32, _: Handle) {
    const BEGIN_CONFIGURATION: u32 = 1;
    if flags & BEGIN_CONFIGURATION == 0 {
        CHANGED.store(true, Ordering::Release);
    }
}

pub struct Watch(());

impl Watch {
    pub fn register() -> io::Result<Self> {
        if REGISTERED.swap(true, Ordering::AcqRel) {
            return Err(io::Error::other("display watch already registered"));
        }
        let error = unsafe { CGDisplayRegisterReconfigurationCallback(reconfigured, null_mut()) };
        if error != 0 {
            REGISTERED.store(false, Ordering::Release);
            return Err(io::Error::other(format!("display watch failed ({error})")));
        }
        Ok(Self(()))
    }

    pub fn changed(&self) -> bool {
        CHANGED.swap(false, Ordering::AcqRel)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe { CGDisplayRemoveReconfigurationCallback(reconfigured, null_mut()) };
        REGISTERED.store(false, Ordering::Release);
    }
}

pub fn active() -> io::Result<Desktop> {
    // An extra slot distinguishes a complete list from a truncated snapshot.
    let mut ids = [0; MAX_DISPLAYS + 1];
    let mut count = 0;
    let error = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if error != 0 || count == 0 || count as usize > MAX_DISPLAYS {
        return Err(io::Error::other(format!(
            "cannot read active displays (status {error}, count {count})"
        )));
    }
    let mut displays = Vec::with_capacity(count as usize);
    for &id in &ids[..count as usize] {
        if unsafe { CGDisplayMirrorsDisplay(id) } != 0 {
            continue;
        }
        let rect = unsafe { CGDisplayBounds(id) };
        if !(16.0..=65535.0).contains(&rect.width) || !(2.0..=65535.0).contains(&rect.height) {
            return Err(io::Error::other("display changed during enumeration"));
        }
        let mut size = unsafe { CGDisplayScreenSize(id) };
        // Some displays already report the rotated physical dimensions.
        if unsafe { CGDisplayRotation(id) }.rem_euclid(180.0) == 90.0
            && (rect.width > rect.height) != (size.width > size.height)
        {
            std::mem::swap(&mut size.width, &mut size.height);
        }
        displays.push(Display {
            id,
            x: rect.origin.horizontal.round() as i32,
            y: rect.origin.vertical.round() as i32,
            width: rect.width.round() as u16,
            height: rect.height.round() as u16,
            mm_width: size.width.round() as u16,
            mm_height: size.height.round() as u16,
            name: model_name(id),
        });
    }
    Desktop::new(displays)
}

fn model_name(id: u32) -> [u8; 32] {
    let mut name = [0; 32];
    let label = if unsafe { CGDisplayIsBuiltin(id) } != 0 {
        "Built-in display".to_owned()
    } else {
        let vendor = unsafe { CGDisplayVendorNumber(id) };
        if let Some(model) = screen_model(id, vendor) {
            return model;
        }
        let model = unsafe { CGDisplayModelNumber(id) };
        format!("Display {vendor:04X}:{model:04X}")
    };
    name[..label.len()].copy_from_slice(label.as_bytes());
    name
}

// NSScreen supplies the model label only. Its frames use a different origin
// from Core Graphics. Never send serial numbers or arbitrary device labels.
#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Handle;
    fn objc_autoreleasePoolPush() -> Handle;
    fn objc_autoreleasePoolPop(pool: Handle);
    fn sel_registerName(name: *const c_char) -> Handle;
    fn class_respondsToSelector(class: Handle, selector: Handle) -> bool;
    fn objc_msgSend(receiver: Handle, selector: Handle) -> Handle;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: Handle) -> isize;
    fn CFArrayGetValueAtIndex(array: Handle, index: isize) -> Handle;
    fn CFStringGetCString(string: Handle, buf: *mut c_char, size: isize, encoding: u32) -> u8;
}

// A nearby device can advertise a personal name as its screen label. Only use
// a manufacturer followed by a model code, e.g. "DELL P2717H", when the first
// three letters match the monitor's packed three-letter EDID vendor code.
fn is_model(buf: &[u8; 32], vendor: u32) -> bool {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let Ok(label) = std::str::from_utf8(&buf[..end]) else {
        return false;
    };
    let Some((brand, model)) = label.split_once(' ') else {
        return false;
    };
    brand.len() >= 3
        && brand.bytes().all(|b| b.is_ascii_uppercase())
        && brand
            .bytes()
            .take(3)
            .fold(0u32, |v, b| (v << 5) | u32::from(b - b'A' + 1))
            == vendor
        && model.bytes().any(|b| b.is_ascii_uppercase())
        && model.bytes().any(|b| b.is_ascii_digit())
        && model
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
        && buf[end..].iter().all(|&b| b == 0)
}

fn screen_model(id: u32, vendor: u32) -> Option<[u8; 32]> {
    // NSScreen.CGDirectDisplayID is available from macOS 26. The older
    // systems and background tests can still use the vendor/product code.
    unsafe {
        let class = objc_getClass(c"NSScreen".as_ptr());
        let display_id = sel_registerName(c"CGDirectDisplayID".as_ptr());
        if libc::pthread_main_np() == 0 || !class_respondsToSelector(class, display_id) {
            return None;
        }
        // The display ID accessor returns a uint32_t, unlike the two
        // Objective-C object getters used below.
        let get_id: unsafe extern "C" fn(Handle, Handle) -> u32 =
            std::mem::transmute(objc_msgSend as *const ());
        let pool = objc_autoreleasePoolPush();
        let screens = objc_msgSend(class, sel_registerName(c"screens".as_ptr()));
        let mut model = None;
        if !screens.is_null() {
            for index in 0..CFArrayGetCount(screens) {
                let screen = CFArrayGetValueAtIndex(screens, index);
                if get_id(screen, display_id) != id {
                    continue;
                }
                let text = objc_msgSend(screen, sel_registerName(c"localizedName".as_ptr()));
                const UTF8: u32 = 0x0800_0100;
                let mut buf = [0u8; 32];
                if !text.is_null()
                    && CFStringGetCString(text, buf.as_mut_ptr().cast(), 32, UTF8) != 0
                    && is_model(&buf, vendor)
                {
                    model = Some(buf);
                }
                break;
            }
        }
        objc_autoreleasePoolPop(pool);
        model
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_monitor_model_can_replace_the_product_code() {
        let name = |s: &str| {
            let mut buf = [0; 32];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            buf
        };
        assert!(is_model(&name("DELL P2717H"), 0x10ac));
        assert!(!is_model(&name("DELL P2717H"), 0x1234));
        assert!(!is_model(&name("DELL P2717H (2)"), 0x10ac));
        assert!(!is_model(&name("Office iPad 2"), 0x10ac));
        assert!(!is_model(&name("DELL P2717H\0trailing"), 0x10ac));
    }
}
