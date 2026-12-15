use crate::proto::*;
use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

pub type Handle = *mut c_void;
pub type Callback = unsafe extern "C" fn(Handle, u32, Handle, Handle) -> Handle;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Point {
    pub horizontal: f64,
    pub vertical: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Screen {
    origin: Point,
    width: f64,
    height: f64,
}

pub const SESSION: u32 = 1;
const CLICK_COUNT: u32 = 1;
const BUTTON: u32 = 3;
const DELTA_X: u32 = 4;
const DELTA_Y: u32 = 5;
const REPEAT: u32 = 8;
const KEYCODE: u32 = 9;
const LINE_VERTICAL: u32 = 11;
const LINE_HORIZONTAL: u32 = 12;
const SOURCE_USER_DATA: u32 = 42;
const POST_TAG: u64 = u64::from_be_bytes(*b"kopruS2a");
const CONTINUOUS: u32 = 88;
const PIXEL_VERTICAL: u32 = 96;
const PIXEL_HORIZONTAL: u32 = 97;
const SCROLL_PHASE: u32 = 99;
const MOMENTUM_PHASE: u32 = 123;
pub const HID: u32 = 0;

#[repr(C)]
pub struct Timebase {
    numer: u32,
    denom: u32,
}

impl Timebase {
    pub fn system() -> io::Result<Self> {
        extern "C" {
            fn mach_timebase_info(info: *mut Timebase) -> i32;
        }
        let mut info = Self { numer: 0, denom: 0 };
        if unsafe { mach_timebase_info(&mut info) } != 0 || info.numer == 0 || info.denom == 0 {
            return Err(io::Error::other("cannot read the Mach clock timebase"));
        }
        Ok(info)
    }

    // The M3's HID tap can report raw Mach ticks. Session and synthesized
    // events may already be in nanoseconds. Both clocks start at boot.
    // Use the local acknowledgment time only to distinguish the units.
    pub fn event_ns(&self, stamp: u64, arrival: u64) -> u64 {
        let scaled = u128::from(stamp) * u128::from(self.numer) / u128::from(self.denom);
        match u64::try_from(scaled) {
            Ok(ns) if ns.abs_diff(arrival) < stamp.abs_diff(arrival) => ns,
            _ => stamp,
        }
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGPreflightPostEventAccess() -> bool;
    fn CGSessionCopyCurrentDictionary() -> Handle;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> Screen;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
    pub fn CGWarpMouseCursorPosition(point: Point) -> i32;
    fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    fn CGEventCreate(source: Handle) -> Handle;
    fn CGEventGetTimestamp(event: Handle) -> u64;
    fn CGEventGetLocation(event: Handle) -> Point;
    fn CGEventGetFlags(event: Handle) -> u64;
    fn CGEventGetIntegerValueField(event: Handle, field: u32) -> i64;
    fn CGEventSetIntegerValueField(event: Handle, field: u32, value: i64);
    fn CGEventSetFlags(event: Handle, flags: u64);
    fn CGEventSetType(event: Handle, kind: u32);
    fn CGEventSetLocation(event: Handle, point: Point);
    fn CGEventCreateKeyboardEvent(source: Handle, key: u16, down: bool) -> Handle;
    fn CGEventCreateMouseEvent(source: Handle, kind: u32, point: Point, button: u32) -> Handle;
    fn CGEventCreateScrollWheelEvent2(
        source: Handle,
        units: u32,
        wheels: u32,
        vertical: i32,
        horizontal: i32,
        third: i32,
    ) -> Handle;
    #[cfg(not(test))]
    fn CGEventPost(location: u32, event: Handle);
    fn CGEventTapCreate(
        location: u32,
        place: u32,
        options: u32,
        mask: u64,
        callback: Callback,
        data: Handle,
    ) -> Handle;
    pub fn CGEventTapEnable(tap: Handle, enabled: bool);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRelease(value: Handle);
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

pub fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

pub fn interactive() -> io::Result<()> {
    unsafe {
        let status =
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
    }
    signals()
}

pub fn signals() -> io::Result<()> {
    unsafe {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            if libc::signal(signal, stop as *const () as _) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

pub fn check(capture: bool) -> io::Result<()> {
    unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() {
            return Err(io::Error::other(
                "no graphical session; run in the logged-in user's Terminal",
            ));
        }
        CFRelease(session);
        let accessibility = AXIsProcessTrusted() != 0 && CGPreflightPostEventAccess();
        let monitoring = capture && CGPreflightListenEventAccess();
        eprintln!("Accessibility={accessibility}");
        if capture {
            eprintln!("Input Monitoring={monitoring}");
        }
        if !accessibility || (capture && !monitoring) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                "stop: grant the missing permissions in System Settings > Privacy & Security, then relaunch (see README)"));
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct SecureInput(bool);

impl SecureInput {
    pub fn enabled(&mut self) -> bool {
        let enabled = unsafe { IsSecureEventInputEnabled() != 0 };
        if enabled != self.0 {
            eprintln!(
                "Secure Input {}",
                if enabled {
                    "on: returning control"
                } else {
                    "off"
                }
            );
            self.0 = enabled;
        }
        enabled
    }
}

impl Screen {
    const INSET: f64 = 8.0;

    #[cfg(test)]
    pub fn test(width: u16, height: u16) -> Self {
        Self {
            origin: Point::default(),
            width: f64::from(width),
            height: f64::from(height),
        }
    }

    pub fn main() -> io::Result<Self> {
        let screen = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        if !(16.0..=65535.0).contains(&screen.width) || !(2.0..=65535.0).contains(&screen.height) {
            return Err(io::Error::other("no usable main display"));
        }
        Ok(screen)
    }

    fn right(&self) -> f64 {
        self.origin.horizontal + self.width - 1.0
    }

    fn inset(&self, edge: Edge) -> f64 {
        match edge {
            Edge::Left => self.origin.horizontal + Self::INSET,
            Edge::Right => self.right() - Self::INSET,
        }
    }

    // The tap excludes our posts before this check. A warp or continued
    // outward movement immediately after returning cannot arm another entry.
    pub fn rearmed(&self, point: Point, input: Input, edge: Edge) -> bool {
        input.is_motion()
            && match edge {
                Edge::Left => input.first > 0 && point.horizontal >= self.inset(edge),
                Edge::Right => input.first < 0 && point.horizontal <= self.inset(edge),
            }
    }

    pub fn entry(&self, point: Point, input: Input, edge: Edge) -> Option<u16> {
        let outward = match edge {
            Edge::Left => input.first < 0 && point.horizontal <= self.origin.horizontal + 0.5,
            Edge::Right => input.first > 0 && point.horizontal >= self.right() - 0.5,
        };
        if input.kind != MOVE || !outward {
            return None;
        }
        let fraction = (point.vertical - self.origin.vertical) / (self.height - 1.0);
        Some((fraction.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16)
    }

    pub fn dimensions(self) -> (u16, u16) {
        (self.width as u16, self.height as u16)
    }

    pub fn arrival(self, row: u16, edge: Edge) -> Point {
        self.location(Motion::arrival(self.dimensions(), row, edge))
    }

    pub fn location(self, target: Motion) -> Point {
        Point {
            horizontal: self.origin.horizontal + f64::from(target.x),
            vertical: self.origin.vertical + f64::from(target.y),
        }
    }

    pub fn motion(&self, point: &mut Point, input: Input, edge: Edge) -> bool {
        let right = self.right();
        point.horizontal =
            (point.horizontal + f64::from(input.first)).clamp(self.origin.horizontal, right);
        point.vertical = (point.vertical + f64::from(input.second)).clamp(
            self.origin.vertical,
            self.origin.vertical + self.height - 1.0,
        );
        match edge {
            Edge::Left => input.first < 0 && point.horizontal <= self.origin.horizontal,
            Edge::Right => input.first > 0 && point.horizontal >= right,
        }
    }
}

// Seed the physical button mask if capture begins or resumes mid-drag.
// Core Graphics uses state ID 1 for kCGEventSourceStateHIDSystemState.
pub fn hardware_buttons() -> u32 {
    (0..32).fold(0, |mask, button| {
        mask | (u32::from(unsafe { CGEventSourceButtonState(1, button) }) << button)
    })
}

pub fn cursor_position() -> Option<Point> {
    unsafe {
        let event = CGEventCreate(null_mut());
        if event.is_null() {
            return None;
        }
        let point = CGEventGetLocation(event);
        CFRelease(event);
        Some(point)
    }
}

// The two-way tests exercise the real tap callback without hiding or
// warping the desktop cursor. Legacy ignored desktop tests still park it.
#[cfg(test)]
thread_local! {
    pub static SIMULATED: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
}

pub struct Parked {
    display: u32,
    restore: Point,
    samples: u64,
    max_drift: f64,
}

impl Parked {
    pub fn new(mut point: Point, edge: Edge) -> io::Result<Self> {
        #[cfg(test)]
        if SIMULATED.get() {
            return Ok(Self {
                display: 0,
                restore: point,
                samples: 0,
                max_drift: 0.0,
            });
        }
        unsafe {
            let display = CGMainDisplayID();
            point.horizontal = CGDisplayBounds(display).inset(edge);
            point.vertical = point.vertical.round();
            if CGDisplayHideCursor(display) != 0 {
                return Err(io::Error::other("cannot hide cursor"));
            }
            let mut guard = Self {
                display,
                restore: point,
                samples: 0,
                max_drift: 0.0,
            };
            if CGAssociateMouseAndMouseCursorPosition(0) != 0 || !guard.pin() {
                return Err(io::Error::other("cannot park cursor"));
            }
            guard.sample("before");
            Ok(guard)
        }
    }

    // Disassociation depends on the foreground app. A Terminal child cannot
    // rely on it alone. Warping does not enqueue another mouse event.
    pub fn pin(&self) -> bool {
        #[cfg(test)]
        if self.display == 0 {
            return true;
        }
        unsafe { CGWarpMouseCursorPosition(self.restore) == 0 }
    }

    // Read the system cursor, not the incoming event's proposed location.
    // Allocate a snapshot only at the boundaries and the existing 1 Hz tick.
    pub fn sample(&mut self, phase: &str) {
        #[cfg(test)]
        if self.display == 0 {
            return;
        }
        let Some(point) = cursor_position() else {
            eprintln!("cursor {phase}: location unavailable");
            return;
        };
        let dx = point.horizontal - self.restore.horizontal;
        let dy = point.vertical - self.restore.vertical;
        self.max_drift = self.max_drift.max(dx.hypot(dy));
        self.samples += 1;
        if phase != "during" {
            eprintln!(
                "cursor {phase}: offset=({dx:.2},{dy:.2}) points samples={} max_drift={:.2}",
                self.samples, self.max_drift
            );
        }
    }
}

impl Drop for Parked {
    fn drop(&mut self) {
        #[cfg(test)]
        if self.display == 0 {
            return;
        }
        self.sample("after");
        unsafe {
            CGWarpMouseCursorPosition(self.restore);
            CGAssociateMouseAndMouseCursorPosition(1);
            CGDisplayShowCursor(self.display);
        }
    }
}

pub unsafe fn create_tap(callback: Callback, data: Handle, mask: u64, location: u32) -> Handle {
    CGEventTapCreate(location, 0, 0, mask, callback, data)
}

pub unsafe fn read(kind: u8, event: Handle) -> (Input, Point, u64) {
    let field = |key| CGEventGetIntegerValueField(event, key) as i32;
    let flags = CGEventGetFlags(event);
    let input = if kind == SCROLL {
        // Preserve zero-delta begin/end events. A momentum tail is part of
        // the original gesture even after the fingers have lifted.
        let phase = field(SCROLL_PHASE) as u8 & 0x8f;
        let momentum = field(MOMENTUM_PHASE) as u8 & 3;
        let wheel = field(CONTINUOUS) == 0 && phase == 0 && momentum == 0;
        let (first, second) = if wheel {
            (field(LINE_VERTICAL), field(LINE_HORIZONTAL))
        } else {
            (field(PIXEL_VERTICAL), field(PIXEL_HORIZONTAL))
        };
        Input {
            kind,
            first,
            second,
            flags,
        }
        .with_scroll(Scroll {
            phase,
            momentum,
            wheel,
        })
    } else {
        let (first, second) = match kind {
            MOVE | LEFT_DRAG | RIGHT_DRAG | OTHER_DRAG => (field(DELTA_X), field(DELTA_Y)),
            KEY_DOWN | KEY_UP => (field(KEYCODE), field(REPEAT)),
            FLAGS => (field(KEYCODE), 0),
            _ => (field(BUTTON), field(CLICK_COUNT)),
        };
        Input {
            kind,
            first,
            second,
            flags,
        }
    };
    (input, CGEventGetLocation(event), CGEventGetTimestamp(event))
}

pub fn pressed(input: Input) -> bool {
    if input.kind != FLAGS {
        return matches!(input.kind, KEY_DOWN | LEFT_DOWN | RIGHT_DOWN | OTHER_DOWN);
    }
    let bit = match input.first {
        54 | 55 => 20,
        56 | 60 => 17,
        57 => 16,
        58 | 61 => 19,
        59 | 62 => 18,
        63 => 23,
        _ => return false,
    };
    input.flags & (1 << bit) != 0
}

pub fn create_event(input: Input, point: Point, other_button: u32) -> io::Result<Handle> {
    unsafe {
        let event = match input.kind {
            KEY_DOWN | KEY_UP | FLAGS => {
                CGEventCreateKeyboardEvent(null_mut(), input.first as u16, pressed(input))
            }
            SCROLL => {
                let units = u32::from(input.scroll().wheel);
                CGEventCreateScrollWheelEvent2(null_mut(), units, 2, input.first, input.second, 0)
            }
            kind => {
                let button = match kind {
                    MOVE | LEFT_DRAG => 0,
                    RIGHT_DRAG => 1,
                    OTHER_DRAG => other_button,
                    _ => input.first as u32,
                };
                CGEventCreateMouseEvent(null_mut(), kind.into(), point, button)
            }
        };
        if event.is_null() {
            return Err(io::Error::other("cannot create input event"));
        }
        match input.kind {
            KEY_DOWN | KEY_UP => CGEventSetIntegerValueField(event, REPEAT, input.second.into()),
            FLAGS => CGEventSetType(event, FLAGS.into()),
            SCROLL => {
                let scroll = input.scroll();
                CGEventSetLocation(event, point);
                CGEventSetIntegerValueField(event, SCROLL_PHASE, scroll.phase.into());
                CGEventSetIntegerValueField(event, MOMENTUM_PHASE, scroll.momentum.into());
            }
            MOVE | LEFT_DRAG | RIGHT_DRAG | OTHER_DRAG => {
                CGEventSetIntegerValueField(event, DELTA_X, input.first.into());
                CGEventSetIntegerValueField(event, DELTA_Y, input.second.into());
            }
            _ => CGEventSetIntegerValueField(event, CLICK_COUNT, input.second.into()),
        }
        CGEventSetFlags(event, input.event_flags());
        Ok(event)
    }
}

pub unsafe fn ours(event: Handle) -> bool {
    !event.is_null() && CGEventGetIntegerValueField(event, SOURCE_USER_DATA) as u64 == POST_TAG
}

pub fn create_post_event(input: Input, point: Point, other_button: u32) -> io::Result<Handle> {
    let event = create_event(input, point, other_button)?;
    unsafe { CGEventSetIntegerValueField(event, SOURCE_USER_DATA, POST_TAG as i64) };
    Ok(event)
}

pub fn post(input: Input, point: Point, other_button: u32) -> io::Result<()> {
    let event = create_post_event(input, point, other_button)?;
    unsafe {
        #[cfg(not(test))]
        CGEventPost(HID, event);
        // Never send a unit test keystroke or click to the real desktop.
        #[cfg(test)]
        {
            assert!(ours(event));
            assert_eq!(read(input.kind, event).0, input);
        }
        CFRelease(event);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_survives_capture_transport_and_reconstruction() {
        // Exercise Core Graphics in memory, without installing a tap or posting.
        let flags = 1 << 17; // Shift
        for (vertical, horizontal, phase, momentum, wheel) in [
            (0, 0, 128, 0, false),
            (-12, 7, 1, 0, false),
            (1, -3, 2, 0, false),
            (0, 0, 4, 0, false),
            (-4, 6, 0, 1, false),
            (3, -1, 0, 2, false),
            (0, 0, 0, 3, false),
            (-1, 2, 0, 0, true),
            (3, -1, 0, 0, true),
        ] {
            let scroll = Scroll {
                phase,
                momentum,
                wheel,
            };
            let input = Input {
                kind: SCROLL,
                first: vertical,
                second: horizontal,
                flags,
            }
            .with_scroll(scroll);
            let event = create_event(input, Point::default(), 0).unwrap();
            let captured = unsafe {
                assert!(!ours(event));
                let result = read(SCROLL, event).0;
                CFRelease(event);
                result
            };
            assert_eq!(captured, input);
            let packet = Packet {
                token: 1,
                seq: 1,
                stamp: 1,
                body: Body::Input(captured, Motion::default()),
            };
            let Body::Input(decoded, _) = Packet::decode(&packet.encode()).unwrap().body else {
                panic!("expected scroll input");
            };
            assert_eq!(decoded, input);
            let event = create_post_event(decoded, Point::default(), 0).unwrap();
            unsafe {
                assert!(ours(event));
                let field = |key| CGEventGetIntegerValueField(event, key);
                assert_eq!(field(CONTINUOUS), i64::from(!wheel));
                if wheel {
                    assert_eq!(field(LINE_VERTICAL), i64::from(vertical));
                    assert_eq!(field(LINE_HORIZONTAL), i64::from(horizontal));
                }
                assert_eq!(field(SCROLL_PHASE), i64::from(phase));
                assert_eq!(field(MOMENTUM_PHASE), i64::from(momentum));
                assert_eq!(CGEventGetFlags(event), flags);
                CFRelease(event);
            }
        }
    }

    #[test]
    fn only_posted_input_has_the_echo_tag() {
        for kind in [MOVE, LEFT_DOWN, LEFT_DRAG, LEFT_UP, KEY_DOWN, KEY_UP, FLAGS] {
            let input = Input {
                kind,
                first: if kind == FLAGS { 55 } else { 0 },
                second: 0,
                flags: 0,
            };
            let original = create_event(input, Point::default(), 0).unwrap();
            let posted = create_post_event(input, Point::default(), 0).unwrap();
            unsafe {
                assert!(!ours(original));
                assert!(ours(posted));
                CFRelease(original);
                CFRelease(posted);
            }
        }
    }

    #[test]
    fn event_time_preserves_nanoseconds_and_converts_hid_ticks() {
        let clock = Timebase {
            numer: 125,
            denom: 3,
        };
        let arrival = 4_659_424_000_500_000;
        let ns = 4_659_424_000_000_000;
        assert_eq!(clock.event_ns(111_826_176_000_000, arrival), ns);
        assert_eq!(clock.event_ns(ns, arrival), ns);
        assert_eq!(clock.event_ns(0, arrival), 0);
    }

    #[test]
    fn both_edges_require_outward_entry_and_inward_rearming() {
        let screen = Screen::test(100, 101);
        for (edge, x, dx) in [(Edge::Left, 0.0, -1), (Edge::Right, 99.0, 1)] {
            let boundary = Point {
                horizontal: x,
                vertical: 0.0,
            };
            let outward = Input {
                kind: MOVE,
                first: dx,
                second: -200,
                flags: 0,
            };
            let inward = Input {
                first: -dx,
                ..outward
            };
            assert_eq!(screen.entry(boundary, inward, edge), None);
            assert_eq!(screen.entry(boundary, outward, edge), Some(0));
            let mut point = screen.arrival(u16::MAX, edge);
            assert_eq!(point.vertical, 100.0);
            assert_eq!(screen.entry(point, outward, edge), None);
            assert!(!screen.motion(&mut point, inward, edge));
            assert_eq!(point.vertical, 0.0);
            assert!(screen.motion(
                &mut point,
                Input {
                    first: dx * 100,
                    ..outward
                },
                edge
            ));
            assert_eq!(point, boundary);
            point.horizontal = x - f64::from(dx) * 7.0;
            assert!(!screen.rearmed(point, inward, edge));
            point.horizontal = x - f64::from(dx) * 8.0;
            assert_eq!(point.horizontal, screen.inset(edge));
            assert!(!screen.rearmed(point, outward, edge));
            assert!(screen.rearmed(point, inward, edge));
        }
    }
}
