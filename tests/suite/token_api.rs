//! The token API (`/user`, `/channel`, `/group`, `/custom-playlist`, `/proxy` and a playlist's
//! stats): authentication, the methods a route doesn't take, its validation errors (in JSON or
//! form bodies), and what each route answers and writes, for the token's user alone.

use app::jobs::{AddItemsToCustomPlaylist, DetachItemsFromCustomPlaylist};
use app::models::OutputUser;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::numeric::Decimal;
use laravel::queue;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel_sanctum::HasApiTokens;
use serde_json::{Value, json};

const PROVIDER: &str = "http://203.0.113.10";

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user, their token and their playlist.
struct Owner {
    id: i64,
    token: String,
    playlist: i64,
    uuid: String,
}

impl Owner {
    async fn new(name: &str) -> laravel::Result<Self> {
        let id = insert(
            "users",
            Values::new()
                .set("name", name)
                .set("email", format!("{name}@example.com"))
                .set("password", "unused")
                .set("permissions", json!(["use_proxy"])),
        )
        .await?;
        let owner = OutputUser::query().find(id).await?.or_abort(404)?;
        let token = owner
            .create_token("api".to_owned())
            .abilities(vec!["*".to_owned()])
            .await?;
        let uuid = laravel::str::uuid().to_string();
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", format!("{name}'s"))
                .set("uuid", uuid.as_str())
                .set("user_id", id)
                .set("url", format!("{PROVIDER}/list.m3u"))
                .set("status", "completed")
                .set("source_type", "m3u"),
        )
        .await?;
        Ok(Self {
            id,
            token: token.plain_text_token.to_string(),
            playlist,
            uuid,
        })
    }

    /// A row of the playlist's.
    fn row(&self) -> Values {
        Values::new().set("user_id", self.id).set("playlist_id", self.playlist)
    }

    async fn channel(&self, title: &str, set: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        let channel = self
            .row()
            .set("title", title)
            .set("name", title)
            .set("url", format!("{PROVIDER}/{title}.ts"));
        insert("channels", set(channel)).await
    }

    async fn group(&self, name: &str, set: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        let group = self.row().set("name", name).set("name_internal", name);
        insert("groups", set(group)).await
    }

    async fn custom_playlist(&self) -> laravel::Result<(i64, String)> {
        let uuid = laravel::str::uuid().to_string();
        let id = insert(
            "custom_playlists",
            Values::new()
                .set("name", "Favorites")
                .set("uuid", uuid.as_str())
                .set("user_id", self.id),
        )
        .await?;
        Ok((id, uuid))
    }

    async fn get(&self, app: &Application, path: &str) -> TestResponse {
        app.get(path)
            .token(&self.token)
            .header("Accept", "application/json")
            .await
    }

    async fn post(&self, app: &Application, path: &str, body: Value) -> TestResponse {
        app.post(path).token(&self.token).json(body).await
    }

    async fn patch(&self, app: &Application, path: &str, body: Value) -> TestResponse {
        app.patch(path).token(&self.token).json(body).await
    }

    async fn delete(&self, app: &Application, path: &str, body: Value) -> TestResponse {
        app.delete(path).token(&self.token).json(body).await
    }
}

fn unset(values: Values) -> Values {
    values
}

/// The titles of an answer's `data`.
fn titles(response: &TestResponse) -> Vec<String> {
    let data = response.json();
    let rows = data["data"].as_array().cloned().unwrap_or_default();
    rows.iter()
        .map(|row| row["title"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn enabled(channel: i64) -> laravel::Result<Option<bool>> {
    db::table("channels")
        .filter(col("id").eq(channel))
        .value("enabled")
        .await
}

async fn group_of(channel: i64) -> laravel::Result<Option<(Option<i64>, Option<String>)>> {
    db::table("channels")
        .select(["group_id", "group"])
        .filter(col("id").eq(channel))
        .first()
        .await
}

#[laravel::test]
async fn answers_without_a_token_and_for_other_methods_in_json(app: Application) -> laravel::Result<()> {
    app.get("/user/playlists")
        .await
        .assert_status(401)
        .assert_json(json!({ "message": "Unauthenticated." }));
    app.get("/user/playlists")
        .header("Authorization", "Bearer 1|not-a-token")
        .await
        .assert_status(401);

    app.get("/group")
        .await
        .assert_status(405)
        .assert_header("allow", "POST")
        .assert_json(json!({
            "message": "The GET method is not supported for route group. Supported methods: POST.",
        }));

    let alice = Owner::new("alice").await?;
    alice
        .get(&app, "/channel/abc")
        .await
        .assert_status(405)
        .assert_json(json!({
            "message": "The GET method is not supported for route channel/abc. Supported methods: PATCH.",
        }));
    // A missing route is Laravel's page, or JSON when the request asks for it
    app.get("/group/abc").await.assert_not_found();
    app.get("/group/abc")
        .header("Accept", "application/json")
        .await
        .assert_not_found()
        .assert_json(json!({ "message": "The route group/abc could not be found." }));

    // An expired token no longer signs in
    db::table("personal_access_tokens")
        .update(Values::new().set("expires_at", "2020-01-01 00:00:00"))
        .await?;
    alice.get(&app, "/user/playlists").await.assert_status(401);
    Ok(())
}

#[laravel::test]
async fn lists_the_users_playlists_and_guides(app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("*/streams/by-metadata*", json!({ "total_matching": 2 }));
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let live = alice.channel("News", |channel| channel.set("enabled", true)).await?;
    alice.channel("Film", |channel| channel.set("is_vod", true)).await?;
    alice.group("Sports", |group| group.set("type", "live")).await?;
    db::table("playlists")
        .filter(col("id").eq(alice.playlist))
        .update(
            Values::new()
                .set("enable_proxy", true)
                .set("streams", 3)
                .set("synced", "2026-12-01 10:00:00"),
        )
        .await?;
    let (custom, custom_uuid) = alice.custom_playlist().await?;
    insert_pivot(custom, live).await?;
    for (owner, name) in [(&alice, "Guide"), (&bob, "Bob's guide")] {
        let guide = insert(
            "epgs",
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id)
                .set("status", "completed"),
        )
        .await?;
        insert(
            "epg_channels",
            Values::new()
                .set("name", "News")
                .set("channel_id", "news")
                .set("epg_id", guide)
                .set("user_id", owner.id),
        )
        .await?;
    }

    alice
        .get(&app, "/user/playlists")
        .await
        .assert_ok()
        .assert_exact_json(json!([
            {
                "name": "alice's",
                "uuid": alice.uuid,
                "type": "playlist",
                "total_channels": 2,
                "enabled_channels": 1,
                "live_channels": 1,
                "vod_channels": 1,
                "groups_count": 1,
                "proxy_enabled": true,
                "active_streams": 2,
                "last_sync": "2026-12-01T10:00:00+00:00",
                "status": "completed",
                "source_type": "m3u",
            },
            {
                "name": "Favorites",
                "uuid": custom_uuid,
                "type": "custom_playlist",
                "total_channels": 1,
                "enabled_channels": 1,
                "live_channels": 1,
                "vod_channels": 0,
                "groups_count": 0,
                "proxy_enabled": false,
                "active_streams": 0,
                "last_sync": null,
                "status": null,
                "source_type": null,
            },
        ]));
    alice
        .get(&app, "/user/epgs")
        .await
        .assert_ok()
        .assert_json_count(1)
        .assert_json_path("0.name", "Guide")
        .assert_json_path("0.channel_count", 1)
        .assert_json_path("0.is_processing", false);

    // A playlist's stats name its provider, so they're its owner's alone
    let stats = format!("/playlist/{}/stats", alice.uuid);
    alice.get(&app, &stats).await.assert_ok().assert_exact_json(json!({
        "success": true,
        "data": {
            "uuid": alice.uuid,
            "name": "alice's",
            "channels": {
                "total": 2,
                "enabled": 1,
                "disabled": 1,
                "live": 1,
                "live_enabled": 1,
                "vod": 1,
                "vod_enabled": 0,
            },
            "groups": { "total": 1, "live": 1, "vod": 0 },
            "series": { "total": 0, "enabled": 0 },
            "sync": {
                "last_sync": "2026-12-01T10:00:00+00:00",
                "sync_time_seconds": null,
                "is_processing": false,
                "status": "completed",
            },
            "proxy": { "enabled": true, "active_streams": 2, "max_connections": 3 },
            "source": { "type": "m3u", "url": "203.0.113.10" },
        },
    }));
    bob.get(&app, &stats)
        .await
        .assert_status(403)
        .assert_json_path("message", "You do not have permission to access this playlist");
    alice
        .get(&app, &format!("/playlist/{}/stats", laravel::str::uuid()))
        .await
        .assert_not_found();
    Ok(())
}

async fn insert_pivot(custom: i64, channel: i64) -> laravel::Result<()> {
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("custom_playlist_id", custom)
                .set("channel_id", channel),
        )
        .await?;
    Ok(())
}

#[laravel::test]
async fn finds_the_users_channels(app: Application) -> laravel::Result<()> {
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let sports = alice.group("Sports", unset).await?;
    let guide = insert(
        "epgs",
        Values::new()
            .set("name", "Guide")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id),
    )
    .await?;
    let listing = insert(
        "epg_channels",
        Values::new()
            .set("name", "News guide")
            .set("channel_id", "news.example")
            .set("epg_id", guide)
            .set("user_id", alice.id),
    )
    .await?;
    let news = alice
        .channel("News", |channel| {
            channel
                .set("title_custom", "World News")
                .set("url_custom", format!("{PROVIDER}/world.ts"))
                .set("enabled", true)
                .set("channel", 7)
                .set("group_id", sports)
                .set("group", "Sports")
                .set("epg_channel_id", listing)
        })
        .await?;
    let backup = alice.channel("Backup", unset).await?;
    alice
        .channel("Film", |channel| channel.set("is_vod", true).set("enabled", true))
        .await?;
    alice
        .channel("Clone", |channel| channel.set("is_aio_failover_clone", true))
        .await?;
    let theirs = bob.channel("Bob's news", unset).await?;
    failover(&alice, news, backup).await?;

    let all = alice.get(&app, "/channel/get").await;
    all.assert_ok().assert_json_path(
        "meta",
        json!({ "total": 3, "limit": 50, "offset": 0, "sort": "id", "order": "ASC" }),
    );
    assert_eq!(titles(&all), ["World News", "Backup", "Film"]);
    for (query, expected) in [
        ("sort=title&order=desc", vec!["World News", "Film", "Backup"]),
        ("limit=1&offset=1", vec!["Backup"]),
        ("enabled=true&is_vod=0", vec!["World News"]),
        ("search=World", vec!["World News"]),
        // The search compares case, as it does in Postgres for the panel's
        ("search=world", vec![]),
    ] {
        let found = alice.get(&app, &format!("/channel/get?{query}")).await;
        found.assert_ok();
        assert_eq!(titles(&found), expected, "{query}");
    }
    let filtered = alice
        .get(
            &app,
            &format!("/channel/get?playlist_uuid={}&group_id={sports}", alice.uuid),
        )
        .await;
    filtered
        .assert_json_path("meta.total", 1)
        .assert_json_path(
            "meta.filters",
            json!({ "playlist_uuid": alice.uuid, "group_id": sports }),
        )
        .assert_json_path("data.0.group", json!({ "id": sports, "name": "Sports" }))
        .assert_json_path("data.0.playlist.uuid", &alice.uuid);
    // Another user's playlist finds none of theirs
    alice
        .get(&app, &format!("/channel/get?playlist_uuid={}", bob.uuid))
        .await
        .assert_ok()
        .assert_json_path("meta.total", 0);
    alice
        .get(&app, "/channel/get?limit=0&sort=url")
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": {
            "limit": ["The limit field must be at least 1."],
            "sort": ["The selected sort is invalid."],
        } }));

    alice
        .get(&app, &format!("/channel/{news}"))
        .await
        .assert_ok()
        .assert_json(json!({
            "success": true,
            "data": {
                "id": news,
                "title": "World News",
                "title_original": "News",
                "url": format!("{PROVIDER}/world.ts"),
                "url_original": format!("{PROVIDER}/News.ts"),
                "enabled": true,
                "channel_number": 7,
                "epg": { "channel_id": listing, "epg_id": "news.example", "name": "News guide" },
                "group": { "id": sports, "name": "Sports" },
                "playlist": { "uuid": alice.uuid },
                "failovers": [{ "id": backup, "title": "Backup", "priority": 0 }],
            },
        }));
    alice
        .get(&app, &format!("/channel/{theirs}"))
        .await
        .assert_status(403)
        .assert_json_path("message", "You do not have permission to access this channel");
    alice.get(&app, "/channel/999999").await.assert_not_found();
    Ok(())
}

async fn failover(owner: &Owner, channel: i64, to: i64) -> laravel::Result<i64> {
    insert(
        "channel_failovers",
        Values::new()
            .set("user_id", owner.id)
            .set("channel_id", channel)
            .set("channel_failover_id", to)
            .set("sort", 0),
    )
    .await
}

#[laravel::test]
async fn refuses_invalid_channel_writes_as_laravel_does(app: Application) -> laravel::Result<()> {
    let alice = Owner::new("alice").await?;
    let one = alice.channel("One", unset).await?;

    alice
        .patch(
            &app,
            &format!("/channel/{one}"),
            json!({ "enabled": "maybe", "channel_minor": 0, "url": "not a url" }),
        )
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "The url field must be a valid URL. (and 2 more errors)",
            "errors": {
                "url": ["The url field must be a valid URL."],
                "enabled": ["The enabled field must be true or false."],
                "channel_minor": ["The channel minor field must be at least 1."],
            },
        }));

    alice
        .post(
            &app,
            "/channel/toggle",
            json!({ "ids": [one, 999_999], "enabled": true }),
        )
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "ids.1": ["The selected ids.1 is invalid."] } }));

    // A form body, its text kept as sent and its numbers and booleans read from text
    app.patch(format!("/channel/{one}"))
        .token(&alice.token)
        .form([("title", " Padded "), ("enabled", "0"), ("channel_number", "7")])
        .await
        .assert_ok();
    let (title, enabled, number): (Option<String>, bool, Option<i32>) = db::table("channels")
        .select(["title_custom", "enabled", "channel"])
        .filter(col("id").eq(one))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(title.as_deref(), Some(" Padded "));
    assert!(!enabled);
    assert_eq!(number, Some(7));
    Ok(())
}

#[laravel::test]
async fn writes_the_users_channels(app: Application) -> laravel::Result<()> {
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let sports = alice.group("Sports", unset).await?;
    let bobs_group = bob.group("Bob's", unset).await?;
    let news = alice.channel("News", unset).await?;
    let film = alice.channel("Film", |channel| channel.set("is_vod", true)).await?;
    let theirs = bob.channel("Theirs", unset).await?;

    let path = format!("/channel/{news}");
    alice
        .patch(
            &app,
            &path,
            json!({
                "title": "World News",
                "group_id": sports,
                "channel_number": 7,
                "channel_minor": 2,
                "sort_order": 2.5,
                "use_epg_logo": true,
                "tvg_shift": "-1",
            }),
        )
        .await
        .assert_ok()
        .assert_json(json!({
            "success": true,
            "message": "Channel updated successfully",
            "data": {
                "id": news,
                "title": "World News",
                "name": "News",
                "channel_number": 7,
                "channel_minor": 2,
                "sort_order": "2.5000",
                "group": "Sports",
                "group_id": sports,
                "logo_type": "epg",
                "use_epg_logo": true,
                "tvg_shift": "-1",
            },
        }));
    // A new number replaces the whole number; a cleared title is the provider's again
    alice
        .patch(&app, &path, json!({ "channel_number": 8, "title": null }))
        .await
        .assert_ok()
        .assert_json_path("data.channel_minor", Value::Null)
        .assert_json_path("data.title", "News");
    type Stored = (Option<String>, Option<i32>, Option<i16>, Option<Decimal>, String);
    let stored: Option<Stored> = db::table("channels")
        .select(["title_custom", "channel", "channel_minor", "sort", "logo_type"])
        .filter(col("id").eq(news))
        .first()
        .await?;
    assert_eq!(stored, Some((None, Some(8), None, "2.5000".parse().ok(), "epg".into())));
    assert_eq!(group_of(news).await?, Some((Some(sports), Some("Sports".into()))));

    // Neither another user's channel, nor their group for one of one's own
    bob.patch(&app, &path, json!({ "enabled": true }))
        .await
        .assert_status(403)
        .assert_json_path("message", "You do not have permission to update this channel");
    alice
        .patch(&app, &path, json!({ "group_id": bobs_group }))
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "group_id": ["The selected group id is invalid."] } }));
    alice
        .post(
            &app,
            "/channel/toggle",
            json!({ "ids": [news, theirs], "enabled": true }),
        )
        .await
        .assert_status(422);
    assert_eq!(enabled(news).await?, Some(false));

    alice
        .post(&app, "/channel/toggle", json!({ "ids": [news], "enabled": true }))
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({ "updated_count": 1, "enabled": true, "channel_ids": [news] }),
        );
    assert_eq!(enabled(news).await?, Some(true));

    // By filter: only the channels it matches, and of them those that change
    let filter = |uuid: &str, extra: Value| {
        let mut body = json!({ "filter": { "playlist_uuid": uuid }, "updates": { "enabled": true, "group": "All" } });
        if let (Some(filter), Some(extra)) = (body["filter"].as_object_mut(), extra.as_object()) {
            filter.extend(extra.clone());
        }
        body
    };
    alice
        .post(
            &app,
            "/channel/bulk-update",
            filter(&alice.uuid, json!({ "is_vod": true })),
        )
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({ "updated_count": 1, "updates_applied": { "enabled": true, "group": "All" } }),
        );
    assert_eq!(group_of(film).await?, Some((None, Some("All".into()))));
    alice
        .post(
            &app,
            "/channel/bulk-update",
            filter(&alice.uuid, json!({ "is_vod": true })),
        )
        .await
        .assert_json_path("data.updated_count", 0);
    alice
        .post(&app, "/channel/bulk-update", filter(&bob.uuid, json!({})))
        .await
        .assert_ok()
        .assert_json_path("data.updated_count", 0);
    assert_eq!(enabled(theirs).await?, Some(false));
    for (body, message) in [
        (
            json!({ "updates": { "enabled": true } }),
            "Either ids or filter must be provided",
        ),
        (
            json!({ "ids": [news], "updates": { "other": 1 } }),
            "No valid updates were provided",
        ),
    ] {
        alice
            .post(&app, "/channel/bulk-update", body)
            .await
            .assert_status(422)
            .assert_json_path("message", message);
    }
    Ok(())
}

#[laravel::test]
async fn sets_the_users_failovers(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*/streams/by-metadata*", json!({ "matching_streams": [] }));
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let on = |channel: Values| channel.set("enabled", true);
    let first = alice.channel("First", on).await?;
    let second = alice.channel("Second", on).await?;
    let third = alice.channel("Third", unset).await?;
    let theirs = bob.channel("Theirs", unset).await?;

    let path = format!("/channel/{first}/failovers");
    alice
        .post(
            &app,
            &path,
            json!({
                "failover_channel_ids": [third, second],
                "deactivate_failover_channels": true,
                "metadata": { "source": "script" },
            }),
        )
        .await
        .assert_ok()
        .assert_json_path("message", format!("2 failover(s) set for channel {first}"))
        .assert_json_path(
            "data",
            json!({
                "channel_id": first,
                "failovers": [
                    { "id": third, "title": "Third", "priority": 0 },
                    { "id": second, "title": "Second", "priority": 1 },
                ],
                "deactivated_count": 1,
            }),
        );
    assert_eq!(enabled(second).await?, Some(false));
    assert_eq!(enabled(first).await?, Some(true));
    let metadata: Vec<Option<Value>> = db::table("channel_failovers").pluck("metadata").await?;
    assert_eq!(metadata, vec![Some(json!({ "source": "script" })); 2]);

    alice
        .post(&app, &path, json!({ "failover_channel_ids": [first] }))
        .await
        .assert_status(422)
        .assert_json_path("message", "A channel cannot be its own failover");
    alice
        .post(&app, &path, json!({ "failover_channel_ids": [theirs] }))
        .await
        .assert_status(422);
    bob.post(&app, &path, json!({ "failover_channel_ids": [theirs] }))
        .await
        .assert_not_found();
    bob.delete(&app, &path, json!({})).await.assert_not_found();

    // In bulk, each channel's failovers replaced
    alice
        .post(
            &app,
            "/channel/bulk-set-failovers",
            json!({ "mappings": [
                { "primary_channel_id": first, "failover_channel_ids": [second] },
                { "primary_channel_id": second, "failover_channel_ids": [third] },
            ] }),
        )
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({ "mappings_applied": 2, "total_failovers_created": 2, "deactivated_count": 0 }),
        );
    alice
        .post(
            &app,
            "/channel/bulk-set-failovers",
            json!({ "mappings": [{ "primary_channel_id": theirs, "failover_channel_ids": [first] }] }),
        )
        .await
        .assert_status(422);
    alice
        .delete(&app, &path, json!({}))
        .await
        .assert_ok()
        .assert_json_path("data", json!({ "channel_id": first, "removed_count": 1 }));
    assert_eq!(db::table("channel_failovers").count().await?, 1);

    // Nothing plays the channel, so there is no stream to switch
    alice
        .post(&app, "/channel/trigger-failover", json!({ "channel_id": first }))
        .await
        .assert_ok()
        .assert_exact_json(json!({ "success": true, "triggered_count": 0, "stream_ids": [] }));
    http.assert_sent_count(1);
    drop(http);
    let http = client::fake()
        .with(
            "*/streams/by-metadata*",
            json!({ "matching_streams": [
                { "stream_id": "ours", "metadata": { "type": "channel", "id": first } },
                { "stream_id": "other", "metadata": { "type": "channel", "id": theirs } },
            ] }),
        )
        .with("*/streams/ours/failover", json!({}));
    alice
        .post(&app, "/channel/trigger-failover", json!({ "channel_id": first }))
        .await
        .assert_ok()
        .assert_exact_json(json!({ "success": true, "triggered_count": 1, "stream_ids": ["ours"] }));
    http.assert_sent_count(2);
    alice
        .post(&app, "/channel/trigger-failover", json!({ "channel_id": theirs }))
        .await
        .assert_not_found();
    http.assert_sent_count(2);
    drop(http);
    let _http = client::fake().with("*", client::response().status(503));
    alice
        .post(&app, "/channel/trigger-failover", json!({ "channel_id": first }))
        .await
        .assert_status(502)
        .assert_json_path("success", false);
    Ok(())
}

#[laravel::test]
async fn checks_the_users_streams(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("*/Up.ts", client::response().status(200))
        .with("*/Down.ts", client::response().status(404));
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let up = alice.channel("Up", unset).await?;
    let down = alice.channel("Down", unset).await?;
    // Checked for its owner alone, and nothing private is probed
    let local = alice
        .channel("Local", |channel| {
            channel.set("url", "http://127.0.0.1:6379/").set("stream_id", "tuner-1")
        })
        .await?;

    let checked = alice
        .post(
            &app,
            "/channel/check-availability",
            json!({ "channel_ids": [up, down, local] }),
        )
        .await;
    checked
        .assert_ok()
        .assert_json_path("data.total_checked", 3)
        .assert_json_path("data.online", 1)
        .assert_json_path("data.offline", 2);
    bob.post(&app, "/channel/check-availability", json!({ "channel_ids": [up] }))
        .await
        .assert_status(422);
    for route in ["availability", "health"] {
        bob.get(&app, &format!("/channel/{up}/{route}"))
            .await
            .assert_status(403);
        alice
            .get(&app, &format!("/channel/999999/{route}"))
            .await
            .assert_not_found();
    }

    alice
        .get(&app, &format!("/channel/{local}/health"))
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({
                "channel_id": local,
                "title": "Local",
                "name": "Local",
                "url": "http://127.0.0.1:6379/",
                "stream_stats": [],
            }),
        );
    let search = format!("/channel/playlist/{}/health/tuner", alice.uuid);
    alice
        .get(&app, &search)
        .await
        .assert_ok()
        .assert_json_path(
            "meta",
            json!({ "total": 1, "search": "tuner", "playlist_uuid": alice.uuid }),
        )
        .assert_json_path("data.0.channel_id", local);
    bob.get(&app, &search).await.assert_status(403);
    alice
        .get(
            &app,
            &format!("/channel/playlist/{}/health/tuner", laravel::str::uuid()),
        )
        .await
        .assert_not_found();

    let stability = format!("/channel/{local}/stability-test");
    alice
        .post(&app, &stability, json!({ "duration": 1, "checks": 1 }))
        .await
        .assert_ok()
        .assert_json_path("data.live", false)
        .assert_json_path("data.reason", "connection_failed");
    alice
        .post(&app, &stability, json!({ "duration": 60 }))
        .await
        .assert_status(422);
    bob.post(&app, &stability, json!({})).await.assert_status(403);
    Ok(())
}

#[laravel::test]
async fn writes_the_users_groups(app: Application) -> laravel::Result<()> {
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let sports = alice
        .group("Sports", |group| group.set("type", "live").set("sort_order", 2))
        .await?;
    let theirs = bob.group("Theirs", |group| group.set("type", "live")).await?;
    let match_day = alice
        .channel("Match", |channel| {
            channel
                .set("group_id", sports)
                .set("group", "Sports")
                .set("enabled", true)
        })
        .await?;

    let created = alice
        .post(&app, "/group", json!({ "name": "Kids", "playlist_uuid": alice.uuid }))
        .await;
    created.assert_status(201).assert_json(json!({
        "success": true,
        "message": "Group created successfully",
        "data": {
            "name": "Kids",
            "sort_order": 9999,
            "type": "live",
            "enabled": true,
            "custom": true,
            "total_channels": 0,
            "playlist": { "id": alice.playlist, "uuid": alice.uuid },
        },
    }));
    let kids = created.json()["data"]["id"].as_i64().or_abort(404)?;
    let films = alice
        .post(
            &app,
            "/group",
            json!({ "name": "Films", "playlist_id": alice.playlist, "type": "vod", "sort_order": 1 }),
        )
        .await;
    films.assert_status(201).assert_json_path("data.sort_order", 1);
    let films = films.json()["data"]["id"].as_i64().or_abort(404)?;
    // Another user's playlist, by its UUID or id, and none at all
    alice
        .post(&app, "/group", json!({ "name": "Kids", "playlist_uuid": bob.uuid }))
        .await
        .assert_status(422)
        .assert_json_path("message", "Playlist not found or you do not have permission to use it");
    alice
        .post(&app, "/group", json!({ "name": "Kids", "playlist_id": bob.playlist }))
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "playlist_id": ["The selected playlist id is invalid."] } }));
    alice
        .post(&app, "/group", json!({ "name": "Kids" }))
        .await
        .assert_status(422);

    let listed = alice.get(&app, "/group/get").await;
    listed.assert_ok().assert_json_path("meta.total", 3).assert_json_path(
        "data.1",
        json!({
            "id": sports,
            "name": "Sports",
            "sort_order": "2.0000",
            "type": "live",
            "total_channels": 1,
            "enabled_channels": 1,
            "playlist": { "id": alice.playlist, "name": "alice's", "uuid": alice.uuid },
        }),
    );
    alice
        .get(&app, "/group/get?with_channels=0")
        .await
        .assert_json_missing_path("data.0.total_channels");
    let path = format!("/group/{sports}");
    alice
        .get(&app, &path)
        .await
        .assert_ok()
        .assert_json(json!({ "data": { "id": sports, "live_channels": 1, "vod_channels": 0 } }));
    alice.get(&app, &format!("/group/{theirs}")).await.assert_status(403);
    alice.get(&app, "/group/999999").await.assert_not_found();

    alice
        .patch(&app, &path, json!({ "name": "Live Sports", "enabled": true }))
        .await
        .assert_ok()
        .assert_json(json!({ "data": { "name": "Live Sports", "enabled": true } }));
    // Cleared, it's named as the provider names it
    alice
        .patch(&app, &path, json!({ "name": null }))
        .await
        .assert_json_path("data.name", "Sports");
    alice
        .patch(&app, &path, json!({ "type": "vod" }))
        .await
        .assert_status(422)
        .assert_json_path(
            "message",
            "Cannot change group type while it contains channels of the opposite type",
        );
    bob.patch(&app, &path, json!({ "name": "Mine" }))
        .await
        .assert_not_found();

    // Its channels move to a group like it
    let merged = alice
        .group("Merged", |group| group.set("type", "live").set("is_merged", true))
        .await?;
    let moves = format!("{path}/move-channels");
    for (target, message) in [
        (sports, "Target group must be different from the source group"),
        (films, "Target group must be the same type as the source group"),
        (merged, "Target group cannot be a merged group"),
    ] {
        alice
            .post(&app, &moves, json!({ "target_group_id": target }))
            .await
            .assert_status(422)
            .assert_json_path("message", message);
    }
    alice
        .post(&app, &moves, json!({ "target_group_id": theirs }))
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "target_group_id": ["The selected target group id is invalid."] } }));
    alice
        .post(&app, &moves, json!({ "target_group_id": kids }))
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({ "source_group_id": sports, "target_group_id": kids, "moved_channels": 1 }),
        );
    assert_eq!(group_of(match_day).await?, Some((Some(kids), Some("Kids".into()))));

    // Only a custom group is deleted, and its channels never unasked
    alice
        .delete(&app, &path, json!({}))
        .await
        .assert_status(403)
        .assert_json_path("message", "Only custom groups can be deleted through the API");
    let kids = format!("/group/{kids}");
    bob.delete(&app, &kids, json!({ "force": true }))
        .await
        .assert_not_found();
    alice
        .delete(&app, &kids, json!({}))
        .await
        .assert_status(409)
        .assert_json_path("data.channels_in_group", 1);
    alice
        .delete(&app, &kids, json!({ "target_group_id": sports }))
        .await
        .assert_ok()
        .assert_json(json!({ "data": { "name": "Kids", "moved_channels": 1, "orphaned_channels": null } }));
    assert_eq!(group_of(match_day).await?, Some((Some(sports), Some("Sports".into()))));
    let forced = alice.group("Forced", |group| group.set("custom", true)).await?;
    alice.channel("Gone", |channel| channel.set("group_id", forced)).await?;
    alice
        .delete(&app, &format!("/group/{forced}"), json!({ "force": true }))
        .await
        .assert_ok()
        .assert_json_path("data.orphaned_channels", 1);
    assert_eq!(db::table("channels").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn a_deleted_group_leaves_its_playlists_auto_sync_rules(app: Application) -> laravel::Result<()> {
    let alice = Owner::new("alice").await?;
    let sports = alice.group("Sports", |group| group.set("custom", true)).await?;
    db::table("playlists")
        .filter(col("id").eq(alice.playlist))
        .update(Values::new().set(
            "auto_sync_to_custom_config",
            json!([{ "type": "live_groups", "groups": [sports, 4242] }]),
        ))
        .await?;

    let path = format!("/group/{sports}");
    alice
        .delete(&app, &path, json!({ "target_group_id": "nope" }))
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "target_group_id": ["The target group id field must be an integer."] } }));

    alice
        .delete(&app, &path, json!({}))
        .await
        .assert_ok()
        .assert_json(json!({ "success": true, "data": { "id": sports } }));
    let config: Option<Value> = db::table("playlists")
        .filter(col("id").eq(alice.playlist))
        .value("auto_sync_to_custom_config")
        .await?;
    assert_eq!(config, Some(json!([{ "type": "live_groups", "groups": [4242] }])));
    Ok(())
}

#[laravel::test]
async fn writes_the_users_custom_playlists(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<AddItemsToCustomPlaylist>()
        .only::<DetachItemsFromCustomPlaylist>();
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let news = alice.channel("News", |channel| channel.set("enabled", true)).await?;
    let film = alice.channel("Film", |channel| channel.set("is_vod", true)).await?;
    let theirs = bob.channel("Theirs", unset).await?;
    let (custom, uuid) = alice.custom_playlist().await?;
    let channels = format!("/custom-playlist/{uuid}/channels");
    let groups = format!("/custom-playlist/{uuid}/groups");

    // Attached by a job, a channel's number at once
    alice
        .post(
            &app,
            &channels,
            json!({ "ids": [news], "group": "Mornings", "channel_number": 4, "channel_minor": 1 }),
        )
        .await
        .assert_status(202)
        .assert_exact_json(json!({
            "success": true,
            "message": "Attach job for 1 channel(s) has been queued",
            "data": {
                "custom_playlist_uuid": uuid,
                "queued_channel_ids": [news],
                "group": "Mornings",
                "channel_number_applied": 4,
                "channel_minor_applied": 1,
            },
        }));
    queue.assert_pushed_where::<AddItemsToCustomPlaylist>(|job| {
        job.request.user_id == alice.id
            && job.request.custom_playlist_id == custom
            && job.request.ids == [news]
            && job.request.data == json!({ "mode": "select", "category": "Mornings" })
    });
    alice
        .post(&app, &channels, json!({ "ids": [news, film], "channel_number": 5 }))
        .await
        .assert_status(422)
        .assert_json_path(
            "message",
            "channel_number can only be set when attaching a single channel",
        );
    alice
        .post(&app, &channels, json!({ "ids": [theirs] }))
        .await
        .assert_status(422);
    queue.assert_pushed_times::<AddItemsToCustomPlaylist>(1);

    // A group is made once, and renamed
    let created = alice.post(&app, &groups, json!({ "name": "Mornings" })).await;
    created
        .assert_status(201)
        .assert_json(json!({ "data": { "name": "Mornings", "order_column": 1 } }));
    let mornings = created.json()["data"]["id"].as_i64().or_abort(404)?;
    alice
        .post(&app, &groups, json!({ "name": "Mornings" }))
        .await
        .assert_json_path("data.id", mornings);
    alice
        .patch(&app, &format!("{groups}/{mornings}"), json!({ "name": "Early" }))
        .await
        .assert_ok()
        .assert_json_path("data", json!({ "id": mornings, "name": "Early", "order_column": 1 }));
    let slug: Option<Value> = db::table("tags").filter(col("id").eq(mornings)).value("slug").await?;
    assert_eq!(slug, Some(json!({ "en": "early" })));
    alice
        .patch(&app, &format!("{groups}/{mornings}"), json!({}))
        .await
        .assert_status(422)
        .assert_json_path("message", "No changes provided");
    alice
        .patch(&app, &format!("{groups}/999999"), json!({ "name": "None" }))
        .await
        .assert_not_found();

    // A channel's place in the playlist, in one group at a time
    let pivot = format!("{channels}/{news}");
    alice
        .patch(&app, &pivot, json!({ "group": "Early", "sort": 1.5 }))
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({ "id": news, "group": "Early", "channel_number": 4, "channel_minor": 1, "sort": 1.5 }),
        );
    alice
        .patch(&app, &pivot, json!({ "group": "Late", "channel_number": 9 }))
        .await
        .assert_ok()
        .assert_json_path(
            "data",
            json!({ "id": news, "group": "Late", "channel_number": 9, "channel_minor": null, "sort": 1.5 }),
        );
    alice.get(&app, &channels).await.assert_ok().assert_exact_json(json!({
        "success": true,
        "data": [{
            "id": news,
            "title": "News",
            "enabled": true,
            "is_vod": false,
            "group": "Late",
            "channel_number": 9,
            "channel_minor": null,
            "sort": "1.5000",
        }],
        "meta": { "current_page": 1, "per_page": 50, "total": 1, "last_page": 1 },
    }));
    alice
        .get(&app, &format!("{channels}?page=2&per_page=1"))
        .await
        .assert_json_count_at("data", 0)
        .assert_json_path("meta.current_page", 2);
    let listed = alice.get(&app, &groups).await;
    listed
        .assert_ok()
        .assert_json_count_at("data", 2)
        .assert_json_path("data.0.name", "Early")
        .assert_json_path("data.1.name", "Late");
    alice
        .patch(&app, &pivot, json!({ "group": null }))
        .await
        .assert_json_path("data.group", Value::Null);
    alice
        .patch(&app, &format!("{channels}/{film}"), json!({ "sort": 1 }))
        .await
        .assert_not_found()
        .assert_json_path("message", "Channel is not attached to this custom playlist");

    alice
        .delete(&app, &channels, json!({ "ids": [news] }))
        .await
        .assert_status(202)
        .assert_json_path(
            "data",
            json!({ "custom_playlist_uuid": uuid, "queued_channel_ids": [news] }),
        );
    queue.assert_pushed_where::<DetachItemsFromCustomPlaylist>(|job| {
        job.request.custom_playlist_id == custom && job.request.ids == [news]
    });

    // It's their owner's, and a provider's playlist isn't one
    let refused = "You do not have permission to manage this custom playlist";
    for response in [
        bob.get(&app, &channels).await,
        bob.get(&app, &groups).await,
        bob.post(&app, &groups, json!({ "name": "Mine" })).await,
        bob.patch(&app, &format!("{groups}/{mornings}"), json!({ "name": "Mine" }))
            .await,
        bob.post(&app, &channels, json!({ "ids": [theirs] })).await,
        bob.patch(&app, &pivot, json!({ "sort": 2 })).await,
        bob.delete(&app, &channels, json!({ "ids": [theirs] })).await,
    ] {
        response.assert_status(403).assert_json_path("message", refused);
    }
    alice
        .get(&app, &format!("/custom-playlist/{}/channels", alice.uuid))
        .await
        .assert_not_found();
    Ok(())
}

/// The proxy's answers: a stream of each user's, and who watches them.
fn proxy(alice: &Owner, channel: i64, bob: &Owner) -> client::HttpFake {
    let stream = |id: &str, playlist: &str, channel: i64| {
        json!({
            "stream_id": id,
            "original_url": format!("{PROVIDER}/News.ts"),
            "current_url": format!("{PROVIDER}/News.ts"),
            "stream_type": "ts",
            "is_active": true,
            "client_count": 1,
            "created_at": "2026-12-02T12:00:00Z",
            "total_bytes_served": 1_500_000,
            "total_segments_served": 0,
            "has_failover": true,
            "error_count": 0,
            "failover_resolver_url": "http://editor:8080/api/m3u-proxy/failover-resolver?token=proxy-token",
            "metadata": { "type": "channel", "id": channel, "playlist_uuid": playlist },
        })
    };
    let viewer = |stream: &str, address: &str| {
        json!({
            "stream_id": stream,
            "ip_address": address,
            "username": "den",
            "created_at": "2026-12-02T12:00:00Z",
            "last_access": "2026-12-02T12:29:55Z",
            "bytes_served": 1536,
        })
    };
    client::fake()
        .with(
            "*/streams",
            json!({ "streams": [stream("ours", &alice.uuid, channel), stream("theirs", &bob.uuid, 0)] }),
        )
        .with(
            "*/clients",
            json!({ "clients": [viewer("ours", "192.0.2.1"), viewer("theirs", "192.0.2.2")] }),
        )
        .with("*/info", json!({ "version": "1.0.0" }))
}

#[laravel::test]
async fn shows_what_streams_on_the_users_playlists(app: Application) -> laravel::Result<()> {
    app.travel_to("2026-12-02T12:30:00Z".parse::<laravel::time::Timestamp>()?);
    let alice = Owner::new("alice").await?;
    let bob = Owner::new("bob").await?;
    let news = alice.channel("News", |channel| channel.set("channel", 7)).await?;
    let http = proxy(&alice, news, &bob);

    alice.get(&app, "/proxy/status").await.assert_ok().assert_json(json!({
        "proxy_enabled": true,
        "active_streams": 1,
        "streams_by_playlist": [{ "playlist_uuid": alice.uuid, "playlist_name": "alice's", "active_count": 1 }],
        "proxy_info": { "version": "1.0.0" },
        "health": "healthy",
    }));
    let streams = alice.get(&app, "/proxy/streams/active").await;
    streams
        .assert_ok()
        .assert_json_count_at("streams", 1)
        .assert_json(json!({
            "streams": [{
                "stream_id": "ours",
                "format": "TS",
                "status": "active",
                "client_count": 1,
                "bandwidth_kbps": 6.67,
                "bytes_transferred": "1.43 MB",
                "uptime": "30 minutes",
                "started_at": "2026-12-02 12:00:00",
                "model": { "type": "channel", "id": news, "channel_number": 7, "title": "News" },
                "clients": [{
                    "ip": "192.0.2.1",
                    "username": "den",
                    "bytes_received": "1.5 KB",
                    "is_active": true,
                }],
                "has_failover": true,
                "using_failover": false,
            }],
            "globalStats": {
                "total_streams": 1,
                "active_streams": 1,
                "total_clients": 1,
                "avg_clients_per_stream": "1.00",
            },
        }));
    // Neither the other user's stream and viewers, nor the proxy's own token
    for hidden in ["theirs", "192.0.2.2", "proxy-token"] {
        assert!(!streams.text().contains(hidden), "{hidden}");
    }

    drop(http);
    let _http = client::fake().with("*", client::response().status(503));
    alice
        .get(&app, "/proxy/status")
        .await
        .assert_ok()
        .assert_json(json!({ "active_streams": 0, "proxy_info": null, "health": "unhealthy" }));
    alice
        .get(&app, "/proxy/streams/active")
        .await
        .assert_status(500)
        .assert_exact_json(json!({ "success": false, "error": "M3U Proxy returned HTTP 503" }));
    Ok(())
}

fn app_without_the_proxy() -> Application {
    app::testing::configure()
        .with_env("M3U_PROXY_INTEGRATION_ENABLED", "false")
        .create()
}

#[laravel::test(app = app_without_the_proxy)]
async fn has_no_proxy_routes_without_the_proxy(app: Application) -> laravel::Result<()> {
    let alice = Owner::new("alice").await?;
    alice.get(&app, "/proxy/status").await.assert_not_found();
    alice.get(&app, "/proxy/streams/active").await.assert_not_found();
    Ok(())
}
