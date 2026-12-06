#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Print p50/p95/max per stage from `key-trace` lines on stdin or in a file."""
import re
import sys

STAGES = (
    "input_to_write_us",
    "write_to_echo_us",
    "echo_to_frame_us",
    "frame_to_commit_us",
    "raster_us",
    "present_us",
    "write_us",
    "commit_us",
    "dirty_tiles",
    "changed_tiles",
    "total_us",
    "commit_to_visible_us",
    "input_to_visible_us",
)


def parse(lines):
    rows = []
    for line in lines:
        if "key-trace" in line:
            rows.append({k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)})
        elif "key-visible" in line and rows:
            rows[-1].update({k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)})
    return rows


def percentile(values, p):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, round(p / 100 * (len(ordered) - 1)))]


def summarize(rows):
    return {
        stage: (
            percentile([r[stage] for r in rows], 50),
            percentile([r[stage] for r in rows], 95),
            max(r[stage] for r in rows),
        )
        for stage in STAGES
        if rows and all(stage in r for r in rows)
    }


def main(argv):
    source = open(argv[1]) if len(argv) > 1 else sys.stdin
    rows = parse(source)
    if not rows:
        print("no key-trace lines", file=sys.stderr)
        return 1
    print(f"samples {len(rows)}")
    visible = sum("input_to_visible_us" in r for r in rows)
    print(f"samples with a visible line {visible}")
    for stage, (p50, p95, high) in summarize(rows).items():
        print(f"{stage:20s} p50={p50:7d} p95={p95:7d} max={high:7d}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
