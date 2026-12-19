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
        current_url: "http://a.test/hd.ts",
        index: 0,
        status_code: None,
    };
    assert_eq!(failover::resolve_channel(hd, lookup).await, json!({"next_url": null}));
    Ok(())
}
