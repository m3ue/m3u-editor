//! The stream URLs players open (`/live`, `/movie`, `/series`, `/timeshift` and the short
//! `/{username}/{password}/{id}`): whose items a login plays, and where each is sent, to its
//! provider or, through the proxy, to a stream opened as its playlist has it.

use laravel::db::{self, Values, col};
use laravel::http::client::{self, HttpFake};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const PROVIDER: &str = "http://203.0.113.10";

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user's playlist, whose login is `den` and `secret`.
struct Provider {
    owner: i64,
    playlist: i64,
    uuid: String,
    auth: i64,
}

impl Provider {
    async fn new(playlist: Values) -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused")
                .set("permissions", json!(["use_proxy"])),
        )
        .await?;
        let uuid = laravel::str::uuid().to_string();
        let playlist = insert(
            "playlists",
            playlist
                .set("name", "Provider")
                .set("uuid", uuid.as_str())
                .set("user_id", owner),
        )
        .await?;
        let auth = login(owner, "playlist", playlist, "den").await?;
        Ok(Self {
            owner,
            playlist,
            uuid,
            auth,
        })
    }

    fn item(&self) -> Values {
        Values::new()
            .set("user_id", self.owner)
            .set("playlist_id", self.playlist)
            .set("import_batch_no", "batch")
    }

    async fn channel(&self, title: &str, set: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        let channel = self
            .item()
            .set("title", title)
            .set("name", title)
            .set("url", format!("{PROVIDER}/live/u/p/{title}.ts"))
            .set("enabled", true);
        insert("channels", set(channel)).await
    }

    async fn episode(&self) -> laravel::Result<(i64, i64)> {
        let series = insert("series", self.item().set("name", "Show").set("enabled", true)).await?;
        let season = insert(
            "seasons",
            self.item()
                .set("name", "Season 1")
                .set("season_number", 1)
                .set("series_id", series),
        )
        .await?;
        let episode = insert(
            "episodes",
            self.item()
                .set("title", "Pilot")
                .set("episode_num", 1)
                .set("season", 1)
                .set("series_id", series)
                .set("season_id", season)
                .set("url", format!("{PROVIDER}/series/u/p/1.mkv")),
        )
        .await?;
        Ok((series, episode))
    }

    async fn update(&self, values: Values) -> laravel::Result<()> {
        db::table("playlists")
            .filter(col("id").eq(self.playlist))
            .update(values)
            .await?;
        Ok(())
    }
}

async fn login(owner: i64, morph: &str, playlist: i64, username: &str) -> laravel::Result<i64> {
    let auth = insert(
        "playlist_auths",
        Values::new()
            .set("name", username)
            .set("username", username)
            .set("password", "secret")
            .set("user_id", owner),
    )
    .await?;
    insert(
        "authenticatables",
        Values::new()
            .set("playlist_auth_id", auth)
            .set("authenticatable_type", morph)
            .set("authenticatable_id", playlist),
    )
    .await?;
    Ok(auth)
}

/// A proxy that opens `stream-1` and has none open yet.
fn proxy() -> HttpFake {
    client::fake()
        .with("*/streams/by-metadata*", json!({"matching_streams": []}))
        .with("*/streams", json!({"stream_id": "stream-1"}))
        .with("*/transcode", json!({"stream_id": "transcoded-1"}))
}

/// What the proxy was asked to open.
fn opened(http: &HttpFake) -> Vec<Value> {
    http.sent()
        .iter()
        .filter(|request| request.url().ends_with("/streams") || request.url().ends_with("/transcode"))
        .map(|request| request.json().expect("a JSON payload"))
        .collect()
}

async fn assert_refused(app: &Application, url: &str) {
    let response = app.get(url).await;
    assert_eq!(
        (response.status().as_u16(), response.json()),
        (403, json!({"error": "Unauthorized or stream not found"})),
        "{url}"
    );
}

#[laravel::test]
async fn a_login_plays_its_own_playlists_items(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let provider = Provider::new(Values::new()).await?;
    let news = provider.channel("News", |channel| channel).await?;
    let custom_url = format!("{PROVIDER}/backup/news.ts");
    let moved = provider
        .channel("Moved", |channel| channel.set("url_custom", custom_url.as_str()))
        .await?;
    let movie = provider
        .channel("Movie", |channel| {
            channel
                .set("is_vod", true)
                .set("url", format!("{PROVIDER}/movie/u/p/1.mkv"))
        })
        .await?;
    let (series, episode) = provider.episode().await?;

    let plays = |path: String, url: String| {
        let app = &app;
        async move {
            app.get(path).await.assert_redirect_to(url);
        }
    };
    let live = format!("{PROVIDER}/live/u/p/News.ts");
    plays(format!("/live/den/secret/{news}.ts"), live.clone()).await;
    plays(format!("/live/den/secret/{news}"), live.clone()).await;
    plays(format!("/den/secret/{news}.m3u8"), live.clone()).await;
    plays(format!("/live/owner/{}/{news}.ts", provider.uuid), live).await;
    plays(format!("/live/den/secret/{moved}.ts"), custom_url).await;
    let film = format!("{PROVIDER}/movie/u/p/1.mkv");
    plays(format!("/movie/den/secret/{movie}.mkv"), film.clone()).await;
    plays(format!("/den/secret/{movie}"), film).await;
    let pilot = format!("{PROVIDER}/series/u/p/1.mkv");
    plays(format!("/series/den/secret/{episode}.mkv"), pilot.clone()).await;
    plays(format!("/series/owner/{}/{episode}.mkv", provider.uuid), pilot).await;
    http.assert_nothing_sent();

    // Not with a wrong login, nor another playlist's items, nor ones switched off
    for path in [
        format!("/live/den/wrong/{news}.ts"),
        format!("/movie/den/wrong/{movie}.mkv"),
        format!("/series/den/wrong/{episode}.mkv"),
        format!("/live/somebody/{}/{news}.ts", provider.uuid),
        "/live/den/secret/999999999.ts".into(),
    ] {
        assert_refused(&app, &path).await;
    }
    let other = insert(
        "playlists",
        Values::new()
            .set("name", "Other")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", provider.owner),
    )
    .await?;
    login(provider.owner, "playlist", other, "other").await?;
    for path in [
        format!("/live/other/secret/{news}.ts"),
        format!("/other/secret/{news}.ts"),
        format!("/movie/other/secret/{movie}.mkv"),
        format!("/series/other/secret/{episode}.mkv"),
        format!("/timeshift/other/secret/60/2026-12-01:12-00/{news}.ts"),
    ] {
        assert_refused(&app, &path).await;
    }
    for (table, id) in [("channels", news), ("series", series)] {
        db::table(table)
            .filter(col("id").eq(id))
            .update(Values::new().set("enabled", false))
            .await?;
    }
    assert_refused(&app, &format!("/live/den/secret/{news}.ts")).await;
    assert_refused(&app, &format!("/series/den/secret/{episode}.mkv")).await;

    for path in ["/live/den/secret/abc.ts", "/den/secret/abc"] {
        let response = app.get(path).await;
        assert_eq!(
            response.assert_status(400).json(),
            json!({"error": "Invalid stream ID"}),
            "{path}"
        );
    }
    app.get("/den/secret/999999999")
        .await
        .assert_status(404)
        .assert_json_path("error", "Stream not found");
    Ok(())
}

/// Catchup asks the provider for its archive, in the provider's own time.
#[laravel::test]
async fn catchup_plays_the_providers_archive(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new().set("server_timezone", "Europe/Paris")).await?;
    let news = provider
        .channel("News", |channel| channel.set("catchup", "default"))
        .await?;
    let bare = provider
        .channel("Bare", |channel| channel.set("catchup_channel_id", news))
        .await?;

    let archive = format!("{PROVIDER}/timeshift/u/p/60/2026-12-01:13-00/News.ts");
    for path in [
        format!("/timeshift/den/secret/60/2026-12-01:12-00/{news}.ts"),
        // Its seconds dropped, and a Unix time
        format!("/timeshift/den/secret/60/2026-12-01:12-00-30/{news}.ts"),
        format!("/timeshift/den/secret/60/1796126400/{news}.ts"),
        // Another channel's archive linked as its own
        format!("/timeshift/den/secret/60/2026-12-01:12-00/{bare}.ts"),
        // As the M3U's `catchup-source` asks
        format!("/live/den/secret/{news}.ts?utc=1796126400&lutc=1796130000"),
    ] {
        app.get(path)
            .await
            .assert_redirect_to(archive.as_str())
            .assert_header_contains("cache-control", "max-age=3600");
    }
    assert_refused(&app, &format!("/timeshift/den/wrong/60/2026-12-01:12-00/{news}.ts")).await;
    app.get("/timeshift/den/secret/60/2026-12-01:12-00/abc.ts")
        .await
        .assert_status(400);
    Ok(())
}

/// Through the proxy, a stream is opened with its playlist's headers and the login's limits.
#[laravel::test]
async fn a_proxied_stream_is_opened_as_its_playlist_has_it(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(
        Values::new()
            .set("enable_proxy", true)
            .set("user_agent", "Provider Agent")
            .set(
                "custom_headers",
                json!([{"header": "Referer", "value": "http://portal.example/"}]),
            ),
    )
    .await?;
    let news = provider.channel("News", |channel| channel).await?;
    let backup = provider.channel("Backup", |channel| channel).await?;
    insert(
        "channel_failovers",
        Values::new()
            .set("channel_id", news)
            .set("channel_failover_id", backup)
            .set("user_id", provider.owner)
            .set("sort", 1),
    )
    .await?;
    let (_, episode) = provider.episode().await?;

    let http = proxy();
    app.get(format!("/live/den/secret/{news}.ts?client_id=tv-1"))
        .await
        .assert_redirect_to("http://localhost/m3u-proxy/stream/stream-1?username=den&client_id=tv-1");
    let payload = opened(&http).remove(0);
    assert_eq!(payload["url"], format!("{PROVIDER}/live/u/p/News.ts"));
    assert_eq!(
        payload["failover_urls"],
        json!([format!("{PROVIDER}/live/u/p/Backup.ts")])
    );
    assert_eq!(payload["user_agent"], "Provider Agent");
    assert_eq!(payload["headers"], json!({"Referer": "http://portal.example/"}));
    let metadata = &payload["metadata"];
    assert_eq!(metadata["playlist_uuid"], provider.uuid);
    assert_eq!(metadata["original_channel_id"], news);
    assert_eq!(metadata["playlist_auth_id"], provider.auth.to_string());
    drop(http);

    let http = proxy();
    app.get(format!("/series/den/secret/{episode}.mkv"))
        .await
        .assert_redirect_to("http://localhost/m3u-proxy/stream/stream-1?username=den");
    let payload = opened(&http).remove(0);
    assert_eq!(payload["url"], format!("{PROVIDER}/series/u/p/1.mkv"));
    assert_eq!(payload["metadata"]["type"], "episode");
    drop(http);

    // One already open is shared
    let http = client::fake()
        .with(
            "*/streams/by-metadata*",
            json!({"matching_streams": [{
                "stream_id": "open-1",
                "url": format!("{PROVIDER}/live/u/p/News.ts"),
                "metadata": {"original_channel_id": news, "original_playlist_uuid": provider.uuid},
            }]}),
        )
        .with("*/streams", json!({"stream_id": "stream-1"}));
    app.get(format!("/live/den/secret/{news}.ts"))
        .await
        .assert_redirect_contains("/m3u-proxy/stream/open-1");
    assert!(opened(&http).is_empty());
    drop(http);

    // A proxy that can't open it is the server's error, not a redirect to nowhere
    let http = client::fake().with("*", 500);
    app.get(format!("/live/den/secret/{news}.ts")).await.assert_status(500);
    drop(http);

    // Without the permission to proxy, straight from the provider
    let http = proxy();
    db::table("users")
        .update(Values::new().set("permissions", json!([])))
        .await?;
    for path in [
        format!("/live/den/secret/{news}.ts"),
        format!("/live/den/secret/{news}.ts?proxy=true"),
    ] {
        app.get(path)
            .await
            .assert_redirect_to(format!("{PROVIDER}/live/u/p/News.ts"));
    }
    http.assert_nothing_sent();
    Ok(())
}

/// `?proxy=true` proxies one stream, and `?profile=` transcodes it, with a profile of the
/// playlist's owner that the login may use.
#[laravel::test]
async fn a_player_may_ask_for_the_proxy_and_a_profile(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new()).await?;
    let news = provider.channel("News", |channel| channel).await?;
    let stranger = insert(
        "users",
        Values::new()
            .set("name", "stranger")
            .set("email", "stranger@example.com")
            .set("password", "unused"),
    )
    .await?;
    let profile = |owner: i64| {
        insert(
            "stream_profiles",
            Values::new()
                .set("name", "Phone")
                .set("args", "-b:v 2M")
                .set("format", "m3u8")
                .set("backend", "ffmpeg")
                .set("user_id", owner),
        )
    };
    let (phone, tablet, theirs) = (
        profile(provider.owner).await?,
        profile(provider.owner).await?,
        profile(stranger).await?,
    );
    let access = |values: Values| {
        db::table("playlist_auths")
            .filter(col("id").eq(provider.auth))
            .update(values)
    };
    let ask = |id: i64| format!("/live/den/secret/{news}.ts?proxy=true&profile={id}");

    let http = proxy();
    app.get(format!("/live/den/secret/{news}.ts?proxy=true"))
        .await
        .assert_redirect_contains("/m3u-proxy/stream/stream-1");
    // A login without the proxy's profiles plays the stream as it is
    app.get(ask(phone))
        .await
        .assert_redirect_contains("/m3u-proxy/stream/stream-1");
    access(Values::new().set("proxy_enabled", true)).await?;
    app.get(ask(phone))
        .await
        .assert_redirect_contains("/m3u-proxy/hls/transcoded-1/playlist.m3u8");
    // Never another user's profile
    app.get(ask(theirs))
        .await
        .assert_redirect_contains("/m3u-proxy/stream/stream-1");
    access(
        Values::new()
            .set("proxy_profile_access", "selected")
            .set("proxy_stream_profile_ids", json!([tablet])),
    )
    .await?;
    app.get(ask(phone))
        .await
        .assert_redirect_contains("/m3u-proxy/stream/stream-1");
    app.get(ask(tablet))
        .await
        .assert_redirect_contains("/m3u-proxy/hls/transcoded-1/playlist.m3u8");
    let transcoded: Vec<Value> = opened(&http)
        .into_iter()
        .filter(|payload| payload.get("profile").is_some())
        .collect();
    assert_eq!(transcoded.len(), 2);
    assert_eq!(transcoded[0]["profile"], "-b:v 2M");
    // Its owner isn't an admin, so its arguments may not name the proxy host's files
    assert_eq!(transcoded[0]["restrict_profile"], true);
    Ok(())
}

/// A stream never opens an address its owner may not reach, though its import may have.
#[laravel::test]
async fn a_proxied_stream_stays_off_private_addresses(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new().set("enable_proxy", true)).await?;
    let inside = provider
        .channel("Inside", |channel| channel.set("url", "http://192.168.7.1/admin.ts"))
        .await?;
    let path = format!("/live/den/secret/{inside}.ts");
    let http = proxy();
    app.get(path.as_str()).await.assert_status(500);
    assert!(opened(&http).is_empty());

    // An admin's may, as a tuner on their own network needs
    db::table("users").update(Values::new().set("is_admin", true)).await?;
    app.get(path.as_str())
        .await
        .assert_redirect_contains("/m3u-proxy/stream/stream-1");
    assert_eq!(opened(&http)[0]["url"], "http://192.168.7.1/admin.ts");
    Ok(())
}

/// An alias's login plays the playlist with the alias's own provider account.
#[laravel::test]
async fn an_aliass_login_plays_with_its_own_account(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new()).await?;
    provider
        .update(Values::new().set("xtream", true).set(
            "xtream_config",
            json!({"url": PROVIDER, "username": "u", "password": "p"}),
        ))
        .await?;
    let news = provider.channel("News", |channel| channel).await?;
    insert(
        "playlist_aliases",
        Values::new()
            .set("name", "Alias")
            .set("uuid", laravel::str::uuid().to_string())
            .set("playlist_id", provider.playlist)
            .set("username", "guest")
            .set("password", "pass")
            .set(
                "xtream_config",
                json!([{"url": PROVIDER, "username": "second", "password": "account"}]),
            )
            .set("user_id", provider.owner),
    )
    .await?;
    app.get(format!("/live/guest/pass/{news}.ts"))
        .await
        .assert_redirect_to(format!("{PROVIDER}/live/second/account/News.ts"));
    app.get(format!("/live/den/secret/{news}.ts"))
        .await
        .assert_redirect_to(format!("{PROVIDER}/live/u/p/News.ts"));
    Ok(())
}

/// A network playlist's streams are its networks', whose own URLs they're sent to.
#[laravel::test]
async fn a_network_playlists_streams_are_its_networks(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new().set("is_network_playlist", true)).await?;
    let uuid = laravel::str::uuid();
    let network = insert(
        "networks",
        Values::new()
            .set("name", "Movies 24/7")
            .set("uuid", uuid)
            .set("network_playlist_id", provider.playlist)
            .set("broadcast_enabled", true)
            .set("user_id", provider.owner),
    )
    .await?;
    let channel = provider
        .channel("Movies 24/7", |channel| channel.set("network_id", network))
        .await?;
    let path = format!("/live/den/secret/{channel}.ts");
    app.get(path.as_str())
        .await
        .assert_redirect_to(format!("http://localhost/network/{uuid}/stream.ts"));
    let change = |values: Values| db::table("networks").update(values);
    change(Values::new().set("broadcast_requested", true)).await?;
    app.get(path.as_str())
        .await
        .assert_redirect_to(format!("http://localhost/network/{uuid}/live.m3u8"));
    change(Values::new().set("broadcast_enabled", false)).await?;
    app.get(path.as_str()).await.assert_status(503);
    change(Values::new().set("enabled", false)).await?;
    app.get(path.as_str()).await.assert_status(404);
    Ok(())
}

/// Short URLs point at the playlist's outputs, with whatever follows them.
#[laravel::test]
async fn a_short_url_goes_where_it_points(app: Application) -> laravel::Result<()> {
    let short = |key: &str, values: Values| {
        insert(
            "short_urls",
            values
                .set("destination_url", "http://localhost/abc/playlist.m3u")
                .set("url_key", key)
                .set("default_short_url", format!("http://localhost/s/{key}"))
                .set("redirect_status_code", 302)
                .set("track_visits", false),
        )
    };
    let once = short("once", Values::new().set("single_use", true)).await?;
    let often = short("often", Values::new().set("single_use", false)).await?;

    app.get("/s/often")
        .await
        .assert_status(302)
        .assert_redirect_to("http://localhost/abc/playlist.m3u");
    app.get("/s/often").await.assert_status(302);
    app.get("/s/once").await.assert_status(302);
    app.get("/s/once").await.assert_status(404);
    let visits = |id: i64| db::table("short_url_visits").filter(col("short_url_id").eq(id)).count();
    assert_eq!((visits(often).await?, visits(once).await?), (2, 1));
    for key in ["missing", "no%20spaces"] {
        app.get(format!("/s/{key}")).await.assert_status(404);
    }
    Ok(())
}
