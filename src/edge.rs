use std::collections::VecDeque;
use std::time::Duration;

pub const COOLDOWN: Duration = Duration::from_millis(300);
const WINDOW: Duration = Duration::from_millis(400);
const MAX_DWELL_GAP: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub struct Settings {
    pub push: u32,
    pub dwell: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            push: 60,
            dwell: Duration::from_millis(250),
        }
    }
}

struct Contact {
    start: Duration,
    last: Duration,
}

pub struct Resistance {
    pub settings: Settings,
    pub buttons: u32,
    contact: Option<Contact>,
    segment: Option<usize>,
    // At most one bucket per millisecond in the inclusive sliding window.
    samples: VecDeque<(u64, u32)>,
    distance: u64,
}

impl Default for Resistance {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            buttons: 0,
            contact: None,
            segment: None,
            samples: VecDeque::with_capacity(WINDOW.as_millis() as usize + 1),
            distance: 0,
        }
    }
}

impl Resistance {
    pub fn reset(&mut self) {
        self.contact = None;
        self.samples.clear();
        self.distance = 0;
    }

    pub fn crossing(
        &mut self,
        hit: Option<crate::layout::Crossing>,
        dx: i32,
        time: Duration,
    ) -> Option<crate::layout::Crossing> {
        let segment = hit.map(|c| c.segment);
        if self.segment != segment {
            self.reset();
            self.segment = segment;
        }
        hit.filter(|c| self.allows(Some(c.row), dx, time))
    }

    // Only physical outward MOVE events at the boundary have a row.
    // Use time on the input Mac, so a delayed packet cannot create a dwell.
    pub fn allows(&mut self, row: Option<u16>, dx: i32, time: Duration) -> bool {
        const CORNER: u16 = u16::MAX.div_ceil(10);
        if self.buttons != 0 || !matches!(row, Some(y) if (CORNER..=u16::MAX - CORNER).contains(&y))
        {
            self.reset();
            return false;
        }
        let Some(contact) = self
            .contact
            .as_mut()
            .filter(|c| time >= c.last && time - c.last <= WINDOW)
        else {
            // Discard the approach, even if a single large delta hit the edge.
            self.reset();
            self.contact = Some(Contact {
                start: time,
                last: time,
            });
            return false;
        };
        if time - contact.last > MAX_DWELL_GAP {
            contact.start = time;
        }
        contact.last = time;
        let ms = time.as_millis() as u64;
        while let Some(&(at, px)) = self.samples.front() {
            if ms - at <= WINDOW.as_millis() as u64 {
                break;
            }
            self.samples.pop_front();
            self.distance -= u64::from(px);
        }
        let px = dx.unsigned_abs();
        self.distance += u64::from(px);
        if let Some((_, sum)) = self.samples.back_mut().filter(|(at, _)| *at == ms) {
            *sum = sum.saturating_add(px);
        } else {
            self.samples.push_back((ms, px));
        }
        if self.distance >= u64::from(self.settings.push)
            || time - contact.start >= self.settings.dwell
        {
            eprintln!(
                "edge: push_px={} dwell_ms={}",
                self.distance,
                (time - contact.start).as_millis()
            );
            self.reset();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    const MID: Option<u16> = Some(32768);

    #[test]
    fn approach_corners_inward_motion_and_long_pauses_cannot_supply_pressure() {
        let mut gate = Resistance::default();
        for row in [None, Some(0), Some(6500), Some(59000), Some(65535)] {
            assert!(!gate.allows(MID, 300, ms(0)));
            assert!(!gate.allows(MID, 59, ms(1)));
            assert!(!gate.allows(row, 200, ms(2)));
            assert!(!gate.allows(MID, 100, ms(3)));
            assert!(!gate.allows(MID, 100, ms(404)));
            assert!(!gate.allows(MID, -59, ms(405)));
            assert!(gate.allows(MID, -1, ms(804)));
        }
    }

    #[test]
    fn dwell_needs_continued_outward_events_and_push_has_a_deadline() {
        let mut gate = Resistance::default();
        for time in [0, 250, 350, 450, 499] {
            assert!(!gate.allows(MID, 1, ms(time)));
        }
        assert!(gate.allows(MID, 1, ms(500)));
        assert!(!gate.allows(MID, 500, ms(0)));
        assert!(!gate.allows(MID, 59, ms(200)));
        assert!(gate.allows(MID, 1, ms(401)));
        for (time, dx) in [(0, 500), (1, 58), (210, 1), (402, 1)] {
            assert!(!gate.allows(MID, dx, ms(time)));
        }
        assert!(gate.allows(MID, 58, ms(402)));
    }

    #[test]
    fn compare_thresholds_on_fixed_traces() {
        // Replay 16 ms steps after first contact. The two short brushes
        // should stay local, both sustained pushes should cross.
        let traces = [(5, 9), (1, 11), (4, 16), (1, 20)];
        for (push, dwell, expected) in [
            (40, 150, [true, true, true, true]),
            (60, 250, [false, false, true, true]),
            (80, 350, [false, false, false, false]),
        ] {
            let actual = traces.map(|(dx, steps)| {
                let mut gate = Resistance {
                    settings: Settings {
                        push,
                        dwell: ms(dwell),
                    },
                    ..Resistance::default()
                };
                assert!(!gate.allows(MID, 500, ms(0)));
                (1..=steps).any(|step| gate.allows(MID, dx, ms(step * 16)))
            });
            eprintln!("push={push} dwell={dwell} crossings={actual:?}");
            assert_eq!(actual, expected);
        }
    }
}
