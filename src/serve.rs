use crate::bench::{InputCounts, Timings};
use crate::mac::{self, Handle, Parked, Point, Screen, SecureInput};
use crate::proto::{Body, Edge, Input, Motion, Packet, INPUTS, KEY_DOWN, MOVE, SCROLL};
use crate::transport::{nonce, now, receive, SILENCE, TICK};
use crate::wifi::{broadcast, Options, Schedule};
use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

const ESCAPE_MODIFIERS: u64 = 0x1c0000;
const KEY_K: i32 = 40;

struct Sender {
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

impl Sender {
    fn new(
        paths: Vec<UdpSocket>,
        screen: Screen,
        ready: Packet,
        end: u64,
        options: Options,
    ) -> io::Result<Self> {
        let mut sender = Self {
            paths,
            schedule: Schedule::new(options),
            screen,
            edge: Edge::Left,
            taps: [null_mut(); 2],
            secure: SecureInput::default(),
            cursor: None,
            captured: InputCounts::default(),
            sent: InputCounts::default(),
            last: Instant::now(),
            next_tick: Instant::now() + TICK,
            token: 0,
            seq: 0,
            remote_size: (0, 0),
            motion: Motion::default(),
            last_ack: None,
            hello: ready.token,
            arm_at: Instant::now(),
            timebase: mac::Timebase::system()?,
            timings: Timings::new(),
        };
        sender.reply(ready, end);
        Ok(sender)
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

    fn release(&mut self, reason: &str) {
        let silence = self.last.elapsed();
        if let Some(cursor) = self.cursor.take() {
            drop(cursor);
            let _ = self.transmit(Body::Leave, 0);
            eprintln!(
                "local: {reason} (last reply {:.3} ms ago)",
                silence.as_secs_f64() * 1e3
            );
            self.captured.report("captured");
            self.sent.report("sent");
            self.timings.finish();
        }
        self.schedule.stop();
        self.token = 0;
        self.hello = 0;
    }

    fn handle(&mut self, input: Input, point: Point, stamp: u64, tap: u64) -> bool {
        if self.cursor.is_some() {
            // This event belongs to the remote crossing even if it ends it.
            // Never replay it into the foreground app on a failed send.
            self.captured.record(input);
            if escape(input) {
                self.release("escape");
            } else if self.last.elapsed() >= SILENCE || self.secure.enabled() {
                self.release("watchdog or Secure Input");
            } else {
                if input.is_motion() {
                    self.motion
                        .advance(self.remote_size, input, self.edge.opposite());
                }
                let body = Body::Input(input, self.motion);
                if !input.is_motion() {
                    self.motion.critical = self.seq;
                }
                self.timings.sending(self.seq, tap, now());
                if self.transmit(body, stamp).is_err() {
                    self.release("send failed");
                } else {
                    self.sent.record(input);
                    // Send the destination before a potentially blocking warp.
                    if input.is_motion() && self.cursor.as_ref().is_some_and(|cursor| !cursor.pin())
                    {
                        self.release("cannot hold cursor");
                    }
                }
            }
            return true;
        }

        let Some(row) = self.screen.entry(point, input, self.edge) else {
            return false;
        };
        if self.token == 0
            || Instant::now() < self.arm_at
            || self.last.elapsed() >= SILENCE
            || self.secure.enabled()
        {
            return false;
        }
        let Ok(cursor) = Parked::new(point, self.edge) else {
            self.release("cannot park cursor");
            return false;
        };
        self.cursor = Some(cursor);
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
                self.last_ack = Some(packet.seq);
                if posted != 0 && packet.stamp != 0 && received != 0 {
                    let stamp = self.timebase.event_ns(packet.stamp, end);
                    self.timings.ack(packet.seq, stamp, received, posted, end);
                }
            }
            _ => {}
        }
    }

    fn deadline(&mut self) -> Duration {
        let time = Instant::now();
        if self.token != 0 && time.duration_since(self.last) >= SILENCE {
            self.release("two seconds without a reply");
        }
        if time >= self.next_tick {
            self.next_tick = time + TICK;
            if self.secure.enabled() {
                self.release("Secure Input");
            } else if let Some(cursor) = &mut self.cursor {
                cursor.sample("during");
                if !cursor.pin() {
                    self.release("cannot hold cursor");
                } else if self.transmit(Body::Beat(self.motion), 0).is_err() {
                    self.release("heartbeat failed");
                }
            } else {
                self.hello = nonce();
                let _ = broadcast(
                    &self.paths,
                    Packet {
                        token: self.hello,
                        seq: 0,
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
    let sender = &mut *data.cast::<Sender>();
    if kind == 0xffff_fffe || kind == 0xffff_ffff {
        sender.release("event tap disabled");
        for tap in sender.taps {
            if !tap.is_null() {
                mac::CGEventTapEnable(tap, true);
            }
        }
    } else if !event.is_null() && (sender.cursor.is_some() || kind == u32::from(MOVE)) {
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
    let sender = &mut *data.cast::<Sender>();
    let native = CFFileDescriptorGetNativeDescriptor(fd);
    if let Some(socket) = sender
        .paths
        .iter()
        .find(|socket| socket.as_raw_fd() == native)
    {
        match receive(socket) {
            Ok(Some((packet, end))) => sender.reply(packet, end),
            Ok(None) => {}
            Err(_) if sender.paths.len() == 1 => sender.release("socket error"),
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
    let mut sender = Sender::new(paths, Screen::main()?, ready, end, options)?;
    // Keep the normal taps and idle handshakes running during the CPU
    // measurement, but leave accidental edge crossings local.
    if std::env::var("KOPRU_BENCH_IDLE").as_deref() == Ok("1") {
        sender.arm_at += Duration::from_secs(315);
        eprintln!("idle measurement: edge entry starts in 315 seconds");
    }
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
        while !mac::stopping() {
            let timeout = sender.deadline();
            let status = CFRunLoopRunInMode(kCFRunLoopDefaultMode, timeout.as_secs_f64(), 1);
            if matches!(status, 1 | 2) {
                break;
            }
        }
        sender.release("shutdown");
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
        let mut sender = Sender::new(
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

    fn dispatch(sender: &mut Sender, input: Input) -> bool {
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
        let mut sender = Sender::new(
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
        let mut sender = Sender::new(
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
