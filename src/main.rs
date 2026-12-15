mod bench;
mod client;
mod displays;
mod edge;
mod layout;
mod layout_file;
mod layout_wire;
mod links;
mod mac;
mod paths;
mod proto;
mod serve;
mod transport;
mod wifi;
mod wireless_bench;

use links::{Kind, Link};
use proto::{Body, Edge};
use std::io;
use std::net::SocketAddr;
use transport::{nonce, open, request};

const USAGE: &str = "kopru links [--peer IP]...
kopru bench --peer IP [--peer IP]...
kopru bench --wifi [--listen] --peer IP --timeline NEW.csv [--samples N] [--interval-ms 4]
  [--service none|vo|rv] [--dscp 0|46|48] [--copies 1|2|3] [--spacing-ms 0|1|2]
  [--warm-hz 0|100..200] [--qos interactive|default] [--multipath --peer IP%awdl0]
kopru run [--edge left|right] [--layout-file PATH] --peer IP [--peer IP]... [--check] [wireless options]
  [--edge-push PX] [--edge-dwell MS]
kopru serve --peer IP [--peer IP]... [--check] [wireless options]
kopru client --peer IP [--peer IP]... [--bench-only | --check] [wireless options]
Supply both Wi-Fi and AWDL addresses of one Mac for dual delivery.
Use the local interface suffix for scoped IPv6, e.g. fe80::2%en13.";

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

fn address(addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V6(scoped) if scoped.scope_id() != 0 => {
            format!("{}%{}", scoped.ip(), scoped.scope_id())
        }
        _ => addr.ip().to_string(),
    }
}

fn describe(link: &Link, peer: SocketAddr) -> String {
    format!(
        "{} {} {} -> {}",
        link.kind,
        link.name,
        address(link.local),
        address(peer)
    )
}

fn show_links(links: &[Link], peers: &[SocketAddr]) {
    for link in links {
        let mut matched = false;
        for &peer in peers.iter().filter(|peer| link.matches(**peer)) {
            matched = true;
            let probe =
                open(link, peer, false).and_then(|socket| request(&socket, nonce(), 0, Body::Ping));
            let path = describe(link, peer);
            match probe {
                Ok(_) => println!("{path}: reachable"),
                Err(error) => println!("{path}: no reply ({error})"),
            }
        }
        if !matched && link.kind != Kind::Loopback {
            println!(
                "{} {} {}: no matching --peer",
                link.kind,
                link.name,
                address(link.local)
            );
        }
    }
    for &peer in peers {
        if !links.iter().any(|link| link.matches(peer)) {
            println!("{}: no direct interface", address(peer));
        }
    }
}

fn run() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or_else(invalid)?;
    if matches!(command.as_str(), "-h" | "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let mut edge = None;
    let mut layout_file = None;
    let mut resistance = edge::Settings::default();
    let mut wireless = false;
    let mut bench_cfg = wireless_bench::Config::default();
    let mut overrides = Vec::new();
    let mut require_both = false;
    let mut needs_wifi = false;
    let mut peers = Vec::new();
    let mut bench_only = false;
    let mut check = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--peer" => {
                let peer = links::parse_peer(&args.next().ok_or_else(invalid)?)?;
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
            "--layout-file" if command == "run" && layout_file.is_none() => {
                layout_file = Some(args.next().ok_or_else(invalid)?.into());
            }
            "--edge" if command == "run" && edge.is_none() => {
                edge = Some(match args.next().as_deref() {
                    Some("left") => Edge::Left,
                    Some("right") => Edge::Right,
                    _ => return Err(invalid()),
                });
            }
            "--edge-push" | "--edge-dwell" if command == "run" => {
                let value = args
                    .next()
                    .ok_or_else(invalid)?
                    .parse::<u32>()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(invalid)?;
                if arg == "--edge-push" {
                    resistance.push = value;
                } else {
                    resistance.dwell = std::time::Duration::from_millis(value.into());
                }
            }
            "--wifi" if command == "bench" => wireless = true,
            "--listen" if command == "bench" => {
                bench_cfg.listen = true;
                needs_wifi = true;
            }
            "--samples" | "--interval-ms" | "--timeline" if command == "bench" => {
                needs_wifi = true;
                let value = args.next().ok_or_else(invalid)?;
                match arg.as_str() {
                    "--samples" => {
                        bench_cfg.samples = value
                            .parse()
                            .ok()
                            .filter(|v| (1..=1_000_000).contains(v))
                            .ok_or_else(invalid)?
                    }
                    "--interval-ms" => {
                        bench_cfg.interval_ms = value
                            .parse()
                            .ok()
                            .filter(|v| (1..=1000).contains(v))
                            .ok_or_else(invalid)?
                    }
                    _ => bench_cfg.timeline = value,
                }
            }
            "--bench-only" if command == "client" && !check => bench_only = true,
            "--check" if matches!(command.as_str(), "serve" | "client" | "run") && !bench_only => {
                check = true
            }
            _ if matches!(command.as_str(), "bench" | "serve" | "client" | "run") => {
                needs_wifi |= command == "bench";
                if arg == "--multipath" {
                    require_both = true;
                } else {
                    overrides.push((arg, args.next().ok_or_else(invalid)?));
                }
            }
            _ => return Err(invalid()),
        }
    }
    if command == "links" {
        show_links(&links::list()?, &peers);
        return Ok(());
    }
    if peers.is_empty() || !matches!(command.as_str(), "serve" | "client" | "bench" | "run") {
        return Err(invalid());
    }
    let links = links::list()?;
    if command == "run" {
        if peers.iter().any(|peer| peer.ip().is_loopback()) {
            return Err(io::Error::other("loopback is for benchmarks only"));
        }
        if check {
            let _watch = displays::Watch::register()?;
            layout_wire::report("local", &displays::active()?);
        }
        mac::check(true)?;
        let config = layout_file::load(edge, layout_file)?;
        if check {
            return Ok(());
        }
        eprintln!("{}", proto::SECURITY);
        let (paths, options) = paths::open(&links, &peers, &overrides, require_both)?;
        if options.interactive {
            mac::interactive()?;
        } else {
            mac::signals()?;
        }
        return serve::symmetric(paths, config, resistance, options);
    }
    let paths = peers
        .iter()
        .filter_map(|&peer| links.iter().find(|link| link.matches(peer)).map(|l| l.kind))
        .collect::<Vec<_>>();
    let mut options =
        if paths.len() == peers.len() && (wireless || (command != "bench" && !bench_only)) {
            wifi::Options::preferred(&paths)
        } else {
            wifi::Options::default()
        };
    if (needs_wifi && !wireless) || (require_both && !options.multipath) {
        return Err(invalid());
    }
    for (arg, value) in overrides {
        options.parse(&arg, &value)?;
    }
    if command != "bench" && !bench_only {
        if peers.iter().any(|peer| peer.ip().is_loopback()) {
            return Err(io::Error::other("loopback is for benchmarks only"));
        }
        mac::check(command == "serve")?;
        if check {
            return Ok(());
        }
    }
    if options.interactive {
        mac::interactive()?;
    } else {
        mac::signals()?;
    }
    if wireless {
        return wireless_bench::run(&links, &peers, options, bench_cfg);
    }
    eprintln!("{}", proto::SECURITY);
    let mut sockets = Vec::new();
    let mut kinds = Vec::new();
    for link in links {
        for &peer in peers.iter().filter(|peer| link.matches(**peer)) {
            let wifi = matches!(link.kind, Kind::Wifi | Kind::Awdl);
            if options.multipath && !wifi {
                continue;
            }
            let path = describe(&link, peer);
            let socket = match open(&link, peer, command == "client") {
                Ok(socket) => socket,
                Err(error) => {
                    eprintln!("{path}: {error}");
                    continue;
                }
            };
            if wifi && command != "bench" {
                options.configure(&socket)?;
                eprintln!("wireless: {options:?}");
            }
            if command == "client" || options.multipath {
                eprintln!("bound: {path} (bench-only={bench_only})");
                kinds.push(link.kind);
                sockets.push(socket);
                continue;
            }
            let probe = if command == "bench" {
                Body::Ping
            } else {
                Body::Hello
            };
            match request(&socket, nonce(), 0, probe) {
                Ok((reply, end)) => {
                    eprintln!("using: {path}");
                    return if command == "bench" {
                        bench::run(&socket)
                    } else {
                        serve::run(
                            vec![socket],
                            reply,
                            end,
                            if wifi {
                                options
                            } else {
                                wifi::Options::default()
                            },
                        )
                    };
                }
                Err(error) => eprintln!("{path}: {error}"),
            }
        }
    }
    if sockets.is_empty() {
        return Err(io::Error::other(
            "no usable path to explicit peer; check kopru links and client",
        ));
    }
    if options.multipath {
        if kinds != [Kind::Wifi, Kind::Awdl] {
            return Err(io::Error::other(
                "multipath requires one infra and one AWDL peer",
            ));
        }
        if command == "serve" {
            // Before sharing any input, check that both addresses reached
            // the same live receiver. This is not cryptographic pairing.
            let (primary, _) = request(&sockets[0], nonce(), 0, Body::Hello)?;
            let (reply, end) = request(&sockets[1], nonce(), 0, Body::Hello)?;
            if primary.body != reply.body {
                return Err(io::Error::other(
                    "wireless peers did not offer the same session",
                ));
            }
            return serve::run(sockets, reply, end, options);
        }
    }
    client::run(sockets, bench_only, options.multipath)
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("kopru: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
