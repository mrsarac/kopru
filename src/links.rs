use std::ffi::{CStr, CString};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::{fmt, io, mem, ptr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Thunderbolt,
    UsbNcm,
    Ethernet,
    Wifi,
    Awdl,
    Loopback,
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Thunderbolt => "Thunderbolt Bridge",
            Self::UsbNcm => "USB-NCM",
            Self::Ethernet => "Ethernet",
            Self::Wifi => "Wi-Fi",
            Self::Awdl => "AWDL",
            Self::Loopback => "Loopback",
        })
    }
}

#[derive(Debug, Clone)]
pub struct Link {
    pub name: String,
    pub kind: Kind,
    pub local: SocketAddr,
    mask: u128,
}

fn unicast(ip: IpAddr) -> bool {
    if ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => !v4.is_broadcast(),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().is_none(),
    }
}

pub fn parse_peer(input: &str) -> io::Result<SocketAddr> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a unicast IP without a port, with %interface or %index for link-local IPv6",
        )
    };
    let (host, zone) = input
        .split_once('%')
        .map_or((input, None), |(host, zone)| (host, Some(zone)));
    let ip = host.parse::<IpAddr>().map_err(|_| invalid())?;
    match ip {
        IpAddr::V6(v6) if v6.is_unicast_link_local() => {
            let zone = zone
                .filter(|zone| zone.len() < libc::IF_NAMESIZE && !zone.contains(['%', ':']))
                .ok_or_else(invalid)?;
            let scope = if zone.bytes().all(|byte| byte.is_ascii_digit()) {
                zone.parse::<u32>().map_err(|_| invalid())?
            } else {
                let name = CString::new(zone).map_err(|_| invalid())?;
                unsafe { libc::if_nametoindex(name.as_ptr()) }
            };
            if scope == 0 {
                return Err(invalid());
            }
            Ok(SocketAddrV6::new(v6, 0, 0, scope).into())
        }
        _ if zone.is_none() && unicast(ip) => Ok(SocketAddr::new(ip, 0)),
        _ => Err(invalid()),
    }
}

impl Link {
    pub fn matches(&self, peer: SocketAddr) -> bool {
        if self.kind == Kind::Loopback {
            return peer.ip() == self.local.ip();
        }
        if !unicast(peer.ip()) || peer.ip().is_loopback() || peer.ip() == self.local.ip() {
            return false;
        }
        match (self.local, peer) {
            (SocketAddr::V4(local), SocketAddr::V4(remote)) => {
                let mask = self.mask as u32;
                let host_mask = !mask;
                let host = remote.ip().to_bits() & host_mask;
                (local.ip().to_bits() ^ remote.ip().to_bits()) & mask == 0
                    && (host_mask <= 1 || (host != 0 && host != host_mask))
            }
            (SocketAddr::V6(local), SocketAddr::V6(remote)) => {
                local.scope_id() == remote.scope_id()
                    && remote.ip().is_unicast_link_local() == (remote.scope_id() != 0)
                    && (local.ip().to_bits() ^ remote.ip().to_bits()) & self.mask == 0
            }
            _ => false,
        }
    }
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOBSDNameMatching(port: u32, options: u32, name: *const libc::c_char) -> *mut libc::c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut libc::c_void) -> u32;
    fn IORegistryEntryGetParentEntry(
        entry: u32,
        plane: *const libc::c_char,
        parent: *mut u32,
    ) -> i32;
    fn IOObjectConformsTo(object: u32, class: *const libc::c_char) -> i32;
    fn IOObjectRelease(object: u32) -> i32;
}

fn has_ncm_driver(name: &CStr) -> bool {
    unsafe {
        let matching = IOBSDNameMatching(0, 0, name.as_ptr());
        if matching.is_null() {
            return false;
        }
        let interface = IOServiceGetMatchingService(0, matching);
        if interface == 0 {
            return false;
        }
        let mut driver = 0;
        let result = IORegistryEntryGetParentEntry(interface, c"IOService".as_ptr(), &mut driver);
        IOObjectRelease(interface);
        if result != 0 {
            return false;
        }
        let ncm = IOObjectConformsTo(driver, c"AppleUSBNCMData".as_ptr()) != 0;
        IOObjectRelease(driver);
        ncm
    }
}

fn en_kind(fd: RawFd, name: &CStr) -> Kind {
    const SIOCGIFFUNCTIONALTYPE: libc::c_ulong = 0xc02069ad;
    const SIOCGIFDIRECTLINK: libc::c_ulong = 0xc02069de;
    const IFRTYPE_FUNCTIONAL_WIFI_INFRA: u32 = 3;
    let mut req: libc::ifreq = unsafe { mem::zeroed() };
    for (out, &byte) in req.ifr_name.iter_mut().zip(name.to_bytes()) {
        *out = byte as libc::c_char;
    }
    unsafe {
        if libc::ioctl(fd, SIOCGIFFUNCTIONALTYPE, &mut req) == 0
            && req.ifr_ifru.ifru_functional_type == IFRTYPE_FUNCTIONAL_WIFI_INFRA
        {
            return Kind::Wifi;
        }
        req.ifr_ifru.ifru_intval = 0;
        if has_ncm_driver(name)
            || (libc::ioctl(fd, SIOCGIFDIRECTLINK, &mut req) == 0 && req.ifr_ifru.ifru_intval != 0)
        {
            return Kind::UsbNcm;
        }
    }
    Kind::Ethernet
}

unsafe fn octets<const SIZE: usize>(sa: *const libc::sockaddr, offset: usize) -> [u8; SIZE] {
    let mut bytes = [0; SIZE];
    let len = unsafe { (*sa).sa_len as usize }
        .saturating_sub(offset)
        .min(SIZE);
    if len != 0 {
        unsafe { ptr::copy_nonoverlapping(sa.cast::<u8>().add(offset), bytes.as_mut_ptr(), len) };
    }
    bytes
}

unsafe fn candidate(ifa: &libc::ifaddrs, fd: RawFd) -> Option<Link> {
    let active = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
    let addr = ifa.ifa_addr;
    let mask = ifa.ifa_netmask;
    if ifa.ifa_flags & active != active
        || addr.is_null()
        || mask.is_null()
        || ifa.ifa_name.is_null()
    {
        return None;
    }
    let bsd_name = unsafe { CStr::from_ptr(ifa.ifa_name) };
    let name = bsd_name.to_str().ok()?;
    let (local, mask) = match unsafe { (*addr).sa_family as i32 } {
        libc::AF_INET => {
            let offset = mem::offset_of!(libc::sockaddr_in, sin_addr);
            let ip = Ipv4Addr::from(unsafe { octets::<4>(addr, offset) });
            let mask = u32::from_be_bytes(unsafe { octets(mask, offset) });
            (SocketAddr::from((ip, 0)), u128::from(mask))
        }
        libc::AF_INET6 => {
            let offset = mem::offset_of!(libc::sockaddr_in6, sin6_addr);
            let mut bytes = unsafe { octets::<16>(addr, offset) };
            let mut scope = 0;
            if Ipv6Addr::from(bytes).is_unicast_link_local() {
                bytes[2..4].fill(0);
                scope = unsafe { libc::if_nametoindex(ifa.ifa_name) };
                if scope == 0 {
                    return None;
                }
            }
            let ip = SocketAddrV6::new(Ipv6Addr::from(bytes), 0, 0, scope);
            let mask = u128::from_be_bytes(unsafe { octets(mask, offset) });
            (SocketAddr::V6(ip), mask)
        }
        _ => return None,
    };
    if mask == 0 || !unicast(local.ip()) {
        return None;
    }
    let kind = match name {
        "lo0" if local.ip() == Ipv4Addr::LOCALHOST => Kind::Loopback,
        "bridge0" => Kind::Thunderbolt,
        // Only a peer explicitly scoped to this interface can select AWDL.
        "awdl0" if matches!(local, SocketAddr::V6(v6) if v6.scope_id() != 0) => Kind::Awdl,
        _ => {
            name.strip_prefix("en")?.parse::<u32>().ok()?;
            en_kind(fd, bsd_name)
        }
    };
    Some(Link {
        name: name.into(),
        kind,
        local,
        mask,
    })
}

fn prioritize(links: &mut [Link]) {
    links.sort_unstable_by(|left, right| (&left.name, left.local).cmp(&(&right.name, right.local)));
    for group in links.chunk_by_mut(|left, right| left.name == right.name) {
        if group[0].kind == Kind::Ethernet
            && group
                .iter()
                .all(|link| matches!(link.local, SocketAddr::V6(addr) if addr.scope_id() != 0))
        {
            for link in group {
                link.kind = Kind::UsbNcm;
            }
        }
    }
    links.sort_by_key(|link| link.kind);
}

pub fn list() -> io::Result<Vec<Link>> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut head = ptr::null_mut();
    let mut links = Vec::new();
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut current = head;
        while let Some(ifa) = current.as_ref() {
            if let Some(link) = candidate(ifa, fd.as_raw_fd()) {
                links.push(link);
            }
            current = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    prioritize(&mut links);
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(name: &str, kind: Kind, ip: &str) -> Link {
        let local = parse_peer(ip).unwrap();
        let mask = if local.is_ipv4() {
            0xffffff00
        } else {
            u128::MAX << 64
        };
        Link {
            name: name.into(),
            kind,
            local,
            mask,
        }
    }

    #[test]
    fn priority() {
        use Kind::*;
        let mut links = [
            link("lo0", Loopback, "127.0.0.1"),
            link("awdl0", Awdl, "fe80::1%16"),
            link("en0", Wifi, "192.168.1.1"),
            link("en1", Ethernet, "10.0.0.1"),
            link("en13", Ethernet, "fe80::1%17"),
            link("bridge0", Thunderbolt, "10.10.10.1"),
        ];
        prioritize(&mut links);
        assert_eq!(
            links.map(|link| link.kind),
            [Thunderbolt, UsbNcm, Ethernet, Wifi, Awdl, Loopback]
        );
    }

    #[test]
    fn usb_with_ipv4_keeps_both_addresses_ahead_of_ethernet() {
        use Kind::*;
        let mut links = [
            link("en1", Ethernet, "10.0.0.1"),
            link("en15", UsbNcm, "169.254.1.1"),
            link("en15", UsbNcm, "fe80::1%20"),
        ];
        prioritize(&mut links);
        assert_eq!(links.map(|link| link.kind), [UsbNcm, UsbNcm, Ethernet]);
    }

    #[test]
    fn scoped_peer() {
        let named = parse_peer("fe80::2%lo0").unwrap();
        assert!(matches!(named, SocketAddr::V6(addr) if addr.port() == 0 && addr.scope_id() != 0));
        let cable = link("en13", Kind::UsbNcm, "fe80::1%17");
        assert!(cable.matches(parse_peer("fe80::2%17").unwrap()));
        assert!(!cable.matches(parse_peer("fe80::2%13").unwrap()));
        assert!(!cable.matches("[fe80::2]:0".parse().unwrap()));
        assert!(!cable.matches(parse_peer("10.0.0.2").unwrap()));
    }

    #[test]
    fn awdl_only_matches_its_own_scope() {
        let direct = link("awdl0", Kind::Awdl, "fe80::1%16");
        let wifi = link("en0", Kind::Wifi, "fe80::3%12");
        let peer = parse_peer("fe80::2%16").unwrap();
        assert!(direct.matches(peer));
        assert!(!wifi.matches(peer));
        assert!(!direct.matches(parse_peer("fe80::2%12").unwrap()));
        assert!(!direct.matches(parse_peer("fe80::1%16").unwrap()));
        assert!(!direct.matches(parse_peer("192.168.1.2").unwrap()));
    }

    #[test]
    fn subnet_and_loopback() {
        let lan = link("en0", Kind::Wifi, "192.168.1.1");
        assert!(lan.matches(parse_peer("192.168.1.2").unwrap()));
        assert!(!lan.matches(parse_peer("192.168.2.2").unwrap()));
        assert!(!lan.matches(parse_peer("192.168.1.255").unwrap()));
        let lo = link("lo0", Kind::Loopback, "127.0.0.1");
        assert!(lo.matches(parse_peer("127.0.0.1").unwrap()));
        assert!(!lo.matches(parse_peer("127.0.0.2").unwrap()));
    }

    #[test]
    fn rejects_ambiguous_peers() {
        for input in [
            "",
            "0.0.0.0",
            "::",
            "fe80::1",
            "fe80::1%0",
            "127.0.0.1:42",
            "[fe80::1%2]:42",
            "10.0.0.1%2",
        ] {
            assert!(parse_peer(input).is_err(), "{input}");
        }
    }
}
