//! The Rust half of the editor's `EpgCacheParityTest`: both cache builds must turn the
//! fixtures in `tests/Fixtures/epg-cache-parity` into exactly what the golden files (which the
//! PHP build generates) record. A failure here means the Rust cache drifted from the PHP one.

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::AtomicI64;

use app::epg::cache::{self as epg_cache, BuildOptions, BuildStats};
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/Fixtures/epg-cache-parity")
}

/// Builds a fixture's cache into a fresh directory; returns the stats, channels.json and rows.
fn build(fixture: &str, golden: &Value) -> (BuildStats, String, Vec<Value>) {
    let cache_dir = std::env::temp_dir().join(format!("m3ue-cache-parity-{fixture}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&cache_dir);
    fs::create_dir_all(&cache_dir).unwrap();

    let options = BuildOptions {
        file: fixtures().join(fixture),
        cache_dir: cache_dir.clone(),
        timezone: TimeZone::get(golden["timezone"].as_str().unwrap()).unwrap(),
        progress_ceiling: 99,
        total_channels: 0,
        total_programmes: 150_000,
    };
    let stats = epg_cache::build(&options, &AtomicI64::new(-1)).unwrap();

    let channels_json = fs::read_to_string(cache_dir.join("channels.json")).unwrap();
    let connection = rusqlite::Connection::open(cache_dir.join("programmes.sqlite")).unwrap();
    let mut statement = connection
        .prepare("SELECT channel_id, date, start_ts, stop_ts, data FROM programmes ORDER BY rowid")
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok(json!([
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, String>(4)?,
            ]))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    fs::remove_dir_all(&cache_dir).unwrap();
    (stats, channels_json, rows)
}

fn golden(name: &str) -> Value {
    serde_json::from_reader(File::open(fixtures().join(name)).unwrap()).unwrap()
}

#[test]
fn builds_the_parity_fixture_cache_like_the_php_build() {
    let expected = golden("expected.json");
    let (stats, channels_json, rows) = build("guide.xml", &expected);

    assert_eq!(channels_json, expected["channels_json"].as_str().unwrap());
    assert_eq!(Value::Array(rows), expected["programmes"]);
    assert_eq!(json!(stats.channels), expected["total_channels"]);
    assert_eq!(json!(stats.programmes), expected["total_programmes"]);
    assert_eq!(json!(stats.date_range), expected["date_range"]);
}

#[test]
fn batches_a_large_channels_json_like_the_php_build() {
    let expected = golden("expected-batches.json");
    let (stats, channels_json, rows) = build("batches.xml.gz", &expected);

    let sha256: String = sha2_hex(channels_json.as_bytes());
    assert_eq!(json!(channels_json.len()), expected["channels_json_bytes"]);
    assert_eq!(sha256, expected["channels_json_sha256"].as_str().unwrap());
    assert_eq!(Value::Array(rows), expected["programmes"]);
    assert_eq!(json!(stats.channels), expected["total_channels"]);
    assert_eq!(json!(stats.programmes), expected["total_programmes"]);
    assert_eq!(json!(stats.date_range), expected["date_range"]);
}

fn sha2_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}
