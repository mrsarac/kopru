pub const SIZE: usize = 40;
// Version 2 preserves scroll phases and includes receive time in input ACKs.
const HEADER: &[u8; 3] = b"KP\x02";
pub const SECURITY: &str =
    "S1: plaintext UDP, explicit peers only. Encryption and pairing arrive in S3.";

pub const LEFT_DOWN: u8 = 1;
pub const LEFT_UP: u8 = 2;
pub const RIGHT_DOWN: u8 = 3;
pub const RIGHT_UP: u8 = 4;
pub const MOVE: u8 = 5;
pub const LEFT_DRAG: u8 = 6;
pub const RIGHT_DRAG: u8 = 7;
pub const KEY_DOWN: u8 = 10;
pub const KEY_UP: u8 = 11;
pub const FLAGS: u8 = 12;
pub const SCROLL: u8 = 22;
pub const OTHER_DOWN: u8 = 25;
pub const OTHER_UP: u8 = 26;
pub const OTHER_DRAG: u8 = 27;

pub const INPUTS: [u8; 14] = [
    LEFT_DOWN, LEFT_UP, RIGHT_DOWN, RIGHT_UP, MOVE, LEFT_DRAG, RIGHT_DRAG, KEY_DOWN, KEY_UP, FLAGS,
    SCROLL, OTHER_DOWN, OTHER_UP, OTHER_DRAG,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Input {
    pub kind: u8,
    pub first: i32,
    pub second: i32,
    pub flags: u64,
}

// Scroll frames keep Core Graphics modifiers in the low 32 bits. The upper
// word carries phase, momentum phase and line units. Zero means plain pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scroll {
    pub phase: u8,
    pub momentum: u8,
    pub wheel: bool,
}

impl Input {
    pub fn event_flags(self) -> u64 {
        if self.kind == SCROLL {
            self.flags & u64::from(u32::MAX)
        } else {
            self.flags
        }
    }

    pub fn with_scroll(mut self, scroll: Scroll) -> Self {
        debug_assert_eq!(self.kind, SCROLL);
        self.flags = self.event_flags()
            | (u64::from(scroll.phase) << 32)
            | (u64::from(scroll.momentum) << 40)
            | (u64::from(scroll.wheel) << 48);
        self
    }

    pub fn scroll(self) -> Scroll {
        debug_assert_eq!(self.kind, SCROLL);
        Scroll {
            phase: (self.flags >> 32) as u8,
            momentum: (self.flags >> 40) as u8,
            wheel: self.flags & (1 << 48) != 0,
        }
    }

    fn valid(self) -> bool {
        match self.kind {
            KEY_DOWN | KEY_UP => (0..128).contains(&self.first) && (0..=1).contains(&self.second),
            FLAGS => matches!(self.first, 54..=63) && self.second == 0,
            LEFT_DOWN | LEFT_UP => self.first == 0 && self.second >= 0,
            RIGHT_DOWN | RIGHT_UP => self.first == 1 && self.second >= 0,
            OTHER_DOWN | OTHER_UP => (2..32).contains(&self.first) && self.second >= 0,
            SCROLL => {
                let scroll = self.scroll();
                self.flags >> 49 == 0 && scroll.phase & !0x8f == 0 && scroll.momentum <= 3
            }
            MOVE | LEFT_DRAG | RIGHT_DRAG | OTHER_DRAG => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    Ping,
    Pong { received: u64, sent: u64 },
    Hello,
    Ready { cookie: u64, time: u64 },
    Enter(u16),
    Beat,
    Leave,
    Ack { posted: u64, received: u64 },
    Back,
    Input(Input),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet {
    pub token: u64,
    pub seq: u32,
    pub stamp: u64,
    pub body: Body,
}

impl Packet {
    pub fn encode(self) -> [u8; SIZE] {
        let mut bytes = [0; SIZE];
        bytes[..3].copy_from_slice(HEADER);
        bytes[4..8].copy_from_slice(&self.seq.to_be_bytes());
        bytes[8..16].copy_from_slice(&self.token.to_be_bytes());
        bytes[16..24].copy_from_slice(&self.stamp.to_be_bytes());
        let (tag, first, second) = match self.body {
            Body::Ping => (32, 0, 0),
            Body::Pong { received, sent } => (33, received, sent),
            Body::Hello => (34, 0, 0),
            Body::Ready { cookie, time } => (35, cookie, time),
            Body::Enter(row) => (36, u64::from(row), 0),
            Body::Beat => (37, 0, 0),
            Body::Leave => (38, 0, 0),
            Body::Ack { posted, received } => (39, posted, received),
            Body::Back => (40, 0, 0),
            Body::Input(input) => {
                let values = (input.first as u64) << 32 | u64::from(input.second as u32);
                (input.kind, values, input.flags)
            }
        };
        bytes[3] = tag;
        bytes[24..32].copy_from_slice(&first.to_be_bytes());
        bytes[32..].copy_from_slice(&second.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != SIZE || &bytes[..3] != HEADER {
            return None;
        }
        let seq = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
        let token = u64::from_be_bytes(bytes[8..16].try_into().ok()?);
        let stamp = u64::from_be_bytes(bytes[16..24].try_into().ok()?);
        let first = u64::from_be_bytes(bytes[24..32].try_into().ok()?);
        let second = u64::from_be_bytes(bytes[32..].try_into().ok()?);
        if token == 0 {
            return None;
        }
        let body = match (bytes[3], first, second) {
            (32, 0, 0) => Body::Ping,
            (33, received, sent) if sent >= received => Body::Pong { received, sent },
            (34, 0, 0) => Body::Hello,
            (35, cookie, time) if cookie != 0 => Body::Ready { cookie, time },
            (36, row, 0) => Body::Enter(row.try_into().ok()?),
            (37, 0, 0) => Body::Beat,
            (38, 0, 0) => Body::Leave,
            (39, posted, received) if posted == 0 || posted >= received => {
                Body::Ack { posted, received }
            }
            (40, 0, 0) => Body::Back,
            (kind, values, flags) => {
                let input = Input {
                    kind,
                    first: (values >> 32) as i32,
                    second: values as i32,
                    flags,
                };
                if !input.valid() {
                    return None;
                }
                Body::Input(input)
            }
        };
        Some(Self {
            token,
            seq,
            stamp,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(body: Body) -> Packet {
        Packet {
            token: u64::MAX,
            seq: 42,
            stamp: 9876,
            body,
        }
    }

    #[test]
    fn round_trips() {
        for body in [
            Body::Ping,
            Body::Pong {
                received: 123,
                sent: 124,
            },
            Body::Hello,
            Body::Ready {
                cookie: 123,
                time: 456,
            },
            Body::Enter(65535),
            Body::Beat,
            Body::Leave,
            Body::Back,
            Body::Ack {
                posted: 300,
                received: 200,
            },
            Body::Ack {
                posted: 0,
                received: 0,
            },
            Body::Input(Input {
                kind: MOVE,
                first: -42,
                second: -1,
                flags: 0,
            }),
            Body::Input(Input {
                kind: SCROLL,
                first: i32::MIN,
                second: i32::MAX,
                flags: 1,
            }),
            Body::Input(Input {
                kind: KEY_DOWN,
                first: 40,
                second: 1,
                flags: 0x1c0000,
            }),
            Body::Input(Input {
                kind: FLAGS,
                first: 56,
                second: 0,
                flags: 0x20000,
            }),
            Body::Input(Input {
                kind: OTHER_UP,
                first: 3,
                second: 2,
                flags: 0,
            }),
        ] {
            let frame = packet(body);
            assert_eq!(Packet::decode(&frame.encode()), Some(frame));
        }
    }

    #[test]
    fn rejects_bad_frames() {
        let bytes = packet(Body::Ping).encode();
        for length in 0..SIZE {
            assert_eq!(Packet::decode(&bytes[..length]), None);
        }
        assert_eq!(Packet::decode(&[0; SIZE + 1]), None);
        for index in [0, 2, 3, 39] {
            let mut bad = bytes;
            bad[index] = 255;
            assert_eq!(Packet::decode(&bad), None);
        }
        for kind in [KEY_UP, FLAGS, LEFT_DOWN, OTHER_DOWN] {
            let input = Input {
                kind,
                first: 128,
                second: 0,
                flags: 0,
            };
            assert_eq!(Packet::decode(&packet(Body::Input(input)).encode()), None);
        }
        for flags in [1 << 49, 4 << 40, 16 << 32] {
            let input = Input {
                kind: SCROLL,
                first: 1,
                second: -1,
                flags,
            };
            assert_eq!(Packet::decode(&packet(Body::Input(input)).encode()), None);
        }
    }
}
