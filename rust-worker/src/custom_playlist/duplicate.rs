//! `DuplicateCustomPlaylist`'s item copy: the source custom playlist's channel and series links
//! (pivot data included) and each item's group or category tag, mapped to the copy's tag. The
//! editor creates the copy, its tags and bouquets first (Spatie tags carry translated names,
//! slugs and their own order), then sends the tag maps. The pivot rows copy with
//! `insert ... select` (PHP's `DB::table()->insert()`); the per-item `attachTag()` loop is one
//! set-based raw statement, its `distinct on` and `unnest()` beyond the query builder.

use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{self, Selection, col};
use serde::{Deserialize, Serialize};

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
    db::transaction(async |_| copy_rows(options).await)
        .await
        .map_err(|error| error.to_string())
}

async fn copy_rows(options: &Options) -> laravel::Result<Counts> {
    let channels = db::table("channel_custom_playlist")
        .insert_using(
            [
                "channel_id",
                "custom_playlist_id",
                "channel_number",
                "channel_minor",
                "sort",
            ],
            db::table("channel_custom_playlist")
                .select([
                    col("channel_id").into(),
                    db::expr(options.copy_id).alias("custom_playlist_id"),
                    col("channel_number").into(),
                    col("channel_minor").into(),
                    col("sort").into(),
                ] as [Selection; 5])
                .filter(col("custom_playlist_id").eq(options.source_id))
                .order_by(col("channel_id").asc()),
        )
        .await?;
    let series = db::table("series_custom_playlist")
        .insert_using(
            ["series_id", "custom_playlist_id"],
            db::table("series_custom_playlist")
                .select([
                    col("series_id").into(),
                    db::expr(options.copy_id).alias("custom_playlist_id"),
                ] as [Selection; 2])
                .filter(col("custom_playlist_id").eq(options.source_id))
                .order_by(col("series_id").asc()),
        )
        .await?;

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
        crate::playlist::import::sql::connection()?
            .query(AssertSqlSafe(format!(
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
        .statement()
        .await?;
    }

    Ok(Counts { channels, series })
}
