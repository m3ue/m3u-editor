"""Send the http suite's requests to one server and write each response as text: the request,
the status, the headers a client acts on, and the body. Responses that only differ in headers
such as Date, Set-Cookie or X-Request-Id compare equal.

Usage: http_fetch.py <port> <requests file> <out dir>

Each request is one tab-separated line: a name, the path (with any query), and optional
`Header: value` fields (`@editor` marks a request the worker hands back to the editor, see
http_compare.py; `@body <text>` sends a request body; `@provider` sends the request to the
provider, `PARITY_PROVIDER_PORT`, instead: its stand-in m3u-proxy's call log). A path of
`SQL <query>` reads the server's database instead; `@sign` signs the path as Laravel's
relative signed URLs are (with `PARITY_APP_KEY`); `@jwt <claims>` mints an HS256 token of
those claims with the app key (as the Dispatcharr API's are), put wherever the path, headers
or body say `{JWT}`. `{id:<table>:<uuid>}` anywhere in the path or fields is that row's id on
the server's database, and `{sql:<query>}` the first column of the query's first row there (for
rows without a uuid; the query can't hold `{` or `}`). `@panel <user>` signs the request as the editor's panel API client does
(the editor's RustPanel), as that user id (or `email:<address>`'s). Lines starting with # are
comments.
With `PARITY_EDITOR_JOBS_PORT`, the editor jobs a request handed back run after it (see
run_editor_jobs()).
Gzipped bodies are written unzipped (the two apps' compressors differ byte for byte).
"""

import base64
import gzip
import json
import hashlib
import hmac
import http.client
import os
import re
import socket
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
    "x-total-count",
)


def psql(query: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [os.path.join(os.environ.get("PG_BIN", ""), "psql"), "-d", os.environ["PARITY_HTTP_DB"], "-At", "-c", query],
        capture_output=True, check=False,
    )


def editor_jobs_waiting() -> bool:
    """Whether the editor's queue (`PARITY_REDIS_DB`) holds work the worker handed back."""
    prefix = os.environ.get("PARITY_REDIS_PREFIX") or "m3u_editor_database_"
    key = f"{prefix}queues:default".encode()
    command = b"".join(
        b"*%d\r\n" % len(parts) + b"".join(b"$%d\r\n%s\r\n" % (len(part), part) for part in parts)
        for parts in ([b"SELECT", os.environ.get("PARITY_REDIS_DB", "0").encode()], [b"LLEN", key])
    )
    with socket.create_connection(("127.0.0.1", int(os.environ.get("PARITY_REDIS_PORT") or 6379))) as redis:
        redis.sendall(command)
        replies = b""
        while replies.count(b"\r\n") < 2:
            replies += redis.recv(64)
    return replies.split(b"\r\n")[1] != b":0"


def run_editor_jobs() -> None:
    """The editor jobs the worker handed back, run by the editor beside it
    (`PARITY_EDITOR_JOBS_PORT`, the router's `/__parity/editor-jobs`) as its queue would."""
    port = os.environ.get("PARITY_EDITOR_JOBS_PORT")
    if not port or not editor_jobs_waiting():
        return
    connection = http.client.HTTPConnection("127.0.0.1", int(port), timeout=300)
    connection.request("POST", "/__parity/editor-jobs")
    connection.getresponse().read()
    connection.close()


def jwt(claims: str) -> str:
    """An HS256 token of these claims, signed as `DispatcharrAuthMiddleware` signs (with the
    app key, a `base64:` one decoded)."""
    claims = json.loads(claims)
    for name, value in claims.items():
        # `"id:<table>:<uuid>"`: that row's id on the server's database
        if isinstance(value, str) and value.startswith("id:"):
            _, table, uuid = value.split(":", 2)
            claims[name] = int(psql(f"select id from {table} where uuid = '{uuid}'").stdout.strip() or 0)
    key = os.environ.get("PARITY_APP_KEY", "")
    secret = base64.b64decode(key[7:]) if key.startswith("base64:") else key.encode()
    encode = lambda data: base64.urlsafe_b64encode(data).rstrip(b"=").decode()
    signing_input = encode(b'{"typ":"JWT","alg":"HS256"}') + "." + encode(json.dumps(claims, separators=(",", ":")).encode())
    return signing_input + "." + encode(hmac.new(secret, signing_input.encode(), hashlib.sha256).digest())


def row_ids(text: str) -> str:
    """`{id:<table>:<uuid>}` placeholders as those rows' ids, and `{sql:<query>}` as the query's
    first value."""
    text = re.sub(
        r"\{id:([a-z_]+):([0-9a-f-]+)\}",
        lambda match: psql(f"select id from {match[1]} where uuid = '{match[2]}'").stdout.decode().strip() or "0",
        text,
    )
    return re.sub(
        r"\{sql:([^{}]+)\}",
        lambda match: psql(match[1]).stdout.decode().strip().split("\n")[0].split("|")[0] or "0",
        text,
    )


def panel_headers(user: str, method: str, path: str, body: bytes) -> dict:
    """RustPanel's signature headers for the request, as `user`."""
    if user.startswith("email:"):
        user = psql(f"select id from users where email = '{user[len('email:'):]}'").stdout.decode().strip() or "0"
    timestamp = str(int(time.time()))
    message = "\n".join([timestamp, user, method, path.partition("?")[0]]).encode() + b"\n" + body
    key = os.environ.get("PARITY_APP_KEY", "").encode()
    return {
        "X-Panel-User": user,
        "X-Panel-Timestamp": timestamp,
        "X-Panel-Signature": hmac.new(key, message, hashlib.sha256).hexdigest(),
    }


def main() -> int:
    port, requests, out = int(sys.argv[1]), sys.argv[2], sys.argv[3]
    os.makedirs(out, exist_ok=True)
    for line in open(requests, encoding="utf-8"):
        line = line.rstrip("\n")
        if not line.strip() or line.startswith("#"):
            continue
        name, path, *fields = line.split("\t")
        if "{id:" in line or "{sql:" in line:
            path, fields = row_ids(path), [row_ids(field) for field in fields]
        token = next((jwt(field[len("@jwt "):]) for field in fields if field.startswith("@jwt ")), None)
        if token:
            path = path.replace("{JWT}", token)
            fields = [field.replace("{JWT}", token) if not field.startswith("@jwt ") else field for field in fields]
        method = "GET"
        if " " in path:
            method, path = path.split(" ", 1)
        if method == "SQL":
            # A query on the server's database (`PARITY_HTTP_DB`), for what a request wrote;
            # a moment first, for work a server finishes after its response
            time.sleep(1)
            rows = psql(path)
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
        panel = next((field[len("@panel "):] for field in fields if field.startswith("@panel ")), None)
        if panel:
            headers.update(panel_headers(panel, method, path, body or b""))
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
        if target == port:
            run_editor_jobs()
    return 0


if __name__ == "__main__":
    sys.exit(main())
