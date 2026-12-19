//! What a capped playlist's occupancy counts: the live items streamed under it and those
//! sourced from it, asked of the proxy together and merged (#1904).

use app::proxy::client;
use laravel::http::client as http;
use laravel::testing::prelude::*;
use serde_json::json;

fn stream(kind: &str, id: i64) -> serde_json::Value {
    json!({"stream_id": format!("{kind}-{id}"), "metadata": {"type": kind, "id": id}})
}

#[laravel::test]
async fn occupancy_merges_streams_under_and_sourced_from_a_playlist(_app: Application) -> laravel::Result<()> {
    let proxy = http::fake()
        .with(
            "*/streams/by-metadata?field=playlist_uuid&value=capped*",
            json!({"matching_streams": [stream("channel", 1), stream("channel", 2), stream("episode", 9)]}),
        )
        .with(
            "*/streams/by-metadata?field=source_playlist_uuid&value=capped*",
            json!({"matching_streams": [stream("channel", 2), stream("channel", 3)]}),
        )
        .prevent_stray_requests();

    // Each channel once, the episode left out
    assert_eq!(client::active_live_ids("capped", "channel").await, vec![1, 2, 3]);
    assert_eq!(client::active_live_ids("capped", "episode").await, vec![9]);
    assert_eq!(proxy.sent().len(), 4);
    Ok(())
}

#[laravel::test]
async fn occupancy_counts_what_the_proxy_answers_when_one_lookup_fails(_app: Application) -> laravel::Result<()> {
    let _proxy = http::fake()
        .with(
            "*/streams/by-metadata?field=playlist_uuid&value=capped*",
            json!({"matching_streams": [stream("channel", 1)]}),
        )
        .with(
            "*/streams/by-metadata?field=source_playlist_uuid&value=capped*",
            http::response().status(500),
        )
        .prevent_stray_requests();

    assert_eq!(client::active_live_ids("capped", "channel").await, vec![1]);
    Ok(())
}
