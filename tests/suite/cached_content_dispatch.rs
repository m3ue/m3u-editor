//! A dynamic group's auto-cache (the editor's `QueueDynamicGroupCacheDownloads`, now
//! `QueueDynamicGroupCacheDownloads` and `media::cached_content_dispatch`): group-managed rows
//! queued top-ranked first and linked to the group, the latest season of each series, copies
//! already cached or queued left alone, members on the media server skipped, Never expire rules
//! keeping their files, and new titles sent to a caching Radarr or Sonarr instead. Playback
//! prefetch (`prefetchUpcomingEpisodes()`) queues the episodes after a played one the same way,
//! and Cache Now a user's picks, as manual rows.

use app::jobs::{CacheNow, DownloadCachedContentFile, QueueCachedContentDownloads, QueueDynamicGroupCacheDownloads};
use app::media::cached_content_dispatch::{
    self, Counts, Dispatched, Pick, cache_playlist, dispatch_for_dynamic_group, prefetch_upcoming_episodes,
};
use app::support::{app_time, storage};
use laravel::crypt;
use laravel::db::{self, Json, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// A provider playlist with one dynamic group and its rule.
struct Group {
    id: i64,
    playlist_id: i64,
    user_id: i64,
}

impl Group {
    /// A `type` (vod or series) group whose rule takes `rule` on top of the defaults, with
    /// caching on in the settings.
    async fn new(kind: &str, rule: Value) -> laravel::Result<Self> {
        enable_cache(true).await?;
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "owner")
                    .set("email", laravel::str::uuid().to_string() + "@example.test")
                    .set("password", "secret")
                    // A `.test` server may resolve to a private address, which only an admin's may use
                    .set("is_admin", true),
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
        let group = Self {
            id: 0,
            playlist_id,
            user_id,
        };
        let id = group.add_rule(kind, "Trending Now", rule).await?;
        Ok(Self { id, ..group })
    }

    /// Another rule and its group on the same playlist.
    async fn add_rule(&self, kind: &str, name: &str, overrides: Value) -> laravel::Result<i64> {
        let mut rule = json!({
            "enabled": true,
            "type": kind,
            "source": "trending",
            "name": name,
            "tmdb_params": [],
        });
        for (key, value) in overrides.as_object().cloned().unwrap_or_default() {
            rule[key] = value;
        }
        let config: Option<Value> = db::table("playlists")
            .filter(col("id").eq(self.playlist_id))
            .value::<Option<Value>>("dynamic_groups_config")
            .await?
            .flatten();
        let mut rules = config.and_then(|config| config.as_array().cloned()).unwrap_or_default();
        rules.push(rule);
        self.playlist(Values::new().set("dynamic_groups_config", Json(Value::Array(rules))))
            .await?;
        db::table("dynamic_groups")
            .insert_get_id(
                Values::new()
                    .set("playlist_id", self.playlist_id)
                    .set("user_id", self.user_id)
                    .set("type", kind)
                    .set("source", "trending")
                    .set("name", name),
                "id",
            )
            .await
    }

    async fn playlist(&self, values: Values) -> laravel::Result<()> {
        db::table("playlists")
            .filter(col("id").eq(self.playlist_id))
            .update(values)
            .await?;
        Ok(())
    }

    /// An enabled VOD movie with a cacheable URL, TMDB id `100 + n`.
    async fn channel(&self, n: i64, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                overrides(
                    Values::new()
                        .set("user_id", self.user_id)
                        .set("playlist_id", self.playlist_id)
                        .set("title", format!("Movie {n}"))
                        .set("is_vod", true)
                        .set("enabled", true)
                        .set("tmdb_id", (100 + n).to_string())
                        .set("url", format!("https://provider.example.com/movie/{n}.mkv")),
                ),
                "id",
            )
            .await
    }

    async fn series(&self, tvdb_id: Option<&str>) -> laravel::Result<i64> {
        db::table("series")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("name", "Show")
                    .set("import_batch_no", "batch")
                    .set("enabled", true)
                    .set("tvdb_id", tvdb_id),
                "id",
            )
            .await
    }

    async fn episode(&self, series_id: i64, season: i32, number: i32) -> laravel::Result<i64> {
        let season_id: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", format!("Season {season}"))
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id),
                "id",
            )
            .await?;
        db::table("episodes")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id)
                    .set("season_id", season_id)
                    .set("import_batch_no", "batch")
                    .set("enabled", true)
                    .set("season", season)
                    .set("episode_num", number)
                    .set("title", format!("Episode {number}"))
                    .set(
                        "url",
                        format!("https://provider.example.com/{series_id}/s{season}e{number}.mkv"),
                    ),
                "id",
            )
            .await
    }

    /// A member of group `group_id` at TMDB rank `position`.
    async fn attach(group_id: i64, item_type: &str, item_id: i64, position: i32) -> laravel::Result<()> {
        db::table("dynamic_group_items")
            .insert(
                Values::new()
                    .set("dynamic_group_id", group_id)
                    .set("item_type", format!("App\\Models\\{item_type}"))
                    .set("item_id", item_id)
                    .set("position", position),
            )
            .await?;
        Ok(())
    }

    /// A cached row for channel `channel_id`, with `overrides`.
    async fn file(&self, channel_id: i64, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        db::table("cached_content_files")
            .insert_get_id(
                overrides(
                    Values::new()
                        .set("uuid", laravel::str::uuid().to_string())
                        .set("user_id", self.user_id)
                        .set("playlist_id", self.playlist_id)
                        .set("cacheable_type", "App\\Models\\Channel")
                        .set("cacheable_id", channel_id)
                        .set("content_type", "movie")
                        .set("content_fingerprint", format!("movie:{channel_id}"))
                        .set("status", "pending"),
                ),
                "id",
            )
            .await
    }

    /// A Completed row whose file is on the cache disk.
    async fn cached_file(&self, channel_id: i64, managed_by: Option<&str>) -> laravel::Result<i64> {
        let path = format!("{}/{}.mkv", self.playlist_id, laravel::str::uuid());
        let root = storage::disk_root("cache").expect("the cache disk");
        std::fs::create_dir_all(root.join(self.playlist_id.to_string()))?;
        std::fs::write(root.join(&path), b"bytes")?;
        self.file(channel_id, move |values| {
            values
                .set("status", "completed")
                .set("file_path", path)
                .set("managed_by", managed_by)
        })
        .await
    }

    async fn dispatch(&self) -> laravel::Result<Counts> {
        dispatch_group(self.id).await
    }
}

async fn dispatch_group(group_id: i64) -> laravel::Result<Counts> {
    Ok(dispatch_for_dynamic_group(group_id, &app_time::timezone(None))
        .await?
        .expect("the group"))
}

async fn enable_cache(enabled: bool) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("enable_cache"))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "enable_cache")
                    .set("payload", Json(json!(enabled))),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

/// The group links of a file: `(group id, dropped)`.
async fn links(file_id: i64) -> laravel::Result<Vec<(i64, bool)>> {
    let rows: Vec<(i64, Option<laravel::time::civil::DateTime>)> = db::table("cached_content_file_dynamic_groups")
        .select(["dynamic_group_id", "dropped_at"])
        .filter(col("cached_content_file_id").eq(file_id))
        .order_by(col("dynamic_group_id").asc())
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|(group, dropped)| (group, dropped.is_some()))
        .collect())
}

async fn link(file_id: i64, group_id: i64, dropped: bool) -> laravel::Result<()> {
    let dropped_at = dropped.then(|| app_time::column(app_time::instant(), &app_time::timezone(None)));
    db::table("cached_content_file_dynamic_groups")
        .insert(
            Values::new()
                .set("cached_content_file_id", file_id)
                .set("dynamic_group_id", group_id)
                .set("dropped_at", dropped_at),
        )
        .await?;
    Ok(())
}

/// The cached rows: `(cacheable id, status, managed_by, source)`, by id.
async fn files() -> laravel::Result<Vec<(i64, String, Option<String>, String)>> {
    db::table("cached_content_files")
        .select(["cacheable_id", "status", "managed_by", "source"])
        .order_by(col("id").asc())
        .get()
        .await
}

async fn managed_by(file_id: i64) -> laravel::Result<Option<String>> {
    Ok(db::table("cached_content_files")
        .filter(col("id").eq(file_id))
        .value::<Option<String>>("managed_by")
        .await?
        .flatten())
}

/// Give movie `channel_id` an eligible match on an enabled Emby server: a media playlist's
/// enabled movie with the same TMDB id.
async fn match_to_media(group: &Group, channel_id: i64) -> laravel::Result<()> {
    let media_playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Media")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", group.user_id),
            "id",
        )
        .await?;
    let media_channel: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("user_id", group.user_id)
                .set("playlist_id", media_playlist)
                .set("is_vod", true)
                .set("enabled", true)
                .set("url", "https://media.example.com/local.mkv"),
            "id",
        )
        .await?;
    let integration: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "Emby")
                .set("type", "emby")
                .set("enabled", true)
                .set("user_id", group.user_id)
                .set("playlist_id", media_playlist),
            "id",
        )
        .await?;
    db::table("media_source_matches")
        .insert(
            Values::new()
                .set("playlist_id", group.playlist_id)
                .set("media_server_integration_id", integration)
                .set("channel_id", channel_id)
                .set("media_channel_id", media_channel)
                .set("match_key", "tmdb:101"),
        )
        .await?;
    Ok(())
}

/// A caching Radarr or Sonarr for the group's owner, on a playlist that prefers media server
/// sources.
async fn arr(group: &Group, kind: &str, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
    group
        .playlist(Values::new().set("prefer_media_server_sources", true))
        .await?;
    db::table("arr_integrations")
        .insert_get_id(
            overrides(
                Values::new()
                    .set("name", kind)
                    .set("type", kind)
                    .set("url", format!("http://{kind}.test"))
                    .set("api_key", crypt::encrypt_string("arr-key")?)
                    .set("user_id", group.user_id)
                    .set("enabled", true)
                    .set("cache_enabled", true)
                    .set("quality_profile_id", 1)
                    .set("root_folder_path", "/media"),
            ),
            "id",
        )
        .await
}

/// Radarr's lookup for TMDB `tmdb_id`, in its library as `library_id` when given.
fn movie_lookup(tmdb_id: i64, library_id: Option<i64>) -> Value {
    let mut movie = json!({
        "tmdbId": tmdb_id,
        "title": "Fight Club",
        "titleSlug": format!("fight-club-{tmdb_id}"),
        "images": [],
    });
    if let Some(id) = library_id {
        movie["id"] = json!(id);
    }
    json!([movie])
}

/// Sonarr's lookup for TVDB 81189 with seasons 0 to 2.
fn series_lookup(library_id: Option<i64>) -> Value {
    let mut series = json!({
        "tvdbId": 81189,
        "title": "Breaking Bad",
        "titleSlug": "breaking-bad",
        "seasons": [
            {"seasonNumber": 0, "monitored": false},
            {"seasonNumber": 1, "monitored": false},
            {"seasonNumber": 2, "monitored": false},
        ],
    });
    if let Some(id) = library_id {
        series["id"] = json!(id);
    }
    json!([series])
}

/// The tracked cleanup movies: `(integration, tmdb id, arr movie id)`.
async fn tracked_movies() -> laravel::Result<Vec<(i64, i32, i32)>> {
    db::table("arr_cache_movies")
        .select(["arr_integration_id", "tmdb_id", "arr_movie_id"])
        .get()
        .await
}

/// A new row: `(id, managed_by, content_type, tmdb_id, content_fingerprint)`.
type NewRow = (i64, Option<String>, String, Option<String>, String);

/// An episode's row: `(cacheable id, type, season, episode, title, content_fingerprint)`.
type EpisodeRow = (i64, String, Option<i32>, Option<i32>, Option<String>, String);

// --- dispatchForDynamicGroup() ---

#[laravel::test]
async fn queues_one_group_managed_download_per_member_and_links_the_group(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    Group::attach(group.id, "Channel", group.channel(1, |values| values).await?, 0).await?;
    Group::attach(group.id, "Channel", group.channel(2, |values| values).await?, 1).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::Queued), 2);
    let pushed = queue.pushed::<DownloadCachedContentFile>();
    assert_eq!(pushed.len(), 2);
    assert!(pushed[0].queue().ends_with("-cache"));
    let rows: Vec<NewRow> = db::table("cached_content_files")
        .select(["id", "managed_by", "content_type", "tmdb_id", "content_fingerprint"])
        .order_by(col("id").asc())
        .get()
        .await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(pushed[0].job().cached_content_file_id, rows[0].0);
    assert_eq!(rows[0].1.as_deref(), Some("dynamic_group"));
    assert_eq!(rows[0].2, "movie");
    assert_eq!(rows[0].3.as_deref(), Some("101"));
    assert_eq!(rows[0].4, "movie:101::::");
    for row in &rows {
        assert_eq!(links(row.0).await?, vec![(group.id, false)]);
    }
    Ok(())
}

#[laravel::test]
async fn queues_nothing_when_caching_is_off_on_the_rule_the_rule_is_disabled_or_caching_is_off(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({})).await?;
    Group::attach(group.id, "Channel", group.channel(1, |values| values).await?, 0).await?;
    assert_eq!(group.dispatch().await?.get(Dispatched::Queued), 0);

    let disabled = Group::new("vod", json!({"enabled": false, "cache_enabled": true})).await?;
    Group::attach(disabled.id, "Channel", disabled.channel(2, |values| values).await?, 0).await?;
    assert_eq!(disabled.dispatch().await?.get(Dispatched::Queued), 0);

    let switched_off = Group::new("vod", json!({"cache_enabled": true})).await?;
    enable_cache(false).await?;
    Group::attach(
        switched_off.id,
        "Channel",
        switched_off.channel(3, |values| values).await?,
        0,
    )
    .await?;
    assert_eq!(switched_off.dispatch().await?.get(Dispatched::Queued), 0);

    assert!(files().await?.is_empty());
    assert!(
        dispatch_for_dynamic_group(999_999, &app_time::timezone(None))
            .await?
            .is_none()
    );
    Ok(())
}

#[laravel::test]
async fn caps_members_at_cache_max_items_in_rank_order_skipping_disabled_members(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true, "cache_max_items": 2})).await?;
    let top = group.channel(1, |values| values).await?;
    let disabled = group.channel(2, |values| values.set("enabled", false)).await?;
    let second = group.channel(3, |values| values).await?;
    let third = group.channel(4, |values| values).await?;
    // Attached out of order: rank wins
    Group::attach(group.id, "Channel", third, 3).await?;
    Group::attach(group.id, "Channel", second, 2).await?;
    Group::attach(group.id, "Channel", disabled, 1).await?;
    Group::attach(group.id, "Channel", top, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::Queued), 2);
    let cached: Vec<i64> = files().await?.into_iter().map(|row| row.0).collect();
    assert_eq!(cached, vec![top, second]);
    Ok(())
}

#[laravel::test]
async fn caches_only_the_latest_season_of_each_member_series(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("series", json!({"cache_enabled": true})).await?;
    let series = group.series(None).await?;
    group.episode(series, 1, 1).await?;
    group.episode(series, 1, 2).await?;
    let latest = group.episode(series, 2, 1).await?;
    Group::attach(group.id, "Series", series, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::Queued), 1);
    let rows: Vec<EpisodeRow> = db::table("cached_content_files")
        .select([
            "cacheable_id",
            "cacheable_type",
            "season_number",
            "episode_number",
            "title",
            "content_fingerprint",
        ])
        .get()
        .await?;
    assert_eq!(
        rows,
        vec![(
            latest,
            "App\\Models\\Episode".to_owned(),
            Some(2),
            Some(1),
            Some("Show - S02E01 - Episode 1".to_owned()),
            format!("episode:::2:1::ep{latest}"),
        )]
    );
    Ok(())
}

#[laravel::test]
async fn does_not_link_a_manual_cached_file(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let channel = group.channel(1, |values| values).await?;
    let file = group.cached_file(channel, None).await?;
    Group::attach(group.id, "Channel", channel, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::AlreadyCached), 1);
    assert!(links(file).await?.is_empty());
    assert_eq!(managed_by(file).await?, None);
    Ok(())
}

#[laravel::test]
async fn takes_over_a_playback_prefetched_file_and_links_the_group(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let channel = group.channel(1, |values| values).await?;
    let file = group.cached_file(channel, Some("playback_prefetch")).await?;
    Group::attach(group.id, "Channel", channel, 0).await?;

    group.dispatch().await?;

    assert_eq!(managed_by(file).await?.as_deref(), Some("dynamic_group"));
    assert_eq!(links(file).await?, vec![(group.id, false)]);
    Ok(())
}

#[laravel::test]
async fn clears_dropped_at_when_a_member_returns_to_the_group(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true, "cache_keep_days": 7})).await?;
    let channel = group.channel(1, |values| values).await?;
    Group::attach(group.id, "Channel", channel, 0).await?;
    let file = group.cached_file(channel, Some("dynamic_group")).await?;
    link(file, group.id, true).await?;

    group.dispatch().await?;

    assert_eq!(links(file).await?, vec![(group.id, false)]);
    Ok(())
}

#[laravel::test]
async fn leaves_a_failed_group_managed_row_alone(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let channel = group.channel(1, |values| values).await?;
    group
        .file(channel, |values| {
            values.set("status", "failed").set("managed_by", "dynamic_group")
        })
        .await?;
    Group::attach(group.id, "Channel", channel, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::Queued), 0);
    assert_eq!(counts.get(Dispatched::Unavailable), 1);
    assert!(queue.pushed::<DownloadCachedContentFile>().is_empty());
    Ok(())
}

#[laravel::test]
async fn requeues_a_completed_row_whose_file_is_missing(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let channel = group.channel(1, |values| values).await?;
    let file = group
        .file(channel, |values| {
            values
                .set("status", "completed")
                .set("managed_by", "dynamic_group")
                .set("file_path", "gone/missing.mkv")
                .set("failure_count", 2)
                .set("last_error_message", "earlier")
        })
        .await?;
    Group::attach(group.id, "Channel", channel, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::Queued), 1);
    let row: (String, Option<String>, i32, Option<String>) = db::table("cached_content_files")
        .select(["status", "file_path", "failure_count", "last_error_message"])
        .filter(col("id").eq(file))
        .first()
        .await?
        .expect("the row");
    assert_eq!(row, ("pending".to_owned(), None, 0, None));
    assert_eq!(
        queue.pushed::<DownloadCachedContentFile>()[0]
            .job()
            .cached_content_file_id,
        file
    );
    Ok(())
}

#[laravel::test]
async fn keeps_files_a_never_expire_rule_caches_including_ones_it_cached_earlier(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true, "cache_never_expire": true})).await?;
    let new = group.channel(1, |values| values).await?;
    let earlier = group.channel(2, |values| values).await?;
    Group::attach(group.id, "Channel", new, 0).await?;
    Group::attach(group.id, "Channel", earlier, 1).await?;
    let earlier_file = group.cached_file(earlier, Some("dynamic_group")).await?;
    link(earlier_file, group.id, false).await?;

    group.dispatch().await?;

    let rows = files().await?;
    assert!(rows.iter().all(|row| row.2.is_none()), "{rows:?}");
    assert_eq!(rows.len(), 2);
    Ok(())
}

// --- local media wins ---

#[laravel::test]
async fn skips_a_member_on_the_media_server_and_drops_a_copy_cached_before_the_match(
    _app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    group
        .playlist(Values::new().set("prefer_media_server_sources", true))
        .await?;
    let matched = group.channel(1, |values| values).await?;
    let earlier = group.channel(2, |values| values).await?;
    Group::attach(group.id, "Channel", matched, 0).await?;
    Group::attach(group.id, "Channel", earlier, 1).await?;
    match_to_media(&group, matched).await?;
    match_to_media(&group, earlier).await?;
    let earlier_file = group.cached_file(earlier, Some("dynamic_group")).await?;
    link(earlier_file, group.id, false).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts, Counts::default());
    assert_eq!(files().await?.len(), 1);
    assert_eq!(links(earlier_file).await?, vec![(group.id, true)]);
    assert!(queue.pushed::<DownloadCachedContentFile>().is_empty());
    Ok(())
}

#[laravel::test]
async fn still_queues_a_matched_member_when_the_playlist_does_not_prefer_media_sources(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let matched = group.channel(1, |values| values).await?;
    Group::attach(group.id, "Channel", matched, 0).await?;
    match_to_media(&group, matched).await?;

    assert_eq!(group.dispatch().await?.get(Dispatched::Queued), 1);
    Ok(())
}

// --- Radarr and Sonarr ---

#[laravel::test]
async fn sends_group_movies_to_radarr_and_tracks_them_for_cleanup(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake()
        .with("radarr.test/api/v3/movie/lookup*", movie_lookup(550, None))
        .with("radarr.test/api/v3/movie", json!({"id": 7}));
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let radarr = arr(&group, "radarr", |values| values.set("cache_cleanup", true)).await?;
    let channel = group.channel(1, |values| values.set("tmdb_id", "550")).await?;
    Group::attach(group.id, "Channel", channel, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::SentToArr), 1);
    assert!(files().await?.is_empty());
    assert!(queue.pushed::<DownloadCachedContentFile>().is_empty());
    assert_eq!(tracked_movies().await?, vec![(radarr, 550, 7)]);
    http.assert_sent(|request| {
        request.method() == "GET" && request.url() == "http://radarr.test/api/v3/movie/lookup?term=tmdb%3A550"
    });
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "POST"
            && request.header("X-Api-Key") == Some("arr-key")
            && body["tmdbId"] == json!(550)
            && body["titleSlug"] == json!("fight-club-550")
            && body["qualityProfileId"] == json!(1)
            && body["rootFolderPath"] == json!("/media")
            && body["addOptions"]["searchForMovie"] == json!(true)
    });
    Ok(())
}

#[laravel::test]
async fn tracks_nothing_while_cleanup_is_off_or_for_a_never_expire_rule(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake()
        .with("radarr.test/api/v3/movie/lookup*", movie_lookup(550, None))
        .with("radarr.test/api/v3/movie", json!({"id": 7}));
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    let radarr = arr(&group, "radarr", |values| values).await?;
    let channel = group.channel(1, |values| values.set("tmdb_id", "550")).await?;
    Group::attach(group.id, "Channel", channel, 0).await?;
    group.dispatch().await?;
    assert!(tracked_movies().await?.is_empty());

    // A Never expire rule: added, then kept out of cleanup like Cache Now
    db::table("arr_integrations")
        .filter(col("id").eq(radarr))
        .update(Values::new().set("cache_cleanup", true))
        .await?;
    let never = group
        .add_rule(
            "vod",
            "Forever",
            json!({"cache_enabled": true, "cache_never_expire": true}),
        )
        .await?;
    Group::attach(never, "Channel", channel, 0).await?;
    assert_eq!(dispatch_group(never).await?.get(Dispatched::SentToArr), 1);

    assert_eq!(
        http.recorded()
            .iter()
            .filter(|(request, _)| request.method() == "POST")
            .count(),
        2
    );
    assert!(tracked_movies().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn leaves_a_movie_radarr_already_has_to_radarr(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake().with("radarr.test/api/v3/movie/lookup*", movie_lookup(550, Some(7)));
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    arr(&group, "radarr", |values| {
        values.set("cache_cleanup", true).set("cache_failback", true)
    })
    .await?;
    let channel = group.channel(1, |values| values.set("tmdb_id", "550")).await?;
    Group::attach(group.id, "Channel", channel, 0).await?;

    assert_eq!(group.dispatch().await?.get(Dispatched::InArrLibrary), 1);
    assert!(files().await?.is_empty());
    assert!(tracked_movies().await?.is_empty());
    assert!(!http.recorded().iter().any(|(request, _)| request.method() == "POST"));
    Ok(())
}

#[laravel::test]
async fn falls_back_to_the_provider_when_radarr_is_unreachable_and_stops_asking_it(
    _app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = asked.clone();
    let _http = client::fake().with("radarr.test/*", move |request: &client::Request| {
        seen.lock().unwrap().push(request.url().to_owned());
        client::failed_connection()
    });
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    arr(&group, "radarr", |values| values).await?;
    Group::attach(
        group.id,
        "Channel",
        group.channel(1, |values| values.set("tmdb_id", "550")).await?,
        0,
    )
    .await?;
    Group::attach(
        group.id,
        "Channel",
        group.channel(2, |values| values.set("tmdb_id", "551")).await?,
        1,
    )
    .await?;

    assert_eq!(group.dispatch().await?.get(Dispatched::Queued), 2);
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 2);
    let terms = asked.lock().unwrap().clone();
    assert!(terms.iter().any(|url| url.ends_with("term=tmdb%3A550")), "{terms:?}");
    assert!(!terms.iter().any(|url| url.ends_with("term=tmdb%3A551")), "{terms:?}");
    Ok(())
}

#[laravel::test]
async fn falls_back_to_the_provider_when_radarr_rejects_the_add(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = client::fake()
        .with("radarr.test/api/v3/movie/lookup*", movie_lookup(550, None))
        .with(
            "radarr.test/api/v3/movie",
            client::response()
                .status(400)
                .json(json!({"message": "Root folder missing"})),
        );
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    arr(&group, "radarr", |values| values).await?;
    Group::attach(
        group.id,
        "Channel",
        group.channel(1, |values| values.set("tmdb_id", "550")).await?,
        0,
    )
    .await?;

    assert_eq!(group.dispatch().await?.get(Dispatched::Queued), 1);
    assert_eq!(files().await?[0].3, "provider");
    Ok(())
}

#[laravel::test]
async fn counts_a_rejected_add_as_sent_when_another_run_just_added_the_movie(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = client::fake()
        .with(
            "radarr.test/api/v3/movie/lookup*",
            client::sequence()
                .push(movie_lookup(550, None))
                .push(movie_lookup(550, Some(7))),
        )
        .with(
            "radarr.test/api/v3/movie",
            client::response()
                .status(400)
                .json(json!({"message": "This movie has already been added"})),
        );
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    arr(&group, "radarr", |values| values).await?;
    Group::attach(
        group.id,
        "Channel",
        group.channel(1, |values| values.set("tmdb_id", "550")).await?,
        0,
    )
    .await?;

    assert_eq!(group.dispatch().await?.get(Dispatched::SentToArr), 1);
    assert!(files().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn sends_to_the_caching_default_instance_else_the_oldest(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake()
        .with("*/api/v3/movie/lookup*", movie_lookup(550, None))
        .with("*/api/v3/movie", json!({"id": 7}));
    let group = Group::new("vod", json!({"cache_enabled": true})).await?;
    arr(&group, "radarr", |values| values.set("url", "http://oldest.test")).await?;
    arr(&group, "radarr", |values| {
        values
            .set("url", "http://default.test")
            .set("is_default_cache_target", true)
    })
    .await?;
    arr(&group, "radarr", |values| {
        values.set("url", "http://other.test").set("enabled", false)
    })
    .await?;
    Group::attach(
        group.id,
        "Channel",
        group.channel(1, |values| values.set("tmdb_id", "550")).await?,
        0,
    )
    .await?;

    group.dispatch().await?;

    let hosts: Vec<String> = http
        .recorded()
        .iter()
        .map(|(request, _)| request.url().to_owned())
        .collect();
    assert!(
        hosts.iter().all(|url| url.starts_with("http://default.test/")),
        "{hosts:?}"
    );
    Ok(())
}

#[laravel::test]
async fn adds_a_group_series_to_sonarr_with_only_its_latest_season_monitored(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake()
        .with("sonarr.test/api/v3/series/lookup*", series_lookup(None))
        .with("sonarr.test/api/v3/series", json!({"id": 9}));
    let group = Group::new("series", json!({"cache_enabled": true})).await?;
    arr(&group, "sonarr", |values| values.set("cache_failback", true)).await?;
    let series = group.series(Some("81189")).await?;
    group.episode(series, 1, 1).await?;
    group.episode(series, 2, 1).await?;
    group.episode(series, 2, 2).await?;
    Group::attach(group.id, "Series", series, 0).await?;

    let counts = group.dispatch().await?;

    assert_eq!(counts.get(Dispatched::SentToArr), 2);
    let sent = |method: &str, path: &str| {
        http.recorded()
            .iter()
            .filter(|(request, _)| request.method() == method && request.url().contains(path))
            .count()
    };
    assert_eq!(sent("GET", "/series/lookup"), 1);
    assert_eq!(sent("POST", "/series"), 1);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "POST"
            && body["tvdbId"] == json!(81189)
            && body["seasons"]
                == json!([
                    {"seasonNumber": 0, "monitored": false},
                    {"seasonNumber": 1, "monitored": false},
                    {"seasonNumber": 2, "monitored": true},
                ])
    });
    // Failback tracking: one Pending arr row per episode sent, owned by the group
    let rows = files().await?;
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row.1 == "pending" && row.2.as_deref() == Some("dynamic_group") && row.3 == "arr"),
        "{rows:?}"
    );
    Ok(())
}

#[laravel::test]
async fn leaves_a_group_series_sonarr_already_has_to_sonarr(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake().with("sonarr.test/api/v3/series/lookup*", series_lookup(Some(9)));
    let group = Group::new("series", json!({"cache_enabled": true})).await?;
    arr(&group, "sonarr", |values| values).await?;
    let series = group.series(Some("81189")).await?;
    group.episode(series, 1, 1).await?;
    group.episode(series, 1, 2).await?;
    Group::attach(group.id, "Series", series, 0).await?;

    assert_eq!(group.dispatch().await?.get(Dispatched::InArrLibrary), 2);
    assert!(files().await?.is_empty());
    http.assert_sent_count(1);
    Ok(())
}

// --- the job ---

#[laravel::test]
async fn queues_one_run_per_group_until_it_starts(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<QueueDynamicGroupCacheDownloads>();
    QueueDynamicGroupCacheDownloads::forget_lock(930_001).await;

    QueueDynamicGroupCacheDownloads::queue(930_001).await?;
    QueueDynamicGroupCacheDownloads::queue(930_001).await?;
    assert_eq!(queue.pushed::<QueueDynamicGroupCacheDownloads>().len(), 1);

    // Started: the next refresh queues again
    QueueDynamicGroupCacheDownloads {
        dynamic_group_id: 930_001,
    }
    .dispatch_sync()
    .await?;
    QueueDynamicGroupCacheDownloads::queue(930_001).await?;
    assert_eq!(queue.pushed::<QueueDynamicGroupCacheDownloads>().len(), 2);
    QueueDynamicGroupCacheDownloads::forget_lock(930_001).await;
    Ok(())
}

// --- prefetchUpcomingEpisodes() ---

/// A series on a playlist that prefetches `episodes` episodes after the one played.
async fn prefetch_series(episodes: i16) -> laravel::Result<(Group, i64)> {
    let group = Group::new("series", json!({})).await?;
    group
        .playlist(Values::new().set("cache_prefetch_episodes", episodes))
        .await?;
    let series_id = group.series(None).await?;
    Ok((group, series_id))
}

#[laravel::test]
async fn prefetches_the_next_episodes_across_a_season_boundary(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let (group, series_id) = prefetch_series(3).await?;
    group.episode(series_id, 1, 1).await?;
    let playing = group.episode(series_id, 1, 2).await?;
    let next_in_season = group.episode(series_id, 1, 3).await?;
    let disabled = group.episode(series_id, 1, 4).await?;
    db::table("episodes")
        .filter(col("id").eq(disabled))
        .update(Values::new().set("enabled", false))
        .await?;
    let next_season_first = group.episode(series_id, 2, 1).await?;
    let next_season_second = group.episode(series_id, 2, 2).await?;
    group.episode(series_id, 2, 3).await?;

    let counts = prefetch_upcoming_episodes(playing, &app_time::timezone(None)).await?;

    assert_eq!(counts.get(Dispatched::Queued), 3);
    let rows: Vec<(i64, Option<String>)> = db::table("cached_content_files")
        .select(["cacheable_id", "managed_by"])
        .order_by(col("id").asc())
        .get()
        .await?;
    assert_eq!(
        rows,
        [next_in_season, next_season_first, next_season_second]
            .into_iter()
            .map(|id| (id, Some("playback_prefetch".to_owned())))
            .collect::<Vec<_>>()
    );
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 3);
    Ok(())
}

#[laravel::test]
async fn prefetches_nothing_when_off_or_caching_is_disabled(_app: Application) -> laravel::Result<()> {
    let (group, series_id) = prefetch_series(0).await?;
    let playing = group.episode(series_id, 1, 1).await?;
    group.episode(series_id, 1, 2).await?;
    prefetch_upcoming_episodes(playing, &app_time::timezone(None)).await?;

    group
        .playlist(Values::new().set("cache_prefetch_episodes", 2_i16))
        .await?;
    enable_cache(false).await?;
    prefetch_upcoming_episodes(playing, &app_time::timezone(None)).await?;

    assert_eq!(db::table("cached_content_files").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn prefetch_leaves_an_existing_manual_copy_manual(_app: Application) -> laravel::Result<()> {
    let (group, series_id) = prefetch_series(1).await?;
    let playing = group.episode(series_id, 1, 1).await?;
    let next = group.episode(series_id, 1, 2).await?;
    let path = format!("{}/{}.mkv", group.playlist_id, laravel::str::uuid());
    let root = storage::disk_root("cache").expect("the cache disk");
    std::fs::create_dir_all(root.join(group.playlist_id.to_string()))?;
    std::fs::write(root.join(&path), b"bytes")?;
    let manual = db::table("cached_content_files")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", group.user_id)
                .set("playlist_id", group.playlist_id)
                .set("cacheable_type", "App\\Models\\Episode")
                .set("cacheable_id", next)
                .set("content_type", "episode")
                .set("content_fingerprint", format!("episode:{next}"))
                .set("status", "completed")
                .set("file_path", path),
            "id",
        )
        .await?;

    let counts = prefetch_upcoming_episodes(playing, &app_time::timezone(None)).await?;

    assert_eq!(counts.get(Dispatched::AlreadyCached), 1);
    let managed_by: Vec<Option<String>> = db::table("cached_content_files")
        .filter(col("id").eq(manual))
        .pluck("managed_by")
        .await?;
    assert_eq!(managed_by, vec![None]);
    Ok(())
}

// --- Cache Now (dispatch() without $automatic, dispatchMany() and dispatchManySeries()) ---

async fn cache_now(pick: Pick, ids: &[i64], seasons: Option<&[i64]>) -> laravel::Result<Counts> {
    cached_content_dispatch::cache_now(pick, ids, None, seasons, &app_time::timezone(None)).await
}

#[laravel::test]
async fn cache_now_queues_manual_rows_keeps_automatic_ones_and_retries_failed_ones(
    _app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({})).await?;
    let fresh = group.channel(1, |values| values).await?;
    let grouped = group.channel(2, |values| values).await?;
    let grouped_file = group
        .file(grouped, |values| values.set("managed_by", "dynamic_group"))
        .await?;
    let failed = group.channel(3, |values| values).await?;
    let failed_file = group
        .file(failed, |values| values.set("status", "failed").set("failure_count", 5))
        .await?;
    let manifest = group
        .channel(4, |values| {
            values.set("url", "https://provider.example.com/live/4.m3u8")
        })
        .await?;

    let counts = cache_now(Pick::Vod, &[fresh, grouped, failed, manifest], None).await?;

    assert_eq!(counts.get(Dispatched::Queued), 2);
    assert_eq!(counts.get(Dispatched::AlreadyQueued), 1);
    assert_eq!(counts.get(Dispatched::Unavailable), 1);
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 2);
    // Kept: manual from now on
    assert_eq!(managed_by(grouped_file).await?, None);
    let rows = files().await?;
    assert!(rows.contains(&(failed, "pending".to_owned(), None, "provider".to_owned())));
    assert!(rows.contains(&(fresh, "pending".to_owned(), None, "provider".to_owned())));
    let _ = failed_file;

    // Off in the settings
    enable_cache(false).await?;
    assert_eq!(cache_now(Pick::Vod, &[fresh], None).await?.get(Dispatched::Disabled), 1);
    Ok(())
}

#[laravel::test]
async fn cache_now_sends_a_title_still_waiting_on_an_arr_to_the_provider(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = client::fake().with("radarr.test/*", json!({}));
    let group = Group::new("vod", json!({})).await?;
    let radarr = arr(&group, "radarr", |values| values).await?;
    let channel = group.channel(1, |values| values.set("tmdb_id", "550")).await?;
    group
        .file(channel, |values| {
            values
                .set("source", "arr")
                .set("tmdb_id", "550")
                .set("arr_integration_id", radarr)
                .set("managed_by", "dynamic_group")
        })
        .await?;
    db::table("arr_cache_movies")
        .insert(
            Values::new()
                .set("arr_integration_id", radarr)
                .set("tmdb_id", 550)
                .set("arr_movie_id", 7),
        )
        .await?;

    let counts = cache_now(Pick::Vod, &[channel], None).await?;

    assert_eq!(counts.get(Dispatched::Queued), 1);
    assert_eq!(
        files().await?,
        vec![(channel, "pending".to_owned(), None, "provider".to_owned())]
    );
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 1);
    // Out of Radarr's cleanup
    assert!(tracked_movies().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn cache_now_takes_a_movie_radarr_has_without_a_file_from_the_provider(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let mut in_library = movie_lookup(550, Some(7));
    in_library[0]["existsInLibrary"] = json!(true);
    in_library[0]["hasFile"] = json!(false);
    let mut downloaded = movie_lookup(551, Some(8));
    downloaded[0]["existsInLibrary"] = json!(true);
    downloaded[0]["hasFile"] = json!(true);
    let _http = client::fake()
        .with("radarr.test/api/v3/movie/lookup*tmdb%3A550", in_library)
        .with("radarr.test/api/v3/movie/lookup*tmdb%3A551", downloaded);
    let group = Group::new("vod", json!({})).await?;
    arr(&group, "radarr", |values| values.set("cache_cleanup", true)).await?;
    let missing_file = group.channel(1, |values| values.set("tmdb_id", "550")).await?;
    let has_file = group.channel(2, |values| values.set("tmdb_id", "551")).await?;

    let counts = cache_now(Pick::Vod, &[missing_file, has_file], None).await?;

    assert_eq!(counts.get(Dispatched::Queued), 1);
    assert_eq!(counts.get(Dispatched::InArrLibrary), 1);
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 1);
    Ok(())
}

#[laravel::test]
async fn cache_now_adds_a_movie_to_radarr_without_tracking_it_for_cleanup(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = client::fake()
        .with("radarr.test/api/v3/movie/lookup*", movie_lookup(550, None))
        .with("radarr.test/api/v3/movie", json!({"id": 7}));
    let group = Group::new("vod", json!({})).await?;
    arr(&group, "radarr", |values| {
        values.set("cache_cleanup", true).set("cache_failback", true)
    })
    .await?;
    let channel = group.channel(1, |values| values.set("tmdb_id", "550")).await?;

    assert_eq!(
        cache_now(Pick::Vod, &[channel], None).await?.get(Dispatched::SentToArr),
        1
    );
    assert!(tracked_movies().await?.is_empty());
    // Failback tracking, manual
    assert_eq!(
        files().await?,
        vec![(channel, "pending".to_owned(), None, "arr".to_owned())]
    );
    Ok(())
}

#[laravel::test]
async fn cache_now_sends_a_whole_series_to_sonarr_with_the_picked_seasons_monitored(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake()
        .with("sonarr.test/api/v3/series/lookup*", series_lookup(None))
        .with("sonarr.test/api/v3/series", json!({"id": 9}));
    let group = Group::new("series", json!({})).await?;
    arr(&group, "sonarr", |values| values).await?;
    let series = group.series(Some("81189")).await?;
    group.episode(series, 1, 1).await?;
    group.episode(series, 1, 2).await?;
    group.episode(series, 2, 1).await?;

    let counts = cache_now(Pick::Series, &[series], Some(&[1])).await?;

    assert_eq!(counts.get(Dispatched::SentToArr), 2);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "POST"
            && body["seasons"]
                == json!([
                    {"seasonNumber": 0, "monitored": false},
                    {"seasonNumber": 1, "monitored": true},
                    {"seasonNumber": 2, "monitored": false},
                ])
    });
    // A season the series hasn't queues nothing
    assert_eq!(cache_now(Pick::Series, &[series], Some(&[5])).await?, Counts::default());
    Ok(())
}

#[laravel::test]
async fn cache_now_queues_every_episode_of_a_series_from_the_provider(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("series", json!({})).await?;
    let series = group.series(None).await?;
    let first = group.episode(series, 1, 1).await?;
    group.episode(series, 1, 2).await?;

    assert_eq!(
        cache_now(Pick::Series, &[series], None).await?.get(Dispatched::Queued),
        2
    );
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 2);
    // An episode already queued
    assert_eq!(
        cache_now(Pick::Episodes, &[first], None)
            .await?
            .get(Dispatched::AlreadyQueued),
        1
    );
    Ok(())
}

#[laravel::test]
async fn the_cache_now_jobs_tell_the_user_how_it_went(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({})).await?;
    let one = group.channel(1, |values| values).await?;
    let two = group.channel(2, |values| values).await?;

    CacheNow {
        kind: "vod".to_owned(),
        id: one,
        user_id: group.user_id,
    }
    .dispatch_sync()
    .await?;
    QueueCachedContentDownloads {
        kind: "vod".to_owned(),
        ids: vec![one, two],
        user_id: group.user_id,
        seasons: None,
    }
    .dispatch_sync()
    .await?;

    let titles: Vec<Value> = db::table("notifications")
        .filter(col("notifiable_id").eq(group.user_id))
        .order_by(col("created_at").asc())
        .pluck::<Value>("data")
        .await?;
    let mut titles: Vec<String> = titles
        .iter()
        .map(|data| {
            let data: Value = data
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_else(|| data.clone());
            data["title"].as_str().unwrap_or_default().to_owned()
        })
        .collect();
    titles.sort();
    assert_eq!(titles, vec!["Cache download queued", "Queued 1 VOD for caching"]);
    Ok(())
}

#[laravel::test]
async fn cache_content_queues_every_enabled_movie_and_episode_of_the_playlist(
    _app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let group = Group::new("vod", json!({})).await?;
    group.channel(1, |values| values).await?;
    let cached = group.channel(2, |values| values).await?;
    group.cached_file(cached, None).await?;
    group.channel(3, |values| values.set("enabled", false)).await?;
    group
        .channel(4, |values| {
            values.set("url", "https://provider.example.com/live/4.m3u8")
        })
        .await?;
    let series = group.series(None).await?;
    group.episode(series, 1, 1).await?;
    let timezone = app_time::timezone(None);

    // A dry run counts the movie and the episode without a cache row, and queues nothing
    assert_eq!(cache_playlist(group.playlist_id, true, &timezone).await?, (2, 2));
    assert!(queue.pushed::<DownloadCachedContentFile>().is_empty());

    assert_eq!(cache_playlist(group.playlist_id, false, &timezone).await?, (2, 2));
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 2);
    let manual: i64 = db::table("cached_content_files")
        .filter(col("managed_by").is_null() & col("status").eq("pending"))
        .count()
        .await?
        .try_into()
        .unwrap();
    assert_eq!(manual, 2);

    // Run again, everything is already queued or cached
    assert_eq!(cache_playlist(group.playlist_id, false, &timezone).await?, (0, 4));
    Ok(())
}
