//! `DuplicateCustomPlaylist` (in place of the editor's job): the copy, its tags recreated under
//! its uuid, its bouquets (without alias attachments), its links and their tags, and the
//! notifications. The custom-playlist parity suite's duplicate case holds the copy to PHP's.

use app::custom_playlist::auto_sync::{attach_tag, find_or_create_tag};
use app::custom_playlist::duplicate::Options;
use app::jobs::DuplicateCustomPlaylist;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

const CHANNEL_MORPH: &str = "App\\Models\\Channel";
const SERIES_MORPH: &str = "App\\Models\\Series";

struct Fixture {
    user_id: i64,
    custom_playlist_id: i64,
    uuid: String,
    channel_id: i64,
    series_id: i64,
    bouquet_id: i64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let custom_playlist_id: i64 = db::table("custom_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Favorites")
                .set("uuid", uuid.as_str())
                .set("user_id", user_id)
                .set("short_urls_enabled", true),
            "id",
        )
        .await?;
    let channel_id: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("user_id", user_id)
                .set("playlist_id", playlist_id)
                .set("title", "News 24"),
            "id",
        )
        .await?;
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("channel_id", channel_id)
                .set("custom_playlist_id", custom_playlist_id)
                .set("channel_number", 42),
        )
        .await?;
    let series_id: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Show")
                .set("import_batch_no", "parity")
                .set("user_id", user_id)
                .set("playlist_id", playlist_id),
            "id",
        )
        .await?;
    db::table("series_custom_playlist")
        .insert(
            Values::new()
                .set("series_id", series_id)
                .set("custom_playlist_id", custom_playlist_id),
        )
        .await?;

    // A group tag (moved to order 7) on the playlist and its channel, a category tag on its
    // series
    let news = find_or_create_tag("News / Ñoño", &uuid).await?;
    db::table("tags")
        .filter(col("id").eq(news))
        .update(Values::new().set("order_column", 7))
        .await?;
    attach_tag(custom_playlist_id, news).await?;
    tag_item(news, CHANNEL_MORPH, channel_id).await?;
    let drama = find_or_create_tag("Drama", &format!("{uuid}-category")).await?;
    attach_tag(custom_playlist_id, drama).await?;
    tag_item(drama, SERIES_MORPH, series_id).await?;

    // A bouquet, attached to one of the playlist's aliases
    let selections = r#"{"selected_groups":["News"]}"#;
    let bouquet_id: i64 = db::table("bouquets")
        .insert_get_id(
            Values::new()
                .set("user_id", user_id)
                .set("custom_playlist_id", custom_playlist_id)
                .set("name", "Bouquet")
                .set("group_selections", db::raw!("{selections}::jsonb")),
            "id",
        )
        .await?;
    let alias_id: i64 = db::table("playlist_aliases")
        .insert_get_id(
            Values::new()
                .set("user_id", user_id)
                .set("custom_playlist_id", custom_playlist_id)
                .set("name", "Alias")
                .set("uuid", laravel::str::uuid().to_string()),
            "id",
        )
        .await?;
    db::table("bouquet_playlist_alias")
        .insert(
            Values::new()
                .set("bouquet_id", bouquet_id)
                .set("playlist_alias_id", alias_id),
        )
        .await?;

    Ok(Fixture {
        user_id,
        custom_playlist_id,
        uuid,
        channel_id,
        series_id,
        bouquet_id,
    })
}

async fn tag_item(tag_id: i64, morph: &str, id: i64) -> laravel::Result<()> {
    db::table("taggables")
        .insert(
            Values::new()
                .set("tag_id", tag_id)
                .set("taggable_type", morph)
                .set("taggable_id", id),
        )
        .await?;
    Ok(())
}

/// The tags of `tag_type` on the item, as `(name, order)`.
async fn tags(tag_type: &str, morph: &str, id: i64) -> laravel::Result<Vec<(String, i64)>> {
    db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .select([
            db::raw!("tags.name::json->>'en'").alias("name"),
            db::raw!("tags.order_column").alias("order_column"),
        ])
        .filter(
            col("taggables.taggable_type").eq(morph)
                & col("taggables.taggable_id").eq(id)
                & col("tags.type").eq(tag_type),
        )
        .get()
        .await
}

async fn duplicate(fixture: &Fixture, name: Option<&str>) -> laravel::Result<()> {
    DuplicateCustomPlaylist {
        options: Options {
            custom_playlist_id: fixture.custom_playlist_id,
            name: name.map(str::to_owned),
        },
    }
    .dispatch_sync()
    .await
}

#[laravel::test]
async fn copies_the_custom_playlist_with_its_tags_bouquets_and_links(_app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let fixture = fixture().await?;

    duplicate(&fixture, None).await?;

    let (copy_id, uuid, short_urls_enabled, user_id): (i64, String, bool, i64) = db::table("custom_playlists")
        .select(["id", "uuid", "short_urls_enabled", "user_id"])
        .filter(col("name").eq("Favorites (Copy)"))
        .first()
        .await?
        .expect("the copy");
    assert_ne!(uuid, fixture.uuid);
    assert!(!short_urls_enabled, "short URLs are left to their default");
    assert_eq!(user_id, fixture.user_id);

    // The tags, recreated under the copy's uuid in the source's order, on the copy and its items
    let custom_morph = "custom_playlist";
    assert_eq!(
        tags(&uuid, custom_morph, copy_id).await?,
        [("News / Ñoño".to_owned(), 7)]
    );
    assert_eq!(
        tags(&format!("{uuid}-category"), custom_morph, copy_id).await?,
        [("Drama".to_owned(), 8)]
    );
    assert_eq!(
        tags(&uuid, CHANNEL_MORPH, fixture.channel_id).await?,
        [("News / Ñoño".to_owned(), 7)]
    );
    assert_eq!(
        tags(&format!("{uuid}-category"), SERIES_MORPH, fixture.series_id).await?,
        [("Drama".to_owned(), 8)]
    );
    let stored_name: String = db::table("tags")
        .filter(col("type").eq(uuid.as_str()))
        .value(db::raw!("name::text"))
        .await?
        .expect("the copy's tag");
    assert_eq!(stored_name, "{\"en\":\"News \\/ \\u00d1o\\u00f1o\"}");

    // The links, pivot data included
    let channel_number: Option<i64> = db::table("channel_custom_playlist")
        .filter(col("custom_playlist_id").eq(copy_id) & col("channel_id").eq(fixture.channel_id))
        .value("channel_number")
        .await?;
    assert_eq!(channel_number, Some(42));
    assert!(
        db::table("series_custom_playlist")
            .filter(col("custom_playlist_id").eq(copy_id) & col("series_id").eq(fixture.series_id))
            .exists()
            .await?
    );

    // The bouquet, without the source's alias attachment; the source's untouched
    let (bouquet_id, selections): (i64, String) = db::table("bouquets")
        .select([
            db::raw!("id").alias("id"),
            db::raw!("group_selections::text").alias("group_selections"),
        ])
        .filter(col("custom_playlist_id").eq(copy_id))
        .first()
        .await?
        .expect("the copied bouquet");
    assert_eq!(selections, "{\"selected_groups\": [\"News\"]}");
    assert!(
        !db::table("bouquet_playlist_alias")
            .filter(col("bouquet_id").eq(bouquet_id))
            .exists()
            .await?
    );
    assert!(
        db::table("bouquet_playlist_alias")
            .filter(col("bouquet_id").eq(fixture.bouquet_id))
            .exists()
            .await?
    );

    let bell: Vec<(String, String)> = db::table("notifications")
        .select([
            db::raw!("data::json->>'title'").alias("title"),
            db::raw!("data::json->>'body'").alias("body"),
        ])
        .filter(col("notifiable_id").eq(fixture.user_id))
        .get()
        .await?;
    assert_eq!(
        bell,
        [(
            "Custom Playlist Duplicated".to_owned(),
            "\"Favorites\" has been duplicated successfully, new playlist: \"Favorites (Copy)\"".to_owned()
        )]
    );
    let sent = broadcasts.broadcast_named("Illuminate\\Notifications\\Events\\BroadcastNotificationCreated");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].payload["body"],
        json!("\"Favorites\" has been duplicated successfully.")
    );
    Ok(())
}

#[laravel::test]
async fn names_the_copy_as_asked(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;

    duplicate(&fixture, Some("Weekend")).await?;

    assert!(
        db::table("custom_playlists")
            .filter(col("name").eq("Weekend"))
            .exists()
            .await?
    );
    assert_eq!(
        db::table("custom_playlists").count().await?,
        2,
        "the source and its copy"
    );
    Ok(())
}

#[laravel::test]
async fn does_nothing_for_a_custom_playlist_gone_since(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();

    DuplicateCustomPlaylist {
        options: Options {
            custom_playlist_id: 999_999,
            name: None,
        },
    }
    .dispatch_sync()
    .await?;

    assert_eq!(db::table("custom_playlists").count().await?, 0);
    assert_eq!(db::table("notifications").count().await?, 0);
    Ok(())
}
