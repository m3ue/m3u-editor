#!/usr/bin/env python3
"""A deterministic Xtream provider for benchmarking M3U Editor at scale.

Serves player_api.php (account, categories and lists), get.php (m3u_plus) and xmltv.php (a
guide keyed by each live channel's epg_channel_id, so an Xtream source's auto-fetched EPG maps
itself), sized by the flags. Every answer is built once at start and served from memory, so the
provider is never the bottleneck. Python standard library only.

    python3 tools/bench/provider.py --live 20000 --vod 30000 --series 6000 --port 8765

Any username and password are accepted. From a container, reach it at
http://host.docker.internal:<port>.
"""

import argparse
import functools
import gzip
import json
import time
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse
from xml.sax.saxutils import escape

print = functools.partial(print, flush=True)  # noqa: A001 (show progress when piped)

TOPICS = ["News", "Sports", "Movies", "Kids", "Music", "Documentary", "Entertainment", "Lifestyle"]
REGIONS = ["US", "UK", "CA", "AU", "DE", "FR", "ES", "IT", "NL", "SE"]
GENRES = ["Action", "Comedy", "Drama", "Horror", "Sci-Fi", "Thriller", "Animation", "Romance"]
WORDS = ["Silver", "Night", "River", "Echo", "Northern", "Lost", "Hidden", "Golden", "Last", "Iron",
         "Paper", "Glass", "Winter", "Broken", "Quiet", "Electric", "Wild", "Distant", "Crimson", "Open"]
NOUNS = ["Harbor", "Signal", "Garden", "Empire", "Road", "Machine", "Kingdom", "Line", "Station",
         "Frontier", "Archive", "Summer", "Witness", "Circuit", "Horizon", "Mile", "Theory", "Tide"]
EPOCH = 1704067200


def title(i: int) -> str:
    return f"{WORDS[i % len(WORDS)]} {NOUNS[(i * 7) % len(NOUNS)]} {i // 360 + 1}"


def categories(prefix: str, count: int, offset: int) -> list[dict]:
    return [
        {"category_id": str(offset + i), "category_name": f"{prefix} | {TOPICS[i % len(TOPICS)]} {i}", "parent_id": 0}
        for i in range(1, count + 1)
    ]


def live_streams(count: int, cats: int, base: str) -> list[dict]:
    rows = []
    for i in range(1, count + 1):
        region = REGIONS[i % len(REGIONS)]
        category = i % cats + 1
        rows.append({
            "num": i,
            "name": f"{region} | {TOPICS[category % len(TOPICS)]} {i}",
            "stream_type": "live",
            "stream_id": i,
            "stream_icon": f"{base}/logo/{i}.png",
            "epg_channel_id": f"ch{i}.bench",
            "added": str(EPOCH + i * 60),
            "custom_sid": "",
            "tv_archive": 1 if i % 10 == 0 else 0,
            "direct_source": "",
            "tv_archive_duration": 3 if i % 10 == 0 else 0,
            "category_id": str(category),
            "category_ids": [category],
            "thumbnail": "",
        })
    return rows


def vod_streams(count: int, cats: int, base: str) -> list[dict]:
    rows = []
    for i in range(1, count + 1):
        category = 1000 + i % cats + 1
        rating = round(4 + (i * 37 % 60) / 10, 1)
        rows.append({
            "num": i,
            "name": f"{title(i)} ({1970 + i % 55})",
            "title": title(i),
            "year": str(1970 + i % 55),
            "stream_type": "movie",
            "stream_id": 100000 + i,
            "stream_icon": f"{base}/poster/movie/{i}.jpg",
            "rating": str(rating),
            "rating_5based": round(rating / 2, 1),
            "added": str(EPOCH + i * 300),
            "is_adult": 0,
            "category_id": str(category),
            "category_ids": [category],
            "container_extension": "mp4",
            "custom_sid": "",
            "direct_source": "",
            "tmdb": str(500000 + i),
        })
    return rows


def series(count: int, cats: int, base: str) -> list[dict]:
    rows = []
    for i in range(1, count + 1):
        category = 2000 + i % cats + 1
        genre = GENRES[i % len(GENRES)]
        rating = round(5 + (i * 29 % 50) / 10, 1)
        rows.append({
            "num": i,
            "name": f"{title(i + 7)} ({1990 + i % 35})",
            "title": title(i + 7),
            "year": str(1990 + i % 35),
            "series_id": i,
            "stream_type": "series",
            "cover": f"{base}/poster/series/{i}.jpg",
            "plot": f"A {genre.lower()} series about the {NOUNS[i % len(NOUNS)].lower()} and the people who keep it running.",
            "cast": "Alex Rivera, Sam Okafor, Jordan Lee",
            "director": "Morgan Hale",
            "genre": genre,
            "releaseDate": f"{1990 + i % 35}-0{1 + i % 9}-1{i % 9}",
            "release_date": f"{1990 + i % 35}-0{1 + i % 9}-1{i % 9}",
            "last_modified": str(EPOCH + i * 600),
            "rating": str(rating),
            "rating_5based": round(rating / 2, 1),
            "backdrop_path": [f"{base}/backdrop/series/{i}.jpg"],
            "youtube_trailer": "",
            "episode_run_time": "42",
            "category_id": str(category),
            "category_ids": [category],
            "tmdb": str(800000 + i),
        })
    return rows


def m3u(live: list[dict], base: str, user: str, password: str) -> str:
    lines = ["#EXTM3U"]
    for row in live:
        lines.append(
            f'#EXTINF:-1 tvg-id="{row["epg_channel_id"]}" tvg-name="{row["name"]}" '
            f'tvg-logo="{row["stream_icon"]}" group-title="{TOPICS[int(row["category_id"]) % len(TOPICS)]}",{row["name"]}'
        )
        lines.append(f"{base}/live/{user}/{password}/{row['stream_id']}.ts")
    return "\n".join(lines) + "\n"


def xmltv(live: list[dict], channels: int, days: int, slot_minutes: int) -> bytes:
    start = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0) - timedelta(days=1)
    slots = days * 24 * 60 // slot_minutes
    fmt = "%Y%m%d%H%M%S +0000"
    parts = ['<?xml version="1.0" encoding="UTF-8"?>\n<tv generator-info-name="m3u-editor bench">\n']
    picked = live[:channels]
    for row in picked:
        parts.append(
            f'  <channel id="{row["epg_channel_id"]}"><display-name>{escape(row["name"])}</display-name>'
            f'<icon src="{escape(row["stream_icon"])}"/></channel>\n'
        )
    for row in picked:
        cid = row["epg_channel_id"]
        sid = row["stream_id"]
        for n in range(slots):
            begin = start + timedelta(minutes=n * slot_minutes)
            end = begin + timedelta(minutes=slot_minutes)
            show = title(sid * 31 + n)
            desc = f"Episode {n % 24 + 1} of {show}, on {row['name']}."
            parts.append(
                f'  <programme start="{begin.strftime(fmt)}" stop="{end.strftime(fmt)}" channel="{cid}">'
                f"<title>{escape(show)}</title>"
                f"<desc>{escape(desc)}</desc>"
                f"<category>{TOPICS[sid % len(TOPICS)]}</category></programme>\n"
            )
    parts.append("</tv>\n")
    return "".join(parts).encode()


def build(args: argparse.Namespace) -> dict[str, bytes]:
    base = args.public_url.rstrip("/")
    started = time.time()
    live = live_streams(args.live, args.live_categories, base)
    answers = {
        "get_live_categories": json.dumps(categories("Live", args.live_categories, 0)),
        "get_vod_categories": json.dumps(categories("Movies", args.vod_categories, 1000)),
        "get_series_categories": json.dumps(categories("Series", args.series_categories, 2000)),
        "get_live_streams": json.dumps(live),
        "get_vod_streams": json.dumps(vod_streams(args.vod, args.vod_categories, base)),
        "get_series": json.dumps(series(args.series, args.series_categories, base)),
    }
    built = {key: value.encode() for key, value in answers.items()}
    guide = xmltv(live, min(args.epg_channels, args.live), args.epg_days, args.epg_slot)
    built["xmltv"] = guide
    built["xmltv.gz"] = gzip.compress(guide, 5)
    built["m3u_live"] = live  # rendered per login, see Handler
    for key, value in built.items():
        if isinstance(value, bytes):
            print(f"  {key:<22} {len(value) / 1_048_576:8.1f} MB")
    print(f"Built in {time.time() - started:.1f}s")
    return built


def make_handler(built: dict, base: str):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def send(self, body: bytes, kind: str, extra: dict | None = None):
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            for name, value in (extra or {}).items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            url = urlparse(self.path)
            query = {key: values[0] for key, values in parse_qs(url.query).items()}
            user, password = query.get("username", "bench"), query.get("password", "bench")
            if url.path == "/player_api.php":
                action = query.get("action")
                if action in built and isinstance(built[action], bytes):
                    return self.send(built[action], "application/json")
                if action in ("get_vod_info", "get_series_info", "get_short_epg", "get_simple_data_table"):
                    return self.send(b"{}", "application/json")
                now = int(time.time())
                account = {
                    "user_info": {
                        "username": user, "password": password, "auth": 1, "status": "Active",
                        "exp_date": str(now + 365 * 86400), "is_trial": "0", "active_cons": "0",
                        "created_at": str(EPOCH), "max_connections": "100",
                        "allowed_output_formats": ["m3u8", "ts"],
                    },
                    "server_info": {
                        "url": urlparse(base).hostname, "port": str(urlparse(base).port or 80), "https_port": "443",
                        "server_protocol": "http", "rtmp_port": "1935", "timezone": "UTC",
                        "timestamp_now": now, "time_now": time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime(now)),
                    },
                }
                return self.send(json.dumps(account).encode(), "application/json")
            if url.path == "/xmltv.php":
                if "gzip" in (self.headers.get("Accept-Encoding") or ""):
                    return self.send(built["xmltv.gz"], "application/xml", {"Content-Encoding": "gzip"})
                return self.send(built["xmltv"], "application/xml")
            if url.path == "/get.php":
                return self.send(m3u(built["m3u_live"], base, user, password).encode(), "audio/x-mpegurl")
            if url.path in ("/", "/health"):
                return self.send(b"ok", "text/plain")
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()

    return Handler


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--public-url", default="http://host.docker.internal:8765",
                        help="The address the editor reaches this provider at (used in stream and logo URLs)")
    parser.add_argument("--live", type=int, default=20000)
    parser.add_argument("--vod", type=int, default=30000)
    parser.add_argument("--series", type=int, default=6000)
    parser.add_argument("--live-categories", type=int, default=60)
    parser.add_argument("--vod-categories", type=int, default=40)
    parser.add_argument("--series-categories", type=int, default=20)
    parser.add_argument("--epg-channels", type=int, default=1500, help="Live channels the guide covers")
    parser.add_argument("--epg-days", type=int, default=2)
    parser.add_argument("--epg-slot", type=int, default=60, help="Programme length in minutes")
    args = parser.parse_args()

    print(f"Building a provider with {args.live} live, {args.vod} movies and {args.series} series...")
    built = build(args)
    server = ThreadingHTTPServer(("0.0.0.0", args.port), make_handler(built, args.public_url))
    print(f"Serving on :{args.port} (reached as {args.public_url})")
    server.serve_forever()


if __name__ == "__main__":
    main()
