//! A merged playlist serves the kinds of content each of its sources is switched on for: a login
//! on it reaches nothing else of a source, such as the live channels of one merged for its movies.

use app::dvr::scheduler::Scheduler;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

fn from_now(minutes: i64) -> Timestamp {
    Timestamp::from_second(laravel::now().timestamp().as_second() + minutes * 60).expect("a timestamp")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A source of the merged playlist, with a live channel, a movie and an episode, which records
/// its channel.
struct Source {
    playlist: i64,
    channel: i64,
    episode: i64,
}

/// Two sources and their merged playlist, with a guest: "whole" is merged whole, "movies" for its
/// movies only.
struct Merge {
    address: String,
    whole: Source,
    movies: Source,
}

async fn source(owner: i64, epg: i64, name: &str, airs_in: i64) -> laravel::Result<Source> {
    let owned = || Values::new().set("name", name).set("user_id", owner);
    let playlist = insert("playlists", owned().set("uuid", laravel::str::uuid())).await?;
    let setting = insert(
        "dvr_settings",
        Values::new()
            .set("playlist_id", playlist)
            .set("user_id", owner)
            .set("enabled", true)
            .set("default_start_early_seconds", 0)
            .set("default_end_late_seconds", 0),
    )
    .await?;
    let mut channel = 0;
    for kind in ["vod", "live"] {
        let group = format!("{name} {kind}");
        let group_id = insert(
            "groups",
            Values::new()
                .set("name", group.as_str())
                .set("name_internal", group.as_str())
                .set("type", kind)
                .set("user_id", owner)
                .set("playlist_id", playlist),
        )
        .await?;
        channel = insert(
            "channels",
            Values::new()
                .set("title", group.as_str())
                .set("name", group.as_str())
                .set("url", format!("http://203.0.113.10/{name}/{kind}.ts"))
                .set("enabled", true)
                .set("is_vod", kind == "vod")
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("group_id", group_id)
                .set("group", group.as_str())
                .set("group_internal", group.as_str()),
        )
        .await?;
    }
    let series = insert(
        "series",
        owned()
            .set("playlist_id", playlist)
            .set("enabled", true)
            .set("import_batch_no", "batch"),
    )
    .await?;
    let season = insert(
        "seasons",
        owned()
            .set("playlist_id", playlist)
            .set("series_id", series)
            .set("season_number", 1)
            .set("import_batch_no", "batch"),
    )
    .await?;
    let episode = insert(
        "episodes",
        Values::new()
            .set("title", name)
            .set("user_id", owner)
            .set("playlist_id", playlist)
            .set("series_id", series)
            .set("season_id", season)
            .set("season", 1)
            .set("import_batch_no", "batch")
            .set("episode_num", 1)
            .set("enabled", true)
            .set("url", format!("http://203.0.113.10/{name}/episode.mkv")),
    )
    .await?;
    insert(
        "dvr_recordings",
        Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", owner)
            .set("dvr_setting_id", setting)
            .set("channel_id", channel)
            .set("title", format!("{name} recording"))
            .set("status", "completed")
            .set("scheduled_start", from_now(-120))
            .set("scheduled_end", from_now(-60)),
    )
    .await?;
    let guide = insert("epg_channels", owned().set("channel_id", name).set("epg_id", epg)).await?;
    db::table("channels")
        .filter(col("id").eq(channel))
        .update(Values::new().set("epg_channel_id", guide))
        .await?;
    insert(
        "epg_programmes",
        Values::new()
            .set("epg_id", epg)
            .set("epg_channel_id", name)
            .set("title", "The Show")
            .set("start_time", from_now(airs_in))
            .set("end_time", from_now(airs_in + 60)),
    )
    .await?;
    Ok(Source {
        playlist,
        channel,
        episode,
    })
}

impl Merge {
    async fn new() -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
        )
        .await?;
        let epg = insert("epgs", Values::new().set("name", "Guide").set("user_id", owner)).await?;
        // The one merged for its movies is the first a setting is looked for in, and airs the show first
        let movies = source(owner, epg, "movies", 60).await?;
        let whole = source(owner, epg, "whole", 180).await?;
        let address = laravel::str::uuid().to_string();
        let id = insert(
            "merged_playlists",
            Values::new()
                .set("name", "Merged")
                .set("uuid", address.as_str())
                .set("user_id", owner),
        )
        .await?;
        for (source, everything) in [(&whole, true), (&movies, false)] {
            db::table("merged_playlist_playlist")
                .insert(
                    Values::new()
                        .set("merged_playlist_id", id)
                        .set("playlist_id", source.playlist)
                        .set("include_live", everything)
                        .set("include_vod", true)
                        .set("include_series", everything),
                )
                .await?;
        }
        let guest = insert(
            "playlist_auths",
            Values::new()
                .set("name", "Guest")
                .set("username", "guest")
                .set("password", "secret")
                .set("dvr_enabled", true)
                .set("user_id", owner),
        )
        .await?;
        insert(
            "authenticatables",
            Values::new()
                .set("playlist_auth_id", guest)
                .set("authenticatable_type", "merged_playlist")
                .set("authenticatable_id", id),
        )
        .await?;
        Ok(Self { address, whole, movies })
    }
}

async fn ask(app: &Application, (username, password): (&str, &str), action: &str) -> Value {
    app.post("/player_api.php")
        .json(json!({"username": username, "password": password, "action": action, "title": "The Show"}))
        .await
        .assert_ok()
        .json()
}

/// The values of one field of a listing's rows.
fn listed(rows: &Value, field: &str) -> Vec<String> {
    let rows = rows.as_array().expect("a listing");
    let mut values: Vec<String> = rows
        .iter()
        .filter_map(|row| row[field].as_str().map(str::to_owned))
        .collect();
    values.sort();
    values
}

#[laravel::test]
async fn a_sources_categories_are_those_it_is_merged_for(app: Application) -> laravel::Result<()> {
    let merge = Merge::new().await?;
    let owner = ("owner", merge.address.as_str());
    let live = ask(&app, owner, "get_live_categories").await;
    assert_eq!(listed(&live, "category_name"), ["whole live"]);
    let movies = ask(&app, owner, "get_vod_categories").await;
    assert_eq!(listed(&movies, "category_name"), ["movies vod", "whole vod"]);
    Ok(())
}

#[laravel::test]
async fn a_source_merged_for_its_movies_shares_no_recordings(app: Application) -> laravel::Result<()> {
    let (_queue, _broadcasts) = (queue::fake(), broadcast::fake());
    let merge = Merge::new().await?;
    let recordings = ask(&app, ("owner", &merge.address), "get_dvr_recordings").await;
    assert_eq!(listed(&recordings, "title"), ["whole recording"]);

    // Nor does a guest's rule on any channel record there
    ask(&app, ("guest", "secret"), "create_dvr_series_rule").await;
    let settings = GeneralSettings::load().await?;
    Scheduler {
        now: laravel::now().timestamp(),
        timezone: settings.timezone(),
        settings: &settings,
    }
    .match_and_schedule(24 * 60, None)
    .await?;
    let recorded: Vec<i64> = db::table("dvr_recordings")
        .filter(col("dvr_recording_rule_id").is_not_null())
        .pluck("channel_id")
        .await?;
    assert_eq!(recorded, [merge.whole.channel]);
    Ok(())
}

#[laravel::test]
async fn a_login_stops_only_the_episodes_it_is_served(app: Application) -> laravel::Result<()> {
    let merge = Merge::new().await?;
    let http = client::fake().with("*", json!({}));
    for (source, stops) in [(&merge.movies, false), (&merge.whole, true)] {
        let before = http.sent().len();
        app.post(format!("/api/tv/owner/{}/player-stream/stop", merge.address))
            .json(json!({"type": "series", "episode_id": source.episode, "client_id": "player"}))
            .await
            .assert_status(204);
        assert_eq!(http.sent().len() > before, stops, "{}", source.playlist);
    }
    Ok(())
}
