//! The AI Copilot's global tools Settings switches on: the DVR's overview and TV guide, the VOD
//! search and network content tools, and the EPG mapper.

use app::copilot::{Context, tools};
use app::models::User;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

fn from_now(minutes: i64) -> Timestamp {
    Timestamp::from_second(laravel::now().timestamp().as_second() + minutes * 60).expect("a timestamp")
}

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", true)
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

/// `user`'s Copilot with every global tool switched on.
async fn context(user: User) -> laravel::Result<Context> {
    let classes: Vec<&str> = tools::GLOBAL_TOOLS.iter().map(|global| global.class).collect();
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "copilot_global_tools")
                    .set("payload", json!(classes)),
            ],
            ["group", "name"],
            ["payload"],
        )
        .await?;
    Ok(Context {
        user,
        settings: GeneralSettings::load().await?,
    })
}

async fn call(context: &Context, name: &str, arguments: Value) -> laravel::Result<String> {
    let tool = tools::for_context(context)
        .into_iter()
        .find(|tool| tool.name() == name)
        .or_abort(404)?;
    tool.run(context, arguments).await
}

async fn playlist(user_id: i64, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await
}

async fn channel(user_id: i64, playlist: i64, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            values
                .set("title", name)
                .set("name", name)
                .set("enabled", true)
                .set("user_id", user_id)
                .set("playlist_id", playlist)
                .set("import_batch_no", "copilot"),
            "id",
        )
        .await
}

async fn epg_channel(user_id: i64, epg: i64, channel_id: &str, name: &str) -> laravel::Result<i64> {
    db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("display_name", name)
                .set("channel_id", channel_id)
                .set("epg_id", epg)
                .set("user_id", user_id),
            "id",
        )
        .await
}

#[laravel::test]
async fn the_dvr_tools_report_and_record_from_the_guide(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let bob = user("bob@example.com").await?;
    let source = playlist(bob.id, "Provider").await?;
    let setting: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", bob.id)
                .set("playlist_id", source)
                .set("storage_disk", "dvr")
                .set("enabled", true),
            "id",
        )
        .await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", bob.id), "id")
        .await?;
    let news = epg_channel(bob.id, epg, "news.us", "News HD").await?;
    let channel_id = channel(bob.id, source, "News HD", Values::new().set("epg_channel_id", news)).await?;
    let programme: i64 = db::table("epg_programmes")
        .insert_get_id(
            Values::new()
                .set("epg_id", epg)
                .set("epg_channel_id", "news.us")
                .set("title", "Evening News")
                .set("start_time", from_now(60))
                .set("end_time", from_now(120)),
            "id",
        )
        .await?;
    let failed: i64 = db::table("dvr_recordings")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", bob.id)
                .set("dvr_setting_id", setting)
                .set("channel_id", channel_id)
                .set("title", "Late Show")
                .set("status", "failed")
                .set("error_message", "Tuner busy")
                .set("scheduled_start", from_now(-120))
                .set("scheduled_end", from_now(-60)),
            "id",
        )
        .await?;
    let context = context(bob).await?;

    let status = call(&context, "dvr_overview", json!({})).await?;
    assert!(status.contains("=== Currently Recording ===\nNothing is currently recording."));
    assert!(status.contains(&format!("#{failed} [failed] Late Show | News HD |")));
    assert!(status.contains("| Error: Tuner busy"));
    assert!(
        call(&context, "dvr_overview", json!({"view": "nope"}))
            .await?
            .starts_with("Invalid view 'nope'")
    );

    let search = call(
        &context,
        "dvr_schedule",
        json!({"action": "search", "query": "evening"}),
    )
    .await?;
    assert!(
        search.contains(&format!("#{programme} Evening News | News HD |")),
        "{search}"
    );
    let now = call(
        &context,
        "dvr_schedule",
        json!({"action": "now_playing", "channel": "News"}),
    )
    .await?;
    assert_eq!(now, "Nothing is currently airing on 'News'.");

    // A setting is picked first
    let pick = call(
        &context,
        "dvr_schedule",
        json!({"action": "schedule_once", "programme_id": programme}),
    )
    .await?;
    assert!(pick.contains(&format!("  #{setting} ")), "{pick}");
    let once = call(
        &context,
        "dvr_schedule",
        json!({"action": "schedule_once", "programme_id": programme, "dvr_setting_id": setting}),
    )
    .await?;
    assert!(once.starts_with("Once rule created for 'Evening News'"), "{once}");
    let series = call(
        &context,
        "dvr_schedule",
        json!({"action": "schedule_series", "title": "Evening News", "dvr_setting_id": setting, "series_mode": "new_only"}),
    )
    .await?;
    assert!(series.starts_with("Series rule created for 'Evening News'"), "{series}");
    assert!(series.ends_with("(any channel)."));

    let rules = call(&context, "dvr_overview", json!({"view": "rules"})).await?;
    assert!(rules.contains("[Series] Evening News - mode:"), "{rules}");
    assert!(rules.contains("Total active rules: 2"));

    let rule: i64 = db::table("dvr_recording_rules")
        .filter(col("type").eq("series"))
        .value("id")
        .await?
        .or_abort(404)?;
    let deleted = call(
        &context,
        "dvr_schedule",
        json!({"action": "delete_rule", "rule_id": rule}),
    )
    .await?;
    assert_eq!(
        deleted,
        format!("Recording rule 'Evening News' (ID: {rule}) has been deleted.")
    );
    assert_eq!(db::table("dvr_recording_rules").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn the_dvr_asks_before_it_records_or_stops_recording(_app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let context = context(bob).await?;
    let tools = tools::for_context(&context);
    let schedule = tools.iter().find(|tool| tool.name() == "dvr_schedule").or_abort(404)?;
    for asks in [
        json!({"action": "schedule_once", "programme_id": 1, "dvr_setting_id": 1}),
        json!({"action": " Remind ", "programme_id": 1, "dvr_setting_id": "1"}),
        json!({"action": "schedule_series", "title": "News", "dvr_setting_id": 1}),
        json!({"action": "delete_rule", "rule_id": 1}),
    ] {
        assert!(schedule.approval(&asks).is_some(), "{asks} doesn't ask");
    }
    for runs in [
        json!({"action": "now_playing", "channel": "News"}),
        json!({"action": "search", "query": "News", "dvr_setting_id": 1}),
        json!({"action": "around", "query": "News"}),
        json!({"action": "channel_schedule", "channel": "News"}),
        // These list the settings to pick from
        json!({"action": "schedule_once", "programme_id": 1}),
        json!({"action": "schedule_series", "title": "News"}),
        json!({}),
    ] {
        assert!(schedule.approval(&runs).is_none(), "{runs} asks");
    }
    Ok(())
}

#[laravel::test]
async fn movies_are_found_added_to_a_network_and_pinned(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let bob = user("bob@example.com").await?;
    let source = playlist(bob.id, "Movies").await?;
    let movie = |name: &'static str, group: Option<&'static str>, year: &'static str, rating: &'static str| {
        let values = Values::new()
            .set("is_vod", true)
            .set("group", group)
            .set("year", year)
            .set("rating", rating)
            .set("info", json!({"plot": format!("{name} plot")}));
        channel(bob.id, source, name, values)
    };
    let robot = movie("The Wild Robot", Some("Animation"), "2024", "8.1").await?;
    let toys = movie("Toy Tale", Some("Animation"), "2019", "10").await?;
    let scream = movie("Night Scream", Some("Horror"), "2023", "6.5").await?;
    let loose = movie("No Group Film", None, "2022", "7").await?;
    let context = context(bob.clone()).await?;

    // Ratings compare as numbers: 10 leads
    let animated = call(&context, "vod_content_search", json!({"genres": ["anim"]})).await?;
    assert!(animated.starts_with("VOD Search - 2 result(s)"), "{animated}");
    let toy_line = animated.find(&format!("ID: {toys} | Toy Tale (2019) | Animation | Rating: 10.0"));
    let robot_line = animated.find(&format!("ID: {robot} | The Wild Robot (2024)"));
    assert!(
        toy_line.is_some_and(|toy| robot_line.is_some_and(|robot| toy < robot)),
        "{animated}"
    );
    assert!(animated.contains("  └─ The Wild Robot plot"));

    // A movie without a group survives an exclusion
    let tame = call(
        &context,
        "vod_content_search",
        json!({"exclude_genres": ["horror"], "year_min": 2020}),
    )
    .await?;
    assert!(tame.contains(&format!("ID: {loose} |")) && tame.contains(&format!("ID: {robot} |")));
    assert!(!tame.contains(&format!("ID: {scream} |")) && !tame.contains(&format!("ID: {toys} |")));
    let rated = call(&context, "vod_content_search", json!({"min_rating": 8})).await?;
    assert!(rated.starts_with("VOD Search - 2 result(s)"), "{rated}");
    let none = call(&context, "vod_content_search", json!({"keyword": "zzz"})).await?;
    assert!(
        none.contains("Available genres in this library: Animation, Horror"),
        "{none}"
    );

    let network: i64 = db::table("networks")
        .insert_get_id(Values::new().set("name", "Family Night").set("user_id", bob.id), "id")
        .await?;
    let bulk_add = tools::for_context(&context)
        .into_iter()
        .find(|tool| tool.name() == "network_content_bulk_add")
        .or_abort(404)?;
    assert_eq!(
        bulk_add.approval(&json!({})).as_deref(),
        Some("This adds content to a network playlist.")
    );
    let added = call(
        &context,
        "network_content_bulk_add",
        json!({"network_id": network, "channel_ids": [robot, toys, robot, 999_999]}),
    )
    .await?;
    assert!(
        added.starts_with("Network \"Family Night\" updated.\n\nAdded: 2 item(s)\n  + The Wild Robot\n  + Toy Tale"),
        "{added}"
    );
    assert!(added.contains("Skipped (already in network): 1\n  = The Wild Robot"));
    assert!(added.contains("Not found (ID not in your library): 999999"));
    assert!(added.ends_with("A schedule regeneration has been queued automatically."));
    let orders: Vec<i32> = db::table("network_content")
        .filter(col("network_id").eq(network))
        .order_by(col("sort_order").asc())
        .pluck("sort_order")
        .await?;
    assert_eq!(orders, vec![1, 2]);

    let item: i64 = db::table("network_content")
        .filter(col("contentable_id").eq(robot))
        .value("id")
        .await?
        .or_abort(404)?;
    let bad = call(
        &context,
        "network_content_pin",
        json!({"network_content_id": item, "pin_day_of_week": "Friday", "pin_time_of_day": "8pm"}),
    )
    .await?;
    assert!(bad.starts_with("Error: pin_time_of_day is required"));
    let pinned = call(
        &context,
        "network_content_pin",
        json!({"network_content_id": item, "pin_day_of_week": "Friday", "pin_time_of_day": "20:00"}),
    )
    .await?;
    assert_eq!(
        pinned,
        "Pinned \"The Wild Robot\" to Fridays at 20:00 in network \"Family Night\". The schedule will be regenerated automatically."
    );
    let pin: Option<(Option<String>, Option<String>)> = db::table("network_content")
        .select(["pin_day_of_week", "pin_time_of_day"])
        .filter(col("id").eq(item))
        .first()
        .await?;
    assert_eq!(pin, Some((Some("friday".into()), Some("20:00".into()))));
    let cleared = call(&context, "network_content_pin", json!({"network_content_id": item})).await?;
    assert!(cleared.starts_with("Cleared pin for \"The Wild Robot\""));

    // Someone else's network is out of reach
    let eve = context_for("eve@example.com").await?;
    let theirs = call(&eve, "network_content_pin", json!({"network_content_id": item})).await?;
    assert_eq!(theirs, "Error: Network not found or you do not have access to it.");
    Ok(())
}

async fn context_for(email: &str) -> laravel::Result<Context> {
    context(user(email).await?).await
}

#[laravel::test]
async fn the_epg_mapper_shows_matches_and_applies_them(_app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let source = playlist(bob.id, "Provider").await?;
    db::table("playlists")
        .insert(
            Values::new()
                .set("name", "Jellyfin")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id)
                .set("source_type", "jellyfin"),
        )
        .await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", bob.id), "id")
        .await?;
    let cnn = epg_channel(bob.id, epg, "cnn.us", "CNN").await?;
    let espn = epg_channel(bob.id, epg, "espn.us", "ESPN").await?;
    let live = |name: &'static str| channel(bob.id, source, name, Values::new().set("group", "News"));
    let first = live("CNN").await?;
    let second = live("Unknown Feed").await?;
    channel(
        bob.id,
        source,
        "Mapped",
        Values::new().set("group", "Sports").set("epg_channel_id", espn),
    )
    .await?;
    channel(
        bob.id,
        source,
        "A Movie",
        Values::new().set("group", "News").set("is_vod", true),
    )
    .await?;
    let context = context(bob).await?;

    let playlists = call(&context, "epg_mapping_state", json!({})).await?;
    assert!(
        playlists.contains(&format!("  #{source} Provider - 1/3 mapped, 2 unmapped")),
        "{playlists}"
    );
    assert!(!playlists.contains("Jellyfin"));
    let state = call(&context, "epg_mapping_state", json!({"playlist_id": source})).await?;
    assert!(
        state.contains(&format!("{:<42}0         2         2", "News")),
        "{state}"
    );
    assert!(state.contains(&format!("  #{epg} Guide")));

    let preview = call(
        &context,
        "epg_channel_matcher",
        json!({"playlist_id": source, "group": "News", "epg_id": epg}),
    )
    .await?;
    assert!(preview.contains("Channels 1-2 of 2 unmapped (page 1/1)"), "{preview}");
    assert!(preview.contains(&format!(
        "EXACT MATCHES (confirm with user before applying):\n  Channel #{first} \"CNN\"\n    → CNN (epg_channel_id: {cnn})"
    )), "{preview}");
    assert!(preview.contains(&format!("Channel #{second} \"Unknown Feed\"")));

    let applied = call(
        &context,
        "epg_mapping_apply",
        json!({"epg_id": epg, "mappings": format!("[{{\"channel_id\": {first}, \"epg_channel_id\": {cnn}}}, {{\"channel_id\": {second}, \"epg_channel_id\": 999999}}]")}),
    )
    .await?;
    assert!(
        applied.starts_with(
            "Applied 1 mapping(s) successfully.\n\nSkipped:\nEpgChannel #999999 is not in the selected EPG source"
        ),
        "{applied}"
    );
    let mapped: Option<i64> = db::table("channels")
        .filter(col("id").eq(first))
        .value("epg_channel_id")
        .await?;
    assert_eq!(mapped, Some(cnn));
    let again = call(
        &context,
        "epg_mapping_apply",
        json!({"epg_id": epg, "mappings": [{"channel_id": first, "epg_channel_id": cnn}]}),
    )
    .await?;
    assert!(again.starts_with("No valid mappings to apply.\n\nChannel #"), "{again}");
    Ok(())
}

#[laravel::test]
async fn a_users_writes_keep_to_plain_fields_and_their_own_records(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let mut alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    alice.is_admin = false;
    let (hers, his) = (playlist(alice.id, "Hers").await?, playlist(bob.id, "His").await?);
    let mut epg_channels = Vec::new();
    for owner in [alice.id, bob.id] {
        let epg: i64 = db::table("epgs")
            .insert_get_id(Values::new().set("name", "Guide").set("user_id", owner), "id")
            .await?;
        epg_channels.push(epg_channel(owner, epg, "news", "News").await?);
    }
    let news = channel(alice.id, hers, "News", Values::new()).await?;
    let hook: i64 = db::table("post_processes")
        .insert_get_id(
            Values::new()
                .set("name", "Hook")
                .set("event", "synced")
                .set("metadata", json!({"path": "/bin/true"}))
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let context = context(alice).await?;
    let read = |column: &'static str| {
        db::table("channels")
            .filter(col("id").eq(news))
            .value::<Option<String>>(column)
    };

    // The record tool and the database tool take the same fields
    let update = |fields: Value| {
        let context = &context;
        async move {
            let record = json!({"resource": "channels", "id": news, "data": fields.to_string()});
            let query = json!({
                "table": "channels",
                "action": "update",
                "where": json!([{"column": "id", "operator": "=", "value": news}]).to_string(),
                "update_data": fields.to_string(),
            });
            Ok::<_, laravel::Error>([
                call(context, "update_record", record).await?,
                call(context, "execute_database_query", query).await?,
            ])
        }
    };
    for fields in [
        json!({"playlist_id": his}),
        json!({"epg_channel_id": epg_channels[1]}),
        json!({"url_custom": "http://203.0.113.10/x.ts"}),
        json!({"sync_location": "/elsewhere"}),
    ] {
        let before: Value = db::table("channels")
            .select([db::raw!("to_jsonb(channels)").alias("row")])
            .filter(col("id").eq(news))
            .value("row")
            .await?
            .or_abort(404)?;
        let answers = update(fields.clone()).await?;
        let after: Value = db::table("channels")
            .select([db::raw!("to_jsonb(channels)").alias("row")])
            .filter(col("id").eq(news))
            .value("row")
            .await?
            .or_abort(404)?;
        assert_eq!(before, after, "{fields}: {answers:?}");
    }
    let answers = update(json!({"title_custom": "Evening News", "epg_channel_id": epg_channels[0]})).await?;
    assert!(
        answers.iter().all(|answer| answer.contains("uccessfully")),
        "{answers:?}"
    );
    assert_eq!(
        read("title_custom").await?.flatten().as_deref(),
        Some("Evening News"),
        "{answers:?}"
    );

    // A page they may not open
    for (tool, arguments) in [
        ("list_records", json!({"resource": "post_processes"})),
        (
            "update_record",
            json!({"resource": "post_processes", "id": hook, "data": json!({"name": "Mine"}).to_string()}),
        ),
        (
            "execute_database_query",
            json!({"table": "post_processes", "action": "select"}),
        ),
    ] {
        let answer = call(&context, tool, arguments).await?;
        assert!(answer.contains("permission"), "{tool}: {answer}");
    }
    Ok(())
}

/// The Copilot sets a Playlist Auth's login as its form would, for an admin only, and never
/// shows its password.
#[laravel::test]
async fn an_admin_sets_a_playlist_auths_login(_app: Application) -> laravel::Result<()> {
    let mut context = context_for("admin@example.com").await?;
    context.user.is_admin = true;
    let create = |username: &str, password: &str| {
        let data = json!({"name": "Den", "username": username, "password": password});
        json!({"resource": "playlist_auths", "data": data.to_string()})
    };
    let passwords = || {
        db::table("playlist_auths")
            .order_by(col("id").asc())
            .pluck::<String>("password")
    };

    let answer = call(&context, "create_record", create("den", "s3cret")).await?;
    assert!(answer.contains("successfully"), "{answer}");
    assert_eq!(passwords().await?, ["s3cret"]);
    for (username, password) in [("den", "other"), ("a/b", "fine"), ("attic", "two words"), ("attic", "")] {
        let answer = call(&context, "create_record", create(username, password)).await?;
        assert!(!answer.contains("successfully"), "{username} {password}: {answer}");
    }
    assert_eq!(passwords().await?, ["s3cret"]);

    let id: i64 = db::table("playlist_auths").value("id").await?.or_abort(404)?;
    let update = |data: Value| json!({"resource": "playlist_auths", "id": id, "data": data.to_string()});
    // Its own username isn't taken
    let answer = call(
        &context,
        "update_record",
        update(json!({"username": "den", "password": "n3w"})),
    )
    .await?;
    assert!(answer.contains("successfully"), "{answer}");
    assert_eq!(passwords().await?, ["n3w"]);
    let answer = call(&context, "update_record", update(json!({"password": "a/b"}))).await?;
    assert!(!answer.contains("successfully"), "{answer}");
    let shown = call(&context, "view_record", json!({"resource": "playlist_auths", "id": id})).await?;
    assert!(shown.contains("den") && !shown.contains("n3w"), "{shown}");

    context.user.is_admin = false;
    for (tool, arguments) in [
        ("create_record", create("bob", "fine")),
        ("update_record", update(json!({"password": "mine"}))),
    ] {
        let answer = call(&context, tool, arguments).await?;
        assert!(!answer.contains("successfully"), "{tool}: {answer}");
    }
    assert_eq!(passwords().await?, ["n3w"]);
    Ok(())
}

#[laravel::test]
async fn playlists_and_networks_can_be_created_and_deleted(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let bob = user("bob@example.com").await?;
    let context = context(bob).await?;

    let created = call(
        &context,
        "create_record",
        json!({
            "resource": "playlists",
            "data": json!({
                "name": "Hooked Playlist",
                "xtream_config": json!({"url": "https://example.com/"}).to_string()
            }).to_string()
        }),
    )
    .await?;
    assert!(created.contains("successfully"), "{created}");
    let playlist_id: i64 = db::table("playlists")
        .filter(col("name").eq("Hooked Playlist"))
        .value("id")
        .await?
        .or_abort(404)?;
    let uuid: Option<String> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("uuid")
        .await?;
    assert!(uuid.as_deref().is_some_and(|s| !s.is_empty()));
    let sync_interval: Option<String> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("sync_interval")
        .await?;
    assert_eq!(
        sync_interval.as_deref(),
        Some(app::playlist::actions::DEFAULT_SYNC_INTERVAL)
    );
    let xtream_config: Option<Value> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("xtream_config")
        .await?;
    assert_eq!(
        xtream_config
            .as_ref()
            .and_then(|v| v.get("url"))
            .and_then(Value::as_str),
        Some("https://example.com")
    );
    let deleted = call(
        &context,
        "delete_record",
        json!({"resource": "playlists", "id": playlist_id}),
    )
    .await?;
    assert!(deleted.contains("successfully"), "{deleted}");
    assert_eq!(
        db::table("playlists").filter(col("id").eq(playlist_id)).count().await?,
        0
    );

    let created = call(
        &context,
        "create_record",
        json!({
            "resource": "networks",
            "data": json!({"name": "Hooked Network"}).to_string()
        }),
    )
    .await?;
    assert!(created.contains("successfully"), "{created}");
    let network_id: i64 = db::table("networks")
        .filter(col("name").eq("Hooked Network"))
        .value("id")
        .await?
        .or_abort(404)?;
    let deleted = call(
        &context,
        "delete_record",
        json!({"resource": "networks", "id": network_id}),
    )
    .await?;
    assert!(deleted.contains("successfully"), "{deleted}");
    assert_eq!(db::table("networks").filter(col("id").eq(network_id)).count().await?, 0);
    queue.assert_pushed_where::<app::jobs::ControlNetworkBroadcast>(|job| {
        job.network_id == network_id && job.action == "stop_deleted"
    });
    Ok(())
}
