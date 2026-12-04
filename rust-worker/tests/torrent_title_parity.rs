//! The torrent-name parser WebDAV syncs group folders with must parse every name in
//! `tests/Fixtures/torrent-title-parity/names.json` exactly as `expected.json` records, which
//! the editor's `TorrentTitleParser` generates (`TorrentTitleParityTest` holds it to the same
//! file).

use std::fs::File;
use std::path::PathBuf;

use app::media::server_sync::torrent;
use serde_json::{Value, json};

#[test]
fn parses_names_like_the_php_parser() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/Fixtures/torrent-title-parity");
    let expected: Value = serde_json::from_reader(File::open(fixtures.join("expected.json")).unwrap()).unwrap();
    let year = expected["year"].as_i64().unwrap();

    for case in expected["parsed"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let parsed = torrent::parse(name, year);
        let actual = json!({
            "name": name,
            "title": parsed.title,
            "year": parsed.year,
            "season": parsed.season,
            "episode": parsed.episode,
            "is_episode": parsed.is_episode,
            "is_pack": parsed.is_pack,
            "is_multi_season_pack": parsed.is_multi_season_pack,
        });
        assert_eq!(&actual, case, "{name}");
    }
}
