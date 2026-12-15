mod bench;
mod client;
mod links;
mod mac;
mod proto;
mod serve;
mod transport;

use links::{Kind, Link};
use proto::Body;
use std::io;
use std::net::SocketAddr;
use transport::{nonce, open, request};

const USAGE: &str = "kopru links [--peer IP]...
kopru bench --peer IP [--peer IP]...
kopru serve --peer IP [--peer IP]... [--check]
kopru client --peer IP [--peer IP]... [--bench-only | --check]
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
            "--bench-only" if command == "client" && !check => bench_only = true,
            "--check" if matches!(command.as_str(), "serve" | "client") && !bench_only => {
                check = true
            }
            _ => return Err(invalid()),
        }
    }
    if command == "links" {
        show_links(&links::list()?, &peers);
        return Ok(());
    }
    if peers.is_empty() || !matches!(command.as_str(), "serve" | "client" | "bench") {
        return Err(invalid());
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
    mac::interactive()?;
    eprintln!("{}", proto::SECURITY);
    let mut sockets = Vec::new();
    for link in links::list()? {
        for &peer in peers.iter().filter(|peer| link.matches(**peer)) {
            let path = describe(&link, peer);
            let socket = match open(&link, peer, command == "client") {
                Ok(socket) => socket,
                Err(error) => {
                    eprintln!("{path}: {error}");
                    continue;
                }
            };
            if command == "client" {
                eprintln!("listening: {path} (bench-only={bench_only})");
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
                        serve::run(socket, reply, end)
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
    client::run(sockets, bench_only)
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("kopru: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
