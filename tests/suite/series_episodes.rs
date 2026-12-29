//! What a provider's `get_series_info` saves of its episodes' ids (`series_metadata::sync()`), and
//! the ids the M3U, STRM filenames and NFOs give them.

use app::media::series_metadata::{self, Options};
use app::media::vod_metadata::Xtream;
use app::playlist::import::provider::Throttle;
use app::playlist::strm_sync::{SeriesOptions, sync_series};
use laravel::db::{self, Json, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

/// An Xtream series with a provider id, in a category: its playlist's and its own id.
async fn series() -> laravel::Result<(i64, i64)> {
    let user: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "unused"),
            "id",
        )
        .await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user),
            "id",
        )
        .await?;
    let category: i64 = db::table("categories")
        .insert_get_id(
            Values::new()
                .set("name", "Anime")
                .set("name_internal", "Anime")
                .set("user_id", user)
                .set("playlist_id", playlist),
            "id",
        )
        .await?;
    let series = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Show")
                .set("import_batch_no", "batch")
                .set("user_id", user)
                .set("playlist_id", playlist)
                .set("category_id", category)
                .set("source_series_id", 7)
                .set("enabled", true),
            "id",
        )
        .await?;
    Ok((playlist, series))
}

/// Fetches the series from a provider listing these episodes, in a season with TMDB id 900.
async fn import((playlist, series): (i64, i64), episodes: Value, preserve: bool) -> laravel::Result<()> {
    let _provider = client::fake().with(
        "provider.test/*",
        json!({
            "seasons": [{"season_number": 1, "name": "Season 1", "tmdb": 900}],
            "info": {"name": "Show"},
            "episodes": {"1": episodes},
        }),
    );
    let options = Options {
        playlist_id: playlist,
        user_id: db::table("playlists")
            .filter(col("id").eq(playlist))
            .value("user_id")
            .await?,
        total: 1,
        xtream: Some(Xtream {
            server: "http://provider.test".into(),
            username: "user".into(),
            password: "pass".into(),
            fallback_urls: Vec::new(),
            user_agent: "Test".into(),
            verify_tls: true,
            retry_limit: 1,
            reach_private: true,
        }),
        throttle: Throttle::default(),
        preserve_series_metadata: preserve,
        overwrite_existing: true,
        series_ids: Some(vec![series]),
        ..Options::default()
    };
    let outcome = series_metadata::sync(&options, &TimeZone::UTC).await?;
    assert_eq!(outcome.succeeded_ids, Some(vec![series]));
    Ok(())
}

fn episode(id: i64, info: Value) -> Value {
    json!({
        "id": id.to_string(),
        "episode_num": id,
        "title": format!("Episode {id}"),
        "container_extension": "mkv",
        "info": info,
    })
}

async fn info(source_id: i64) -> laravel::Result<Value> {
    let Json(info): Json<Value> = db::table("episodes")
        .filter(col("source_episode_id").eq(source_id))
        .value("info")
        .await?
        .or_abort(404)?;
    Ok(info)
}

// Issue #2000: an episode without a TMDB id took its season's, and its TVDB id was dropped
#[laravel::test]
async fn an_episode_keeps_its_own_ids_and_never_its_seasons(_app: Application) -> laravel::Result<()> {
    let show = series().await?;
    let listed = json!([
        episode(1, json!({"tmdb_id": 101, "tvdb_id": 201})),
        episode(2, json!({"plot": "No ids"})),
    ]);

    // The same on a repeated import
    for preserve in [false, false, true] {
        import(show, listed.clone(), preserve).await?;
        let (first, second) = (info(1).await?, info(2).await?);
        assert_eq!((&first["tmdb_id"], &first["tvdb_id"]), (&json!(101), &json!(201)));
        assert_eq!(second["tmdb_id"], Value::Null);
        assert_eq!(second.get("tvdb_id"), None);
    }
    Ok(())
}

// A season's id saved before the fix goes on the next import, though local metadata is kept;
// an id of the episode's own stays
#[laravel::test]
async fn a_seasons_id_saved_earlier_is_not_kept_as_a_local_edit(_app: Application) -> laravel::Result<()> {
    let show = series().await?;
    let listed = json!([episode(1, json!({})), episode(2, json!({}))]);
    import(show, listed.clone(), false).await?;
    for (id, tmdb) in [(1, 900), (2, 555)] {
        db::table("episodes")
            .filter(col("source_episode_id").eq(id))
            .update(Values::new().set("info", Json(json!({"tmdb_id": tmdb, "plot": "Mine"}))))
            .await?;
    }

    import(show, listed, true).await?;
    let (first, second) = (info(1).await?, info(2).await?);
    assert_eq!((&first["tmdb_id"], &first["plot"]), (&Value::Null, &json!("Mine")));
    assert_eq!((&second["tmdb_id"], &second["plot"]), (&json!(555), &json!("Mine")));
    Ok(())
}

// An episode without an id of its own took its series' in all three
#[laravel::test]
async fn the_m3u_and_strm_files_never_give_an_episode_its_series_ids(app: Application) -> laravel::Result<()> {
    let show = series().await?;
    import(
        show,
        json!([
            episode(1, json!({})),
            episode(2, json!({"tmdb_id": 102, "tvdb_id": 202})),
            episode(3, json!({}))
        ]),
        false,
    )
    .await?;
    let (playlist, series) = show;
    db::table("series")
        .filter(col("id").eq(series))
        .update(
            Values::new()
                .set("tmdb_id", 700)
                .set("tvdb_id", 800)
                .set("imdb_id", "tt900")
                .set("metadata", Json(json!({"tmdb_id": 700}))),
        )
        .await?;
    db::table("episodes")
        .filter(col("series_id").eq(series))
        .update(Values::new().set("enabled", true))
        .await?;
    // Matched on TMDB
    db::table("episodes")
        .filter(col("source_episode_id").eq(3))
        .update(Values::new().set("tmdb_id", 103))
        .await?;
    db::table("playlists")
        .filter(col("id").eq(playlist))
        .update(Values::new().set("include_series_in_m3u", true))
        .await?;
    let (uuid, user_id): (laravel::str::Uuid, i64) = db::table("playlists")
        .filter(col("id").eq(playlist))
        .select(["uuid", "user_id"])
        .first()
        .await?
        .or_abort(404)?;

    let m3u = app.get(format!("/{uuid}/playlist.m3u")).await.assert_ok().text();
    assert!(m3u.contains("Episode 1"), "{m3u}");
    let ids: Vec<&str> = m3u
        .split("tmdb-id=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert_eq!(ids, ["102", "103"]);

    let root = std::env::temp_dir().join(laravel::str::uuid().to_string());
    std::fs::create_dir_all(&root)?;
    let options: SeriesOptions = serde_json::from_value(json!({
        "playlist_id": playlist,
        "user_id": user_id,
        "global_setting_id": 1,
        "stream_file_settings": {"1": {
            "enabled": true,
            "sync_location": root.display().to_string(),
            "url_type": "original",
            "path_structure": [],
            "filename_metadata": ["tmdb_id"],
            "generate_nfo": true,
        }},
        "proxy_url_prefix": "http://203.0.113.10/",
    }))?;
    sync_series(&options, &TimeZone::UTC).await?;
    let mut files: Vec<String> = std::fs::read_dir(&root)?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    files.sort();
    let mut nfo_ids = Vec::new();
    for file in files
        .iter()
        .filter(|file| file.ends_with(".nfo") && *file != "tvshow.nfo")
    {
        let nfo = std::fs::read_to_string(root.join(file))?;
        nfo_ids.push(
            nfo.lines()
                .filter(|line| line.contains("<uniqueid"))
                .map(|line| line.trim().to_owned())
                .collect::<Vec<_>>(),
        );
    }
    std::fs::remove_dir_all(root)?;
    files.retain(|file| file.ends_with(".strm"));
    assert_eq!(
        files,
        [
            "S01E01 - Episode 1.strm",
            "S01E02 - Episode 2 [tmdb-102].strm",
            "S01E03 - Episode 3 [tmdb-103].strm"
        ]
    );
    assert_eq!(
        nfo_ids,
        [
            vec![],
            vec![
                r#"<uniqueid type="tmdb" default="true">102</uniqueid>"#.to_owned(),
                r#"<uniqueid type="tvdb">202</uniqueid>"#.to_owned(),
            ],
            vec![r#"<uniqueid type="tmdb" default="true">103</uniqueid>"#.to_owned()],
        ]
    );
    Ok(())
}

// A show without ids took its first episode's, so its folder named another title
#[laravel::test]
async fn a_show_folder_never_takes_an_episodes_id(_app: Application) -> laravel::Result<()> {
    let show = series().await?;
    import(show, json!([episode(1, json!({"tmdb_id": 101}))]), false).await?;
    let (playlist, series) = show;
    db::table("episodes")
        .filter(col("series_id").eq(series))
        .update(Values::new().set("enabled", true).set("tmdb_id", 101))
        .await?;
    let user_id: i64 = db::table("playlists")
        .filter(col("id").eq(playlist))
        .value("user_id")
        .await?
        .expect("the playlist");
    let root = std::env::temp_dir().join(laravel::str::uuid().to_string());
    std::fs::create_dir_all(&root)?;
    let options: SeriesOptions = serde_json::from_value(json!({
        "playlist_id": playlist,
        "user_id": user_id,
        "global_setting_id": 1,
        "stream_file_settings": {"1": {
            "enabled": true,
            "sync_location": root.display().to_string(),
            "url_type": "original",
            "path_structure": ["series"],
            "filename_metadata": ["tmdb_id"],
            "tmdb_id_apply_to": "both",
        }},
        "proxy_url_prefix": "http://203.0.113.10/",
    }))?;
    sync_series(&options, &TimeZone::UTC).await?;
    let written = root.join("Show/S01E01 - Episode 1 [tmdb-101].strm").is_file();
    std::fs::remove_dir_all(root)?;
    assert!(written);
    Ok(())
}
