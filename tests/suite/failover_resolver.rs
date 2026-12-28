//! The failover resolver the proxy calls when a stream fails: the next failover with room on
//! its playlist, and the metadata that moves the stream's capacity charge to that playlist
//! (#1896).

use app::proxy::failover::{self, Lookup};
use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user() -> laravel::Result<i64> {
    insert(
        "users",
        Values::new()
            .set("name", "alice")
            .set("email", "alice@example.com")
            .set("password", "unused")
            // A `.test` server may resolve to a private address, which only an admin's may use
            .set("is_admin", true)
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await
}

/// A provider account allowing one stream.
async fn playlist(user: i64, uuid: &str) -> laravel::Result<i64> {
    insert(
        "playlists",
        Values::new()
            .set("name", uuid)
            .set("uuid", uuid)
            .set("user_id", user)
            .set("available_streams", 1),
    )
    .await
}

async fn channel(user: i64, playlist: i64, url: &str) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("name", url)
            .set("url", url)
            .set("user_id", user)
            .set("playlist_id", playlist),
    )
    .await
}

async fn failover(user: i64, channel: i64, failover: i64, sort: i64) -> laravel::Result<i64> {
    insert(
        "channel_failovers",
        Values::new()
            .set("channel_id", channel)
            .set("channel_failover_id", failover)
            .set("sort", sort)
            .set("user_id", user),
    )
    .await
}

/// The proxy, counting `busy` playlists' streams as one each and the rest as none.
fn proxy(busy: &[&str]) -> client::HttpFake {
    let mut fake = client::fake();
    for uuid in busy {
        fake = fake.with(
            &format!("*/streams/by-metadata?field=playlist_uuid&value={uuid}*"),
            json!({"matching_streams": [{}], "total_matching": 1}),
        );
    }
    fake.with(
        "*/streams/by-metadata*",
        json!({"matching_streams": [], "total_matching": 0}),
    )
    .prevent_stray_requests()
}

#[laravel::test]
async fn charges_the_stream_to_the_failover_it_picks(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let a = playlist(alice, "account-a").await?;
    let b = playlist(alice, "account-b").await?;
    let c = playlist(alice, "account-c").await?;
    let hd = channel(alice, a, "http://a.test/hd.ts").await?;
    let on_b = channel(alice, b, "http://b.test/hd.ts").await?;
    let on_c = channel(alice, c, "http://c.test/hd.ts").await?;
    failover(alice, hd, on_b, 1).await?;
    failover(alice, hd, on_c, 2).await?;

    // A's stream ends and B has room: the stream moves to B, and so does its charge
    let _proxy = proxy(&["account-a"]);
    let lookup = Lookup {
        playlist_uuid: "account-a",
        context_uuid: "account-a",
        source_uuid: None,
        current_url: "http://a.test/hd.ts",
        index: 0,
        status_code: None,
    };
    assert_eq!(
        failover::resolve_channel(hd, lookup).await,
        json!({
            "next_url": "http://b.test/hd.ts",
            "metadata": {
                "playlist_uuid": "account-b",
                "source_playlist_uuid": "account-b",
                "provider_profile_id": null,
            },
        })
    );

    // B is full (another stream holds its one slot): skipped for C
    let _proxy = proxy(&["account-b"]);
    let lookup = Lookup {
        playlist_uuid: "account-a",
        context_uuid: "account-a",
        source_uuid: None,
        current_url: "http://a.test/hd.ts",
        index: 0,
        status_code: None,
    };
    assert_eq!(
        failover::resolve_channel(hd, lookup).await["metadata"]["playlist_uuid"],
        json!("account-c")
    );

    // Nothing left with room: no URL and no metadata to merge
    let _proxy = proxy(&["account-b", "account-c"]);
    let lookup = Lookup {
        playlist_uuid: "account-a",
        context_uuid: "account-a",
        source_uuid: None,
        current_url: "http://a.test/hd.ts",
        index: 0,
        status_code: None,
    };
    assert_eq!(failover::resolve_channel(hd, lookup).await, json!({"next_url": null}));
    Ok(())
}

/// Fail conditions on, cooling a playlist down on a 429.
async fn cool_down_on_rate_limits() -> laravel::Result<()> {
    app::support::settings::GeneralSettings::save(vec![
        ("failover_fail_conditions_enabled".into(), json!(true)),
        ("failover_fail_conditions".into(), json!(["429"])),
    ])
    .await
}

/// Playlist UUIDs of this run's own, since the cooldowns live in the shared Redis.
fn uuids<const N: usize>(names: [&str; N]) -> [String; N] {
    let run = laravel::str::uuid().to_string()[..8].to_owned();
    names.map(|name| format!("{run}-{name}"))
}

/// A primary on `a` with a backup per name after it, in order, each on its own playlist.
async fn primary_with_backups(user: i64, uuids: &[String]) -> laravel::Result<i64> {
    let a = playlist(user, &format!("{}-primary", uuids[0])).await?;
    let primary = channel(user, a, "http://a.test/live.ts").await?;
    for (sort, uuid) in uuids.iter().enumerate() {
        let source = playlist(user, uuid).await?;
        let backup = channel(user, source, &format!("http://{}.test/live.ts", uuid)).await?;
        failover(user, primary, backup, sort as i64).await?;
    }
    Ok(primary)
}

fn lookup<'a>(current_url: &'a str, index: i64, status_code: Option<i64>) -> Lookup<'a> {
    Lookup {
        playlist_uuid: "",
        context_uuid: "",
        source_uuid: None,
        current_url,
        index,
        status_code,
    }
}

// Issue #1956: the proxy's index counts switches, so after a skipped backup it lags the
// backup that's playing, and C failing sent the stream back to B
#[laravel::test]
async fn advances_from_the_backup_playing_after_a_skipped_one(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let [busy, b, c, d] = uuids(["busy", "b", "c", "d"]);
    let primary = primary_with_backups(alice, &[busy.clone(), b, c.clone(), d.clone()]).await?;
    let _proxy = proxy(&[&busy]);

    let current = format!("http://{c}.test/live.ts");
    let next = failover::resolve_channel(primary, lookup(&current, 1, Some(503))).await;
    assert_eq!(next["next_url"], json!(format!("http://{d}.test/live.ts")));
    Ok(())
}

// Issue #1956: a rate limit on the first backup cools down that backup's playlist, not the
// one the proxy's index points at
#[laravel::test]
async fn cools_down_the_backup_that_failed(_app: Application) -> laravel::Result<()> {
    cool_down_on_rate_limits().await?;
    let alice = user().await?;
    let [busy, b, c] = uuids(["busy", "b", "c"]);
    let primary = primary_with_backups(alice, &[busy.clone(), b.clone(), c.clone()]).await?;
    let _proxy = proxy(&[&busy]);

    let current = format!("http://{b}.test/live.ts");
    let next = failover::resolve_channel(primary, lookup(&current, 0, Some(429))).await;
    assert_eq!(next["next_url"], json!(format!("http://{c}.test/live.ts")));

    // B is cooling down: the next stream on this channel goes straight to C
    let next = failover::resolve_channel(primary, lookup("http://a.test/live.ts", -1, None)).await;
    assert_eq!(next["next_url"], json!(format!("http://{c}.test/live.ts")));
    Ok(())
}

// A custom channel without a URL plays its first backup from the start
#[laravel::test]
async fn treats_a_url_less_custom_channel_as_playing_its_first_backup(_app: Application) -> laravel::Result<()> {
    cool_down_on_rate_limits().await?;
    let alice = user().await?;
    let [b, c] = uuids(["b", "c"]);
    let master = insert(
        "channels",
        Values::new()
            .set("name", "master")
            .set("user_id", alice)
            .set("is_custom", true),
    )
    .await?;
    for (sort, uuid) in [&b, &c].into_iter().enumerate() {
        let source = playlist(alice, uuid).await?;
        let backup = channel(alice, source, &format!("http://{uuid}.test/live.ts")).await?;
        failover(alice, master, backup, sort as i64).await?;
    }
    let _proxy = proxy(&[]);

    let current = format!("http://{b}.test/live.ts");
    let next = failover::resolve_channel(master, lookup(&current, -1, Some(429))).await;
    assert_eq!(next["next_url"], json!(format!("http://{c}.test/live.ts")));

    // The rate limit was B's, so B is the one cooling down
    let next = failover::resolve_channel(master, lookup("http://elsewhere.test/live.ts", -1, None)).await;
    assert_eq!(next["next_url"], json!(format!("http://{c}.test/live.ts")));
    Ok(())
}

// A URL that isn't one of the backups (an expired or redirected one) keeps the proxy's index
#[laravel::test]
async fn keeps_the_proxys_index_when_the_current_url_is_not_a_backup(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let [x, b, c] = uuids(["x", "b", "c"]);
    let primary = primary_with_backups(alice, &[x, b.clone(), c]).await?;
    let _proxy = proxy(&[]);

    let next = failover::resolve_channel(primary, lookup("http://expired.test/live.ts", 1, Some(503))).await;
    assert_eq!(next["next_url"], json!(format!("http://{b}.test/live.ts")));
    Ok(())
}

// After a switch, `playlist_uuid` names the failover's own playlist (#1896), so an alias's
// failover URLs are built for the alias the stream was opened through, which the stream's
// metadata keeps as `context_playlist_uuid`
#[laravel::test]
async fn builds_failover_urls_for_the_alias_the_stream_was_opened_through(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let [a, busy, b, c, d, alias] = uuids(["a", "busy", "b", "c", "d", "alias"]);
    let provider = json!({"url": "http://provider.test", "username": "u", "password": "p"});
    let mut sources = Vec::new();
    for uuid in [&a, &busy, &b, &c, &d] {
        let id = playlist(alice, uuid).await?;
        db::table("playlists")
            .filter(db::col("id").eq(id))
            .update(Values::new().set("xtream_config", provider.clone()))
            .await?;
        sources.push(id);
    }
    insert(
        "playlist_aliases",
        Values::new()
            .set("name", "Alias")
            .set("uuid", alias.as_str())
            .set("user_id", alice)
            .set("playlist_id", sources[0])
            .set(
                "xtream_config",
                json!([{"url": "http://provider.test", "username": "alias", "password": "secret"}]),
            ),
    )
    .await?;
    let primary = channel(alice, sources[0], "http://provider.test/live/u/p/1.ts").await?;
    for (sort, source) in sources[1..].iter().enumerate() {
        let stream = sort + 2;
        let backup = channel(alice, *source, &format!("http://provider.test/live/u/p/{stream}.ts")).await?;
        failover(alice, primary, backup, sort as i64).await?;
    }
    let _proxy = proxy(&[&busy]);

    // C, picked for the alias, fails: the stream moves on to D, rewritten for the alias too
    let next = failover::resolve_channel(
        primary,
        Lookup {
            playlist_uuid: &c,
            context_uuid: &alias,
            source_uuid: None,
            current_url: "http://provider.test/live/alias/secret/4.ts",
            index: 1,
            status_code: None,
        },
    )
    .await;
    assert_eq!(next["next_url"], json!("http://provider.test/live/alias/secret/5.ts"));
    Ok(())
}

// Issue #1974: a custom playlist has no account of its own, so a rate limit on the primary
// played through it cools down the primary's source, and its backups on that source are skipped
#[laravel::test]
async fn cools_down_the_source_of_a_custom_playlists_primary(_app: Application) -> laravel::Result<()> {
    cool_down_on_rate_limits().await?;
    let alice = user().await?;
    let [a, b, custom] = uuids(["a", "b", "custom"]);
    let (on_a, on_b) = (playlist(alice, &a).await?, playlist(alice, &b).await?);
    insert(
        "custom_playlists",
        Values::new()
            .set("name", "Custom")
            .set("uuid", custom.as_str())
            .set("user_id", alice),
    )
    .await?;
    let primary = channel(alice, on_a, "http://a.test/1.ts").await?;
    let same_source = channel(alice, on_a, "http://a.test/2.ts").await?;
    failover(alice, primary, same_source, 1).await?;
    let _proxy = proxy(&[]);
    let failed = |status_code| Lookup {
        playlist_uuid: &custom,
        context_uuid: &custom,
        source_uuid: Some(&a),
        current_url: "http://a.test/1.ts",
        index: 0,
        status_code,
    };

    // Not one of the fail conditions: the same source's backup may still work
    let next = failover::resolve_channel(primary, failed(Some(503))).await;
    assert_eq!(next["next_url"], json!("http://a.test/2.ts"));

    let next = failover::resolve_channel(primary, failed(Some(429))).await;
    assert_eq!(next, json!({"next_url": null}));

    let on_other_source = channel(alice, on_b, "http://b.test/3.ts").await?;
    failover(alice, primary, on_other_source, 2).await?;
    let next = failover::resolve_channel(primary, failed(Some(429))).await;
    assert_eq!(next["next_url"], json!("http://b.test/3.ts"));
    Ok(())
}

fn app_with_proxy_token() -> Application {
    app::testing::configure()
        .with_env("M3U_PROXY_TOKEN", "proxy-token")
        .create()
}

// The proxy's callback names the source in the stream's metadata
#[laravel::test(app = app_with_proxy_token)]
async fn the_callback_cools_down_the_source_the_metadata_names(app: Application) -> laravel::Result<()> {
    cool_down_on_rate_limits().await?;
    let alice = user().await?;
    let [a, b, custom] = uuids(["a", "b", "custom"]);
    let (on_a, on_b) = (playlist(alice, &a).await?, playlist(alice, &b).await?);
    insert(
        "custom_playlists",
        Values::new()
            .set("name", "Custom")
            .set("uuid", custom.as_str())
            .set("user_id", alice),
    )
    .await?;
    let primary = channel(alice, on_a, "http://a.test/1.ts").await?;
    for (sort, (source, url)) in [(on_a, "http://a.test/2.ts"), (on_b, "http://b.test/3.ts")]
        .into_iter()
        .enumerate()
    {
        let backup = channel(alice, source, url).await?;
        failover(alice, primary, backup, sort as i64).await?;
    }
    let _proxy = proxy(&[]);

    app.post("/api/m3u-proxy/failover-resolver")
        .header("X-API-Token", "proxy-token")
        .json(json!({
            "current_url": "http://a.test/1.ts",
            "current_failover_index": 0,
            "status_code": 429,
            "metadata": {
                "id": primary,
                "type": "channel",
                "playlist_uuid": custom,
                "context_playlist_uuid": custom,
                "source_playlist_uuid": a,
            },
        }))
        .await
        .assert_ok()
        .assert_json_path("next_url", "http://b.test/3.ts");
    Ok(())
}
