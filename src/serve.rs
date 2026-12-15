use crate::bench::{InputCounts, Timings};
use crate::client::{self, Receiver};
use crate::edge::{Resistance, Settings, COOLDOWN};
use crate::mac::{self, Handle, Parked, Point, Screen, SecureInput};
use crate::proto::{Body, Edge, Input, Motion, Packet, INPUTS, KEY_DOWN, MOVE, SCROLL};
use crate::transport::{nonce, now, receive, SILENCE, TICK};
use crate::wifi::{broadcast, Options, Schedule};
use std::collections::VecDeque;
use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

const ESCAPE_MODIFIERS: u64 = 0x1c0000;
const KEY_K: i32 = 40;

// Keep tap callbacks, ownership arbitration and UDP dispatch on one run loop.
// A crossing waits for Enter ACK 0 before sending any user input.
const MAX_PENDING: usize = 256;

struct Endpoint {
    symmetric: bool,
    receiver: Receiver,
    armed: bool,
    gate: Resistance,
    ready_path: Option<(usize, Body)>,
    pending: VecDeque<(Input, u64, u64)>,
    paths: Vec<UdpSocket>,
    schedule: Schedule,
    screen: Screen,
    edge: Edge,
    taps: [Handle; 2],
    secure: SecureInput,
    cursor: Option<Parked>,
    captured: InputCounts,
    sent: InputCounts,
    last: Instant,
    next_tick: Instant,
    token: u64,
    seq: u32,
    remote_size: (u16, u16),
    motion: Motion,
    last_ack: Option<u32>,
    hello: u64,
    arm_at: Instant,
    timebase: mac::Timebase,
    timings: Timings,
}

impl Endpoint {
    fn new(
        paths: Vec<UdpSocket>,
        screen: Screen,
        ready: Packet,
        end: u64,
        options: Options,
    ) -> io::Result<Self> {
        let mut sender = Self::idle(paths, screen, None, options)?;
        sender.hello = ready.token;
        sender.reply(ready, end);
        Ok(sender)
    }

    fn idle(
        paths: Vec<UdpSocket>,
        screen: Screen,
        edge: Option<Edge>,
        options: Options,
    ) -> io::Result<Self> {
        let symmetric = edge.is_some();
        let edge = edge.unwrap_or(Edge::Left);
        Ok(Self {
            symmetric,
            receiver: Receiver::new(edge),
            armed: true,
            gate: Resistance::default(),
            pending: VecDeque::with_capacity(MAX_PENDING),
            ready_path: None,
            paths,
            schedule: Schedule::new(options),
            screen,
            edge,
            taps: [null_mut(); 2],
            secure: SecureInput::default(),
            cursor: None,
            captured: InputCounts::default(),
            sent: InputCounts::default(),
            last: Instant::now(),
            next_tick: if symmetric {
                Instant::now()
            } else {
                Instant::now() + TICK
            },
            token: 0,
            seq: 0,
            remote_size: (0, 0),
            motion: Motion::default(),
            last_ack: None,
            hello: 0,
            arm_at: Instant::now(),
            timebase: mac::Timebase::system()?,
            timings: Timings::new(),
        })
    }

    fn transmit(&mut self, body: Body, stamp: u64) -> io::Result<()> {
        let packet = Packet {
            token: self.token,
            seq: self.seq,
            stamp,
            body,
        };
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| io::Error::other("sequence exhausted"))?;
        if matches!(body, Body::Input(..) | Body::Enter(_)) {
            self.schedule.submit(&self.paths, packet)
        } else {
            broadcast(&self.paths, packet)
        }
    }

    fn returned(&mut self) {
        self.armed = false;
        self.next_tick = Instant::now();
        self.arm_at = self.next_tick + COOLDOWN;
        self.gate.reset();
    }

    fn release(&mut self, reason: &str) {
        self.gate.reset();
        let silence = self.last.elapsed();
        if let Some(cursor) = self.cursor.take() {
            drop(cursor);
            if self.symmetric {
                self.returned();
            }
            let _ = self.transmit(Body::Leave, 0);
            eprintln!(
                "local: {reason} (last reply {:.3} ms ago)",
                silence.as_secs_f64() * 1e3
            );
            self.captured.report("captured");
            self.sent.report("sent");
            self.timings.finish();
        }
        self.pending.clear();
        self.ready_path = None;
        self.schedule.stop();
        self.token = 0;
        self.hello = 0;
    }

    fn cancel(&mut self, reason: &str) {
        self.release(reason);
        if self.receiver.active() {
            eprintln!("local: {reason} (stopped receiving)");
            self.returned();
        }
        self.receiver.cancel(&self.paths, self.paths.len() == 2);
    }

    fn forward(&mut self, input: Input, stamp: u64, tap: u64) -> io::Result<()> {
        if input.is_motion() {
            // Only legacy serve latches its immediate right-edge return.
            if self.symmetric || self.motion.x != self.remote_size.0 - 1 {
                self.motion.advance(self.remote_size, input);
            }
        }
        let body = Body::Input(input, self.motion);
        if !input.is_motion() {
            self.motion.critical = self.seq;
        }
        self.timings.sending(self.seq, tap, now());
        self.transmit(body, stamp)?;
        self.sent.record(input);
        Ok(())
    }

    fn handle(&mut self, input: Input, point: Point, stamp: u64, tap: u64) -> bool {
        if self.symmetric && Input::is_button(input.kind) {
            self.gate.reset();
            if let Some(bit) = 1u32.checked_shl(input.first as u32) {
                if mac::pressed(input) {
                    self.gate.buttons |= bit;
                } else {
                    self.gate.buttons &= !bit;
                }
            }
        }
        if self.receiver.active() {
            // The receiving Mac keeps its physical keyboard, including escape.
            if escape(input) {
                self.cancel("escape");
                return true;
            }
            return false;
        }
        // Preserve the sender's motion intervals across Wi-Fi delay and
        // buffering before grant. No synchronization of the two clocks needed.
        let stamp = if self.symmetric {
            if stamp == 0 {
                tap
            } else {
                self.timebase.event_ns(stamp, tap)
            }
        } else {
            stamp
        };
        if self.cursor.is_some() {
            self.captured.record(input);
            if escape(input) {
                self.cancel("escape");
            } else if self.last.elapsed() >= SILENCE || self.secure.enabled() {
                self.cancel("watchdog or Secure Input");
            } else {
                if self.symmetric && self.last_ack.is_none() {
                    if self.pending.len() == MAX_PENDING {
                        self.cancel("entry queue full");
                    } else {
                        self.pending.push_back((input, stamp, tap));
                    }
                } else if self.forward(input, stamp, tap).is_err() {
                    self.cancel("send failed");
                }
                // Warp only after the send. This call can block in WindowServer.
                if input.is_motion() && self.cursor.as_ref().is_some_and(|cursor| !cursor.pin()) {
                    self.cancel("cannot hold cursor");
                }
            }
            return true;
        }

        if !self.armed {
            self.armed = self.screen.rearmed(point, input, self.edge);
            return false;
        }
        if self.token == 0 || Instant::now() < self.arm_at || self.last.elapsed() >= SILENCE {
            self.gate.reset();
            return false;
        }
        let row = self.screen.entry(point, input, self.edge);
        if self.symmetric
            && !self
                .gate
                .allows(row, input.first, Duration::from_nanos(stamp))
        {
            return false;
        }
        let Some(row) = row else {
            return false;
        };
        if self.secure.enabled() {
            return false;
        }
        let Ok(cursor) = Parked::new(point, self.edge) else {
            self.release("cannot park cursor");
            return false;
        };
        self.cursor = Some(cursor);
        if self.symmetric {
            self.last = Instant::now();
        }
        self.captured = InputCounts::default();
        self.sent = InputCounts::default();
        self.motion = Motion::arrival(self.remote_size, row, self.edge.opposite());
        self.seq = 0;
        self.last_ack = None;
        self.hello = 0;
        if self.transmit(Body::Enter(row), 0).is_err() {
            self.release("entry failed");
            return false;
        }
        self.schedule.start(self.token);
        eprintln!("remote: Control+Option+Command+K to return");
        true
    }

    fn reply(&mut self, packet: Packet, end: u64) {
        if self.cursor.is_some() && self.last.elapsed() >= SILENCE {
            self.release("late reply");
            return;
        }
        match packet.body {
            Body::Ready {
                cookie,
                width,
                height,
            } if self.cursor.is_none()
                && packet.token == self.hello
                && packet.stamp <= end
                && end - packet.stamp < SILENCE.as_nanos() as u64 =>
            {
                self.hello = 0;
                self.token = cookie;
                self.remote_size = (width, height);
                self.last = Instant::now();
            }
            Body::Back if packet.token == self.token => self.release("peer returned control"),
            Body::Ack { posted, received }
                if self.cursor.is_some()
                    && packet.token == self.token
                    && packet.seq < self.seq
                    && self.last_ack.is_none_or(|last| packet.seq > last) =>
            {
                self.last = Instant::now();
                let granted = self.symmetric && self.last_ack.is_none();
                self.last_ack = Some(packet.seq);
                if granted {
                    self.receiver.cancel(&self.paths, self.paths.len() == 2);
                    while let Some((input, stamp, tap)) = self.pending.pop_front() {
                        if self.forward(input, stamp, tap).is_err() {
                            self.cancel("send failed after grant");
                            return;
                        }
                    }
                }
                if posted != 0 && packet.stamp != 0 && received != 0 {
                    let stamp = self.timebase.event_ns(packet.stamp, end);
                    self.timings.ack(packet.seq, stamp, received, posted, end);
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, index: usize, packet: Packet, end: u64) -> io::Result<()> {
        if !self.symmetric {
            self.reply(packet, end);
            return Ok(());
        }
        let dual = self.paths.len() == 2;
        self.expire_receiver(Instant::now());
        if self.secure.enabled() {
            self.cancel("Secure Input");
            return Ok(());
        }
        match packet.body {
            Body::Pong { .. } => return Ok(()),
            Body::Ping => {
                return client::reply(
                    &self.paths,
                    index,
                    dual,
                    Packet {
                        body: Body::Pong {
                            received: end,
                            sent: now(),
                        },
                        ..packet
                    },
                );
            }
            Body::Ready { .. } => {
                if self.receiver.active()
                    || self.cursor.is_some()
                    || packet.token != self.hello
                    || packet.seq != self.edge.hello_seq()
                {
                    return Ok(());
                }
                // A pair must answer this challenge with one session cookie
                // and display size on two distinct explicit sockets.
                if dual {
                    match self.ready_path {
                        None => {
                            self.ready_path = Some((index, packet.body));
                            return Ok(());
                        }
                        Some((first, _)) if first == index => return Ok(()),
                        Some((_, body)) if body != packet.body => {
                            self.release("different offers on the two paths");
                            return Err(io::Error::other("wireless peers disagree on session"));
                        }
                        _ => {}
                    }
                }
                let starting = self.token == 0;
                self.reply(packet, end);
                if starting && self.token != 0 {
                    eprintln!("ready: {:?} edge, {} path(s)", self.edge, self.paths.len());
                }
                return Ok(());
            }
            Body::Ack { .. } | Body::Back => {
                self.reply(packet, end);
                return Ok(());
            }
            Body::Hello
                if self.cursor.is_some()
                    || self.receiver.active()
                    || packet.seq != self.edge.opposite().hello_seq() =>
            {
                return Ok(())
            }
            _ => {}
        }
        // Both Macs can ask at once. The Mac with a right edge (the mini)
        // wins a tie between pending requests. A granted crossing always wins.
        // Never yield to an unrecognized cookie, even during arbitration.
        let entering = self.receiver.can_enter(0, packet);
        if entering && (self.gate.buttons != 0 || Instant::now() < self.arm_at) {
            self.receiver.cancel(&self.paths, dual);
            return client::reply(
                &self.paths,
                index,
                dual,
                Packet {
                    body: Body::Back,
                    ..packet
                },
            );
        }
        if self.cursor.is_some() {
            if entering && self.last_ack.is_none() && self.edge == Edge::Left {
                self.release("simultaneous entry, yielding to right edge");
            } else {
                return client::reply(
                    &self.paths,
                    index,
                    dual,
                    Packet {
                        body: Body::Back,
                        ..packet
                    },
                );
            }
        }
        if entering {
            self.release("receiving");
            self.armed = false;
        }
        // In run mode only one logical peer can own the session. Both
        // connected paths use the same receiver and deduplication state.
        let receiving = self.receiver.active();
        if let Some(body) =
            self.receiver
                .handle(0, packet, self.screen, end, Some(&mut self.gate))?
        {
            if receiving && !self.receiver.active() {
                // Refresh the offer immediately for a change of direction.
                // Re-entry still requires genuine inward pointer movement.
                self.returned();
            }
            client::reply(&self.paths, index, dual, Packet { body, ..packet })?;
        }
        Ok(())
    }

    fn expire_receiver(&mut self, time: Instant) {
        if self.receiver.deadline().is_some_and(|limit| time >= limit) {
            self.cancel("two seconds without input or heartbeat");
        }
    }

    fn deadline(&mut self) -> Duration {
        let time = Instant::now();
        self.expire_receiver(time);
        if self.token != 0 && time.duration_since(self.last) >= SILENCE {
            self.release("two seconds without a reply");
        }
        if time >= self.next_tick {
            self.next_tick = time + TICK;
            if self.secure.enabled() {
                self.cancel("Secure Input");
            } else if self.receiver.active() {
                // Inbound control is refreshed exclusively by peer input and beats.
            } else if let Some(cursor) = &mut self.cursor {
                cursor.sample("during");
                if !cursor.pin() {
                    self.release("cannot hold cursor");
                } else if (!self.symmetric || self.last_ack.is_some())
                    && self.transmit(Body::Beat(self.motion), 0).is_err()
                {
                    self.release("heartbeat failed");
                }
            } else {
                self.hello = nonce();
                self.ready_path = None;
                let _ = broadcast(
                    &self.paths,
                    Packet {
                        token: self.hello,
                        seq: if self.symmetric {
                            self.edge.hello_seq()
                        } else {
                            0
                        },
                        stamp: now(),
                        body: Body::Hello,
                    },
                );
            }
        }
        let deadline = if self.token == 0 {
            self.next_tick
        } else {
            self.next_tick.min(self.last + SILENCE)
        };
        let deadline = self
            .receiver
            .deadline()
            .map_or(deadline, |limit| limit.min(deadline));
        self.schedule
            .service(&self.paths, deadline)
            .saturating_duration_since(Instant::now())
    }
}

fn escape(input: Input) -> bool {
    input.kind == KEY_DOWN
        && input.first == KEY_K
        && input.flags & ESCAPE_MODIFIERS == ESCAPE_MODIFIERS
}

unsafe extern "C" fn on_input(_: Handle, kind: u32, event: Handle, data: Handle) -> Handle {
    let sender = &mut *data.cast::<Endpoint>();
    if kind == 0xffff_fffe || kind == 0xffff_ffff {
        sender.cancel("event tap disabled");
        sender.gate.buttons = mac::hardware_buttons();
        for tap in sender.taps {
            if !tap.is_null() {
                mac::CGEventTapEnable(tap, true);
            }
        }
    } else if !event.is_null()
        && !mac::ours(event)
        && (sender.cursor.is_some()
            || kind == u32::from(MOVE)
            || (sender.symmetric && (Input::is_button(kind as u8) || Input::is_drag(kind as u8)))
            || (sender.receiver.active() && kind == u32::from(KEY_DOWN)))
    {
        if mac::stopping() {
            return if sender.cursor.is_some() {
                null_mut()
            } else {
                event
            };
        }
        let tap = now();
        let (input, point, stamp) = mac::read(kind as u8, event);
        if sender.handle(input, point, stamp, tap) {
            return null_mut();
        }
    }
    event
}

#[repr(C)]
struct DescriptorContext {
    version: isize,
    info: Handle,
    retain: Handle,
    release: Handle,
    describe: Handle,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: Handle;
    fn CFRunLoopGetCurrent() -> Handle;
    fn CFRunLoopAddSource(run_loop: Handle, source: Handle, mode: Handle);
    fn CFRunLoopRunInMode(mode: Handle, seconds: f64, return_after_source: u8) -> i32;
    fn CFMachPortCreateRunLoopSource(allocator: Handle, port: Handle, order: isize) -> Handle;
    fn CFMachPortInvalidate(port: Handle);
    fn CFFileDescriptorCreate(
        allocator: Handle,
        fd: i32,
        close: u8,
        callback: unsafe extern "C" fn(Handle, usize, Handle),
        context: *const DescriptorContext,
    ) -> Handle;
    fn CFFileDescriptorGetNativeDescriptor(fd: Handle) -> i32;
    fn CFFileDescriptorEnableCallBacks(fd: Handle, mask: usize);
    fn CFFileDescriptorCreateRunLoopSource(allocator: Handle, fd: Handle, order: isize) -> Handle;
    fn CFFileDescriptorInvalidate(fd: Handle);
}

unsafe extern "C" fn on_reply(fd: Handle, _: usize, data: Handle) {
    let sender = &mut *data.cast::<Endpoint>();
    let native = CFFileDescriptorGetNativeDescriptor(fd);
    if let Some(index) = sender
        .paths
        .iter()
        .position(|socket| socket.as_raw_fd() == native)
    {
        match receive(&sender.paths[index]) {
            Ok(Some((packet, end))) => {
                if let Err(error) = sender.dispatch(index, packet, end) {
                    eprintln!("peer: {error}");
                    sender.cancel("peer I/O failed");
                }
            }
            Ok(None) => {}
            Err(_) if sender.paths.len() == 1 => sender.cancel("socket error"),
            Err(_) => {} // The other path can still ACK. The watchdog bounds silence.
        }
    }
    CFFileDescriptorEnableCallBacks(fd, 1);
}

struct Sources {
    taps: [Handle; 2],
    fds: Vec<Handle>,
}

impl Drop for Sources {
    fn drop(&mut self) {
        unsafe {
            for &fd in &self.fds {
                CFFileDescriptorInvalidate(fd);
                mac::CFRelease(fd);
            }
            for tap in self.taps {
                if !tap.is_null() {
                    CFMachPortInvalidate(tap);
                    mac::CFRelease(tap);
                }
            }
        }
    }
}

unsafe fn add_source(source: Handle) -> io::Result<()> {
    if source.is_null() {
        return Err(io::Error::other("cannot create run loop source"));
    }
    CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
    mac::CFRelease(source);
    Ok(())
}

pub fn run(paths: Vec<UdpSocket>, ready: Packet, end: u64, options: Options) -> io::Result<()> {
    let mut sender = Endpoint::new(paths, Screen::main()?, ready, end, options)?;
    // Keep the normal taps and idle handshakes running during the CPU
    // measurement, but leave accidental edge crossings local.
    if std::env::var("KOPRU_BENCH_IDLE").as_deref() == Ok("1") {
        sender.arm_at += Duration::from_secs(315);
        eprintln!("idle measurement: edge entry starts in 315 seconds");
    }
    run_loop(sender)
}

pub fn symmetric(
    paths: Vec<UdpSocket>,
    edge: Edge,
    settings: Settings,
    options: Options,
) -> io::Result<()> {
    eprintln!(
        "run: local edge {edge:?}, push={} px dwell={} ms, waiting for opposite peer",
        settings.push,
        settings.dwell.as_millis()
    );
    let mut endpoint = Endpoint::idle(paths, Screen::main()?, Some(edge), options)?;
    endpoint.gate.settings = settings;
    run_loop(endpoint)
}

fn run_loop(mut sender: Endpoint) -> io::Result<()> {
    let data = (&raw mut sender).cast();
    let context = DescriptorContext {
        version: 0,
        info: data,
        retain: null_mut(),
        release: null_mut(),
        describe: null_mut(),
    };
    unsafe {
        // Trackpad scrolling can enter at the session stage after HID.
        // Disjoint masks prevent routing the same event twice.
        let all = INPUTS.iter().fold(0u64, |mask, kind| mask | (1 << kind));
        let scroll = 1u64 << SCROLL;
        let primary = mac::create_tap(on_input, data, all & !scroll, mac::HID);
        if primary.is_null() {
            sender.taps[0] = mac::create_tap(on_input, data, all, mac::SESSION);
            eprintln!("capture: active session tap for all input");
        } else {
            let wheel = mac::create_tap(on_input, data, scroll, mac::SESSION);
            if wheel.is_null() {
                CFMachPortInvalidate(primary);
                mac::CFRelease(primary);
                return Err(io::Error::other("cannot create session scroll tap"));
            }
            sender.taps = [primary, wheel];
            eprintln!(
                "capture: active HID tap for pointer and keyboard, active session tap for scroll"
            );
        }
        if sender.taps[0].is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot create active event tap; check Accessibility and Input Monitoring",
            ));
        }
        let mut sources = Sources {
            taps: sender.taps,
            fds: Vec::with_capacity(sender.paths.len()),
        };
        for socket in &sender.paths {
            let fd = CFFileDescriptorCreate(null_mut(), socket.as_raw_fd(), 0, on_reply, &context);
            if fd.is_null() {
                return Err(io::Error::other("cannot watch UDP socket"));
            }
            sources.fds.push(fd);
            add_source(CFFileDescriptorCreateRunLoopSource(null_mut(), fd, 0))?;
            CFFileDescriptorEnableCallBacks(fd, 1);
        }
        for tap in sender.taps {
            if !tap.is_null() {
                add_source(CFMachPortCreateRunLoopSource(null_mut(), tap, 0))?;
            }
        }
        for tap in sender.taps {
            if !tap.is_null() {
                mac::CGEventTapEnable(tap, true);
            }
        }
        if sender.symmetric {
            sender.gate.buttons = mac::hardware_buttons();
        }
        while !mac::stopping() {
            let timeout = sender.deadline();
            let status = CFRunLoopRunInMode(kCFRunLoopDefaultMode, timeout.as_secs_f64(), 1);
            if matches!(status, 1 | 2) {
                break;
            }
        }
        sender.cancel("shutdown");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Scroll, FLAGS, KEY_UP, LEFT_DOWN, LEFT_DRAG, LEFT_UP};

    fn ready() -> Packet {
        Packet {
            token: 4,
            seq: 0,
            stamp: 10,
            body: Body::Ready {
                cookie: 9,
                width: 1920,
                height: 1080,
            },
        }
    }

    #[test]
    fn silence_disarms_capture_and_old_replies_cannot_rearm_it() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let ready = ready();
        let mut sender = Endpoint::new(
            vec![socket],
            Screen::default(),
            ready,
            30,
            Options::default(),
        )
        .unwrap();
        assert_eq!(sender.token, 9);
        sender.last = Instant::now() - SILENCE;
        sender.deadline();
        assert_eq!(sender.token, 0);
        sender.reply(ready, 31);
        assert_eq!(sender.token, 0);
    }

    #[test]
    fn escape_requires_the_chord() {
        let key = Input {
            kind: KEY_DOWN,
            first: KEY_K,
            second: 0,
            flags: ESCAPE_MODIFIERS,
        };
        assert!(escape(key));
        assert!(!escape(Input { flags: 0, ..key }));
        assert!(!escape(Input { first: 41, ..key }));
    }

    struct Restore(Point);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                mac::CGWarpMouseCursorPosition(self.0);
            }
        }
    }

    fn dispatch(sender: &mut Endpoint, input: Input) -> bool {
        extern "C" {
            fn CGEventSetTimestamp(event: Handle, stamp: u64);
        }
        let created = now();
        let event = mac::create_event(
            input,
            Point {
                horizontal: 0.0,
                vertical: 360.0,
            },
            2,
        )
        .unwrap();
        unsafe {
            // In-memory Core Graphics events can have a zero timestamp.
            CGEventSetTimestamp(event, created);
            let result = on_input(
                null_mut(),
                input.kind.into(),
                event,
                (&raw mut *sender).cast(),
            );
            mac::CFRelease(event);
            result.is_null()
        }
    }

    #[test]
    #[ignore = "requires an explicit USB peer with a live client; moves both cursors"]
    fn cable_motion_and_escape() -> io::Result<()> {
        use crate::{links, transport};
        let address =
            std::env::var("KOPRU_TEST_PEER").expect("set KOPRU_TEST_PEER to a cable address");
        let peer = links::parse_peer(&address)?;
        let link = links::list()?
            .into_iter()
            .find(|l| {
                matches!(l.kind, links::Kind::UsbNcm | links::Kind::Thunderbolt) && l.matches(peer)
            })
            .expect("no matching cable interface");
        let socket = transport::open(&link, peer, false)?;
        mac::interactive()?;
        let (ready, end) = transport::request(&socket, nonce(), 0, Body::Hello)?;
        let _restore = Restore(mac::cursor_position().unwrap());
        let mut sender = Endpoint::new(
            vec![socket],
            Screen::main()?,
            ready,
            end,
            Options::default(),
        )?;
        let mut fds = [transport::descriptor(&sender.paths[0])];
        // Move by one point around the arrival location. Each input must
        // receive a real ACK before the next. No clicks, text or shortcuts
        // are posted to an app, and no global event tap is installed.
        for seq in 0..=500 {
            let input = Input {
                kind: MOVE,
                first: if seq == 0 || seq % 2 == 1 { -1 } else { 1 },
                second: 0,
                flags: 0,
            };
            assert!(dispatch(&mut sender, input));
            transport::wait(&mut fds, TICK)?;
            let Some((reply, end)) = receive(&sender.paths[0])? else {
                sender.release("cable test interrupted");
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "no cable ACK for sequence {seq}, revents={}",
                        fds[0].revents
                    ),
                ));
            };
            assert_eq!(reply.seq, seq);
            assert!(matches!(reply.body, Body::Ack { .. }));
            sender.reply(reply, end);
            assert_eq!(sender.last_ack, Some(seq));
            std::thread::sleep(Duration::from_millis(4));
        }
        let key = Input {
            kind: KEY_DOWN,
            first: KEY_K,
            second: 0,
            flags: ESCAPE_MODIFIERS,
        };
        assert!(escape(key));
        assert_eq!(sender.timings.len(), 500);
        assert!(dispatch(&mut sender, key));
        assert!(sender.cursor.is_none());
        assert_eq!(sender.token, 0);
        assert!(!dispatch(&mut sender, key));
        Ok(())
    }

    #[test]
    #[ignore = "temporarily parks the desktop cursor; run in a trusted Terminal"]
    fn remote_suppression() -> io::Result<()> {
        // Dispatch in-memory events directly to the real callback. Nothing
        // goes through CGEventPost or to an application on either Mac.
        let _restore = Restore(mac::cursor_position().unwrap());
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        let peer = UdpSocket::bind("127.0.0.1:0")?;
        socket.connect(peer.local_addr()?)?;
        peer.connect(socket.local_addr()?)?;
        peer.set_read_timeout(Some(TICK))?;
        let mut sender = Endpoint::new(
            vec![socket],
            Screen::main()?,
            ready(),
            30,
            Options::default(),
        )?;
        let entry = Input {
            kind: MOVE,
            first: -1,
            second: 0,
            flags: 0,
        };
        assert!(dispatch(&mut sender, entry));
        assert!(matches!(receive(&peer)?.unwrap().0.body, Body::Enter(_)));
        let parked = mac::cursor_position().unwrap();
        let cmd = 1 << 20;
        let mut expected = InputCounts::default();
        for (kind, first, second, flags) in [
            (MOVE, -12, 4, 0),
            (LEFT_DOWN, 0, 1, 0),
            (LEFT_DRAG, 3, 5, 0),
            (LEFT_UP, 0, 1, 0),
            (KEY_DOWN, 0, 0, 0),
            (KEY_UP, 0, 0, 0),
            (FLAGS, 55, 0, cmd),
            (KEY_DOWN, 0, 0, cmd),
            (KEY_UP, 0, 0, cmd),
            (FLAGS, 55, 0, 0),
            (SCROLL, -12, 7, 0),
        ] {
            if matches!(kind, MOVE | LEFT_DRAG) {
                // Simulate drift independently of the event's deltas.
                let displaced = Point {
                    horizontal: parked.horizontal + 20.0,
                    ..parked
                };
                assert_eq!(unsafe { mac::CGWarpMouseCursorPosition(displaced) }, 0);
                assert_ne!(mac::cursor_position(), Some(parked));
            }
            let input = Input {
                kind,
                first,
                second,
                flags,
            };
            assert!(dispatch(&mut sender, input));
            assert_eq!(mac::cursor_position(), Some(parked));
            assert!(
                matches!(receive(&peer)?.unwrap().0.body, Body::Input(captured, _) if captured == input)
            );
            expected.record(input);
        }
        for scroll in [
            Scroll {
                phase: 4,
                ..Scroll::default()
            },
            Scroll {
                momentum: 2,
                ..Scroll::default()
            },
            Scroll {
                wheel: true,
                ..Scroll::default()
            },
        ] {
            let input = Input {
                kind: SCROLL,
                first: if scroll.phase == 4 { 0 } else { -1 },
                second: 0,
                flags: 0,
            }
            .with_scroll(scroll);
            assert!(dispatch(&mut sender, input));
            assert!(
                matches!(receive(&peer)?.unwrap().0.body, Body::Input(captured, _) if captured == input)
            );
            expected.record(input);
        }
        assert_eq!(sender.captured, expected);
        assert_eq!(sender.sent, expected);
        let escape = Input {
            kind: KEY_DOWN,
            first: KEY_K,
            second: 0,
            flags: ESCAPE_MODIFIERS,
        };
        assert!(dispatch(&mut sender, escape));
        assert_eq!(receive(&peer)?.unwrap().0.body, Body::Leave);
        assert!(sender.cursor.is_none());
        assert!(!dispatch(&mut sender, escape));

        sender.hello = ready().token;
        sender.reply(ready(), 30);
        assert!(dispatch(&mut sender, entry));
        sender.last = Instant::now() - SILENCE;
        sender.deadline();
        assert!(sender.cursor.is_none());
        assert_eq!(sender.token, 0);

        sender.hello = ready().token;
        sender.reply(ready(), 30);
        assert!(dispatch(&mut sender, entry));
        sender.paths[0] = UdpSocket::bind("127.0.0.1:0")?; // No destination.
        let key = Input { flags: 0, ..escape };
        assert!(dispatch(&mut sender, key));
        assert!(sender.cursor.is_none());
        assert_ne!(sender.captured, sender.sent);
        assert_eq!(sender.sent, InputCounts::default());
        Ok(())
    }
}

#[cfg(test)]
mod two_way;
