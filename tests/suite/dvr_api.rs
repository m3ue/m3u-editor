//! The Dispatcharr-style DVR API (`/recordings` and `/series-rules`): what a token may do, one-off
//! recordings and series rules, each within the token's owner. Then the URLs a recording plays at
//! (`/dvr/...`), and the proxy's callback when one ends.

use app::jobs::{EnrichDvrMetadata, IntegrateDvrRecordingToVod, PostProcessDvrRecording, ProcessComskipOnRecording};
use app::models::OutputUser;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use laravel_sanctum::HasApiTokens;
use serde_json::{Value, json};

const NOW: &str = "2026-12-02T12:30:00Z";

fn at(time: &str) -> Timestamp {
    time.parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn token(user: i64, abilities: &[&str]) -> laravel::Result<String> {
    let owner = OutputUser::query().find(user).await?.or_abort(404)?;
    let abilities: Vec<String> = abilities.iter().map(|ability| (*ability).to_owned()).collect();
    let token = owner.create_token("dvr".to_owned()).abilities(abilities).await?;
    Ok(token.plain_text_token.to_string())
}

/// A user whose playlist records its one channel, `news.us` in its guide.
struct Dvr {
    owner: i64,
    playlist: i64,
    uuid: String,
    setting: i64,
    channel: i64,
    epg: i64,
    token: String,
}

impl Dvr {
    async fn new(name: &str) -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", name)
                .set("email", format!("{name}@example.com"))
                .set("password", "unused"),
        )
        .await?;
        let uuid = laravel::str::uuid().to_string();
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", name)
                .set("uuid", uuid.as_str())
                .set("user_id", owner),
        )
        .await?;
        let setting = insert(
            "dvr_settings",
            Values::new()
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("enabled", true),
        )
        .await?;
        let epg = insert("epgs", Values::new().set("name", "Guide").set("user_id", owner)).await?;
        let mapped = insert(
            "epg_channels",
            Values::new()
                .set("name", "News")
                .set("channel_id", "news.us")
                .set("epg_id", epg)
                .set("user_id", owner),
        )
        .await?;
        let channel = insert(
            "channels",
            Values::new()
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("title", "News")
                .set("name", "News")
                .set("url", "http://203.0.113.10/live/u/p/1.ts")
                .set("enabled", true)
                .set("logo", "http://logos.example/news.png")
                .set("epg_channel_id", mapped),
        )
        .await?;
        Ok(Self {
            owner,
            playlist,
            uuid,
            setting,
            channel,
            epg,
            token: token(owner, &["*"]).await?,
        })
    }

    async fn recording(&self, status: &str, values: Values) -> laravel::Result<(i64, String)> {
        let uuid = laravel::str::uuid();
        let recording = values
            .set("uuid", uuid)
            .set("user_id", self.owner)
            .set("dvr_setting_id", self.setting)
            .set("channel_id", self.channel)
            .set("title", "Late Show")
            .set("status", status)
            .set("scheduled_start", at("2026-12-02T20:00:00Z"))
            .set("scheduled_end", at("2026-12-02T21:00:00Z"));
        Ok((insert("dvr_recordings", recording).await?, uuid.to_string()))
    }

    async fn programme(&self, title: &str, start: &str, end: &str, episode: i32) -> laravel::Result<i64> {
        insert(
            "epg_programmes",
            Values::new()
                .set("epg_id", self.epg)
                .set("epg_channel_id", "news.us")
                .set("title", title)
                .set("start_time", at(start))
                .set("end_time", at(end))
                .set("season", 1)
                .set("episode", episode),
        )
        .await
    }

    fn sent(&self, request: TestRequest) -> TestRequest {
        request.header("X-API-Key", &self.token)
    }

    async fn get(&self, app: &Application, path: &str) -> TestResponse {
        self.sent(app.get(path)).await
    }

    async fn post(&self, app: &Application, path: &str, body: Value) -> TestResponse {
        self.sent(app.post(path)).json(body).await
    }
}

fn answered(response: &TestResponse) -> (u16, Value) {
    (response.status().as_u16(), response.json())
}

async fn status_of(id: i64) -> laravel::Result<Option<String>> {
    db::table("dvr_recordings")
        .filter(col("id").eq(id))
        .value("status")
        .await
}

#[laravel::test]
async fn it_needs_a_token_that_allows_it(app: Application) -> laravel::Result<()> {
    let dvr = Dvr::new("owner").await?;
    let refused = |message: &str| json!({"detail": message});
    assert_eq!(
        answered(&app.get("/recordings").await),
        (401, refused("Authentication credentials were not provided."))
    );
    for wrong in ["1|wrong", "wrong"] {
        let response = app.get("/recordings").header("X-API-Key", wrong).await;
        assert_eq!(answered(&response), (401, refused("Invalid token.")));
    }
    let full = dvr.token.as_str();
    for request in [
        app.get("/recordings").header("X-API-Key", full),
        app.get("/recordings").header("Authorization", format!("ApiKey {full}")),
        app.get("/recordings").header("Authorization", format!("Bearer {full}")),
        app.get(format!("/recordings?token={}", full.replace('|', "%7C"))),
    ] {
        assert_eq!(answered(&request.await), (200, json!([])));
    }

    // Reading is all a token that may only view does
    let viewer = token(dvr.owner, &["view"]).await?;
    let (scheduled, _) = dvr.recording("scheduled", Values::new()).await?;
    app.get("/recordings").header("X-API-Key", &viewer).await.assert_ok();
    app.get("/series-rules").header("X-API-Key", &viewer).await.assert_ok();
    let one = format!("/recordings/{scheduled}");
    for request in [
        app.post("/recordings"),
        app.post("/recordings/bulk-delete-upcoming"),
        app.delete(one.as_str()),
        app.post(format!("{one}/stop")),
        app.post(format!("{one}/extend")),
        app.post(format!("{one}/update-metadata")),
        app.post("/series-rules"),
        app.delete("/series-rules?title=News"),
        app.post("/series-rules/evaluate"),
        app.post("/series-rules/bulk-remove"),
    ] {
        assert_eq!(
            answered(&request.header("X-API-Key", &viewer).await),
            (403, refused("You do not have permission to perform this action."))
        );
    }
    assert_eq!(status_of(scheduled).await?.as_deref(), Some("scheduled"));

    // Nor does one do anything once DVR is off, or it has expired
    let settings = db::table("dvr_settings").filter(col("id").eq(dvr.setting));
    settings.update(Values::new().set("enabled", false)).await?;
    dvr.get(&app, "/recordings").await.assert_status(403);
    db::table("personal_access_tokens")
        .update(Values::new().set("expires_at", at("2020-01-01T00:00:00Z")))
        .await?;
    assert_eq!(
        answered(&dvr.get(&app, "/recordings").await),
        (401, refused("Token has expired."))
    );
    Ok(())
}

#[laravel::test]
async fn a_window_of_a_channel_is_recorded(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let dvr = Dvr::new("owner").await?;
    let other = Dvr::new("other").await?;
    let window =
        |channel: i64, start: &str, end: &str| json!({"channel": channel, "start_time": start, "end_time": end});
    let evening = window(dvr.channel, "2026-12-02T20:00:00Z", "2026-12-02T21:00:00Z");

    let (status, made) = answered(&dvr.post(&app, "/recordings", evening.clone()).await);
    assert_eq!(status, 201, "{made}");
    let id = made["id"].as_i64().expect("an id");
    let properties = &made["custom_properties"];
    assert_eq!(
        (&made["channel"], &made["start_time"], &made["end_time"]),
        (
            &json!(dvr.channel),
            &json!("2026-12-02T20:00:00+00:00"),
            &json!("2026-12-02T21:00:00+00:00")
        )
    );
    assert_eq!(
        (
            &properties["status"],
            &properties["file_url"],
            &properties["poster_url"]
        ),
        (
            &json!("scheduled"),
            &Value::Null,
            &json!("http://logos.example/news.png")
        )
    );
    assert_eq!(properties["program"]["title"], "News");
    assert_eq!(properties["program"]["tvg_id"], "news.us");

    // A guide programme takes its title, and the DVR's padding
    let mut late = window(dvr.channel, "2026-12-02T22:00:00Z", "2026-12-02T23:00:00Z");
    late["custom_properties"] = json!({"program": {"title": "Late Show"}});
    let padded = dvr.post(&app, "/recordings", late).await.json();
    assert_eq!(padded["custom_properties"]["program"]["title"], "Late Show");
    assert_eq!(padded["start_time"], "2026-12-02T21:59:30+00:00");
    assert_eq!(padded["end_time"], "2026-12-02T23:00:30+00:00");

    for (body, status, expected) in [
        (
            json!({}),
            400,
            json!({
                "channel": ["The channel field is required."],
                "start_time": ["The start time field is required."],
                "end_time": ["The end time field is required."],
            }),
        ),
        (
            window(dvr.channel, "2026-12-02T21:00:00Z", "2026-12-02T20:00:00Z"),
            400,
            json!({"end_time": ["The end time field must be a date after start time."]}),
        ),
        (
            window(dvr.channel, "2026-12-02T10:00:00Z", "2026-12-02T11:00:00Z"),
            400,
            json!({"non_field_errors": ["End time must be in the future."]}),
        ),
        (
            window(other.channel, "2026-12-02T20:00:00Z", "2026-12-02T21:00:00Z"),
            400,
            json!({"channel": [format!("Invalid pk \"{}\" - object does not exist.", other.channel)]}),
        ),
        (
            evening,
            409,
            json!({"detail": "A recording for this time window already exists.", "id": id}),
        ),
    ] {
        assert_eq!(answered(&dvr.post(&app, "/recordings", body).await), (status, expected));
    }

    // Listed by start for its owner alone
    let listed = dvr.get(&app, "/recordings").await.json();
    assert_eq!((&listed[0]["id"], &listed[1]["id"]), (&json!(id), &padded["id"]));
    assert_eq!(other.get(&app, "/recordings").await.json(), json!([]));
    Ok(())
}

#[laravel::test]
async fn a_recording_is_changed_by_its_owner_alone(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let http = client::fake().with("*/broadcast/*", json!({}));
    let dvr = Dvr::new("owner").await?;
    let other = Dvr::new("other").await?;
    let (upcoming, _) = dvr.recording("scheduled", Values::new()).await?;
    let (running, _) = dvr
        .recording("recording", Values::new().set("proxy_network_id", "net-1"))
        .await?;
    let (finished, _) = dvr
        .recording("completed", Values::new().set("file_path", "missing/show.ts"))
        .await?;
    let missing = (404, json!({"detail": "Not found."}));
    for id in [upcoming, running, finished] {
        let one = format!("/recordings/{id}");
        for request in [
            app.get(one.as_str()),
            app.delete(one.as_str()),
            app.post(format!("{one}/stop")),
            app.post(format!("{one}/extend")).json(json!({"extra_minutes": 5})),
            app.post(format!("{one}/update-metadata"))
                .json(json!({"title": "Mine"})),
            app.post(format!("{one}/refresh-artwork")),
            app.post(format!("{one}/comskip")),
            app.get(format!("{one}/file")),
            app.get(format!("{one}/hls/index.m3u8")),
        ] {
            assert_eq!(answered(&other.sent(request).await), missing);
        }
    }

    // Moved later until it starts
    let later = |id: i64, minutes: Value| {
        let (app, dvr) = (&app, &dvr);
        async move {
            let body = json!({"extra_minutes": minutes});
            answered(&dvr.post(app, &format!("/recordings/{id}/extend"), body).await)
        }
    };
    assert_eq!(
        later(upcoming, json!(15)).await,
        (
            200,
            json!({"success": true, "new_end_time": "2026-12-02T21:15:00+00:00"})
        )
    );
    assert_eq!(later(upcoming, json!("soon")).await.0, 400);
    assert_eq!(later(running, json!(15)).await.0, 409);
    assert_eq!(later(finished, json!(15)).await.0, 400);

    let one = format!("/recordings/{finished}");
    let renamed = json!({"title": "Later Show", "description": " "});
    dvr.post(&app, &format!("{one}/update-metadata"), renamed)
        .await
        .assert_ok();
    let program = dvr.get(&app, &one).await.json()["custom_properties"]["program"].clone();
    assert_eq!(
        (&program["title"], &program["description"]),
        (&json!("Later Show"), &Value::Null)
    );
    dvr.post(&app, &format!("{one}/update-metadata"), json!({}))
        .await
        .assert_status(400);
    for action in ["refresh-artwork", "comskip"] {
        dvr.post(&app, &format!("{one}/{action}"), json!({})).await.assert_ok();
        // There's no file yet
        dvr.post(&app, &format!("/recordings/{upcoming}/{action}"), json!({}))
            .await
            .assert_status(400);
    }
    assert_eq!(queue.pushed::<IntegrateDvrRecordingToVod>().len(), 1);
    assert_eq!(queue.pushed::<EnrichDvrMetadata>().len(), 1);
    assert_eq!(queue.pushed::<ProcessComskipOnRecording>().len(), 1);

    // Stopped, a running one keeps what it has, and one that never started is gone
    http.assert_nothing_sent();
    for id in [running, upcoming] {
        assert_eq!(
            answered(&dvr.post(&app, &format!("/recordings/{id}/stop"), json!({})).await),
            (200, json!({"success": true, "status": "stopped"}))
        );
    }
    http.assert_sent(|request| request.url().ends_with("/broadcast/net-1/stop"));
    assert_eq!(status_of(running).await?.as_deref(), Some("post_processing"));
    assert_eq!(status_of(upcoming).await?.as_deref(), Some("cancelled"));
    assert_eq!(queue.pushed::<PostProcessDvrRecording>().len(), 1);
    dvr.get(&app, &format!("/recordings/{upcoming}"))
        .await
        .assert_status(404);
    dvr.post(&app, &format!("{one}/stop"), json!({}))
        .await
        .assert_status(409);

    dvr.sent(app.delete(one.as_str())).await.assert_status(204);
    assert_eq!(status_of(finished).await?, None);
    let (tomorrow, _) = dvr.recording("scheduled", Values::new()).await?;
    let (theirs, _) = other.recording("scheduled", Values::new()).await?;
    assert_eq!(
        dvr.post(&app, "/recordings/bulk-delete-upcoming", json!({}))
            .await
            .json(),
        json!({"success": true, "removed": 1})
    );
    assert_eq!(status_of(tomorrow).await?.as_deref(), Some("cancelled"));
    assert_eq!(status_of(theirs).await?.as_deref(), Some("scheduled"));
    Ok(())
}

#[laravel::test]
async fn a_shows_airings_are_recorded_by_a_series_rule(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let dvr = Dvr::new("owner").await?;
    let other = Dvr::new("other").await?;
    let first = dvr
        .programme("Evening News", "2026-12-02T18:00:00Z", "2026-12-02T19:00:00Z", 1)
        .await?;
    dvr.programme("Evening News", "2026-12-03T18:00:00Z", "2026-12-03T19:00:00Z", 2)
        .await?;
    dvr.programme("Cooking", "2026-12-02T19:00:00Z", "2026-12-02T20:00:00Z", 1)
        .await?;
    let recorded = |owner: i64| {
        db::table("dvr_recordings")
            .filter(col("user_id").eq(owner) & col("status").eq("scheduled"))
            .count()
    };

    let show = json!({"title": "Evening News", "tvg_id": "news.us"});
    let preview = dvr.post(&app, "/series-rules/preview", show.clone()).await.json();
    assert_eq!((&preview["total"], &preview["limit"]), (&json!(2), &json!(25)));
    let airing = &preview["matches"][0];
    assert_eq!(
        (
            &airing["id"],
            &airing["title"],
            &airing["tvg_id"],
            &airing["start_time"]
        ),
        (
            &json!(first),
            &json!("Evening News"),
            &json!("news.us"),
            &json!("2026-12-02T18:00:00+00:00")
        )
    );
    assert_eq!(airing["will_record"], true);
    assert_eq!(recorded(dvr.owner).await?, 0);

    let made = dvr.post(&app, "/series-rules", show.clone()).await.assert_ok().json();
    let rule = made["rules"][0].clone();
    assert_eq!(
        rule,
        json!({
            "id": rule["id"],
            "tvg_id": "news.us",
            "mode": "all",
            "title": "Evening News",
            "title_mode": "exact",
            "description": "",
            "description_mode": "contains",
            "channel_id": dvr.channel,
            "enabled": true,
        })
    );
    assert_eq!(recorded(dvr.owner).await?, 2);

    // The show's one rule, changed rather than added to
    let mut only_new = show.clone();
    only_new["mode"] = json!("new");
    only_new["title"] = json!("The Evening News");
    let changed = dvr.post(&app, "/series-rules", only_new).await.json();
    assert_eq!(changed["rules"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        (&changed["rules"][0]["id"], &changed["rules"][0]["mode"]),
        (&rule["id"], &json!("new"))
    );
    assert_eq!(dvr.get(&app, "/series-rules").await.json()["rules"], changed["rules"]);

    for (body, error) in [
        (json!({}), "A title is required"),
        (json!({"title": "News", "mode": "some"}), "mode must be 'all' or 'new'"),
        (
            json!({"title": "News", "title_mode": "regex"}),
            "regex title matching is not supported",
        ),
        (
            json!({"title": "News", "tvg_id": "nowhere"}),
            "No channel is mapped to this tvg_id",
        ),
        (
            json!({"title": "News", "channel_id": other.channel}),
            "channel_id does not exist",
        ),
    ] {
        assert_eq!(
            answered(&dvr.post(&app, "/series-rules", body).await),
            (400, json!({"error": error}))
        );
    }

    // Another user neither sees nor removes it
    assert_eq!(other.get(&app, "/series-rules").await.json(), json!({"rules": []}));
    let removed = other
        .sent(app.delete("/series-rules?title=Evening%20News"))
        .await
        .json();
    assert_eq!((&removed["removed"], &removed["rules"]), (&json!(0), &json!([])));
    let upcoming = json!({"title": "Evening News"});
    let theirs = other.post(&app, "/series-rules/bulk-remove", upcoming.clone()).await;
    assert_eq!(theirs.json(), json!({"success": true, "removed": 0}));
    assert_eq!(recorded(dvr.owner).await?, 2);

    // Its airings are dropped alone, or with it, and it finds them again
    db::table("dvr_recordings").delete().await?;
    dvr.post(&app, "/series-rules", show).await.assert_ok();
    let evaluated = dvr.post(&app, "/series-rules/evaluate", json!({})).await.json();
    assert_eq!(
        evaluated,
        json!({
            "success": true,
            "scheduled": 2,
            "details": [{"tvg_id": "news.us", "title": "Evening News", "status": "ok", "created": 2}],
        })
    );
    let dropped = dvr.post(&app, "/series-rules/bulk-remove", upcoming).await.json();
    assert_eq!(dropped, json!({"success": true, "removed": 2}));
    db::table("dvr_recordings").delete().await?;
    dvr.post(&app, "/series-rules/evaluate", json!({})).await.assert_ok();
    let removed = dvr.sent(app.delete("/series-rules?title=Evening%20News")).await.json();
    assert_eq!(removed, json!({"success": true, "rules": [], "removed": 2}));
    dvr.sent(app.delete("/series-rules")).await.assert_status(400);
    Ok(())
}

/// Files are played by their owner's login, by a guest's only for the guest's own recordings, and
/// by a signed URL.
#[laravel::test]
async fn a_recording_is_played_by_those_who_may(app: Application) -> laravel::Result<()> {
    let dvr = Dvr::new("owner").await?;
    let other = Dvr::new("other").await?;
    let guest = |username: &str, enabled: bool| {
        insert(
            "playlist_auths",
            Values::new()
                .set("name", username)
                .set("username", username)
                .set("password", "secret")
                .set("dvr_enabled", enabled)
                .set("user_id", dvr.owner),
        )
    };
    let (den, attic) = (guest("den", true).await?, guest("attic", true).await?);
    for auth in [den, attic] {
        let assigned = Values::new()
            .set("playlist_auth_id", auth)
            .set("authenticatable_type", "playlist")
            .set("authenticatable_id", dvr.playlist);
        insert("authenticatables", assigned).await?;
    }
    let root = app::support::storage::disk_root("dvr").expect("the DVR disk");
    let folder = format!("dvr-api/{}", laravel::str::uuid());
    std::fs::create_dir_all(root.join(&folder))?;
    std::fs::write(root.join(&folder).join("show.ts"), "0123456789")?;
    std::fs::write(root.join(&folder).join("show.edl"), "0.00 10.50 0\n20 30 3\n")?;
    let (id, uuid) = dvr
        .recording(
            "completed",
            Values::new()
                .set("file_path", format!("{folder}/show.ts"))
                .set("playlist_auth_id", den),
        )
        .await?;

    let file = format!("/recordings/{id}/file");
    let own = format!("/dvr/owner/{}/{uuid}", dvr.uuid);
    for request in [
        dvr.sent(app.get(file.as_str())),
        app.get(format!("{own}.ts")),
        app.get(own.as_str()),
        app.get(format!("/dvr/den/secret/{uuid}.ts")),
        app.get(app::support::url::signed_relative(&format!("/dvr/signed/{uuid}.ts"))),
    ] {
        let response = request.await;
        response.assert_ok().assert_header("content-type", "video/mp2t");
        assert_eq!(response.text(), "0123456789");
    }
    let part = app.get(format!("{own}.ts")).header("Range", "bytes=2-5").await;
    part.assert_status(206).assert_header("content-range", "bytes 2-5/10");
    assert_eq!(part.text(), "2345");
    assert_eq!(
        app.get(format!("{own}/edl")).await.json(),
        json!([{"start": 0, "end": 10.5}])
    );
    dvr.get(&app, &format!("/recordings/{id}/hls/index.m3u8"))
        .await
        .assert_redirect_to(format!("http://localhost{file}"));

    // Another guest of the playlist, another user, a wrong login and a signature for another URL
    let (_, unsigned) = other.recording("completed", Values::new()).await?;
    let signed = app::support::url::signed_relative(&format!("/dvr/signed/{unsigned}.ts"));
    for (path, status) in [
        (format!("/dvr/attic/secret/{uuid}.ts"), 404),
        (format!("/dvr/other/{}/{uuid}.ts", other.uuid), 404),
        (format!("/dvr/den/wrong/{uuid}.ts"), 401),
        (format!("/dvr/den/wrong/{uuid}/edl"), 401),
        (format!("/dvr/signed/{uuid}.ts"), 403),
        (signed.replace(&unsigned, &uuid), 403),
    ] {
        app.get(path).await.assert_status(status);
    }
    let auth = db::table("playlist_auths").filter(col("id").eq(den));
    auth.update(Values::new().set("dvr_enabled", false)).await?;
    app.get(format!("/dvr/den/secret/{uuid}.ts")).await.assert_status(404);

    // While it records, the proxy's playlist, its segments at the proxy's public address
    let recording = |status: &str, network: Option<&str>| {
        db::table("dvr_recordings").filter(col("id").eq(id)).update(
            Values::new()
                .set("status", status)
                .set("proxy_network_id", network)
                .set("file_path", None::<String>),
        )
    };
    recording("recording", Some("net-1")).await?;
    let http = client::fake().with(
        "*/broadcast/net-1/live.m3u8",
        client::response().body("#EXTM3U\n#EXTINF:6,\nlive000001.ts\n"),
    );
    let live = "#EXTM3U\n#EXTINF:6,\nhttp://localhost/m3u-proxy/broadcast/net-1/segment/live000001.ts\n";
    for request in [
        app.get(format!("{own}/live.m3u8")),
        app.get(format!("{own}.ts")),
        dvr.sent(app.get(format!("/recordings/{id}/hls/index.m3u8"))),
        app.get(app::support::url::signed_relative(&format!(
            "/dvr/signed/{uuid}/live.m3u8"
        ))),
    ] {
        let response = request.await;
        response
            .assert_ok()
            .assert_header("content-type", "application/vnd.apple.mpegurl");
        assert_eq!(response.text(), live);
    }
    drop(http);
    let _http = client::fake().with("*", 502);
    app.get(format!("{own}/live.m3u8")).await.assert_status(503);
    recording("failed", None).await?;
    app.get(format!("{own}/live.m3u8")).await.assert_status(404);
    app.get(format!("{own}.ts")).await.assert_status(404);
    Ok(())
}

fn app_with_proxy_token() -> Application {
    app::testing::configure()
        .with_env("M3U_PROXY_TOKEN", "proxy-token")
        .create()
}

#[laravel::test(app = app_with_proxy_token)]
async fn the_proxy_says_when_a_recording_ends(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let dvr = Dvr::new("owner").await?;
    let rule = insert(
        "dvr_recording_rules",
        Values::new()
            .set("user_id", dvr.owner)
            .set("dvr_setting_id", dvr.setting)
            .set("type", "manual"),
    )
    .await?;
    let (ended, uuid) = dvr
        .recording("recording", Values::new().set("proxy_network_id", "net-1"))
        .await?;
    let (failed, _) = dvr
        .recording(
            "recording",
            Values::new()
                .set("proxy_network_id", "net-2")
                .set("dvr_recording_rule_id", rule),
        )
        .await?;
    let told = |body: Value| {
        let request = app.post("/api/dvr/callback").header("X-API-Token", "proxy-token");
        async move { answered(&request.json(body).await) }
    };
    let done = json!({"network_id": uuid, "event": "programme_ended"});
    for request in [
        app.post("/api/dvr/callback"),
        app.post("/api/dvr/callback").header("X-API-Token", "wrong"),
    ] {
        request.json(done.clone()).await.assert_status(401);
    }
    assert_eq!(status_of(ended).await?.as_deref(), Some("recording"));

    // By the recording's UUID, its network or the id in the stream's metadata
    assert_eq!(told(done).await, (200, json!({"status": "ok"})));
    assert_eq!(status_of(ended).await?.as_deref(), Some("post_processing"));
    assert_eq!(queue.pushed::<PostProcessDvrRecording>().len(), 1);
    let nowhere = laravel::str::uuid().to_string();
    let failure = json!({
        "network_id": nowhere,
        "event": "broadcast_failed",
        "data": {"recording_db_id": failed, "error": "The provider hung up"},
    });
    assert_eq!(told(failure).await, (200, json!({"status": "ok"})));
    let row: (String, Option<String>, Option<String>) = db::table("dvr_recordings")
        .select(["status", "error_message", "proxy_network_id"])
        .filter(col("id").eq(failed))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(row, ("failed".into(), Some("The provider hung up".into()), None));
    // Its one-shot rule is spent
    assert!(
        !db::table("dvr_recording_rules")
            .filter(col("id").eq(rule))
            .exists()
            .await?
    );

    let gone = json!({"network_id": nowhere, "event": "programme_ended"});
    assert_eq!(told(gone).await.1["reason"], "recording not found");
    assert_eq!(told(json!({"event": "programme_ended"})).await.0, 422);
    Ok(())
}
