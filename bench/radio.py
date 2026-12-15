#!/usr/bin/env python3
"""M3 only. Stream event *mentions*, not proof of radio channel changes.

python3 bench/radio.py --seconds 60 >target/radio.csv
Only whitelisted categories and epoch milliseconds reach disk.
"""

import argparse
from datetime import datetime
import json
import signal
import subprocess
import time


PREDICATE = (
    'subsystem CONTAINS[c] "wifi" OR subsystem CONTAINS[c] "awdl" OR '
    'process == "airportd" OR process == "wifid" OR '
    '(process == "kernel" AND eventMessage CONTAINS[c] "awdl")'
)


def snapshot():
    state = subprocess.run(
        ["/sbin/ifconfig", "awdl0"], capture_output=True, text=True
    ).stdout
    value = next((v for v in ("active", "inactive") if f"status: {v}" in state), "unknown")
    print(f"{time.time_ns() // 1_000_000},awdl_{value}", flush=True)


def category(event):
    text = " ".join(event.get(k) or "" for k in ("subsystem", "category", "eventMessage")).lower()
    if "awdl" in text:
        for token, label in (
            ("peerchannelsteer", "steer"),
            ("setschedulestate", "schedule"),
            ("setsyncframeperiod", "sync"),
            ("monitorawdl", "monitor"),
            ("awdlstatedump", "dump"),
            ("channel", "channel"),
            ("scan", "scan"),
        ):
            if token in text:
                return "awdl_" + label
        return "awdl_other"
    if "wifi" in text or event.get("processImagePath", "").endswith(("/airportd", "/wifid")):
        for token in ("scan", "roam", "channel", "power"):
            if token in text:
                return "wifi_" + token
    return None


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--seconds", type=int)
    seconds = args.parse_args().seconds
    cmd = ["/usr/bin/log", "stream", "--style", "ndjson", "--level", "debug",
           "--predicate", PREDICATE]
    if seconds is not None:
        if seconds < 1:
            args.error("--seconds must be positive")
        cmd += ["--timeout", str(seconds)]
    print("epoch_ms,category")
    snapshot()
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True, errors="replace") as log:
        def stop(*_):
            log.terminate()

        signal.signal(signal.SIGTERM, stop)
        signal.signal(signal.SIGINT, stop)
        try:
            for line in log.stdout:
                try:
                    event = json.loads(line)
                    label = category(event)
                    if label:
                        stamp = datetime.strptime(event["timestamp"], "%Y-%m-%d %H:%M:%S.%f%z")
                        print(f"{int(stamp.timestamp() * 1000)},{label}", flush=True)
                except (KeyError, ValueError):
                    # log stream also emits non-event headers and a final summary.
                    continue
        finally:
            stop()
    snapshot()
    if log.returncode not in (0, -signal.SIGTERM, -signal.SIGINT):
        raise SystemExit(f"log stream exited with status {log.returncode}")


if __name__ == "__main__":
    main()
