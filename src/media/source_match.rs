//! `MediaSourceMatchService::rebuildForPlaylist()` for the sync pipeline's Media Source Match
//! phase: key the playlist's VOD movies and series episodes to the same user's Emby, Jellyfin,
//! Plex or local media items by external IDs, and rewrite `media_source_matches` when the
//! mapping changed.
//!
//! Ad-hoc rebuilds (the playlist toggle, a media server sync) stay in the editor. The phase
//! completes whatever the outcome (`MatchPlaylistMediaSources`).

use std::collections::HashMap;

use laravel::db::{self, col};
use laravel::model::row;
use laravel::stream::TryStreamExt;
use laravel::time::tz::TimeZone;
use serde::Serialize;
use serde_json::Value;

use crate::models::{Channel, MediaServerIntegration, MediaSourceMatch, Playlist};
use crate::support::{app_time, json, numbers, strings};

/// `MediaSourceMatchService::SUPPORTED_INTEGRATION_TYPES`
const SUPPORTED_INTEGRATION_TYPES: [&str; 4] = ["emby", "jellyfin", "plex", "local"];

/// Match-row insert chunk size.
const INSERT_CHUNK_SIZE: usize = 500;

/// `rebuildForPlaylist()`'s result.
#[derive(Debug, Default, Serialize)]
pub struct Rebuilt {
    pub movies: usize,
    pub episodes: usize,
    pub changed: bool,
}

/// A match row: the provider item, its media item and the key that matched them.
struct Match {
    integration_id: i64,
    channel_id: Option<i64>,
    episode_id: Option<i64>,
    media_channel_id: Option<i64>,
    media_episode_id: Option<i64>,
    key: String,
}

/// An enabled, numbered episode joined to its series' external IDs (`episodeRowsQuery()`).
#[derive(db::FromRow)]
struct EpisodeRow {
    id: i64,
    playlist_id: i64,
    season: i32,
    episode_num: i32,
    tmdb_id: Option<String>,
    tvdb_id: Option<String>,
    imdb_id: Option<String>,
}

/// key => (media item id, integration id); the first item seen wins.
type Index = HashMap<String, (i64, i64)>;

pub async fn rebuild_for_playlist(playlist_id: i64, timezone: &TimeZone) -> laravel::Result<Option<Rebuilt>> {
    let Some(playlist) = Playlist::find(playlist_id).await? else {
        tracing::warn!("MatchMediaServerSources: playlist {playlist_id} not found");
        return Ok(None);
    };

    let integrations = if Playlist::query()
        .filter(Playlist::id.eq(playlist.id) & matching_playlists())
        .exists()
        .await?
    {
        eligible_integration_playlists(&playlist).await?
    } else {
        HashMap::new()
    };
    if integrations.is_empty() {
        let deleted = delete_matches(playlist.id).await?;
        return Ok(Some(Rebuilt {
            changed: deleted > 0,
            ..Rebuilt::default()
        }));
    }

    let movie_index = build_movie_index(&integrations).await?;
    let episode_index = build_episode_index(&integrations).await?;
    let movies = match_provider_movies(playlist.id, &movie_index).await?;
    let episodes = match_provider_episodes(playlist.id, &episode_index).await?;
    let rebuilt = Rebuilt {
        movies: movies.len(),
        episodes: episodes.len(),
        changed: false,
    };
    let matches: Vec<Match> = movies.into_iter().chain(episodes).collect();
    let changed = write_matches(playlist.id, matches, timezone).await?;

    tracing::info!(
        playlist_id = playlist.id,
        movies = rebuilt.movies,
        episodes = rebuilt.episodes,
        changed,
        "MediaSourceMatchService: rebuilt matches"
    );
    Ok(Some(Rebuilt { changed, ..rebuilt }))
}

/// Playback preference and merged catalog filtering both consume the identity index.
pub fn matching_playlists() -> db::Condition {
    let sources = db::table("merged_playlist_playlist as provider_sources")
        .join(
            "merged_playlists",
            col("merged_playlists.id").eq(col("provider_sources.merged_playlist_id")),
        )
        .join(
            "merged_playlist_playlist as media_sources",
            col("media_sources.merged_playlist_id").eq(col("provider_sources.merged_playlist_id")),
        )
        .join(
            "media_server_integrations as integrations",
            col("integrations.playlist_id").eq(col("media_sources.playlist_id")),
        )
        .filter(
            col("provider_sources.playlist_id").eq(col("playlists.id"))
                & col("merged_playlists.user_id").eq(col("playlists.user_id"))
                & col("integrations.user_id").eq(col("playlists.user_id"))
                & col("media_sources.playlist_id").ne(col("playlists.id"))
                & col("media_sources.only_unmatched").eq(true)
                & col("integrations.enabled").eq(true)
                & col("integrations.type").is_in(SUPPORTED_INTEGRATION_TYPES)
                & ((col("provider_sources.include_vod").eq(true) & col("media_sources.include_vod").eq(true))
                    | (col("provider_sources.include_series").eq(true) & col("media_sources.include_series").eq(true))),
        );
    col("playlists.prefer_media_server_sources").eq(true) | db::exists(sources)
}

pub async fn rebuild_merged_sources(merged_id: i64, removed_ids: Vec<i64>) -> laravel::Result<()> {
    let mut ids: Vec<i64> = db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_id").eq(merged_id))
        .pluck("playlist_id")
        .await?;
    ids.extend(removed_ids);
    ids.sort_unstable();
    ids.dedup();
    let ids: Vec<i64> = db::table("playlists")
        .filter(
            col("playlists.id").is_in(ids)
                & col("playlists.user_id").is_in(
                    db::table("merged_playlists")
                        .select(["user_id"])
                        .filter(col("id").eq(merged_id)),
                )
                & (matching_playlists()
                    | db::exists(
                        db::table("media_source_matches")
                            .filter(col("media_source_matches.playlist_id").eq(col("playlists.id"))),
                    )),
        )
        .order_by(col("playlists.id").asc())
        .pluck("id")
        .await?;
    if !ids.is_empty() {
        crate::jobs::RunFollowUps {
            steps: ids
                .into_iter()
                .map(|playlist_id| crate::playlist::follow_ups::FollowUp::MatchSources { playlist_id })
                .collect(),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `eligibleIntegrationPlaylists()`: [playlist_id => integration_id] of the owner's enabled,
/// supported integrations with a synced playlist other than this one (`pluck('id',
/// 'playlist_id')` in id order, so a later integration of the same playlist wins).
async fn eligible_integration_playlists(playlist: &Playlist) -> laravel::Result<HashMap<i64, i64>> {
    let Some(user_id) = playlist.user_id else {
        return Ok(HashMap::new());
    };
    let mut integrations = HashMap::new();
    for integration in MediaServerIntegration::query()
        .filter(
            MediaServerIntegration::user_id.eq(user_id)
                & MediaServerIntegration::enabled.eq(true)
                & MediaServerIntegration::kind.is_in(SUPPORTED_INTEGRATION_TYPES.map(String::from))
                & MediaServerIntegration::playlist_id.is_not_null()
                & MediaServerIntegration::playlist_id.ne(playlist.id),
        )
        .order_by(MediaServerIntegration::id.asc())
        .get()
        .await?
    {
        if let Some(playlist_id) = integration.playlist_id {
            integrations.insert(playlist_id, integration.id);
        }
    }
    Ok(integrations)
}

/// A merged playlist: its id and name.
#[derive(Debug, db::FromRow)]
pub struct Merged {
    pub id: i64,
    pub name: String,
}

/// The owner's eligible media server playlists, in playlist id order.
async fn eligible_playlist_ids(provider: &Playlist) -> laravel::Result<Vec<i64>> {
    let mut ids: Vec<i64> = eligible_integration_playlists(provider).await?.into_keys().collect();
    ids.sort_unstable();
    Ok(ids)
}

/// `findMergedWithLocalMedia()`: the owner's first merge of this provider (unflagged) with any
/// of its eligible media server playlists flagged `only_unmatched`, so the one-click action
/// doesn't make duplicates.
pub async fn find_merged_with_local_media(provider: &Playlist) -> laravel::Result<Option<Merged>> {
    let media_playlist_ids = eligible_playlist_ids(provider).await?;
    if media_playlist_ids.is_empty() {
        return Ok(None);
    }
    let sources = |playlists: db::Condition, only_unmatched: bool| {
        db::exists(db::table("merged_playlist_playlist").filter(
            col("merged_playlist_playlist.merged_playlist_id").eq(col("merged_playlists.id"))
                & playlists
                & col("merged_playlist_playlist.only_unmatched").eq(only_unmatched),
        ))
    };
    db::table("merged_playlists")
        .select(["id", "name"])
        .filter(col("user_id").eq(provider.user_id))
        .filter(sources(
            col("merged_playlist_playlist.playlist_id").eq(provider.id),
            false,
        ))
        .filter(sources(
            col("merged_playlist_playlist.playlist_id").is_in(media_playlist_ids),
            true,
        ))
        .order_by(col("id").asc())
        .first()
        .await
}

/// `createMergedWithLocalMedia()`: a merged playlist of the provider and its eligible media
/// server playlists, each flagged `only_unmatched` so titles the provider already carries
/// aren't listed twice, with the model's `creating` uuid and `created` admin viewer. `None`
/// when the owner has no eligible integration.
pub async fn create_merged_with_local_media(
    provider: &Playlist,
    now: laravel::time::Timestamp,
) -> laravel::Result<Option<Merged>> {
    let media_playlist_ids = eligible_playlist_ids(provider).await?;
    if media_playlist_ids.is_empty() {
        return Ok(None);
    }
    let name = laravel::lang::get!(":name + Local Media", name = provider.name);
    let merged = db::transaction(async |_| {
        let id: i64 = db::table("merged_playlists")
            .insert_get_id(
                db::Values::new()
                    .set("name", name.as_str())
                    .set("uuid", strings::ordered_uuid(app_time::instant()))
                    .set("user_id", provider.user_id)
                    .set("id_channel_by", "stream_id")
                    .set("created_at", now)
                    .set("updated_at", now),
                "id",
            )
            .await?;
        let mut pivots = vec![
            db::Values::new()
                .set("merged_playlist_id", id)
                .set("playlist_id", provider.id)
                .set("only_unmatched", false),
        ];
        for playlist_id in &media_playlist_ids {
            pivots.push(
                db::Values::new()
                    .set("merged_playlist_id", id)
                    .set("playlist_id", *playlist_id)
                    .set("only_unmatched", true),
            );
        }
        db::table("merged_playlist_playlist").insert(pivots).await?;
        laravel::Result::Ok(id)
    })
    .await?;
    crate::models::PlaylistViewer::create_admin("merged_playlist", merged, now).await?;
    rebuild_merged_sources(merged, Vec::new()).await?;
    Ok(Some(Merged { id: merged, name }))
}

/// `movieChannelsQuery()`: the VOD movie channels of the given playlists.
fn movie_channels(playlist_ids: impl IntoIterator<Item = i64>) -> db::Builder<Channel> {
    Channel::query().filter(
        Channel::playlist_id.is_in(playlist_ids) & Channel::is_vod.eq(true) & Channel::is_aio_failover_clone.eq(false),
    )
}

/// `episodeRowsQuery()`: through `DB::table()`, so without the Episode model's scope.
fn episode_rows(playlist_ids: impl IntoIterator<Item = i64>) -> db::Builder {
    db::table("episodes")
        .join("series", col("episodes.series_id").eq(col("series.id")))
        .filter(
            col("episodes.playlist_id").is_in(playlist_ids)
                & col("episodes.enabled").eq(true)
                & col("episodes.season").is_not_null()
                & col("episodes.episode_num").is_not_null(),
        )
        .select([
            "episodes.id",
            "episodes.playlist_id",
            "episodes.season",
            "episodes.episode_num",
            "series.tmdb_id",
            "series.tvdb_id",
            "series.imdb_id",
        ])
}

async fn build_movie_index(integrations: &HashMap<i64, i64>) -> laravel::Result<Index> {
    let mut index = Index::new();
    let mut pages = movie_channels(integrations.keys().copied())
        .filter(Channel::enabled.eq(true))
        .chunk_by_id(1000);
    while let Some(page) = pages.try_next().await? {
        for channel in page {
            let Some(integration_id) = channel.playlist_id.and_then(|id| integrations.get(&id)) else {
                continue;
            };
            for key in movie_keys(&channel) {
                index.entry(key).or_insert((channel.id, *integration_id));
            }
        }
    }
    Ok(index)
}

async fn build_episode_index(integrations: &HashMap<i64, i64>) -> laravel::Result<Index> {
    let mut index = Index::new();
    let mut pages = episode_rows(integrations.keys().copied()).chunk_by_id::<EpisodeRow>(1000, "episodes.id");
    while let Some(page) = pages.try_next().await? {
        for row in page {
            let Some(integration_id) = integrations.get(&row.playlist_id) else {
                continue;
            };
            for key in episode_keys(&row) {
                index.entry(key).or_insert((row.id, *integration_id));
            }
        }
    }
    Ok(index)
}

async fn match_provider_movies(playlist_id: i64, index: &Index) -> laravel::Result<Vec<Match>> {
    let mut matches = Vec::new();
    let mut pages = movie_channels([playlist_id]).chunk_by_id(1000);
    while let Some(page) = pages.try_next().await? {
        for channel in page {
            if let Some((key, (media_id, integration_id))) = movie_keys(&channel)
                .into_iter()
                .find_map(|key| index.get(&key).map(|found| (key, *found)))
            {
                matches.push(Match {
                    integration_id,
                    channel_id: Some(channel.id),
                    episode_id: None,
                    media_channel_id: Some(media_id),
                    media_episode_id: None,
                    key,
                });
            }
        }
    }
    Ok(matches)
}

async fn match_provider_episodes(playlist_id: i64, index: &Index) -> laravel::Result<Vec<Match>> {
    let mut matches = Vec::new();
    let mut pages = episode_rows([playlist_id]).chunk_by_id::<EpisodeRow>(1000, "episodes.id");
    while let Some(page) = pages.try_next().await? {
        for row in page {
            if let Some((key, (media_id, integration_id))) = episode_keys(&row)
                .into_iter()
                .find_map(|key| index.get(&key).map(|found| (key, *found)))
            {
                matches.push(Match {
                    integration_id,
                    channel_id: None,
                    episode_id: Some(row.id),
                    media_channel_id: None,
                    media_episode_id: Some(media_id),
                    key,
                });
            }
        }
    }
    Ok(matches)
}

/// `$channel->info[$key] ?? $channel->movie_data[$key] ?? …`: the first non-null value.
fn first_set<'a>(channel: &'a Channel, names: [&str; 2]) -> Option<&'a Value> {
    [&channel.info, &channel.movie_data]
        .into_iter()
        .flat_map(|data| names.iter().map(move |name| (data, name)))
        .find_map(|(data, name)| {
            data.as_ref()
                .and_then(|data| data.get(*name))
                .filter(|value| !value.is_null())
        })
}

/// `movieKeys()`: `getTmdbId()` then `getImdbId()`.
fn movie_keys(channel: &Channel) -> Vec<String> {
    let mut keys = Vec::new();

    // The model's `integer` cast of the text column, then the metadata's ids
    let tmdb_id = match &channel.tmdb_id {
        Some(id) => Some(numbers::int(id)),
        None => first_set(channel, ["tmdb_id", "tmdb"]).map(json::int),
    };
    if let Some(tmdb_id) = tmdb_id {
        keys.push(format!("tmdb:{tmdb_id}"));
    }

    let imdb_id = match &channel.imdb_id {
        Some(id) => Some(id.clone()),
        None => first_set(channel, ["imdb_id", "imdb"]).map(json::to_string),
    };
    if let Some(imdb_id) = imdb_id.filter(|id| !id.is_empty()) {
        keys.push(format!("imdb:{}", imdb_id.to_ascii_lowercase()));
    }
    keys
}

/// `episodeKeys()`: each key only when its external ID is present (`! empty()`).
fn episode_keys(row: &EpisodeRow) -> Vec<String> {
    let present = |id: &Option<String>| id.as_deref().filter(|id| !strings::falsy(id)).map(str::to_string);
    let suffix = format!("s{}:e{}", row.season, row.episode_num);
    let mut keys = Vec::new();
    if let Some(tmdb_id) = present(&row.tmdb_id) {
        keys.push(format!("series-tmdb:{tmdb_id}:{suffix}"));
    }
    if let Some(tvdb_id) = present(&row.tvdb_id) {
        keys.push(format!("series-tvdb:{tvdb_id}:{suffix}"));
    }
    if let Some(imdb_id) = present(&row.imdb_id) {
        keys.push(format!("series-imdb:{}:{suffix}", imdb_id.to_ascii_lowercase()));
    }
    keys
}

/// `mappingFor()`: provider item => media item, for an order-insensitive comparison.
fn mapping<'a>(
    rows: impl IntoIterator<Item = (Option<i64>, Option<i64>, Option<i64>, Option<i64>)> + 'a,
) -> HashMap<String, i64> {
    rows.into_iter()
        .map(
            |(channel_id, episode_id, media_channel_id, media_episode_id)| match channel_id {
                Some(channel_id) => (format!("c{channel_id}"), media_channel_id.unwrap_or(0)),
                None => (
                    format!("e{}", episode_id.map(|id| id.to_string()).unwrap_or_default()),
                    media_episode_id.unwrap_or(0),
                ),
            },
        )
        .collect()
}

/// `writeMatches()`: replace the playlist's rows when the mapping changed.
async fn write_matches(playlist_id: i64, rows: Vec<Match>, timezone: &TimeZone) -> laravel::Result<bool> {
    let before = mapping(
        MediaSourceMatch::query()
            .filter(MediaSourceMatch::playlist_id.eq(playlist_id))
            .get()
            .await?
            .into_iter()
            .map(|row| {
                (
                    row.channel_id,
                    row.episode_id,
                    row.media_channel_id,
                    row.media_episode_id,
                )
            }),
    );
    let after = mapping(rows.iter().map(|row| {
        (
            row.channel_id,
            row.episode_id,
            row.media_channel_id,
            row.media_episode_id,
        )
    }));
    if before == after {
        return Ok(false);
    }

    let now = app_time::now(timezone);
    db::transaction(async |_| {
        delete_matches(playlist_id).await?;
        for chunk in rows.chunks(INSERT_CHUNK_SIZE) {
            let inserts: Vec<_> = chunk
                .iter()
                .map(|row| {
                    row!(MediaSourceMatch {
                        playlist_id: playlist_id,
                        media_server_integration_id: row.integration_id,
                        channel_id: row.channel_id,
                        episode_id: row.episode_id,
                        media_channel_id: row.media_channel_id,
                        media_episode_id: row.media_episode_id,
                        match_key: row.key.clone(),
                        created_at: Some(now),
                        updated_at: Some(now),
                    })
                })
                .collect();
            MediaSourceMatch::insert(inserts).await?;
        }
        Ok(())
    })
    .await?;
    Ok(true)
}

async fn delete_matches(playlist_id: i64) -> laravel::Result<u64> {
    MediaSourceMatch::query()
        .filter(MediaSourceMatch::playlist_id.eq(playlist_id))
        .delete()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(tmdb: Option<&str>, tvdb: Option<&str>, imdb: Option<&str>) -> EpisodeRow {
        EpisodeRow {
            id: 1,
            playlist_id: 1,
            season: 2,
            episode_num: 5,
            tmdb_id: tmdb.map(str::to_string),
            tvdb_id: tvdb.map(str::to_string),
            imdb_id: imdb.map(str::to_string),
        }
    }

    #[test]
    fn builds_episode_keys_like_php() {
        assert_eq!(
            episode_keys(&row(Some("123"), Some("0"), Some("TT99"))),
            vec!["series-tmdb:123:s2:e5", "series-imdb:tt99:s2:e5"]
        );
        assert!(episode_keys(&row(Some(""), None, None)).is_empty());
    }
}
