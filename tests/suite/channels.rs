//! Live Channels: the playlist tabs, the filters and search, the inline cells and switches, and
//! the header's merge and Find & Replace actions, and the bulk actions.

use app::jobs::{AddItemsToCustomPlaylist, FindAndReplace, ProbeLiveStreams, StartEpgMap, Unmerge};
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "playlists",
        values
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", user.id),
    )
    .await
}

async fn channel(user: &User, playlist: i64, title: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "channels",
        values
            .set("title", title)
            .set("name", title)
            .set("url", format!("http://provider.test/{title}"))
            .set("user_id", user.id)
            .set("playlist_id", playlist),
    )
    .await
}

async fn column<T: laravel::db::Decode + Send + 'static>(id: i64, name: &str) -> laravel::Result<T> {
    db::table("channels")
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

/// A nullable column.
async fn nullable<T: laravel::db::Decode + Send + 'static>(id: i64, name: &str) -> laravel::Result<Option<T>> {
    Ok(db::table("channels")
        .filter(col("id").eq(id))
        .value::<Option<T>>(name)
        .await?
        .flatten())
}

#[laravel::test]
async fn lists_the_live_channels_with_their_filters(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = playlist(&alice, "A Provider", Values::new().set("auto_sort", true)).await?;
    let second = playlist(&alice, "B Provider", Values::new()).await?;
    let news = channel(
        &alice,
        first,
        "News",
        Values::new()
            .set("sort", 1)
            .set("enabled", true)
            .set("channel", 5)
            .set("channel_minor", 1)
            .set("group", "Local")
            .set("info", json!({"description": "  The local news.  "}))
            .set("last_scrubber_live", true),
    )
    .await?;
    let sports = channel(
        &alice,
        first,
        "Sports",
        Values::new()
            .set("sort", 2)
            .set("title_custom", "Sports HD")
            .set("stream_stats_probed_at", "2026-01-01 00:00:00")
            .set("stream_stats", json!([])),
    )
    .await?;
    let movie = channel(&alice, second, "Movies", Values::new().set("sort", 3)).await?;
    // A VOD channel and an AIOStreams clone stay out
    channel(&alice, second, "A Film", Values::new().set("is_vod", true)).await?;
    channel(
        &alice,
        second,
        "Clone",
        Values::new().set("is_aio_failover_clone", true),
    )
    .await?;
    insert(
        "channel_failovers",
        Values::new()
            .set("user_id", alice.id)
            .set("channel_id", news)
            .set("channel_failover_id", movie),
    )
    .await?;
    let theirs = playlist(&bob, "Bob's", Values::new()).await?;
    channel(&bob, theirs, "Theirs", Values::new()).await?;

    app.get("/channels")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channels/Index")
        // View and Edit open in a sheet over the list
        .equals("table.row_actions.1.name", "view")
        .equals("table.row_actions.1.slide_over", true)
        .equals("table.row_actions.2.name", "edit")
        .equals("table.row_actions.2.slide_over", true)
        .equals("table.tabs.0.name", "all")
        .equals("table.tabs.0.badge", 3)
        .equals("table.tabs.1.label", "A Provider")
        .equals("table.tabs.1.badge", 2)
        .equals("table.active_tab", "all")
        .equals("table.pagination.total", 3)
        .equals("table.rows.0.key", news.to_string())
        .equals("table.rows.0.cells.info", "News")
        .equals("table.rows.0.descriptions.info", "The local news.")
        .equals("table.rows.0.cells.channel", "5.1")
        .equals("table.rows.0.cells.failovers_count", 1)
        .equals("table.rows.0.cells.last_scrubber_live", "live")
        .equals("table.rows.0.cells.stream_stats_probed_at", "never")
        .equals("table.rows.0.tooltips.stream_stats_probed_at", "Not probed yet")
        // The playlist's auto sort overwrites the order
        .equals(
            "table.rows.0.tooltips.sort",
            "Source auto-sort enabled; any changes will be overwritten on next sync",
        )
        .equals("table.rows.1.cells.info", "Sports HD")
        .equals("table.rows.1.cells.stream_stats_probed_at", "failed")
        .equals("table.rows.1.cells.last_scrubber_live", "unknown")
        .equals(
            "table.rows.1.tooltips.last_scrubber_live",
            "No scrubber result recorded yet",
        )
        .equals("table.rows.2.cells.playlist", "B Provider")
        .equals("table.rows.2.tooltips.sort", "Channel sort order");

    app.get(format!("/channels?activeTab=playlist_{second}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.key", movie.to_string());

    for (filter, expected) in [
        ("status=failover", news),
        ("probe=probe_failed", sports),
        ("status=disabled&search=sports", sports),
        ("search=local", news),
    ] {
        app.get(format!("/channels?{filter}"))
            .acting_as(&alice)
            .await
            .assert_inertia()
            .equals("table.pagination.total", 1)
            .equals("table.rows.0.key", expected.to_string());
    }

    // The custom sorts
    app.get("/channels?sort=info&direction=desc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.key", sports.to_string());
    app.get("/channels?sort=playlist&direction=desc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.key", movie.to_string());
    Ok(())
}

#[laravel::test]
async fn editing_a_channels_cells_and_switches(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let news = channel(&alice, provider, "News", Values::new()).await?;

    app.put(format!("/channels/{news}/cells"))
        .acting_as(&alice)
        .from("/channels")
        .json(json!({"channel": "7.2", "title_custom": "News HD", "sort": "4.5", "shift": "2"}))
        .await
        .assert_redirect_to("/channels");
    assert_eq!(nullable::<i32>(news, "channel").await?, Some(7));
    assert_eq!(nullable::<i16>(news, "channel_minor").await?, Some(2));
    assert_eq!(
        nullable::<String>(news, "title_custom").await?.as_deref(),
        Some("News HD")
    );
    assert_eq!(nullable::<i32>(news, "shift").await?, Some(2));

    // An emptied cell saves null
    app.put(format!("/channels/{news}/cells"))
        .acting_as(&alice)
        .json(json!({"channel": "", "title_custom": ""}))
        .await
        .assert_redirect();
    assert_eq!(nullable::<i32>(news, "channel").await?, None);
    assert_eq!(nullable::<String>(news, "title_custom").await?, None);

    for invalid in [
        json!({"channel": "5.12345"}),
        json!({"sort": "-1"}),
        json!({"url_custom": "not a url"}),
        json!({"tvg_shift": "soon"}),
    ] {
        app.put(format!("/channels/{news}/cells"))
            .acting_as(&alice)
            .json(invalid.clone())
            .await
            .assert_unprocessable();
    }

    app.put(format!("/channels/{news}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": true, "probe_enabled": false}))
        .await
        .assert_redirect();
    assert!(column::<bool>(news, "enabled").await?);
    assert!(!column::<bool>(news, "probe_enabled").await?);
    app.put(format!("/channels/{news}/logo-type"))
        .acting_as(&alice)
        .json(json!({"logo_type": "epg"}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>(news, "logo_type").await?, "epg");

    app.put(format!("/channels/{news}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": false}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn running_the_header_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<FindAndReplace>().only::<Unmerge>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;

    app.post("/channels/find-replace")
        .acting_as(&alice)
        .from("/channels")
        .json(json!({
            "all_playlists": false,
            "playlist": provider.to_string(),
            "use_regex": false,
            "column": "name",
            "find_replace": "US:",
            "replace_with": "",
        }))
        .await
        .assert_redirect_to("/channels");
    queue.assert_pushed_where::<FindAndReplace>(|job| {
        job.options.target == "channels"
            && job.options.column.as_deref() == Some("name")
            && job.options.scope.playlist_id == Some(provider)
            && job.options.find_replace == "US:"
    });

    app.post("/channels/unmerge")
        .acting_as(&alice)
        .from("/channels")
        .json(json!({"playlist_id": provider.to_string(), "reactivate_channels": true}))
        .await
        .assert_redirect_to("/channels");
    queue.assert_pushed_where::<Unmerge>(|job| {
        job.options.kind == app::playlist::unmerge::Kind::Channels
            && job.options.playlist_id == Some(provider)
            && job.options.reactivate
    });
    Ok(())
}

#[laravel::test]
async fn running_the_bulk_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<StartEpgMap>()
        .only::<ProbeLiveStreams>()
        .only::<AddItemsToCustomPlaylist>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let news = channel(&alice, provider, "News", Values::new().set("sort", 2)).await?;
    let sports = channel(&alice, provider, "Sports", Values::new().set("sort", 1)).await?;
    let theirs = channel(
        &bob,
        playlist(&bob, "Bob's", Values::new()).await?,
        "Theirs",
        Values::new(),
    )
    .await?;
    let keys = json!([news.to_string(), sports.to_string(), theirs.to_string()]);
    let post = |path: &str, body: serde_json::Value| {
        app.post(format!("/channels/{path}"))
            .acting_as(&alice)
            .from("/channels")
            .json(body)
    };

    // Only the user's channels change
    post("enable", json!({"keys": keys}))
        .await
        .assert_redirect_to("/channels");
    assert!(column::<bool>(news, "enabled").await?);
    assert!(!column::<bool>(theirs, "enabled").await?);

    // Renumbered in sort order
    post("recount", json!({"keys": keys, "start": 10}))
        .await
        .assert_redirect();
    assert_eq!(nullable::<i32>(sports, "channel").await?, Some(10));
    assert_eq!(nullable::<i32>(news, "channel").await?, Some(11));

    let group = insert(
        "groups",
        Values::new()
            .set("name", "Moved")
            .set("name_internal", "Moved")
            .set("type", "live")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    app.get(format!("/channels/move-groups?playlist={provider}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Moved");
    post(
        "move",
        json!({"keys": keys, "playlist": provider.to_string(), "group": group.to_string()}),
    )
    .await
    .assert_redirect();
    assert_eq!(nullable::<i64>(news, "group_id").await?, Some(group));
    assert_eq!(nullable::<i64>(theirs, "group_id").await?, None);

    post("tvg-id", json!({"keys": keys, "stream_id_custom": "  news.us "}))
        .await
        .assert_redirect();
    assert_eq!(
        nullable::<String>(news, "stream_id_custom").await?.as_deref(),
        Some("news.us")
    );
    post("epg-shift", json!({"keys": keys, "tvg_shift": "-2"}))
        .await
        .assert_redirect();
    assert_eq!(nullable::<String>(news, "tvg_shift").await?.as_deref(), Some("-2"));
    post("epg-shift", json!({"keys": keys, "tvg_shift": "soon"}))
        .await
        .assert_unprocessable();
    post("preferred-logo", json!({"keys": keys, "logo_type": "epg"}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>(news, "logo_type").await?, "epg");

    // Failovers of the master, which isn't its own
    post(
        "failover",
        json!({"keys": keys, "master_channel_id": sports.to_string()}),
    )
    .await
    .assert_redirect();
    let failovers: Vec<i64> = db::table("channel_failovers")
        .filter(col("channel_id").eq(sports))
        .pluck("channel_failover_id")
        .await?;
    assert_eq!(failovers, vec![news]);
    app.get("/channels/failover-masters?search=spo")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Sports [Provider]");

    post("probe", json!({"keys": keys})).await.assert_redirect();
    queue.assert_pushed_where::<ProbeLiveStreams>(|job| {
        job.options.channel_ids.as_deref() == Some(&[news, sports][..]) && job.options.playlist_id == 0
    });

    let epg = insert(
        "epgs",
        Values::new()
            .set("name", "Guide")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    post("map", json!({"keys": keys, "epg_id": epg, "override": true}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<StartEpgMap>(|job| job.epg_id == epg && job.playlist_id.is_none());
    let channels: serde_json::Value = db::table("epg_maps").value("channels").await?.or_abort(404)?;
    assert_eq!(channels, json!([news, sports]));

    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Mine")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    post(
        "custom-playlist",
        json!({"keys": keys, "playlist": custom.to_string(), "mode": "original"}),
    )
    .await
    .assert_redirect();
    queue.assert_pushed_where::<AddItemsToCustomPlaylist>(|job| {
        job.request.ids == vec![news, sports] && job.request.r#type == "channel"
    });
    Ok(())
}

#[laravel::test]
async fn creating_editing_and_deleting_a_custom_channel(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let profile = insert(
        "stream_profiles",
        Values::new()
            .set("user_id", alice.id)
            .set("name", "Transcode")
            .set("args", "-c copy"),
    )
    .await?;
    let group = insert(
        "groups",
        Values::new()
            .set("name", "Local")
            .set("name_internal", "Local")
            .set("type", "live")
            .set("user_id", alice.id)
            .set("playlist_id", provider)
            .set("stream_profile_id", profile),
    )
    .await?;
    let merged = insert(
        "groups",
        Values::new()
            .set("name", "Merged")
            .set("name_internal", "Merged")
            .set("type", "live")
            .set("is_merged", true)
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    let backup = channel(&alice, provider, "Backup", Values::new()).await?;
    let spare = channel(&alice, provider, "Spare", Values::new()).await?;
    let catchup = channel(&alice, provider, "Archive", Values::new().set("catchup", "default")).await?;

    app.get("/channels/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channels/Edit")
        .equals("form.method", "post");
    app.get(format!("/channels/create/groups?playlist_id={provider}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Local");

    // A playlist or a custom playlist is required, and never a merged group
    app.post("/channels")
        .acting_as(&alice)
        .json(json!({"title": "Mine", "playlist_id": "", "custom_playlist_id": ""}))
        .await
        .assert_unprocessable();
    app.post("/channels")
        .acting_as(&alice)
        .json(json!({"title": "Mine", "playlist_id": provider.to_string(), "group_id": merged.to_string()}))
        .await
        .assert_unprocessable();

    let created = app
        .post("/channels")
        .acting_as(&alice)
        .json(json!({
            "title": "Mine",
            "playlist_id": provider.to_string(),
            "group_id": group.to_string(),
            "channel": "12.3",
            "url": "http://mine.test/live.ts",
            "failovers": [spare.to_string(), backup.to_string()],
        }))
        .await;
    created.assert_redirect();
    let mine: i64 = db::table("channels")
        .filter(col("title").eq("Mine"))
        .value("id")
        .await?
        .or_abort(404)?;
    // On to the new channel's page
    let location = created.header("location").unwrap_or_default().to_owned();
    assert!(location.ends_with(&format!("/channels/{mine}/edit")), "{location}");

    // Created from a sheet (`X-Slide-Over`): back to the page under it instead
    let sheet = app
        .post("/channels")
        .acting_as(&alice)
        .header("x-slide-over", "1")
        .json(json!({"title": "Sheet", "playlist_id": provider.to_string()}))
        .await;
    sheet.assert_redirect();
    let location = sheet.header("location").unwrap_or_default().to_owned();
    assert!(!location.contains("/channels/"), "{location}");
    let from_sheet: i64 = db::table("channels")
        .filter(col("title").eq("Sheet"))
        .value("id")
        .await?
        .or_abort(404)?;
    assert!(column::<bool>(mine, "is_custom").await?);
    assert_eq!(column::<String>(mine, "group").await?, "Local");
    assert_eq!(nullable::<i64>(mine, "stream_profile_id").await?, Some(profile));
    assert_eq!(nullable::<i32>(mine, "channel").await?, Some(12));
    assert_eq!(nullable::<i16>(mine, "channel_minor").await?, Some(3));
    assert_eq!(nullable::<i32>(mine, "shift").await?, Some(0));
    assert_eq!(column::<String>(mine, "logo_type").await?, "channel");
    let failovers: Vec<i64> = db::table("channel_failovers")
        .filter(col("channel_id").eq(mine))
        .order_by(col("sort").asc())
        .pluck("channel_failover_id")
        .await?;
    assert_eq!(failovers, vec![spare, backup]);

    app.get(format!("/channels/{mine}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.channel", "12.3")
        .equals("form.values.failovers.1", backup.to_string());
    app.get(format!(
        "/channels/{mine}/failover-channels?search=a&failovers[]={spare}"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_json_path("0.label", "Backup [Provider]");
    app.get(format!("/channels/{mine}/catchup-channels?search=arch"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Archive [Provider]");

    // Reordered and trimmed failovers, a catchup link and a proxy option
    app.put(format!("/channels/{mine}"))
        .acting_as(&alice)
        .json(json!({
            "title_custom": "Mine HD",
            "failovers": [backup.to_string()],
            "catchup_channel_id": [catchup.to_string()],
            "normalize_live_output": "1",
            "logo_type": "epg",
        }))
        .await
        .assert_redirect();
    assert_eq!(column::<String>(mine, "title_custom").await?, "Mine HD");
    assert_eq!(nullable::<i64>(mine, "catchup_channel_id").await?, Some(catchup));
    assert_eq!(
        column::<serde_json::Value>(mine, "proxy_options").await?,
        json!({"normalize_live_output": true})
    );
    let failovers: Vec<i64> = db::table("channel_failovers")
        .filter(col("channel_id").eq(mine))
        .pluck("channel_failover_id")
        .await?;
    assert_eq!(failovers, vec![backup]);
    // A channel without catchup can't be linked
    app.put(format!("/channels/{mine}"))
        .acting_as(&alice)
        .json(json!({"catchup_channel_id": [spare.to_string()]}))
        .await
        .assert_unprocessable();

    // A provider channel's URL stays the provider's, and it can't be deleted here
    app.put(format!("/channels/{backup}"))
        .acting_as(&alice)
        .json(json!({"url": "http://elsewhere.test", "url_custom": "http://mine.test/backup"}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>(backup, "url").await?, "http://provider.test/Backup");
    assert_eq!(column::<String>(backup, "url_custom").await?, "http://mine.test/backup");
    app.delete(format!("/channels/{backup}"))
        .acting_as(&alice)
        .await
        .assert_forbidden();

    app.get(format!("/channels/{mine}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    // From its own page (`?to=index`) on to the list; from anywhere else, back
    app.delete(format!("/channels/{mine}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/channels");
    assert_eq!(db::table("channels").filter(col("id").eq(mine)).count().await?, 0);
    let deleted = app.delete(format!("/channels/{from_sheet}")).acting_as(&alice).await;
    deleted.assert_redirect();
    assert_ne!(deleted.header("location"), Some("/channels"));
    assert_eq!(db::table("channels").filter(col("id").eq(from_sheet)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn imports_and_exports_channels_as_csv(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist(&alice, "My Provider", Values::new()).await?;
    let theirs = playlist(&bob, "Bob Provider", Values::new()).await?;
    let news = channel(
        &alice,
        source,
        "News",
        Values::new().set("group", "Local").set("enabled", false),
    )
    .await?;
    let sports = channel(
        &alice,
        source,
        "Sports",
        Values::new()
            .set("group", "Local")
            .set("enabled", true)
            .set("channel", 3),
    )
    .await?;
    // A VOD of the same name and group isn't a live channel
    let movie = channel(
        &alice,
        source,
        "News",
        Values::new()
            .set("group", "Local")
            .set("is_vod", true)
            .set("enabled", false),
    )
    .await?;

    let csv = "Name,Group,Channel,Enabled\nNews,Local,12,1\nSports,Local,7,0\nMissing,Local,1,1\nBroken,Local,-4,1\n";
    app.post("/channels/import")
        .acting_as(&alice)
        .attach(
            "file",
            laravel::http::client::Attachment::from_data(csv.as_bytes().to_vec(), "channels.csv"),
        )
        .form([("playlist", source.to_string())])
        .await
        .assert_redirect();
    assert_eq!(column::<i32>(news, "channel").await?, 12);
    assert!(column::<bool>(news, "enabled").await?);
    assert_eq!(column::<i32>(sports, "channel").await?, 7);
    assert!(!column::<bool>(sports, "enabled").await?);
    assert!(!column::<bool>(movie, "enabled").await?);

    // A file without the columns, and someone else's source
    app.post("/channels/import")
        .acting_as(&alice)
        .attach(
            "file",
            laravel::http::client::Attachment::from_data(b"title\nNews\n".to_vec(), "channels.csv"),
        )
        .form([("playlist", source.to_string())])
        .await
        .assert_invalid(&["file"]);
    app.post("/channels/import")
        .acting_as(&alice)
        .attach(
            "file",
            laravel::http::client::Attachment::from_data(csv.as_bytes().to_vec(), "channels.csv"),
        )
        .form([("playlist", theirs.to_string())])
        .await
        .assert_not_found();

    let response = app
        .get(format!("/channels/export?playlist={source}"))
        .acting_as(&alice)
        .await;
    response.assert_ok();
    assert_eq!(response.text(), "Name,Group,Channel,Enabled\nNews,Local,12,1\n");
    app.get(format!("/channels/export?playlist={theirs}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn viewing_a_channel_and_probing_it(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProbeLiveStreams>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let source = channel(&alice, provider, "Archive", Values::new().set("catchup", "default")).await?;
    let news = channel(
        &alice,
        provider,
        "News",
        Values::new()
            .set("probe_enabled", true)
            .set("catchup_channel_id", source)
            .set("stream_stats_probed_at", laravel::now())
            .set(
                "stream_stats",
                json!([
                    {"stream": {"index": 0, "codec_type": "video", "codec_name": "h264", "profile": "High", "width": 1920, "height": 1080, "refs": 4, "tags": {"variant_bitrate": "5000"}}},
                    {"stream": {"index": 1, "codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "tags": {"language": "eng"}}},
                    {"stream": {"index": 2, "codec_type": "subtitle", "codec_name": "dvb_subtitle"}},
                ]),
            ),
    )
    .await?;
    let plain = channel(&alice, provider, "Plain", Values::new().set("probe_enabled", false)).await?;

    app.get(format!("/channels/{news}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .component("channels/Show")
        .equals("title", "News")
        .equals("links.0.value", "http://provider.test/News")
        .equals("chips.0.label", "Catchup")
        .equals("facts.3.value", "Archive [Provider]")
        .equals("technical.0.value", "1920x1080")
        .equals("technical.1.value", "h264 (High)")
        .equals("notice", serde_json::Value::Null)
        .equals("actions.1.label", "Re-probe");
    app.get(format!("/channels/{news}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("advanced.1.value", "48000")
        .equals(
            "advanced.2.value",
            "#0 · video · h264\n#1 · audio · aac · eng\n#2 · subtitle · dvb_subtitle",
        )
        .equals("advanced.3.value", "variant_bitrate: 5000");
    // Probing off: a notice and no probe button
    app.get(format!("/channels/{plain}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "notice",
            "Probing is disabled for this channel. Enable it in the channel's edit form to allow probe data collection.",
        )
        .equals("actions.1.name", "edit");

    app.post(format!("/channels/{news}/probe"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    queue.assert_pushed_where::<ProbeLiveStreams>(|job| job.options.channel_ids.as_deref() == Some(&[news][..]));

    app.get(format!("/channels/{news}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.post(format!("/channels/{news}/probe"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

/// An unmerge of an unknown kind is refused before it changes anything, rather than taken
/// as channels (#1946).
#[test]
fn an_unmerge_of_an_unknown_kind_is_refused() {
    use app::playlist::unmerge::{Kind, Options};
    let options = |kind: &str| {
        serde_json::from_value::<Options>(json!({"kind": kind, "user_id": 1, "playlist_id": 1, "reactivate": true}))
    };
    assert!(options("episode").is_err());
    assert!(options("").is_err());
    assert_eq!(options("episodes").unwrap().kind, Kind::Episodes);
    assert_eq!(options("channels").unwrap().kind, Kind::Channels);
}

#[laravel::test]
async fn full_rebuild_removes_only_its_own_obsolete_live_links(_app: Application) -> laravel::Result<()> {
    use app::playlist::channel_merge::{AutoMerge, merge};
    use laravel::time::tz::TimeZone;
    let alice = user("merge@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let feed = || {
        Values::new()
            .set("enabled", true)
            .set("can_merge", true)
            .set("stream_id", "shared")
    };
    let a = channel(&alice, source, "One", feed()).await?;
    let b = channel(&alice, source, "Two", feed()).await?;
    let config = json!({"preferred_playlist_id": other, "force_complete_remerge":true,"new_channels_only":false});
    let mut options = AutoMerge {
        playlist_id: source,
        user_id: alice.id,
        config: &config,
        deactivate_failover: true,
    }
    .channel_merge("live");
    assert_eq!(options.playlist_id, other);
    let links = || db::table("channel_failovers").filter(col("user_id").eq(alice.id));
    merge(&options, &TimeZone::UTC).await?;
    assert_eq!(links().value::<i64>("auto_merge_playlist_id").await?, Some(source));
    let original = links().value::<i64>("id").await?;
    merge(&options, &TimeZone::UTC).await?;
    assert_eq!(links().value::<i64>("id").await?, original);

    // A provider reused its raw ID. The next full merge puts both feeds under
    // different primaries. The old link is now between two hidden backups.
    let primary = |key: &str| feed().set("stream_id_custom", key.to_owned()).set("catchup", "7");
    let first = channel(&alice, source, "First", primary("one")).await?;
    let second = channel(&alice, source, "Second", primary("two")).await?;
    for (id, key) in [(a, "one"), (b, "two")] {
        db::table("channels")
            .filter(col("id").eq(id))
            .update(Values::new().set("stream_id_custom", key))
            .await?;
    }
    let spare = channel(&alice, source, "Spare", feed().set("stream_id", "spare")).await?;
    for (from, to, owner) in [(a, spare, None), (b, spare, Some(other))] {
        insert(
            "channel_failovers",
            Values::new()
                .set("channel_id", from)
                .set("channel_failover_id", to)
                .set("user_id", alice.id)
                .set("auto_merge_playlist_id", owner)
                .set("sort", 17),
        )
        .await?;
    }
    options.prefer_catchup_as_primary = true;
    options.new_channels_only = Some(true);
    merge(&options, &TimeZone::UTC).await?;
    assert!(links().filter(col("id").eq(original.unwrap())).exists().await?);
    options.new_channels_only = Some(false);
    merge(&options, &TimeZone::UTC).await?;
    assert!(!links().filter(col("id").eq(original.unwrap())).exists().await?);
    assert_eq!(links().filter(col("sort").eq(17)).count().await?, 2);
    for (from, to) in [(first, a), (second, b)] {
        assert!(
            links()
                .filter(col("channel_id").eq(from) & col("channel_failover_id").eq(to))
                .exists()
                .await?
        );
        assert!(!column::<bool>(to, "enabled").await?);
    }
    assert_eq!(links().count().await?, 4);
    Ok(())
}

#[laravel::test]
async fn manually_reordering_a_live_chain_releases_automatic_ownership(app: Application) -> laravel::Result<()> {
    use app::playlist::channel_merge::{AutoMerge, merge};
    use laravel::time::tz::TimeZone;
    let alice = user("order@example.com").await?;
    let source = playlist(&alice, "Provider", Values::new()).await?;
    let feed = || {
        Values::new()
            .set("enabled", true)
            .set("can_merge", true)
            .set("stream_id", "same")
    };
    let master = channel(&alice, source, "Primary", feed().set("catchup", "7")).await?;
    let a = channel(&alice, source, "Backup A", feed()).await?;
    let b = channel(&alice, source, "Backup B", feed()).await?;
    let config = json!({"force_complete_remerge":true,"new_channels_only":false,"prefer_catchup_as_primary":true});
    let options = AutoMerge {
        playlist_id: source,
        user_id: alice.id,
        config: &config,
        deactivate_failover: true,
    }
    .channel_merge("live");
    merge(&options, &TimeZone::UTC).await?;
    let links = || db::table("channel_failovers").filter(col("channel_id").eq(master));
    let save = |x: i64, y: i64| {
        app.put(format!("/channels/{master}"))
            .acting_as(&alice)
            .json(json!({"title_custom":"Primary HD","failovers":[x.to_string(),y.to_string()]}))
    };
    save(a, b).await.assert_redirect();
    assert_eq!(
        links().filter(col("auto_merge_playlist_id").eq(source)).count().await?,
        2
    );
    save(b, a).await.assert_redirect();
    assert_eq!(
        links().filter(col("auto_merge_playlist_id").is_null()).count().await?,
        2
    );
    merge(&options, &TimeZone::UTC).await?;
    assert_eq!(
        links().order_by("sort").pluck::<i64>("channel_failover_id").await?,
        vec![b, a]
    );
    Ok(())
}

#[laravel::test]
async fn a_scrubber_rebuild_preserves_an_unresolved_chain_and_rotates_owned_links(
    _app: Application,
) -> laravel::Result<()> {
    use app::playlist::channel_merge::{AutoMerge, merge};
    use laravel::time::tz::TimeZone;
    let alice = user("health@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let feed = || {
        Values::new()
            .set("enabled", true)
            .set("can_merge", true)
            .set("stream_id", "health")
            .set("last_scrubber_live", true)
    };
    let a = channel(&alice, source, "Main", feed().set("catchup", "7")).await?;
    let b = channel(&alice, source, "Backup", feed()).await?;
    let config = json!({"force_complete_remerge":true,"new_channels_only":false,"scrubber_aware_master_selection":true,"prefer_catchup_as_primary":true});
    let options = AutoMerge {
        playlist_id: source,
        user_id: alice.id,
        config: &config,
        deactivate_failover: true,
    }
    .channel_merge("live");
    let links = || db::table("channel_failovers").filter(col("user_id").eq(alice.id));
    merge(&options, &TimeZone::UTC).await?;
    db::table("channels")
        .filter(col("playlist_id").eq(source))
        .update(Values::new().set("last_scrubber_live", false))
        .await?;
    merge(&options, &TimeZone::UTC).await?;
    assert_eq!(links().value::<i64>("channel_id").await?, Some(a));
    db::table("channels")
        .filter(col("id").eq(b))
        .update(Values::new().set("last_scrubber_live", true))
        .await?;
    merge(&options, &TimeZone::UTC).await?;
    assert_eq!(links().count().await?, 1);
    assert_eq!(links().value::<i64>("channel_id").await?, Some(b));
    assert_eq!(links().value::<i64>("channel_failover_id").await?, Some(a));
    // A manual link cannot be reversed on recovery. Leave both rows and
    // channel flags alone when the desired primary conflicts with it.
    links()
        .update(Values::new().set("auto_merge_playlist_id", None::<i64>))
        .await?;
    db::table("channels")
        .filter(col("id").eq(a))
        .update(Values::new().set("last_scrubber_live", true))
        .await?;
    assert!(merge(&options, &TimeZone::UTC).await.is_err());
    assert!(column::<bool>(b, "enabled").await?);
    assert!(!column::<bool>(a, "enabled").await?);
    assert_eq!(links().count().await?, 1);
    assert_eq!(links().value::<i64>("channel_id").await?, Some(b));
    Ok(())
}
