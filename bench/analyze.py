#!/usr/bin/env python3
"""Summarize paired <condition>.{m3,mini}.csv timelines and optional M3 radio.csv."""

import argparse
from bisect import bisect_left
from collections import Counter, defaultdict
import csv
from pathlib import Path


def rows(path):
    with path.open(newline="") as stream:
        yield from csv.DictReader(stream)


def stats(delays):
    # Same nearest-rank convention as kopru bench. Keep signed clock estimates.
    if not delays:
        return "— / — / — / —"
    delays.sort()
    return " / ".join(
        f"{delays[(len(delays) * p - 1) // 100] / 1000:.3f}" for p in (50, 95, 99, 100)
    )


def summarize(path, arrivals):
    delays = []
    lost = 0
    paths = Counter()
    starts = []
    previous_spike = None
    # The receiver emits one row per sequence, including missing packets.
    for row in rows(path):
        if not row["delay_us"]:
            lost += 1
            continue
        delay = int(row["delay_us"])
        delays.append(delay)
        paths[row["path"]] += 1
        spike = delay > 20_000
        if arrivals is not None:
            arrivals.append((int(row["arrival_ms"]), spike))
        if spike:
            seq = int(row["seq"])
            if previous_spike != seq - 1:
                starts.append(int(row["epoch_ms"]))
            previous_spike = seq
    bins = Counter((b - a) // 25 * 25 for a, b in zip(starts, starts[1:]))
    dominant = ", ".join(f"{ms}–{ms + 24} ({n})" for ms, n in bins.most_common(3))
    return (
        f"{stats(delays)} | {lost}/{lost + len(delays)} | {paths['infra']}/{paths['awdl']} "
        f"| {sum(d > 20_000 for d in delays)} | {len(starts)} | {dominant or '—'}"
    )


def overlap(times, events):
    if not times:
        return "—"
    hits = 0
    for t in times:
        i = bisect_left(events, t - 20)
        if i < len(events) and events[i] <= t + 20:
            hits += 1
    return f"{hits}/{len(times)} ({hits / len(times):.1%})"


def radio(path, arrivals):
    snapshots = []
    events = defaultdict(list)
    for row in rows(path):
        label = row["category"]
        t = int(row["epoch_ms"])
        if label in ("awdl_active", "awdl_inactive", "awdl_unknown"):
            snapshots.append((t, label))
        else:
            events[label].append(t)
    if len(snapshots) < 2:
        print("\nRadio coverage unknown. Need start and end snapshots.")
        return
    start, end = snapshots[0][0], snapshots[-1][0]
    groups = [[], []]
    for t, spike in arrivals:
        if start + 20 <= t <= end - 20:
            groups[spike].append(t)
    print("\nM3 radio snapshots " + ", ".join(label for _, label in snapshots))
    print("\nM3 arrivals within ±20 ms of a log mention, pooled over observed runs.")
    print("Overlap alone does not establish a channel switch or a cause.\n")
    print("| Category | >20 ms | ≤20 ms |")
    print("|---|---:|---:|")
    for label, times in sorted(events.items()):
        times.sort()
        print(f"| {label} | {overlap(groups[1], times)} | {overlap(groups[0], times)} |")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    root = parser.parse_args().directory
    cases = sorted({p.name.rsplit(".", 2)[0] for suffix in ("m3", "mini")
                    for p in root.glob(f"*.{suffix}.csv")})
    if not cases:
        parser.error("no Wi-Fi timelines found")
    arrivals = []
    print("One-way first arrivals in ms. Consecutive sequences above 20 ms form a burst.")
    print("The last column shows the three most frequent departure intervals between burst starts, in 25 ms bins (counts).\n")
    print("| Condition | Direction | p50 / p95 / p99 / max | Lost / sent | Infra / AWDL | >20 ms | Bursts | Top intervals (ms) |")
    print("|---|---|---|---:|---:|---:|---:|---|")
    for case in cases:
        for receiver, direction in (("mini", "M3 → mini"), ("m3", "mini → M3")):
            path = root / f"{case}.{receiver}.csv"
            if not path.exists():
                parser.error(f"missing paired timeline {path}")
            result = summarize(path, arrivals if receiver == "m3" else None)
            print(f"| {case} | {direction} | {result} |")
    if (root / "radio.csv").exists():
        radio(root / "radio.csv", arrivals)


if __name__ == "__main__":
    main()
