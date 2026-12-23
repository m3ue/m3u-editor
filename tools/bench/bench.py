#!/usr/bin/env python3
"""Benchmark an M3U Editor install's player-facing endpoints, and its container's memory.

    # one install
    python3 tools/bench/bench.py run --name 0.14.9 --url http://localhost:36400 \\
        --username bench --password bench --container m3u-editor-php --out php.json

    # side by side
    python3 tools/bench/bench.py compare php.json rust.json

`run` measures, in order:

1. idle memory (the container's, from `docker stats`);
2. each list once cold, then `--runs` more times (median), with its size: the Xtream live, VOD
   and series lists, the guide (xmltv.php) and the M3U (get.php);
3. for each `--clients` count, that many players refreshing at once (each fetching the live
   categories, live, VOD and series lists and the guide), with the wall time, request failures
   and peak memory;
4. memory after the load.

`--restart` restarts the container first (waiting for /up), so the first requests are truly
cold. Python standard library only; `docker` on the PATH for memory.
"""

import argparse
import json
import re
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor

UNITS = {"B": 1, "KiB": 1024, "MiB": 1024**2, "GiB": 1024**3, "kB": 1000, "MB": 1000**2, "GB": 1000**3}


def lists(url: str, user: str, password: str) -> dict[str, str]:
    api = f"{url}/player_api.php?username={user}&password={password}"
    return {
        "Xtream live list": f"{api}&action=get_live_streams",
        "Xtream VOD list": f"{api}&action=get_vod_streams",
        "Xtream series list": f"{api}&action=get_series",
        "Guide (xmltv.php)": f"{url}/xmltv.php?username={user}&password={password}",
        "M3U (get.php)": f"{url}/get.php?username={user}&password={password}&type=m3u_plus&output=ts",
    }


def refresh(url: str, user: str, password: str) -> list[str]:
    """What a player fetches when it refreshes: five requests."""
    api = f"{url}/player_api.php?username={user}&password={password}"
    return [
        f"{api}&action=get_live_categories",
        f"{api}&action=get_live_streams",
        f"{api}&action=get_vod_streams",
        f"{api}&action=get_series",
        f"{url}/xmltv.php?username={user}&password={password}",
    ]


def fetch(target: str, timeout: float) -> tuple[int, int, float]:
    """(status, bytes, seconds); status 0 for a connection error or timeout."""
    started = time.perf_counter()
    request = urllib.request.Request(target, headers={"User-Agent": "m3u-editor-bench", "Accept-Encoding": "identity"})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            size = 0
            while chunk := response.read(1 << 16):
                size += len(chunk)
            return response.status, size, time.perf_counter() - started
    except urllib.error.HTTPError as error:
        error.read()
        return error.code, 0, time.perf_counter() - started
    except Exception:  # noqa: BLE001 (a refused or timed-out request is a failure to count)
        return 0, 0, time.perf_counter() - started


def parse_memory(text: str) -> int | None:
    match = re.search(r"([\d.]+)\s*(B|KiB|MiB|GiB|kB|MB|GB)", text)
    return int(float(match.group(1)) * UNITS[match.group(2)]) if match else None


def memory_now(container: str | None) -> int | None:
    if not container:
        return None
    out = subprocess.run(
        ["docker", "stats", "--no-stream", "--format", "{{.MemUsage}}", container],
        capture_output=True, text=True, check=False,
    )
    return parse_memory(out.stdout)


class MemorySampler:
    """The container's peak memory while a phase runs, from a streaming `docker stats`."""

    def __init__(self, container: str | None):
        self.container = container
        self.peak = 0
        self.process = None
        self.thread = None

    def __enter__(self):
        if self.container:
            self.process = subprocess.Popen(
                ["docker", "stats", "--format", "{{.MemUsage}}", self.container],
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
            )
            self.thread = threading.Thread(target=self._read, daemon=True)
            self.thread.start()
        return self

    def _read(self):
        for line in self.process.stdout:
            value = parse_memory(line)
            if value:
                self.peak = max(self.peak, value)

    def __exit__(self, *_):
        if self.process:
            time.sleep(2)  # one more sample after the load
            self.process.terminate()
            self.process.wait(timeout=10)


def gib(value: int | None) -> str:
    return "-" if not value else f"{value / 1024**3:.2f} GiB"


def wait_until_up(url: str, timeout: float = 300):
    deadline = time.time() + timeout
    while time.time() < deadline:
        status, _, _ = fetch(f"{url}/up", 5)
        if status == 200:
            return
        time.sleep(2)
    sys.exit(f"{url}/up didn't answer 200 within {timeout:.0f}s")


def run(args: argparse.Namespace):
    url = args.url.rstrip("/")
    result = {"name": args.name, "url": url, "container": args.container, "lists": {}, "load": [], "started": time.time()}

    if args.restart:
        print(f"Restarting {args.container}...", flush=True)
        subprocess.run(["docker", "restart", args.container], check=True, capture_output=True)
        time.sleep(5)
        wait_until_up(url)
        time.sleep(args.settle)

    result["idle_memory"] = memory_now(args.container)
    print(f"Idle memory: {gib(result['idle_memory'])}", flush=True)

    for label, target in lists(url, args.username, args.password).items():
        status, size, cold = fetch(target, args.timeout)
        warm = [fetch(target, args.timeout)[2] for _ in range(args.runs)]
        result["lists"][label] = {"status": status, "bytes": size, "cold": cold, "warm": statistics.median(warm) if warm else None}
        print(f"{label:<20} {status} {size / 1_048_576:7.1f} MB  cold {cold:6.2f}s  warm {statistics.median(warm):6.2f}s", flush=True)

    for clients in args.clients:
        targets = refresh(url, args.username, args.password)
        with MemorySampler(args.container) as sampler:
            started = time.perf_counter()
            with ThreadPoolExecutor(max_workers=clients * len(targets)) as pool:
                futures = [pool.submit(fetch, target, args.timeout) for _ in range(clients) for target in targets]
                answers = [future.result() for future in futures]
            wall = time.perf_counter() - started
        times = sorted(answer[2] for answer in answers)
        failed = [answer[0] for answer in answers if answer[0] != 200]
        load = {
            "clients": clients,
            "requests": len(answers),
            "wall": wall,
            "p50": statistics.median(times),
            "p95": times[int(len(times) * 0.95) - 1],
            "failed": len(failed),
            "failed_statuses": sorted(set(failed)),
            "peak_memory": sampler.peak or None,
        }
        result["load"].append(load)
        print(
            f"{clients:>3} clients: {wall:6.1f}s, peak {gib(load['peak_memory'])}, "
            f"{load['failed']} of {load['requests']} failed {load['failed_statuses'] or ''}",
            flush=True,
        )
        time.sleep(args.settle)

    result["after_memory"] = memory_now(args.container)
    print(f"Memory after load: {gib(result['after_memory'])}", flush=True)
    if args.out:
        with open(args.out, "w") as handle:
            json.dump(result, handle, indent=2)
        print(f"Saved {args.out}")


def describe_load(load: dict) -> str:
    text = seconds(load["wall"])
    if load.get("peak_memory"):
        text += f", {load['peak_memory'] / 1024**3:.1f} GiB peak"
    if load["failed"]:
        statuses = "/".join(str(status or "timeout") for status in load["failed_statuses"])
        text += f", {load['failed']} of {load['requests']} requests failed ({statuses})"
    return text


def seconds(value: float) -> str:
    return f"{value:.2f} s" if value < 1 else f"{value:.1f} s"


def compare(args: argparse.Namespace):
    results = [json.load(open(path)) for path in args.files]
    rows = [("", [result["name"] for result in results])]

    def memory(result):
        text = gib(result.get("idle_memory"))
        if result.get("after_memory"):
            text += f" fresh, {gib(result['after_memory'])} after load"
        return text

    rows.append(("Idle memory", [memory(result) for result in results]))
    for label in results[0]["lists"]:
        size = results[0]["lists"][label]["bytes"] / 1_048_576
        cells = []
        for result in results:
            entry = result["lists"].get(label)
            cells.append("-" if not entry else f"{seconds(entry['cold'])} cold, {seconds(entry['warm'])} warm")
        rows.append((f"{label} ({size:.1f} MB)", cells))
    for index, load in enumerate(results[0]["load"]):
        cells = [describe_load(result["load"][index]) if index < len(result["load"]) else "-" for result in results]
        clients = load["clients"]
        rows.append(("1 client refreshing" if clients == 1 else f"{clients} clients refreshing at once", cells))

    print("| " + " | ".join([rows[0][0], *rows[0][1]]) + " |")
    print("|" + "---|" * (len(results) + 1))
    for label, cells in rows[1:]:
        print("| " + " | ".join([label, *cells]) + " |")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)

    r = commands.add_parser("run", help="Benchmark one install")
    r.add_argument("--name", required=True, help="A label for this install, like 0.14.9")
    r.add_argument("--url", required=True, help="The editor's address, like http://localhost:36400")
    r.add_argument("--username", required=True, help="An Xtream login for the benchmark playlist")
    r.add_argument("--password", required=True)
    r.add_argument("--container", help="The editor's container, for memory")
    r.add_argument("--runs", type=int, default=3, help="Warm runs per list (default 3)")
    r.add_argument("--clients", type=lambda text: [int(n) for n in text.split(",")], default=[1, 8, 24])
    r.add_argument("--timeout", type=float, default=300, help="Seconds before a request counts as failed")
    r.add_argument("--settle", type=float, default=20, help="Seconds to rest between phases")
    r.add_argument("--restart", action="store_true", help="Restart the container first, for a cold start")
    r.add_argument("--out", help="Save the results as JSON")
    r.set_defaults(func=run)

    c = commands.add_parser("compare", help="Print saved runs side by side")
    c.add_argument("files", nargs="+")
    c.set_defaults(func=compare)

    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
