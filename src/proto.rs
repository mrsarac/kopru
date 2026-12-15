pub const SIZE: usize = 48;
// Version 3 sends an absolute destination and an ordering guard on every input and beat.
const HEADER: &[u8; 3] = b"KP\x03";
pub const SECURITY: &str =
    "Plaintext UDP, explicit peers only. Encryption and pairing arrive in S3.";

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
    pub fn is_button(kind: u8) -> bool {
        matches!(
            kind,
            LEFT_DOWN | LEFT_UP | RIGHT_DOWN | RIGHT_UP | OTHER_DOWN | OTHER_UP
        )
    }

    pub fn is_drag(kind: u8) -> bool {
        matches!(kind, LEFT_DRAG | RIGHT_DRAG | OTHER_DRAG)
    }

    pub fn is_motion(self) -> bool {
        self.kind == MOVE || Self::is_drag(self.kind)
    }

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

/// The local screen boundary shared with the peer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Left,
    Right,
}

impl Edge {
    // run uses a separate UDP port. The challenge sequence encodes
    // orientation and the response echoes it. Entry still uses sequence 0.
    pub fn hello_seq(self) -> u32 {
        match self {
            Self::Left => 1,
            Self::Right => 2,
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

// Coordinates relative to the client's display origin. Losing a move cannot
// cause drift, even if the missing move reached a display boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Motion {
    // Nonzero only for run. Coordinates refer to this destination snapshot.
    pub epoch: u64,
    pub x: u16,
    pub y: u16,
    // Sequence of the last non-motion input that must already be applied.
    pub critical: u32,
}

impl Motion {
    pub fn arrival((width, height): (u16, u16), row: u16, edge: Edge) -> Self {
        Self {
            x: match edge {
                Edge::Right => width - 8,
                Edge::Left => 7,
            },
            y: ((u32::from(height - 1) * u32::from(row) + 32767) / 65535) as u16,
            critical: 0,
            epoch: 0,
        }
    }

    pub fn advance(&mut self, (width, height): (u16, u16), input: Input) {
        // A guarded edge can still be left or followed vertically.
        self.x = i32::from(self.x)
            .saturating_add(input.first)
            .clamp(0, i32::from(width - 1)) as u16;
        self.y = i32::from(self.y)
            .saturating_add(input.second)
            .clamp(0, i32::from(height - 1)) as u16;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    Ping,
    Pong {
        received: u64,
        sent: u64,
    },
    Hello,
    Ready {
        cookie: u64,
        width: u16,
        height: u16,
    },
    Enter(u16),
    Beat(Motion),
    Leave,
    Ack {
        posted: u64,
        received: u64,
    },
    Back,
    BackAt {
        row: u16,
        epoch: u64,
    },
    Displays,
    DisplayAck,
    Input(Input, Motion),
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
        if let Body::Input(_, motion) | Body::Beat(motion) = self.body {
            bytes[40..42].copy_from_slice(&motion.x.to_be_bytes());
            bytes[42..44].copy_from_slice(&motion.y.to_be_bytes());
            bytes[44..48].copy_from_slice(&motion.critical.to_be_bytes());
        }
        let (tag, first, second) = match self.body {
            Body::Ping => (32, 0, 0),
            Body::Pong { received, sent } => (33, received, sent),
            Body::Hello => (34, 0, 0),
            Body::Ready {
                cookie,
                width,
                height,
            } => (35, cookie, u64::from(width) << 16 | u64::from(height)),
            Body::Enter(row) => (36, u64::from(row), 0),
            Body::Beat(_) => (37, 0, 0),
            Body::Leave => (38, 0, 0),
            Body::Ack { posted, received } => (39, posted, received),
            Body::Back => (40, 0, 0),
            Body::BackAt { row, epoch } => (41, u64::from(row), epoch),
            Body::Displays => (42, 0, 0),
            Body::DisplayAck => (43, 0, 0),
            Body::Input(input, _) => {
                let values = (input.first as u64) << 32 | u64::from(input.second as u32);
                (input.kind, values, input.flags)
            }
        };
        bytes[3] = tag;
        bytes[24..32].copy_from_slice(&first.to_be_bytes());
        bytes[32..40].copy_from_slice(&second.to_be_bytes());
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
        let second = u64::from_be_bytes(bytes[32..40].try_into().ok()?);
        let motion = Motion {
            epoch: 0,
            x: u16::from_be_bytes(bytes[40..42].try_into().ok()?),
            y: u16::from_be_bytes(bytes[42..44].try_into().ok()?),
            critical: u32::from_be_bytes(bytes[44..48].try_into().ok()?),
        };
        if token == 0 || (matches!(bytes[3], 32..=36 | 38..=43) && motion != Motion::default()) {
            return None;
        }
        let body = match (bytes[3], first, second) {
            (32, 0, 0) => Body::Ping,
            (33, received, sent) if sent >= received => Body::Pong { received, sent },
            (34, 0, 0) => Body::Hello,
            (35, cookie, size) if cookie != 0 => {
                let width = u16::try_from(size >> 16).ok()?;
                let height = size as u16;
                if width < 16 || height < 2 {
                    return None;
                }
                Body::Ready {
                    cookie,
                    width,
                    height,
                }
            }
            (36, row, 0) => Body::Enter(row.try_into().ok()?),
            (37, 0, 0) => Body::Beat(motion),
            (38, 0, 0) => Body::Leave,
            (39, posted, received) if posted == 0 || posted >= received => {
                Body::Ack { posted, received }
            }
            (40, 0, 0) => Body::Back,
            (41, row, epoch) if epoch != 0 => Body::BackAt {
                row: row.try_into().ok()?,
                epoch,
            },
            (42, 0, 0) => Body::Displays,
            (43, 0, 0) => Body::DisplayAck,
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
                Body::Input(input, motion)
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
        let input = |event| {
            Body::Input(
                event,
                Motion {
                    x: 55,
                    y: 40,
                    critical: 10,
                    epoch: 0,
                },
            )
        };
        for body in [
            Body::Ping,
            Body::Pong {
                received: 123,
                sent: 124,
            },
            Body::Hello,
            Body::Ready {
                cookie: 123,
                width: 456,
                height: 789,
            },
            Body::Enter(65535),
            Body::Beat(Motion {
                x: 30,
                y: 25,
                critical: 17,
                epoch: 0,
            }),
            Body::Leave,
            Body::Back,
            Body::BackAt { row: 42, epoch: 1 },
            Body::Displays,
            Body::DisplayAck,
            Body::Ack {
                posted: 300,
                received: 200,
            },
            Body::Ack {
                posted: 0,
                received: 0,
            },
            input(Input {
                kind: MOVE,
                first: -42,
                second: -1,
                flags: 0,
            }),
            input(Input {
                kind: SCROLL,
                first: i32::MIN,
                second: i32::MAX,
                flags: 1,
            }),
            input(Input {
                kind: KEY_DOWN,
                first: 40,
                second: 1,
                flags: 0x1c0000,
            }),
            input(Input {
                kind: FLAGS,
                first: 56,
                second: 0,
                flags: 0x20000,
            }),
            input(Input {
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
        for index in [0, 2, 3, 39, 40, 47] {
            let mut bad = bytes;
            bad[index] = 255;
            assert_eq!(Packet::decode(&bad), None);
        }
        let invalid = packet(Body::Ready {
            cookie: 7,
            width: 0,
            height: 100,
        });
        assert_eq!(Packet::decode(&invalid.encode()), None);
        for kind in [KEY_UP, FLAGS, LEFT_DOWN, OTHER_DOWN] {
            let input = Input {
                kind,
                first: 128,
                second: 0,
                flags: 0,
            };
            assert_eq!(
                Packet::decode(&packet(Body::Input(input, Motion::default())).encode()),
                None
            );
        }
        for flags in [1 << 49, 4 << 40, 16 << 32] {
            let input = Input {
                kind: SCROLL,
                first: 1,
                second: -1,
                flags,
            };
            assert_eq!(
                Packet::decode(&packet(Body::Input(input, Motion::default())).encode()),
                None
            );
        }
    }
}
