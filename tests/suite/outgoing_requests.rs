//! Where the app's own requests go: a name in an address, or in a form, names one thing on the
//! server asked, and never leads to another of its addresses.

use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

#[laravel::test]
async fn a_networks_playlist_name_stays_in_its_broadcast(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", client::response().body("everyone's streams"));
    let owner = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.com")
            .set("password", "unused"),
    )
    .await?;
    let network = laravel::str::uuid().to_string();
    insert(
        "networks",
        Values::new()
            .set("name", "Network")
            .set("uuid", network.as_str())
            .set("enabled", true)
            .set("broadcast_enabled", true)
            .set("user_id", owner),
    )
    .await?;
    for name in [
        r"live\..\..\..\..\streams%3Fx=.m3u8",
        r"live%5C..%5C..%5C..%5C..%5Cstreams%3Fx=.m3u8",
        "live%2F..%2F..%2F..%2F..%2Fstreams%3Fx=.m3u8",
        "live%3Fx=.m3u8",
        "live%23.m3u8",
    ] {
        let answer = app.get(format!("/network/{network}/hls-variant/{name}")).await;
        let asked: Vec<String> = http.sent().iter().map(|sent| sent.url().to_string()).collect();
        assert!(
            asked.is_empty(),
            "{name} asks for {asked:?}, and answers {}",
            answer.status()
        );
    }
    app.get(format!("/network/{network}/hls-variant/live_vtt.m3u8"))
        .await
        .assert_ok();
    assert!(
        http.sent()[0]
            .url()
            .to_string()
            .ends_with(&format!("/broadcast/{network}/segment/live_vtt.m3u8"))
    );
    Ok(())
}
