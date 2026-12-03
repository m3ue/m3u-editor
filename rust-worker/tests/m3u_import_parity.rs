//! The Rust half of the editor's `M3uImportParityTest`: both imports must turn
//! `tests/Fixtures/m3u-import-parity/playlist.m3u` into exactly `expected.json`, which the PHP
//! import generates (on a fresh import, so no existing rows affect the source ids).

use std::collections::HashSet;
use std::fs::File;
use std::path::PathBuf;

use app::playlist::import::m3u::{self, Options};
use app::playlist::import::xtream::loose_insert;
use app::playlist::import::{ChannelRow, collision};
use serde_json::{Value, json};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/Fixtures/m3u-import-parity")
}

fn number(cell: &Option<String>) -> Value {
    cell.as_deref()
        .map_or(Value::Null, |value| json!(value.parse::<i64>().unwrap()))
}

fn json_cell(cell: &Option<String>) -> Value {
    cell.as_deref()
        .map_or(Value::Null, |value| serde_json::from_str(value).unwrap())
}

#[test]
fn imports_the_parity_fixture_like_the_php_import() {
    let expected: Value = serde_json::from_reader(File::open(fixtures().join("expected.json")).unwrap()).unwrap();
    let settings = &expected["settings"];
    let options: Options = serde_json::from_value(json!({
        "playlist_id": 9,
        "user_id": 3,
        "batch_no": "parity",
        "source": {"type": "missing"},
        "file": fixtures().join("playlist.m3u"),
        "folder": fixtures(),
        "user_agent": "test",
        "ignored_file_types": settings["ignored_file_types"],
        "max_items": 50001,
        "enabled_groups": settings["enabled_groups"],
        "url_rules": settings["url_rules"],
        "auto_sort": settings["auto_sort"],
    }))
    .unwrap();

    let (built, parse_errors) = m3u::parse_and_build(&options, &fixtures().join("playlist.m3u")).unwrap();
    assert_eq!(json!(parse_errors), expected["parse_errors"]);

    let mut channels: Vec<Value> = Vec::new();
    for (group, mut rows) in built.groups {
        collision::assign(&mut rows, &[]);
        // ProcessM3uImportChunk keeps the first row per source id in each 50-row chunk
        for chunk in rows.chunks(50) {
            let mut seen = HashSet::new();
            for row in chunk.iter().filter(|row| row.name.is_some()) {
                let row: &ChannelRow = row;
                if !loose_insert(&mut seen, format!("{}9", row.source_id.as_deref().unwrap_or(""))) {
                    continue;
                }
                channels.push(json!({
                    "title": row.title,
                    "name": row.name,
                    "url": row.url,
                    "group": group,
                    "group_internal": row.group_internal,
                    "stream_id": row.stream_id,
                    "station_id": row.station_id,
                    "logo_internal": row.logo_internal,
                    "channel": number(&row.channel),
                    "channel_minor": number(&row.channel_minor),
                    "lang": row.lang,
                    "country": row.country,
                    "catchup": row.catchup,
                    "catchup_source": row.catchup_source,
                    "shift": row.shift,
                    "tvg_shift": row.tvg_shift,
                    "stream_type": row.stream_type,
                    "enabled": row.enabled,
                    "sort": row.sort,
                    "source_id": row.source_id,
                    "extvlcopt": json_cell(&row.extvlcopt),
                    "kodidrop": json_cell(&row.kodidrop),
                }));
            }
        }
    }

    let expected_channels = expected["channels"].as_array().unwrap();
    assert_eq!(channels.len(), expected_channels.len(), "channel count");
    for (index, (actual, expected)) in channels.iter().zip(expected_channels).enumerate() {
        assert_eq!(actual, expected, "channel {index}");
    }
}
