"""Compare the http suite's responses: identical, or the first differing lines of each.

A request marked `@ulid` compares with ULIDs masked (viewers the request made have random
ones on each server), and one marked `@followed` with follow times masked (the database's
clock), one marked `@aio` with AIOStreams playback tokens masked (random on each server), and one
marked `@uuid` with uuids masked other than the fixtures' (00000000-...), one marked
`@expires` with its Expires header masked, and one marked `@image` with that and its body (a
resized image) masked, one marked `@device` with its device pairing codes masked, and one
marked `@jwt-out` with the tokens it issued replaced by their claims without `iat` and `exp`
(the real clock, to the microsecond), and one marked `@distinct` (a provider's call log)
with each call kept once, in first-call order (lookups the editors cache for a few real
seconds may or may not repeat), and one marked `@timing` with its measured durations
(`*_ms` fields, the real clock) masked, and one marked `@ui` (a redirect into the panel) with
the panel's `/prev` prefix taken out of PHP's response (the worker's UI serves those pages at
the root). A
request marked `@editor` in the requests file is one the worker hands back to the editor
(an X-Accel-Redirect to nginx's internal /@php location, which runs PHP for it): it passes
when the worker's response does exactly that. Unmarked requests must never be handed back.

Usage: http_compare.py <php dir> <rust dir> <requests file>
"""

import base64
import difflib
import json
import os
import re
import sys

# A ULID (`Str::ulid()`): random on each server, so `@ulid` requests compare without them
ULID = re.compile(rb"\b[0-9A-HJKMNP-TV-Z]{26}\b")
# When a follow was made: the database's clock, so `@followed` requests compare without it
FOLLOWED = re.compile(rb'"followed_at":"[^"]*"')
# An AIOStreams playback token (`Str::random(40)`), so `@aio` requests compare without them
AIO_TOKEN = re.compile(rb"aio-(\d+)-[A-Za-z0-9]{40}\.")
# A signed AIOStreams live proxy URL: its token (and so its signature) random on each server
# (`/` escaped as `\/` in JSON)
AIO_LIVE = re.compile(rb"live\\?/[A-Za-z0-9]{40}\\?/stream\?v=(\d+)&signature=[0-9a-f]{64}")
# A response's Expires header (the real clock plus its lifetime), masked for `@expires` and
# `@image` requests; an `@image` request's body is a resized image, which the two apps'
# encoders don't make byte for byte alike
EXPIRES = re.compile(rb"\nexpires: [^\n]*")
# A device pairing's codes (`DeviceCodeGeneratorService`), random on each server
DEVICE_CODE = re.compile(rb'"device_code":"[A-Za-z0-9]{64}"')
USER_CODE = re.compile(rb"[A-HJ-NP-Z2-9]{4}-[A-HJ-NP-Z2-9]{4}")
# An issued JWT (`DispatcharrAuthMiddleware::createToken()`), compared by its header and claims
JWT = re.compile(rb'"(eyJ[A-Za-z0-9_-]+)\.([A-Za-z0-9_-]+)\.[A-Za-z0-9_-]+"')


def jwt_claims(match: re.Match) -> bytes:
    decode = lambda part: base64.urlsafe_b64decode(part + b"=" * (-len(part) % 4))
    claims = json.loads(decode(match.group(2)))
    kinds = {key: type(claims.pop(key)).__name__ for key in ("iat", "exp") if key in claims}
    return b'"<jwt ' + decode(match.group(1)) + b" " + json.dumps(claims).encode() + b" " + json.dumps(kinds).encode() + b'>"'


# A duration a stream check measured (`round((microtime(true) - $start) * 1000)`), masked
# for `@timing` requests
TIMING = re.compile(rb'"([a-z_]+_ms)":[0-9.]+')

# A uuid a request made (`Str::uuid()`), random on each server; the fixtures' start 00000000-
UUID = re.compile(rb"\b(?!00000000-)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")


def distinct_calls(response: bytes) -> bytes:
    """A call log response with each call kept once, in first-call order."""
    head, _, body = response.partition(b"\n\n")
    try:
        calls = json.loads(body)
    except ValueError:
        return response
    seen, kept = set(), []
    for call in calls:
        key = json.dumps(call, sort_keys=True)
        if key not in seen:
            seen.add(key)
            kept.append(call)
    return head + b"\n\n" + json.dumps(kept).encode()


def main() -> int:
    php, rust, requests = sys.argv[1], sys.argv[2], sys.argv[3]
    handed_back = set()
    masked = set()
    followed = set()
    tokens = set()
    uuids = set()
    expires = set()
    images = set()
    devices = set()
    panel = set()
    tokens_out = set()
    distinct = set()
    timing = set()
    for line in open(requests, encoding="utf-8"):
        fields = line.rstrip("\n").split("\t")
        if not line.startswith("#") and "@editor" in fields[2:]:
            handed_back.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@ulid" in fields[2:]:
            masked.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@followed" in fields[2:]:
            followed.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@aio" in fields[2:]:
            tokens.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@uuid" in fields[2:]:
            uuids.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@expires" in fields[2:]:
            expires.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@image" in fields[2:]:
            images.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@device" in fields[2:]:
            devices.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@ui" in fields[2:]:
            panel.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@jwt-out" in fields[2:]:
            tokens_out.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@distinct" in fields[2:]:
            distinct.add(f"{fields[0]}.txt")
        if not line.startswith("#") and "@timing" in fields[2:]:
            timing.add(f"{fields[0]}.txt")
    names = sorted(name for name in os.listdir(php) if name.endswith(".txt"))
    failed = 0
    editor = 0
    for name in names:
        left = open(os.path.join(php, name), "rb").read()
        right_path = os.path.join(rust, name)
        right = open(right_path, "rb").read() if os.path.exists(right_path) else b""
        if name in handed_back:
            if b"\nx-accel-redirect: /@php" in right.split(b"\n\n", 1)[0]:
                editor += 1
                continue
            failed += 1
            print(f"  NOT HANDED BACK: {name[:-4]}")
            continue
        if name in masked:
            left, right = ULID.sub(b"<ulid>", left), ULID.sub(b"<ulid>", right)
        if name in followed:
            left, right = FOLLOWED.sub(b'"followed_at":"<now>"', left), FOLLOWED.sub(b'"followed_at":"<now>"', right)
        if name in tokens:
            left, right = AIO_TOKEN.sub(rb"aio-\1-<token>.", left), AIO_TOKEN.sub(rb"aio-\1-<token>.", right)
            left = AIO_LIVE.sub(rb"live/<token>/stream?v=\1&signature=<signed>", left)
            right = AIO_LIVE.sub(rb"live/<token>/stream?v=\1&signature=<signed>", right)
        if name in uuids:
            left, right = UUID.sub(b"<uuid>", left), UUID.sub(b"<uuid>", right)
        if name in tokens_out:
            left, right = JWT.sub(jwt_claims, left), JWT.sub(jwt_claims, right)
        if name in distinct:
            left, right = distinct_calls(left), distinct_calls(right)
        if name in timing:
            left, right = TIMING.sub(rb'"\1":<ms>', left), TIMING.sub(rb'"\1":<ms>', right)
        if name in panel:
            left = re.sub(rb"(https?://[^/\s'\"]+)/prev/", rb"\1/", left)
        if name in devices:
            left, right = DEVICE_CODE.sub(b'"device_code":"<code>"', left), DEVICE_CODE.sub(b'"device_code":"<code>"', right)
            left, right = USER_CODE.sub(b"<user-code>", left), USER_CODE.sub(b"<user-code>", right)
        if name in expires or name in images:
            left, right = EXPIRES.sub(b"\nexpires: <masked>", left), EXPIRES.sub(b"\nexpires: <masked>", right)
        if name in images:
            left, right = left.split(b"\n\n", 1)[0] + b"\n\n<image>", right.split(b"\n\n", 1)[0] + b"\n\n<image>"
        if left == right:
            continue
        failed += 1
        print(f"  DIFFERENT: {name[:-4]}")
        diff = difflib.unified_diff(
            left.decode(errors="replace").splitlines(),
            right.decode(errors="replace").splitlines(),
            "php",
            "rust",
            lineterm="",
            n=1,
        )
        for line in list(diff)[2:14]:
            print(f"    {line[:200]}")
    print(f"  {len(names) - failed - editor} of {len(names) - editor} responses identical, {editor} handed back to the editor")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
