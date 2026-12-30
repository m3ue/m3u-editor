//! The Xtream API's DVR actions: the owner's login reads and records for the whole playlist, a
//! guest's only what that guest recorded.

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel::{broadcast, queue};
use serde_json::{Value, json};

const NOW: &str = "2026-12-02T12:30:00Z";

fn at(time: &str) -> Timestamp {
    time.parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A playlist that records its one channel, `news.us` in its guide, and two guests who may too.
struct Dvr {
    owner: i64,
    setting: i64,
    channel: i64,
    epg: i64,
    password: String,
    den: i64,
    attic: i64,
}

impl Dvr {
    async fn new() -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
        )
        .await?;
        let password = laravel::str::uuid().to_string();
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", "Provider")
                .set("uuid", password.as_str())
                .set("user_id", owner),
        )
        .await?;
        let setting = insert(
            "dvr_settings",
            Values::new()
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("enabled", true)
                .set("enable_comskip", true),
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
        let channel = channel(owner, playlist, Some(mapped)).await?;
        let guest = |username: &'static str| async move {
            let auth = insert(
                "playlist_auths",
                Values::new()
                    .set("name", username)
                    .set("username", username)
                    .set("password", "secret")
                    .set("dvr_enabled", true)
                    .set("user_id", owner),
            )
            .await?;
            let assigned = Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlist);
            insert("authenticatables", assigned).await?;
            Ok::<i64, laravel::Error>(auth)
        };
        Ok(Self {
            owner,
            setting,
            channel,
            epg,
            password,
            den: guest("den").await?,
            attic: guest("attic").await?,
        })
    }

    async fn recording(&self, status: &str, auth: Option<i64>, start: &str, values: Values) -> laravel::Result<String> {
        let uuid = laravel::str::uuid();
        let recording = values
            .set("uuid", uuid)
            .set("user_id", self.owner)
            .set("dvr_setting_id", self.setting)
            .set("channel_id", self.channel)
            .set("playlist_auth_id", auth)
            .set("title", "Evening News")
            .set("status", status)
            .set("scheduled_start", at(start))
            .set("scheduled_end", at(start) + 1.hours());
        insert("dvr_recordings", recording).await?;
        Ok(uuid.to_string())
    }

    async fn programme(&self, title: &str, start: &str, end: &str, episode: i32) -> laravel::Result<()> {
        let programme = Values::new()
            .set("epg_id", self.epg)
            .set("epg_channel_id", "news.us")
            .set("title", title)
            .set("start_time", at(start))
            .set("end_time", at(end))
            .set("season", 1)
            .set("episode", episode);
        insert("epg_programmes", programme).await?;
        Ok(())
    }

    /// An action's answer to a login (`owner`, `den` or `attic`), its query given as sent.
    async fn ask(&self, app: &Application, login: &str, action: &str) -> (u16, Value) {
        let password = if login == "owner" { &self.password } else { "secret" };
        let path = format!("/player_api.php?username={login}&password={password}&action={action}");
        let response = app.get(path).await;
        (response.status().as_u16(), response.json())
    }
}

async fn channel(owner: i64, playlist: i64, mapped: Option<i64>) -> laravel::Result<i64> {
    let channel = Values::new()
        .set("user_id", owner)
        .set("playlist_id", playlist)
        .set("title", "News")
        .set("name", "News")
        .set("url", "http://203.0.113.10/live/u/p/1.ts")
        .set("enabled", true)
        .set("epg_channel_id", mapped);
    insert("channels", channel).await
}

/// The values of `key` in a list's rows.
fn plucked<'a>(rows: &'a Value, key: &str) -> Vec<&'a Value> {
    rows.as_array().expect("a list").iter().map(|row| &row[key]).collect()
}

#[laravel::test]
async fn a_login_reads_the_recordings_it_may(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let dvr = Dvr::new().await?;
    let shared = Values::new()
        .set("file_path", "evening-news.mp4")
        .set("file_size_bytes", 1024_i64.pow(3) / 4);
    let mine = dvr
        .recording("completed", None, "2026-12-01T18:00:00Z", shared.clone())
        .await?;
    let dens = dvr
        .recording("completed", Some(dvr.den), "2026-12-01T18:00:00Z", shared)
        .await?;
    let live = dvr
        .recording(
            "recording",
            Some(dvr.den),
            "2026-12-02T12:00:00Z",
            Values::new().set("actual_start", at("2026-12-02T12:00:00Z")),
        )
        .await?;

    let (_, all) = dvr.ask(&app, "owner", "get_dvr_recordings").await;
    assert_eq!(plucked(&all, "uuid"), [&json!(live), &json!(dens), &json!(mine)]);
    let (_, own) = dvr.ask(&app, "den", "get_dvr_recordings").await;
    assert_eq!(plucked(&own, "uuid"), [&json!(live), &json!(dens)]);
    assert_eq!(dvr.ask(&app, "attic", "get_dvr_recordings").await, (200, json!([])));
    for (query, expected) in [
        ("status=recording", vec![&live]),
        ("limit=1&offset=1", vec![&dens]),
        ("status=unknown&offset=2", vec![&mine]),
    ] {
        let (_, page) = dvr.ask(&app, "owner", &format!("get_dvr_recordings&{query}")).await;
        let expected: Vec<Value> = expected.into_iter().map(|uuid| json!(uuid)).collect();
        assert_eq!(plucked(&page, "uuid"), expected.iter().collect::<Vec<_>>());
    }

    // Each plays with the login that asked
    let (_, one) = dvr
        .ask(&app, "den", &format!("get_dvr_recording&recording_id={dens}"))
        .await;
    let url = format!("http://localhost/dvr/den/secret/{dens}");
    assert_eq!(one["stream_url"], format!("{url}.mp4"));
    assert_eq!(one["edl_url"], format!("{url}/edl"));
    assert_eq!((&one["live_url"], &one["channel_name"]), (&Value::Null, &json!("News")));
    assert_eq!(one["scheduled_start"], "2026-12-01T18:00:00+00:00");
    let (_, one) = dvr
        .ask(&app, "owner", &format!("get_dvr_recording&recording_id={live}"))
        .await;
    let url = format!("http://localhost/dvr/owner/{}/{live}/live.m3u8", dvr.password);
    assert_eq!((&one["live_url"], &one["stream_url"]), (&json!(url), &Value::Null));
    assert_eq!(one["elapsed_seconds"], 1800);
    let theirs = format!("get_dvr_recording&recording_id={mine}");
    for (login, action, expected) in [
        ("den", theirs.as_str(), (404, "Recording not found")),
        ("attic", theirs.as_str(), (404, "Recording not found")),
        (
            "owner",
            "get_dvr_recording",
            (400, "recording_id parameter is required"),
        ),
    ] {
        assert_eq!(
            dvr.ask(&app, login, action).await,
            (expected.0, json!({"error": expected.1}))
        );
    }

    // A file two recordings share is on the disk once
    let quarter = 1024_i64.pow(3) / 4;
    let settings = db::table("dvr_settings").filter(col("id").eq(dvr.setting));
    settings.update(Values::new().set("global_disk_quota_gb", 1)).await?;
    assert_eq!(
        dvr.ask(&app, "owner", "get_dvr_storage").await.1,
        json!({
            "used_bytes": quarter,
            "quota_bytes": quarter * 4,
            "percent_used": 25,
            "recording_count": 3,
            "scope": "account",
        })
    );
    let den = db::table("playlist_auths").filter(col("id").eq(dvr.den));
    den.update(Values::new().set("dvr_storage_quota_gb", 2)).await?;
    let (_, used) = dvr.ask(&app, "den", "get_dvr_storage").await;
    assert_eq!(
        (&used["quota_bytes"], &used["recording_count"], &used["scope"]),
        (&json!(quarter * 8), &json!(2), &json!("guest"))
    );
    let (_, unused) = dvr.ask(&app, "attic", "get_dvr_storage").await;
    assert_eq!(
        (&unused["used_bytes"], &unused["quota_bytes"], &unused["percent_used"]),
        (&json!(0), &Value::Null, &Value::Null)
    );

    // Nothing for a guest without DVR, nor for anyone while the playlist's is off
    let denied = (403, json!({"error": "DVR access denied"}));
    let attic = db::table("playlist_auths").filter(col("id").eq(dvr.attic));
    attic.update(Values::new().set("dvr_enabled", false)).await?;
    assert_eq!(dvr.ask(&app, "attic", "get_dvr_recordings").await, denied);
    let settings = db::table("dvr_settings").filter(col("id").eq(dvr.setting));
    settings.update(Values::new().set("enabled", false)).await?;
    for action in [
        "get_dvr_recordings",
        "get_dvr_storage",
        "schedule_dvr",
        "search_epg_shows&q=news",
    ] {
        assert_eq!(dvr.ask(&app, "owner", action).await, denied);
        assert_eq!(dvr.ask(&app, "den", action).await, denied);
    }
    Ok(())
}

#[laravel::test]
async fn a_show_found_in_the_guide_is_recorded_for_its_login(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let dvr = Dvr::new().await?;
    for (title, start, end, episode) in [
        ("Evening News", "2026-12-02T12:00:00Z", "2026-12-02T13:00:00Z", 1),
        ("Evening News", "2026-12-02T18:00:00Z", "2026-12-02T19:00:00Z", 2),
        ("The Evening News", "2026-12-03T18:00:00Z", "2026-12-03T19:00:00Z", 3),
        ("Newsroom 100%", "2026-12-02T20:00:00Z", "2026-12-02T21:00:00Z", 1),
        ("Cooking", "2026-12-02T19:00:00Z", "2026-12-02T20:00:00Z", 1),
        ("Evening News", "2026-11-30T18:00:00Z", "2026-11-30T19:00:00Z", 9),
    ] {
        dvr.programme(title, start, end, episode).await?;
    }
    // Another user's channel, on the same guide
    let stranger = insert(
        "users",
        Values::new()
            .set("name", "stranger")
            .set("email", "stranger@example.com")
            .set("password", "unused"),
    )
    .await?;
    let elsewhere = insert(
        "playlists",
        Values::new()
            .set("name", "Elsewhere")
            .set("uuid", laravel::str::uuid())
            .set("user_id", stranger),
    )
    .await?;
    let theirs = channel(stranger, elsewhere, None).await?;

    let (_, shows) = dvr.ask(&app, "den", "search_epg_shows&q=NEWS").await;
    assert_eq!(
        plucked(&shows, "normalized_title"),
        [&json!("evening news"), &json!("newsroom 100")]
    );
    let show = &shows[0];
    assert_eq!(
        (
            &show["episode_count"],
            &show["next_airing_at"],
            &show["has_series_rule"]
        ),
        (&json!(3), &json!("2026-12-02T18:00:00+00:00"), &json!(false))
    );
    assert_eq!(
        show["channels"],
        json!([{"channel_id": dvr.channel, "channel_name": "News"}])
    );
    assert_eq!(plucked(&show["airing_now"], "episode"), [&json!(1)]);
    assert_eq!(
        plucked(&show["recent_episodes"], "episode"),
        [&json!(2), &json!(3), &json!(1)]
    );
    // A wildcard is what the user typed
    let (_, shows) = dvr.ask(&app, "den", "search_epg_shows&q=0%25").await;
    assert_eq!(plucked(&shows, "display_title"), [&json!("Newsroom 100%")]);
    assert_eq!(dvr.ask(&app, "den", "search_epg_shows&q=n").await.0, 400);

    // A series rule, once per login
    let create = format!("create_dvr_series_rule&title=Evening%20News&channel_id={}", dvr.channel);
    let (status, made) = dvr.ask(&app, "den", &create).await;
    assert_eq!((status, &made["success"]), (200, &json!(true)), "{made}");
    let rule = made["rule_id"].as_i64().expect("a rule");
    let (status, again) = dvr.ask(&app, "den", &create).await;
    assert_eq!(
        (status, &again["duplicate"], &again["rule_id"]),
        (409, &json!(true), &json!(rule))
    );
    let recorded: Vec<Option<i64>> = db::table("dvr_recordings")
        .filter(col("dvr_recording_rule_id").eq(rule))
        .pluck("playlist_auth_id")
        .await?;
    assert_eq!(recorded, [Some(dvr.den); 3]);
    let (_, found) = dvr.ask(&app, "den", "search_epg_shows&q=evening").await;
    assert_eq!(found[0]["series_rule_id"], rule);
    let (_, found) = dvr.ask(&app, "attic", "search_epg_shows&q=evening").await;
    assert_eq!(found[0]["has_series_rule"], false);
    assert_eq!(
        dvr.ask(&app, "den", "create_dvr_series_rule").await,
        (400, json!({"error": "title is required"}))
    );
    let not_ours = format!("create_dvr_series_rule&title=Cooking&channel_id={theirs}");
    assert_eq!(
        dvr.ask(&app, "den", &not_ours).await,
        (404, json!({"error": "Channel not found"}))
    );

    // Listed, changed and removed by the login that made it, or the owner's
    let (_, rules) = dvr.ask(&app, "den", "list_dvr_series_rules").await;
    assert_eq!(plucked(&rules, "id"), [&json!(rule)]);
    assert_eq!(rules[0]["recording_count"], 3);
    assert_eq!(dvr.ask(&app, "attic", "list_dvr_series_rules").await, (200, json!([])));
    for action in ["update_dvr_series_rule&priority=9", "delete_dvr_series_rule"] {
        assert_eq!(
            dvr.ask(&app, "attic", &format!("{action}&rule_id={rule}")).await,
            (404, json!({"error": "Series rule not found"}))
        );
    }
    let (_, rules) = dvr.ask(&app, "owner", "list_dvr_series_rules").await;
    assert_eq!(plucked(&rules, "id"), [&json!(rule)]);
    let removed = dvr
        .ask(&app, "den", &format!("delete_dvr_series_rule&rule_id={rule}"))
        .await;
    assert_eq!(removed, (200, json!({"success": true})));
    assert_eq!(dvr.ask(&app, "owner", "list_dvr_series_rules").await.1, json!([]));
    Ok(())
}

#[laravel::test]
async fn an_airing_is_scheduled_cancelled_and_deleted(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let dvr = Dvr::new().await?;
    let schedule = |start: &str, end: &str| {
        format!(
            "schedule_dvr&channel_id={}&title=Match&start_time={start}&end_time={end}",
            dvr.channel
        )
    };
    let tonight = schedule("2026-12-02T20:00:00Z", "2026-12-02T22:00:00Z");
    for (action, status, code) in [
        ("schedule_dvr".to_owned(), 400, Value::Null),
        (schedule("later", "much-later"), 422, json!("invalid_datetime")),
        (
            schedule("2026-12-02T22:00:00Z", "2026-12-02T20:00:00Z"),
            422,
            json!("invalid_time_window"),
        ),
        (
            schedule("2026-12-02T08:00:00Z", "2026-12-02T09:00:00Z"),
            422,
            json!("window_in_past"),
        ),
        (
            schedule("2026-12-02T20:00:00Z", "2026-12-04T20:00:00Z"),
            422,
            json!("duration_too_long"),
        ),
        (
            format!("{tonight}&start_early_seconds=90000"),
            422,
            json!("invalid_padding"),
        ),
        (tonight.replace("channel_id=", "channel_id=9"), 404, Value::Null),
    ] {
        let (answered, body) = dvr.ask(&app, "den", &action).await;
        assert_eq!((answered, &body["code"]), (status, &code), "{action}: {body}");
    }
    let (status, made) = dvr.ask(&app, "den", &format!("{tonight}&start_early_seconds=60")).await;
    assert_eq!((status, &made["message"]), (200, &json!("Recording scheduled: Match")));
    let (status, again) = dvr.ask(&app, "den", &tonight).await;
    assert_eq!((status, &again["rule_id"]), (409, &made["rule_id"]));
    let (_, listed) = dvr.ask(&app, "den", "get_dvr_recordings").await;
    assert_eq!(listed[0]["scheduled_start"], "2026-12-02T19:59:00+00:00");
    assert_eq!(listed[0]["scheduled_end"], "2026-12-02T22:00:30+00:00");
    let scheduled = listed[0]["uuid"].as_str().expect("a recording").to_owned();

    // A guest at the login's limit of recordings at once
    let attic = db::table("playlist_auths").filter(col("id").eq(dvr.attic));
    attic
        .update(Values::new().set("dvr_max_concurrent_recordings", 1))
        .await?;
    dvr.recording("recording", Some(dvr.attic), "2026-12-02T12:00:00Z", Values::new())
        .await?;
    assert_eq!(
        dvr.ask(&app, "attic", &tonight).await,
        (422, json!({"error": "Concurrent recording limit reached"}))
    );

    let root = app::support::storage::disk_root("dvr").expect("the DVR disk");
    let folder = format!("xtream-dvr/{}", laravel::str::uuid());
    std::fs::create_dir_all(root.join(&folder))?;
    let file = root.join(&folder).join("match.ts");
    std::fs::write(&file, "ts")?;
    let recorded = dvr
        .recording(
            "completed",
            Some(dvr.den),
            "2026-12-01T18:00:00Z",
            Values::new().set("file_path", format!("{folder}/match.ts")),
        )
        .await?;
    let cancel = format!("cancel_dvr_recording&recording_id={scheduled}");
    let delete = format!("delete_dvr_recording&recording_id={recorded}");
    for (login, action, error) in [
        ("attic", &cancel, "Recording not found or not cancellable"),
        ("attic", &delete, "Recording not found or not deletable"),
        // Only what hasn't finished is cancelled, and only what has is deleted
        (
            "den",
            &format!("cancel_dvr_recording&recording_id={recorded}"),
            "Recording not found or not cancellable",
        ),
        (
            "den",
            &format!("delete_dvr_recording&recording_id={scheduled}"),
            "Recording not found or not deletable",
        ),
    ] {
        assert_eq!(dvr.ask(&app, login, action).await, (404, json!({"error": error})));
    }
    assert!(file.exists());
    for action in [&cancel, &delete] {
        assert_eq!(dvr.ask(&app, "den", action).await, (200, json!({"success": true})));
    }
    let left: Vec<(laravel::str::Uuid, String)> = db::table("dvr_recordings")
        .select(["uuid", "status"])
        .filter(col("playlist_auth_id").eq(dvr.den))
        .get()
        .await?;
    assert_eq!(left.len(), 1);
    assert_eq!((left[0].0.to_string(), left[0].1.as_str()), (scheduled, "cancelled"));
    assert!(!file.exists());
    Ok(())
}
