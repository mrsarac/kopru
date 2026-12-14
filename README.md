# kopru

Low-latency, zero-GUI keyboard and mouse sharing between Macs.

> **S1 pre-alpha, macOS only.** Build from source. Two Macs exchanged timing probes
> over a USB cable and Wi-Fi. The first cable test confirmed crossings both ways.
> Local cursor suppression, keyboard, scrolling and idle CPU still need live verification.
> No installer, background service, pairing or automatic failover yet.

## Why

Apple Universal Control often stutters or drops between Macs that sit right next to each other.
On many networks it rides on AWDL, and the Wi-Fi radio keeps hopping between the router's channel
and the AWDL channel. If you cannot change your router, you cannot fix it.

S1 chooses a reachable link at startup. The Mac running `serve` is on the right;
the Mac running `client` is on the left. Only the main display on each side is in scope.

## Run S1

**Use only trusted, isolated links and non-sensitive test input.** S1 sends unencrypted
UDP packets. Connected sockets restrict the source address and port; a random session
cookie and sequence checks reject unsolicited or stale input. They do **not** authenticate
the person or protect against an on-path attacker. Encryption and pairing arrive in S3.
Never type passwords during the test.

1. Build on each Mac with stable Rust. Keep the mini's checkout and build under
   `~/kopru-dev/`. Run these commands from the checkout.

   ```sh
   # On the mini only
   export PATH="/opt/homebrew/bin:$PATH" CARGO_HOME="$PWD/.cargo"
   # On both Macs
   cargo build --release --locked
   ./target/release/kopru links
   ```

2. Select the peer's address on each intended link. Supply one `--peer` per address.
   Never use a wildcard or a port. For link-local IPv6, append the **local** interface
   name or index to the **other** Mac's address, e.g. `fe80::2%en13` or `fe80::2%45`.
   The interface numbers can differ across Macs. Without explicit peers, `links`
   lists local candidates without sending anything.

3. Check permissions with the same executable and launcher you will use for the test.
   These examples assume a configured Thunderbolt Bridge; substitute actual addresses.

   ```sh
   # mini
   ./target/release/kopru client --peer 10.10.10.1 --check
   # right Mac
   ./target/release/kopru serve --peer 10.10.10.2 --check
   ```

   For a remote launch, save the following as `~/kopru-dev/run-client.command`
   on the mini. Replace the example address with the right Mac's cable address.
   The interface after `%` belongs to the mini. Run the same script without
   `--check` in step 5 after the check passes.

   ```sh
   #!/bin/zsh
   set -eo pipefail
   cd ~/kopru-dev/s1-spike
   ./target/release/kopru client --peer 'fe80::1%en5' --check 2>&1 | tee ~/kopru-dev/client.log
   ```

   From the mini's SSH shell, launch the script in the logged-in desktop session
   and read the log after Terminal starts. Use the same approach for `serve`
   if the right Mac's current launcher lacks permissions.

   ```sh
   chmod +x ~/kopru-dev/run-client.command
   open -a Terminal ~/kopru-dev/run-client.command
   cat ~/kopru-dev/client.log
   ```

4. **Stop if a permission is missing.** The owner must use Apple menu → System Settings
   → Privacy & Security. Only enable the permissions reported missing for the trusted
   launcher (Terminal if running there) or `kopru` if macOS attributes the request to it.
   - Both Macs: open [Accessibility](https://support.apple.com/guide/mac-help/allow-accessibility-apps-to-access-your-mac-mh43185/mac)
     and turn on the matching entry. If absent, click **+**, choose the launcher or
     press Shift+Command+G and enter the absolute path to `target/release/kopru`, then click Open.
   - Right Mac only: open [Input Monitoring](https://support.apple.com/en-bn/guide/mac-help/mchl4cedafb6/mac)
     and turn on the matching entry. Add it with **+** if necessary.
   - Authenticate locally if asked. Quit and reopen the launcher. Repeat the check.
     Stop if it still fails. Rebuilds can invalidate grants for this unsigned development build.

5. Start the mini first. Use a second terminal on the right Mac for the probes, then
   run `serve`. Do not run `bench` or `links --peer` while `serve` owns the same port.

   ```sh
   # mini, in the logged-in desktop
   ./target/release/kopru client --peer 10.10.10.1
   # right Mac
   ./target/release/kopru links --peer 10.10.10.2
   ./target/release/kopru bench --peer 10.10.10.2
   ./target/release/kopru serve --peer 10.10.10.2
   ```

6. Move left through the right Mac's left edge. Try typing, modifiers, clicks,
   drags and pixel scrolling in a disposable text buffer on the mini. Move right
   through the mini's right edge to return. **Control+Option+Command+K** forces
   local control. After returning, use Control+C to stop each process.

### Link and safety limits

- The client listens on each matching address. The sender tries Thunderbolt Bridge
  (`bridge0`), USB-NCM, Ethernet, then Wi-Fi, using only supplied peers. S1 recognizes
  the Apple USB-NCM driver even when the interface has IPv4. On our cable the
  sender printed USB-NCM and the mini printed Ethernet. The fallback can still
  classify an IPv6-only link-local Ethernet interface as USB-NCM. Check the printed
  interface. A matching client response, not just a route, marks a path reachable.
- UDP ports are 48720 (sender/probe) and 48721 (client). Restart to change paths.
  S1 does not retransmit input. A sequence gap aborts control rather than risking a
  stuck key. Both ends expire control after two seconds of silence. The client releases
  held keys and buttons when control ends. Test with the same keyboard layout.
- Secure Input suspends sharing. A disabled event tap returns control locally before
  re-enabling itself. Avoid changing display layout or sleeping during a run.

## S1 measurements

The M3 sent 10,000 probes with matching replies per run to the M1 mini.
Times below are round trips in milliseconds. Each run used a timing-only client.

| Path | Build | p50 | p95 | p99 | Timeouts |
|---|---|---:|---:|---:|---:|
| USB-NCM, link-local IPv6 | `d341a09` | 0.156 | 0.204 | 0.278 | 0 |
| USB-NCM, earlier run | `a1b66be` | 0.146 | 0.230 | 0.383 | 12 |
| Wi-Fi, IPv4 | `a1b66be` | 6.306 | 9.278 | 93.837 | 2 |

The benchmark replaces timed-out probes and excludes them from percentiles.
The cable rerun logged no missing requests, late replies or send errors.
The cause of the earlier 12 timeouts remains unknown. See
[draft PR #1](https://github.com/mrsarac/kopru/pull/1) for commands and raw results.

### Reproduce the measurements

1. To measure only the network without any input permissions, start
   `./target/release/kopru client --bench-only --peer ADDRESS` on the mini.
   This mode only answers timing probes. On the right Mac, run
   `sh bench/accept.sh bench ADDRESS [ADDRESS ...]` with the mini's addresses.
   This runs one separate benchmark per link. Stop the timing client before real input.
2. For five-minute idle samples, replace the two interactive commands in step 5
   with `sh bench/accept.sh client --peer ADDRESS` and
   `sh bench/accept.sh serve --peer ADDRESS`, respectively. Press Return on
   each Mac once connected. Keep both idle until both report results. The script
   divides the change in cumulative process CPU time from `ps` by elapsed wall time.
3. Perform step 6 after the idle window. Repeat with the escape chord. To test
   silence, pause the client with Control+Z on the mini's own keyboard during a
   crossing. Check that the right Mac regains control within two seconds of the
   last reply. Resume with `fg` on the mini. Do not change any network settings.
4. Record the printed link, sample counts, timeouts, results, direction, and
   observed cursor and keyboard behavior. Do not record keystrokes or device identifiers.
   Compare `captured` and `sent` on the sender with `posted` on the client for
   the same crossing. The sender counts events after entry. It consumes the escape
   key locally. The client uses the final outward movement to return control.
   Check the visible result separately because `posted` counts calls to `CGEventPost`.
   The sender logs the time since the last reply and samples the local cursor
   after parking, once per second and just before restoration. Offsets and
   maximum sampled drift are in points relative to the parked position.

To check suppression locally in a trusted Terminal, run
`cargo test serve::tests::remote_suppression -- --ignored --nocapture`.
This temporarily parks the real cursor and restores it on exit. The test passes
synthetic events directly to the capture callback and checks the resulting
packets on loopback. It sends no input to apps. A physical crossing still needs
both Macs.

`bench` reports nearest-rank p50/p95/p99 in milliseconds for 10,000 matched replies.
It uses the same fixed-size transport as input. For send, receive, reply and arrival
timestamps (t1..t4), the lowest `(t4-t1)-(t3-t2)` sample supplies the clock offset
`((t2-t1)+(t3-t4))/2`. The one-way **transport** estimate is `t2-t1-offset`.
This assumes symmetric travel times and little clock drift. It is not input latency.

For **input-to-post**, `serve` estimates clock offset from the fastest idle handshake
using the client's reply time and the midpoint of the sender's request and response.
The client acknowledges each input immediately after `CGEventPost`. On return, the
sender reports up to 10,000 acknowledged samples per crossing, subtracting the event's
Core Graphics timestamp and the estimated offset from the client post timestamp.
The sender converts raw Mach ticks to uptime nanoseconds using the system timebase.
It chooses the timestamp units closest to the local acknowledgment time and skips
missing timestamps. Asymmetry, scheduling and clock drift can bias
the estimate, even below zero. This does not measure application or display latency.

## Goals for v1.0

- `brew install mrsarac/tap/kopru`
- Set up, pair and check status from the terminal. No windows, no menu bar app.
- Move the cursor across the screen edge; the keyboard follows.
- Automatic link choice and failover when you plug or unplug a cable.
- Measured latency: cable p99 < 5 ms, Wi-Fi p99 < 20 ms.
- Near-zero CPU when idle.
- Encrypted, paired devices only.
- Text clipboard sync.
- macOS only for v1.

## Roadmap

| Milestone | What |
|---|---|
| S1 | Spike: one Mac drives the other over the cable, measured |
| S2 | Automatic link selection and failover |
| S3 | Encryption and pairing |
| S4 | TUI: setup, layout, status |
| S5 | Clipboard |
| S6 | Signed, notarized Homebrew release and updates |

## License

MIT
