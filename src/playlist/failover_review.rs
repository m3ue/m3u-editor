//! The failover links a source's review lists: those an auto-merge made, or that are from before
//! links had an owner, whose two channels it wouldn't match any more (the provider reused a
//! stream id, say). Read as they are now, so each sync and merge changes what's listed.

use laravel::db::{self, Builder, Condition, Values};
use laravel::lang;
use laravel::time::Timestamp;

use crate::models::{Channel, ChannelFailover, Playlist};
use crate::notifications::Notification;

/// The links whose channels no longer match: different stream ids (`channel_merge`'s merge key),
/// and for VOD different TMDB ids too. Not one a regex pattern matched, or with metadata (from
/// the API or AIOStreams).
fn mismatched() -> Condition {
    ChannelFailover::metadata.is_null()
        & ChannelFailover::regex_matched.eq(false)
        & (ChannelFailover::auto_merge_playlist_id.is_not_null() | ChannelFailover::origin_unknown.eq(true))
        & db::raw!(
            r"exists (
                select 1 from channels m, channels b
                where m.id = channel_failovers.channel_id and b.id = channel_failovers.channel_failover_id
                and lower(btrim(coalesce(nullif(nullif(m.stream_id_custom, ''), '0'), m.stream_id, ''), E' \t\n\r\x0B'))
                 <> lower(btrim(coalesce(nullif(nullif(b.stream_id_custom, ''), '0'), b.stream_id, ''), E' \t\n\r\x0B'))
                and not (coalesce(m.is_vod, false) and coalesce(
                    coalesce(m.tmdb_id::text, m.info->>'tmdb_id', m.info->>'tmdb', m.movie_data->>'tmdb_id', m.movie_data->>'tmdb')
                    = coalesce(b.tmdb_id::text, b.info->>'tmdb_id', b.info->>'tmdb', b.movie_data->>'tmdb_id', b.movie_data->>'tmdb')
                    and coalesce(m.tmdb_id::text, m.info->>'tmdb_id', m.info->>'tmdb', m.movie_data->>'tmdb_id', m.movie_data->>'tmdb')
                        not in ('', '0'),
                    false
                ))
            )"
        )
}

/// The links to review whose master is one of the source's live or VOD channels.
pub fn links(playlist_id: i64, vod: bool) -> Builder<ChannelFailover> {
    let kind = if vod {
        Channel::is_vod.eq(true)
    } else {
        Channel::is_vod.eq(false) | Channel::is_vod.is_null()
    };
    ChannelFailover::query()
        .filter(
            ChannelFailover::channel_id.is_in(
                Channel::query()
                    .filter(Channel::playlist_id.eq(playlist_id))
                    .filter(kind)
                    .select_column(Channel::id),
            ),
        )
        .filter(mismatched())
}

/// The links are the user's own from here on: no longer listed, and no auto-merge's to clean up.
pub async fn keep(links: Builder<ChannelFailover>, now: Timestamp) -> laravel::Result<u64> {
    links
        .update_values(
            Values::new()
                .set("auto_merge_playlist_id", None::<i64>)
                .set("origin_unknown", false)
                .set("updated_at", now),
        )
        .await
}

/// Tells the user, once per link, which of their sources have links to review.
pub async fn notify(user_id: i64, now: Timestamp) -> laravel::Result<()> {
    let untold = || {
        ChannelFailover::query()
            .filter(ChannelFailover::user_id.eq(user_id) & ChannelFailover::review_notified_at.is_null())
            .filter(mismatched())
    };
    let playlists = Playlist::query()
        .filter(Playlist::user_id.eq(user_id))
        .filter(
            Playlist::id.is_in(
                Channel::query()
                    .filter(Channel::id.is_in(untold().select_column(ChannelFailover::channel_id)))
                    .filter(Channel::playlist_id.is_not_null())
                    .select_column(Channel::playlist_id),
            ),
        )
        .order_by(Playlist::id.asc())
        .get()
        .await?;
    for playlist in playlists {
        let told = untold()
            .filter(
                ChannelFailover::channel_id.is_in(
                    Channel::query()
                        .filter(Channel::playlist_id.eq(playlist.id))
                        .select_column(Channel::id),
                ),
            )
            .update_values(Values::new().set("review_notified_at", now))
            .await?;
        Notification::warning()
            .title(lang::get!("Failovers to review"))
            .body(lang::choice!(
                told as i64,
                ":count failover in \":source\" may now be a different channel.",
                ":count failovers in \":source\" may now be different channels.",
                source = playlist.name
            ))
            .link(
                lang::get!("Review Failovers"),
                format!("/playlists/{}/failover-review", playlist.id),
            )
            .send_to(user_id)
            .await?;
    }
    Ok(())
}
