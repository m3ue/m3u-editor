//! The Rust half of the editor's `EpgImportParityTest`: both imports must turn
//! `tests/Fixtures/epg-import-parity/guide.xml` into exactly `expected.json`, which the PHP
//! import generates. A failure here means the Rust parser drifted from the PHP job.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

use app::epg::xmltv;
use serde_json::{Value, json};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/Fixtures/epg-import-parity")
}

#[test]
fn parses_the_parity_fixture_like_the_php_import() {
    let expected: Value = serde_json::from_reader(File::open(fixtures().join("expected.json")).unwrap()).unwrap();
    let epg_id = expected["epg_id"].as_i64().unwrap();
    let user_id = expected["user_id"].as_i64().unwrap();

    let feed = xmltv::parse(
        BufReader::new(File::open(fixtures().join("guide.xml")).unwrap()),
        epg_id,
        user_id,
    );
    assert!(feed.read_to_end, "fixture should parse to the end: {:?}", feed.error);

    let mut channels: Vec<Value> = feed
        .channels
        .into_iter()
        .map(|channel| {
            json!({
                "source_id": channel.source_id,
                "channel_id": channel.channel_id,
                "name": channel.name,
                "display_name": channel.display_name,
                "lang": channel.lang,
                "icon": channel.icon,
                "additional_display_names": channel.additional_display_names,
            })
        })
        .collect();
    channels.sort_by(|a, b| a["source_id"].as_str().cmp(&b["source_id"].as_str()));

    let actual = json!({
        "epg_id": epg_id,
        "user_id": user_id,
        "programme_count": feed.programme_count,
        "channels": channels,
    });

    assert_eq!(actual, expected);
}
