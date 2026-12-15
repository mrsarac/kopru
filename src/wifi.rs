// Per-socket experiments shared by the wireless bench and live input.
use crate::links::Kind;
use crate::proto::{Body, Packet};
use crate::transport::{now, send};
use std::collections::VecDeque;
use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub service: i32,
    pub dscp: i32,
    pub copies: usize,
    pub spacing_ms: u64,
    pub warm_hz: u32,
    pub interactive: bool,
    pub multipath: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            service: 0,
            dscp: 0,
            copies: 1,
            spacing_ms: 0,
            warm_hz: 0,
            interactive: true,
            multipath: false,
        }
    }
}

impl Options {
    // Never discover or guess a second peer. Only the two explicitly supplied
    // addresses of a Wi-Fi + AWDL pair share a sequence space.
    pub fn preferred(paths: &[Kind]) -> Self {
        match paths {
            [Kind::Wifi, Kind::Awdl] | [Kind::Awdl, Kind::Wifi] => Self {
                service: 4, // NET_SERVICE_TYPE_VO
                multipath: true,
                ..Self::default()
            },
            [Kind::Wifi] => Self {
                copies: 2,
                spacing_ms: 2,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    pub fn parse(&mut self, arg: &str, value: &str) -> io::Result<()> {
        match arg {
            "--service" => {
                self.service = match value {
                    "none" => 0,
                    "vo" => 4,
                    "rv" => 5,
                    _ => return Err(crate::invalid()),
                }
            }
            "--dscp" => {
                self.dscp = match value {
                    "0" => 0,
                    "46" => 46,
                    "48" => 48,
                    _ => return Err(crate::invalid()),
                }
            }
            "--qos" => {
                self.interactive = match value {
                    "interactive" => true,
                    "default" => false,
                    _ => return Err(crate::invalid()),
                }
            }
            "--copies" => {
                self.copies = value
                    .parse()
                    .ok()
                    .filter(|v| (1..=3).contains(v))
                    .ok_or_else(crate::invalid)?
            }
            "--spacing-ms" => {
                self.spacing_ms = value
                    .parse()
                    .ok()
                    .filter(|v| *v <= 2)
                    .ok_or_else(crate::invalid)?
            }
            "--warm-hz" => {
                self.warm_hz = value
                    .parse()
                    .ok()
                    .filter(|v| *v == 0 || (100..=200).contains(v))
                    .ok_or_else(crate::invalid)?
            }
            _ => return Err(crate::invalid()),
        }
        Ok(())
    }

    pub fn configure(&self, socket: &UdpSocket) -> io::Result<()> {
        // Darwin SDK sys/socket.h. Verify local acceptance, not over-air priority.
        const SO_NET_SERVICE_TYPE: i32 = 0x1116;
        if self.service != 0 {
            set(socket, libc::SOL_SOCKET, SO_NET_SERVICE_TYPE, self.service)?;
        }
        if self.dscp != 0 {
            let (level, option) = if socket.local_addr()?.is_ipv4() {
                (libc::IPPROTO_IP, libc::IP_TOS)
            } else {
                (libc::IPPROTO_IPV6, libc::IPV6_TCLASS)
            };
            set(socket, level, option, self.dscp << 2)?;
        }
        Ok(())
    }
}

fn set(socket: &UdpSocket, level: i32, option: i32, value: i32) -> io::Result<()> {
    let fd = socket.as_raw_fd();
    let mut len = size_of_val(&value) as libc::socklen_t;
    let mut readback = 0i32;
    unsafe {
        if libc::setsockopt(fd, level, option, (&raw const value).cast(), len) != 0
            || libc::getsockopt(fd, level, option, (&raw mut readback).cast(), &mut len) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if readback != value {
        return Err(io::Error::other(format!(
            "socket option {option}: requested {value}, got {readback}"
        )));
    }
    Ok(())
}

// The first copy is synchronous. Two bounded FIFO queues keep delayed copies
// ordered even when copy 2 of event B precedes copy 3 of event A.
const LIMIT: usize = 256;
pub struct Schedule {
    options: Options,
    queues: [VecDeque<(Instant, Packet)>; 2],
    warm: Option<(Instant, Duration, u64)>,
}

pub fn broadcast(paths: &[UdpSocket], packet: Packet) -> io::Result<()> {
    let Some((first, rest)) = paths.split_first() else {
        return Err(io::Error::other("no path"));
    };
    let mut result = send(first, packet);
    for socket in rest {
        // Always attempt both paths. One successful send is sufficient.
        result = result.or(send(socket, packet));
    }
    result
}

impl Schedule {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            queues: std::array::from_fn(|_| VecDeque::with_capacity(LIMIT)),
            warm: None,
        }
    }

    pub fn start(&mut self, token: u64) {
        if self.options.warm_hz > 0 {
            let interval = Duration::from_secs(1) / self.options.warm_hz;
            self.warm = Some((Instant::now() + interval, interval, token));
        }
    }

    pub fn stop_warm(&mut self) {
        self.warm = None;
    }

    pub fn stop(&mut self) {
        self.warm = None;
        for queue in &mut self.queues {
            queue.clear();
        }
    }

    pub fn submit(&mut self, paths: &[UdpSocket], packet: Packet) -> io::Result<()> {
        let start = Instant::now();
        broadcast(paths, packet)?;
        for copy in 1..self.options.copies {
            let queue = &mut self.queues[copy - 1];
            if self.options.spacing_ms == 0 {
                let _ = broadcast(paths, packet);
            } else if queue.len() < LIMIT {
                queue.push_back((
                    start + Duration::from_millis(self.options.spacing_ms * copy as u64),
                    packet,
                ));
            }
        }
        Ok(())
    }

    // Called by the event loop, never a worker or a sleep in the tap.
    pub fn service(&mut self, paths: &[UdpSocket], mut deadline: Instant) -> Instant {
        let time = Instant::now();
        for queue in &mut self.queues {
            while let Some(&(due, packet)) = queue.front() {
                if due > time {
                    deadline = deadline.min(due);
                    break;
                }
                queue.pop_front();
                let _ = broadcast(paths, packet);
            }
        }
        if let Some((due, interval, token)) = &mut self.warm {
            if time >= *due {
                // Out-of-band ping never advances control or feeds its watchdog.
                let _ = broadcast(
                    paths,
                    Packet {
                        token: *token,
                        seq: 0,
                        stamp: now(),
                        body: Body::Ping,
                    },
                );
                *due = time + *interval;
            }
            deadline = deadline.min(*due);
        }
        deadline
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::receive;

    fn pair() -> (UdpSocket, UdpSocket) {
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        a.connect(b.local_addr().unwrap()).unwrap();
        b.connect(a.local_addr().unwrap()).unwrap();
        b.set_nonblocking(true).unwrap();
        (a, b)
    }

    fn read(socket: &UdpSocket) -> Packet {
        let mut fds = [crate::transport::descriptor(socket)];
        crate::transport::wait(&mut fds, Duration::from_secs(1)).unwrap();
        receive(socket).unwrap().unwrap().0
    }

    fn ping() -> Packet {
        Packet {
            token: 1,
            seq: 7,
            stamp: 42,
            body: Body::Ping,
        }
    }

    #[test]
    fn immediate_copies_use_both_paths_and_preserve_ids() {
        let (a, b) = pair();
        let (c, d) = pair();
        let mut schedule = Schedule::new(Options {
            copies: 3,
            multipath: true,
            ..Default::default()
        });
        schedule.submit(&[a, c], ping()).unwrap();
        for socket in [b, d] {
            for _ in 0..3 {
                assert_eq!(read(&socket), ping());
            }
            assert!(receive(&socket).unwrap().is_none());
        }
    }

    #[test]
    fn delayed_copies_and_keep_warm_are_active_only() {
        let (a, b) = pair();
        let sockets = [a];
        let mut schedule = Schedule::new(Options {
            copies: 3,
            spacing_ms: 2,
            warm_hz: 125,
            ..Default::default()
        });
        let idle = Instant::now() + Duration::from_secs(1);
        assert_eq!(schedule.service(&sockets, idle), idle);
        schedule.start(9);
        schedule.submit(&sockets, ping()).unwrap();
        let first = schedule.queues[0][0].0;
        assert_eq!(schedule.queues[1][0].0 - first, Duration::from_millis(2));
        assert_eq!(read(&b), ping());
        assert!(receive(&b).unwrap().is_none());
        // Advance the scheduled deadlines without sleeping in the test.
        schedule.queues[0][0].0 = Instant::now();
        schedule.queues[1][0].0 = idle;
        schedule.warm.as_mut().unwrap().0 = Instant::now();
        assert!(schedule.service(&sockets, idle) < idle);
        assert_eq!(read(&b), ping());
        let probe = read(&b);
        assert_eq!((probe.token, probe.seq, probe.body), (9, 0, Body::Ping));
        schedule.stop();
        assert_eq!(schedule.service(&sockets, idle), idle);
        assert!(schedule.queues.iter().all(VecDeque::is_empty));
        assert!(receive(&b).unwrap().is_none());
    }

    #[test]
    fn wireless_defaults_require_explicit_paths_and_allow_overrides() {
        let mut single = Options::preferred(&[Kind::Wifi]);
        assert_eq!(
            (single.copies, single.spacing_ms, single.multipath),
            (2, 2, false)
        );
        single.parse("--copies", "1").unwrap();
        assert_eq!(single.copies, 1);
        let mut pair = Options::preferred(&[Kind::Awdl, Kind::Wifi]);
        assert_eq!(
            (pair.service, pair.multipath, pair.warm_hz, pair.copies),
            (4, true, 0, 1)
        );
        pair.parse("--service", "none").unwrap();
        assert_eq!(pair.service, 0);
        assert_eq!(
            Options::preferred(&[Kind::Wifi, Kind::Wifi]),
            Options::default()
        );
        assert_eq!(
            Options::preferred(&[Kind::UsbNcm, Kind::Wifi]),
            Options::default()
        );
        assert_eq!(Options::preferred(&[Kind::Awdl]), Options::default());
    }

    #[test]
    fn bounds_experimental_settings() {
        for (flag, value) in [
            ("--copies", "0"),
            ("--copies", "4"),
            ("--spacing-ms", "3"),
            ("--service", "unknown"),
            ("--dscp", "255"),
            ("--warm-hz", "201"),
            ("--qos", "unknown"),
        ] {
            assert!(Options::default().parse(flag, value).is_err());
        }
    }
}
