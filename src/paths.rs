use crate::links::{Kind, Link};
use crate::transport;
use crate::wifi::Options;
use std::io;
use std::net::{SocketAddr, UdpSocket};

#[cfg(not(test))]
const PORT: u16 = 48724;
// Synthetic two-Mac tests can never send to a live desktop endpoint.
#[cfg(test)]
const PORT: u16 = 48725;

// links::list puts active wired interfaces first. Keep at most one socket
// per wireless kind, even when both IPv4 and IPv6 match the router.
fn select<T, S>(
    candidates: impl Iterator<Item = (Kind, T)>,
    require_both: bool,
    mut bind: impl FnMut(T) -> io::Result<S>,
) -> io::Result<(Vec<S>, Vec<Kind>)> {
    let mut sockets = Vec::new();
    let mut kinds = Vec::new();
    let mut error = io::Error::other("no matching active interface for explicit peer");
    for (kind, candidate) in candidates {
        let wireless = matches!(kind, Kind::Wifi | Kind::Awdl);
        if kind == Kind::Loopback || (require_both && !wireless) || kinds.contains(&kind) {
            continue;
        }
        match bind(candidate) {
            Ok(socket) => {
                sockets.push(socket);
                kinds.push(kind);
                if !wireless || sockets.len() == 2 {
                    break;
                }
            }
            Err(e) => error = e,
        }
    }
    if sockets.is_empty() {
        return Err(error);
    }
    if require_both && sockets.len() != 2 {
        return Err(io::Error::other(
            "multipath requires one Wi-Fi peer and one scoped AWDL peer",
        ));
    }
    Ok((sockets, kinds))
}

pub fn open(
    links: &[Link],
    peers: &[SocketAddr],
    overrides: &[(String, String)],
    require_both: bool,
) -> io::Result<(Vec<UdpSocket>, Options)> {
    let candidates = links.iter().flat_map(|link| {
        peers
            .iter()
            .copied()
            .filter_map(move |peer| link.matches(peer).then_some((link.kind, (link, peer))))
    });
    let (sockets, kinds) = select(candidates, require_both, |(link, peer)| {
        let socket = transport::bind(link, peer, false, PORT, PORT)?;
        eprintln!("bound: {} port={PORT}", crate::describe(link, peer));
        Ok(socket)
    })?;
    let mut options = Options::preferred(&kinds);
    for (arg, value) in overrides {
        options.parse(arg, value)?;
    }
    if matches!(kinds[0], Kind::Wifi | Kind::Awdl) {
        for socket in &sockets {
            options.configure(socket)?;
        }
        eprintln!("wireless: {options:?}");
    } else {
        options = Options {
            interactive: options.interactive,
            ..Options::default()
        };
    }
    Ok((sockets, options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    #[test]
    fn wired_priority_stops_before_opening_wireless_sockets() {
        let paths = [
            (Thunderbolt, 1),
            (UsbNcm, 2),
            (Ethernet, 3),
            (Wifi, 4),
            (Awdl, 5),
        ];
        let (bound, kinds) = select(paths.into_iter(), false, |id| match id {
            1 => Err(io::Error::from(io::ErrorKind::AddrNotAvailable)),
            2 => Ok(id),
            _ => panic!("a better wired path is already bound"),
        })
        .unwrap();
        assert_eq!(bound, [2]);
        assert_eq!(kinds, [UsbNcm]);
    }

    #[test]
    fn failed_cable_falls_back_to_one_router_path_and_awdl() {
        let paths = [(Ethernet, 1), (Wifi, 2), (Wifi, 3), (Awdl, 4)];
        let (bound, kinds) = select(paths.into_iter(), false, |id| match id {
            1 => Err(io::Error::from(io::ErrorKind::AddrNotAvailable)),
            3 => panic!("only one router path per session"),
            _ => Ok(id),
        })
        .unwrap();
        assert_eq!(bound, [2, 4]);
        assert_eq!(kinds, [Wifi, Awdl]);
        let options = Options::preferred(&kinds);
        assert!(options.multipath);
        assert_eq!(options.service, 4);
    }

    #[test]
    fn loopback_and_incomplete_required_pairs_are_rejected() {
        assert!(select([(Loopback, 0)].into_iter(), false, Ok).is_err());
        assert!(select([(UsbNcm, 0), (Wifi, 1)].into_iter(), true, Ok).is_err());
        let (_, kinds) = select([(Wifi, 0)].into_iter(), false, Ok).unwrap();
        assert_eq!(kinds, [Wifi]);
        assert!(!Options::preferred(&kinds).multipath);
    }
}
