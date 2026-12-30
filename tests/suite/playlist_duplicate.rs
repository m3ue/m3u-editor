//! Duplicate on Sources: a playlist copied with its groups, channels and their failovers,
//! bouquets, categories, series, seasons and episodes, the original left as it was.

use app::jobs::DuplicatePlaylist;
use app::playlist::duplicate::Options;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn duplicate(playlist: i64) -> laravel::Result<Option<i64>> {
    DuplicatePlaylist {
        options: Options {
            playlist_id: playlist,
            name: "Provider (Copy)".into(),
        },
        timezone: None,
        context: Value::Null,
    }
    .dispatch_sync()
    .await?;
    db::table("playlists")
        .filter(col("name").eq("Provider (Copy)"))
        .value("id")
        .await
}

async fn bell() -> laravel::Result<Vec<Value>> {
    db::table("notifications")
        .order_by(col("created_at").asc())
        .pluck("data")
        .await
}

/// A playlist, and a row of it.
async fn provider() -> laravel::Result<(i64, impl Fn() -> Values)> {
    let user = insert(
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
            .set("user_id", user)
            .set("url", "https://example.com/list.m3u")
            .set("import_prefs", json!({ "selected_groups": ["News"] }))
            .set("short_urls_enabled", true)
            .set("short_urls", json!([{ "type": "m3u", "key": "abc" }])),
    )
    .await?;
    Ok((playlist, move || {
        Values::new().set("user_id", user).set("playlist_id", playlist)
    }))
}

#[laravel::test]
async fn copies_a_playlist_with_all_it_holds(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let (playlist, row) = provider().await?;
    let group = |name: &str| row().set("name", name).set("name_internal", name).set("type", "live");
    let profile = insert(
        "stream_profiles",
        Values::new()
            .set("name", "HLS")
            .set("args", "-i {input_url}")
            .set("format", "m3u8")
            .set("user_id", db::table("users").value::<i64>("id").await?),
    )
    .await?;
    let merged = insert("groups", group("All news").set("is_merged", true).set("custom", true)).await?;
    let news = insert(
        "groups",
        group("News").set("parent_id", merged).set("stream_profile_id", profile),
    )
    .await?;
    let trashed = insert("groups", group("Gone").set("deleted_at", laravel::now())).await?;
    let channel = |title: &str, group: i64| {
        row()
            .set("title", title)
            .set("name", title)
            .set("url", format!("https://example.com/{title}.ts"))
            .set("uuid", laravel::str::uuid())
            .set("group_id", group)
            .set("enabled", true)
            .set("channel", 7)
    };
    let one = insert("channels", channel("One", news)).await?;
    let two = insert("channels", channel("Two", news)).await?;
    insert("channels", channel("Clone", news).set("is_aio_failover_clone", true)).await?;
    insert("channels", channel("Trashed", trashed)).await?;
    insert(
        "channel_failovers",
        Values::new()
            .set("user_id", db::table("users").value::<i64>("id").await?)
            .set("channel_id", one)
            .set("channel_failover_id", two)
            .set("sort", 3),
    )
    .await?;
    insert(
        "bouquets",
        row().set("name", "Mornings").set("group_selections", json!(["News"])),
    )
    .await?;
    let category = |name: &str| row().set("name", name).set("name_internal", name);
    let shows = insert("categories", category("Shows").set("is_merged", true)).await?;
    let drama = insert("categories", category("Drama").set("parent_id", shows)).await?;
    let series = insert(
        "series",
        row()
            .set("name", "Show")
            .set("category_id", drama)
            .set("import_batch_no", "batch"),
    )
    .await?;
    for number in [2, 1] {
        let season = insert(
            "seasons",
            row()
                .set("name", format!("Season {number}"))
                .set("season_number", number)
                .set("series_id", series)
                .set("category_id", drama)
                .set("import_batch_no", "batch"),
        )
        .await?;
        insert(
            "episodes",
            row()
                .set("title", format!("S{number}E1"))
                .set("episode_num", 1)
                .set("season", number)
                .set("series_id", series)
                .set("season_id", season)
                .set("import_batch_no", "batch"),
        )
        .await?;
    }
    let tables = [
        ("groups", 2),
        ("channels", 2),
        ("bouquets", 1),
        ("categories", 2),
        ("series", 1),
        ("seasons", 2),
        ("episodes", 2),
    ];
    let originals = || async {
        let mut counts = Vec::new();
        for (table, _) in tables {
            let count = db::table(table).filter(col("playlist_id").eq(playlist)).count().await?;
            counts.push((table, count));
        }
        Ok::<_, laravel::Error>(counts)
    };
    let before = originals().await?;

    let copy = duplicate(playlist).await?.or_abort(404)?;
    assert_eq!(originals().await?, before);
    for (table, copied) in tables {
        let count = db::table(table).filter(col("playlist_id").eq(copy)).count().await?;
        assert_eq!(count, copied, "{table}");
    }
    // Its own links, not the original's
    let (url, prefs, short, uuids): (Option<String>, Option<Value>, Option<bool>, i64) = db::table("playlists")
        .select([
            col("url").into(),
            col("import_prefs").into(),
            col("short_urls_enabled").into(),
            db::expr(db::table("playlists").select([db::raw!("count(distinct uuid)")])).alias("uuids"),
        ] as [db::Selection; 4])
        .filter(col("id").eq(copy))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(url.as_deref(), Some("https://example.com/list.m3u"));
    assert_eq!(prefs, Some(json!({ "selected_groups": ["News"] })));
    assert_eq!((short, uuids), (Some(false), 2));

    // The copy's rows point at each other: a group in its merged group, a channel in its group,
    // with the group's stream profile
    let of_copy = |table: &str, name: &str| {
        let name = name.to_owned();
        db::table(table).filter(col("playlist_id").eq(copy) & col("name").eq(name))
    };
    let new_merged: Option<i64> = of_copy("groups", "All news").value("id").await?;
    let new_news: Option<(i64, Option<i64>)> = of_copy("groups", "News").select(["id", "parent_id"]).first().await?;
    let (new_news, parent) = new_news.or_abort(404)?;
    assert_eq!(parent, new_merged);
    type Copied = (i64, Option<i64>, Option<i64>, Option<i32>, Option<bool>);
    let copied: Option<Copied> = of_copy("channels", "One")
        .select(["id", "group_id", "stream_profile_id", "channel", "enabled"])
        .first()
        .await?;
    let (new_one, group_id, stream_profile, number, enabled) = copied.or_abort(404)?;
    assert_eq!(
        (group_id, stream_profile, number, enabled),
        (Some(new_news), Some(profile), Some(7), Some(true))
    );
    let failovers: Vec<(i64, i64, Option<i32>)> = db::table("channel_failovers")
        .select(["channel_id", "channel_failover_id", "sort"])
        .order_by(col("id").asc())
        .get()
        .await?;
    assert_eq!(failovers, [(one, two, Some(3)), (new_one, two, Some(3))]);
    let new_shows: Option<i64> = of_copy("categories", "Shows").value("id").await?;
    let new_drama: Option<(i64, Option<i64>)> = of_copy("categories", "Drama")
        .select(["id", "parent_id"])
        .first()
        .await?;
    assert_eq!(new_drama.map(|(_, parent)| parent), Some(new_shows));
    let episodes: Vec<(String, String, i64)> = db::table("episodes")
        .join("seasons", col("seasons.id").eq(col("episodes.season_id")))
        .join("series", col("series.id").eq(col("seasons.series_id")))
        .filter(col("episodes.playlist_id").eq(copy) & col("series.playlist_id").eq(copy))
        .filter(col("episodes.series_id").eq(col("series.id")))
        .select(["episodes.title", "seasons.name", "series.category_id"])
        .order_by(col("episodes.id").asc())
        .get()
        .await?;
    let drama = new_drama.map(|(id, _)| id).unwrap_or_default();
    assert_eq!(
        episodes,
        [
            ("S1E1".into(), "Season 1".into(), drama),
            ("S2E1".into(), "Season 2".into(), drama),
        ]
    );

    let told = bell().await?;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["title"], "Playlist Duplicated");
    Ok(())
}

#[laravel::test]
async fn a_copy_that_fails_leaves_nothing(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let (playlist, row) = provider().await?;
    let merged = insert(
        "groups",
        row()
            .set("name", "All")
            .set("name_internal", "All")
            .set("is_merged", true),
    )
    .await?;
    insert(
        "channels",
        row().set("title", "One").set("name", "One").set("group_id", merged),
    )
    .await?;

    assert_eq!(duplicate(playlist).await?, None);
    assert_eq!(db::table("groups").count().await?, 1);
    let told = bell().await?;
    assert_eq!(told[0]["title"], "Error duplicating \"Provider\"");
    assert_eq!(
        told[0]["body"],
        "Channels cannot be assigned to a merged group; assign them to one of its child groups instead."
    );
    Ok(())
}
