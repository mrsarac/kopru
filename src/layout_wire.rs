//! Layout extension for the symmetric run port. The normal event carries only
//! the destination revision. Whole snapshots travel at handshake or on change.
use crate::layout::{Desktop, Display, Link, MAX_DISPLAYS};
use crate::layout_file::Config;
use crate::mac::{Point, Screen};
use crate::proto::{Body, Edge, Motion, Packet, SIZE};
use crate::transport::now;
use std::io;
use std::net::UdpSocket;

const RECORD: usize = 52;
const HEADER: usize = 13;
const MAX_FRAME: usize = SIZE + HEADER + MAX_DISPLAYS * RECORD;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub desktop: Desktop,
    pub epoch: u64,
    pub offset: i32,
}

pub fn report(side: &str, desktop: &Desktop) {
    use std::fmt::Write;
    let mut line = format!("displays: {side} count={}", desktop.displays().len());
    for d in desktop.displays() {
        let label = std::str::from_utf8(&d.name)
            .unwrap_or("")
            .trim_end_matches('\0');
        let _ = write!(
            line,
            " [{} {} {}x{} at ({},{}) {}x{}mm]",
            d.id, label, d.width, d.height, d.x, d.y, d.mm_width, d.mm_height
        );
    }
    eprintln!("{line}");
}

impl Snapshot {
    fn encode(&self, packet: Packet, buf: &mut [u8; MAX_FRAME]) -> usize {
        buf[..SIZE].copy_from_slice(&packet.encode());
        buf[SIZE..SIZE + 8].copy_from_slice(&self.epoch.to_be_bytes());
        buf[SIZE + 8..SIZE + 12].copy_from_slice(&self.offset.to_be_bytes());
        buf[SIZE + 12] = self.desktop.displays().len() as u8;
        let mut used = SIZE + HEADER;
        for d in self.desktop.displays() {
            let item = &mut buf[used..used + RECORD];
            item[..4].copy_from_slice(&d.id.to_be_bytes());
            item[4..8].copy_from_slice(&d.x.to_be_bytes());
            item[8..12].copy_from_slice(&d.y.to_be_bytes());
            item[12..14].copy_from_slice(&d.width.to_be_bytes());
            item[14..16].copy_from_slice(&d.height.to_be_bytes());
            item[16..18].copy_from_slice(&d.mm_width.to_be_bytes());
            item[18..20].copy_from_slice(&d.mm_height.to_be_bytes());
            item[20..].copy_from_slice(&d.name);
            used += RECORD;
        }
        used
    }

    fn decode(buf: &[u8]) -> Option<Self> {
        let records = buf.get(HEADER..)?;
        if records.len() != usize::from(buf[12]) * RECORD
            || records.is_empty()
            || !records.len().is_multiple_of(RECORD)
            || records.len() > MAX_DISPLAYS * RECORD
        {
            return None;
        }
        let epoch = u64::from_be_bytes(buf[..8].try_into().ok()?);
        let offset = i32::from_be_bytes(buf[8..12].try_into().ok()?);
        if epoch == 0 || offset == i32::MIN {
            return None;
        }
        let mut list = Vec::with_capacity(records.len() / RECORD);
        for item in records.chunks_exact(RECORD) {
            let name: [u8; 32] = item[20..].try_into().ok()?;
            if !name
                .iter()
                .all(|b| *b == 0 || *b == b' ' || b.is_ascii_graphic())
            {
                return None;
            }
            list.push(Display {
                id: u32::from_be_bytes(item[..4].try_into().ok()?),
                x: i32::from_be_bytes(item[4..8].try_into().ok()?),
                y: i32::from_be_bytes(item[8..12].try_into().ok()?),
                width: u16::from_be_bytes(item[12..14].try_into().ok()?),
                height: u16::from_be_bytes(item[14..16].try_into().ok()?),
                mm_width: u16::from_be_bytes(item[16..18].try_into().ok()?),
                mm_height: u16::from_be_bytes(item[18..20].try_into().ok()?),
                name,
            });
        }
        Some(Self {
            epoch,
            offset,
            desktop: Desktop::new(list).ok()?,
        })
    }

    pub fn send(&self, paths: &[UdpSocket], packet: Packet) -> io::Result<()> {
        let mut buf = [0; MAX_FRAME];
        let len = self.encode(packet, &mut buf);
        let mut result = Err(io::Error::other("no display path"));
        for socket in paths {
            result = result.or(socket.send(&buf[..len]).map(|_| ()));
        }
        result
    }

    pub fn screen(&self) -> Screen {
        let (x, y, w, h) = self.desktop.bounds();
        Screen {
            origin: Point {
                horizontal: x.into(),
                vertical: y.into(),
            },
            width: w.into(),
            height: h.into(),
        }
    }

    pub fn arrival(&self, row: u16, edge: Edge) -> Option<Motion> {
        let width = self.desktop.dimensions().0;
        let m = Motion {
            x: if edge == Edge::Left { 7 } else { width - 8 },
            y: row,
            epoch: self.epoch,
            critical: 0,
        };
        self.desktop.contains(m).then_some(m)
    }

    // Follow the same panel across a change of global origin or resolution.
    // If it vanished project to the nearest remaining drawable point.
    pub fn relocate(&self, old: &Desktop, point: Point) -> Point {
        if let Some(id) = old.display_id(point) {
            if let (Some(a), Some(b)) = (
                old.displays().iter().find(|d| d.id == id),
                self.desktop.displays().iter().find(|d| d.id == id),
            ) {
                let scale = |p: f64, x: i32, w: u16, y: i32, h: u16| {
                    f64::from(y)
                        + ((p - f64::from(x)) * f64::from(h - 1) / f64::from(w - 1)).round()
                };
                return self.desktop.clamp(Point {
                    horizontal: scale(point.horizontal, a.x, a.width, b.x, b.width),
                    vertical: scale(point.vertical, a.y, a.height, b.y, b.height),
                });
            }
        }
        self.desktop.clamp(point)
    }

    pub fn rebase(&self, old: &Desktop, m: &mut Motion) {
        let point = self.relocate(old, old.point(*m));
        let origin = self.screen().origin;
        m.x = (point.horizontal - origin.horizontal) as u16;
        m.y = (point.vertical - origin.vertical) as u16;
        m.epoch = self.epoch;
    }
}

pub struct Map {
    pub local: Snapshot,
    pub peer: Option<Snapshot>,
    pub link: Option<Link>,
    pub edge: Edge,
}

impl Map {
    pub fn new(desktop: Desktop, cfg: Config) -> Self {
        report("local", &desktop);
        Self {
            local: Snapshot {
                desktop,
                epoch: now().max(1),
                offset: cfg.peer_top_mm,
            },
            peer: None,
            link: None,
            edge: cfg.edge,
        }
    }

    pub fn arrival(&self, row: u16, epoch: u64) -> Option<Motion> {
        if self.local.epoch != epoch || !self.link.as_ref()?.touches_row(row) {
            return None;
        }
        self.local.arrival(row, self.edge)
    }

    pub fn rebuild(&mut self) {
        self.link = self.peer.as_ref().map(|p| {
            Link::new(
                &self.local.desktop,
                &p.desktop,
                self.edge,
                self.local.offset,
            )
        });
    }

    pub fn install(&mut self, peer: Snapshot, motion: &mut Motion) -> bool {
        if let Some(prev) = &self.peer {
            if prev.epoch == peer.epoch {
                return false;
            }
            if motion.epoch == prev.epoch {
                peer.rebase(&prev.desktop, motion);
            }
        }
        report("peer", &peer.desktop);
        self.peer = Some(peer);
        self.rebuild();
        true
    }
}

fn decode(data: &[u8]) -> Option<(Packet, Option<Snapshot>)> {
    let mut packet = Packet::decode(data.get(..SIZE)?)?;
    let tail = &data[SIZE..];
    let snapshot = match &mut packet.body {
        Body::Hello | Body::Ready { .. } | Body::Displays => Some(Snapshot::decode(tail)?),
        Body::Input(_, m) | Body::Beat(m) => {
            m.epoch = u64::from_be_bytes(tail.try_into().ok()?);
            if m.epoch == 0 {
                return None;
            }
            None
        }
        _ if tail.is_empty() => None,
        _ => return None,
    };
    Some((packet, snapshot))
}

pub struct Frame {
    pub packet: Packet,
    pub snapshot: Option<Snapshot>,
    pub time: u64,
}

pub fn receive(socket: &UdpSocket) -> io::Result<Option<Frame>> {
    let mut data = [0; MAX_FRAME + 1];
    match socket.recv(&mut data) {
        Ok(n) => {
            let time = now();
            Ok(decode(&data[..n]).map(|(packet, snapshot)| Frame {
                packet,
                snapshot,
                time,
            }))
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_preserves_signed_origins_sizes_and_model_and_rejects_bad_frames() {
        let mut name = [0; 32];
        name[..11].copy_from_slice(b"DELL P2717H");
        let external = Display {
            id: 42,
            name,
            x: -150,
            y: -1080,
            width: 1920,
            height: 1080,
            mm_width: 598,
            mm_height: 336,
        };
        let internal = Display {
            id: 2,
            width: 1800,
            height: 1169,
            ..Display::default()
        };
        let snapshot = Snapshot {
            desktop: Desktop::new(vec![external, internal]).unwrap(),
            epoch: 9,
            offset: -30,
        };
        let packet = Packet {
            token: 1,
            stamp: 123,
            seq: 1,
            body: Body::Hello,
        };
        let mut buf = [0; MAX_FRAME];
        let n = snapshot.encode(packet, &mut buf);
        assert_eq!(decode(&buf[..n]), Some((packet, Some(snapshot))));
        for len in 0..n {
            assert_eq!(decode(&buf[..len]), None);
        }
        assert_eq!(decode(&buf[..n + 1]), None);
        buf[SIZE + HEADER + 20] = b'\n';
        assert_eq!(decode(&buf[..n]), None);
    }
}
