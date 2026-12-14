# kopru

Low-latency, zero-GUI keyboard and mouse sharing between Macs.

> Status: **pre-alpha, under construction.** Nothing to install yet.

## Why

Apple Universal Control often stutters or drops between Macs that sit right next to each other.
On many networks it rides on AWDL, and the Wi-Fi radio keeps hopping between the router's channel
and the AWDL channel. If you cannot change your router, you cannot fix it.

kopru sends your keyboard and mouse over the best link it can find, and switches by itself:
Thunderbolt cable > USB cable > Ethernet > Wi-Fi.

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
