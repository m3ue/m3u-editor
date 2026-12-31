//! The M3U TV app's API (`/api/tv/{username}/{password}/...`): each login reaches only its own
//! playlist's notifications, broadcast channel, push tokens, streams and device logs.

use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// Fixed, for the channel signature below.
const UUID: &str = "0b7e6f5c-3a52-4c0e-9d5b-1f2a3c4d5e6f";

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user's playlist, with two guests: `den` and `attic`.
struct Tv {
    owner: i64,
    playlist: i64,
    den: i64,
    attic: i64,
}

impl Tv {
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
                .set("name", "Den TV")
                .set("uuid", UUID)
                .set("user_id", owner),
        )
        .await?;
        let guest = |username: &'static str| async move {
            let auth = owned_login(owner, username).await?;
            let assigned = Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlist);
            insert("authenticatables", assigned).await?;
            Ok::<i64, laravel::Error>(auth)
        };
        Ok(Self {
            owner,
            playlist,
            den: guest("den").await?,
            attic: guest("attic").await?,
        })
    }

    /// A notification for a guest, or for everyone, `minute` minutes past noon.
    async fn notify(&self, title: &str, auth: Option<i64>, minute: u32, values: Values) -> laravel::Result<String> {
        let id = laravel::str::uuid().to_string();
        let notification = values
            .set("id", id.as_str())
            .set("notifiable_type", "playlist")
            .set("notifiable_id", self.playlist)
            .set("playlist_auth_id", auth)
            .set("title", title)
            .set("created_at", format!("2026-12-02 12:{minute:02}:00"));
        db::table("tv_notifications").insert(notification).await?;
        Ok(id)
    }
}

/// A guest's login, not assigned to a playlist yet.
async fn owned_login(owner: i64, username: &str) -> laravel::Result<i64> {
    let login = Values::new()
        .set("name", username)
        .set("username", username)
        .set("password", "secret")
        .set("user_id", owner);
    insert("playlist_auths", login).await
}

/// A login's path: the owner's by the playlist's UUID, a guest's by its password.
fn path(login: &str, action: &str) -> String {
    let password = if login == "owner" { UUID } else { "secret" };
    format!("/api/tv/{login}/{password}/{action}")
}

async fn titles(app: &Application, login: &str, query: &str) -> Vec<String> {
    let response = app.get(path(login, &format!("notifications{query}"))).await;
    let notifications = response.assert_ok().json();
    let notifications = notifications["notifications"].as_array().expect("notifications");
    notifications
        .iter()
        .map(|notification| notification["title"].as_str().expect("a title").to_owned())
        .collect()
}

fn answered(response: &TestResponse) -> (u16, Value) {
    (response.status().as_u16(), response.json())
}

#[laravel::test]
async fn a_login_reads_its_own_notifications(app: Application) -> laravel::Result<()> {
    let tv = Tv::new().await?;
    let everyones = tv.notify("Everyone's", None, 1, Values::new()).await?;
    let dens = tv
        .notify("The den's", Some(tv.den), 2, Values::new().set("channel", "sports"))
        .await?;
    let admins = tv
        .notify("The admins'", None, 3, Values::new().set("admin_only", true))
        .await?;
    assert_eq!(titles(&app, "owner", "").await, ["Everyone's"]);
    assert_eq!(titles(&app, "den", "").await, ["The den's", "Everyone's"]);
    assert_eq!(titles(&app, "attic", "").await, ["Everyone's"]);
    assert_eq!(titles(&app, "den", "?channels[]=sports").await, ["The den's"]);
    assert_eq!(titles(&app, "den", "?channels=news").await, [""; 0]);

    // A guest reads everyone's for itself alone, and nobody else's own
    let read = |login: &str, id: &str| {
        let request = app.post(path(login, &format!("notifications/{id}/read")));
        async move { request.header("Accept", "application/json").await.status().as_u16() }
    };
    for (login, id, status) in [
        ("attic", &dens, 404),
        ("owner", &dens, 404),
        ("den", &admins, 404),
        ("den", &everyones, 200),
        ("den", &everyones, 200),
        ("den", &dens, 200),
    ] {
        assert_eq!(read(login, id).await, status, "{login}");
    }
    assert_eq!(titles(&app, "den", "").await, [""; 0]);
    assert_eq!(titles(&app, "attic", "").await, ["Everyone's"]);
    assert_eq!(read("owner", &everyones).await, 200);
    assert_eq!(titles(&app, "owner", "").await, [""; 0]);
    assert_eq!(titles(&app, "attic", "").await, ["Everyone's"]);

    let answer = app.get(path("den", "notifications")).await.json();
    assert_eq!(
        (&answer["is_admin"], &answer["device_revoked"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(
        answer["reverb"]["channel"],
        format!("private-tv.playlist.{UUID}.{}", tv.den)
    );
    db::table("users")
        .filter(col("id").eq(tv.owner))
        .update(Values::new().set("is_admin", true))
        .await?;
    assert_eq!(titles(&app, "owner", "").await, ["The admins'"]);
    let answer = app.get(path("owner", "notifications")).await.json();
    assert_eq!(answer["is_admin"], true);
    assert_eq!(answer["reverb"]["channel"], format!("private-tv.playlist-admin.{UUID}"));
    Ok(())
}

fn app_with_reverb() -> Application {
    app::testing::configure()
        .with_env("REVERB_APP_SECRET", "reverb-secret")
        .create()
}

#[laravel::test(app = app_with_reverb)]
async fn a_login_joins_its_own_channel_alone(app: Application) -> laravel::Result<()> {
    let tv = Tv::new().await?;
    let den = format!("private-tv.playlist.{UUID}.{}", tv.den);
    let owners = format!("private-tv.playlist.{UUID}");
    let join = |login: &str, channel: &str| {
        let request = app.post(path(login, "broadcasting/auth"));
        let body = json!({"socket_id": "123.456", "channel_name": channel});
        async move { answered(&request.header("Accept", "application/json").json(body).await) }
    };
    let answer = app.get(path("owner", "notifications")).await.json();
    let key = answer["reverb"]["app_key"].as_str().expect("the app key");
    // Reverb's own: HMAC-SHA256 of `{socket_id}:{channel}`
    let signature = "b31c200fa069652806178b5ab37157368a532f6393be8c2f0785db8bb78f0f05";
    assert_eq!(
        join("owner", &owners).await,
        (200, json!({"auth": format!("{key}:{signature}")}))
    );
    assert_eq!(join("den", &den).await.0, 200);
    for (login, channel) in [
        ("attic", den.as_str()),
        ("den", owners.as_str()),
        ("owner", &format!("private-tv.playlist-admin.{UUID}")),
    ] {
        assert_eq!(join(login, channel).await.0, 403, "{login}");
    }

    // Nothing answers a login that isn't one
    let wrong = |action: &str| format!("/api/tv/den/wrong/{action}");
    for request in [
        app.get(wrong("notifications")),
        app.post(wrong("notifications/1/read")),
        app.post(wrong("broadcasting/auth")),
        app.post(wrong("push/subscribe")),
        app.delete(wrong("push/unsubscribe")),
        app.post(wrong("player-stream/stop")),
        app.post(wrong("logs")),
    ] {
        request.await.assert_status(401);
    }
    Ok(())
}

#[laravel::test]
async fn a_push_token_is_its_logins(app: Application) -> laravel::Result<()> {
    let tv = Tv::new().await?;
    let registered = || {
        db::table("push_device_tokens")
            .select(["token", "playlist_auth_id", "device_name"])
            .order_by(col("id").asc())
            .get::<(String, Option<i64>, Option<String>)>()
    };
    let subscribe = |login: &str, body: Value| {
        let request = app.post(path(login, "push/subscribe"));
        async move {
            request
                .header("Accept", "application/json")
                .json(body)
                .await
                .status()
                .as_u16()
        }
    };
    let unsubscribe = |login: &str, token: &str| {
        let request = app
            .delete(path(login, "push/unsubscribe"))
            .json(json!({"token": token}));
        async move { request.await.status().as_u16() }
    };
    let phone = json!({"token": "phone", "platform": "ios", "device_name": "Phone"});
    assert_eq!(subscribe("den", phone).await, 200);
    assert_eq!(
        subscribe("owner", json!({"token": "tablet", "platform": "android"})).await,
        200
    );
    assert_eq!(
        subscribe("den", json!({"token": "watch", "platform": "tizen"})).await,
        422
    );
    assert_eq!(subscribe("den", json!({"platform": "ios"})).await, 422);
    let phones = ("phone".to_owned(), Some(tv.den), Some("Phone".to_owned()));
    let tablets = ("tablet".to_owned(), None, None);
    assert_eq!(registered().await?, [phones, tablets.clone()]);

    // Signed in to another login, the device moves with its token, keeping its name
    let moved = json!({"token": "phone", "platform": "ios"});
    assert_eq!(subscribe("attic", moved).await, 200);
    let phones = ("phone".to_owned(), Some(tv.attic), Some("Phone".to_owned()));
    for (login, token) in [("den", "phone"), ("den", "tablet"), ("owner", "phone")] {
        assert_eq!(unsubscribe(login, token).await, 200);
        assert_eq!(registered().await?, [phones.clone(), tablets.clone()]);
    }
    assert_eq!(unsubscribe("attic", "phone").await, 200);
    assert_eq!(unsubscribe("owner", "tablet").await, 200);
    assert_eq!(registered().await?, []);
    Ok(())
}

#[laravel::test]
async fn a_tv_stops_only_its_playlists_streams(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", json!({"deleted_count": 1}));
    let tv = Tv::new().await?;
    let elsewhere = insert(
        "playlists",
        Values::new()
            .set("name", "Elsewhere")
            .set("uuid", laravel::str::uuid())
            .set("user_id", tv.owner),
    )
    .await?;
    let item = |playlist: i64| {
        Values::new()
            .set("user_id", tv.owner)
            .set("playlist_id", playlist)
            .set("title", "News")
            .set("import_batch_no", "batch")
    };
    let (mine, theirs) = (
        insert("channels", item(tv.playlist).set("name", "News")).await?,
        insert("channels", item(elsewhere).set("name", "News")).await?,
    );
    let named = |name: &str| {
        Values::new()
            .set("name", name)
            .set("user_id", tv.owner)
            .set("playlist_id", tv.playlist)
            .set("import_batch_no", "batch")
    };
    let series = insert("series", named("Show")).await?;
    let season = insert("seasons", named("One").set("series_id", series)).await?;
    let episode = item(tv.playlist).set("series_id", series).set("season_id", season);
    let episode = insert("episodes", episode).await?;
    let stop = |body: Value| {
        let request = app.post(path("den", "player-stream/stop"));
        async move {
            request
                .header("Accept", "application/json")
                .json(body)
                .await
                .status()
                .as_u16()
        }
    };
    for (body, status) in [
        (json!({"type": "live", "stream_id": mine}), 422),
        (json!({"type": "live", "stream_id": mine, "client_id": "a b"}), 422),
        (json!({"type": "radio", "stream_id": mine, "client_id": "tv-1"}), 422),
        (json!({"type": "series", "stream_id": mine, "client_id": "tv-1"}), 422),
        (json!({"type": "live", "stream_id": theirs, "client_id": "tv-1"}), 204),
        (
            json!({"type": "series", "episode_id": episode + 1, "client_id": "tv-1"}),
            204,
        ),
    ] {
        assert_eq!(stop(body.clone()).await, status, "{body}");
    }
    http.assert_nothing_sent();
    assert_eq!(
        stop(json!({"type": "live", "stream_id": mine, "client_id": "tv-1"})).await,
        204
    );
    assert_eq!(
        stop(json!({"type": "series", "episode_id": episode, "client_id": "tv-1"})).await,
        204
    );
    let sent: Vec<String> = http.sent().iter().map(|request| request.url().to_string()).collect();
    assert_eq!(sent.len(), 2);
    for (url, item) in sent.iter().zip([
        format!("field=requested_channel_id&value={mine}"),
        format!("field=requested_episode_id&value={episode}"),
    ]) {
        assert!(
            url.ends_with(&format!("/streams/by-metadata?{item}&force=false&client_id=tv-1")),
            "{url}"
        );
    }
    Ok(())
}

/// An alias and a custom playlist stop the episodes of the series they serve, and no others.
#[laravel::test]
async fn an_alias_and_a_custom_playlist_stop_their_episodes(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*/streams/by-metadata*", json!({"deleted_count": 1}));
    let tv = Tv::new().await?;
    let named = |name: &str| {
        Values::new()
            .set("name", name)
            .set("user_id", tv.owner)
            .set("playlist_id", tv.playlist)
            .set("import_batch_no", "batch")
    };
    let mut episodes = Vec::new();
    for name in ["Kids", "Horror"] {
        let category = Values::new()
            .set("name", name)
            .set("name_internal", name)
            .set("user_id", tv.owner)
            .set("playlist_id", tv.playlist);
        let category = insert("categories", category).await?;
        let series = named(name)
            .set("category_id", category)
            .set("source_category_id", category);
        let series = insert("series", series).await?;
        let season = insert("seasons", named("One").set("series_id", series)).await?;
        let episode = Values::new()
            .set("title", "Pilot")
            .set("user_id", tv.owner)
            .set("playlist_id", tv.playlist)
            .set("import_batch_no", "batch")
            .set("series_id", series)
            .set("season_id", season);
        episodes.push((series, insert("episodes", episode).await?));
    }
    let [(kids, served), (_, hidden)] = episodes[..] else {
        unreachable!("two series")
    };

    let owned = |name: &str| {
        Values::new()
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", tv.owner)
    };
    let alias = owned("Alias")
        .set("playlist_id", tv.playlist)
        .set("username", "alias")
        .set("password", "secret")
        .set("group_filter", json!({"selected_categories": ["Kids"]}));
    insert("playlist_aliases", alias).await?;
    let custom = insert("custom_playlists", owned("Custom")).await?;
    let serves = Values::new().set("custom_playlist_id", custom).set("series_id", kids);
    db::table("series_custom_playlist").insert(serves).await?;
    let guest = owned_login(tv.owner, "custom").await?;
    let assigned = Values::new()
        .set("playlist_auth_id", guest)
        .set("authenticatable_type", "custom_playlist")
        .set("authenticatable_id", custom);
    insert("authenticatables", assigned).await?;

    for login in ["alias", "custom"] {
        let stop = |episode: i64| {
            app.post(path(login, "player-stream/stop"))
                .json(json!({"type": "series", "episode_id": episode, "client_id": "tv-1"}))
        };
        let before = http.sent().len();
        stop(hidden).await.assert_status(204);
        assert_eq!(http.sent().len(), before, "{login}");
        stop(served).await.assert_status(204);
        let sent = http.sent();
        assert_eq!(sent.len(), before + 1, "{login}");
        assert!(
            sent[before]
                .url()
                .contains(&format!("field=requested_episode_id&value={served}&")),
            "{login}"
        );
    }
    Ok(())
}

#[laravel::test]
async fn a_device_is_registered_and_sends_its_logs(app: Application) -> laravel::Result<()> {
    let tv = Tv::new().await?;
    let device = "?device_id=tv-1&device_name=Den&platform=androidtv&app_version=1.4.0";
    app.get(path("den", &format!("notifications{device}")))
        .await
        .assert_ok();
    let id: i64 = db::table("tv_devices")
        .filter(col("device_id").eq("tv-1") & col("playlist_auth_id").eq(tv.den) & col("device_name").eq("Den"))
        .value("id")
        .await?
        .or_abort(404)?;
    for number in 0..10 {
        let old = Values::new()
            .set("tv_device_id", id)
            .set("size_bytes", 3)
            .set("content", format!("old{number}"));
        insert("tv_device_logs", old).await?;
    }
    let upload = |query: &str, body: Value| {
        let request = app.post(path("den", &format!("logs{query}")));
        async move { answered(&request.header("Accept", "application/json").json(body).await) }
    };
    let (status, sent) = upload(device, json!({"log": "player: stalled"})).await;
    assert_eq!((status, &sent["ok"]), (200, &json!(true)));
    // Its newest ten
    let logs: Vec<String> = db::table("tv_device_logs")
        .filter(col("tv_device_id").eq(id))
        .order_by(col("id").asc())
        .pluck("content")
        .await?;
    assert_eq!(
        (logs.len(), logs[0].as_str(), logs[9].as_str()),
        (10, "old1", "player: stalled")
    );

    assert_eq!(upload("", json!({"log": "whose?"})).await.0, 422);
    assert_eq!(upload(device, json!({})).await.0, 422);
    assert_eq!(upload(device, json!({"log": "x".repeat(1_048_577)})).await.0, 422);

    // Revoked, it's told so and sends nothing more
    db::table("tv_devices")
        .filter(col("id").eq(id))
        .update(Values::new().set("revoked_at", laravel::now()))
        .await?;
    let answer = app.get(path("den", &format!("notifications{device}"))).await.json();
    assert_eq!(answer["device_revoked"], true);
    assert_eq!(upload(device, json!({"log": "again"})).await.0, 403);
    assert_eq!(
        db::table("tv_device_logs")
            .filter(col("content").eq("again"))
            .count()
            .await?,
        0
    );
    Ok(())
}
