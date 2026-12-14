# S1 — Spike: M3 mouse drives the mini over the cable, measured

Read `AGENTS.md` first. This milestone proves the core path and produces real numbers.
Keep it small. No TUI, no pairing, no Homebrew yet.

## Goal

When the M3 cursor hits its LEFT edge, local input is captured and sent to the mini over the
best direct path; the mini injects it so its cursor and keyboard respond. Moving back across the
mini's RIGHT edge returns control to the M3. Measure latency and idle CPU.

## Scope

1. Cargo workspace in this repo. Binary `kopru` with subcommands:
   - `kopru serve --peer <addr>` (M3 side: capture + send)
   - `kopru client --peer <addr>` (mini side: receive + inject)
   - `kopru bench --peer <addr>` (round-trip and one-way timing over the same transport)
   - `kopru links` (list candidate interfaces/addresses: Thunderbolt Bridge, USB-NCM link-local
     IPv6 with scope id, Ethernet, Wi-Fi; mark which reach the peer)
2. Transport: plain UDP for the spike, versioned tiny binary protocol (`proto` module with
   encode/decode + unit tests). Bind to the explicit peer; drop packets from any other source.
   Mark clearly in code and README that encryption arrives in S3.
3. Capture on M3: CGEventTap; at the left edge, hide/park the local cursor, suppress local
   events, send relative motion, buttons, scroll (pixel), keys with modifiers.
   Escape: a hotkey (e.g. Ctrl+Alt+Cmd+K) and a 2 s peer-silence watchdog always return control.
4. Inject on mini: CGEventPost. Keep cursor inside mini's screen; when it reaches the right
   edge, notify M3 and return control.
5. Link choice for the spike: try Thunderbolt Bridge (10.10.10.2), then USB-NCM link-local,
   then Wi-Fi LAN (10.3.1.134). Print which link is in use.
6. Run on the mini inside the logged-in GUI session (an SSH shell alone usually cannot post
   events). Find a way that works without sudo (e.g. `launchctl asuser`, or a LaunchAgent plist
   in `~/kopru-dev`), and document the exact permission clicks the owner must do on each Mac
   (Accessibility / Input Monitoring for the binary or the terminal app that runs it).

## Acceptance (all measured, results in the PR)

- Cursor and keyboard work on the mini from the M3 trackpad/keyboard; crossing back works.
- `kopru bench` over each available link: p50 / p95 / p99 round trip, 10 000 samples.
- One-way input-to-inject latency estimate method documented, numbers reported.
- Idle CPU of `kopru serve` and `kopru client` over 5 minutes (e.g. `ps -o %cpu` sampling or
  `top -l`), reported.
- `cargo test` passes; `cargo clippy -- -D warnings` clean.
- README updated: what works, how to run S1, permission steps, known limits.

## Stop conditions

- If a macOS permission click is required, stop and list the exact steps for the owner, then
  continue once it is granted (the coordinator will relay).
- If injection from the mini's background session is impossible without a GUI-launched app
  bundle, stop and explain the options with evidence.
- Do not start S2 work (TUI, pairing, brew, clipboard).
