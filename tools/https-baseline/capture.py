#!/usr/bin/env python3
"""Collect Hestia CLI startup timings from a paired host."""

import argparse
from collections import defaultdict
import json
import math
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time

TIMING = re.compile(
    r"^\[[^\]]*\s(?:DEBUG|TRACE)\s+hestia_timing\]\s+"
    r"(?:request=(?P<request>\d+) )?"
    r"op=(?P<op>[a-z_]+)"
    r"(?: transport=(?P<transport>[a-z_]+) phase=(?P<phase>[a-z_]+))?"
    r" elapsed_ms=(?P<elapsed_ms>\d+(?:\.\d+)?)"
    r"(?: finished_ms=(?P<finished_ms>\d+(?:\.\d+)?))?"
    r" ok=(?P<ok>true|false)\s*$"
)
EXPECTED = {
    "status": {"host_check"},
    "apps": {"app_list", "artwork_batch"},
    "stream": {"stream_connect", "first_frame_ready"},
}


def read_timings(stderr):
    entries = []
    for line in stderr.splitlines():
        match = TIMING.search(line)
        if match is None:
            continue
        row = {key: value for key, value in match.groupdict().items() if value is not None}
        row["ok"] = row["ok"] == "true"
        row["elapsed_ms"] = float(row["elapsed_ms"])
        if "request" in row:
            if "phase" not in row or "finished_ms" not in row:
                continue
            row["request"] = int(row["request"])
            row["finished_ms"] = float(row["finished_ms"])
        if not math.isfinite(row["elapsed_ms"]) or not math.isfinite(row.get("finished_ms", 0)):
            continue
        entries.append(row)
    return entries


def capture(cli, workload, args, timeout):
    started = time.monotonic()
    try:
        result = subprocess.run(
            [*cli, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, errors="replace", timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return {"workload": workload, "ok": False, "error": "timeout", "timings": []}
    except OSError:
        return {"workload": workload, "ok": False, "error": "cli_unavailable", "timings": []}
    measurements = read_timings(result.stderr)
    successful = {row["op"] for row in measurements if row["ok"] and "request" not in row}
    row = {
        "workload": workload,
        "ok": result.returncode == 0 and EXPECTED[workload] <= successful,
        "returncode": result.returncode,
        "process_ms": round((time.monotonic() - started) * 1000, 3),
        "timings": measurements,
    }
    if missing := EXPECTED[workload] - successful:
        row["missing_timings"] = sorted(missing)
    if workload == "status":
        fields = {}
        for line in result.stdout.splitlines():
            key, _, value = line.strip().partition(":")
            if key in {"online", "paired"}:
                fields[key] = value.strip() == "yes"
        row["online"] = fields.get("online", False)
        row["paired"] = fields.get("paired", False)
        row["ok"] = row["ok"] and row["online"] and row["paired"]
    if workload == "apps":
        artwork = re.search(r"^Artwork received: (\d+)/(\d+)$", result.stdout, re.MULTILINE)
        if artwork is not None:
            row["artwork_received"], row["artwork_requested"] = map(int, artwork.groups())
    if workload == "stream":
        requests = [
            event["op"] for event in measurements
            if event.get("phase") == "total" and event["ok"] and event["op"] in {"launch", "resume"}
        ]
        row["launch_operation"] = requests[-1] if requests else "unknown"
    return row


def summarize(runs):
    values = defaultdict(list)
    for run in runs:
        if not run["ok"]:
            continue
        for timing in run["timings"]:
            if timing["ok"]:
                group = (
                    run["workload"], run.get("launch_operation", ""), timing["op"],
                    timing.get("transport", ""), timing.get("phase", ""),
                )
                values[group].append(timing["elapsed_ms"])
    combined = []
    for (workload, launch, op, transport, phase), samples in sorted(values.items()):
        samples.sort()
        combined.append({
            "workload": workload, "launch_operation": launch, "op": op, "transport": transport, "phase": phase,
            "samples": len(samples),
            "median_ms": statistics.median(samples),
            "p95_ms": samples[math.ceil(0.95 * len(samples)) - 1],
        })
    return combined


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", help="paired host ID from hestia list")
    parser.add_argument("--hestia", default="hestia", help="Hestia CLI executable")
    parser.add_argument("--data-dir", type=Path, help="Hestia data directory, if different from the default")
    parser.add_argument("--route", choices=("lan", "wan", "vpn", "impaired-lan"), required=True)
    parser.add_argument("--rtt-ms", type=float, required=True, help="observed RTT in milliseconds")
    parser.add_argument("--client-revision", required=True)
    parser.add_argument("--host-revision", required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--timeout", type=float, default=45)
    parser.add_argument("--app", help="opt in to launch/resume timing for this app")
    parser.add_argument("--quit-after", action="store_true", help="quit the named app after each stream sample")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    if not math.isfinite(args.rtt_ms) or args.rtt_ms < 0:
        parser.error("--rtt-ms must be finite and nonnegative")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be finite and positive")
    if args.quit_after and args.app is None:
        parser.error("--quit-after requires --app")

    try:
        version = subprocess.check_output([args.hestia, "--version"], text=True, timeout=args.timeout).strip()
    except (OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Hestia CLI version check failed: {error}\n")
    cli = [args.hestia, "--timing"]
    if args.data_dir is not None:
        cli.extend(("--data-dir", str(args.data_dir)))
    workloads = [
        ("status", ["status", args.host]),
        ("apps", ["apps", args.host, "--artwork"]),
    ]
    if args.app is not None:
        stream = [
            "stream", args.host, args.app, "--width", "1920", "--height", "1080",
            "--fps", "60", "--seconds", "5", "--count",
        ]
        if args.quit_after:
            stream.append("--quit")
        workloads.append(("stream", stream))

    runs = []
    for iteration in range(1, args.runs + 1):
        for name, command in workloads:
            print(f"{iteration}/{args.runs} {name}", file=sys.stderr)
            run = capture(cli, name, command, args.timeout)
            runs.append({"iteration": iteration, **run})
    report = {
        "client_version": version,
        "client_revision": args.client_revision,
        "host_revision": args.host_revision,
        "route": args.route,
        "rtt_ms": args.rtt_ms,
        "fresh_client_process_each_run": True,
        "runs": runs,
        "summary": summarize(runs),
    }
    json.dump(report, sys.stdout, indent=2, allow_nan=False)
    print()
    return 0 if all(run["ok"] for run in runs) else 1


if __name__ == "__main__":
    raise SystemExit(main())
