//! The Dispatcharr-compatible API (`/api/accounts`, `/api/channels`, `/api/vod` and
//! `/proxy/ts/stream`): a playlist login traded for tokens, kept only while the login works, and
//! the playlist they list and play.

use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user(name: &str) -> laravel::Result<i64> {
    insert(
        "users",
        Values::new()
            .set("name", name)
            .set("email", format!("{name}@example.com"))
            .set("password", "unused")
            .set("permissions", json!(["use_proxy"])),
    )
    .await
}

async fn playlist(owner: i64, table: &str, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        table,
        values
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", owner),
    )
    .await
}

/// A login (`den` and `secret`) for a playlist.
async fn login(owner: i64, morph: &str, playlist: i64, username: &str) -> laravel::Result<i64> {
    let auth = insert(
        "playlist_auths",
        Values::new()
            .set("name", username)
            .set("username", username)
            .set("password", "secret")
            .set("enabled", true)
            .set("user_id", owner),
    )
    .await?;
    insert(
        "authenticatables",
        Values::new()
            .set("playlist_auth_id", auth)
            .set("authenticatable_type", morph)
            .set("authenticatable_id", playlist),
    )
    .await?;
    Ok(auth)
}

async fn channel(owner: i64, playlist: i64, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "channels",
        values
            .set("name", name)
            .set("title", name)
            .set("enabled", true)
            .set("url", format!("http://203.0.113.10/live/u/p/{name}.ts"))
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", owner)
            .set("playlist_id", playlist),
    )
    .await
}

async fn uuid_of(channel: i64) -> laravel::Result<String> {
    db::table("channels")
        .filter(col("id").eq(channel))
        .value("uuid")
        .await?
        .or_abort(404)
}

/// The access and refresh tokens a login is traded for.
async fn tokens(app: &Application, username: &str) -> (String, String) {
    let response = app
        .post("/api/accounts/token/")
        .json(json!({"username": username, "password": "secret"}))
        .await;
    let pair = response.assert_ok().json();
    let token = |key: &str| pair[key].as_str().unwrap_or_default().to_owned();
    (token("access"), token("refresh"))
}

async fn refreshed(app: &Application, refresh: &str) -> (u16, Value) {
    let response = app
        .post("/api/accounts/token/refresh/")
        .json(json!({"refresh": refresh}))
        .await;
    (response.status().as_u16(), response.json())
}

async fn listed(app: &Application, url: &str, token: &str) -> Value {
    let response = app.get(url).header("Authorization", format!("Bearer {token}")).await;
    response.assert_ok().json()
}

#[laravel::test]
async fn a_login_is_traded_for_tokens(app: Application) -> laravel::Result<()> {
    let owner = user("owner").await?;
    let provider = playlist(owner, "playlists", "Provider", Values::new()).await?;
    login(owner, "playlist", provider, "den").await?;

    for (body, status) in [
        (json!({"username": "den", "password": "wrong"}), 401),
        (json!({"username": "den"}), 422),
        (json!({"username": ["den"], "password": "secret"}), 422),
    ] {
        app.post("/api/accounts/token").json(&body).await.assert_status(status);
    }

    let (access, refresh) = tokens(&app, "den").await;
    assert_eq!(listed(&app, "/api/channels/profiles/", &access).await, json!([]));

    // A refresh token only refreshes, and an access token never does
    let refused = |token: &str| {
        app.get("/api/channels/profiles")
            .header("Authorization", format!("Bearer {token}"))
    };
    refused(&refresh)
        .await
        .assert_status(401)
        .assert_json_path("detail", "Given token not valid for any token type.");
    assert_eq!(refreshed(&app, &access).await.0, 401);
    refused("not.a.token").await.assert_status(401);
    app.get("/api/channels/profiles")
        .await
        .assert_status(401)
        .assert_json_path("detail", "Authentication credentials were not provided.");

    let (status, pair) = refreshed(&app, &refresh).await;
    assert_eq!(status, 200, "{pair}");
    listed(
        &app,
        "/api/channels/profiles",
        pair["access"].as_str().unwrap_or_default(),
    )
    .await;
    // Neither token says what the login is
    for token in [&access, &refresh] {
        assert!(!token.contains("secret"));
        let claims = token
            .split('.')
            .nth(1)
            .unwrap_or_default()
            .replace('-', "+")
            .replace('_', "/");
        let claims = String::from_utf8_lossy(&app::support::hash::base64_decode(&claims)).into_owned();
        assert!(claims.contains("playlist_id") && !claims.contains("den"), "{claims}");
    }
    Ok(())
}

/// A client holding a refresh token would otherwise renew it forever, whatever became of the
/// login it was given for.
#[laravel::test]
async fn a_refresh_token_stops_working_with_its_login(app: Application) -> laravel::Result<()> {
    let owner = user("owner").await?;
    let provider = playlist(owner, "playlists", "Provider", Values::new()).await?;
    let auth = login(owner, "playlist", provider, "den").await?;
    let (_, refresh) = tokens(&app, "den").await;
    let change = async |values: Values| {
        db::table("playlist_auths")
            .filter(col("id").eq(auth))
            .update(values)
            .await
    };

    let past = "2020-01-01 00:00:00";
    for (broken, restored) in [
        (Values::new().set("enabled", false), Values::new().set("enabled", true)),
        (
            Values::new().set("password", "changed"),
            Values::new().set("password", "secret"),
        ),
        (
            Values::new().set("expires_at", past),
            Values::new().set("expires_at", None::<String>),
        ),
    ] {
        change(broken).await?;
        let (status, body) = refreshed(&app, &refresh).await;
        assert_eq!((status, &body["detail"]), (401, &json!("Token is invalid or expired")));
        change(restored).await?;
        assert_eq!(refreshed(&app, &refresh).await.0, 200);
    }

    // It follows the login to another playlist
    let other = playlist(owner, "playlists", "Other", Values::new()).await?;
    db::table("authenticatables")
        .filter(col("playlist_auth_id").eq(auth))
        .update(Values::new().set("authenticatable_id", other))
        .await?;
    let moved = channel(owner, other, "Moved", Values::new()).await?;
    let (_, pair) = refreshed(&app, &refresh).await;
    let channels = listed(
        &app,
        "/api/channels/channels",
        pair["access"].as_str().unwrap_or_default(),
    )
    .await;
    assert_eq!(channels[0]["id"], json!(moved));

    db::table("playlist_auths").filter(col("id").eq(auth)).delete().await?;
    assert_eq!(refreshed(&app, &refresh).await.0, 401);
    Ok(())
}

#[laravel::test]
async fn channels_are_listed_by_number_with_their_groups(app: Application) -> laravel::Result<()> {
    let owner = user("owner").await?;
    let provider = playlist(owner, "playlists", "Provider", Values::new()).await?;
    login(owner, "playlist", provider, "den").await?;
    let group = insert(
        "groups",
        Values::new()
            .set("name", "News")
            .set("user_id", owner)
            .set("playlist_id", provider),
    )
    .await?;
    let second = channel(
        owner,
        provider,
        "Second",
        Values::new()
            .set("channel", 5)
            .set("channel_minor", 1)
            .set("group_id", group)
            .set("source_id", "9001")
            .set("name_custom", "Second HD"),
    )
    .await?;
    let first = channel(owner, provider, "First", Values::new().set("channel", 2)).await?;
    let hidden = channel(owner, provider, "Hidden", Values::new().set("channel", 1)).await?;
    db::table("channels")
        .filter(col("id").eq(hidden))
        .update(Values::new().set("enabled", false))
        .await?;
    let movie = channel(
        owner,
        provider,
        "Movie",
        Values::new().set("is_vod", true).set("source_id", "7001"),
    )
    .await?;
    let stranger = user("stranger").await?;
    let theirs = playlist(stranger, "playlists", "Theirs", Values::new()).await?;
    let their_movie = channel(stranger, theirs, "Theirs", Values::new().set("is_vod", true)).await?;
    let (access, _) = tokens(&app, "den").await;

    let response = app
        .get("/api/channels/channels/?include_streams=true")
        .header("Authorization", format!("Bearer {access}"))
        .await;
    response.assert_ok().assert_header("x-total-count", "2");
    let channels = response.json();
    assert_eq!(channels.as_array().map(Vec::len), Some(2), "{channels}");
    assert_eq!(
        (&channels[0]["id"], &channels[0]["channel_number"]),
        (&json!(first), &json!(2))
    );
    assert_eq!(channels[0]["tvg_id"], json!(first.to_string()));
    assert_eq!(channels[0]["streams"][0]["stream_id"], json!(first));
    assert_eq!(
        (&channels[1]["id"], &channels[1]["channel_number"]),
        (&json!(second), &json!(5.1))
    );
    assert_eq!(
        (&channels[1]["name"], &channels[1]["tvg_id"]),
        (&json!("Second HD"), &json!("9001"))
    );
    assert_eq!(channels[1]["streams"][0]["stream_id"], json!(9001));
    assert!(!channels.to_string().contains("203.0.113.10"), "{channels}");

    let page = app
        .get("/api/channels/channels?limit=1&offset=1")
        .header("Authorization", format!("Bearer {access}"))
        .await;
    page.assert_header("x-total-count", "2")
        .assert_json_count(1)
        .assert_json_path("0.id", second);

    assert_eq!(
        listed(&app, "/api/channels/profiles/", &access).await,
        json!([{"id": group, "name": "News", "channels": [second]}])
    );

    // A movie by its own id or its provider's, only the playlist's
    let uuid = uuid_of(movie).await?;
    for id in [movie, 7001] {
        assert_eq!(
            listed(&app, &format!("/api/vod/movies/{id}/"), &access).await,
            json!({"id": movie, "uuid": uuid})
        );
        assert_eq!(
            listed(&app, &format!("/api/vod/movies/{id}/providers/"), &access).await,
            json!([{"id": movie, "stream_id": 7001, "name": "Movie"}])
        );
    }
    for id in [their_movie, first] {
        app.get(format!("/api/vod/movies/{id}"))
            .header("Authorization", format!("Bearer {access}"))
            .await
            .assert_status(404)
            .assert_json_path("detail", "Movie not found");
        assert_eq!(
            listed(&app, &format!("/api/vod/movies/{id}/providers"), &access).await,
            json!([])
        );
    }
    Ok(())
}

/// A token names the playlist a channel plays through, but only one that serves the channel:
/// through another, the channel would play with that playlist's proxy, headers and limits.
#[laravel::test]
async fn a_token_streams_through_its_playlist_only_what_it_serves(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*/streams*", json!({"stream_id": "stream-1"}));
    let owner = user("owner").await?;
    let provider = playlist(owner, "playlists", "Provider", Values::new()).await?;
    let news = channel(owner, provider, "News", Values::new()).await?;
    let own_url = "http://203.0.113.10/live/u/p/News.ts";
    let stream = format!("/proxy/ts/stream/{}", uuid_of(news).await?);

    // Without a token, as its own playlist has it: straight from the provider
    app.get(stream.as_str()).await.assert_redirect_to(own_url);

    // A custom playlist that proxies its streams
    let proxied = || Values::new().set("enable_proxy", true);
    let custom = playlist(owner, "custom_playlists", "Den", proxied()).await?;
    login(owner, "custom_playlist", custom, "den").await?;
    let stranger = user("stranger").await?;
    let theirs = playlist(stranger, "playlists", "Theirs", proxied()).await?;
    login(stranger, "playlist", theirs, "stranger").await?;
    for username in ["den", "stranger"] {
        let (access, _) = tokens(&app, username).await;
        app.get(stream.as_str())
            .header("Authorization", format!("Bearer {access}"))
            .await
            .assert_redirect_to(own_url);
    }
    http.assert_nothing_sent();

    db::table("channel_custom_playlist")
        .insert(Values::new().set("channel_id", news).set("custom_playlist_id", custom))
        .await?;
    let (access, _) = tokens(&app, "den").await;
    app.get(stream.as_str())
        .header("Authorization", format!("Bearer {access}"))
        .await
        .assert_redirect_contains("stream-1");

    app.get(format!("/proxy/ts/stream/{}", laravel::str::uuid()))
        .await
        .assert_status(404);
    db::table("channels")
        .filter(col("id").eq(news))
        .update(Values::new().set("enabled", false))
        .await?;
    app.get(stream.as_str()).await.assert_status(404);
    Ok(())
}
