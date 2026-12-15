// Exercise two real connected UDP endpoints. Only desktop parking and
// CGEventPost are replaced in these tests. No app receives test input.
use super::*;
use crate::layout::Display;

fn test_map(edge: Edge) -> Map {
    Map::new(
        Desktop::new(vec![Display {
            id: 1,
            width: 200,
            height: 100,
            ..Display::default()
        }])
        .unwrap(),
        Config {
            edge,
            peer_top_mm: 0,
        },
    )
}
use crate::proto::{
    Scroll, FLAGS, KEY_UP, LEFT_DOWN, LEFT_DRAG, LEFT_UP, OTHER_DOWN, OTHER_UP, RIGHT_DOWN,
    RIGHT_UP,
};
use crate::transport::{descriptor, wait};

fn endpoint(paths: Vec<UdpSocket>, edge: Edge) -> Endpoint {
    mac::SIMULATED.set(true);
    let options = Options {
        multipath: paths.len() == 2,
        ..Options::default()
    };
    Endpoint::idle(paths, Screen::test(200, 100), Some(test_map(edge)), options).unwrap()
}

fn pair(edge: Edge, n: usize) -> (Endpoint, Endpoint) {
    let (a, b) = (0..n)
        .map(|_| {
            let a = UdpSocket::bind("127.0.0.1:0").unwrap();
            let b = UdpSocket::bind("127.0.0.1:0").unwrap();
            a.connect(b.local_addr().unwrap()).unwrap();
            b.connect(a.local_addr().unwrap()).unwrap();
            a.set_nonblocking(true).unwrap();
            b.set_nonblocking(true).unwrap();
            (a, b)
        })
        .unzip();
    (endpoint(a, edge), endpoint(b, edge.opposite()))
}

fn read_one(ep: &mut Endpoint, index: usize) -> Body {
    wait(&mut [descriptor(&ep.paths[index])], TICK).unwrap();
    let body = ep.read(index).unwrap().expect("expected packet");
    assert!(!(ep.receiver.active() && ep.cursor.is_some()));
    body
}

fn offers(a: &mut Endpoint, b: &mut Endpoint) {
    for ep in [&mut *a, &mut *b] {
        ep.next_tick = Instant::now();
        ep.deadline();
    }
    for i in 0..a.paths.len() {
        assert_eq!(read_one(a, i), Body::Hello);
        assert_eq!(read_one(b, i), Body::Hello);
        assert!(matches!(read_one(a, i), Body::Ready { .. }));
        assert!(matches!(read_one(b, i), Body::Ready { .. }));
        if i + 1 < a.paths.len() {
            assert_eq!((a.token, b.token), (0, 0));
        }
    }
    assert!(a.token != 0 && b.token != 0);
}

fn input(kind: u8, first: i32, second: i32, flags: u64) -> Input {
    Input {
        kind,
        first,
        second,
        flags,
    }
}

fn movement(dx: i32) -> Input {
    input(MOVE, dx, 0, 0)
}
fn direction(edge: Edge) -> i32 {
    if edge == Edge::Left {
        -1
    } else {
        1
    }
}

fn tap(ep: &mut Endpoint, input: Input, synthetic: bool) -> bool {
    let x = if input.first.signum() == direction(ep.edge) {
        if ep.edge == Edge::Right {
            ep.screen.width - 1.0
        } else {
            0.0
        }
    } else {
        ep.screen.width / 2.0
    };
    let point = Point {
        horizontal: x + ep.screen.origin.horizontal,
        vertical: ep.screen.origin.vertical + ep.screen.height.min(1080.0) / 2.0,
    };
    let event = if synthetic {
        mac::create_post_event(input, point, 2)
    } else {
        mac::create_event(input, point, 2)
    }
    .unwrap();
    unsafe {
        let result = on_input(null_mut(), input.kind.into(), event, (&raw mut *ep).cast());
        mac::CFRelease(event);
        result.is_null()
    }
}

fn request_entry(ep: &mut Endpoint) {
    let dx = direction(ep.edge);
    assert!(!tap(ep, movement(-dx), false));
    assert!(!tap(ep, movement(dx * 500), false));
    assert!(!tap(ep, movement(dx * 59), false));
    assert!(tap(ep, movement(dx), false));
    assert!(ep.cursor.is_some());
    assert!(ep.last_ack.is_none());
}

fn enter(a: &mut Endpoint, b: &mut Endpoint) {
    offers(a, b);
    request_entry(a);
    assert!(matches!(read_one(b, 0), Body::Enter(_)));
    assert!(matches!(read_one(a, 0), Body::Ack { .. }));
    assert!(b.receiver.active());
    assert_eq!(a.last_ack, Some(0));
}

fn sequence(edge: Edge) -> [Input; 13] {
    let cmd = 1 << 20;
    [
        movement(direction(edge) * 30),
        input(KEY_DOWN, 0, 0, 0),
        input(KEY_UP, 0, 0, 0),
        input(FLAGS, 55, 0, cmd),
        input(KEY_DOWN, 0, 0, cmd),
        input(KEY_UP, 0, 0, cmd),
        input(FLAGS, 55, 0, 0),
        input(SCROLL, -2, 1, 0).with_scroll(Scroll {
            wheel: true,
            ..Scroll::default()
        }),
        input(SCROLL, 8, -2, 0).with_scroll(Scroll {
            phase: 2,
            ..Scroll::default()
        }),
        input(SCROLL, -4, 1, 0).with_scroll(Scroll {
            momentum: 2,
            ..Scroll::default()
        }),
        input(LEFT_DOWN, 0, 1, 0),
        input(LEFT_DRAG, 3, 5, 0),
        input(LEFT_UP, 0, 1, 0),
    ]
}

#[test]
fn both_directions_preserve_wheel_drag_keys_and_hysteresis() {
    for edge in [Edge::Right, Edge::Left] {
        let (mut a, mut b) = pair(edge, 2);
        offers(&mut a, &mut b);
        assert!(!tap(&mut a, movement(direction(edge)), true));
        assert!(a.cursor.is_none());
        request_entry(&mut a);
        // Even a key arriving while waiting for Enter ACK must never leak.
        let mut expected = InputCounts::default();
        for event in sequence(edge) {
            assert!(!tap(&mut a, event, true));
            assert!(tap(&mut a, event, false));
            expected.record(event);
        }
        assert_eq!(a.sent, InputCounts::default());
        for i in [1, 0] {
            assert!(matches!(read_one(&mut b, i), Body::Enter(_)));
        }
        assert!(matches!(read_one(&mut a, 1), Body::Ack { .. }));
        for (i, event) in sequence(edge).into_iter().enumerate() {
            let path = i % 2;
            for index in [path, 1 - path] {
                assert!(matches!(read_one(&mut b,index), Body::Input(got,_) if got==event));
            }
            assert!(matches!(read_one(&mut a, path), Body::Ack { .. }));
        }
        assert_eq!(a.sent, expected);
        assert_eq!(a.captured, expected);
        assert_eq!(b.receiver.posted(), &expected);
        eprintln!("synthetic {edge:?} -> {:?}", edge.opposite());
        b.receiver.posted().report("reconstructed");
        assert!(tap(&mut a, movement(-direction(edge) * 500), false));
        read_one(&mut b, 0);
        assert!(matches!(read_one(&mut a, 0), Body::Ack { .. }));
        assert!(tap(&mut a, movement(-direction(edge) * 60), false));
        read_one(&mut b, 0);
        let back = read_one(&mut a, 0);
        assert!(matches!(back, Body::BackAt { .. }));
        // The delayed copies of contact and push must repeat the mapped row.
        for _ in 0..2 {
            read_one(&mut b, 1);
            assert_eq!(read_one(&mut a, 0), back);
        }
        assert!(a.cursor.is_none() && !b.receiver.active());
        assert!(a.next_tick <= Instant::now() && b.next_tick <= Instant::now());
        // Emulate refreshed offers. Outward movement and synthetic warps
        // alone cannot re-arm either Mac.
        for ep in [&mut a, &mut b] {
            ep.token = 42;
            let dx = direction(ep.edge);
            assert!(!tap(ep, movement(-dx), true));
            assert!(!tap(ep, movement(dx), false));
            assert!(!ep.armed);
            assert!(!tap(ep, movement(-dx), false));
            assert!(ep.armed);
            assert_eq!(ep.arm_at - ep.next_tick, Duration::from_millis(300));
            assert!(!tap(ep, movement(dx * 500), false));
            assert!(!tap(ep, movement(dx * 60), false));
            ep.arm_at = Instant::now();
            request_entry(ep);
        }
    }
}

#[test]
fn button_chords_block_local_entry_until_a_new_push_after_all_releases() {
    for edge in [Edge::Right, Edge::Left] {
        let (mut a, mut b) = pair(edge, 1);
        offers(&mut a, &mut b);
        let dx = direction(edge) * 100;
        for (down, up, button) in [
            (LEFT_DOWN, LEFT_UP, 0),
            (RIGHT_DOWN, RIGHT_UP, 1),
            (OTHER_DOWN, OTHER_UP, 31),
        ] {
            assert!(!tap(&mut a, movement(dx), false));
            assert!(!tap(&mut a, input(down, button, 1, 0), false));
            assert!(!tap(&mut a, input(OTHER_DOWN, 3, 1, 0), false));
            assert!(!tap(&mut a, input(LEFT_DRAG, dx, 0, 0), false));
            assert!(!tap(&mut a, input(OTHER_UP, 3, 1, 0), false));
            assert!(!tap(&mut a, movement(dx), false));
            assert!(!tap(&mut a, movement(dx), false));
            assert!(!tap(&mut a, input(up, button, 1, 0), false));
            assert!(!tap(&mut a, movement(dx), false));
            assert!(!tap(&mut a, movement(-dx), false));
        }
        request_entry(&mut a);
        assert!(!tap(&mut b, input(LEFT_DOWN, 0, 1, 0), false));
        assert!(matches!(read_one(&mut b, 0), Body::Enter(_)));
        assert_eq!(read_one(&mut a, 0), Body::Back);
        assert!(!b.receiver.active());
    }
}

#[test]
fn remote_drag_can_leave_the_edge_and_return_needs_a_fresh_push() {
    for edge in [Edge::Left, Edge::Right] {
        let (mut a, mut b) = pair(edge, 1);
        enter(&mut a, &mut b);
        let dx = -direction(edge) * 100;
        for event in [
            input(LEFT_DOWN, 0, 1, 0),
            input(LEFT_DRAG, dx, 0, 0),
            movement(dx),
            movement(dx),
            input(LEFT_DRAG, -dx, 0, 0),
            input(LEFT_UP, 0, 1, 0),
            input(MOVE, dx, -100, 0),
            movement(dx),
            movement(dx),
            input(MOVE, dx, 50, 0),
            movement(-dx),
            movement(dx),
            movement(dx.signum() * 59),
        ] {
            assert!(tap(&mut a, event, false));
            if event.kind == LEFT_UP {
                assert!(a.motion.x > 0 && a.motion.x < 199);
            }
            assert!(matches!(read_one(&mut b, 0), Body::Input(..)));
            assert!(matches!(read_one(&mut a, 0), Body::Ack { .. }));
            assert!(b.receiver.active());
        }
        assert!(tap(&mut a, movement(dx.signum()), false));
        read_one(&mut b, 0);
        assert!(matches!(read_one(&mut a, 0), Body::BackAt { .. }));
        assert!(a.cursor.is_none() && !b.receiver.active());
    }
}

#[test]
fn same_edge_and_conflicting_wireless_offers_cannot_arm_a_crossing() {
    let (mut a, mut b) = pair(Edge::Left, 1);
    b.edge = Edge::Left;
    b.deadline();
    assert_eq!(read_one(&mut a, 0), Body::Hello);
    assert!(layout_wire::receive(&b.paths[0]).unwrap().is_none());

    let (mut a, b) = pair(Edge::Left, 2);
    let snapshot = b.map.unwrap().local;
    a.deadline();
    let mut reply = Packet {
        token: a.hello,
        seq: a.edge.hello_seq(),
        stamp: now(),
        body: Body::Ready {
            cookie: 1,
            width: 200,
            height: 100,
        },
    };
    a.dispatch(0, reply, now(), Some(snapshot.clone())).unwrap();
    a.dispatch(0, reply, now(), Some(snapshot.clone())).unwrap();
    assert_eq!(a.token, 0);
    reply.body = Body::Ready {
        cookie: 2,
        width: 200,
        height: 100,
    };
    assert!(a.dispatch(1, reply, now(), Some(snapshot.clone())).is_err());
    assert_eq!(a.token, 0);
}

#[test]
fn simultaneous_requests_have_one_winner_in_either_delivery_order() {
    for mini_first in [false, true] {
        let (mut mini, mut m3) = pair(Edge::Right, 1);
        offers(&mut mini, &mut m3);
        request_entry(&mut mini);
        request_entry(&mut m3);
        assert!(tap(&mut m3, input(KEY_DOWN, 0, 0, 0), false));
        if mini_first {
            read_one(&mut mini, 0);
            read_one(&mut m3, 0);
        } else {
            read_one(&mut m3, 0);
            read_one(&mut mini, 0);
        }
        // The loser sends Leave before replying with the winning grant.
        assert_eq!(read_one(&mut mini, 0), Body::Leave);
        assert!(matches!(read_one(&mut mini, 0), Body::Ack { .. }));
        assert_eq!(mini.last_ack, Some(0));
        assert!(mini.cursor.is_some() && m3.receiver.active());
        assert_eq!(m3.sent, InputCounts::default());
        assert!(m3.pending.is_empty());
    }
}

#[test]
fn escape_on_either_keyboard_and_expiry_on_either_endpoint() {
    for edge in [Edge::Left, Edge::Right] {
        for receiving in [false, true] {
            let (mut a, mut b) = pair(edge, 1);
            enter(&mut a, &mut b);
            let escape = input(KEY_DOWN, KEY_K, 0, ESCAPE_MODIFIERS);
            let ep = if receiving { &mut b } else { &mut a };
            assert!(!tap(ep, escape, true));
            assert!(tap(ep, escape, false));
            if receiving {
                assert_eq!(read_one(&mut a, 0), Body::Back);
            } else {
                assert_eq!(read_one(&mut b, 0), Body::Leave);
            }
            assert!(a.cursor.is_none() && !b.receiver.active());
        }
        let (mut a, mut b) = pair(edge, 1);
        enter(&mut a, &mut b);
        a.last = Instant::now() - SILENCE;
        b.receiver.expire();
        a.deadline();
        b.deadline();
        assert!(a.cursor.is_none() && !b.receiver.active());
        assert_eq!(SILENCE, Duration::from_secs(2));
    }
}

fn until(ep: &mut Endpoint, ready: impl Fn(&Endpoint) -> bool) -> io::Result<()> {
    let end = Instant::now() + Duration::from_secs(12);
    let mut fds: Vec<_> = ep.paths.iter().map(descriptor).collect();
    while !ready(ep) {
        let remaining = end
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "two-Mac test timed out"))?;
        wait(&mut fds, ep.deadline().min(remaining))?;
        for (index, fd) in fds.iter().enumerate() {
            if fd.revents != 0 {
                match ep.read(index) {
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && ep.token == 0 => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires two explicit test peers on port 48725; no desktop posting"]
fn two_macs() -> io::Result<()> {
    use crate::{links, paths};
    let edge = match std::env::var("KOPRU_TEST_EDGE").as_deref() {
        Ok("left") => Edge::Left,
        Ok("right") => Edge::Right,
        _ => panic!("set KOPRU_TEST_EDGE to left or right"),
    };
    let peers = std::env::var("KOPRU_TEST_PEERS")
        .expect("set KOPRU_TEST_PEERS")
        .split(',')
        .map(links::parse_peer)
        .collect::<io::Result<Vec<_>>>()?;
    let (paths, options) = paths::open(&links::list()?, &peers, &[], peers.len() == 2)?;
    mac::SIMULATED.set(true);
    mac::interactive()?;
    let map = Map::new(
        office(edge == Edge::Left),
        Config {
            edge,
            peer_top_mm: 0,
        },
    );
    let mut ep = Endpoint::idle(paths, map.local.screen(), Some(map), options)?;
    for source in [Edge::Right, Edge::Left] {
        let mut expected = InputCounts::default();
        for event in sequence(source) {
            expected.record(event);
        }
        if edge == source {
            until(&mut ep, |ep| ep.token != 0 && Instant::now() >= ep.arm_at)?;
            request_entry(&mut ep);
            until(&mut ep, |ep| ep.last_ack == Some(0))?;
            for event in sequence(edge) {
                let seq = ep.seq;
                assert!(tap(&mut ep, event, false));
                until(&mut ep, |ep| {
                    ep.last_ack == Some(seq) || ep.cursor.is_none()
                })?;
                assert!(ep.cursor.is_some());
            }
            assert_eq!(ep.captured, expected);
            assert_eq!(ep.sent, expected);
            ep.sent.report("synthetic confirmed before return");
            let seq = ep.seq;
            assert!(tap(&mut ep, movement(-direction(edge) * 500), false));
            until(&mut ep, |ep| ep.last_ack == Some(seq))?;
            assert!(tap(&mut ep, movement(-direction(edge) * 60), false));
            until(&mut ep, |ep| ep.cursor.is_none())?;
        } else {
            until(&mut ep, |ep| ep.receiver.active())?;
            until(&mut ep, |ep| {
                !ep.receiver.active() || ep.receiver.posted() == &expected
            })?;
            assert_eq!(ep.receiver.posted(), &expected);
            ep.receiver.posted().report("synthetic reconstructed");
            until(&mut ep, |ep| !ep.receiver.active())?;
        }
    }
    Ok(())
}

fn office(lid_open: bool) -> Desktop {
    let mut list = vec![Display {
        id: 11,
        width: 1920,
        height: 1080,
        y: if lid_open { -1080 } else { 0 },
        mm_width: 598,
        mm_height: 336,
        ..Display::default()
    }];
    if lid_open {
        list.push(Display {
            id: 12,
            width: 1800,
            height: 1169,
            mm_width: 302,
            mm_height: 196,
            ..Display::default()
        });
    }
    Desktop::new(list).unwrap()
}

fn send_input(from: &mut Endpoint, to: &mut Endpoint, event: Input) {
    assert!(tap(from, event, false));
    assert!(matches!(read_one(to, 0), Body::Input(..)));
    assert!(matches!(read_one(from, 0), Body::Ack { .. }));
}

#[test]
fn live_session_tracks_lid_and_removed_display_even_with_stale_input() {
    let (mut mini, mut laptop) = pair(Edge::Right, 1);
    mini.reconfigure(office(false));
    laptop.reconfigure(office(false));
    enter(&mut mini, &mut laptop);
    let token = mini.token;
    assert_eq!(
        laptop.receiver.position(),
        Point {
            horizontal: 7.0,
            vertical: 540.0
        }
    );
    laptop.reconfigure(office(true));
    assert_eq!(read_one(&mut mini, 0), Body::Displays);
    assert_eq!(read_one(&mut laptop, 0), Body::DisplayAck);
    assert!(!laptop.awaiting_display_ack);
    assert_eq!(
        laptop.receiver.position(),
        Point {
            horizontal: 7.0,
            vertical: -540.0
        }
    );
    send_input(&mut mini, &mut laptop, input(MOVE, 300, 800, 0));
    assert_eq!(
        laptop.receiver.position(),
        Point {
            horizontal: 307.0,
            vertical: 260.0
        }
    );
    // The lower display has no shared edge. Repeated pushes stay remote.
    for _ in 0..3 {
        send_input(&mut mini, &mut laptop, movement(-500));
    }
    send_input(&mut mini, &mut laptop, input(LEFT_DOWN, 0, 1, 0));
    laptop.reconfigure(office(false));
    // Deliver an old-geometry release before the source receives the new snapshot.
    assert!(tap(&mut mini, input(LEFT_UP, 0, 1, 0), false));
    read_one(&mut laptop, 0);
    assert_eq!(read_one(&mut mini, 0), Body::Displays);
    assert_eq!(read_one(&mut laptop, 0), Body::DisplayAck);
    assert!(matches!(read_one(&mut mini, 0), Body::Ack { .. }));
    send_input(&mut mini, &mut laptop, input(MOVE, 100, 20, 0));
    assert_eq!(
        laptop.receiver.position(),
        Point {
            horizontal: 100.0,
            vertical: 280.0
        }
    );
    assert_eq!(laptop.receiver.token(), Some(token));
    assert_eq!(mini.token, token);
    assert!(mini.cursor.is_some());
    send_input(&mut mini, &mut laptop, movement(-200));
    assert!(tap(&mut mini, movement(-60), false));
    read_one(&mut laptop, 0);
    assert!(matches!(
        read_one(&mut mini, 0),
        Body::BackAt { row: 280, .. }
    ));
    assert!(mini.cursor.is_none() && !laptop.receiver.active());
}

#[test]
fn matching_offer_cannot_enter_a_wall_or_an_obsolete_desktop() {
    for stale in [false, true] {
        let (mut mini, mut laptop) = pair(Edge::Right, 1);
        mini.reconfigure(office(false));
        laptop.reconfigure(office(true));
        offers(&mut mini, &mut laptop);
        let epoch = laptop.map.as_ref().unwrap().local.epoch;
        let row = if stale { 540 } else { 1500 };
        mini.transmit(Body::Enter(row), epoch - u64::from(stale))
            .unwrap();
        read_one(&mut laptop, 0);
        assert_eq!(read_one(&mut mini, 0), Body::Back);
        assert!(!laptop.receiver.active() && laptop.armed);
    }
}
