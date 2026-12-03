//! `DuplicateCustomPlaylist`'s item copy: the source custom playlist's channel and series links
//! (pivot data included) and each item's group or category tag, mapped to the copy's tag. The
//! editor creates the copy, its tags and bouquets first (Spatie tags carry translated names,
//! slugs and their own order), then sends the tag maps. Raw SQL, as PHP's pivot copy is
//! (`DB::table()->insert()`), with the per-item `attachTag()` loop done set-based.

use laravel::db::sqlx;
use serde::{Deserialize, Serialize};

use crate::playlist::import::sql;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub source_id: i64,
    pub copy_id: i64,
    /// The source's uuid: its group tags' type (`{uuid}-category` for categories).
    pub source_uuid: String,
    /// Source group tag id => the copy's.
    #[serde(default)]
    pub group_tags: Vec<(i64, i64)>,
    #[serde(default)]
    pub category_tags: Vec<(i64, i64)>,
}

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub channels: u64,
    pub series: u64,
}

pub async fn copy(options: &Options) -> Result<Counts, String> {
    let error = |error: sqlx::Error| error.to_string();
    let pool = sql::pool().await.map_err(|error| error.to_string())?;
    let mut tx = pool.begin().await.map_err(error)?;

    let channels = sqlx::query(
        "insert into channel_custom_playlist (channel_id, custom_playlist_id, channel_number, channel_minor, sort) \
         select channel_id, $2, channel_number, channel_minor, sort from channel_custom_playlist \
         where custom_playlist_id = $1 order by channel_id",
    )
    .bind(options.source_id)
    .bind(options.copy_id)
    .execute(&mut *tx)
    .await
    .map_err(error)?
    .rows_affected();
    let series = sqlx::query(
        "insert into series_custom_playlist (series_id, custom_playlist_id) \
         select series_id, $2 from series_custom_playlist where custom_playlist_id = $1 order by series_id",
    )
    .bind(options.source_id)
    .bind(options.copy_id)
    .execute(&mut *tx)
    .await
    .map_err(error)?
    .rows_affected();

    // Each linked item's first tag of the source's type (`$item->tags->first()`, tags ordered by
    // `order_column`), attached as the copy's tag when it maps to one (`attachTag()`, which
    // skips a tag already attached). Channels go through the model's failover clone scope.
    for (pivot, item_column, item_type, tag_type, map, scope) in [
        (
            "channel_custom_playlist",
            "channel_id",
            "App\\Models\\Channel",
            options.source_uuid.clone(),
            &options.group_tags,
            "and exists (select 1 from channels c where c.id = p.channel_id and c.is_aio_failover_clone = false)",
        ),
        (
            "series_custom_playlist",
            "series_id",
            "App\\Models\\Series",
            format!("{}-category", options.source_uuid),
            &options.category_tags,
            "",
        ),
    ] {
        if map.is_empty() {
            continue;
        }
        let (old, new): (Vec<i64>, Vec<i64>) = map.iter().copied().unzip();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into taggables (tag_id, taggable_type, taggable_id) \
             select m.new_id, $3, first.taggable_id from ( \
                 select distinct on (t.taggable_id) t.taggable_id, t.tag_id \
                 from {pivot} p \
                 join taggables t on t.taggable_id = p.{item_column} and t.taggable_type = $3 \
                 join tags g on g.id = t.tag_id and g.type = $2 \
                 where p.custom_playlist_id = $1 {scope} \
                 order by t.taggable_id, g.order_column, g.id \
             ) first \
             join unnest($4::bigint[], $5::bigint[]) as m(old_id, new_id) on m.old_id = first.tag_id \
             where not exists (select 1 from taggables x where x.tag_id = m.new_id and x.taggable_type = $3 and x.taggable_id = first.taggable_id)"
        )))
        .bind(options.source_id)
        .bind(&tag_type)
        .bind(item_type)
        .bind(&old)
        .bind(&new)
        .execute(&mut *tx)
        .await
        .map_err(error)?;
    }

    tx.commit().await.map_err(error)?;
    Ok(Counts { channels, series })
}
