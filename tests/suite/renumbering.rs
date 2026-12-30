//! The set-based updates behind the sort, renumber and find & replace rules: the order each one
//! writes, how it breaks ties, and the rows it leaves alone.

use app::custom_playlist::processing;
use app::playlist::find_replace::{self, Replacer, Scope};
use app::playlist::{channels, rules};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

const STAMP: &str = "2020-01-02T03:04:05";

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user and their playlist.
async fn playlist() -> laravel::Result<(i64, i64)> {
    let user = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.test")
            .set("password", "secret"),
    )
    .await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", user),
    )
    .await?;
    Ok((user, playlist))
}

async fn group(owner: (i64, i64), name: &str, kind: &str) -> laravel::Result<i64> {
    insert(
        "groups",
        Values::new()
            .set("name", name)
            .set("name_internal", name)
            .set("user_id", owner.0)
            .set("playlist_id", owner.1)
            .set("type", kind),
    )
    .await
}

/// A channel last changed at `STAMP`, which a renumbering keeps.
async fn channel(owner: (i64, i64), group: i64, title: &str, more: Values) -> laravel::Result<i64> {
    let id = insert(
        "channels",
        Values::new()
            .set("name", title)
            .set("title", title)
            .set("user_id", owner.0)
            .set("playlist_id", owner.1)
            .set("group_id", group)
            .set("updated_at", STAMP.parse::<DateTime>()?),
    )
    .await?;
    db::table("channels")
        .filter(col("id").eq(id))
        .update(more.set("sort", 99))
        .await?;
    Ok(id)
}

/// The titles (or names) of the rows, in the order their `sort` puts them, checking that it runs
/// `1..N`.
async fn sorted(table: &str, label: &str, scope: &str, id: i64) -> laravel::Result<Vec<String>> {
    let rows: Vec<(String, f64)> = db::table(table)
        .select((col(label), db::raw!("sort::double precision")))
        .filter(col(scope).eq(id))
        .order_by("sort")
        .get()
        .await?;
    let places: Vec<f64> = rows.iter().map(|(_, sort)| *sort).collect();
    let expected: Vec<f64> = (1..=rows.len()).map(|place| place as f64).collect();
    assert_eq!(places, expected);
    Ok(rows.into_iter().map(|(label, _)| label).collect())
}

async fn untouched(table: &str, id: i64) -> laravel::Result<()> {
    let kept = db::table(table)
        .filter(col("id").eq(id) & col("sort").eq(99))
        .count()
        .await?;
    assert_eq!(kept, 1);
    Ok(())
}

async fn sort(playlist: i64, target: &str, column: &str, order: &str, group: Value) -> laravel::Result<()> {
    let rule = serde_json::from_value(json!({
        "enabled": true, "target": target, "column": column, "sort": order, "group": group,
    }))?;
    rules::sort_alpha(playlist, &[rule], &TimeZone::UTC)
        .await
        .map_err(laravel::Error::msg)?;
    Ok(())
}

#[laravel::test]
async fn sorts_a_groups_channels_naturally(_app: Application) -> laravel::Result<()> {
    let owner = playlist().await?;
    let news = group(owner, "News", "live").await?;
    let other = group(owner, "Other", "live").await?;
    channel(
        owner,
        news,
        "News 10",
        Values::new().set("channel", 5).set("channel_minor", 2),
    )
    .await?;
    channel(
        owner,
        news,
        "News 2",
        Values::new().set("channel", 5).set("channel_minor", 1),
    )
    .await?;
    channel(
        owner,
        news,
        "Zed",
        Values::new().set("title_custom", "News 1").set("channel", 7),
    )
    .await?;
    let elsewhere = channel(owner, other, "A", Values::new()).await?;

    rules::sort_group(news, "ASC", "title").await?;
    assert_eq!(
        sorted("channels", "title", "group_id", news).await?,
        ["Zed", "News 2", "News 10"]
    );
    rules::sort_group(news, "desc", "title").await?;
    assert_eq!(
        sorted("channels", "title", "group_id", news).await?,
        ["News 10", "News 2", "Zed"]
    );
    rules::sort_group(news, "ASC", "channel").await?;
    assert_eq!(
        sorted("channels", "title", "group_id", news).await?,
        ["News 2", "News 10", "Zed"]
    );

    untouched("channels", elsewhere).await?;
    let stamps: Vec<DateTime> = db::table("channels").distinct().pluck("updated_at").await?;
    assert_eq!(stamps, [STAMP.parse::<DateTime>()?]);
    Ok(())
}

#[laravel::test]
async fn numbers_a_groups_channels(_app: Application) -> laravel::Result<()> {
    let owner = playlist().await?;
    let news = group(owner, "News", "live").await?;
    let on = |minor: i32| Values::new().set("enabled", true).set("channel_minor", minor);
    let first = channel(owner, news, "First", on(1)).await?;
    let off = channel(
        owner,
        news,
        "Off",
        Values::new().set("channel", 3).set("channel_minor", 4),
    )
    .await?;
    let last = channel(owner, news, "Last", on(2)).await?;
    let numbers = async || {
        db::table("channels")
            .select(("id", "channel", "channel_minor"))
            .order_by("id")
            .get::<(i64, Option<i32>, Option<i16>)>()
            .await
    };

    rules::recount_group_channels(news, 100, true).await?;
    assert_eq!(
        numbers().await?,
        [
            (first, Some(100), None),
            (off, Some(3), Some(4)),
            (last, Some(101), None)
        ]
    );
    rules::recount_group_channels(news, 0, false).await?;
    assert_eq!(
        numbers().await?,
        [(first, Some(1), None), (off, Some(2), None), (last, Some(3), None)]
    );
    channels::recount(&[last, first], 20, true).await?;
    assert_eq!(
        numbers().await?,
        [(first, Some(20), None), (off, Some(2), None), (last, Some(21), None)]
    );
    Ok(())
}

/// More ids than PostgreSQL takes parameters in a statement (65,535).
#[laravel::test]
async fn numbers_a_providers_worth_of_channels(_app: Application) -> laravel::Result<()> {
    let owner = playlist().await?;
    let news = group(owner, "News", "live").await?;
    let id = channel(owner, news, "Only", Values::new()).await?;
    let ids: Vec<i64> = (id..id + 70_000).collect();
    channels::recount(&ids, 7, true).await?;
    let number: Vec<i32> = db::table("channels").pluck("channel").await?;
    assert_eq!(number, [7]);
    Ok(())
}

#[laravel::test]
async fn sorts_vod_by_release_date_and_rating(_app: Application) -> laravel::Result<()> {
    let owner = playlist().await?;
    let movies = group(owner, "Movies", "vod").await?;
    let more = group(owner, "More", "vod").await?;
    let vod = || Values::new().set("is_vod", true);
    channel(
        owner,
        movies,
        "Unrated",
        vod().set("info", json!({"rating": ""})).set("year", "1999"),
    )
    .await?;
    channel(
        owner,
        movies,
        "Ten",
        vod().set("info", json!({"rating": "10", "release_date": "2020-05-01"})),
    )
    .await?;
    channel(
        owner,
        more,
        "Nine",
        vod()
            .set("rating", "9.5")
            .set("movie_data", json!({"releasedate": "2010-01-01"})),
    )
    .await?;
    let live = channel(owner, movies, "Live", Values::new()).await?;

    sort(owner.1, "vod_groups", "rating", "DESC", json!("all")).await?;
    untouched("channels", live).await?;
    db::table("channels").filter(col("id").eq(live)).delete().await?;
    assert_eq!(
        sorted("channels", "title", "playlist_id", owner.1).await?,
        ["Ten", "Nine", "Unrated"]
    );
    sort(owner.1, "vod_groups", "rating", "ASC", json!("all")).await?;
    assert_eq!(
        sorted("channels", "title", "playlist_id", owner.1).await?,
        ["Nine", "Ten", "Unrated"]
    );
    sort(owner.1, "vod_groups", "release_date", "DESC", json!("all")).await?;
    assert_eq!(
        sorted("channels", "title", "playlist_id", owner.1).await?,
        ["Ten", "Nine", "Unrated"]
    );

    sort(owner.1, "vod_groups", "release_date", "ASC", json!(["Movies"])).await?;
    assert_eq!(
        sorted("channels", "title", "group_id", movies).await?,
        ["Unrated", "Ten"]
    );
    sort(owner.1, "vod_groups", "rating", "DESC", json!(["Movies"])).await?;
    assert_eq!(
        sorted("channels", "title", "group_id", movies).await?,
        ["Ten", "Unrated"]
    );
    Ok(())
}

#[laravel::test]
async fn sorts_series_by_date_rating_and_activity(_app: Application) -> laravel::Result<()> {
    let (user, playlist) = playlist().await?;
    let mut categories = Vec::new();
    for name in ["Drama", "Other"] {
        categories.push(
            insert(
                "categories",
                Values::new()
                    .set("name", name)
                    .set("name_internal", name)
                    .set("user_id", user)
                    .set("playlist_id", playlist),
            )
            .await?,
        );
    }
    let series = async |name: &str, category: i64, released: Option<&str>, rating: &str| {
        insert(
            "series",
            Values::new()
                .set("name", name)
                .set("import_batch_no", "batch")
                .set("user_id", user)
                .set("playlist_id", playlist)
                .set("category_id", category)
                .set("release_date", released)
                .set("rating", rating)
                .set("sort", 99),
        )
        .await
    };
    let old = series("Old", categories[0], Some("2001-01-01"), "10").await?;
    series("New", categories[0], Some("2015-01-01"), "9").await?;
    series("Undated", categories[0], None, "").await?;
    let other = series("Other", categories[1], Some("2005-01-01"), "1").await?;
    let season = insert(
        "seasons",
        Values::new()
            .set("name", "Season 1")
            .set("season_number", 1)
            .set("import_batch_no", "batch")
            .set("user_id", user)
            .set("playlist_id", playlist)
            .set("series_id", old),
    )
    .await?;
    // The latest aired episode counts, one still to air doesn't
    for aired in ["2020-06-01", "2999-01-01"] {
        insert(
            "episodes",
            Values::new()
                .set("title", aired)
                .set("import_batch_no", "batch")
                .set("user_id", user)
                .set("playlist_id", playlist)
                .set("series_id", old)
                .set("season_id", season)
                .set("info", json!({"release_date": aired})),
        )
        .await?;
    }

    for (column, order, expected) in [
        ("release_date", "DESC", ["New", "Old", "Undated"]),
        ("release_date", "ASC", ["Undated", "Old", "New"]),
        ("rating", "DESC", ["Old", "New", "Undated"]),
        ("rating", "ASC", ["New", "Old", "Undated"]),
        ("recent_activity", "DESC", ["Old", "New", "Undated"]),
        ("recent_activity", "ASC", ["New", "Old", "Undated"]),
    ] {
        sort(playlist, "series_categories", column, order, json!(["Drama"])).await?;
        assert_eq!(
            sorted("series", "name", "category_id", categories[0]).await?,
            expected,
            "{column} {order}"
        );
        untouched("series", other).await?;
    }
    sort(playlist, "series_categories", "recent_activity", "DESC", json!("all")).await?;
    assert_eq!(
        sorted("series", "name", "playlist_id", playlist).await?,
        ["Old", "New", "Other", "Undated"]
    );
    Ok(())
}

#[laravel::test]
async fn processes_a_custom_playlists_channels(_app: Application) -> laravel::Result<()> {
    let owner = playlist().await?;
    let news = group(owner, "News", "live").await?;
    let mut customs = Vec::new();
    for name in ["Mine", "Other"] {
        customs.push(
            insert(
                "custom_playlists",
                Values::new()
                    .set("name", name)
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", owner.0),
            )
            .await?,
        );
    }
    let ten = channel(owner, news, "News 10", Values::new().set("channel", 1)).await?;
    let two = channel(owner, news, "News 2", Values::new().set("channel", 2)).await?;
    let movie = channel(owner, news, "Movie", Values::new().set("is_vod", true)).await?;
    for custom in &customs {
        for (id, number, minor) in [(ten, Some(8), Some(2)), (two, Some(8), Some(1)), (movie, None, None)] {
            db::table("channel_custom_playlist")
                .insert(
                    Values::new()
                        .set("custom_playlist_id", *custom)
                        .set("channel_id", id)
                        .set("channel_number", number)
                        .set("channel_minor", minor)
                        .set("sort", 99),
                )
                .await?;
        }
    }
    let process = async |rule: Value| {
        let options = serde_json::from_value(json!({
            "custom_playlist_id": customs[0], "uuid": "tags", "rules": [rule],
        }))?;
        processing::run(&options).await.map_err(laravel::Error::msg)
    };
    // Each pivot row's channel, sort and number
    let pivots = async |custom: i64| {
        db::table("channel_custom_playlist")
            .select((
                col("channel_id"),
                db::raw!("sort::double precision"),
                col("channel_number"),
                col("channel_minor"),
            ))
            .filter(col("custom_playlist_id").eq(custom))
            .order_by("channel_id")
            .get::<(i64, f64, Option<i32>, Option<i16>)>()
            .await
    };
    let before = pivots(customs[1]).await?;

    process(json!({"action": "sort_alpha", "type": "live", "column": "title", "sort": "ASC"})).await?;
    assert_eq!(
        pivots(customs[0]).await?,
        [
            (ten, 2.0, Some(8), Some(2)),
            (two, 1.0, Some(8), Some(1)),
            (movie, 99.0, None, None)
        ]
    );
    process(json!({"action": "sort_alpha", "type": "live", "column": "channel", "sort": "DESC"})).await?;
    assert_eq!(
        pivots(customs[0]).await?,
        [
            (ten, 1.0, Some(8), Some(2)),
            (two, 2.0, Some(8), Some(1)),
            (movie, 99.0, None, None)
        ]
    );
    process(json!({"action": "recount", "type": "all", "start": 50})).await?;
    assert_eq!(
        pivots(customs[0]).await?,
        [
            (ten, 1.0, Some(50), None),
            (two, 2.0, Some(51), None),
            (movie, 99.0, Some(52), None)
        ]
    );
    assert_eq!(pivots(customs[1]).await?, before);
    Ok(())
}

#[laravel::test]
async fn replaces_text_in_columns_and_info(_app: Application) -> laravel::Result<()> {
    let owner = playlist().await?;
    let movies = group(owner, "Old Movies", "vod").await?;
    let info = json!({"genre": "Old \"Drama\"", "year": 1999});
    let id = channel(owner, movies, "Old {a}, \\ 'b'", Values::new().set("info", info)).await?;
    let bare = channel(owner, movies, "Bare", Values::new()).await?;
    let replacer = Replacer::new("Old", "New", false).map_err(laravel::Error::msg)?;
    let scope = Scope {
        ids: Some(vec![id, bare]),
        ..Scope::playlist(owner.1, owner.0)
    };

    for column in ["title", "info->genre"] {
        let updated = find_replace::channels(&scope, column, &replacer, &TimeZone::UTC).await;
        assert_eq!(updated, Ok(1), "{column}");
    }
    let scope = Scope {
        group_type: Some("vod".into()),
        ..Scope::playlist(owner.1, owner.0)
    };
    let updated = find_replace::names("groups", "name", &scope, &replacer, false, &TimeZone::UTC).await;
    assert_eq!(updated, Ok(1));

    let (title, info, stamp): (String, Value, DateTime) = db::table("channels")
        .select(("title_custom", "info", "updated_at"))
        .filter(col("id").eq(id))
        .first()
        .await?
        .expect("the channel");
    assert_eq!(title, "New {a}, \\ 'b'");
    assert_eq!(info, json!({"genre": "New \"Drama\"", "year": 1999}));
    assert!(stamp > STAMP.parse::<DateTime>()?);
    let names: Vec<String> = db::table("groups").pluck("name").await?;
    assert_eq!(names, ["New Movies"]);
    let stamps: Vec<DateTime> = db::table("channels")
        .filter(col("id").eq(bare))
        .pluck("updated_at")
        .await?;
    assert_eq!(stamps, [STAMP.parse::<DateTime>()?]);
    Ok(())
}
