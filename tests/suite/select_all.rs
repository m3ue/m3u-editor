//! Select all (Filament's select all across pages): the Live Channels, VOD and Series tables
//! publish their scope, and a bulk action given a selection acts on every row of the table's
//! query as it runs (its scope, tab, search and filters), less the rows unticked since.

use app::jobs::DetachItemsFromCustomPlaylist;
use app::models::User;
use laravel::db::{self, AssertSqlSafe, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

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

async fn playlist(user: &User, name: &str) -> laravel::Result<i64> {
    insert(
        "playlists",
        Values::new()
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", user.id),
    )
    .await
}

async fn group(user: &User, playlist: i64, name: &str, kind: &str) -> laravel::Result<i64> {
    insert(
        "groups",
        Values::new()
            .set("name", name)
            .set("name_internal", name)
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("type", kind),
    )
    .await
}

async fn channel(user: &User, playlist: i64, group: i64, title: &str, vod: bool) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("name", title)
            .set("title", title)
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("group_id", group)
            .set("enabled", true)
            .set("is_vod", vod),
    )
    .await
}

/// The channels (or series) of `ids` still enabled.
async fn enabled(table: &str, ids: &[i64]) -> laravel::Result<Vec<i64>> {
    db::table(table)
        .filter(col("id").is_in(ids.to_vec()))
        .filter(col("enabled").eq(true))
        .order_by(col("id").asc())
        .pluck("id")
        .await
}

/// A bulk action's body on Select all: the page's keys (the inputs require some), and the table's
/// scope, query and unticked rows.
fn select_all(page: &[i64], scope: Value, query: Value, except: &[i64]) -> Value {
    json!({
        "keys": page.iter().map(i64::to_string).collect::<Vec<_>>(),
        "selection": {
            "scope": scope,
            "query": query,
            "except": except.iter().map(i64::to_string).collect::<Vec<_>>(),
        },
    })
}

#[laravel::test]
async fn select_all_takes_every_row_of_the_tables_query(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let first = playlist(&alice, "First").await?;
    let second = playlist(&alice, "Second").await?;
    let news = group(&alice, first, "News", "live").await?;
    let sports = group(&alice, first, "Sports", "live").await?;
    let headlines = channel(&alice, first, news, "Headlines", false).await?;
    let weather = channel(&alice, first, news, "Weather", false).await?;
    let local = channel(&alice, first, news, "Local News", false).await?;
    let football = channel(&alice, first, sports, "Football", false).await?;
    let elsewhere = channel(
        &alice,
        second,
        group(&alice, second, "Misc", "live").await?,
        "Elsewhere",
        false,
    )
    .await?;
    let bob = user("bob@example.com").await?;
    let theirs_playlist = playlist(&bob, "Bob's").await?;
    let theirs = channel(
        &bob,
        theirs_playlist,
        group(&bob, theirs_playlist, "B", "live").await?,
        "Theirs",
        false,
    )
    .await?;
    let everyone = [headlines, weather, local, football, elsewhere, theirs];

    // The list publishes its scope
    app.get(format!("/channels?activeTab=playlist_{first}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.select_all.list", "live")
        .equals("table.pagination.total", 4);

    // The first playlist's tab, less one unticked: the second playlist's and Bob's stay
    app.post("/channels/disable")
        .acting_as(&alice)
        .json(select_all(
            &[headlines],
            json!({"list": "live"}),
            json!({"activeTab": format!("playlist_{first}")}),
            &[weather],
        ))
        .await
        .assert_redirect();
    assert_eq!(enabled("channels", &everyone).await?, vec![weather, elsewhere, theirs]);

    // A search narrows it as the table does
    app.post("/channels/enable")
        .acting_as(&alice)
        .json(select_all(
            &[headlines],
            json!({"list": "live"}),
            json!({"activeTab": "all", "search": "news"}),
            &[],
        ))
        .await
        .assert_redirect();
    assert_eq!(
        enabled("channels", &everyone).await?,
        vec![weather, local, elsewhere, theirs]
    );

    // A group's page publishes its group, and takes only its channels
    app.get(format!("/groups/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.select_all.list", "live")
        .equals("table.select_all.group", news);
    app.post("/channels/enable")
        .acting_as(&alice)
        .json(select_all(
            &[headlines],
            json!({"list": "live", "group": news}),
            json!({"activeTab": "all"}),
            &[],
        ))
        .await
        .assert_redirect();
    assert_eq!(
        enabled("channels", &everyone).await?,
        vec![headlines, weather, local, elsewhere, theirs]
    );

    // Someone else's selection takes none of Alice's rows
    app.post("/channels/disable")
        .acting_as(&bob)
        .json(select_all(
            &[theirs],
            json!({"list": "live", "group": news}),
            json!({}),
            &[],
        ))
        .await
        .assert_redirect();
    assert_eq!(
        enabled("channels", &everyone).await?,
        vec![headlines, weather, local, elsewhere, theirs]
    );

    // A selection of another list, or of nothing it knows, is refused
    app.post("/channels/disable")
        .acting_as(&alice)
        .json(select_all(&[headlines], json!({"list": "series"}), json!({}), &[]))
        .await
        .assert_unprocessable();
    app.post("/channels/disable")
        .acting_as(&alice)
        .json(select_all(&[headlines], json!("everything"), json!({}), &[]))
        .await
        .assert_unprocessable();
    Ok(())
}

#[laravel::test]
async fn select_all_on_vod_series_and_a_custom_playlist(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DetachItemsFromCustomPlaylist>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let films = group(&alice, provider, "Films", "vod").await?;
    let heist = channel(&alice, provider, films, "Heist", true).await?;
    let comedy = channel(&alice, provider, films, "Comedy", true).await?;
    let live = channel(
        &alice,
        provider,
        group(&alice, provider, "Live", "live").await?,
        "Live",
        false,
    )
    .await?;

    app.get("/vods")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.select_all.list", "vod");
    app.post("/vods/disable")
        .acting_as(&alice)
        .json(select_all(
            &[heist],
            json!({"list": "vod"}),
            json!({"activeTab": "all"}),
            &[],
        ))
        .await
        .assert_redirect();
    assert_eq!(enabled("channels", &[heist, comedy, live]).await?, vec![live]);

    let category = insert(
        "categories",
        Values::new()
            .set("name", "Dramas")
            .set("name_internal", "Dramas")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    let mut shows = Vec::new();
    for name in ["Pilot", "Finale", "Elsewhere"] {
        shows.push(
            insert(
                "series",
                Values::new()
                    .set("name", name)
                    .set("import_batch_no", "manual")
                    .set("user_id", alice.id)
                    .set("playlist_id", provider)
                    .set("category_id", (name != "Elsewhere").then_some(category))
                    .set("enabled", true),
            )
            .await?,
        );
    }
    app.get(format!("/categories/{category}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.select_all.list", "series")
        .equals("table.select_all.category", category);
    app.post("/series/disable")
        .acting_as(&alice)
        .json(select_all(
            &[shows[0]],
            json!({"list": "series", "category": category}),
            json!({}),
            &[],
        ))
        .await
        .assert_redirect();
    assert_eq!(enabled("series", &shows).await?, vec![shows[2]]);

    // A custom playlist's tab: its members only
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Mine")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id),
    )
    .await?;
    db::table("channel_custom_playlist")
        .insert(Values::new().set("channel_id", heist).set("custom_playlist_id", custom))
        .await?;
    app.get(format!("/custom-playlists/{custom}/edit?activeTab=vod"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.select_all.custom_playlist", custom);
    app.delete(format!("/custom-playlists/{custom}/items/vod"))
        .acting_as(&alice)
        .json(select_all(
            &[heist],
            json!({"list": "vod", "custom_playlist": custom}),
            json!({}),
            &[],
        ))
        .await
        .assert_redirect();
    let pushed = queue.pushed::<DetachItemsFromCustomPlaylist>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().request.ids, vec![heist]);
    // A live selection on the VOD tab is refused
    app.delete(format!("/custom-playlists/{custom}/items/vod"))
        .acting_as(&alice)
        .json(select_all(
            &[heist],
            json!({"list": "live", "custom_playlist": custom}),
            json!({}),
            &[],
        ))
        .await
        .assert_unprocessable();

    // Someone else's custom playlist isn't a scope of theirs
    let bob = user("bob@example.com").await?;
    let theirs = playlist(&bob, "Bob's").await?;
    let film = channel(&bob, theirs, group(&bob, theirs, "F", "vod").await?, "Film", true).await?;
    app.post("/vods/enable")
        .acting_as(&bob)
        .json(select_all(
            &[film],
            json!({"list": "vod", "custom_playlist": custom}),
            json!({}),
            &[],
        ))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn select_all_reaches_past_the_bind_parameter_limit(app: Application) -> laravel::Result<()> {
    // The probes, maps and adds are queued, not run over 70,000 channels
    let _queue = queue::fake();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let news = group(&alice, provider, "News", "live").await?;
    let moved = group(&alice, provider, "Moved", "live").await?;
    // More channels than one statement may bind (65,535), in one insert (no builder form for a
    // set-based insert)
    db::default_connection()?
        .query(AssertSqlSafe(format!(
            "INSERT INTO channels (name, title, user_id, playlist_id, group_id, \"group\", enabled, is_vod) \
             SELECT 'Channel ' || n, 'Channel ' || n, {user}, {provider}, {news}, 'News', true, false \
             FROM generate_series(1, 70000) AS n",
            user = alice.id,
        )))
        .unprepared()
        .await?;
    let first: i64 = db::table("channels")
        .filter(col("playlist_id").eq(provider))
        .order_by(col("id").asc())
        .value("id")
        .await?
        .or_abort(404)?;
    let everything = || select_all(&[first], json!({"list": "live"}), json!({"activeTab": "all"}), &[]);
    let count = |column: &'static str, value: Value| async move {
        db::table("channels")
            .filter(col("playlist_id").eq(provider))
            .filter(col(column).eq(value))
            .count()
            .await
    };

    app.post("/channels/disable")
        .acting_as(&alice)
        .json(everything())
        .await
        .assert_redirect();
    assert_eq!(count("enabled", json!(false)).await?, 70_000);

    let mut moving = everything();
    moving["playlist"] = json!(provider.to_string());
    moving["group"] = json!(moved.to_string());
    app.post("/channels/move")
        .acting_as(&alice)
        .json(moving)
        .await
        .assert_redirect();
    assert_eq!(count("group_id", json!(moved)).await?, 70_000);

    let mut recount = everything();
    recount["start"] = json!(1);
    app.post("/channels/recount")
        .acting_as(&alice)
        .json(recount)
        .await
        .assert_redirect();
    assert_eq!(count("channel", json!(70_000)).await?, 1);

    // Every other bulk action of the list takes the whole selection too
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Mine")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id),
    )
    .await?;
    for (url, fields) in [
        ("/channels/enable", json!({})),
        ("/channels/enable-epg-mapping", json!({})),
        ("/channels/disable-epg-mapping", json!({})),
        ("/channels/enable-merge", json!({})),
        ("/channels/disable-merge", json!({})),
        ("/channels/enable-probing", json!({})),
        ("/channels/disable-probing", json!({})),
        ("/channels/remove-aed-profile", json!({})),
        ("/channels/unmap", json!({})),
        ("/channels/probe", json!({})),
        ("/channels/preferred-logo", json!({"logo_type": "epg"})),
        ("/channels/logo-override", json!({"logo": "https://logos.test/one.png"})),
        ("/channels/timeshift", json!({"shift": 1})),
        ("/channels/epg-shift", json!({"tvg_shift": "1"})),
        ("/channels/tvg-id", json!({"stream_id_custom": "bulk"})),
        ("/channels/tvg-type", json!({"tvg_type": "live"})),
        ("/channels/stream-profile", json!({"stream_profile_id": null})),
        (
            "/channels/custom-playlist",
            json!({"playlist": custom.to_string(), "mode": "original"}),
        ),
        (
            "/channels/find-replace",
            json!({"column": "title", "find_replace": "Channel", "replace_with": "Stream"}),
        ),
    ] {
        let mut body = everything();
        for (name, value) in fields.as_object().into_iter().flatten() {
            body[name] = value.clone();
        }
        let response = app.post(url).acting_as(&alice).json(body).await;
        assert!(response.status().is_redirection(), "{url}: {}", response.status());
    }
    assert_eq!(count("shift", json!(1)).await?, 70_000);
    let live = db::table("channels")
        .filter(col("playlist_id").eq(provider))
        .filter(col("tvg_type").eq("live"))
        .count()
        .await?;
    assert_eq!(live, 70_000);
    Ok(())
}
