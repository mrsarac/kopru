use crate::mac::{self, Point, Screen, SecureInput};
use crate::proto::*;
use crate::transport::{descriptor, nonce, now, receive, send, wait, SILENCE, TICK};
use std::io;
use std::net::UdpSocket;
use std::time::Instant;

struct Control {
    index: usize,
    token: u64,
    seq: u32,
    last: Instant,
    point: Point,
    held_keys: [bool; 128],
    held_buttons: [bool; 32],
    other_button: u32,
    // Per-crossing totals only. Never log key codes, flags, or coordinates.
    posted: [u64; OTHER_DRAG as usize + 1],
}

impl Control {
    fn new(index: usize, token: u64, point: Point) -> Self {
        Self {
            index,
            token,
            seq: 0,
            last: Instant::now(),
            point,
            held_keys: [false; 128],
            held_buttons: [false; 32],
            other_button: 2,
            posted: [0; OTHER_DRAG as usize + 1],
        }
    }

    fn inject(&mut self, input: Input, screen: Screen) -> io::Result<Body> {
        if matches!(input.kind, MOVE | LEFT_DRAG | RIGHT_DRAG | OTHER_DRAG)
            && screen.motion(&mut self.point, input)
        {
            eprintln!("return: right edge");
            return Ok(Body::Back);
        }
        mac::post(input, self.point, self.other_button)?;
        let posted = now();
        self.posted[input.kind as usize] += 1;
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
        Ok(Body::Ack(posted))
    }

    fn accepts(&self, index: usize, packet: Packet) -> bool {
        index == self.index && packet.token == self.token && packet.seq == self.seq.wrapping_add(1)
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
        let count = |kind: u8| self.posted[kind as usize];
        eprintln!(
            "posted: move={} key_down={} key_up={} modifiers={} button_down={} button_up={} drag={} scroll={}",
            count(MOVE), count(KEY_DOWN), count(KEY_UP), count(FLAGS),
            count(LEFT_DOWN) + count(RIGHT_DOWN) + count(OTHER_DOWN),
            count(LEFT_UP) + count(RIGHT_UP) + count(OTHER_UP),
            count(LEFT_DRAG) + count(RIGHT_DRAG) + count(OTHER_DRAG),
            count(SCROLL)
        );
    }
}

#[derive(Default)]
struct Receiver {
    active: Option<Control>,
    offer: Option<(usize, u64, Instant)>,
    secure: SecureInput,
}

impl Receiver {
    fn cancel(&mut self, sockets: &[UdpSocket]) {
        self.offer = None;
        if let Some(control) = self.active.take() {
            let packet = Packet {
                token: control.token,
                seq: control.seq,
                stamp: 0,
                body: Body::Back,
            };
            let _ = send(&sockets[control.index], packet);
        }
    }

    fn handle(&mut self, index: usize, packet: Packet, screen: Screen) -> io::Result<Body> {
        if packet.body == Body::Hello && self.active.is_none() {
            let cookie = match self.offer {
                Some((path, cookie, offered)) if path == index && offered.elapsed() < SILENCE => {
                    cookie
                }
                _ => nonce(),
            };
            self.offer = Some((index, cookie, Instant::now()));
            return Ok(Body::Ready {
                cookie,
                time: now(),
            });
        }
        if let Body::Enter(row) = packet.body {
            if packet.seq == 0
                && self.active.is_none()
                && self.offer.is_some_and(|(path, cookie, offered)| {
                    index == path && packet.token == cookie && offered.elapsed() < SILENCE
                })
            {
                self.offer = None;
                let point = screen.arrival(row);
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
                self.active = Some(Control::new(index, packet.token, point));
                eprintln!("entry: posted");
                return Ok(Body::Ack(0));
            }
            return Ok(Body::Back);
        }
        let Some(control) = self.active.as_mut() else {
            return Ok(Body::Back);
        };
        if !control.accepts(index, packet) {
            return Ok(Body::Back);
        }
        control.seq = packet.seq;
        control.last = Instant::now();
        match packet.body {
            Body::Input(input) => control.inject(input, screen),
            Body::Beat => Ok(Body::Ack(0)),
            _ => Ok(Body::Back),
        }
    }
}

pub fn run(sockets: Vec<UdpSocket>, bench_only: bool) -> io::Result<()> {
    let screen = if bench_only {
        None
    } else {
        Some(Screen::main()?)
    };
    let mut receiver = Receiver::default();
    let mut fds: Vec<_> = sockets.iter().map(descriptor).collect();
    let mut last_ping = vec![(0, 0u32); sockets.len()];
    while !mac::stopping() {
        let timeout = receiver.active.as_ref().map_or(TICK, |control| {
            TICK.min(SILENCE.saturating_sub(control.last.elapsed()))
        });
        wait(&mut fds, timeout)?;
        let blocked = !bench_only && receiver.secure.enabled();
        if blocked
            || receiver
                .active
                .as_ref()
                .is_some_and(|control| control.last.elapsed() >= SILENCE)
        {
            receiver.cancel(&sockets);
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
                let response = receiver.handle(index, packet, display)?;
                if response == Body::Back
                    && receiver.active.as_ref().is_some_and(|control| {
                        control.index == index && control.token == packet.token
                    })
                {
                    receiver.active = None;
                }
                response
            } else {
                continue;
            };
            if let Err(error) = send(socket, Packet { body, ..packet }) {
                receiver.cancel(&sockets);
                eprintln!("send: {error}");
            }
        }
    }
    receiver.cancel(&sockets);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            body: Body::Input(input),
            ..packet
        };
        assert_eq!(
            receiver.handle(0, unsolicited, display).unwrap(),
            Body::Back
        );
        for offer in [
            None,
            Some((1, 77, Instant::now())),
            Some((0, 78, Instant::now())),
            Some((0, 77, Instant::now() - SILENCE)),
        ] {
            receiver.offer = offer;
            assert_eq!(receiver.handle(0, packet, display).unwrap(), Body::Back);
            assert!(receiver.active.is_none());
        }
    }

    #[test]
    fn rejects_wrong_path_session_and_sequence() {
        let control = Control::new(0, 123, Point::default());
        let next = Packet {
            token: 123,
            seq: 1,
            stamp: 0,
            body: Body::Beat,
        };
        assert!(control.accepts(0, next));
        assert!(!control.accepts(1, next));
        assert!(!control.accepts(0, Packet { token: 124, ..next }));
        assert!(!control.accepts(0, Packet { seq: 0, ..next }));
        assert!(!control.accepts(0, Packet { seq: 2, ..next }));
    }
}
