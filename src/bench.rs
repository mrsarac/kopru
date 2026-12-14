use crate::proto::*;
use crate::transport::{nonce, request};
use std::io;
use std::net::UdpSocket;

pub const SAMPLES: usize = 10_000;

// Keep the same per-crossing totals at the tap, socket and post boundaries.
// No event contents, key codes, or coordinates.
#[derive(Default, Debug, PartialEq)]
pub struct InputCounts([u64; OTHER_DRAG as usize + 1]);

impl InputCounts {
    pub fn record(&mut self, kind: u8) {
        self.0[kind as usize] += 1;
    }

    pub fn report(&self, label: &str) {
        let count = |kind: u8| self.0[kind as usize];
        eprintln!(
            "{label}: move={} key_down={} key_up={} modifiers={} button_down={} button_up={} drag={} scroll={}",
            count(MOVE), count(KEY_DOWN), count(KEY_UP), count(FLAGS),
            count(LEFT_DOWN) + count(RIGHT_DOWN) + count(OTHER_DOWN),
            count(LEFT_UP) + count(RIGHT_UP) + count(OTHER_UP),
            count(LEFT_DRAG) + count(RIGHT_DRAG) + count(OTHER_DRAG),
            count(SCROLL)
        );
    }
}

#[derive(Default)]
pub struct Clock {
    best: Option<(u64, i128)>,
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

    pub fn elapsed(&self, local: u64, remote: u64) -> Option<i128> {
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
