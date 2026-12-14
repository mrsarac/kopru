// Both endpoints generate the same paced train. The receiver records the
// first copy of each sequence, independently of whether its reply gets lost.
use crate::bench::{report, Clock, SAMPLES};
use crate::links::{self, Kind};
use crate::proto::{Body, Packet};
use crate::transport::{bind, descriptor, nonce, now, receive, send, wait};
use crate::wifi::{broadcast, Options, Schedule};
use std::io::{self, BufWriter, Write};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct Config {
    pub listen: bool,
    pub samples: usize,
    pub interval_ms: u64,
    pub timeline: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: false,
            samples: SAMPLES,
            interval_ms: 4,
            timeline: String::new(),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Row {
    sent: u64,
    rtt: u64,
    incoming: Option<(u64, u64, usize)>,
}

fn handshake(paths: &[UdpSocket], fds: &mut [libc::pollfd], cfg: &Config) -> io::Result<Packet> {
    let hello = Packet {
        token: nonce(),
        seq: cfg.samples as u32,
        stamp: cfg.interval_ms,
        body: Body::Hello,
    };
    let end = Instant::now() + Duration::from_secs(10);
    let mut next = Instant::now();
    while Instant::now() < end && !crate::mac::stopping() {
        if !cfg.listen && Instant::now() >= next {
            if let Err(e) = broadcast(paths, hello) {
                if e.kind() != io::ErrorKind::ConnectionRefused {
                    return Err(e);
                }
            }
            next = Instant::now() + Duration::from_millis(250);
        }
        let deadline = if cfg.listen { end } else { next.min(end) };
        wait(fds, deadline.saturating_duration_since(Instant::now()))?;
        for (fd, socket) in fds.iter().zip(paths) {
            if fd.revents == 0 {
                continue;
            }
            // The other endpoint may still be starting over SSH.
            let packet = match receive(socket) {
                Ok(Some((packet, _))) => packet,
                Ok(None) => continue,
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => continue,
                Err(e) => return Err(e),
            };
            if packet.body == Body::Hello && packet.seq == hello.seq && packet.stamp == hello.stamp
            {
                if cfg.listen {
                    broadcast(paths, packet)?;
                    return Ok(packet);
                }
                if packet == hello {
                    return Ok(hello);
                }
            }
        }
    }
    Err(io::Error::other(
        "no matching Wi-Fi bench handshake (check peer, samples and interval)",
    ))
}

fn cpu_ns() -> u64 {
    crate::transport::clock(libc::CLOCK_PROCESS_CPUTIME_ID)
}

pub fn run(peers: &[SocketAddr], opts: Options, cfg: Config) -> io::Result<()> {
    if cfg.timeline.is_empty() || peers.len() != 1 + usize::from(opts.multipath) {
        return Err(crate::invalid());
    }
    let links = links::list()?;
    let mut paths = Vec::new();
    let mut labels = Vec::new();
    for peer in peers {
        let link = links
            .iter()
            .find(|l| {
                matches!(l.kind, Kind::Wifi | Kind::Awdl | Kind::Loopback) && l.matches(*peer)
            })
            .ok_or_else(|| io::Error::other("no matching wireless interface"))?;
        let label = match link.kind {
            Kind::Awdl => "awdl",
            Kind::Loopback => "loopback",
            _ => "infra",
        };
        labels.push(label);
        let socket = bind(link, *peer, cfg.listen, 48722, 48723)?;
        opts.configure(&socket)?;
        paths.push(socket);
    }
    if opts.multipath && !(labels.contains(&"infra") && labels.contains(&"awdl")) {
        return Err(io::Error::other(
            "multipath requires one infra and one AWDL peer",
        ));
    }
    let file = std::fs::File::create_new(&cfg.timeline)?;
    let mut fds: Vec<_> = paths.iter().map(descriptor).collect();
    let mut rows = vec![Row::default(); cfg.samples];
    let mut schedule = Schedule::new(opts);
    let mut clock = Clock::default();
    eprintln!(
        "wifi {labels:?} {opts:?} n={} interval_ms={}",
        cfg.samples, cfg.interval_ms
    );
    let hello = handshake(&paths, &mut fds, &cfg)?;
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i128
        - i128::from(now());
    let start = Instant::now() + Duration::from_millis(250);
    let interval = Duration::from_millis(cfg.interval_ms);
    let finish = start + interval * cfg.samples as u32;
    let end = finish + Duration::from_secs(1);
    let mut index = 0;
    let mut elapsed = None;
    let mut next = start;
    let mut cpu = 0;
    let mut duplicates = 0;
    while Instant::now() < end {
        if crate::mac::stopping() {
            return Err(io::Error::other("interrupted"));
        }
        if Instant::now() >= next && index < rows.len() {
            if index == 0 {
                cpu = cpu_ns();
                schedule.start(hello.token);
            }
            let stamp = now();
            let ping = Packet {
                token: hello.token,
                seq: index as u32 + 1,
                stamp,
                body: Body::Ping,
            };
            rows[index].sent = stamp;
            schedule.submit(&paths, ping)?;
            index += 1;
            next += interval;
        }
        if index == rows.len() && elapsed.is_none() && Instant::now() >= finish {
            elapsed = Some(cpu_ns().saturating_sub(cpu));
            schedule.stop_warm();
        }
        let deadline = schedule.service(&paths, if elapsed.is_none() { next } else { end });
        wait(&mut fds, deadline.saturating_duration_since(Instant::now()))?;
        for (path, (fd, socket)) in fds.iter().zip(&paths).enumerate() {
            if fd.revents == 0 {
                continue;
            }
            let (packet, at) = match receive(socket) {
                Ok(Some(frame)) => frame,
                Ok(None) => continue,
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && index == rows.len() => {
                    continue
                }
                Err(e) => return Err(e),
            };
            if packet.token != hello.token {
                continue;
            }
            if cfg.listen && packet == hello {
                broadcast(&paths, hello)?;
                continue;
            }
            if packet.seq > cfg.samples as u32 {
                continue;
            }
            match packet.body {
                Body::Ping => {
                    if packet.seq != 0 {
                        let row = &mut rows[packet.seq as usize - 1];
                        if row.incoming.is_some() {
                            duplicates += 1;
                            continue;
                        }
                        row.incoming = Some((packet.stamp, at, path));
                    }
                    send(
                        socket,
                        Packet {
                            body: Body::Pong {
                                received: at,
                                sent: now(),
                            },
                            ..packet
                        },
                    )?;
                }
                Body::Pong { received, sent } if packet.seq > 0 => {
                    let row = &mut rows[packet.seq as usize - 1];
                    if row.sent == packet.stamp && row.sent != 0 && row.rtt == 0 {
                        row.rtt = at - row.sent;
                        clock.calibrate(row.sent, received, sent, at);
                    }
                }
                _ => {}
            }
        }
    }
    schedule.stop();
    if index != rows.len() {
        return Err(io::Error::other("incomplete sample train"));
    }
    let (best, offset) = clock
        .best
        .ok_or_else(|| io::Error::other("no clock samples"))?;
    let mut out = BufWriter::new(file);
    writeln!(out, "seq,epoch_ms,arrival_ms,delay_us,path,rtt_us")?;
    let mut incoming = Vec::new();
    let mut rtts = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        write!(out, "{},", i + 1)?;
        if let Some((stamp, at, path)) = row.incoming {
            let local_sent = i128::from(stamp) - offset;
            let latency = i128::from(at) - local_sent;
            incoming.push(latency);
            write!(
                out,
                "{},{},{},{},",
                (epoch + local_sent) / 1_000_000,
                (epoch + i128::from(at)) / 1_000_000,
                latency / 1000,
                labels[path]
            )?;
        } else {
            write!(out, ",,,,")?;
        }
        if row.rtt > 0 {
            rtts.push(i128::from(row.rtt));
            write!(out, "{}", row.rtt / 1000)?;
        }
        writeln!(out)?;
    }
    out.flush()?;
    println!(
        "sent={index} lost={} duplicates={duplicates} min_rtt_us={} active_cpu_pct={:.3}",
        rows.len() - incoming.len(),
        best / 1000,
        100. * elapsed.unwrap_or_default() as f64 / (finish - start).as_nanos() as f64
    );
    report("inbound one-way estimate", &mut incoming);
    report("outbound RTT", &mut rtts);
    Ok(())
}
