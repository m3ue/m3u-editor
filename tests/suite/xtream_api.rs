//! The Xtream API's reads (`/player_api.php`, `/get.php` and `/xmltv.php`): who a login is, and
//! the account, categories, listings, details and guide it answers with, in the shapes players
//! parse. Its viewer, request and DVR actions have files of their own.

use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

/// When the tests run, half an hour into the guide's "News at Noon".
const NOW: &str = "2026-12-02T12:30:00Z";
const PROVIDER: &str = "http://203.0.113.10";

fn at(time: &str) -> Timestamp {
    time.parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user's playlist, whose login is `den` and `secret`.
struct Provider {
    owner: i64,
    playlist: i64,
    uuid: String,
}

impl Provider {
    async fn new(name: &str, playlist: Values) -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", name)
                .set("email", format!("{name}@example.com"))
                .set("password", "unused")
                .set("created_at", at("2026-01-01T00:00:00Z")),
        )
        .await?;
        let uuid = laravel::str::uuid().to_string();
        let playlist = insert(
            "playlists",
            playlist
                .set("name", name)
                .set("uuid", uuid.as_str())
                .set("user_id", owner),
        )
        .await?;
        Ok(Self { owner, playlist, uuid })
    }

    async fn login(&self, morph: &str, id: i64, values: Values) -> laravel::Result<i64> {
        let auth = insert(
            "playlist_auths",
            values
                .set("name", "Den")
                .set("username", "den")
                .set("password", "secret")
                .set("user_id", self.owner),
        )
        .await?;
        insert(
            "authenticatables",
            Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", morph)
                .set("authenticatable_id", id),
        )
        .await?;
        Ok(auth)
    }

    fn item(&self) -> Values {
        Values::new()
            .set("user_id", self.owner)
            .set("playlist_id", self.playlist)
            .set("import_batch_no", "batch")
            .set("created_at", at("2026-11-01T00:00:00Z"))
    }

    async fn group(&self, name: &str, kind: &str, order: i32, parent: Option<i64>) -> laravel::Result<i64> {
        insert(
            "groups",
            self.item()
                .set("name", name)
                .set("name_internal", name)
                .set("type", kind)
                .set("sort_order", order)
                .set("parent_id", parent),
        )
        .await
    }

    async fn channel(
        &self,
        title: &str,
        group: Option<i64>,
        set: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        let channel = self
            .item()
            .set("title", title)
            .set("name", title)
            .set("url", format!("{PROVIDER}/live/u/p/{title}.ts"))
            .set("uuid", laravel::str::uuid().to_string())
            .set("group_id", group);
        insert("channels", set(channel)).await
    }

    async fn show(&self, name: &str, category: Option<i64>, enabled: bool) -> laravel::Result<i64> {
        insert(
            "series",
            self.item()
                .set("name", name)
                .set("category_id", category)
                .set("enabled", enabled),
        )
        .await
    }
}

fn enabled(channel: Values) -> Values {
    channel.set("enabled", true)
}

fn movie(channel: Values) -> Values {
    channel.set("enabled", true).set("is_vod", true)
}

/// What an action answers the `den` login with.
async fn answer(app: &Application, action: &str) -> (u16, Value) {
    let response = app
        .get(format!("/player_api.php?username=den&password=secret&action={action}"))
        .await;
    (response.status().as_u16(), response.json())
}

async fn listed(app: &Application, action: &str) -> Value {
    let (status, body) = answer(app, action).await;
    assert_eq!(status, 200, "{action}: {body}");
    body
}

/// A field of each of a listing's items.
fn field(items: &Value, key: &str) -> Vec<Value> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| item[key].clone())
        .collect()
}

#[laravel::test]
async fn an_action_needs_a_login_that_works(app: Application) -> laravel::Result<()> {
    let provider = Provider::new("owner", Values::new()).await?;
    let auth = provider.login("playlist", provider.playlist, Values::new()).await?;
    let api = "/player_api.php";

    app.get(api)
        .await
        .assert_status(422)
        .assert_json_path("message", "The username field is required. (and 1 more error)")
        .assert_json_path("errors.username.0", "The username field is required.")
        .assert_json_path("errors.password.0", "The password field is required.");
    app.get(format!("{api}?username=den&password[]=secret"))
        .await
        .assert_status(422)
        .assert_json_path("message", "The password field must be a string.");
    for login in ["username=den&password=wrong", "username=nobody&password=secret"] {
        let response = app.get(format!("{api}?{login}")).await;
        assert_eq!(response.assert_status(401).json(), json!({"error": "Unauthorized"}));
    }
    assert_eq!(
        answer(&app, "get_everything").await,
        (400, json!({"error": "Invalid action parameter"}))
    );

    // The request actions answer in their own shape
    app.get(format!("{api}?username=den&action=request_history"))
        .await
        .assert_status(422)
        .assert_json_path("error.code", "invalid_request")
        .assert_json_path("error.fields.0", "password");
    app.get(format!("{api}?username=den&password=wrong&action=request_history"))
        .await
        .assert_status(401)
        .assert_json_path("error.code", "authentication_failed");

    // As a posted form, through `get.php`, and as the playlist's owner
    let form = [("username", "den"), ("password", "secret")];
    app.post(api).form(form).await.assert_json_path("user_info.auth", 1);
    app.get("/get.php?username=den&password=secret")
        .await
        .assert_json_path("user_info.username", "den");
    let owner = format!("{api}?username=owner&password={}", provider.uuid);
    app.get(owner.as_str()).await.assert_json_path("user_info.auth", 1);
    app.get(format!("{api}?username=somebody&password={}", provider.uuid))
        .await
        .assert_status(401);

    // Neither once the login is switched off, nor once the playlist's Xtream output is
    db::table("playlist_auths")
        .filter(col("id").eq(auth))
        .update(Values::new().set("enabled", false))
        .await?;
    assert_eq!(answer(&app, "get_live_streams").await.0, 401);
    app.get(owner.as_str()).await.assert_ok();
    db::table("playlists")
        .filter(col("id").eq(provider.playlist))
        .update(Values::new().set("xapi_enabled", false))
        .await?;
    app.get(owner.as_str()).await.assert_status(401);
    Ok(())
}

#[laravel::test]
async fn the_panel_describes_the_account(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let provider = Provider::new("owner", Values::new().set("streams", 3)).await?;
    let auth = provider.login("playlist", provider.playlist, Values::new()).await?;

    let panel = listed(&app, "get_user_info").await;
    assert_eq!(
        panel["user_info"],
        json!({
            "username": "den",
            "password": "secret",
            "message": "",
            "auth": 1,
            "status": "Active",
            // The start of next year, while neither the provider nor the login has an expiry
            "exp_date": at("2027-01-01T00:00:00Z").as_second().to_string(),
            "is_trial": "0",
            "active_cons": "0",
            "created_at": at("2026-01-01T00:00:00Z").as_second().to_string(),
            "max_connections": "3",
            "allowed_output_formats": ["m3u8", "ts"],
        })
    );
    assert_eq!(
        panel["server_info"],
        json!({
            "url": "localhost",
            "port": "80",
            "https_port": "443",
            "server_protocol": "http",
            "rtmp_port": "8001",
            "timestamp_now": at(NOW).as_second(),
            "time_now": "2026-12-02 12:30:00",
            "timezone": "UTC",
            "process": true,
        })
    );
    let editor = &panel["m3u_editor"];
    assert_eq!(editor["features"], json!(["viewers", "progress"]));
    assert_eq!(editor["watch_history"], json!([]));
    assert!(
        editor["version"].is_string() && editor["client_config"].is_object(),
        "{editor}"
    );
    for action in ["panel", "get_account_info", "get_server_info", ""] {
        assert_eq!(listed(&app, action).await, panel, "{action}");
    }

    // The provider's account, with the login's own limits before it
    db::table("playlists")
        .update(Values::new().set("streams", 0).set(
            "xtream_status",
            json!({"user_info": {"exp_date": "1800000000", "max_connections": "5", "active_cons": "2"}}),
        ))
        .await?;
    let user = listed(&app, "panel").await["user_info"].clone();
    assert_eq!(
        (&user["exp_date"], &user["max_connections"], &user["active_cons"]),
        (&json!("1800000000"), &json!("5"), &json!("2"))
    );
    db::table("playlist_auths")
        .filter(col("id").eq(auth))
        .update(
            Values::new()
                .set("max_connections", 1)
                .set("expires_at", at("2026-12-31T00:00:00Z")),
        )
        .await?;
    let user = listed(&app, "panel").await["user_info"].clone();
    assert_eq!(
        (&user["exp_date"], &user["max_connections"]),
        (&json!(at("2026-12-31T00:00:00Z").as_second().to_string()), &json!("1"))
    );
    Ok(())
}

#[laravel::test]
async fn live_channels_are_listed_by_category(app: Application) -> laravel::Result<()> {
    let provider = Provider::new("owner", Values::new()).await?;
    provider.login("playlist", provider.playlist, Values::new()).await?;
    let stranger = Provider::new("stranger", Values::new()).await?;

    let sports = provider.group("Sports", "live", 1, None).await?;
    let news = provider.group("News", "live", 2, None).await?;
    let merged = provider.group("World", "live", 3, None).await?;
    let folded = provider.group("UK", "live", 4, Some(merged)).await?;
    provider.group("Empty", "live", 5, None).await?;
    let movies = provider.group("Movies", "vod", 1, None).await?;
    let (cricket, bulletin, london, loose) = (
        provider
            .channel("Cricket", Some(sports), |channel| {
                enabled(channel).set("sort", 1).set("title_custom", "Cricket HD")
            })
            .await?,
        provider
            .channel("Bulletin", Some(news), |channel| {
                enabled(channel)
                    .set("sort", 2)
                    .set("channel", 7)
                    .set("stream_id", "bulletin.us")
                    .set("stream_id_custom", "bulletin")
                    .set("logo", "http://logos.example/bulletin.png")
                    .set("catchup", "default")
                    .set("shift", 30)
            })
            .await?,
        provider
            .channel("London", Some(folded), |channel| enabled(channel).set("sort", 3))
            .await?,
        provider
            .channel("Loose", None, |channel| enabled(channel).set("sort", 4))
            .await?,
    );
    provider.channel("Off", Some(news), |channel| channel).await?;
    provider.channel("Movie", Some(movies), movie).await?;
    let theirs = stranger.group("Theirs", "live", 1, None).await?;
    stranger.channel("Theirs", Some(theirs), enabled).await?;

    let category = |id: i64, name: &str| json!({"category_id": id.to_string(), "category_name": name, "parent_id": 0});
    assert_eq!(
        listed(&app, "get_live_categories").await,
        json!([
            category(sports, "Sports"),
            category(news, "News"),
            category(merged, "World")
        ])
    );
    assert_eq!(
        listed(&app, "get_vod_categories").await,
        json!([category(movies, "Movies")])
    );

    let streams = listed(&app, "get_live_streams").await;
    assert_eq!(
        field(&streams, "stream_id"),
        [json!(cricket), json!(bulletin), json!(london), json!(loose)]
    );
    // The custom name first, and a folded group's channel under its parent
    assert_eq!(field(&streams, "name"), ["Cricket HD", "Bulletin", "London", "Loose"]);
    assert_eq!(
        field(&streams, "category_id"),
        [
            json!(sports.to_string()),
            json!(news.to_string()),
            json!(merged.to_string()),
            json!("all")
        ]
    );
    assert_eq!(
        streams[1],
        json!({
            "num": 7,
            "name": "Bulletin",
            "stream_type": "live",
            "stream_id": bulletin,
            "stream_icon": "http://logos.example/bulletin.png",
            "epg_channel_id": "bulletin",
            "added": at("2026-11-01T00:00:00Z").as_second().to_string(),
            "category_id": news.to_string(),
            "category_ids": [news],
            "tv_archive": 1,
            "tv_archive_duration": 2,
            "custom_sid": "bulletin",
            "thumbnail": "http://logos.example/bulletin.png",
            "direct_source": "",
        })
    );
    assert_eq!(
        (
            &streams[0]["num"],
            &streams[0]["stream_icon"],
            &streams[0]["tv_archive"]
        ),
        (&Value::Null, &json!("http://localhost/placeholder.png"), &json!(0))
    );

    // One category, a merged one with what's folded into it, and another user's
    for (category, expected) in [
        (news, vec![json!(bulletin)]),
        (merged, vec![json!(london)]),
        (theirs, vec![]),
    ] {
        let action = format!("get_live_streams&category_id={category}");
        assert_eq!(field(&listed(&app, &action).await, "stream_id"), expected);
    }
    assert_eq!(listed(&app, "get_live_streams&category_id=all").await, streams);
    Ok(())
}

/// Numbered in sequence, a channel keeps its number when only its category is listed.
#[laravel::test]
async fn a_category_keeps_the_playlists_numbers(app: Application) -> laravel::Result<()> {
    let numbered = Values::new()
        .set("auto_channel_increment", true)
        .set("channel_start", 100);
    let provider = Provider::new("owner", numbered).await?;
    provider.login("playlist", provider.playlist, Values::new()).await?;
    let sports = provider.group("Sports", "live", 1, None).await?;
    let news = provider.group("News", "live", 2, None).await?;
    for (order, (title, group)) in [("One", sports), ("Two", news), ("Three", news)]
        .into_iter()
        .enumerate()
    {
        let set = |channel: Values| enabled(channel).set("sort", order as i32);
        provider.channel(title, Some(group), set).await?;
    }
    assert_eq!(
        field(&listed(&app, "get_live_streams").await, "num"),
        [json!(100), json!(101), json!(102)]
    );
    let category = listed(&app, &format!("get_live_streams&category_id={news}")).await;
    assert_eq!(field(&category, "num"), [json!(101), json!(102)]);
    Ok(())
}

#[laravel::test]
async fn movies_are_listed_with_their_details(app: Application) -> laravel::Result<()> {
    let http = client::fake().prevent_stray_requests();
    let provider = Provider::new("owner", Values::new().set("auto_fetch_vod_metadata", true)).await?;
    provider.login("playlist", provider.playlist, Values::new()).await?;
    let stranger = Provider::new("stranger", Values::new()).await?;
    let group = provider.group("Movies", "vod", 1, None).await?;
    let film = provider
        .channel("Film", Some(group), |channel| {
            movie(channel)
                .set("sort", 1)
                .set("year", "1999")
                .set("container_extension", "mp4")
                .set("logo", "http://logos.example/film.png")
                .set("tmdb_id", "603")
                .set("imdb_id", "tt0133093")
                .set("last_metadata_fetch", at("2026-11-02T00:00:00Z"))
                .set(
                    "info",
                    json!({
                        "plot": "A hacker learns the truth.",
                        "genre": "Action",
                        "cast": "Keanu Reeves",
                        "rating": 8.2,
                        "vote_count": 1000,
                        "release_date": "1999-03-31T00:00:00Z",
                        "duration": "02:16:00",
                        "duration_secs": 8160,
                        "backdrop_path": ["http://logos.example/wide.jpg", ""],
                    }),
                )
        })
        .await?;
    // Rated by too few to show it
    let obscure = provider
        .channel("Obscure", None, |channel| {
            movie(channel)
                .set("sort", 2)
                .set("info", json!({"rating": 9.9, "vote_count": 3}))
        })
        .await?;
    let theirs = stranger.channel("Theirs", None, movie).await?;
    let live = provider.channel("Live", Some(group), enabled).await?;

    let movies = listed(&app, "get_vod_streams").await;
    assert_eq!(field(&movies, "stream_id"), [json!(film), json!(obscure)]);
    assert_eq!(
        movies[0],
        json!({
            "num": null,
            "name": "Film",
            "title": "Film",
            "year": 1999,
            "stream_type": "movie",
            "stream_id": film,
            "stream_icon": "http://logos.example/film.png",
            "rating": 8.2,
            "rating_5based": 0,
            "added": at("2026-11-01T00:00:00Z").as_second().to_string(),
            "category_id": group.to_string(),
            "category_ids": [group],
            "tmdb": "603",
            "tmdb_id": 603,
            "container_extension": "mp4",
            "custom_sid": "",
            "direct_source": "",
        })
    );
    assert_eq!(movies[1]["rating"], "");

    let details = listed(&app, &format!("get_vod_info&vod_id={film}")).await;
    assert_eq!(
        details["movie_data"],
        json!({
            "stream_id": film,
            "name": "Film",
            "title": "Film",
            "year": 1999,
            "added": at("2026-11-01T00:00:00Z").as_second().to_string(),
            "category_id": group.to_string(),
            "category_ids": [group],
            "container_extension": "mp4",
            "custom_sid": "",
            "direct_source": "",
        })
    );
    let info = &details["info"];
    for (key, value) in [
        ("name", json!("Film")),
        ("tmdb_id", json!(603)),
        ("imdb_id", json!("tt0133093")),
        ("cover_big", json!("http://logos.example/film.png")),
        ("backdrop_path", json!(["http://logos.example/wide.jpg"])),
        ("release_date", json!("1999-03-31")),
        ("releasedate", json!("1999-03-31")),
        ("plot", json!("A hacker learns the truth.")),
        ("cast", json!("Keanu Reeves")),
        ("genre", json!("Action")),
        ("duration", json!("02:16:00")),
        ("duration_secs", json!(8160)),
        ("rating", json!(8.2)),
    ] {
        assert_eq!(info[key], value, "{key}");
        // Some players read the details beside `info`
        assert_eq!(details[key], value, "{key}");
    }

    for id in [theirs, live] {
        assert_eq!(
            answer(&app, &format!("get_vod_info&vod_id={id}")).await,
            (404, json!({"error": "VOD not found"}))
        );
    }
    for id in ["", "&vod_id=abc"] {
        assert_eq!(answer(&app, &format!("get_vod_info{id}")).await.0, 400);
    }
    http.assert_nothing_sent();
    Ok(())
}

#[laravel::test]
async fn series_are_listed_with_their_episodes(app: Application) -> laravel::Result<()> {
    let provider = Provider::new("owner", Values::new()).await?;
    provider.login("playlist", provider.playlist, Values::new()).await?;
    let stranger = Provider::new("stranger", Values::new()).await?;
    let drama = insert(
        "categories",
        provider.item().set("name", "Drama").set("name_internal", "Drama"),
    )
    .await?;
    let show = provider.show("Show", Some(drama), true).await?;
    db::table("series")
        .filter(col("id").eq(show))
        .update(
            Values::new()
                .set("sort", 1)
                .set("cover", "http://logos.example/show.jpg")
                .set("plot", "A chemistry teacher.")
                .set("release_date", "2008-01-20")
                .set("rating", "9")
                .set("tmdb_id", "1396")
                .set("imdb_id", "tt0903747")
                .set("backdrop_path", json!(["http://logos.example/back.jpg"])),
        )
        .await?;
    let bare = provider.show("Bare", None, true).await?;
    let off = provider.show("Off", Some(drama), false).await?;
    let theirs = stranger.show("Theirs", None, true).await?;
    let season = insert(
        "seasons",
        provider
            .item()
            .set("name", "Season 1")
            .set("season_number", 1)
            .set("episode_count", 2)
            .set("series_id", show),
    )
    .await?;
    let mut episodes = Vec::new();
    for number in [2, 1] {
        let episode = provider
            .item()
            .set("title", format!("Part {number}"))
            .set("episode_num", number)
            .set("season", 1)
            .set("series_id", show)
            .set("season_id", season)
            .set("container_extension", "mkv")
            .set("plot", format!("Plot {number}"))
            .set("info", json!({"duration": "00:58:00", "rating": 8}))
            .set("url", format!("{PROVIDER}/series/u/p/{number}.mkv"));
        episodes.insert(0, insert("episodes", episode).await?);
    }

    assert_eq!(
        listed(&app, "get_series_categories").await,
        json!([{"category_id": drama.to_string(), "category_name": "Drama", "parent_id": 0}])
    );
    let series = listed(&app, "get_series").await;
    assert_eq!(field(&series, "series_id"), [json!(show), json!(bare)]);
    assert_eq!(
        series[0],
        json!({
            "num": 1,
            "name": "Show",
            "series_id": show,
            "cover": "http://logos.example/show.jpg",
            "plot": "A chemistry teacher.",
            "cast": "",
            "director": "",
            "genre": "",
            "releaseDate": "2008-01-20",
            "last_modified": "",
            "rating": "9",
            "rating_5based": 4.5,
            "backdrop_path": ["http://logos.example/back.jpg"],
            "tmdb": "1396",
            "tmdb_id": 1396,
            "youtube_trailer": "",
            "episode_run_time": "0",
            "mpaa_rating": "",
            "category_id": drama.to_string(),
            "category_ids": [drama],
        })
    );
    assert_eq!(series[1]["category_id"], "all");
    let category = listed(&app, &format!("get_series&category_id={drama}")).await;
    assert_eq!(field(&category, "series_id"), [json!(show)]);

    let details = listed(&app, &format!("get_series_info&series_id={show}")).await;
    assert_eq!(details["info"]["name"], "Show");
    assert_eq!(details["info"]["imdb_id"], "tt0903747");
    assert_eq!(details["seasons"][0]["name"], "Season 1");
    assert_eq!(details["seasons"][0]["episode_count"], 2);
    let first = &details["episodes"]["1"];
    assert_eq!(
        field(first, "id"),
        [json!(episodes[0].to_string()), json!(episodes[1].to_string())]
    );
    assert_eq!(field(first, "episode_num"), [json!(1), json!(2)]);
    assert_eq!(field(first, "title"), ["Part 1", "Part 2"]);
    assert_eq!(first[0]["container_extension"], "mkv");
    assert_eq!(
        (&first[0]["info"]["plot"], &first[0]["info"]["duration"]),
        (&json!("Plot 1"), &json!("00:58:00"))
    );
    // Never the provider's URL, which holds its login
    assert!(!details.to_string().contains(PROVIDER), "{details}");

    for id in [off, theirs] {
        assert_eq!(
            answer(&app, &format!("get_series_info&series_id={id}")).await,
            (404, json!({"error": "Series not found or not enabled"}))
        );
    }
    assert_eq!(answer(&app, "get_series_info").await.0, 400);
    Ok(())
}

/// A guide with one channel, `noon`, and its programmes (their start, hours and title).
async fn guide(owner: i64, programmes: &[(&str, i64, &str)]) -> laravel::Result<i64> {
    let uuid = laravel::str::uuid();
    let epg = insert(
        "epgs",
        Values::new()
            .set("name", "Guide")
            .set("uuid", uuid)
            .set("status", "completed")
            .set("is_cached", true)
            .set("user_id", owner),
    )
    .await?;
    let directory = app::support::storage::local_disk().join(format!("epg-cache/{uuid}/v2"));
    std::fs::create_dir_all(&directory)?;
    std::fs::write(directory.join("metadata.json"), json!({"cache_created": 1}).to_string())?;
    let store = rusqlite::Connection::open(directory.join("programmes.sqlite")).expect("a programme store");
    store
        .execute_batch(
            "CREATE TABLE programmes (channel_id TEXT NOT NULL, date TEXT NOT NULL, start_ts INTEGER NOT NULL, stop_ts INTEGER, data TEXT NOT NULL)",
        )
        .expect("its table");
    for (start, hours, title) in programmes {
        let from = at(start).as_second();
        let data = json!({"title": title, "desc": format!("{title}.")}).to_string();
        store
            .execute(
                "INSERT INTO programmes VALUES ('noon', ?1, ?2, ?3, ?4)",
                rusqlite::params![&start[..10], from, from + hours * 3600, data],
            )
            .expect("a programme");
    }
    insert(
        "epg_channels",
        Values::new()
            .set("name", "noon")
            .set("channel_id", "noon")
            .set("epg_id", epg)
            .set("user_id", owner),
    )
    .await
}

fn base64(text: &str) -> String {
    app::support::hash::base64_encode(text.as_bytes())
}

#[laravel::test]
async fn the_guide_is_read_for_the_login_s_channels(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _http = client::fake();
    let provider = Provider::new("owner", Values::new()).await?;
    provider.login("playlist", provider.playlist, Values::new()).await?;
    let stranger = Provider::new("stranger", Values::new()).await?;
    let programmes = [
        ("2026-12-02T10:00:00Z", 2, "Morning"),
        ("2026-12-02T12:00:00Z", 1, "News at Noon"),
        ("2026-12-02T13:00:00Z", 1, "Quiz"),
        ("2026-12-03T00:00:00Z", 1, "Midnight"),
    ];
    let mapped = guide(provider.owner, &programmes).await?;
    let noon = provider
        .channel("Noon", None, |channel| {
            enabled(channel).set("epg_channel_id", mapped).set("catchup", "default")
        })
        .await?;
    let unmapped = provider.channel("Unmapped", None, enabled).await?;
    // Read an hour later than the guide has it
    let later = provider
        .channel("Later", None, |channel| {
            enabled(channel).set("epg_channel_id", mapped).set("tvg_shift", "1")
        })
        .await?;
    let theirs = stranger
        .channel("Theirs", None, |channel| enabled(channel).set("epg_channel_id", mapped))
        .await?;

    // On now and next, in plain text
    let short = listed(&app, &format!("get_short_epg&stream_id={noon}")).await;
    let listings = &short["epg_listings"];
    assert_eq!(field(listings, "title"), ["News at Noon", "Quiz", "Midnight"]);
    let first = &listings[0];
    for (key, value) in [
        ("start", json!("2026-12-02 12:00:00")),
        ("end", json!("2026-12-02 13:00:00")),
        ("description", json!("News at Noon.")),
        ("channel_id", json!("noon")),
        (
            "start_timestamp",
            json!(at("2026-12-02T12:00:00Z").as_second().to_string()),
        ),
        (
            "stop_timestamp",
            json!(at("2026-12-02T13:00:00Z").as_second().to_string()),
        ),
        ("has_archive", json!(0)),
    ] {
        assert_eq!(first[key], value, "{key}");
    }
    let limited = listed(&app, &format!("get_short_epg&stream_id={noon}&limit=1")).await;
    assert_eq!(field(&limited["epg_listings"], "title"), ["News at Noon"]);
    let shifted = listed(&app, &format!("get_short_epg&stream_id={later}&limit=1")).await;
    assert_eq!(shifted["epg_listings"][0]["title"], "Morning");
    assert_eq!(shifted["epg_listings"][0]["end"], "2026-12-02 13:00:00");

    // The whole table, in Base64, what has aired marked as recorded where there's catchup
    let table = listed(&app, &format!("get_simple_data_table&stream_id={noon}")).await;
    let listings = &table["epg_listings"];
    assert_eq!(
        field(listings, "title"),
        ["Morning", "News at Noon", "Quiz", "Midnight"].map(base64)
    );
    assert_eq!(field(listings, "has_archive"), [json!(1), json!(0), json!(0), json!(0)]);

    // Many channels' day, its gaps filled
    let ids = format!("{noon},{unmapped},{theirs}");
    let batch = listed(&app, &format!("get_epg_batch&stream_ids={ids}&date=2026-12-02")).await;
    let titles = field(&batch[noon.to_string()]["epg_listings"], "title");
    let filler = json!(base64("Noon"));
    assert_eq!(titles.iter().filter(|title| **title != filler).count(), 4, "{titles:?}");
    // Ten hours before "Morning", ten between "Quiz" and "Midnight", then the next day's 23
    assert_eq!(
        titles.iter().filter(|title| **title == filler).count(),
        43,
        "{titles:?}"
    );
    for id in [unmapped, theirs] {
        assert_eq!(batch[id.to_string()], json!({"epg_listings": []}));
    }

    for action in ["get_short_epg", "get_simple_data_table"] {
        assert_eq!(
            answer(&app, &format!("{action}&stream_id={theirs}")).await,
            (404, json!({"error": "Channel not found"}))
        );
        assert_eq!(
            listed(&app, &format!("{action}&stream_id={unmapped}")).await,
            json!({"epg_listings": []})
        );
        assert_eq!(answer(&app, action).await.0, 400);
    }
    assert_eq!(answer(&app, "get_epg_batch").await.0, 400);
    Ok(())
}

/// A custom playlist lists its own groups (its tags), then its other channels' provider groups.
#[laravel::test]
async fn a_custom_playlist_lists_its_own_groups(app: Application) -> laravel::Result<()> {
    let provider = Provider::new("owner", Values::new()).await?;
    let uuid = laravel::str::uuid().to_string();
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Den")
            .set("uuid", uuid.as_str())
            .set("user_id", provider.owner),
    )
    .await?;
    provider.login("custom_playlist", custom, Values::new()).await?;
    let news = provider.group("News", "live", 1, None).await?;
    let mut channels = Vec::new();
    for (order, title) in ["Tagged", "Untagged", "Left out"].into_iter().enumerate() {
        let set = |channel: Values| enabled(channel).set("sort", order as i32);
        let channel = provider.channel(title, Some(news), set).await?;
        if title != "Left out" {
            let row = Values::new()
                .set("channel_id", channel)
                .set("custom_playlist_id", custom)
                .set("channel_number", (order == 0).then_some(42));
            db::table("channel_custom_playlist").insert(row).await?;
        }
        channels.push(channel);
    }
    let tag = insert(
        "tags",
        Values::new()
            .set("name", json!({"en": "Favorites"}))
            .set("slug", json!({"en": "favorites"}))
            .set("type", uuid.as_str())
            .set("order_column", 1),
    )
    .await?;
    for (morph, id) in [("custom_playlist", custom), ("App\\Models\\Channel", channels[0])] {
        let row = Values::new()
            .set("tag_id", tag)
            .set("taggable_type", morph)
            .set("taggable_id", id);
        db::table("taggables").insert(row).await?;
    }

    let fallback = 800_000_000 + news;
    assert_eq!(
        listed(&app, "get_live_categories").await,
        json!([
            {"category_id": tag.to_string(), "category_name": "Favorites", "parent_id": 0},
            {"category_id": fallback.to_string(), "category_name": "News", "parent_id": 0},
        ])
    );
    let streams = listed(&app, "get_live_streams").await;
    let mut listed_ids = field(&streams, "stream_id");
    listed_ids.sort_by_key(|id| id.as_i64());
    assert_eq!(listed_ids, [json!(channels[0]), json!(channels[1])]);
    for (category, channel, number) in [(tag, channels[0], json!(42)), (fallback, channels[1], Value::Null)] {
        let streams = listed(&app, &format!("get_live_streams&category_id={category}")).await;
        assert_eq!(field(&streams, "stream_id"), [json!(channel)]);
        assert_eq!(streams[0]["num"], number);
        assert_eq!(streams[0]["category_id"], category.to_string());
    }
    Ok(())
}

/// An alias's own login lists only the groups it picks, by its own order.
#[laravel::test]
async fn an_alias_lists_only_the_groups_it_picks(app: Application) -> laravel::Result<()> {
    let provider = Provider::new("owner", Values::new()).await?;
    let mut groups = Vec::new();
    for (order, name) in ["News", "Sports", "Kids"].into_iter().enumerate() {
        let group = provider.group(name, "live", order as i32, None).await?;
        let set = |channel: Values| enabled(channel).set("group", name).set("group_internal", name);
        provider.channel(&format!("{name} One"), Some(group), set).await?;
        groups.push(group);
    }
    insert(
        "playlist_aliases",
        Values::new()
            .set("name", "Alias")
            .set("uuid", laravel::str::uuid().to_string())
            .set("playlist_id", provider.playlist)
            .set("username", "den")
            .set("password", "secret")
            .set("group_filter", json!({"selected_groups": ["Sports", "Kids"]}))
            .set("user_id", provider.owner),
    )
    .await?;
    let categories = listed(&app, "get_live_categories").await;
    assert_eq!(field(&categories, "category_name"), ["Sports", "Kids"]);
    let streams = listed(&app, "get_live_streams").await;
    assert_eq!(field(&streams, "name"), ["Sports One", "Kids One"]);
    let hidden = listed(&app, &format!("get_live_streams&category_id={}", groups[0])).await;
    assert_eq!(hidden, json!([]));
    Ok(())
}

#[laravel::test]
async fn get_php_and_xmltv_php_serve_the_logins_playlist(app: Application) -> laravel::Result<()> {
    let provider = Provider::new("owner", Values::new().set("dummy_epg", true)).await?;
    provider.login("playlist", provider.playlist, Values::new()).await?;
    let news = provider.channel("News", None, enabled).await?;

    let login = "username=den&password=secret";
    let m3u = app.get(format!("/get.php?{login}&action=m3u_plus")).await;
    let body = m3u.assert_ok().text();
    assert!(body.starts_with("#EXTM3U"), "{body}");
    assert!(
        body.contains(&format!("http://localhost/live/den/secret/{news}.ts")),
        "{body}"
    );

    let guide = app.get(format!("/xmltv.php?{login}")).await;
    let body = guide.assert_ok().text();
    assert!(
        body.contains("<tv ") && body.contains("<display-name>News</display-name>"),
        "{body}"
    );
    app.get("/xmltv.php?username=den&password=wrong")
        .await
        .assert_status(401);
    app.get("/xmltv.php").await.assert_status(422);
    Ok(())
}
