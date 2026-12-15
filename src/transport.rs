use crate::links::Link;
use crate::proto::{Body, Packet, SIZE};
use std::ffi::CString;
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

const SERVER: u16 = 48720;
const CLIENT: u16 = 48721;
pub const SILENCE: Duration = Duration::from_secs(2);
pub const TICK: Duration = Duration::from_secs(1);

pub fn now() -> u64 {
    clock(libc::CLOCK_UPTIME_RAW)
}

pub fn clock(id: libc::clockid_t) -> u64 {
    extern "C" {
        fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    }
    unsafe { clock_gettime_nsec_np(id) }
}

pub fn nonce() -> u64 {
    let mut value = 0u64;
    unsafe { libc::arc4random_buf((&raw mut value).cast(), 8) };
    value.max(1)
}

pub fn open(link: &Link, peer: SocketAddr, client: bool) -> io::Result<UdpSocket> {
    bind(link, peer, client, SERVER, CLIENT)
}

pub fn bind(
    link: &Link,
    mut peer: SocketAddr,
    client: bool,
    server_port: u16,
    client_port: u16,
) -> io::Result<UdpSocket> {
    let mut local = link.local;
    local.set_port(if client { client_port } else { server_port });
    peer.set_port(if client { server_port } else { client_port });
    let socket = UdpSocket::bind(local)?;
    let name = CString::new(link.name.as_str())?;
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    let (level, option) = if local.is_ipv4() {
        (libc::IPPROTO_IP, libc::IP_BOUND_IF)
    } else {
        (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF)
    };
    if index == 0
        || unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                level,
                option,
                (&raw const index).cast(),
                size_of_val(&index) as _,
            )
        } != 0
    {
        return Err(io::Error::last_os_error());
    }
    socket.connect(peer)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

pub fn send(socket: &UdpSocket, packet: Packet) -> io::Result<()> {
    if let Body::Input(_, motion) | Body::Beat(motion) = packet.body {
        if motion.epoch != 0 {
            let mut data = [0; SIZE + 8];
            data[..SIZE].copy_from_slice(&packet.encode());
            data[SIZE..].copy_from_slice(&motion.epoch.to_be_bytes());
            return socket.send(&data).map(|_| ());
        }
    }
    socket.send(&packet.encode()).map(|_| ())
}

pub fn receive(socket: &UdpSocket) -> io::Result<Option<(Packet, u64)>> {
    let mut buffer = [0; SIZE + 1];
    match socket.recv(&mut buffer) {
        Ok(length) => {
            let time = now();
            Ok(Packet::decode(&buffer[..length]).map(|frame| (frame, time)))
        }
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub fn descriptor(socket: &UdpSocket) -> libc::pollfd {
    libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

pub fn wait(fds: &mut [libc::pollfd], timeout: Duration) -> io::Result<()> {
    let millis = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128);
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, millis as _) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

pub fn request(socket: &UdpSocket, token: u64, seq: u32, body: Body) -> io::Result<(Packet, u64)> {
    let mut fds = [descriptor(socket)];
    let deadline = Instant::now() + Duration::from_millis(500);
    let stamp = now();
    send(
        socket,
        Packet {
            token,
            seq,
            stamp,
            body,
        },
    )?;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        wait(&mut fds, left)?;
        if let Some((reply, end)) = receive(socket)? {
            if (reply.token, reply.seq, reply.stamp) == (token, seq, stamp)
                && matches!(
                    (body, reply.body),
                    (Body::Ping, Body::Pong { .. }) | (Body::Hello, Body::Ready { .. })
                )
            {
                return Ok((reply, end));
            }
            if reply.token == token && reply.seq < seq && matches!(reply.body, Body::Pong { .. }) {
                eprintln!("late pong: seq={} waiting_for={seq}", reply.seq);
            }
        }
    }
    Err(io::Error::new(
        ErrorKind::TimedOut,
        "no matching reply from client",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_connected_peer_can_deliver_valid_packets() -> io::Result<()> {
        let receiver = UdpSocket::bind("127.0.0.1:0")?;
        let expected = UdpSocket::bind("127.0.0.1:0")?;
        let other = UdpSocket::bind("127.0.0.1:0")?;
        receiver.connect(expected.local_addr()?)?;
        receiver.set_nonblocking(true)?;
        let packet = Packet {
            token: nonce(),
            seq: 1,
            stamp: now(),
            body: Body::Enter(0),
        };
        let destination = receiver.local_addr()?;
        other.send_to(&packet.encode(), destination)?;
        assert!(receive(&receiver)?.is_none());
        expected.send_to(&packet.encode(), destination)?;
        wait(&mut [descriptor(&receiver)], TICK)?;
        assert_eq!(receive(&receiver)?.map(|reply| reply.0), Some(packet));
        Ok(())
    }
}
