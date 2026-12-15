//! Core Graphics coordinates stay local. The wire uses unsigned offsets from
//! the union's bounding origin, even for screens above or left of the main one.
use crate::mac::Point;
use crate::proto::{Edge, Input, Motion, MOVE};
use std::io;

pub const MAX_DISPLAYS: usize = 16;
const FALLBACK_PITCH: f64 = 25.4 / 96.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    pub mm_width: u16,
    pub mm_height: u16,
    pub name: [u8; 32],
}

impl Display {
    fn right(&self) -> i32 {
        self.x + i32::from(self.width) - 1
    }

    fn bottom(&self) -> i32 {
        self.y + i32::from(self.height) - 1
    }

    fn edge(&self, edge: Edge) -> i32 {
        match edge {
            Edge::Left => self.x,
            Edge::Right => self.right(),
        }
    }

    fn pitch(&self) -> f64 {
        if self.mm_height != 0 {
            f64::from(self.mm_height) / f64::from(self.height)
        } else if self.mm_width != 0 {
            f64::from(self.mm_width) / f64::from(self.width)
        } else {
            // Virtual screens may lack a physical size. Assume 96 points/in.
            FALLBACK_PITCH
        }
    }

    fn clamp(&self, point: Point) -> Point {
        Point {
            horizontal: point.horizontal.clamp(self.x.into(), self.right().into()),
            vertical: point.vertical.clamp(self.y.into(), self.bottom().into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desktop {
    displays: Vec<Display>,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
}

impl Desktop {
    pub fn new(displays: Vec<Display>) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid display bounds");
        if !(1..=MAX_DISPLAYS).contains(&displays.len()) {
            return Err(invalid());
        }
        let (mut x, mut y) = (i32::MAX, i32::MAX);
        let (mut end_x, mut end_y) = (i32::MIN, i32::MIN);
        for (i, d) in displays.iter().enumerate() {
            let right = d.x.checked_add(i32::from(d.width)).ok_or_else(invalid)?;
            let bottom = d.y.checked_add(i32::from(d.height)).ok_or_else(invalid)?;
            if d.width < 16
                || d.height < 2
                || displays[..i].iter().any(|other| {
                    d.id == other.id
                        || (other.x < right
                            && other.right() >= d.x
                            && other.y < bottom
                            && other.bottom() >= d.y)
                })
            {
                return Err(invalid());
            }
            x = x.min(d.x);
            y = y.min(d.y);
            end_x = end_x.max(right);
            end_y = end_y.max(bottom);
        }
        Ok(Self {
            displays,
            x,
            y,
            width: x.abs_diff(end_x).try_into().map_err(|_| invalid())?,
            height: y.abs_diff(end_y).try_into().map_err(|_| invalid())?,
        })
    }

    pub fn displays(&self) -> &[Display] {
        &self.displays
    }

    pub fn bounds(&self) -> (i32, i32, u16, u16) {
        (self.x, self.y, self.width, self.height)
    }

    pub fn dimensions(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub fn point(&self, motion: Motion) -> Point {
        Point {
            horizontal: f64::from(self.x) + f64::from(motion.x),
            vertical: f64::from(self.y) + f64::from(motion.y),
        }
    }

    pub fn display_id(&self, point: Point) -> Option<u32> {
        self.displays
            .iter()
            .find(|d| {
                point.horizontal >= f64::from(d.x)
                    && point.horizontal < f64::from(d.right() + 1)
                    && point.vertical >= f64::from(d.y)
                    && point.vertical < f64::from(d.bottom() + 1)
            })
            .map(|d| d.id)
    }

    pub fn contains(&self, motion: Motion) -> bool {
        self.display_id(self.point(motion)).is_some()
    }

    // Projection onto an enclosing rectangle would leave the pointer in a
    // gap whenever adjacent displays have different widths or heights.
    pub fn clamp(&self, point: Point) -> Point {
        let mut nearest = Point::default();
        let mut best = f64::INFINITY;
        for display in &self.displays {
            let p = display.clamp(point);
            let d =
                (p.horizontal - point.horizontal).powi(2) + (p.vertical - point.vertical).powi(2);
            if d == 0.0 {
                return p;
            }
            if d < best {
                best = d;
                nearest = p;
            }
        }
        nearest
    }

    pub fn advance(&self, motion: &mut Motion, input: Input) {
        let mut p = self.point(*motion);
        p.horizontal += f64::from(input.first);
        p.vertical += f64::from(input.second);
        let p = self.clamp(p);
        motion.x = (p.horizontal - f64::from(self.x)) as u16;
        motion.y = (p.vertical - f64::from(self.y)) as u16;
    }

    fn edge(&self, edge: Edge) -> i32 {
        match edge {
            Edge::Left => self.x,
            Edge::Right => self.x + i32::from(self.width) - 1,
        }
    }

    pub fn rearmed(&self, point: Point, input: Input, edge: Edge) -> bool {
        let distance = point.horizontal - f64::from(self.edge(edge));
        input.is_motion()
            && match edge {
                Edge::Left => input.first > 0 && distance >= 8.0,
                Edge::Right => input.first < 0 && distance <= -8.0,
            }
    }

    pub fn park(&self, point: Point, edge: Edge) -> Point {
        let inset = if edge == Edge::Left { 8.0 } else { -8.0 };
        self.clamp(Point {
            horizontal: f64::from(self.edge(edge)) + inset,
            vertical: point.vertical.round(),
        })
    }

    // The two blocks meet only along their bounding sides. Walk the rows
    // where the display set changes. The panel nearest that side supplies
    // the physical scale, including rows where the side itself is a wall.
    fn side(&self, edge: Edge) -> Vec<Panel> {
        let boundary = self.edge(edge);
        let mut rows: Vec<_> = self
            .displays
            .iter()
            .flat_map(|d| [d.y, d.bottom() + 1])
            .collect();
        rows.sort_unstable();
        rows.dedup();
        let mut panels = Vec::new();
        let mut top = 0.0;
        for pair in rows.windows(2) {
            let y = pair[0];
            let nearest = self
                .displays
                .iter()
                .filter(|d| d.y <= y && d.bottom() >= y)
                .min_by_key(|d| boundary.abs_diff(d.edge(edge)));
            if let Some(d) = nearest {
                if d.y == y && d.edge(edge) == boundary {
                    panels.push(Panel {
                        start: y - self.y,
                        height: i32::from(d.height),
                        top,
                        pitch: d.pitch(),
                    });
                }
            }
            top += f64::from(pair[1] - y) * nearest.map_or(FALLBACK_PITCH, Display::pitch);
        }
        panels
    }
}

#[derive(Clone, Copy, Debug)]
struct Panel {
    start: i32, // logical row relative to the bounding origin
    height: i32,
    top: f64, // millimetres relative to the top of the local block
    pitch: f64,
}

impl Panel {
    fn bottom(self) -> f64 {
        self.top + f64::from(self.height) * self.pitch
    }

    fn row(self, mm: f64) -> f64 {
        f64::from(self.start) + (mm - self.top) / self.pitch
    }
}

#[derive(Clone, Debug)]
struct Segment {
    first: i32,
    last: i32,
    from: Panel,
    to: Panel,
}

#[derive(Clone, Debug)]
pub struct Link {
    edge: Edge,
    boundary: i32,
    origin_y: i32,
    local_x: u16,
    peer_x: u16,
    segments: Vec<Segment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crossing {
    pub segment: usize,
    pub row: u16,
    pub arrival: Motion,
    pub restore: Motion,
}

impl Link {
    pub fn new(local: &Desktop, peer: &Desktop, edge: Edge, peer_top_mm: i32) -> Self {
        let mut segments = Vec::new();
        let targets = peer.side(edge.opposite());
        for from in local.side(edge) {
            for mut to in targets.iter().copied() {
                to.top += f64::from(peer_top_mm);
                // Half-open physical spans. Avoid adding a spurious row
                // for tiny roundoff at an exact panel boundary.
                let first = (from.row(from.top.max(to.top)) - 1e-8).ceil() as i32;
                let end = (from.row(from.bottom().min(to.bottom())) - 1e-8).ceil() as i32;
                if first < end {
                    segments.push(Segment {
                        first,
                        last: end - 1,
                        from,
                        to,
                    });
                }
            }
        }
        Self {
            edge,
            boundary: local.edge(edge),
            origin_y: local.y,
            local_x: if edge == Edge::Left {
                7
            } else {
                local.width - 8
            },
            peer_x: if edge == Edge::Left {
                peer.width - 8
            } else {
                7
            },
            segments,
        }
    }

    pub fn touches_row(&self, row: u16) -> bool {
        self.segments
            .iter()
            .any(|span| (span.first..=span.last).contains(&i32::from(row)))
    }

    pub fn crossing(&self, point: Point, input: Input) -> Option<Crossing> {
        let dx = point.horizontal - f64::from(self.boundary);
        let outward = match self.edge {
            Edge::Left => dx <= 0.5 && input.first < 0,
            Edge::Right => dx >= -0.5 && input.first > 0,
        };
        if input.kind != MOVE || !outward {
            return None;
        }
        let y = (point.vertical - f64::from(self.origin_y)).floor();
        let (segment, span) = self
            .segments
            .iter()
            .enumerate()
            .find(|(_, s)| (f64::from(s.first)..=f64::from(s.last)).contains(&y))?;
        let fraction = (y - f64::from(span.first)) / f64::from((span.last - span.first).max(1));
        let mm = span.from.top + (y - f64::from(span.from.start)) * span.from.pitch;
        let peer_y = span.to.row(mm).round().clamp(
            f64::from(span.to.start),
            f64::from(span.to.start + span.to.height - 1),
        );
        Some(Crossing {
            segment,
            row: (fraction * f64::from(u16::MAX)).round() as u16,
            arrival: Motion {
                x: self.peer_x,
                y: peer_y as u16,
                ..Motion::default()
            },
            restore: Motion {
                x: self.local_x,
                y: y as u16,
                ..Motion::default()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dell(id: u32) -> Display {
        Display {
            id,
            width: 1920,
            height: 1080,
            mm_width: 598,
            mm_height: 336,
            ..Display::default()
        }
    }

    fn panel() -> Desktop {
        Desktop::new(vec![dell(1)]).unwrap()
    }

    fn open_lid() -> Desktop {
        // CG coordinates are top down. The main panel stays at (0, 0).
        Desktop::new(vec![
            Display {
                id: 2,
                width: 1800,
                height: 1169,
                mm_height: 196,
                ..Display::default()
            },
            Display {
                y: -1080,
                ..dell(1)
            },
        ])
        .unwrap()
    }

    fn point(x: i32, y: i32) -> Point {
        Point {
            horizontal: x.into(),
            vertical: y.into(),
        }
    }

    fn movement(first: i32, second: i32) -> Input {
        Input {
            kind: MOVE,
            first,
            second,
            flags: 0,
        }
    }

    #[test]
    fn clamshell_equal_panels_preserve_every_row_both_ways() {
        let desktop = panel();
        let right = Link::new(&desktop, &desktop, Edge::Right, 0);
        let left = Link::new(&desktop, &desktop, Edge::Left, 0);
        for y in 0..1080 {
            let going = right.crossing(point(1919, y), movement(1, 0)).unwrap();
            let back = left.crossing(point(0, y), movement(-1, 0)).unwrap();
            assert_eq!(desktop.point(going.arrival), point(7, y));
            assert_eq!(desktop.point(back.arrival), point(1912, y));
            assert_eq!(going.arrival, back.restore);
            assert_eq!(going.restore, back.arrival);
        }
        assert!(right.crossing(point(1918, 540), movement(1, 0)).is_none());
        assert!(left.crossing(point(0, 540), movement(1, 0)).is_none());
    }

    #[test]
    fn open_lid_enters_dell_and_can_reach_builtin_without_returning() {
        let mini = panel();
        let laptop = open_lid();
        assert_eq!(laptop.bounds(), (0, -1080, 1920, 2249));
        let going = Link::new(&mini, &laptop, Edge::Right, 0);
        let back = Link::new(&laptop, &mini, Edge::Left, 0);
        let mut cursor = going
            .crossing(point(1919, 540), movement(3, 0))
            .unwrap()
            .arrival;
        assert_eq!(laptop.point(cursor), point(7, -540));
        let left = point(0, -540);
        assert_eq!(laptop.park(left, Edge::Left), point(8, -540));
        assert!(laptop.rearmed(point(8, -540), movement(1, 0), Edge::Left));
        assert_eq!(back.crossing(left, movement(-1, 0)).unwrap().arrival.y, 540);
        laptop.advance(&mut cursor, movement(-7, 540));
        assert_eq!(laptop.display_id(laptop.point(cursor)), Some(2));
        // The left side of the lower display has no peer at this height.
        assert!(back
            .crossing(laptop.point(cursor), movement(-100, 0))
            .is_none());
        laptop.advance(&mut cursor, movement(200, -1));
        assert_eq!(laptop.display_id(laptop.point(cursor)), Some(1));
    }

    #[test]
    fn physically_aligned_overlap_uses_mm_and_limits_resistance_to_each_segment() {
        let two = Desktop::new(vec![
            Display {
                height: 600,
                mm_height: 150,
                ..dell(1)
            },
            Display {
                height: 600,
                mm_height: 150,
                y: 600,
                ..dell(2)
            },
        ])
        .unwrap();
        let one = Desktop::new(vec![Display {
            height: 1000,
            mm_height: 500,
            ..dell(3)
        }])
        .unwrap();
        let link = Link::new(&one, &two, Edge::Left, 50);
        let at = |y| link.crossing(point(0, y), movement(-1, 0));
        assert!(at(99).is_none());
        assert_eq!(at(100).unwrap().row, 0);
        assert_eq!(at(200).unwrap().arrival.y, 200);
        assert_eq!(at(399).unwrap().row, u16::MAX);
        assert_ne!(at(399).unwrap().segment, at(400).unwrap().segment);
        assert_eq!(at(400).unwrap().row, 0);
        assert_eq!(at(500).unwrap().arrival.y, 800);
        assert!(at(700).is_none());
        let reverse = Link::new(&two, &one, Edge::Right, -50);
        assert_eq!(
            reverse
                .crossing(point(1919, 800), movement(1, 0))
                .unwrap()
                .arrival
                .y,
            500
        );
    }

    #[test]
    fn internal_seam_and_recessed_edges_are_walls_between_macs() {
        let local = Desktop::new(vec![
            dell(1),
            Display {
                x: -1920,
                y: 200,
                ..dell(2)
            },
        ])
        .unwrap();
        let link = Link::new(&local, &panel(), Edge::Left, 0);
        assert!(link.crossing(point(0, 500), movement(-100, 0)).is_none());
        assert!(link.crossing(point(0, 100), movement(-100, 0)).is_none());
        assert!(link.crossing(point(-1920, 500), movement(-1, 0)).is_some());
        assert_eq!(local.park(point(-1920, 500), Edge::Left), point(-1912, 500));
        let mut motion = Motion {
            x: 1920,
            y: 500,
            critical: 42,
            ..Motion::default()
        };
        local.advance(&mut motion, movement(-1, 0));
        assert_eq!(local.point(motion), point(-1, 500));
        assert_eq!(motion.critical, 42);
    }

    #[test]
    fn gaps_and_removed_displays_clamp_to_real_surfaces() {
        let laptop = open_lid();
        let gap = Motion {
            x: 1919,
            y: 1082,
            ..Motion::default()
        };
        assert!(!laptop.contains(gap));
        assert_eq!(laptop.clamp(laptop.point(gap)), point(1919, -1));
        let mut active = Motion {
            x: 1000,
            y: 1900,
            ..Motion::default()
        };
        let closed = panel();
        assert!(!closed.contains(active));
        closed.advance(&mut active, movement(0, 0));
        assert!(closed.contains(active));
        assert_eq!(closed.point(active), point(1000, 1079));
        closed.advance(&mut active, movement(i32::MIN, i32::MAX));
        assert_eq!(closed.point(active), point(0, 1079));
    }

    #[test]
    fn malformed_or_oversized_desktops_cannot_create_an_invalid_target() {
        assert!(Desktop::new(vec![]).is_err());
        for other in [
            Display { x: 1920, ..dell(1) },
            dell(2),
            Display {
                x: 1920,
                width: 15,
                ..dell(2)
            },
            Display {
                y: 1080,
                height: 1,
                ..dell(2)
            },
            Display {
                x: i32::MAX,
                ..dell(2)
            },
            Display {
                y: i32::MIN,
                ..dell(2)
            },
        ] {
            assert!(Desktop::new(vec![dell(1), other]).is_err());
        }
    }
}
