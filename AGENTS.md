# AGENTS.md — kopru

Read this file fully before every task. It is the project's standing contract.

## What kopru is

Open-source, zero-GUI keyboard + mouse (and text clipboard) sharing between Macs that sit
next to each other. It replaces Apple Universal Control for people whose Universal Control
lags because it rides on AWDL (Apple Wireless Direct Link) and the Wi-Fi radio hops between
the router channel and the AWDL channel.

kopru moves input over the best available link and switches automatically:
Thunderbolt Bridge > USB-NCM (IPv6 link-local) > Ethernet > Wi-Fi LAN (> optional Tailscale).

## Definition of done for v1.0

1. `brew install mrsarac/tap/kopru` installs it. Only manual step: the macOS permission prompts.
2. Setup, pairing, layout, status and updates happen in a TUI / CLI. No GUI windows.
3. Cursor crosses the configured screen edge to the other Mac; keyboard follows the cursor.
4. Best link is chosen automatically; plugging/unplugging the cable switches paths within 1 s
   without dropping the session.
5. Latency (measured, never estimated): cable p99 < 5 ms, Wi-Fi p99 < 20 ms, one-way input-to-inject.
6. Idle CPU ~0: 10-minute average < 0.1 % per process on an M1.
7. Traffic is encrypted and authenticated. Devices pair once with a short code. Unpaired peers
   can never inject input.
8. `brew upgrade` does not reset macOS Accessibility / Input Monitoring grants
   (stable Developer ID signature, notarized).
9. Text clipboard syncs between paired Macs.
10. README, install guide, troubleshooting, changelog, Hermes skill.
11. Status issue #3 updated. At the end of every turn, update the owner's primary Turkish
    dashboard at `~/RICK/teslim/kopru-durum.html` with the detailed results and experiment tables.
    Update the pinned [English public summary](https://github.com/mrsarac/kopru/issues/3)
    with `gh issue edit 3 --body-file <file>` in the same step. Use one timestamp for both.
    Keep the issue's Last update, Now, Features, Pull requests, Waiting on the owner and
    Known issues sections. Include only verified facts and omit private IPs and personal data.

Out of scope for v1: Windows, Linux, screen/video sharing, iPad, file transfer.

## Engineering rules

- Language: Rust (stable, edition 2021+). One binary `kopru`. Keep dependencies few and justified.
- Event-driven only. No polling loops, no busy waits, no periodic timers faster than 1 s when idle.
- Input hot path: no allocation per event where avoidable; one UDP datagram per event (or a
  tightly bounded coalesced batch); the hot thread runs at user-interactive QoS.
- macOS APIs: CGEventTap (active tap, re-enable on `kCGEventTapDisabledByTimeout` /
  `ByUserInput`) for capture; CGEventPost for injection. Detect Secure Input and report it.
- Never leave the user stuck: a hard escape (e.g. a hotkey and a watchdog) always returns
  control to the local Mac if the peer or link disappears.
- Security: no input is ever injected from an unauthenticated source. Until real pairing exists,
  every spike must bind to an explicit peer address and drop anything else.
- Licensing: MIT. Do NOT copy code from GPL projects (lan-mouse, Deskflow, Barrier). Reading them
  for ideas is fine; write our own implementation.
- Measure every performance claim with a command whose output is committed under `bench/` or
  quoted in the PR.
- Tests: unit tests for protocol encode/decode and link selection logic; manual acceptance
  scripts for anything that needs two Macs.
- Docs: README must reflect the current state after every milestone.

## Machines

- M3: MacBook Pro M3 Pro, macOS 26.6.2 — this machine, the primary/"server" side for now.
- mini: Mac mini M1 (Macmini9,1), macOS 26.3, SSH `mustafasarac@100.103.8.53` (Tailscale) or
  `mustafasarac@10.3.1.134` (LAN). Rust and Homebrew are installed there (`/opt/homebrew/bin`).
- Physical layout: mini is to the LEFT of the M3.
  M3 left edge -> mini; mini right edge -> M3.
- Cable paths seen: Thunderbolt Bridge static 10.10.10.1 (M3) / 10.10.10.2 (mini), or USB-NCM
  interface (e.g. `en13`, IPv6 link-local only) depending on which ports are used. Wi-Fi LAN 10.3.1.0/24.
- Signing identities on the M3 today: Apple Development and Apple Distribution only.
  A "Developer ID Application" certificate does not exist yet (needed in S6, not before).

## Boundaries on the mini (it is the owner's work computer)

- Only touch `~/kopru-dev/` on the mini (create it). Build, run and test kopru there.
- Do not read or modify anything else: no work files, accounts, apps, settings, keychains.
- Do not install system-wide software on the mini without asking. `cargo build` inside
  `~/kopru-dev` is fine.
- Never run `sudo` anywhere. If something needs root or a permission click, stop and write the
  exact step for the owner in the PR / final report.
- Do not change network settings on either Mac.

## Git workflow

- Work on a branch per milestone (`s1-spike`, `s2-...`). Open a PR to `main` with the measured
  results. Do not force-push `main`. Do not merge your own PR; the coordinator verifies first.
- Commit messages: `type: summary` (feat, fix, docs, chore, test, perf, refactor, ci, build).
- Never commit secrets, keys, certificates or personal data.

## Reporting

End every task with: what was built, exact commands run, measured numbers (with the command that
produced them), what is NOT verified, and the manual steps the owner must do.
