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

/// A playlist's auto-merge of live channels, with "Force complete re-merge" and these options.
async fn auto_merge(user: &User, playlist: i64, content_type: &str, extra: serde_json::Value) -> laravel::Result<()> {
    use app::playlist::channel_merge::{AutoMerge, merge};
    let mut config =
        json!({"force_complete_remerge": true, "new_channels_only": false, "prefer_catchup_as_primary": true});
    for (key, value) in extra.as_object().into_iter().flatten() {
        config[key] = value.clone();
    }
    let options = AutoMerge {
        playlist_id: playlist,
        user_id: user.id,
        config: &config,
        deactivate_failover: true,
    }
    .channel_merge(content_type);
    merge(&options, &laravel::time::tz::TimeZone::UTC).await?;
    Ok(())
}

/// Every failover link, as (master, failover, the playlist whose auto-merge made it).
async fn links() -> laravel::Result<Vec<(i64, i64, Option<i64>)>> {
    db::table("channel_failovers")
        .select(["channel_id", "channel_failover_id", "auto_merge_playlist_id"])
        .order_by("channel_id")
        .order_by("sort")
        .get()
        .await
}

fn feed(stream_id: &str) -> Values {
    Values::new()
        .set("enabled", true)
        .set("can_merge", true)
        .set("stream_id", stream_id.to_owned())
        .set("last_scrubber_live", true)
}

#[laravel::test]
async fn a_full_auto_merge_removes_only_the_links_it_no_longer_makes(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let main = channel(&alice, source, "Main", feed("one").set("catchup", "7")).await?;
    let backup = channel(&alice, source, "Backup", feed("one")).await?;
    let moved = channel(&alice, source, "Moved", feed("one")).await?;
    let spare = channel(&alice, source, "Spare", feed("spare")).await?;
    auto_merge(&alice, source, "live", json!({})).await?;
    assert_eq!(
        links().await?,
        [(main, backup, Some(source)), (main, moved, Some(source))]
    );

    // A link made by hand, and one another playlist's auto-merge made
    for (from, owner) in [(main, None), (backup, Some(other))] {
        insert(
            "channel_failovers",
            Values::new()
                .set("channel_id", from)
                .set("channel_failover_id", spare)
                .set("user_id", alice.id)
                .set("auto_merge_playlist_id", owner)
                .set("sort", 9),
        )
        .await?;
    }
    // The provider gives the stream id to another channel
    db::table("channels")
        .filter(col("id").eq(moved))
        .update(Values::new().set("stream_id", "two"))
        .await?;

    // Neither a merge of new channels only nor one of the VOD looks at every live channel
    auto_merge(&alice, source, "live", json!({"new_channels_only": true})).await?;
    auto_merge(&alice, source, "vod", json!({})).await?;
    assert_eq!(links().await?.len(), 4);

    auto_merge(&alice, source, "live", json!({})).await?;
    assert_eq!(
        links().await?,
        [
            (main, backup, Some(source)),
            (main, spare, None),
            (backup, spare, Some(other)),
        ]
    );
    Ok(())
}

#[laravel::test]
async fn a_backup_takes_over_whoever_made_the_link(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let main = channel(&alice, source, "Main", feed("one").set("catchup", "7")).await?;
    let backup = channel(&alice, source, "Backup", feed("one").set("enabled", false)).await?;
    // As a merge before the links had an owner left it, twice over
    for _ in 0..2 {
        insert(
            "channel_failovers",
            Values::new()
                .set("channel_id", main)
                .set("channel_failover_id", backup)
                .set("user_id", alice.id)
                .set("sort", 1),
        )
        .await?;
    }
    let health = async |id: i64, live: bool| {
        db::table("channels")
            .filter(col("id").eq(id))
            .update(Values::new().set("last_scrubber_live", live))
            .await
    };
    let aware = json!({"scrubber_aware_master_selection": true});

    // With every feed dead there is no master to pick, so the links stay
    health(main, false).await?;
    health(backup, false).await?;
    auto_merge(&alice, source, "live", aware.clone()).await?;
    assert_eq!(links().await?, [(main, backup, None), (main, backup, None)]);

    health(backup, true).await?;
    auto_merge(&alice, source, "live", aware.clone()).await?;
    assert_eq!(links().await?, [(backup, main, Some(source))]);
    assert!(column::<bool>(backup, "enabled").await?);
    assert!(!column::<bool>(main, "enabled").await?);

    // An owned link stays too while nothing answers, then turns back
    health(backup, false).await?;
    auto_merge(&alice, source, "live", aware.clone()).await?;
    assert_eq!(links().await?, [(backup, main, Some(source))]);
    health(main, true).await?;
    auto_merge(&alice, source, "live", aware).await?;
    assert_eq!(links().await?, [(main, backup, Some(source))]);
    Ok(())
}

/// The failover links made before they had an owner.
async fn unknown_links() -> laravel::Result<Vec<(i64, i64)>> {
    db::table("channel_failovers")
        .select(["channel_id", "channel_failover_id"])
        .filter(col("origin_unknown").eq(true))
        .order_by("id")
        .get()
        .await
}

#[laravel::test]
async fn an_auto_merge_takes_over_the_older_links_it_would_make(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let main = channel(&alice, source, "Main", feed("one").set("catchup", "7")).await?;
    let backup = channel(&alice, source, "Backup", feed("one")).await?;
    let mapped = channel(&alice, source, "Mapped", feed("one")).await?;
    let by_hand = channel(&alice, source, "By hand", feed("one")).await?;
    let spare = channel(&alice, source, "Spare", feed("spare")).await?;
    let older = |failover: i64, sort: i32| {
        Values::new()
            .set("channel_id", main)
            .set("channel_failover_id", failover)
            .set("user_id", alice.id)
            .set("sort", sort)
    };
    // Links as an install from before the owner and its mark has them, one of them twice
    let columns = ["auto_merge_playlist_id", "origin_unknown"];
    for column in columns {
        db::default_connection()?
            .query(db::AssertSqlSafe(format!(
                "ALTER TABLE channel_failovers DROP COLUMN {column}"
            )))
            .statement()
            .await?;
        db::table("migrations")
            .filter(col("migration").like(format!("%add_{column}_to_channel_failovers")))
            .delete()
            .await?;
    }
    for link in [
        older(backup, 1),
        older(backup, 1),
        older(mapped, 2).set("metadata", json!({"from": "api"})),
        older(spare, 3),
    ] {
        insert("channel_failovers", link).await?;
    }
    app.command("migrate --force").await.assert_successful();
    assert_eq!(
        unknown_links().await?,
        [(main, backup), (main, backup), (main, mapped), (main, spare)]
    );
    // One made since is known to be by hand
    insert("channel_failovers", older(by_hand, 4)).await?;
    assert_eq!(unknown_links().await?.len(), 4);

    // It takes over the links it makes too, but not the one from the API, the one by hand or the
    // one it wouldn't make
    let owners = async || -> laravel::Result<Vec<(i64, Option<i64>)>> {
        db::table("channel_failovers")
            .select(["channel_failover_id", "auto_merge_playlist_id"])
            .order_by("id")
            .get()
            .await
    };
    auto_merge(&alice, source, "live", json!({})).await?;
    assert_eq!(
        owners().await?,
        [
            (backup, Some(source)),
            (backup, Some(source)),
            (mapped, None),
            (spare, None),
            (by_hand, None),
        ]
    );
    assert_eq!(unknown_links().await?, [(main, mapped), (main, spare)]);

    // So once the provider reuses their stream ids, only its own go
    db::table("channels")
        .filter(col("id").is_in(vec![backup, mapped, by_hand]))
        .update(Values::new().set("stream_id", "two"))
        .await?;
    auto_merge(&alice, source, "live", json!({})).await?;
    let left = links().await?;
    for kept in [mapped, spare, by_hand] {
        assert!(left.contains(&(main, kept, None)), "{left:?}");
    }
    assert!(
        !left
            .iter()
            .any(|(master, failover, _)| (*master, *failover) == (main, backup)),
        "{left:?}"
    );
    Ok(())
}

#[laravel::test]
async fn an_auto_merge_leaves_an_older_link_to_the_playlist_that_owns_it(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let main = channel(&alice, source, "Main", feed("one").set("catchup", "7")).await?;
    let backup = channel(&alice, source, "Backup", feed("one")).await?;
    // Made between the two migrations, so it has an owner and the mark
    insert(
        "channel_failovers",
        Values::new()
            .set("channel_id", main)
            .set("channel_failover_id", backup)
            .set("user_id", alice.id)
            .set("sort", 1)
            .set("auto_merge_playlist_id", other)
            .set("origin_unknown", true),
    )
    .await?;

    auto_merge(&alice, source, "live", json!({})).await?;
    assert_eq!(links().await?, [(main, backup, Some(other))]);
    Ok(())
}

#[laravel::test]
async fn an_older_link_edited_by_hand_stays_the_users(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let main = channel(&alice, source, "Main", feed("one").set("catchup", "7")).await?;
    let a = channel(&alice, source, "A", feed("one")).await?;
    let b = channel(&alice, source, "B", feed("one")).await?;
    for (failover, sort) in [(a, 1), (b, 2)] {
        insert(
            "channel_failovers",
            Values::new()
                .set("channel_id", main)
                .set("channel_failover_id", failover)
                .set("user_id", alice.id)
                .set("sort", sort)
                .set("origin_unknown", true),
        )
        .await?;
    }
    let save = |failovers: &[i64]| {
        let failovers: Vec<String> = failovers.iter().map(i64::to_string).collect();
        app.put(format!("/channels/{main}"))
            .acting_as(&alice)
            .json(json!({"title_custom": "Main HD", "failovers": failovers}))
    };

    // A save that leaves the list alone says nothing about who made it
    save(&[a, b]).await.assert_redirect();
    assert_eq!(unknown_links().await?, [(main, a), (main, b)]);

    // The bulk action's "add as failover" picks one by hand
    let master = app::models::Channel::find_or_fail(main).await?;
    app::playlist::channels::add_failovers(&[b], &master, laravel::time::Timestamp::now()).await?;
    assert_eq!(unknown_links().await?, [(main, a)]);

    // And so does a changed list, for the one that keeps its place too
    save(&[a]).await.assert_redirect();
    assert_eq!(unknown_links().await?, []);
    auto_merge(&alice, source, "live", json!({})).await?;
    assert_eq!(links().await?, [(main, a, None), (main, b, Some(source))]);
    Ok(())
}

#[laravel::test]
async fn editing_a_channels_failovers_takes_them_from_the_auto_merge(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Source", Values::new()).await?;
    let main = channel(&alice, source, "Main", feed("one").set("catchup", "7")).await?;
    let a = channel(&alice, source, "A", feed("one")).await?;
    let b = channel(&alice, source, "B", feed("one")).await?;
    auto_merge(&alice, source, "live", json!({})).await?;
    let save = |first: i64, second: i64| {
        app.put(format!("/channels/{main}"))
            .acting_as(&alice)
            .json(json!({"title_custom": "Main HD", "failovers": [first.to_string(), second.to_string()]}))
    };

    save(a, b).await.assert_redirect();
    assert_eq!(links().await?, [(main, a, Some(source)), (main, b, Some(source))]);
    save(b, a).await.assert_redirect();
    assert_eq!(links().await?, [(main, b, None), (main, a, None)]);

    // The bulk action's "add as failover" keeps a link the auto-merge made, too
    db::table("channel_failovers")
        .update(Values::new().set("auto_merge_playlist_id", source))
        .await?;
    let master = app::models::Channel::find_or_fail(main).await?;
    app::playlist::channels::add_failovers(&[a], &master, laravel::time::Timestamp::now()).await?;
    assert_eq!(links().await?, [(main, b, Some(source)), (main, a, None)]);
    Ok(())
}
