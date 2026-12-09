//! `GenerateDvrNfo` (`dvr.nfo`): a completed recording's `.nfo` sidecars on its setting's disk,
//! byte for byte what the editor's `NfoService` wrote, and `DvrRecording::isTvContent()`, which
//! picks the episode and show NFOs over the movie one.

use std::time::Duration;

use app::dvr::nfo;
use app::dvr::recording::Recording;
use app::playlist::output::m3u::Environment;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Json, Values};
use laravel::storage;
use laravel::stream::StreamExt;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";

/// A user's DVR setting on the fake `dvr` disk.
async fn dvr_setting(generate_nfo_files: bool, use_proxy: bool) -> laravel::Result<(i64, i64)> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "dvr")
                .set("email", format!("dvr-{}@example.test", laravel::str::uuid()))
                .set("password", "secret"),
            "id",
        )
        .await?;
    let setting_id = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", user_id)
                .set("storage_disk", "dvr")
                .set("generate_nfo_files", generate_nfo_files)
                .set("use_proxy", use_proxy),
            "id",
        )
        .await?;
    Ok((user_id, setting_id))
}

/// A completed recording, its columns from `attributes` (the JSON ones as they are).
async fn recording(setting: (i64, i64), attributes: Value) -> laravel::Result<i64> {
    let (user_id, setting_id) = setting;
    let mut values = Values::new()
        .set("uuid", laravel::str::uuid())
        .set("user_id", user_id)
        .set("dvr_setting_id", setting_id)
        .set("status", "completed")
        .set("scheduled_start", laravel::now().timestamp())
        .set("scheduled_end", laravel::now().timestamp());
    for (column, value) in attributes.as_object().expect("an object") {
        values = match (column.as_str(), value) {
            ("metadata" | "epg_programme_data", value) => values.set(column, Json(value.clone())),
            (_, Value::String(string)) => values.set(column, string.clone()),
            (_, Value::Number(number)) => values.set(column, number.as_i64().expect("an integer")),
            (_, Value::Null) => values.set(column, None::<String>),
            (column, value) => panic!("unsupported fixture {column}: {value}"),
        };
    }
    db::table("dvr_recordings").insert_get_id(values, "id").await
}

/// What the `dvr.nfo` job runs.
async fn generate(recording_id: i64) -> laravel::Result<()> {
    nfo::generate(recording_id).await
}

async fn read(disk: &storage::FakeDisk, path: &str) -> String {
    String::from_utf8(disk.get(path).await.expect("the file").to_vec()).expect("UTF-8")
}

#[laravel::test]
async fn writes_a_movie_nfo_from_the_tmdb_match(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let id = recording(
        dvr_setting(true, false).await?,
        json!({
            "title": "Test Movie",
            "description": "Fallback",
            "duration_seconds": 5430,
            "file_path": "library/2025/Test Movie/Test Movie.mp4",
            "metadata": {"tmdb": {
                "id": 12345, "type": "movie", "name": "Test & Movie",
                "overview": "A <b>great</b> \"test\" movie's plot.", "release_date": "2024-06-15",
                "vote_average": 7.5, "vote_count": 120,
                "genres": [{"id": 1, "name": "Action"}, {"id": 2, "name": "Comedy"}],
                "poster_path": "/poster.jpg", "backdrop_url": "https://image.example/back.jpg", "clearlogo": "/logo.png",
            }},
        }),
    )
    .await?;

    generate(id).await?;

    disk.assert_contents(
        "library/2025/Test Movie/Test Movie.nfo",
        format!(
            "{HEADER}<movie>
    <title>Test &amp; Movie</title>
    <originaltitle>Test &amp; Movie</originaltitle>
    <sorttitle>Test &amp; Movie</sorttitle>
    <plot>A &lt;b&gt;great&lt;/b&gt; \"test\" movie's plot.</plot>
    <outline>A &lt;b&gt;great&lt;/b&gt; \"test\" movie's plot.</outline>
    <year>2024</year>
    <premiered>2024-06-15</premiered>
    <rating>7.5</rating>
    <votes>120</votes>
    <runtime>91</runtime>
    <genre>Action</genre>
    <genre>Comedy</genre>
    <thumb aspect=\"poster\">https://image.tmdb.org/t/p/original/poster.jpg</thumb>
    <fanart>https://image.example/back.jpg</fanart>
    <thumb aspect=\"clearlogo\">https://image.tmdb.org/t/p/original/logo.png</thumb>
    <uniqueid type=\"tmdb\" default=\"true\">12345</uniqueid>
    <tmdbid>12345</tmdbid>
</movie>
"
        ),
    )
    .await;
    Ok(())
}

#[laravel::test]
async fn writes_a_bare_movie_nfo_without_metadata(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let id = recording(
        dvr_setting(true, false).await?,
        json!({
            "title": "Bare Movie",
            "description": "Only <i>the</i> description",
            "duration_seconds": 0,
            "file_path": "Bare.ts",
            "epg_programme_data": {"category": "Film"},
        }),
    )
    .await?;

    generate(id).await?;

    disk.assert_contents(
        "Bare.nfo",
        format!(
            "{HEADER}<movie>
    <title>Bare Movie</title>
    <originaltitle>Bare Movie</originaltitle>
    <sorttitle>Bare Movie</sorttitle>
    <plot>Only &lt;i&gt;the&lt;/i&gt; description</plot>
    <outline>Only &lt;i&gt;the&lt;/i&gt; description</outline>
</movie>
"
        ),
    )
    .await;
    disk.assert_missing("tvshow.nfo").await;
    Ok(())
}

#[laravel::test]
async fn writes_episode_and_show_nfos_for_a_series(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let id = recording(
        dvr_setting(true, false).await?,
        json!({
            "title": "Test Show",
            "subtitle": "Sub",
            "season": 2,
            "episode": 5,
            "duration_seconds": 1800,
            "file_path": "library/2025/Test Show/Test Show - S02E05 - Pilot.mkv",
            "metadata": {
                "tmdb": {
                    "id": 999, "type": "tv", "name": "Test Show", "overview": "Show <em>overview</em> that runs on",
                    "first_air_date": "2020-01-02", "genres": "Drama, Crime", "vote_average": 8,
                    "poster_url": "https://image.example/p.jpg",
                },
                "tmdb_episode": {
                    "name": "Pilot", "overview": "<p>The pilot.</p>", "air_date": "2024-09-01",
                    "vote_average": 6.8, "still_path": "/still.jpg",
                },
            },
        }),
    )
    .await?;

    generate(id).await?;

    disk.assert_contents(
        "library/2025/Test Show/Test Show - S02E05 - Pilot.nfo",
        format!(
            "{HEADER}<episodedetails>
    <title>Pilot</title>
    <showtitle>Test Show</showtitle>
    <season>2</season>
    <episode>5</episode>
    <plot>The pilot.</plot>
    <aired>2024-09-01</aired>
    <rating>6.8</rating>
    <runtime>30</runtime>
    <thumb>https://image.tmdb.org/t/p/original/still.jpg</thumb>
    <uniqueid type=\"tmdb\" default=\"true\">999</uniqueid>
</episodedetails>
"
        ),
    )
    .await;
    disk.assert_contents(
        "library/2025/Test Show/tvshow.nfo",
        format!(
            "{HEADER}<tvshow>
    <title>Test Show</title>
    <originaltitle>Test Show</originaltitle>
    <sorttitle>Test Show</sorttitle>
    <plot>Show overview that runs on</plot>
    <outline>Show overview that runs on</outline>
    <year>2020</year>
    <premiered>2020-01-02</premiered>
    <rating>8</rating>
    <genre>Drama</genre>
    <genre>Crime</genre>
    <thumb aspect=\"poster\">https://image.example/p.jpg</thumb>
    <uniqueid type=\"tmdb\" default=\"true\">999</uniqueid>
    <tmdbid>999</tmdbid>
</tvshow>
"
        ),
    )
    .await;
    Ok(())
}

#[laravel::test]
async fn falls_back_to_tvmaze_and_keeps_php_quirks(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let setting = dvr_setting(true, false).await?;
    let tvmaze = recording(
        setting,
        json!({
            "title": "Maze",
            "subtitle": "Maze Sub",
            "duration_seconds": 1500,
            "file_path": "library/Maze/Maze - 2019-05-06.ts",
            "epg_programme_data": {"category": "Series", "episode_num": "EP012345.0001"},
            "metadata": {
                "tvmaze": {"name": "Maze Show", "summary": "<p>Maze <i>summary</i> &amp; more</p>", "premiered": "2019-05-05"},
                "tvmaze_episode": {"name": "Maze Ep", "summary": "<p>Ep summary</p>", "airdate": "2019-05-06"},
            },
        }),
    )
    .await?;
    // An empty subtitle wins over the title (`??`), and an empty title element is left out
    let empty_subtitle = recording(
        setting,
        json!({
            "title": "Sub Only",
            "subtitle": "",
            "season": 1,
            "file_path": "Sub Only/Sub Only.ts",
            "metadata": {"tmdb_episode": {"id": 77}},
        }),
    )
    .await?;

    generate(tvmaze).await?;
    generate(empty_subtitle).await?;

    disk.assert_contents(
        "library/Maze/Maze - 2019-05-06.nfo",
        format!(
            "{HEADER}<episodedetails>
    <title>Maze Ep</title>
    <showtitle>Maze</showtitle>
    <plot>Ep summary</plot>
    <aired>2019-05-06</aired>
    <runtime>25</runtime>
</episodedetails>
"
        ),
    )
    .await;
    disk.assert_contents(
        "library/Maze/tvshow.nfo",
        format!(
            "{HEADER}<tvshow>
    <title>Maze Show</title>
    <originaltitle>Maze Show</originaltitle>
    <sorttitle>Maze Show</sorttitle>
    <plot>Maze summary &amp;amp; more</plot>
    <outline>Maze summary &amp;amp; more</outline>
    <year>2019</year>
    <premiered>2019-05-05</premiered>
</tvshow>
"
        ),
    )
    .await;
    disk.assert_contents(
        "Sub Only/Sub Only.nfo",
        format!(
            "{HEADER}<episodedetails>
    <showtitle>Sub Only</showtitle>
    <season>1</season>
    <uniqueid type=\"tmdb\" default=\"true\">77</uniqueid>
</episodedetails>
"
        ),
    )
    .await;
    disk.assert_contents(
        "Sub Only/tvshow.nfo",
        format!(
            "{HEADER}<tvshow>
    <title>Sub Only</title>
    <originaltitle>Sub Only</originaltitle>
    <sorttitle>Sub Only</sorttitle>
</tvshow>
"
        ),
    )
    .await;
    Ok(())
}

#[laravel::test]
async fn routes_images_through_the_logo_proxy_when_the_setting_asks(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let id = recording(
        dvr_setting(true, true).await?,
        json!({
            "title": "Proxied",
            "file_path": "Proxied.ts",
            "metadata": {"tmdb": {"type": "movie", "poster_path": "/poster.jpg"}},
        }),
    )
    .await?;

    generate(id).await?;

    let proxied = Environment::new(app::support::url::console_root(), GeneralSettings::load().await?)
        .logo_proxy_url("https://image.tmdb.org/t/p/original/poster.jpg");
    assert!(proxied.contains("/logo-proxy/"), "{proxied}");
    let nfo = read(&disk, "Proxied.nfo").await;
    assert!(
        nfo.contains(&format!("    <thumb aspect=\"poster\">{proxied}</thumb>\n")),
        "{nfo}"
    );
    Ok(())
}

#[laravel::test]
async fn skips_without_the_setting_or_a_file(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let disabled = recording(
        dvr_setting(false, false).await?,
        json!({"title": "Off", "file_path": "library/Off/Off.mp4"}),
    )
    .await?;
    let no_file = recording(dvr_setting(true, false).await?, json!({"title": "No File"})).await?;

    generate(disabled).await?;
    generate(no_file).await?;
    generate(i64::MAX).await?;

    disk.assert_missing("library/Off/Off.nfo").await;
    let mut files = disk.all_files("");
    assert!(files.next().await.is_none(), "no NFO is written");
    Ok(())
}

#[laravel::test]
async fn leaves_an_identical_nfo_untouched(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let id = recording(
        dvr_setting(true, false).await?,
        json!({"title": "Idem", "file_path": "library/Idem/Idem.mp4", "metadata": {"tmdb": {"id": 1, "name": "Idem"}}}),
    )
    .await?;

    generate(id).await?;
    let first = disk.last_modified("library/Idem/Idem.nfo").await?;
    // Long enough that a rewrite would change the modification time
    laravel::task::sleep(Duration::from_millis(1100)).await;
    generate(id).await?;

    assert_eq!(disk.last_modified("library/Idem/Idem.nfo").await?, first);
    Ok(())
}

/// The cases `DvrRecording::isTvContent()` was tested with, and the rule type and category
/// steps.
#[laravel::test]
async fn classifies_series_like_the_vod_integration(_app: Application) -> laravel::Result<()> {
    let setting = dvr_setting(true, false).await?;
    let series_rule: i64 = db::table("dvr_recording_rules")
        .insert_get_id(
            Values::new()
                .set("user_id", setting.0)
                .set("dvr_setting_id", setting.1)
                .set("type", "series"),
            "id",
        )
        .await?;
    let cases = [
        (
            json!({"subtitle": "Extended", "epg_programme_data": {"category": "Drama"}}),
            false,
        ),
        (json!({"epg_programme_data": {"episode_num": "MV000123.0000"}}), false),
        (json!({"epg_programme_data": {"episode_num": "SH000123.0000"}}), true),
        (json!({"epg_programme_data": {"episode_num": "S01E03"}}), true),
        (json!({"epg_programme_data": {"episode_num": "1.2."}}), true),
        (json!({"metadata": {"tmdb": {"type": "tv"}}}), true),
        (json!({"season": 1, "metadata": {"tmdb": {"type": "movie"}}}), false),
        (json!({"episode": 4}), true),
        (
            json!({"epg_programme_data": {"category": "TV Movie"}, "dvr_recording_rule_id": series_rule}),
            false,
        ),
        (json!({"dvr_recording_rule_id": series_rule}), true),
        (json!({}), false),
        (json!({"epg_programme_data": {"category": " Talk "}}), true),
        (
            json!({"subtitle": "  ", "epg_programme_data": {"category": "Sports"}}),
            false,
        ),
        (
            json!({"subtitle": "Final", "epg_programme_data": {"category": "Sports"}}),
            true,
        ),
    ];

    for (attributes, expected) in cases {
        let mut attributes = attributes;
        attributes["title"] = json!("Classified");
        let id = recording(setting, attributes.clone()).await?;
        let row = Recording::query()
            .filter(Recording::id.eq(id))
            .first()
            .await?
            .expect("the recording");
        assert_eq!(row.is_tv_content().await?, expected, "{attributes}");
    }
    Ok(())
}
