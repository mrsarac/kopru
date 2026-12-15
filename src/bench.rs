use crate::proto::*;
use crate::transport::{nonce, request};
use std::io;
use std::net::UdpSocket;

pub const SAMPLES: usize = 10_000;

// Keep the same per-crossing totals at the tap, socket and post boundaries.
// No event contents, key codes, or coordinates.
#[derive(Default, Debug, PartialEq)]
pub struct InputCounts {
    events: [u64; OTHER_DRAG as usize + 1],
    wheel: u64,
    momentum: u64,
}

impl InputCounts {
    pub fn record(&mut self, input: Input) {
        self.events[input.kind as usize] += 1;
        if input.kind == SCROLL {
            let scroll = input.scroll();
            self.wheel += u64::from(scroll.wheel);
            self.momentum += u64::from(scroll.momentum != 0);
        }
    }

    pub fn moves(&self) -> u64 {
        self.events[MOVE as usize]
    }

    pub fn only_moves(&self) -> bool {
        self.events.iter().sum::<u64>() == self.moves()
    }

    pub fn report(&self, label: &str) {
        let count = |kind: u8| self.events[kind as usize];
        eprintln!(
            "{label}: move={} key_down={} key_up={} modifiers={} button_down={} button_up={} drag={} scroll={} pixel={} momentum={} wheel={}",
            count(MOVE), count(KEY_DOWN), count(KEY_UP), count(FLAGS),
            count(LEFT_DOWN) + count(RIGHT_DOWN) + count(OTHER_DOWN),
            count(LEFT_UP) + count(RIGHT_UP) + count(OTHER_UP),
            count(LEFT_DRAG) + count(RIGHT_DRAG) + count(OTHER_DRAG),
            count(SCROLL), count(SCROLL) - self.wheel, self.momentum, self.wheel
        );
    }
}

// Record both ends of each stage for the same acknowledged event. The ring
// keeps only outstanding sender timings, never event payloads.
pub struct Timings {
    pending: Vec<(u32, u64, u64)>,
    stages: [Vec<i128>; 5],
    clock: Clock,
}

impl Timings {
    pub fn new() -> Self {
        Self {
            pending: vec![(0, 0, 0); 1024],
            stages: std::array::from_fn(|_| Vec::with_capacity(SAMPLES)),
            clock: Clock::default(),
        }
    }

    pub fn sending(&mut self, seq: u32, tap: u64, send: u64) {
        let slot = seq as usize % self.pending.len();
        self.pending[slot] = (seq, tap, send);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.stages[0].len()
    }

    pub fn ack(&mut self, seq: u32, event: u64, received: u64, posted: u64, end: u64) {
        let (id, tap, send) = self.pending[seq as usize % self.pending.len()];
        if id != seq || tap == 0 || self.stages[0].len() >= SAMPLES {
            return;
        }
        // Measure the offset from this crossing's own request/reply pairs.
        // A delayed idle handshake after peer suspension can be asymmetric.
        self.clock.calibrate(send, received, posted, end);
        let total = i128::from(posted) - i128::from(event);
        let before = i128::from(tap) - i128::from(event);
        let callback = i128::from(send) - i128::from(tap);
        let client = i128::from(posted) - i128::from(received);
        let path = total - before - callback - client;
        let values = [before, callback, path, client, total];
        for (samples, ns) in self.stages.iter_mut().zip(values) {
            samples.push(ns);
        }
    }

    fn align(&mut self, offset: i128) -> [usize; 4] {
        let mut largest = [0; 4];
        for i in 0..self.stages[0].len() {
            self.stages[2][i] -= offset;
            self.stages[4][i] -= offset;
            if self.stages[4][i] > 5_000_000 {
                let index = (0..4).max_by_key(|&stage| self.stages[stage][i]).unwrap();
                largest[index] += 1;
            }
        }
        largest
    }

    pub fn finish(&mut self) {
        let Some((rtt, offset)) = self.clock.best.take() else {
            for stage in &mut self.stages {
                stage.clear();
            }
            eprintln!("input-to-post estimate: no calibrated samples");
            return;
        };
        let slowest = self.align(offset);
        eprintln!("input calibration: best_network_rtt_ns={rtt}");
        let labels = [
            "event-to-tap",
            "tap-to-send",
            "send-to-receive estimate",
            "receive-to-post",
            "input-to-post estimate",
        ];
        eprintln!(
            "largest stage for inputs over 5 ms: before_tap={} callback={} path={} client={}",
            slowest[0], slowest[1], slowest[2], slowest[3]
        );
        for (label, values) in labels.into_iter().zip(&mut self.stages) {
            report(label, values);
            values.clear();
        }
    }
}

#[derive(Default)]
pub(crate) struct Clock {
    pub(crate) best: Option<(u64, i128)>,
}

impl Clock {
    pub fn calibrate(&mut self, start: u64, received: u64, sent: u64, end: u64) {
        let Some(delay) = (end - start).checked_sub(sent - received) else {
            return;
        };
        let offset =
            (i128::from(received) - i128::from(start) + i128::from(sent) - i128::from(end)) / 2;
        if self.best.is_none_or(|(best, _)| delay < best) {
            self.best = Some((delay, offset));
        }
    }

    #[cfg(test)]
    fn elapsed(&self, local: u64, remote: u64) -> Option<i128> {
        self.best
            .map(|(_, offset)| i128::from(remote) - i128::from(local) - offset)
    }
}

fn percentile(sorted: &[i128], percent: usize) -> i128 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

pub fn report(label: &str, values: &mut [i128]) {
    if values.is_empty() {
        eprintln!("{label}: no samples");
        return;
    }
    values.sort_unstable();
    let millis = |percent| percentile(values, percent) as f64 / 1e6;
    println!(
        "{label}: n={} p50={:.6} p95={:.6} p99={:.6} ms",
        values.len(),
        millis(50),
        millis(95),
        millis(99)
    );
}

pub fn run(socket: &UdpSocket) -> io::Result<()> {
    let mut clock = Clock::default();
    let mut round_trips = Vec::with_capacity(SAMPLES);
    let mut arrivals = Vec::with_capacity(SAMPLES);
    let token = nonce();
    let mut missed = 0;
    for seq in 1.. {
        if crate::mac::stopping() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "benchmark stopped",
            ));
        }
        match request(socket, token, seq, Body::Ping) {
            Ok((reply, end)) => {
                let Body::Pong { received, sent } = reply.body else {
                    unreachable!()
                };
                clock.calibrate(reply.stamp, received, sent, end);
                round_trips.push(i128::from(end - reply.stamp));
                arrivals.push(i128::from(received) - i128::from(reply.stamp));
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut && missed < 100 => {
                missed += 1;
                eprintln!("bench timeout: seq={seq}");
            }
            Err(error) => return Err(error),
        }
        if round_trips.len() == SAMPLES {
            break;
        }
    }
    let (delay, offset) = clock
        .best
        .ok_or_else(|| io::Error::other("no usable timing sample"))?;
    for arrival in &mut arrivals {
        *arrival -= offset;
    }
    println!("timeouts={missed} best_network_rtt_ns={delay}");
    report("round trip", &mut round_trips);
    report("one-way transport estimate (no injection)", &mut arrivals);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_times_match_one_event_and_ignore_overwritten_slots() {
        let mut t = Timings::new();
        t.sending(2, 1, 2);
        t.sending(1026, 6_000_000, 6_000_010);
        t.ack(2, 10, 100, 300, 400);
        t.ack(1026, 10, 6_000_090, 6_000_120, 6_000_100);
        assert_eq!(t.clock.best, Some((60, 50)));
        let slowest = t.align(50);
        assert_eq!(t.stages.map(|v| v[0]), [5_999_990, 10, 30, 30, 6_000_060]);
        assert_eq!(slowest, [1, 0, 0, 0]);
    }

    #[test]
    fn best_path_excludes_responder_work() {
        let mut clock = Clock::default();
        clock.calibrate(100, 160, 170, 140);
        clock.calibrate(200, 260, 310, 270);
        assert_eq!(clock.elapsed(300, 360), Some(10));
    }

    #[test]
    fn nearest_rank() {
        let values: Vec<_> = (1..=10_000).collect();
        assert_eq!(percentile(&values, 99), 9900);
        assert_eq!(percentile(&values, 50), 5000);
    }
}
