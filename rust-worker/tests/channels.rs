//! Live Channels: the playlist tabs, the filters and search, the inline cells and switches, and
//! the header's merge and Find & Replace actions.

use app::jobs::{FindAndReplace, Unmerge};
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
            "Playlist auto-sort enabled; any changes will be overwritten on next sync",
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
        job.options.kind == "channels" && job.options.playlist_id == Some(provider) && job.options.reactivate
    });
    Ok(())
}
