//! A playlist's outputs: its M3U, its XMLTV guide and its HDHomeRun tuner, and the logins each
//! asks for.

use std::io::Read;

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::access_matrix::random_id;

/// When the tests run, half an hour into the guide's "News at Noon".
const NOW: &str = "2026-12-02T12:30:00Z";
const PROVIDER: &str = "http://203.0.113.10";

fn at(time: &str) -> Timestamp {
    time.parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user who may use the proxy, with a playlist named "Den TV".
struct Provider {
    owner: i64,
    playlist: i64,
    uuid: String,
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
                // Guides are cached in files named by it, which outlast the run
                .set("id", random_id())
                .set("name", "Den TV")
                .set("uuid", uuid.as_str())
                .set("user_id", owner),
        )
        .await?;
        Ok(Self { owner, playlist, uuid })
    }

    fn item(&self) -> Values {
        Values::new()
            .set("user_id", self.owner)
            .set("playlist_id", self.playlist)
            .set("import_batch_no", "batch")
    }

    async fn group(&self, name: &str, kind: &str, order: i32) -> laravel::Result<i64> {
        let group = self
            .item()
            .set("name", name)
            .set("name_internal", name)
            .set("type", kind)
            .set("sort_order", order);
        insert("groups", group).await
    }

    async fn channel(
        &self,
        title: &str,
        group: Option<(i64, &str)>,
        set: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        let channel = self
            .item()
            .set("title", title)
            .set("name", title)
            .set("url", format!("{PROVIDER}/live/u/p/{title}.ts"))
            .set("enabled", true)
            .set("group_id", group.map(|(id, _)| id))
            .set("group", group.map(|(_, name)| name))
            .set("group_internal", group.map(|(_, name)| name));
        insert("channels", set(channel)).await
    }

    async fn login(&self, values: Values) -> laravel::Result<i64> {
        let auth = insert(
            "playlist_auths",
            values
                .set("name", "Den")
                .set("username", "den")
                .set("password", "secret")
                .set("user_id", self.owner),
        )
        .await?;
        let assigned = Values::new()
            .set("playlist_auth_id", auth)
            .set("authenticatable_type", "playlist")
            .set("authenticatable_id", self.playlist);
        insert("authenticatables", assigned).await?;
        Ok(auth)
    }

    async fn update(&self, values: Values) -> laravel::Result<()> {
        db::table("playlists")
            .filter(col("id").eq(self.playlist))
            .update(values)
            .await?;
        Ok(())
    }

    fn url(&self, output: &str) -> String {
        format!("/{}/{output}", self.uuid)
    }
}

async fn body(app: &Application, url: &str) -> String {
    app.get(url).await.assert_ok().text()
}

/// The stream URLs an M3U lists, in order.
fn streams(m3u: &str) -> Vec<&str> {
    m3u.lines().filter(|line| !line.starts_with('#')).collect()
}

/// Each entry's value for an attribute.
fn attributes<'a>(m3u: &'a str, name: &str) -> Vec<&'a str> {
    let start = format!(" {name}=\"");
    m3u.lines()
        .filter(|line| line.starts_with("#EXTINF"))
        .map(|line| {
            line.split_once(&start)
                .and_then(|(_, rest)| rest.split_once('"'))
                .map_or("", |(value, _)| value)
        })
        .collect()
}

#[laravel::test]
async fn the_m3u_lists_the_playlists_channels(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new().set("xtream_config", json!({"output": "hls"}))).await?;
    let news = provider.group("News", "live", 1).await?;
    let films = provider.group("Movies", "vod", 2).await?;
    let bulletin = provider
        .channel("Bulletin", Some((news, "News")), |channel| {
            channel
                .set("sort", 1)
                .set("channel", 7)
                .set("title_custom", "Bulletin HD")
                .set("stream_id", "bulletin.us")
                .set("logo", "http://logos.example/bulletin.png")
                .set("station_id", "12345")
                .set("tvg_shift", "1")
                .set("catchup", "default")
                .set("shift", 30)
                .set("extvlcopt", json!([{"key": "http-user-agent", "value": "VLC"}]))
                .set("kodidrop", json!([{"key": "inputstream", "value": "adaptive"}]))
        })
        .await?;
    let plain = provider
        .channel("Plain", Some((news, "News")), |channel| channel.set("sort", 2))
        .await?;
    let film = provider
        .channel("Film", Some((films, "Movies")), |channel| {
            channel
                .set("is_vod", true)
                .set("container_extension", "mp4")
                .set("url", format!("{PROVIDER}/movie/u/p/1.mp4"))
                .set("tmdb_id", "603")
        })
        .await?;
    provider
        .channel("Off", Some((news, "News")), |channel| channel.set("enabled", false))
        .await?;
    let series = insert("series", provider.item().set("name", "Show").set("enabled", true)).await?;
    let season = provider
        .item()
        .set("name", "Season 1")
        .set("season_number", 1)
        .set("series_id", series);
    let season = insert("seasons", season).await?;
    let episode = insert(
        "episodes",
        provider
            .item()
            .set("title", "Pilot")
            .set("season", 1)
            .set("episode_num", 1)
            .set("series_id", series)
            .set("season_id", season)
            .set("container_extension", "mkv")
            .set("url", format!("{PROVIDER}/series/u/p/2.mkv"))
            .set("info", json!({"duration_secs": 3480})),
    )
    .await?;

    let m3u = provider.url("playlist.m3u");
    let uuid = &provider.uuid;
    let response = app.get(m3u.as_str()).await;
    response
        .assert_ok()
        .assert_header("content-type", "audio/x-mpegurl")
        .assert_header("access-control-allow-origin", "*")
        .assert_header_contains("cache-control", "no-cache");
    let live = format!("http://localhost/live/owner/{uuid}");
    assert_eq!(
        response.text(),
        format!(
            "#EXTM3U x-tvg-url=\"http://localhost/{uuid}/epg.xml\" \n\
             #EXTINF:-1 catchup=\"default\" catchup-source=\"{live}/{bulletin}.ts?utc={{utc}}&lutc={{lutc}}\" catchup-days=\"2\" timeshift=\"2\" tvc-guide-stationid=\"12345\" tvg-shift=\"1\" tvg-chno=\"7\" tvg-id=\"bulletin.us\" tvg-name=\"Bulletin\" tvg-logo=\"http://logos.example/bulletin.png\" group-title=\"News\",Bulletin HD\n\
             #EXTVLCOPT:http-user-agent=VLC\n\
             #KODIPROP:inputstream=adaptive\n\
             {live}/{bulletin}.ts\n\
             #EXTINF:-1 tvg-chno=\"\" tvg-id=\"{plain}\" tvg-name=\"Plain\" tvg-logo=\"http://localhost/placeholder.png\" group-title=\"News\",Plain\n\
             {live}/{plain}.ts\n\
             #EXTINF:-1 tmdb-id=\"603\" tvg-chno=\"\" tvg-id=\"{film}\" tvg-name=\"Film\" tvg-logo=\"http://localhost/placeholder.png\" group-title=\"Movies\",Film\n\
             http://localhost/movie/owner/{uuid}/{film}.mp4\n"
        )
    );

    // Through the proxy, live channels are in its output format
    let proxied = [
        format!("{live}/{bulletin}.m3u8"),
        format!("{live}/{plain}.m3u8"),
        format!("http://localhost/movie/owner/{uuid}/{film}.mp4"),
    ];
    assert_eq!(streams(&body(&app, &format!("{m3u}?proxy=true")).await), proxied);
    provider.update(Values::new().set("enable_proxy", true)).await?;
    assert_eq!(streams(&body(&app, &m3u).await), proxied);
    let direct = body(&app, &format!("{m3u}?proxy=false")).await;
    assert_eq!(streams(&direct)[0], format!("{live}/{bulletin}.ts"));

    // The provider's own URLs when the playlist asks for them, its films left out
    provider
        .update(
            Values::new()
                .set("enable_proxy", false)
                .set("disable_m3u_xtream_format", true)
                .set("include_vod_in_m3u", false)
                .set("enable_logo_proxy", true)
                .set("output_tvg_type", true)
                .set("force_channel_numbering", true)
                .set("channel_start", 100),
        )
        .await?;
    let listed = body(&app, &m3u).await;
    assert_eq!(
        streams(&listed),
        [
            format!("{PROVIDER}/live/u/p/Bulletin.ts"),
            format!("{PROVIDER}/live/u/p/Plain.ts")
        ]
    );
    assert_eq!(attributes(&listed, "tvg-chno"), ["100", "101"]);
    assert_eq!(attributes(&listed, "tvg-type"), ["live", "live"]);
    let logo = app::support::hash::base64_encode(b"http://logos.example/bulletin.png");
    assert_eq!(
        attributes(&listed, "tvg-logo"),
        [
            format!(
                "http://localhost/logo-proxy/{}/bulletin.png",
                logo.trim_end_matches('=')
            ),
            "http://localhost/placeholder.png".into()
        ]
    );

    // Its series' episodes, numbered on from the channels
    provider
        .update(
            Values::new()
                .set("disable_m3u_xtream_format", false)
                .set("include_series_in_m3u", true),
        )
        .await?;
    let listed = body(&app, &m3u).await;
    assert!(
        listed.ends_with(&format!(
            "#EXTINF:3480 tvg-type=\"tvshows\" tvg-season=\"1\" tvg-episode=\"1\" tvg-chno=\"102\" tvg-id=\"{episode}\" tvg-name=\"Show\" tvg-logo=\"http://localhost/logo-proxy/{}/placeholder.png\" group-title=\"Seasons\",Pilot\n\
             http://localhost/series/owner/{uuid}/{episode}.mkv\n",
            app::support::hash::base64_encode(b"http://localhost/placeholder.png").trim_end_matches('=')
        )),
        "{listed}"
    );
    Ok(())
}

/// Public while the playlist has only its UUID login, else for the logins it has.
#[laravel::test]
async fn an_output_asks_for_its_playlists_login(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new()).await?;
    let news = provider.channel("News", None, |channel| channel).await?;
    let reads = |login: &'static str| {
        let (app, provider) = (&app, &provider);
        async move {
            let mut found = Vec::new();
            for output in ["playlist.m3u", "hdhr/lineup.json", "hdhr"] {
                let response = app.get(format!("{}{login}", provider.url(output))).await;
                let status = response.status().as_u16();
                if status != 200 {
                    assert_eq!(status, 401, "{output}{login}");
                    assert_eq!(response.json(), json!({"Error": "Unauthorized"}));
                }
                found.push(status == 200);
            }
            assert!(found.iter().all(|read| *read == found[0]), "{login}: {found:?}");
            found[0]
        }
    };
    assert!(reads("").await);
    assert!(reads("?username=anyone&password=anything").await);

    // A password of the playlist's own
    provider
        .update(
            Values::new()
                .set("default_auth_mode", "custom")
                .set("default_auth_password", "hunter2"),
        )
        .await?;
    assert!(!reads("").await);
    assert!(!reads("?username=somebody&password=hunter2").await);
    assert!(reads("?username=owner&password=hunter2").await);
    let m3u = body(
        &app,
        &format!("{}?username=owner&password=hunter2", provider.url("playlist.m3u")),
    )
    .await;
    assert_eq!(
        streams(&m3u),
        [format!("http://localhost/live/owner/hunter2/{news}.ts")]
    );
    provider
        .update(Values::new().set("default_auth_mode", "disabled"))
        .await?;
    assert!(!reads("?username=owner&password=hunter2").await);

    // A login of its own shuts the public ones
    provider.update(Values::new().set("default_auth_mode", "uuid")).await?;
    let auth = provider.login(Values::new()).await?;
    assert!(!reads("").await);
    assert!(!reads("?username=den&password=wrong").await);
    assert!(!reads("?username[]=den&password[]=secret").await);
    assert!(reads("?username=den&password=secret").await);
    let expired = Values::new().set("expires_at", at("2020-01-01T00:00:00Z"));
    let logins = db::table("playlist_auths").filter(col("id").eq(auth));
    logins.clone().update(expired).await?;
    assert!(!reads("?username=den&password=secret").await);
    // Expired or switched off, it still counts
    assert!(!reads("").await);
    logins.clone().update(Values::new().set("enabled", false)).await?;
    assert!(!reads("").await);
    assert!(!reads("?username=den&password=secret").await);
    logins.delete().await?;
    assert!(reads("").await);

    // An output that's off is off for everyone, and an unknown playlist isn't there
    provider
        .update(
            Values::new()
                .set("m3u_enabled", false)
                .set("hdhr_enabled", false)
                .set("xmltv_enabled", false),
        )
        .await?;
    let missing = laravel::str::uuid();
    for output in [
        "playlist.m3u",
        "hdhr",
        "hdhr/device.xml",
        "hdhr/discover.json",
        "hdhr/lineup.json",
        "epg.xml",
        "epg.xml.gz",
    ] {
        let off = app.get(provider.url(output)).await;
        assert_eq!(
            off.assert_status(403).json(),
            json!({"Error": "Output disabled"}),
            "{output}"
        );
        let gone = app.get(format!("/{missing}/{output}")).await;
        assert_eq!(
            gone.assert_status(404).json(),
            json!({"Error": "Playlist Not Found"}),
            "{output}"
        );
    }
    Ok(())
}

#[laravel::test]
async fn hdhomerun_describes_a_tuner_and_its_lineup(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new().set("streams", 4)).await?;
    provider.login(Values::new()).await?;
    let news = provider
        .channel("News", None, |channel| {
            channel.set("sort", 1).set("stream_id", "news.us").set("channel", 5)
        })
        .await?;
    let film = provider
        .channel("Film", None, |channel| channel.set("sort", 2).set("is_vod", true))
        .await?;
    let uuid = &provider.uuid;
    let base = format!("http://localhost/{uuid}/hdhr/den/secret");

    let device = json!({
        "DeviceID": &uuid[..8],
        "FriendlyName": "Den TV HDHomeRun",
        "ModelNumber": "HDHR5-4K",
        "FirmwareName": "hdhomerun5_firmware_20240425",
        "FirmwareVersion": "20240425",
        "DeviceAuth": "test_auth_token",
        "BaseURL": base.as_str(),
        "LineupURL": format!("{base}/lineup.json"),
        "TunerCount": 4,
    });
    let path = provider.url("hdhr/den/secret");
    assert_eq!(app.get(format!("{path}/discover.json")).await.json(), device);
    let xml = body(&app, &format!("{path}/device.xml")).await;
    for (key, value) in device.as_object().into_iter().flatten() {
        let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
        assert!(xml.contains(&format!("<{key}>{value}</{key}>")), "{key}: {xml}");
    }
    assert_eq!(
        app.get(format!("{path}/lineup.json")).await.json(),
        json!([
            {"GuideNumber": "news.us", "GuideName": "News", "URL": format!("http://localhost/live/den/secret/{news}.ts")},
            {"GuideNumber": film.to_string(), "GuideName": "Film", "URL": format!("http://localhost/movie/den/secret/{film}.mkv")},
        ])
    );
    assert_eq!(
        app.get(format!("{path}/lineup_status.json")).await.json(),
        json!({"ScanInProgress": 0, "ScanPossible": 1, "Source": "Cable", "SourceList": ["Cable"]})
    );
    app.get(provider.url("hdhr/den/wrong/lineup.json"))
        .await
        .assert_status(401);
    // Without the login, the device's URLs carry none
    let anonymous = app.get(provider.url("hdhr/discover.json")).await.json();
    assert_eq!(anonymous["BaseURL"], format!("http://localhost/{uuid}/hdhr"));
    Ok(())
}

/// A guide with one channel, `noon`, whose programmes are cached as an import leaves them.
async fn guide(owner: i64, programmes: &[(&str, i64, Value)]) -> laravel::Result<i64> {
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
    for (start, hours, data) in programmes {
        let from = at(start).as_second();
        store
            .execute(
                "INSERT INTO programmes VALUES ('noon', ?1, ?2, ?3, ?4)",
                rusqlite::params![&start[..10], from, from + hours * 3600, data.to_string()],
            )
            .expect("a programme");
    }
    insert(
        "epg_channels",
        Values::new()
            .set("name", "noon")
            .set("channel_id", "noon")
            .set("lang", "en")
            .set("icon", "http://logos.example/noon.png")
            .set("epg_id", epg)
            .set("user_id", owner),
    )
    .await
}

#[laravel::test]
async fn the_guide_has_the_channels_programmes(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let provider = Provider::new(
        Values::new()
            .set("dummy_epg", true)
            .set("dummy_epg_days", 1)
            .set("dummy_epg_length", "720"),
    )
    .await?;
    let noon = guide(
        provider.owner,
        &[
            (
                "2026-12-02T12:00:00Z",
                1,
                json!({
                    "title": "News & Weather",
                    "subtitle": "At Noon",
                    "desc": "The day so far.",
                    "category": "News",
                    "icon": "http://logos.example/news.png",
                    "new": true,
                }),
            ),
            // Too far ahead to be listed
            ("2026-12-20T12:00:00Z", 1, json!({"title": "Much Later"})),
        ],
    )
    .await?;
    provider
        .channel("Noon <HD>", None, |channel| {
            channel
                .set("sort", 1)
                .set("channel", 5)
                .set("stream_id", "noon.us")
                .set("logo_type", "epg")
                .set("epg_channel_id", noon)
        })
        .await?;
    // An hour behind the guide
    provider
        .channel("Later", None, |channel| {
            channel
                .set("sort", 2)
                .set("stream_id", "later.us")
                .set("tvg_shift", "1")
                .set("logo", "http://logos.example/later.png")
                .set("epg_channel_id", noon)
        })
        .await?;
    provider
        .channel("Unmapped", None, |channel| {
            channel.set("sort", 3).set("stream_id", "unmapped.us")
        })
        .await?;

    let url = provider.url("epg.xml");
    let response = app.get(url.as_str()).await;
    response
        .assert_ok()
        .assert_header("content-type", "application/xml")
        .assert_header("x-epg-cache", "MISS")
        .assert_header("content-disposition", "attachment; filename=\"den-tv.xml\"");
    let programme = |channel: &str, start: &str, stop: &str| {
        format!(
            "  <programme channel=\"{channel}\" start=\"20261202{start} +0000\" stop=\"20261202{stop} +0000\">\n    \
             <title>News &amp; Weather</title>\n    \
             <sub-title>At Noon</sub-title>\n    \
             <desc>The day so far.</desc>\n    \
             <category>News</category>\n    \
             <icon src=\"http://logos.example/news.png\"/>\n    \
             <new />\n  \
             </programme>\n"
        )
    };
    let dummy = |start: &str, stop: &str| {
        format!(
            "  <programme channel=\"unmapped.us\" start=\"{start} +0000\" stop=\"{stop} +0000\">\n    \
             <title>Unmapped</title>\n    \
             <desc>Unmapped</desc>\n  \
             </programme>\n"
        )
    };
    let guide = response.text();
    assert_eq!(
        guide,
        [
            "<?xml version=\"1.0\" encoding=\"utf-8\" ?><!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n\
             <tv generator-info-name=\"Generated by m3u editor\" generator-info-url=\"http://localhost\">\n  \
             <channel id=\"noon.us\">\n    \
             <display-name lang=\"en\">Noon &lt;HD&gt;</display-name>    <display-name>5</display-name>\n    \
             <icon src=\"http://logos.example/noon.png\"/>\n  \
             </channel>\n  \
             <channel id=\"later.us\">\n    \
             <display-name lang=\"en\">Later</display-name>\n    \
             <icon src=\"http://logos.example/later.png\"/>\n  \
             </channel>\n  \
             <channel id=\"unmapped.us\">\n    \
             <display-name>Unmapped</display-name>\n    \
             <icon src=\"http://localhost/placeholder.png\"/>\n  \
             </channel>\n"
                .to_owned(),
            programme("noon.us", "120000", "130000"),
            programme("later.us", "130000", "140000"),
            dummy("20261202000000", "20261202120000"),
            dummy("20261202120000", "20261203000000"),
            "</tv>".to_owned(),
        ]
        .concat()
    );

    // Kept for six hours, whatever changes meanwhile, and gzipped as its own file
    provider.channel("Added", None, |channel| channel).await?;
    let again = app.get(url.as_str()).await;
    again.assert_ok().assert_header("x-epg-cache", "HIT");
    assert_eq!(again.text(), guide);
    let zipped = app.get(provider.url("epg.xml.gz")).await;
    zipped
        .assert_ok()
        .assert_header("content-type", "application/gzip")
        .assert_header("x-epg-cache", "MISS")
        .assert_header("content-disposition", "attachment; filename=\"den-tv.xml.gz\"");
    let mut unzipped = String::new();
    flate2::read::GzDecoder::new(zipped.bytes().as_ref()).read_to_string(&mut unzipped)?;
    assert!(unzipped.contains("<display-name>Added</display-name>"), "{unzipped}");
    app.travel_to(at("2100-01-01T00:00:00Z"));
    app.get(url.as_str())
        .await
        .assert_ok()
        .assert_header("x-epg-cache", "MISS");
    Ok(())
}

/// An EPG's own file is served by its UUID, but never a path its owner may not read.
#[laravel::test]
async fn an_epgs_file_is_served_only_where_its_owner_may_read_it(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new()).await?;
    let disk = app::support::storage::local_disk();
    let epg = |values: Values| {
        let owner = provider.owner;
        async move {
            let uuid = laravel::str::uuid();
            let epg = values.set("name", "My Guide").set("uuid", uuid).set("user_id", owner);
            insert("epgs", epg).await?;
            Ok::<String, laravel::Error>(uuid.to_string())
        }
    };
    let downloaded = epg(Values::new().set("url", "http://guide.example/epg.xml")).await?;
    app.get(format!("/epgs/{downloaded}/epg.xml")).await.assert_status(404);
    std::fs::create_dir_all(disk.join(format!("epg/{downloaded}")))?;
    std::fs::write(disk.join(format!("epg/{downloaded}/epg.xml")), "<tv>downloaded</tv>")?;
    let response = app.get(format!("/epgs/{downloaded}/epg.xml")).await;
    response
        .assert_ok()
        .assert_header("content-type", "application/xml")
        .assert_header("content-disposition", "attachment; filename=my-guide.xml");
    assert_eq!(response.text(), "<tv>downloaded</tv>");

    // A path on the server is an admin's to name
    let path = disk.join(format!("epg/{downloaded}/local.xml"));
    std::fs::write(&path, "<tv>local</tv>")?;
    let local = epg(Values::new().set("url", path.to_string_lossy().into_owned())).await?;
    app.get(format!("/epgs/{local}/epg.xml")).await.assert_status(404);
    db::table("users").update(Values::new().set("is_admin", true)).await?;
    assert_eq!(body(&app, &format!("/epgs/{local}/epg.xml")).await, "<tv>local</tv>");
    app.get(format!("/epgs/{}/epg.xml", laravel::str::uuid()))
        .await
        .assert_status(404);
    Ok(())
}

/// An alias's M3U has the groups it picks, under its own login and URL template.
#[laravel::test]
async fn an_aliass_m3u_is_its_own(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new()).await?;
    let mut channels = Vec::new();
    for (order, name) in ["News", "Sports", "Kids"].into_iter().enumerate() {
        let group = provider.group(name, "live", order as i32).await?;
        let title = format!("{name} One");
        channels.push(provider.channel(&title, Some((group, name)), |channel| channel).await?);
    }
    let uuid = laravel::str::uuid().to_string();
    let alias = insert(
        "playlist_aliases",
        Values::new()
            .set("name", "Alias")
            .set("uuid", uuid.as_str())
            .set("playlist_id", provider.playlist)
            .set("username", "guest")
            .set("password", "p&ss")
            .set(
                "group_filter",
                json!({
                    "selected_groups": ["News", "Kids"],
                    "sort_live_groups_custom": true,
                    "live_group_order": ["Kids", "News"],
                }),
            )
            .set("user_id", provider.owner),
    )
    .await?;
    let m3u = format!("/{uuid}/playlist.m3u");
    app.get(m3u.as_str()).await.assert_status(401);
    let m3u = format!("{m3u}?username=guest&password=p%26ss");
    let live = "http://localhost/live/guest/p%26ss";
    let listed = body(&app, &m3u).await;
    assert_eq!(attributes(&listed, "group-title"), ["Kids", "News"]);
    assert_eq!(
        streams(&listed),
        [
            format!("{live}/{}.ts", channels[2]),
            format!("{live}/{}.ts", channels[0])
        ]
    );

    // A block bouquet takes from what it picks
    let bouquet = insert(
        "bouquets",
        Values::new()
            .set("name", "No Kids")
            .set("kind", "block")
            .set("playlist_id", provider.playlist)
            .set("group_selections", json!({"selected_groups": ["Kids"]}))
            .set("user_id", provider.owner),
    )
    .await?;
    db::table("bouquet_playlist_alias")
        .insert(Values::new().set("bouquet_id", bouquet).set("playlist_alias_id", alias))
        .await?;
    db::table("playlist_aliases")
        .update(Values::new().set("m3u_url_template", "player://open?url={url_encoded}"))
        .await?;
    let listed = body(&app, &m3u).await;
    assert_eq!(
        streams(&listed),
        [format!(
            "player://open?url=http%3A%2F%2Flocalhost%2Flive%2Fguest%2Fp%2526ss%2F{}.ts",
            channels[0]
        )]
    );
    Ok(())
}

/// A custom playlist's M3U has its own groups, numbers and order.
#[laravel::test]
async fn a_custom_playlists_m3u_is_its_own(app: Application) -> laravel::Result<()> {
    let provider = Provider::new(Values::new()).await?;
    let news = provider.group("News", "live", 1).await?;
    let uuid = laravel::str::uuid().to_string();
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Mine")
            .set("uuid", uuid.as_str())
            .set("user_id", provider.owner),
    )
    .await?;
    let tag = insert(
        "tags",
        Values::new()
            .set("name", json!({"en": "Favorites"}))
            .set("slug", json!({"en": "favorites"}))
            .set("type", uuid.as_str())
            .set("order_column", 0),
    )
    .await?;
    for (title, number) in [("Untagged", None), ("Tagged", Some(42)), ("Left out", None)] {
        let channel = provider
            .channel(title, Some((news, "News")), |channel| channel.set("channel", 3))
            .await?;
        if title == "Left out" {
            continue;
        }
        let row = Values::new()
            .set("channel_id", channel)
            .set("custom_playlist_id", custom)
            .set("channel_number", number);
        db::table("channel_custom_playlist").insert(row).await?;
        if title == "Tagged" {
            let row = Values::new()
                .set("tag_id", tag)
                .set("taggable_type", "App\\Models\\Channel")
                .set("taggable_id", channel);
            db::table("taggables").insert(row).await?;
        }
    }
    let listed = body(&app, &format!("/{uuid}/playlist.m3u")).await;
    assert_eq!(attributes(&listed, "tvg-name"), ["Tagged", "Untagged"]);
    assert_eq!(attributes(&listed, "group-title"), ["Favorites", "News"]);
    assert_eq!(attributes(&listed, "tvg-chno"), ["42", "3"]);
    Ok(())
}

/// A network playlist's M3U and guide are its networks'.
#[laravel::test]
async fn a_network_playlist_lists_its_networks(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let provider = Provider::new(Values::new().set("is_network_playlist", true)).await?;
    let (m3u, epg) = (provider.url("playlist.m3u"), provider.url("epg.xml"));
    assert_eq!(
        body(&app, &m3u).await,
        "#EXTM3U\n# No networks assigned to this playlist\n"
    );
    assert!(body(&app, &epg).await.contains("No networks assigned"));

    let network = |name: &str, uuid: laravel::str::Uuid, number: i32, enabled: bool| {
        insert(
            "networks",
            Values::new()
                .set("name", name)
                .set("uuid", uuid)
                .set("channel_number", number)
                .set("enabled", enabled)
                .set("network_playlist_id", provider.playlist)
                .set("user_id", provider.owner),
        )
    };
    let uuids = [(); 3].map(|()| laravel::str::uuid());
    let second = network("Classics", uuids[0], 2, true).await?;
    let first = network("Movies & More", uuids[1], 1, true).await?;
    network("Off", uuids[2], 3, false).await?;
    let film = provider
        .channel("Film", None, |channel| channel.set("is_vod", true))
        .await?;
    insert(
        "network_programmes",
        Values::new()
            .set("network_id", first)
            .set("title", "Film")
            .set("description", "A film.")
            .set("start_time", at("2026-12-02T12:00:00Z"))
            .set("end_time", at("2026-12-02T14:00:00Z"))
            .set("duration_seconds", 7200)
            .set("contentable_type", "App\\Models\\Channel")
            .set("contentable_id", film),
    )
    .await?;

    let uuid = &provider.uuid;
    let entry = |id: i64, number: i32, name: &str, uuid: laravel::str::Uuid| {
        format!(
            "#EXTINF:-1 tvg-chno=\"{number}\" tvg-id=\"network-{id}\" tvg-name=\"{name}\" tvg-logo=\"http://localhost/placeholder.png\" group-title=\"Networks\",{name}\nhttp://localhost/network/{uuid}/stream.ts\n"
        )
    };
    assert_eq!(
        body(&app, &m3u).await,
        format!(
            "#EXTM3U x-tvg-url=\"http://localhost/{uuid}/epg.xml\"\n{}{}",
            entry(first, 1, "Movies & More", uuids[1]),
            entry(second, 2, "Classics", uuids[0])
        )
    );
    for guide in [
        body(&app, &epg).await,
        body(&app, &format!("/network/{}/epg.xml", uuids[1])).await,
    ] {
        for part in [
            format!("<channel id=\"network-{first}\">"),
            "<display-name>Movies &amp; More</display-name>".into(),
            "start=\"20261202120000 +0000\" stop=\"20261202140000 +0000\"".into(),
            "<title>Film</title>".into(),
            "<desc>A film.</desc>".into(),
        ] {
            assert!(guide.contains(&part), "{part} in {guide}");
        }
        assert!(!guide.contains("Off"), "{guide}");
    }
    app.get(format!("/network/{}/epg.xml", uuids[2]))
        .await
        .assert_status(404);
    Ok(())
}
