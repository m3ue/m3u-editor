//! "Provider Source ID" as the Preferred TVG ID output (#1980): channels sharing a TVG ID are
//! told apart by their provider's own ids, in every output, and any playlist can pick it.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user() -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "alice")
                .set("email", "alice@example.com")
                .set("password", "unused")
                .set("is_admin", false)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

/// A playlist with two feeds sharing a TVG ID, one with a TVG ID of the user's own and one the
/// provider gave no id.
async fn playlist(owner: &User) -> laravel::Result<(i64, String)> {
    let uuid = laravel::str::uuid().to_string();
    let id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", uuid.as_str())
                .set("user_id", owner.id)
                .set("dummy_epg", true),
            "id",
        )
        .await?;
    for (sort, (title, source, custom)) in [
        ("East", Some("101"), None),
        ("West", Some("102"), None),
        ("Mine", Some("103"), Some("my.id")),
        ("Loose", None, None),
    ]
    .into_iter()
    .enumerate()
    {
        db::table("channels")
            .insert(
                Values::new()
                    .set("title", title)
                    .set("name", title)
                    .set("url", format!("http://provider.test/{title}.ts"))
                    .set("stream_id", "sports.us")
                    .set("stream_id_custom", custom)
                    .set("source_id", source)
                    .set("sort", sort as i64)
                    .set("enabled", true)
                    .set("user_id", owner.id)
                    .set("playlist_id", id),
            )
            .await?;
    }
    Ok((id, uuid))
}

/// Each value of an attribute in a text output, in order.
fn attributes(text: &str, before: &str) -> Vec<String> {
    text.split(before)
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_owned)
        .collect()
}

#[laravel::test]
async fn every_output_tells_channels_sharing_a_tvg_id_apart(app: Application) -> laravel::Result<()> {
    let _guides = laravel::storage::fake("local")?;
    let alice = user().await?;
    let (id, uuid) = playlist(&alice).await?;

    // The default keeps the TVG ID they share
    let m3u = app.get(format!("/{uuid}/playlist.m3u")).await.assert_ok().text();
    assert_eq!(
        attributes(&m3u, "tvg-id=\""),
        ["sports.us", "sports.us", "my.id", "sports.us"]
    );

    app.put(format!("/playlists/{id}"))
        .acting_as(&alice)
        .json(json!({"id_channel_by": "source_id"}))
        .await
        .assert_redirect();
    let expected = ["101", "102", "my.id", "sports.us"];
    let m3u = app.get(format!("/{uuid}/playlist.m3u")).await.assert_ok().text();
    assert_eq!(attributes(&m3u, "tvg-id=\""), expected);

    let xmltv = app.get(format!("/{uuid}/epg.xml")).await.assert_ok().text();
    assert_eq!(attributes(&xmltv, "<channel id=\""), expected);
    assert!(xmltv.contains("channel=\"101\"") && xmltv.contains("channel=\"102\""));

    let streams = app
        .get(format!(
            "/player_api.php?username={}&password={uuid}&action=get_live_streams",
            alice.name
        ))
        .await
        .assert_ok()
        .text();
    let streams: Vec<Value> = serde_json::from_str(&streams)?;
    let ids: Vec<&Value> = streams.iter().map(|stream| &stream["epg_channel_id"]).collect();
    assert_eq!(ids, expected);
    Ok(())
}

#[laravel::test]
async fn custom_and_merged_playlists_can_pick_it(app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    for (path, table) in [
        ("/custom-playlists", "custom_playlists"),
        ("/merged-playlists", "merged_playlists"),
    ] {
        let form = |by: &str| json!({"name": "Mixed", "streams": 1, "available_streams": 0, "id_channel_by": by});
        app.post(path)
            .acting_as(&alice)
            .json(form("guess"))
            .await
            .assert_invalid(&["id_channel_by"]);
        app.post(path)
            .acting_as(&alice)
            .json(form("source_id"))
            .await
            .assert_redirect();
        let saved: Option<String> = db::table(table)
            .filter(col("user_id").eq(alice.id))
            .value("id_channel_by")
            .await?;
        assert_eq!(saved.as_deref(), Some("source_id"), "{table}");
    }
    Ok(())
}
