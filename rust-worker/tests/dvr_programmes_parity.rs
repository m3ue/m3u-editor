//! Building the cache for `tests/Fixtures/epg-dvr-parity/guide.xml` and reading its DVR rows
//! (with "now" pinned) must produce exactly `expected.json` (the PHP `writeDvrProgrammes()`
//! generated it before the population moved to the worker; the editor's
//! `EpgDvrProgrammesParityTest` holds its test fixture builder to the same file).

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::AtomicI64;

use app::dvr::programmes;
use app::epg::cache::{self, BuildOptions};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::Value;

#[test]
fn populates_dvr_programmes_like_the_php_import() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/Fixtures/epg-dvr-parity");
    let expected: Value = serde_json::from_reader(File::open(fixtures.join("expected.json")).unwrap()).unwrap();
    let timezone = TimeZone::get(expected["timezone"].as_str().unwrap()).unwrap();
    let now: Timestamp = expected["now"].as_str().unwrap().parse().unwrap();

    let cache_dir = std::env::temp_dir().join(format!("m3ue-dvr-parity-{}", std::process::id()));
    let _ = fs::remove_dir_all(&cache_dir);
    fs::create_dir_all(&cache_dir).unwrap();
    cache::build(
        &BuildOptions {
            file: fixtures.join("guide.xml"),
            cache_dir: cache_dir.clone(),
            timezone: timezone.clone(),
            progress_ceiling: 60,
            total_channels: 0,
            total_programmes: 0,
        },
        &AtomicI64::new(-1),
    )
    .unwrap();

    let (from, to) = programmes::window(now, &timezone);
    let mut rows = Vec::new();
    programmes::read(&cache_dir.join("programmes.sqlite"), (&from, &to), &timezone, |row| {
        rows.extend(row);
        true
    })
    .unwrap();
    fs::remove_dir_all(&cache_dir).unwrap();

    assert_eq!(serde_json::to_value(rows).unwrap(), expected["rows"]);
}
