//! The custom playlist add/detach jobs (in place of the editor's `AddItemsToCustomPlaylist`,
//! `AddGroupsToCustomPlaylist` and `DetachItemsFromCustomPlaylist`): the tags they resolve and
//! attach, and the chunks they hand their batch. The batch's writes are the custom-playlist
//! parity suite's.

use app::custom_playlist::items::{Operation, Request, notify_failed};
use app::jobs::{
    AddGroupsToCustomPlaylist, AddItemsToCustomPlaylist, DetachItemsFromCustomPlaylist, ProcessCustomPlaylistItems,
};
use laravel::db::{self, Values};
use laravel::queue::QueueFake;
use laravel::testing::prelude::*;
use laravel::{broadcast, queue};
use serde_json::Value;

struct Fixture {
    user_id: i64,
    playlist_id: i64,
    custom_playlist_id: i64,
    uuid: String,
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
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        playlist_id,
        custom_playlist_id,
        uuid,
    })
}

impl Fixture {
    fn request(&self, ids: Vec<i64>, data: Value, kind: &str) -> Request {
        Request {
            user_id: self.user_id,
            custom_playlist_id: self.custom_playlist_id,
            ids,
            data,
            r#type: kind.into(),
        }
    }

    /// `count` channels, each with the group name `groups` gives its index (and the group id).
    async fn channels(
        &self,
        count: usize,
        group_id: Option<i64>,
        groups: impl Fn(usize) -> Option<&'static str>,
    ) -> laravel::Result<Vec<i64>> {
        let mut ids = Vec::with_capacity(count);
        for index in 0..count {
            ids.push(
                db::table("channels")
                    .insert_get_id(
                        Values::new()
                            .set("user_id", self.user_id)
                            .set("playlist_id", self.playlist_id)
                            .set("title", format!("Channel {index}"))
                            .set("group", groups(index))
                            .set("group_id", group_id),
                        "id",
                    )
                    .await?,
            );
        }
        Ok(ids)
    }

    async fn group(&self, name: &str) -> laravel::Result<i64> {
        db::table("groups")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("name_internal", format!("{name} internal"))
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id),
                "id",
            )
            .await
    }

    async fn category_with_series(&self, name: &str, count: usize) -> laravel::Result<(i64, Vec<i64>)> {
        let category: i64 = db::table("categories")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("name_internal", format!("{name} internal"))
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id),
                "id",
            )
            .await?;
        let mut series = Vec::new();
        for index in 0..count {
            series.push(
                db::table("series")
                    .insert_get_id(
                        Values::new()
                            .set("name", format!("Show {index}"))
                            .set("import_batch_no", "parity")
                            .set("user_id", self.user_id)
                            .set("playlist_id", self.playlist_id)
                            .set("category_id", category),
                        "id",
                    )
                    .await?,
            );
        }
        Ok((category, series))
    }

    /// The custom playlist's tags, by name.
    async fn playlist_tags(&self) -> laravel::Result<Vec<String>> {
        let tags: Vec<(String,)> = db::table("tags")
            .join("taggables", db::col("tags.id").eq(db::col("taggables.tag_id")))
            .filter(db::col("taggables.taggable_type").eq("custom_playlist"))
            .filter(db::col("taggables.taggable_id").eq(self.custom_playlist_id))
            .select([db::raw!("tags.name::json->>'en'").alias("name")])
            .get()
            .await?;
        Ok(tags.into_iter().map(|(name,)| name).collect())
    }
}

/// The id of the tag named `name` (any type).
async fn tag_id(name: &str) -> laravel::Result<i64> {
    let tags: Vec<(i64, String)> = db::table("tags")
        .select([db::raw!("id").alias("id"), db::raw!("name::json->>'en'").alias("name")])
        .get()
        .await?;
    Ok(tags.into_iter().find(|(_, tag)| tag == name).expect("the tag").0)
}

/// The chunks the job handed its batch, as `(item ids, tag id)`, with the batch's other fields
/// checked against the request.
fn chunks(queue: &QueueFake, fixture: &Fixture, kind: &str, chunk_kind: &str) -> Vec<(Vec<i64>, Option<i64>)> {
    let pushed = queue.pushed::<ProcessCustomPlaylistItems>();
    assert!(pushed.len() <= 1, "one batch at most");
    let Some(batch) = pushed.first() else {
        return Vec::new();
    };
    batch
        .job()
        .options
        .chunks
        .iter()
        .map(|chunk| {
            assert_eq!(
                (chunk.kind.as_str(), chunk.custom_playlist_id, chunk.r#type.as_str()),
                (chunk_kind, fixture.custom_playlist_id, kind)
            );
            (chunk.item_ids.clone(), chunk.tag_id)
        })
        .collect()
}

fn sizes(chunks: &[(Vec<i64>, Option<i64>)]) -> Vec<usize> {
    chunks.iter().map(|(ids, _)| ids.len()).collect()
}

async fn add_items(fixture: &Fixture, ids: Vec<i64>, data: Value, kind: &str) -> laravel::Result<()> {
    AddItemsToCustomPlaylist {
        request: fixture.request(ids, data, kind),
    }
    .dispatch_sync()
    .await
}

async fn add_groups(fixture: &Fixture, ids: Vec<i64>, data: Value, kind: &str) -> laravel::Result<()> {
    AddGroupsToCustomPlaylist {
        request: fixture.request(ids, data, kind),
    }
    .dispatch_sync()
    .await
}

async fn detach(fixture: &Fixture, ids: Vec<i64>, kind: &str) -> laravel::Result<()> {
    DetachItemsFromCustomPlaylist {
        request: fixture.request(ids, Value::Null, kind),
    }
    .dispatch_sync()
    .await
}

/// The bell's notifications for the owner, as `(status, title, body)`.
async fn bell(fixture: &Fixture) -> laravel::Result<Vec<(String, String, String)>> {
    db::table("notifications")
        .select([
            db::raw!("data::json->>'status'").alias("status"),
            db::raw!("data::json->>'title'").alias("title"),
            db::raw!("data::json->>'body'").alias("body"),
        ])
        .filter(db::col("notifiable_id").eq(fixture.user_id))
        .get()
        .await
}

#[laravel::test]
async fn adds_items_under_the_selected_tag(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let ids = fixture.channels(3, None, |_| None).await?;

    add_items(
        &fixture,
        ids.clone(),
        json!({"mode": "select", "category": "My Group Tag"}),
        "channel",
    )
    .await?;

    let tag = tag_id("My Group Tag").await?;
    assert_eq!(chunks(&queue, &fixture, "channel", "add"), [(ids, Some(tag))]);
    assert_eq!(fixture.playlist_tags().await?, ["My Group Tag"]);
    let batch = &queue.pushed::<ProcessCustomPlaylistItems>()[0];
    assert_eq!(batch.job().options.playlist_tag_ids, [tag]);
    assert_eq!(
        batch.job().context["completedTitle"],
        json!("Items added to custom playlist")
    );
    // The tag is the playlist's group tag type (its uuid)
    let (kind,): (String,) = db::table("tags")
        .select(["type"])
        .filter(db::col("id").eq(tag))
        .first()
        .await?
        .expect("the tag");
    assert_eq!(kind, fixture.uuid);
    Ok(())
}

#[laravel::test]
async fn creates_and_attaches_a_new_tag_in_create_mode(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let ids = fixture.channels(1, None, |_| None).await?;

    add_items(
        &fixture,
        ids.clone(),
        json!({"mode": "create", "new_category": "Brand New Tag"}),
        "channel",
    )
    .await?;

    assert_eq!(
        chunks(&queue, &fixture, "channel", "add"),
        [(ids, Some(tag_id("Brand New Tag").await?))]
    );
    assert_eq!(fixture.playlist_tags().await?, ["Brand New Tag"]);
    Ok(())
}

#[laravel::test]
async fn tags_each_item_with_its_own_group_in_original_mode(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let sports = fixture.channels(1, None, |_| Some("Sports")).await?;
    let news = fixture.channels(1, None, |_| Some("News")).await?;
    let zero = fixture.channels(1, None, |_| Some("0")).await?;
    let untagged = fixture.channels(1, None, |_| None).await?;
    let blank = fixture.channels(1, None, |_| Some("  ")).await?;

    add_items(
        &fixture,
        [
            sports.clone(),
            news.clone(),
            zero.clone(),
            untagged.clone(),
            blank.clone(),
        ]
        .concat(),
        json!({"mode": "original"}),
        "channel",
    )
    .await?;

    // A group literally named "0" still tags its items; unnamed and blank groups add untagged
    assert_eq!(
        chunks(&queue, &fixture, "channel", "add"),
        [
            (sports, Some(tag_id("Sports").await?)),
            (news, Some(tag_id("News").await?)),
            (zero, Some(tag_id("0").await?)),
            ([untagged, blank].concat(), None),
        ]
    );
    let mut tags = fixture.playlist_tags().await?;
    tags.sort();
    assert_eq!(tags, ["0", "News", "Sports"]);
    Ok(())
}

#[laravel::test]
async fn splits_a_selection_at_the_chunk_size(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let ids = fixture.channels(1200, None, |_| None).await?;

    add_items(
        &fixture,
        ids.clone(),
        json!({"mode": "select", "category": "Bulk Tag"}),
        "channel",
    )
    .await?;

    let chunks = chunks(&queue, &fixture, "channel", "add");
    assert_eq!(sizes(&chunks), [1000, 200]);
    assert_eq!(chunks.into_iter().flat_map(|(ids, _)| ids).collect::<Vec<_>>(), ids);
    Ok(())
}

#[laravel::test]
async fn buckets_interleaved_groups_across_the_whole_selection(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    // Alternating item by item, so every 1000-item slice holds both groups
    let ids = fixture
        .channels(1200, None, |index| Some(if index % 2 == 0 { "Sports" } else { "News" }))
        .await?;

    add_items(&fixture, ids, json!({"mode": "original"}), "channel").await?;

    // One chunk per group, not one per group per slice
    let chunks = chunks(&queue, &fixture, "channel", "add");
    assert_eq!(sizes(&chunks), [600, 600]);
    assert_eq!(
        chunks.iter().map(|(_, tag)| *tag).collect::<Vec<_>>(),
        [Some(tag_id("Sports").await?), Some(tag_id("News").await?)]
    );
    Ok(())
}

#[laravel::test]
async fn tags_series_with_their_category_in_original_mode(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let (_, series) = fixture.category_with_series("Drama", 1).await?;

    add_items(&fixture, series.clone(), json!({"mode": "original"}), "series").await?;

    let tag = tag_id("Drama").await?;
    assert_eq!(chunks(&queue, &fixture, "series", "add"), [(series, Some(tag))]);
    let (kind,): (String,) = db::table("tags")
        .select(["type"])
        .filter(db::col("id").eq(tag))
        .first()
        .await?
        .expect("the tag");
    assert_eq!(kind, format!("{}-category", fixture.uuid));
    Ok(())
}

#[laravel::test]
async fn notifies_an_empty_selection_without_a_batch(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;

    add_items(
        &fixture,
        Vec::new(),
        json!({"mode": "select", "category": "Bulk Tag"}),
        "channel",
    )
    .await?;

    queue.assert_not_pushed::<ProcessCustomPlaylistItems>();
    assert_eq!(
        bell(&fixture).await?,
        [(
            "success".to_owned(),
            "Items added to custom playlist".to_owned(),
            "The selected items have been added to the chosen custom playlist.".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn fails_for_a_deleted_custom_playlist(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    db::table("custom_playlists")
        .filter(db::col("id").eq(fixture.custom_playlist_id))
        .delete()
        .await?;

    let error = add_items(&fixture, vec![1], json!({"mode": "select"}), "channel")
        .await
        .expect_err("the playlist is gone");

    assert_eq!(
        error.to_string(),
        format!(
            "No query results for model [App\\Models\\CustomPlaylist] {}",
            fixture.custom_playlist_id
        )
    );
    queue.assert_not_pushed::<ProcessCustomPlaylistItems>();
    Ok(())
}

#[laravel::test]
async fn sends_each_operations_failure_to_the_bell(_app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let fixture = fixture().await?;

    notify_failed(Operation::AddItems, fixture.user_id, "Something went wrong").await?;
    notify_failed(Operation::AddGroups, fixture.user_id, "Groups went wrong").await?;
    notify_failed(Operation::Detach, fixture.user_id, "Detach went wrong").await?;

    let mut bell = bell(&fixture).await?;
    bell.sort();
    assert_eq!(
        bell,
        [
            (
                "danger".to_owned(),
                "Failed to add items to custom playlist".to_owned(),
                "Groups went wrong".to_owned()
            ),
            (
                "danger".to_owned(),
                "Failed to add items to custom playlist".to_owned(),
                "Something went wrong".to_owned()
            ),
            (
                "danger".to_owned(),
                "Failed to detach items from custom playlist".to_owned(),
                "Detach went wrong".to_owned()
            ),
        ]
    );
    let sent = broadcasts.broadcast_named("Illuminate\\Notifications\\Events\\BroadcastNotificationCreated");
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[0].payload["body"],
        json!("Please view your notifications for details.")
    );
    Ok(())
}

#[laravel::test]
async fn adds_a_groups_channels_untagged_or_under_the_selected_tag(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let group = fixture.group("Action Movies").await?;
    let channels = fixture.channels(3, Some(group), |_| None).await?;

    add_groups(&fixture, vec![group], json!({"mode": "select"}), "channel").await?;
    assert_eq!(chunks(&queue, &fixture, "channel", "add"), [(channels.clone(), None)]);

    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    add_groups(
        &fixture,
        vec![group],
        json!({"mode": "select", "category": "My Group Tag"}),
        "channel",
    )
    .await?;
    assert_eq!(
        chunks(&queue, &fixture, "channel", "add"),
        [(channels.clone(), Some(tag_id("My Group Tag").await?))]
    );

    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    add_groups(
        &fixture,
        vec![group],
        json!({"mode": "create", "new_category": "Brand New Tag"}),
        "channel",
    )
    .await?;
    assert_eq!(
        chunks(&queue, &fixture, "channel", "add"),
        [(channels, Some(tag_id("Brand New Tag").await?))]
    );
    let mut tags = fixture.playlist_tags().await?;
    tags.sort();
    assert_eq!(tags, ["Brand New Tag", "My Group Tag"]);
    Ok(())
}

#[laravel::test]
async fn tags_groups_with_their_display_names_in_original_mode(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let first = fixture.group("Group A").await?;
    let zero = fixture.group("0").await?;
    let first_channels = fixture.channels(1, Some(first), |_| None).await?;
    let zero_channels = fixture.channels(1, Some(zero), |_| None).await?;

    add_groups(
        &fixture,
        vec![first, zero, 99999],
        json!({"mode": "original"}),
        "channel",
    )
    .await?;

    // The display name, not name_internal; a group named "0" kept; a missing group skipped
    assert_eq!(
        chunks(&queue, &fixture, "channel", "add"),
        [
            (first_channels, Some(tag_id("Group A").await?)),
            (zero_channels, Some(tag_id("0").await?)),
        ]
    );
    Ok(())
}

#[laravel::test]
async fn adds_series_categories_under_their_names(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let (category, series) = fixture.category_with_series("My Drama Category", 2).await?;

    add_groups(&fixture, vec![category], json!({"mode": "original"}), "series").await?;

    assert_eq!(
        chunks(&queue, &fixture, "series", "add"),
        [(series, Some(tag_id("My Drama Category").await?))]
    );
    Ok(())
}

#[laravel::test]
async fn notifies_empty_or_missing_groups_without_a_batch(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let empty = fixture.group("Empty").await?;

    add_groups(&fixture, vec![empty, 99999], json!({"mode": "select"}), "channel").await?;

    queue.assert_not_pushed::<ProcessCustomPlaylistItems>();
    assert_eq!(bell(&fixture).await?.len(), 1);
    Ok(())
}

#[laravel::test]
async fn splits_a_large_group_at_the_chunk_size(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let group = fixture.group("Big Group").await?;
    let channels = fixture.channels(1200, Some(group), |_| None).await?;

    add_groups(&fixture, vec![group], json!({"mode": "original"}), "channel").await?;

    let chunks = chunks(&queue, &fixture, "channel", "add");
    assert_eq!(sizes(&chunks), [1000, 200]);
    assert_eq!(
        chunks.into_iter().flat_map(|(ids, _)| ids).collect::<Vec<_>>(),
        channels
    );
    assert_eq!(fixture.playlist_tags().await?, ["Big Group"]);
    Ok(())
}

#[laravel::test]
async fn detaches_channels_and_series_in_chunks(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let channels = fixture.channels(2500, None, |_| None).await?;

    detach(&fixture, channels.clone(), "channel").await?;

    let chunks_sent = chunks(&queue, &fixture, "channel", "detach");
    assert_eq!(sizes(&chunks_sent), [1000, 1000, 500]);
    assert!(chunks_sent.iter().all(|(_, tag)| tag.is_none()));
    assert_eq!(
        chunks_sent.into_iter().flat_map(|(ids, _)| ids).collect::<Vec<_>>(),
        channels
    );
    let batch = &queue.pushed::<ProcessCustomPlaylistItems>()[0];
    assert_eq!(
        batch.job().context["completedTitle"],
        json!("Items detached from custom playlist")
    );

    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let (_, series) = fixture.category_with_series("Drama", 1).await?;
    detach(&fixture, series.clone(), "series").await?;
    assert_eq!(chunks(&queue, &fixture, "series", "detach"), [(series, None)]);
    Ok(())
}

#[laravel::test]
async fn stores_a_new_tags_name_as_eloquents_array_cast_does(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    let fixture = fixture().await?;
    let ids = fixture.channels(1, None, |_| Some("FR | Français / Ñoño")).await?;

    add_items(&fixture, ids, json!({"mode": "original"}), "channel").await?;

    // `Tag::findOrCreate()` creates through the `array` cast: non-ASCII and `/` escaped. The
    // slug goes through HasSlug's `setTranslation()`, unescaped
    let (name, slug): (String, String) = db::table("tags")
        .select([
            db::raw!("name::text").alias("name"),
            db::raw!("slug::text").alias("slug"),
        ])
        .first()
        .await?
        .expect("the tag");
    assert_eq!(name, r#"{"en":"FR | Fran\u00e7ais \/ \u00d1o\u00f1o"}"#);
    assert_eq!(slug, r#"{"en":"fr-francais-nono"}"#);
    Ok(())
}
