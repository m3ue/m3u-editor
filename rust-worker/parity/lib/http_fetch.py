"""Send the http suite's requests to one server and write each response as text: the request,
the status, the headers a client acts on, and the body. Responses that only differ in headers
such as Date, Set-Cookie or X-Request-Id compare equal.

Usage: http_fetch.py <port> <requests file> <out dir>

Each request is one tab-separated line: a name, the path (with any query), and optional
`Header: value` fields (`@editor` marks a request the worker hands back to the editor, see
http_compare.py; `@body <text>` sends a request body; `@provider` sends the request to the
provider, `PARITY_PROVIDER_PORT`, instead: its stand-in m3u-proxy's call log). A path of
`SQL <query>` reads the server's database instead; `@sign` signs the path as Laravel's
relative signed URLs are (with `PARITY_APP_KEY`). Lines starting with # are comments.
Gzipped bodies are written unzipped (the two apps' compressors differ byte for byte).
"""

import gzip
import hashlib
import hmac
import http.client
import os
import subprocess
import sys
import time

HEADERS = (
    "location",
    "content-type",
    "content-disposition",
    "content-encoding",
    "cache-control",
    "pragma",
    "expires",
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "www-authenticate",
    "x-epg-cache",
    "x-accel-redirect",
    "retry-after",
    "content-range",
)


def main() -> int:
    port, requests, out = int(sys.argv[1]), sys.argv[2], sys.argv[3]
    os.makedirs(out, exist_ok=True)
    for line in open(requests, encoding="utf-8"):
        line = line.rstrip("\n")
        if not line.strip() or line.startswith("#"):
            continue
        name, path, *fields = line.split("\t")
        method = "GET"
        if " " in path:
            method, path = path.split(" ", 1)
        if method == "SQL":
            # A query on the server's database (`PARITY_HTTP_DB`), for what a request wrote;
            # a moment first, for work a server finishes after its response
            time.sleep(1)
            rows = subprocess.run(
                [os.path.join(os.environ.get("PG_BIN", ""), "psql"), "-d", os.environ["PARITY_HTTP_DB"], "-At", "-c", path],
                capture_output=True, check=False,
            )
            with open(os.path.join(out, f"{name}.txt"), "wb") as file:
                file.write(f"SQL {path}\n\n".encode() + rows.stdout + rows.stderr)
            continue
        headers = {"Host": "editor.test:36400"}
        body = None
        target = port
        for field in fields:
            if field == "@provider":
                target = int(os.environ.get("PARITY_PROVIDER_PORT", "18780"))
                continue
            if field == "@sign":
                # Laravel's relative signed URL: the path and query signed with the app key,
                # without the parameters the editor's routes ignore (`client_id`, `proxy`)
                key = os.environ.get("PARITY_APP_KEY", "").encode()
                base, _, query = path.partition("?")
                kept = [part for part in query.split("&") if part and part.split("=")[0] not in ("client_id", "proxy")]
                signed = base + ("?" + "&".join(kept) if kept else "")
                signature = hmac.new(key, signed.encode(), hashlib.sha256).hexdigest()
                path = f"{path}{'&' if '?' in path else '?'}signature={signature}"
                continue
            if field.startswith("@body "):
                body = field[len("@body "):].encode()
                continue
            if field.startswith("@"):
                continue
            key, _, value = field.partition(":")
            headers[key.strip()] = value.strip()
        connection = http.client.HTTPConnection("127.0.0.1", target, timeout=120)
        connection.request(method, path, body=body, headers=headers)
        response = connection.getresponse()
        body = response.read()
        if response.headers.get("content-type", "").startswith("application/gzip"):
            try:
                body = b"(gunzipped)\n" + gzip.decompress(body)
            except OSError:
                body = b"(not gzip)\n" + body
        lines = [f"{method} {path}", f"HTTP {response.status}"]
        for header in HEADERS:
            for value in response.headers.get_all(header) or []:
                lines.append(f"{header}: {value}")
        with open(os.path.join(out, f"{name}.txt"), "wb") as file:
            file.write(("\n".join(lines) + "\n\n").encode())
            file.write(body)
        connection.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
