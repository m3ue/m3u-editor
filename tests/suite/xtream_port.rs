//! The Xtream-only port (`docker/xtream.caddy`) passes on the addresses its pattern allows and
//! answers 404 to the rest, so a link the Xtream API hands out that the pattern lacks works on
//! the app's port and fails on that one.

use regex::Regex;

fn allowed() -> Regex {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docker/xtream.caddy");
    let caddy = std::fs::read_to_string(path).unwrap();
    let pattern = caddy
        .split_once("path_regexp `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .expect("the allowed paths")
        .0;
    Regex::new(pattern).unwrap()
}

const UUID: &str = "0b54ffb2-5d3c-4c0e-9a55-0a4c1a0f9f11";

#[test]
fn the_links_the_xtream_api_hands_out_pass() {
    let allowed = allowed();
    for path in [
        "/player_api.php",
        "/xmltv.php",
        "/get.php",
        "/live/alice/secret/12.ts",
        "/movie/alice/secret/12.mkv",
        "/series/alice/secret/12.mp4",
        "/timeshift/alice/secret/60/2027-01-01:10-00/12.ts",
        "/alice/secret/12",
        "/{uuid}/playlist.m3u",
        "/{uuid}/epg.xml.gz",
        "/{uuid}/hdhr/alice/secret/lineup.json",
        "/epgs/{uuid}/epg.xml",
        // Networks
        "/network/{uuid}/playlist.m3u",
        "/network/{uuid}/epg.xml",
        "/network/{uuid}/live.m3u8",
        "/network/{uuid}/live000001.ts",
        "/network/{uuid}/stream.ts",
        "/network/{uuid}/hls-variant/live_vtt.m3u8",
        "/network/{uuid}/hls-variant/live000001.vtt",
        // Recordings
        "/dvr/alice/secret/{uuid}.ts",
        "/dvr/alice/secret/{uuid}/live.m3u8",
        "/dvr/alice/secret/{uuid}/edl",
        "/dvr/signed/{uuid}.ts",
        "/dvr/signed/{uuid}/live.m3u8",
        "/dvr/artwork/poster/12.jpg",
        // Cached downloads, AIOStreams and media servers
        "/cached-content/alice/secret/12.mkv",
        "/alice/secret/aiostreams/3/stream/series/tt0903747:1:2.json",
        "/aiostreams-media/3/live/Zk3vQ9/stream",
        "/media-server/3/stream/abc.mkv",
        "/webdav-media/3/stream/abc",
        // What those redirect to, or list as segments
        "/m3u-proxy/stream/abc123",
        "/m3u-proxy/hls/abc123/playlist.m3u8",
        "/m3u-proxy/hls/abc123/segment",
        "/m3u-proxy/hls/abc123/segment.ts",
        "/m3u-proxy/hls/abc123/segment.m4s",
        "/m3u-proxy/hls/abc123/key",
        "/m3u-proxy/dash/abc123/manifest.mpd",
        "/m3u-proxy/dash/abc123/file",
        "/m3u-proxy/dash/abc123/segment/client/base/video/1.m4s",
        "/m3u-proxy/broadcast/{uuid}/segment/live000001.ts",
    ] {
        let path = path.replace("{uuid}", UUID);
        assert!(allowed.is_match(&path), "{path} is refused");
    }
}

#[test]
fn anything_else_is_refused() {
    let allowed = allowed();
    for path in [
        "/",
        "/login",
        "/settings/general",
        "/networks",
        "/m3u-proxy/",
        "/m3u-proxy/streams",
        "/m3u-proxy/broadcast/{uuid}/start",
        "/m3u-proxy/broadcast/{uuid}/status",
        "/m3u-proxy/broadcast/{uuid}/segment/other.ts",
        "/m3u-proxy/dash/abc123/other",
        "/api/m3u-proxy/broadcast/callback",
        // Removed: they listed a media server's networks by its id (GHSA-hfj4-3rvv-295f)
        "/media-integration/1/networks/playlist.m3u",
        "/media-integration/1/networks/epg.xml",
    ] {
        let path = path.replace("{uuid}", UUID);
        assert!(!allowed.is_match(&path), "{path} passes");
    }
}
