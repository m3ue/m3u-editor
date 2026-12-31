//! A login on an alias that limits its groups, or on a custom playlist, reaches the recordings of
//! the channels it serves, not everything filed under the playlist behind it.

use app::dvr::scheduler::Scheduler;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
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

/// A playlist recording a "News" and an "Adult" channel, and an alias of it that only serves
/// "News", with a login of its own ("alias") and a guest's ("guest").
struct Fixture {
    owner: i64,
    setting: i64,
    alias: i64,
    alias_uuid: String,
    guest: i64,
    allowed: i64,
    hidden: i64,
    allowed_recording: String,
    hidden_recording: String,
}

impl Fixture {
    async fn new() -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
        )
        .await?;
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner),
        )
        .await?;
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
        let (allowed, allowed_recording) = Self::channel(owner, playlist, setting, "News").await?;
        let (hidden, hidden_recording) = Self::channel(owner, playlist, setting, "Adult").await?;
        let alias_uuid = laravel::str::uuid().to_string();
        let alias = insert(
            "playlist_aliases",
            Values::new()
                .set("name", "Alias")
                .set("uuid", alias_uuid.as_str())
                .set("playlist_id", playlist)
                .set("user_id", owner)
                .set("username", "alias")
                .set("password", "secret")
                .set("group_filter", json!({"selected_groups": ["News"]})),
        )
        .await?;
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
                .set("authenticatable_type", "alias")
                .set("authenticatable_id", alias),
        )
        .await?;
        Ok(Self {
            owner,
            setting,
            alias,
            alias_uuid,
            guest,
            allowed,
            hidden,
            allowed_recording,
            hidden_recording,
        })
    }

    /// A channel in a group of this name, with a finished recording: its id and the recording's
    /// uuid.
    async fn channel(owner: i64, playlist: i64, setting: i64, group: &str) -> laravel::Result<(i64, String)> {
        let group_id = insert(
            "groups",
            Values::new()
                .set("name", group)
                .set("name_internal", group)
                .set("type", "live")
                .set("user_id", owner)
                .set("playlist_id", playlist),
        )
        .await?;
        let channel = insert(
            "channels",
            Values::new()
                .set("title", group)
                .set("name", group)
                .set("url", format!("http://203.0.113.10/{group}.ts"))
                .set("enabled", true)
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("group_id", group_id)
                .set("group", group)
                .set("group_internal", group),
        )
        .await?;
        let uuid = laravel::str::uuid().to_string();
        insert(
            "dvr_recordings",
            Values::new()
                .set("uuid", uuid.as_str())
                .set("user_id", owner)
                .set("dvr_setting_id", setting)
                .set("channel_id", channel)
                .set("title", format!("{group} Show"))
                .set("status", "completed")
                .set("scheduled_start", from_now(-120))
                .set("scheduled_end", from_now(-60)),
        )
        .await?;
        Ok((channel, uuid))
    }

    /// "The Show" on both channels' guides, first on the allowed one.
    async fn air_the_show(&self) -> laravel::Result<()> {
        let epg = insert("epgs", Values::new().set("name", "Guide").set("user_id", self.owner)).await?;
        for (id, channel, start) in [("news", self.allowed, 60), ("adult", self.hidden, 180)] {
            let epg_channel = insert(
                "epg_channels",
                Values::new()
                    .set("name", id)
                    .set("channel_id", id)
                    .set("epg_id", epg)
                    .set("user_id", self.owner),
            )
            .await?;
            db::table("channels")
                .filter(col("id").eq(channel))
                .update(Values::new().set("epg_channel_id", epg_channel))
                .await?;
            insert(
                "epg_programmes",
                Values::new()
                    .set("epg_id", epg)
                    .set("epg_channel_id", id)
                    .set("title", "The Show")
                    .set("start_time", from_now(start))
                    .set("end_time", from_now(start + 60)),
            )
            .await?;
        }
        Ok(())
    }
}

async fn ask(app: &Application, login: &str, action: &str, input: Value) -> (u16, Value) {
    let mut body = json!({"username": login, "password": "secret", "action": action});
    for (key, value) in input.as_object().expect("the input") {
        body[key] = value.clone();
    }
    let response = app.post("/player_api.php").json(body).await;
    (response.status().as_u16(), response.json())
}

async fn schedule() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    Scheduler {
        now: laravel::now().timestamp(),
        timezone: settings.timezone(),
        settings: &settings,
    }
    .match_and_schedule(24 * 60, None)
    .await
}

async fn rules() -> laravel::Result<u64> {
    db::table("dvr_recording_rules").count().await
}

#[laravel::test]
async fn a_filtered_alias_reaches_only_its_channels_recordings(app: Application) -> laravel::Result<()> {
    let (_queue, _broadcasts) = (queue::fake(), broadcast::fake());
    let dvr = Fixture::new().await?;

    let listed = |recordings: Value| -> Vec<Value> {
        let rows = recordings.as_array().expect("the recordings");
        rows.iter().map(|row| row["uuid"].clone()).collect()
    };
    let (_, recordings) = ask(&app, "alias", "get_dvr_recordings", json!({})).await;
    assert_eq!(listed(recordings), [json!(dvr.allowed_recording)]);
    let (_, storage) = ask(&app, "alias", "get_dvr_storage", json!({})).await;
    assert_eq!(storage["recording_count"], 1);
    // The guest has none of their own
    let (_, recordings) = ask(&app, "guest", "get_dvr_recordings", json!({})).await;
    assert_eq!(recordings, json!([]));

    let hidden = json!({"recording_id": dvr.hidden_recording});
    for action in ["get_dvr_recording", "cancel_dvr_recording", "delete_dvr_recording"] {
        assert_eq!(ask(&app, "alias", action, hidden.clone()).await.0, 404, "{action}");
    }
    // Nor does the alias's address stream it
    let edl = |uuid: &str| format!("/dvr/owner/{}/{uuid}/edl", dvr.alias_uuid);
    app.get(edl(&dvr.hidden_recording)).await.assert_not_found();
    app.get(edl(&dvr.allowed_recording)).await.assert_ok();
    // The alias's own login plays the ones its list gives it, until it expires
    let own = |uuid: &str| format!("/dvr/alias/secret/{uuid}/edl");
    app.get(own(&dvr.allowed_recording)).await.assert_ok();
    app.get(own(&dvr.hidden_recording)).await.assert_not_found();
    let expires = |at: Option<Timestamp>| {
        db::table("playlist_aliases")
            .filter(col("id").eq(dvr.alias))
            .update(Values::new().set("expires_at", at))
    };
    expires(Some(from_now(-24 * 60))).await?;
    app.get(own(&dvr.allowed_recording)).await.assert_unauthorized();
    expires(None).await?;

    let allowed = json!({"recording_id": dvr.allowed_recording});
    assert_eq!(ask(&app, "alias", "delete_dvr_recording", allowed).await.0, 200);
    let left: Vec<String> = db::table("dvr_recordings").pluck("title").await?;
    assert_eq!(left, ["Adult Show"]);

    // An alias without limits reaches them all
    db::table("playlist_aliases")
        .filter(col("id").eq(dvr.alias))
        .update(Values::new().set("group_filter", None::<Value>))
        .await?;
    let (_, recordings) = ask(&app, "alias", "get_dvr_recordings", json!({})).await;
    assert_eq!(listed(recordings), [json!(dvr.hidden_recording)]);
    Ok(())
}

#[laravel::test]
async fn a_filtered_alias_records_only_its_channels(app: Application) -> laravel::Result<()> {
    let (_queue, _broadcasts) = (queue::fake(), broadcast::fake());
    let dvr = Fixture::new().await?;
    let (start, end) = (from_now(60).to_string(), from_now(120).to_string());
    let on = |channel: i64| json!({"channel_id": channel, "title": "Late", "start_time": start, "end_time": end});
    for login in ["alias", "guest"] {
        for action in ["schedule_dvr", "create_dvr_series_rule"] {
            let before = rules().await?;
            assert_eq!(
                ask(&app, login, action, on(dvr.hidden)).await.0,
                404,
                "{login} {action}"
            );
            assert_eq!(rules().await?, before);
        }
        let (status, made) = ask(&app, login, "create_dvr_series_rule", on(dvr.allowed)).await;
        assert_eq!(status, 200, "{login}: {made}");
        let moved = json!({"rule_id": made["rule_id"], "channel_id": dvr.hidden});
        assert_eq!(ask(&app, login, "update_dvr_series_rule", moved).await.0, 404);
        assert_eq!(ask(&app, login, "schedule_dvr", on(dvr.allowed)).await.0, 200);
    }

    // A rule on any channel has nothing to limit it by, unless it's a guest's
    let any = json!({"title": "Anything"});
    let (status, refused) = ask(&app, "alias", "create_dvr_series_rule", any.clone()).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(ask(&app, "guest", "create_dvr_series_rule", any).await.0, 200);
    Ok(())
}

#[laravel::test]
async fn a_guests_rule_on_any_channel_keeps_to_their_aliass(_app: Application) -> laravel::Result<()> {
    let (_queue, _broadcasts) = (queue::fake(), broadcast::fake());
    let dvr = Fixture::new().await?;
    dvr.air_the_show().await?;
    let rule = |guest: Option<i64>| {
        insert(
            "dvr_recording_rules",
            Values::new()
                .set("user_id", dvr.owner)
                .set("dvr_setting_id", dvr.setting)
                .set("playlist_auth_id", guest)
                .set("type", "series")
                .set("series_title", "The Show")
                .set("match_mode", "contains")
                .set("enabled", true),
        )
    };
    let (guests, owners) = (rule(Some(dvr.guest)).await?, rule(None).await?);
    schedule().await?;
    let recorded = |rule: i64| {
        db::table("dvr_recordings")
            .filter(col("dvr_recording_rule_id").eq(rule))
            .order_by(col("scheduled_start").asc())
            .pluck::<i64>("channel_id")
    };
    assert_eq!(recorded(guests).await?, [dvr.allowed]);
    // The owner's takes the rest (the guest's has the first showing)
    assert_eq!(recorded(owners).await?, [dvr.hidden]);
    Ok(())
}

#[laravel::test]
async fn a_custom_playlist_records_only_its_channels(app: Application) -> laravel::Result<()> {
    let (_queue, _broadcasts) = (queue::fake(), broadcast::fake());
    let dvr = Fixture::new().await?;
    dvr.air_the_show().await?;
    let address = laravel::str::uuid().to_string();
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Custom")
            .set("uuid", address.as_str())
            .set("user_id", dvr.owner),
    )
    .await?;
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("channel_id", dvr.allowed)
                .set("custom_playlist_id", custom),
        )
        .await?;
    db::table("authenticatables")
        .update(
            Values::new()
                .set("authenticatable_type", "custom_playlist")
                .set("authenticatable_id", custom),
        )
        .await?;
    let as_owner = async |action: &str, input: Value| {
        let mut body = json!({"username": "owner", "password": address, "action": action});
        for (key, value) in input.as_object().expect("the input") {
            body[key] = value.clone();
        }
        let response = app.post("/player_api.php").json(body).await;
        (response.status().as_u16(), response.json())
    };

    let any = json!({"title": "The Show"});
    assert_eq!(ask(&app, "guest", "create_dvr_series_rule", any.clone()).await.0, 200);
    schedule().await?;
    let recorded = || {
        db::table("dvr_recordings")
            .filter(col("dvr_recording_rule_id").is_not_null())
            .pluck::<i64>("channel_id")
    };
    assert_eq!(recorded().await?, [dvr.allowed]);

    // The source playlist's setting records other channels too, so the owner's login picks one
    assert_eq!(as_owner("create_dvr_series_rule", any.clone()).await.0, 422);
    // The custom playlist's own doesn't, and all it recorded is the login's
    let own = insert(
        "dvr_settings",
        Values::new()
            .set("custom_playlist_id", custom)
            .set("user_id", dvr.owner)
            .set("enabled", true),
    )
    .await?;
    let (status, made) = as_owner("create_dvr_series_rule", any).await;
    assert_eq!(status, 200, "{made}");
    insert(
        "dvr_recordings",
        Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", dvr.owner)
            .set("dvr_setting_id", own)
            .set("title", "Channel since removed")
            .set("status", "completed")
            .set("scheduled_start", from_now(-300))
            .set("scheduled_end", from_now(-240)),
    )
    .await?;
    let (_, recordings) = as_owner("get_dvr_recordings", json!({})).await;
    let titles: Vec<&str> = recordings
        .as_array()
        .expect("the recordings")
        .iter()
        .filter_map(|row| row["title"].as_str())
        .collect();
    assert!(titles.contains(&"Channel since removed"), "{titles:?}");
    assert!(titles.contains(&"News Show"), "{titles:?}");
    assert!(!titles.contains(&"Adult Show"), "{titles:?}");
    Ok(())
}
