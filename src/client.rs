use crate::bench::InputCounts;
use crate::edge::Resistance;
use crate::layout::Desktop;
use crate::layout_wire::{Map, Snapshot};
use crate::mac::{self, Point, Screen, SecureInput};
use crate::proto::*;
use crate::transport::{descriptor, nonce, now, receive, send, wait, SILENCE, TICK};
use std::io;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

struct Control {
    index: usize,
    token: u64,
    seq: u32,
    last: Instant,
    entered: Instant,
    point: Point,
    motion: Motion,
    flags: u64,
    held_keys: [bool; 128],
    held_buttons: [bool; 32],
    other_button: u32,
    posted: InputCounts,
}

impl Control {
    fn new(index: usize, token: u64, point: Point, motion: Motion) -> Self {
        Self {
            index,
            token,
            seq: 0,
            last: Instant::now(),
            entered: Instant::now(),
            point,
            motion,
            flags: 0,
            held_keys: [false; 128],
            held_buttons: [false; 32],
            other_button: 2,
            posted: InputCounts::default(),
        }
    }

    fn inject(
        &mut self,
        input: Input,
        screen: Screen,
        received: u64,
        edge: Edge,
        legacy: bool,
    ) -> io::Result<Body> {
        let at_edge = input.is_motion() && screen.motion(&mut self.point, input, edge);
        if legacy && at_edge {
            let side = match edge {
                Edge::Left => "left",
                Edge::Right => "right",
            };
            eprintln!("return: {side} edge");
            return Ok(Body::Back);
        }
        mac::post(input, self.point, self.other_button)?;
        let posted = now();
        self.posted.record(input);
        self.flags = input.event_flags();
        match input.kind {
            KEY_DOWN | KEY_UP | FLAGS => self.held_keys[input.first as usize] = mac::pressed(input),
            LEFT_DOWN | LEFT_UP | RIGHT_DOWN | RIGHT_UP | OTHER_DOWN | OTHER_UP => {
                self.held_buttons[input.first as usize] = mac::pressed(input);
                if input.kind == OTHER_DOWN {
                    self.other_button = input.first as u32;
                }
            }
            _ => {}
        }
        Ok(Body::Ack { posted, received })
    }

    fn matches(&self, index: usize, packet: Packet) -> bool {
        index == self.index && packet.token == self.token
    }

    // Only motion and beats can be skipped. Missing a key, button or scroll
    // invalidates the crossing, so Drop can release any held inputs.
    fn apply(
        &mut self,
        packet: Packet,
        (width, height): (u16, u16),
    ) -> Result<[Option<Input>; 2], ()> {
        let (input, target) = match packet.body {
            Body::Input(input, target) => (Some(input), target),
            Body::Beat(target) => (None, target),
            _ => return Err(()),
        };
        if target.critical != self.motion.critical || target.x >= width || target.y >= height {
            return Err(());
        }
        let dx = i32::from(target.x) - i32::from(self.motion.x);
        let dy = i32::from(target.y) - i32::from(self.motion.y);
        self.motion = target;
        self.seq = packet.seq;
        self.last = Instant::now();
        if let Some(event) = input {
            if event.is_motion() {
                return Ok([
                    Some(Input {
                        first: dx,
                        second: dy,
                        ..event
                    }),
                    None,
                ]);
            }
            self.motion.critical = packet.seq;
        }
        // A beat or click can recover the final lost move or drag.
        let kind = if self.held_buttons[0] {
            LEFT_DRAG
        } else if self.held_buttons[1] {
            RIGHT_DRAG
        } else if self.held_buttons[self.other_button as usize] {
            OTHER_DRAG
        } else {
            MOVE
        };
        let recovery = (dx != 0 || dy != 0).then_some(Input {
            kind,
            first: dx,
            second: dy,
            flags: self.flags,
        });
        Ok([recovery, input])
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let release = |kind, code| {
            let input = Input {
                kind,
                first: code as i32,
                second: 0,
                flags: 0,
            };
            let _ = mac::post(input, self.point, self.other_button);
        };
        for (code, held) in self.held_keys.iter().enumerate() {
            if *held {
                release(
                    if (54..=63).contains(&code) {
                        FLAGS
                    } else {
                        KEY_UP
                    },
                    code,
                );
            }
        }
        for (button, held) in self.held_buttons.iter().enumerate() {
            if *held {
                release(
                    match button {
                        0 => LEFT_UP,
                        1 => RIGHT_UP,
                        _ => OTHER_UP,
                    },
                    button,
                );
            }
        }
        self.posted.report("posted");
    }
}

#[derive(Default)]
struct Returns {
    accidental: u64,
    intended: u64,
    short: u64,
    quick: u64,
}

impl Returns {
    // This is a proxy for intent. Only normal edge returns belong in the
    // denominator. Escape, rejected entries and network loss are independent.
    fn record(&mut self, posted: &InputCounts, elapsed: Duration) {
        let short = posted.moves() < 10;
        let quick = elapsed < Duration::from_millis(500);
        self.short += u64::from(short);
        self.quick += u64::from(quick);
        let likely_accidental = posted.only_moves() && (short || quick);
        self.accidental += u64::from(likely_accidental);
        self.intended += u64::from(!likely_accidental);
        eprintln!(
            "crossings: moves={} duration_ms={} likely_accidental={} total_accidental={} total_intended={} total_short={} total_quick={}",
            posted.moves(), elapsed.as_millis(), likely_accidental, self.accidental,
            self.intended, self.short, self.quick
        );
    }
}

pub(crate) struct Receiver {
    returns: Returns,
    returned: Option<(usize, u64, Body)>,
    edge: Edge,
    active: Option<Control>,
    offer: Option<(usize, u64, Instant)>,
    secure: SecureInput,
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new(Edge::Right)
    }
}

impl Receiver {
    pub fn new(edge: Edge) -> Self {
        Self {
            edge,
            returns: Returns::default(),
            returned: None,
            active: None,
            offer: None,
            secure: SecureInput::default(),
        }
    }

    pub fn active(&self) -> bool {
        self.active.is_some()
    }

    pub fn can_enter(&self, index: usize, packet: Packet) -> bool {
        packet.seq == 0
            && matches!(packet.body, Body::Enter(_))
            && !self.active()
            && self.offer.is_some_and(|(path, cookie, offered)| {
                index == path && packet.token == cookie && offered.elapsed() < SILENCE
            })
    }

    pub fn token(&self) -> Option<u64> {
        self.active.as_ref().map(|control| control.token)
    }

    pub fn reconfigure(&mut self, old: &Desktop, new: &Snapshot) {
        self.offer = None;
        if let Some(control) = &mut self.active {
            new.rebase(old, &mut control.motion);
            control.point = new.desktop.point(control.motion);
            // Rebase the visible cursor even when the next packet is a
            // zero-delta heartbeat or a click. A warp emits no input event.
            #[cfg(not(test))]
            if unsafe { mac::CGWarpMouseCursorPosition(control.point) } != 0 {
                eprintln!(
                    "pointer: reconfiguration warp failed, next input will use the new position"
                );
            }
            eprintln!(
                "pointer: reconfigured display={:?}",
                new.desktop.display_id(control.point)
            );
        }
    }

    #[cfg(test)]
    pub fn position(&self) -> Point {
        self.active.as_ref().unwrap().point
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.active.as_ref().map(|control| control.last + SILENCE)
    }

    #[cfg(test)]
    pub fn posted(&self) -> &InputCounts {
        &self.active.as_ref().expect("active crossing").posted
    }

    #[cfg(test)]
    pub fn expire(&mut self) {
        self.active.as_mut().expect("active crossing").last = Instant::now() - SILENCE;
    }

    pub fn cancel(&mut self, sockets: &[UdpSocket], multipath: bool) {
        self.offer = None;
        if let Some(control) = self.active.take() {
            let packet = Packet {
                token: control.token,
                seq: control.seq,
                stamp: 0,
                body: Body::Back,
            };
            let _ = reply(sockets, control.index, multipath, packet);
        }
    }

    pub fn handle(
        &mut self,
        index: usize,
        mut packet: Packet,
        screen: Screen,
        received: u64,
        mut resistance: Option<&mut Resistance>,
        map: Option<&Map>,
    ) -> io::Result<Option<Body>> {
        // First arrival wins. Late copies, including Enter, must not post,
        // disarm the crossing or refresh its watchdog.
        if self
            .active
            .as_ref()
            .is_some_and(|control| control.matches(index, packet) && packet.seq <= control.seq)
        {
            return Ok(None);
        }
        let (width, height) = screen.dimensions();
        if packet.body == Body::Hello && self.active.is_none() {
            let cookie = match self.offer {
                Some((path, cookie, offered)) if path == index && offered.elapsed() < SILENCE => {
                    cookie
                }
                _ => nonce(),
            };
            self.offer = Some((index, cookie, Instant::now()));
            return Ok(Some(Body::Ready {
                cookie,
                width,
                height,
            }));
        }
        // The second path can deliver a duplicate or a later input before
        // the first BackAt reaches its destination. Both need the same row.
        if let Some((path, token, body)) = self.returned {
            if path == index && token == packet.token {
                return Ok(Some(body));
            }
        }
        if let Body::Enter(row) = packet.body {
            if self.can_enter(index, packet) {
                self.offer = None;
                let (point, motion) = if let Some(map) = map {
                    let Some(arrival) = map.arrival(row, packet.stamp) else {
                        return Ok(Some(Body::Back));
                    };
                    let p = map.local.desktop.point(arrival);
                    eprintln!(
                        "pointer: entered display={:?}",
                        map.local.desktop.display_id(p)
                    );
                    (p, arrival)
                } else {
                    (
                        screen.arrival(row, self.edge),
                        Motion::arrival((width, height), row, self.edge),
                    )
                };
                mac::post(
                    Input {
                        kind: MOVE,
                        first: 0,
                        second: 0,
                        flags: 0,
                    },
                    point,
                    0,
                )?;
                if let Some(gate) = &mut resistance {
                    gate.reset();
                }
                self.active = Some(Control::new(index, packet.token, point, motion));
                eprintln!("entry: posted");
                return Ok(Some(Body::Ack {
                    posted: 0,
                    received,
                }));
            }
            return Ok(Some(Body::Back));
        }
        let Some(control) = self.active.as_mut() else {
            // A Leave or input that overtakes Enter retires its cookie. A
            // delayed Enter must not activate a crossing already abandoned.
            if self
                .offer
                .is_some_and(|(path, cookie, _)| path == index && cookie == packet.token)
            {
                self.offer = None;
            }
            return Ok(Some(Body::Back));
        };
        if !control.matches(index, packet) {
            return Ok(Some(Body::Back));
        }
        // The remote Mac may still be sending against the previous snapshot.
        // Preserve critical ordering, including button releases, during the
        // change. Old absolute targets cannot be used with the new origin.
        let mut stale = false;
        if let Some(map) = map {
            let input = match packet.body {
                Body::Input(input, _) if input.is_motion() => Some(input),
                _ => None,
            };
            if let Body::Input(_, target) | Body::Beat(target) = &mut packet.body {
                if target.epoch != map.local.epoch {
                    stale = true;
                    let critical = target.critical;
                    *target = control.motion;
                    target.critical = critical;
                    if let Some(input) = input {
                        map.local.desktop.advance(target, input);
                    }
                } else if !map.local.desktop.contains(*target) {
                    self.active = None;
                    return Ok(Some(Body::Back));
                }
            }
        }
        let gap = packet.seq != control.seq.wrapping_add(1);
        let Ok(actions) = control.apply(packet, (width, height)) else {
            // A matching Leave or critical sequence gap ends the session.
            // Dropping Control releases held input before the Back reply.
            self.active = None;
            return Ok(Some(Body::Back));
        };
        if let Some(gate) = &mut resistance {
            // A missing move could have left the edge between samples.
            if gap || stale {
                gate.reset();
            }
            // Only raw motion can build pressure. A recovered move, beat or
            // stale target after a reconfiguration cannot initiate a return.
            if let Body::Input(input, target) = packet.body {
                if control.held_buttons.contains(&true) || Input::is_button(input.kind) {
                    gate.reset();
                } else if !stale && input.is_motion() {
                    let point = screen.location(target);
                    let time = Duration::from_nanos(packet.stamp);
                    let back = if let Some(map) = map {
                        let hit = map
                            .link
                            .as_ref()
                            .and_then(|link| link.crossing(point, input));
                        gate.crossing(hit, input.first, time)
                            .zip(map.peer.as_ref())
                            .map(|(hit, peer)| Body::BackAt {
                                row: hit.arrival.y,
                                epoch: peer.epoch,
                            })
                    } else {
                        gate.allows(screen.entry(point, input, self.edge), input.first, time)
                            .then_some(Body::Back)
                    };
                    if let Some(back) = back {
                        self.returns
                            .record(&control.posted, control.entered.elapsed());
                        let side = match self.edge {
                            Edge::Left => "left",
                            Edge::Right => "right",
                        };
                        eprintln!("return: {side} edge");
                        self.returned = Some((index, packet.token, back));
                        self.active = None;
                        return Ok(Some(back));
                    }
                }
            }
        }
        if let Some(map) = map {
            let desk = &map.local.desktop;
            let next = desk.display_id(desk.point(control.motion));
            if next != desk.display_id(control.point) {
                eprintln!("pointer: moved display={next:?}");
            }
        }
        let mut reply = Body::Ack {
            posted: 0,
            received,
        };
        for action in actions.into_iter().flatten() {
            reply = control.inject(action, screen, received, self.edge, resistance.is_none())?;
            if reply == Body::Back {
                self.active = None;
                return Ok(Some(Body::Back));
            }
        }
        Ok(Some(reply))
    }
}

pub fn reply(paths: &[UdpSocket], index: usize, multipath: bool, packet: Packet) -> io::Result<()> {
    if !multipath {
        return send(&paths[index], packet);
    }
    debug_assert_eq!(paths.len(), 2);
    if matches!(packet.body, Body::Back | Body::BackAt { .. }) {
        crate::wifi::broadcast(paths, packet)
    } else {
        send(&paths[index], packet).or_else(|_| send(&paths[1 - index], packet))
    }
}

pub fn run(sockets: Vec<UdpSocket>, bench_only: bool, multipath: bool) -> io::Result<()> {
    let screen = if bench_only {
        None
    } else {
        Some(Screen::main()?)
    };
    let mut receiver = Receiver::default();
    let mut fds: Vec<_> = sockets.iter().map(descriptor).collect();
    let mut last_ping = vec![(0, 0u32); sockets.len()];
    while !mac::stopping() {
        let timeout = receiver.deadline().map_or(TICK, |deadline| {
            TICK.min(deadline.saturating_duration_since(Instant::now()))
        });
        wait(&mut fds, timeout)?;
        let blocked = !bench_only && receiver.secure.enabled();
        if blocked
            || receiver
                .deadline()
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            receiver.cancel(&sockets, multipath);
        }
        for (index, socket) in sockets.iter().enumerate() {
            if fds[index].revents == 0 || mac::stopping() {
                continue;
            }
            let (packet, received) = match receive(socket) {
                Ok(Some(frame)) => frame,
                Ok(None) => continue,
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => continue,
                Err(error) => return Err(error),
            };
            let body = if packet.body == Body::Ping {
                if bench_only && packet.seq != 0 {
                    let (token, seq) = last_ping[index];
                    let expected = if token == packet.token {
                        seq.wrapping_add(1)
                    } else {
                        1
                    };
                    if packet.seq != expected {
                        eprintln!("ping sequence: expected={expected} received={}", packet.seq);
                    }
                    last_ping[index] = (packet.token, packet.seq);
                }
                Body::Pong {
                    received,
                    sent: now(),
                }
            } else if let Some(display) = screen.filter(|_| !blocked) {
                // Only an explicitly configured infra + AWDL pair shares a
                // cookie and sequence. Other configured peers stay isolated.
                let path = if multipath { 0 } else { index };
                let Some(response) =
                    receiver.handle(path, packet, display, received, None, None)?
                else {
                    continue;
                };
                response
            } else {
                continue;
            };
            if let Err(error) = reply(&sockets, index, multipath, Packet { body, ..packet }) {
                if packet.body == Body::Ping {
                    // Optional timing probes never change control ownership.
                    continue;
                }
                receiver.cancel(&sockets, multipath);
                eprintln!("send: {error}");
            }
        }
    }
    receiver.cancel(&sockets, multipath);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_only_short_or_quick_pointer_only_visits_as_likely_accidental() {
        let mut totals = Returns::default();
        let mut posted = InputCounts::default();
        let movement = Input {
            kind: MOVE,
            first: 1,
            second: 0,
            flags: 0,
        };
        for _ in 0..9 {
            posted.record(movement);
        }
        totals.record(&posted, Duration::from_secs(2));
        posted.record(movement);
        totals.record(&posted, Duration::from_millis(499));
        totals.record(&posted, Duration::from_millis(500));
        posted.record(Input {
            kind: LEFT_DOWN,
            first: 0,
            ..movement
        });
        totals.record(&posted, Duration::from_millis(100));
        assert_eq!((totals.accidental, totals.intended), (2, 2));
        assert_eq!((totals.short, totals.quick), (1, 2));
    }

    #[test]
    fn return_uses_sender_intervals_and_discards_pressure_across_a_gap() {
        let screen = Screen::test(200, 101);
        let mut receiver = Receiver::new(Edge::Left);
        let mut gate = Resistance::default();
        gate.settings.dwell = Duration::from_millis(150);
        let row = 32768;
        receiver.active = Some(Control::new(
            0,
            123,
            screen.arrival(row, Edge::Left),
            Motion::arrival(screen.dimensions(), row, Edge::Left),
        ));
        let target = Motion {
            x: 0,
            y: 50,
            critical: 0,
            epoch: 0,
        };
        // The entire burst is delivered at once. Packet 3 is missing.
        for (seq, ms, dx) in [
            (1, 0, -100),
            (2, 60, -59),
            (4, 100, -1),
            (5, 180, -1),
            (6, 250, -1),
        ] {
            let packet = Packet {
                token: 123,
                seq,
                stamp: ms * 1_000_000,
                body: Body::Input(
                    Input {
                        kind: MOVE,
                        first: dx,
                        second: 0,
                        flags: 0,
                    },
                    target,
                ),
            };
            let response = receiver
                .handle(0, packet, screen, 1, Some(&mut gate), None)
                .unwrap();
            if seq < 6 {
                assert!(matches!(response, Some(Body::Ack { .. })));
                assert_eq!(
                    receiver
                        .handle(0, packet, screen, 1, Some(&mut gate), None)
                        .unwrap(),
                    None
                );
            } else {
                assert_eq!(response, Some(Body::Back));
            }
        }
        assert_eq!(receiver.returns.accidental, 1);
    }

    #[test]
    fn input_needs_entry_with_a_recent_path_specific_offer() {
        let mut receiver = Receiver::default();
        let display = Screen::default();
        let packet = Packet {
            token: 77,
            seq: 0,
            stamp: 0,
            body: Body::Enter(0),
        };
        let input = Input {
            kind: MOVE,
            first: 1,
            second: 2,
            flags: 0,
        };
        let unsolicited = Packet {
            body: Body::Input(input, Motion::default()),
            ..packet
        };
        assert_eq!(
            receiver
                .handle(0, unsolicited, display, 0, None, None)
                .unwrap(),
            Some(Body::Back)
        );
        receiver.offer = Some((0, 77, Instant::now()));
        let leave = Packet {
            body: Body::Leave,
            seq: 1,
            ..packet
        };
        assert_eq!(
            receiver.handle(0, leave, display, 0, None, None).unwrap(),
            Some(Body::Back)
        );
        assert!(receiver.offer.is_none());
        for offer in [
            None,
            Some((1, 77, Instant::now())),
            Some((0, 78, Instant::now())),
            Some((0, 77, Instant::now() - SILENCE)),
        ] {
            receiver.offer = offer;
            assert_eq!(
                receiver.handle(0, packet, display, 0, None, None).unwrap(),
                Some(Body::Back)
            );
            assert!(receiver.active.is_none());
        }
    }

    #[test]
    fn late_entry_and_duplicate_input_do_not_post_or_refresh_watchdog() {
        let control = Control::new(0, 123, Point::default(), Motion::default());
        let next = Packet {
            token: 123,
            seq: 1,
            stamp: 0,
            body: Body::Beat(Motion::default()),
        };
        assert!(!control.matches(1, next));
        assert!(!control.matches(0, Packet { token: 124, ..next }));
        let mut receiver = Receiver {
            active: Some(control),
            ..Receiver::default()
        };
        let active = receiver.active.as_mut().unwrap();
        active.seq = 5;
        let last = active.last;
        let key = Input {
            kind: KEY_DOWN,
            first: 5,
            second: 0,
            flags: 0,
        };
        for packet in [
            Packet {
                seq: 0,
                body: Body::Enter(0),
                ..next
            },
            Packet {
                seq: 5,
                body: Body::Input(key, Motion::default()),
                ..next
            },
            next,
        ] {
            assert_eq!(
                receiver
                    .handle(0, packet, Screen::default(), 0, None, None)
                    .unwrap(),
                None
            );
        }
        assert_eq!(receiver.active.unwrap().last, last);
    }

    #[test]
    fn only_a_current_leave_or_gap_ends_control() {
        let screen = Screen::test(100, 100);
        let motion = Motion::arrival(screen.dimensions(), 0, Edge::Left);
        let leave = Packet {
            token: 123,
            seq: 4,
            stamp: 0,
            body: Body::Leave,
        };
        for body in [
            Body::Leave,
            Body::Beat(Motion {
                critical: 2,
                ..motion
            }),
        ] {
            let mut receiver = Receiver::new(Edge::Left);
            receiver.active = Some(Control::new(
                0,
                leave.token,
                screen.arrival(0, Edge::Left),
                motion,
            ));
            let deadline = receiver.deadline();
            for (path, packet) in [
                (1, leave),
                (
                    0,
                    Packet {
                        token: 100,
                        ..leave
                    },
                ),
            ] {
                assert_eq!(
                    receiver
                        .handle(path, packet, screen, 0, None, None)
                        .unwrap(),
                    Some(Body::Back)
                );
                assert_eq!(receiver.deadline(), deadline);
                assert!(receiver.active());
            }
            assert_eq!(
                receiver
                    .handle(0, Packet { body, ..leave }, screen, 0, None, None)
                    .unwrap(),
                Some(Body::Back)
            );
            assert!(!receiver.active());
            assert_eq!(receiver.deadline(), None);
        }
    }

    #[test]
    fn loss_at_a_boundary_recovers_before_click_and_missing_release_cancels() {
        let size = (100, 100);
        let mut target = Motion::arrival(size, 0, Edge::Right);
        let start = i32::from(target.x);
        let mut control = Control::new(0, 123, Point::default(), target);
        let lost = Input {
            kind: MOVE,
            first: -150,
            second: 3,
            flags: 0,
        };
        target.advance(size, lost);
        target.advance(size, Input { first: 7, ..lost });
        assert_eq!(target.x, 7);
        let down = Input {
            kind: LEFT_DOWN,
            first: 0,
            second: 1,
            flags: 0,
        };
        let packet = Packet {
            token: 123,
            seq: 3,
            stamp: 0,
            body: Body::Input(down, target),
        };
        let [Some(recovery), Some(click)] = control.apply(packet, size).unwrap() else {
            panic!("missed recovery")
        };
        assert_eq!((recovery.first, recovery.second), (7 - start, 6));
        assert_eq!(click, down);
        control.held_buttons[0] = true;
        target.critical = 3;
        target.advance(size, Input { first: 1, ..lost });
        let beat = Packet {
            seq: 5,
            body: Body::Beat(target),
            ..packet
        };
        let actions = control.apply(beat, size);
        control.held_buttons[0] = false;
        let [Some(drag), None] = actions.unwrap() else {
            panic!("missed drag")
        };
        assert_eq!((drag.kind, drag.first), (LEFT_DRAG, 1));
        target.critical = 6;
        assert!(control
            .apply(
                Packet {
                    seq: 7,
                    body: Body::Beat(target),
                    ..beat
                },
                size
            )
            .is_err());
    }
}
