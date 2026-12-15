# Eval 2026-12-14 — Session and window sprawl during S1

Reporter: owner (Mustafa), live QA during S1.
Agents involved: RICK (coordinator, Hermes) and Codex CLI (gpt-6.3-astra, author).

## Owner report (verbatim, Turkish)

> M3 üzerinde Rex uygulaması kullan dedim ama her seferinde yeni bir tane proje oluşturarak
> ilerledi. Halbuki bir tane oturum üzerinden ilerleyebilirdi. Şu an 4 tane session var.
> Aynı zamanda M3 üzerinde 10 tane ayrı Terminal app penceresi açarak çalıştırdı. Mac mini
> üzerinde 5 tane ayrı terminal açtı. Açtığınız terminalleri kapatmalı mısınız?

## Measured state at 15:01 CET

| Where | Count | Still doing work |
|---|---:|---:|
| Rex sessions for this project (`kopru-s1`, `kopru-s1-spike` x3, plus the coordinator's `kopru` / `kopru-fix1`) | 4 visible | 0 (all Codex runs finished) |
| Terminal.app windows on the M3 | 10 | 1 (`run-serve.command`) |
| Terminal.app windows on the mini | 5 | 1 (`run-client.command`) |

## Root causes

1. **Coordinator opened a new Rex session per Codex turn.** Rex's AppleScript cannot type into an
   existing interactive Codex session, and the first session's thread was locked
   (`thread ... already has an active writer`). The coordinator worked around this by creating new
   sessions/tabs and never closed the finished ones.
2. **The coordinator told Codex to launch with `open -a Terminal <script>.command`.** Every launch,
   check and test opened a new Terminal window. Nothing closed them. Codex followed the instruction
   literally for every check (`run-serve`, `test-park`, `check-tap`, `run-client`).
3. No cleanup step existed in the brief or the definition of done.

## Verdict

Not acceptable. Functionally harmless (only one window per machine runs kopru), but it clutters
the owner's desktop, hides which window matters, and costs attention. Closing finished windows via
AppleScript (`close window id N saving no`, three variants) returned no error but did not close
them; the window count stayed 10 (M3) and 5 (mini). Open item: close them by hand or find a
working method.

## Rules from now on

1. **One Rex session per project: `kopru`.** Every Codex run is a tab inside it. A finished tab is
   closed by whoever opened it. No new sessions for follow-ups.
2. **At most one kopru window per machine.** Before starting serve/client, stop the old process
   and reuse the same window, or run without a window (LaunchAgent in the GUI session) once
   permissions allow it. Check-only and test-only runs must not open windows at all if a log file
   is enough.
3. **Cleanup is part of done.** Every report lists the windows/sessions/processes it left running
   and why.
4. The coordinator verifies window and session counts after each Codex run.
