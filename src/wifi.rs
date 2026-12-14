// Per-socket experiments shared by the wireless bench and live input.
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
    pub fn parse(&mut self, arg: &str, args: &mut impl Iterator<Item = String>) -> io::Result<()> {
        let mut next = || args.next().ok_or_else(crate::invalid);
        match arg {
            "--service" => {
                self.service = match next()?.as_str() {
                    "none" => 0,
                    "vo" => 4,
                    "rv" => 5,
                    _ => return Err(crate::invalid()),
                }
            }
            "--dscp" => {
                self.dscp = match next()?.as_str() {
                    "0" => 0,
                    "46" => 46,
                    "48" => 48,
                    _ => return Err(crate::invalid()),
                }
            }
            "--qos" => {
                self.interactive = match next()?.as_str() {
                    "interactive" => true,
                    "default" => false,
                    _ => return Err(crate::invalid()),
                }
            }
            "--copies" => {
                self.copies = next()?
                    .parse()
                    .ok()
                    .filter(|v| (1..=3).contains(v))
                    .ok_or_else(crate::invalid)?
            }
            "--spacing-ms" => {
                self.spacing_ms = next()?
                    .parse()
                    .ok()
                    .filter(|v| *v <= 2)
                    .ok_or_else(crate::invalid)?
            }
            "--warm-hz" => {
                self.warm_hz = next()?
                    .parse()
                    .ok()
                    .filter(|v| *v == 0 || (100..=200).contains(v))
                    .ok_or_else(crate::invalid)?
            }
            "--multipath" => self.multipath = true,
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
    let mut result = Err(io::Error::other("no path"));
    for socket in paths {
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
