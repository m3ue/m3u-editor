//! The chunk batch the custom playlist add and detach jobs queue (`items::run()` and
//! `items::finish()`): the pivot rows and tags it writes and removes, and its notification. The
//! jobs that build it are `custom_playlist_items`', and a processing run's sorts `renumbering`'s.

use app::custom_playlist::items::Request;
use app::jobs::{AddItemsToCustomPlaylist, DetachItemsFromCustomPlaylist, ProcessCustomPlaylistItems};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

const CHANNEL: &str = "App\\Models\\Channel";
const SERIES: &str = "App\\Models\\Series";

struct Library {
    user_id: i64,
    playlist_id: i64,
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn library() -> laravel::Result<Library> {
    let user_id = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.test")
            .set("password", "secret"),
    )
    .await?;
    let playlist_id = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", user_id),
    )
    .await?;
    Ok(Library { user_id, playlist_id })
}

impl Library {
    async fn custom_playlist(&self, name: &str) -> laravel::Result<i64> {
        insert(
            "custom_playlists",
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", self.user_id),
        )
        .await
    }

    /// A channel and a series with the same id.
    async fn pair(&self, id: i64) -> laravel::Result<()> {
        insert(
            "channels",
            Values::new()
                .set("id", id)
                .set("title", format!("Channel {id}"))
                .set("group", "News")
                .set("user_id", self.user_id)
                .set("playlist_id", self.playlist_id),
        )
        .await?;
        insert(
            "series",
            Values::new()
                .set("id", id)
                .set("name", format!("Show {id}"))
                .set("import_batch_no", "import")
                .set("user_id", self.user_id)
                .set("playlist_id", self.playlist_id),
        )
        .await?;
        Ok(())
    }

    fn request(&self, custom_playlist_id: i64, ids: &[i64], data: Value, kind: &str) -> Request {
        Request {
            user_id: self.user_id,
            custom_playlist_id,
            ids: ids.to_vec(),
            data,
            r#type: kind.into(),
        }
    }

    /// Adds the items under the tag `name`, or untagged, and runs the batch.
    async fn add(&self, custom: i64, ids: &[i64], name: Option<&str>, kind: &str) -> laravel::Result<()> {
        let _broadcasts = broadcast::fake();
        let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
        AddItemsToCustomPlaylist {
            request: self.request(custom, ids, json!({"mode": "create", "new_category": name}), kind),
        }
        .dispatch_sync()
        .await?;
        run_batch(&queue).await
    }

    async fn detach(&self, custom: i64, ids: &[i64], kind: &str) -> laravel::Result<()> {
        let _broadcasts = broadcast::fake();
        let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
        DetachItemsFromCustomPlaylist {
            request: self.request(custom, ids, Value::Null, kind),
        }
        .dispatch_sync()
        .await?;
        run_batch(&queue).await
    }
}

async fn run_batch(queue: &queue::QueueFake) -> laravel::Result<()> {
    let pushed = queue.pushed::<ProcessCustomPlaylistItems>();
    let batch = pushed[0].job();
    // The test's fake keeps the batch from running
    let _running = queue::fake().except::<ProcessCustomPlaylistItems>();
    ProcessCustomPlaylistItems {
        options: batch.options.clone(),
        context: batch.context.clone(),
    }
    .dispatch_sync()
    .await
}

/// A custom playlist's channels (or series).
async fn items(custom: i64, kind: &str) -> laravel::Result<Vec<i64>> {
    let (pivot, key) = if kind == "series" {
        ("series_custom_playlist", "series_id")
    } else {
        ("channel_custom_playlist", "channel_id")
    };
    db::table(pivot)
        .filter(col("custom_playlist_id").eq(custom))
        .order_by(col(key).asc())
        .pluck::<i64>(key)
        .await
}

/// An item's tags, of every custom playlist.
async fn tags(morph: &str, id: i64) -> laravel::Result<Vec<String>> {
    let tags: Vec<(String,)> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_type").eq(morph) & col("taggables.taggable_id").eq(id))
        .order_by(col("tags.id").asc())
        .select([db::raw!("tags.name::json->>'en'").alias("name")])
        .get()
        .await?;
    Ok(tags.into_iter().map(|(name,)| name).collect())
}

#[laravel::test]
async fn added_items_join_under_one_tag(_app: Application) -> laravel::Result<()> {
    let library = library().await?;
    let favorites = library.custom_playlist("Favorites").await?;
    let kids = library.custom_playlist("Kids").await?;
    for id in [901, 902] {
        library.pair(id).await?;
    }
    library.add(kids, &[901], Some("Cartoons"), "channel").await?;
    library.add(favorites, &[901], Some("First"), "channel").await?;
    db::table("channel_custom_playlist")
        .filter(col("custom_playlist_id").eq(favorites))
        .update(Values::new().set("channel_number", 5))
        .await?;

    library.add(favorites, &[901, 902], Some("Second"), "channel").await?;

    assert_eq!(items(favorites, "channel").await?, [901, 902]);
    // Moved to the new tag here, still under the other custom playlist's
    assert_eq!(tags(CHANNEL, 901).await?, ["Cartoons", "Second"]);
    assert_eq!(tags(CHANNEL, 902).await?, ["Second"]);
    // One already in it keeps its number
    let number = db::table("channel_custom_playlist")
        .filter(col("custom_playlist_id").eq(favorites) & col("channel_id").eq(901))
        .value::<Option<i32>>("channel_number")
        .await?;
    assert_eq!(number, Some(Some(5)));
    // The series with the same ids aren't touched
    assert_eq!(items(favorites, "series").await?, Vec::<i64>::new());
    assert_eq!(tags(SERIES, 901).await?, Vec::<String>::new());

    // Added again without a tag, they keep the one they have
    library.add(favorites, &[901], None, "channel").await?;
    assert_eq!(tags(CHANNEL, 901).await?, ["Cartoons", "Second"]);

    library.add(favorites, &[902], Some("Shows"), "series").await?;
    assert_eq!(items(favorites, "series").await?, [902]);
    assert_eq!(tags(SERIES, 902).await?, ["Shows"]);
    assert_eq!(tags(CHANNEL, 902).await?, ["Second"]);
    Ok(())
}

#[laravel::test]
async fn detached_items_leave_only_that_custom_playlist(_app: Application) -> laravel::Result<()> {
    let library = library().await?;
    let favorites = library.custom_playlist("Favorites").await?;
    let kids = library.custom_playlist("Kids").await?;
    for id in [901, 902] {
        library.pair(id).await?;
    }
    for (custom, tag) in [(favorites, "News"), (kids, "Cartoons")] {
        for kind in ["channel", "series"] {
            library.add(custom, &[901, 902], Some(tag), kind).await?;
        }
    }

    library.detach(favorites, &[901], "channel").await?;

    assert_eq!(items(favorites, "channel").await?, [902]);
    assert_eq!(tags(CHANNEL, 901).await?, ["Cartoons"]);
    assert_eq!(tags(CHANNEL, 902).await?, ["News", "Cartoons"]);
    assert_eq!(items(kids, "channel").await?, [901, 902]);
    assert_eq!(items(favorites, "series").await?, [901, 902]);
    assert_eq!(tags(SERIES, 901).await?, ["News", "Cartoons"]);

    library.detach(favorites, &[901, 902], "series").await?;
    assert_eq!(items(favorites, "series").await?, Vec::<i64>::new());
    assert_eq!(items(kids, "series").await?, [901, 902]);
    assert_eq!(tags(SERIES, 901).await?, ["Cartoons"]);
    assert_eq!(items(favorites, "channel").await?, [902]);
    Ok(())
}

#[laravel::test]
async fn a_selection_past_one_chunk_is_added_whole(_app: Application) -> laravel::Result<()> {
    let library = library().await?;
    let favorites = library.custom_playlist("Favorites").await?;
    let mut ids = Vec::new();
    for id in 1..=1100 {
        ids.push(
            insert(
                "channels",
                Values::new()
                    .set("title", format!("Channel {id}"))
                    .set("user_id", library.user_id)
                    .set("playlist_id", library.playlist_id),
            )
            .await?,
        );
    }

    library.add(favorites, &ids, Some("All"), "channel").await?;

    assert_eq!(items(favorites, "channel").await?, ids);
    let tagged = db::table("taggables")
        .filter(col("taggable_type").eq(CHANNEL))
        .count()
        .await?;
    assert_eq!(tagged, 1100);
    let bell: Vec<(String,)> = db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(library.user_id))
        .get()
        .await?;
    assert_eq!(bell, [("Items added to custom playlist".to_owned(),)]);

    library.detach(favorites, &ids, "channel").await?;
    assert_eq!(items(favorites, "channel").await?, Vec::<i64>::new());
    Ok(())
}

#[laravel::test]
async fn a_custom_playlist_deleted_meanwhile_gets_nothing(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let library = library().await?;
    let favorites = library.custom_playlist("Favorites").await?;
    library.pair(901).await?;
    let queue = queue::fake().only::<ProcessCustomPlaylistItems>();
    AddItemsToCustomPlaylist {
        request: library.request(favorites, &[901], json!({"mode": "original"}), "channel"),
    }
    .dispatch_sync()
    .await?;
    db::table("custom_playlists")
        .filter(col("id").eq(favorites))
        .delete()
        .await?;

    run_batch(&queue).await?;

    assert_eq!(items(favorites, "channel").await?, Vec::<i64>::new());
    assert_eq!(tags(CHANNEL, 901).await?, Vec::<String>::new());
    Ok(())
}
