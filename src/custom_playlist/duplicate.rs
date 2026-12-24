//! `DuplicateCustomPlaylist`: the custom playlist copied under a new name, with its group and
//! category tags (recreated under the copy's uuid), its bouquets, its channel and series links
//! (pivot data included) and each item's group or category tag mapped to the copy's, in one
//! transaction, then the notifications.
//!
//! The custom playlist and its bouquets copy every column (`replicate()`), including ones the
//! worker's models don't carry, so each is one `INSERT ... SELECT` of the table's columns, raw
//! SQL for that reason (as `playlist::duplicate` does). The pivot rows copy with
//! `insert ... select` (PHP's `DB::table()->insert()`); the per-item `attachTag()` loop is one
//! set-based raw statement, its `distinct on` and `unnest()` beyond the query builder.

use laravel::db::AssertSqlSafe;
use laravel::db::{self, Selection, Values, col};
use serde::{Deserialize, Serialize};

use crate::custom_playlist::auto_sync::{attach_tag, find_or_create_tag};
use crate::custom_playlist::group_sync::CUSTOM_PLAYLIST_MORPH;
use crate::notifications::Notification;
use crate::playlist::import::xtream::wall_clock;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, strings};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub custom_playlist_id: i64,
    /// The copy's name, else `"{$playlist->name} (Copy)"`.
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub copy_id: i64,
    pub channels: u64,
    pub series: u64,
}

/// The source custom playlist: what the copy and the notifications read.
struct Source {
    id: i64,
    name: String,
    uuid: String,
    user_id: Option<i64>,
}

/// The copy's tags: the source's tag ids mapped to the copy's.
struct Links {
    source_id: i64,
    copy_id: i64,
    /// The source's uuid: its group tags' type (`{uuid}-category` for categories).
    source_uuid: String,
    group_tags: Vec<(i64, i64)>,
    category_tags: Vec<(i64, i64)>,
}

/// `DuplicateCustomPlaylist::handle()`: the copy, then `notifyDuplicated()`, or
/// `notifyFailed()` with nothing kept when any of it failed.
pub async fn run(options: &Options) -> laravel::Result<()> {
    let Some(source) = source(options.custom_playlist_id).await? else {
        return Ok(());
    };
    let name = options
        .name
        .clone()
        .unwrap_or_else(|| format!("{} (Copy)", source.name));
    match copy(&source, &name).await {
        Ok(_) => notify_duplicated(&source, &name).await,
        Err(message) => notify_failed(&source, &message).await,
    }
}

/// The copy, in one transaction (the error's message is the notification's).
pub async fn duplicate(options: &Options) -> Result<Counts, String> {
    let Some(source) = source(options.custom_playlist_id)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Err(format!(
            "No query results for model [App\\Models\\CustomPlaylist] {}",
            options.custom_playlist_id
        ));
    };
    let name = options
        .name
        .clone()
        .unwrap_or_else(|| format!("{} (Copy)", source.name));
    copy(&source, &name).await
}

async fn source(id: i64) -> laravel::Result<Option<Source>> {
    Ok(db::table("custom_playlists")
        .select(["id", "name", "uuid", "user_id"])
        .filter(col("id").eq(id))
        .first::<(i64, String, String, Option<i64>)>()
        .await?
        .map(|(id, name, uuid, user_id)| Source {
            id,
            name,
            uuid,
            user_id,
        }))
}

async fn copy(source: &Source, name: &str) -> Result<Counts, String> {
    db::transaction(async |_| {
        let links = create_copy(source, name).await?;
        let (channels, series) = copy_rows(&links).await?;
        laravel::Result::Ok(Counts {
            copy_id: links.copy_id,
            channels,
            series,
        })
    })
    .await
    .map_err(|error| error.to_string())
}

/// `createCopy()`: the custom playlist (short URLs left to their defaults, as `replicate()`
/// excepts them), its group and category tags recreated under the copy's uuid in their order,
/// and its bouquets (alias attachments deliberately not copied: the copy has no aliases).
async fn create_copy(source: &Source, name: &str) -> laravel::Result<Links> {
    let timezone = GeneralSettings::load().await?.timezone();
    let now = wall_clock(app_time::instant(), &timezone);
    let copy_uuid = strings::ordered_uuid(app_time::instant());
    let copy_id = replicate(
        "custom_playlists",
        ("id", source.id),
        &["name", "uuid", "short_urls_enabled", "short_urls"],
        &[("name", name, "text"), ("uuid", &copy_uuid, "text")],
        &now,
    )
    .await?[0];

    let mut tag_maps = Vec::new();
    for (source_type, copy_type) in [
        (source.uuid.clone(), copy_uuid.clone()),
        (format!("{}-category", source.uuid), format!("{copy_uuid}-category")),
    ] {
        let mut map = Vec::new();
        for (old_id, old_name, order) in tags_of(source.id, &source_type).await? {
            let tag_id = find_or_create_tag(&old_name.unwrap_or_default(), &copy_type).await?;
            // `$newTag->order_column = $oldTag->order_column; $newTag->save()`: written (with
            // `updated_at`) when it changes the tag
            let current: Option<i64> = db::table("tags")
                .filter(col("id").eq(tag_id))
                .value("order_column")
                .await?;
            if current != order {
                db::table("tags")
                    .filter(col("id").eq(tag_id))
                    .update(
                        Values::new()
                            .set("order_column", order)
                            .set("updated_at", app_time::to_second(app_time::now(&timezone))),
                    )
                    .await?;
            }
            attach_tag(copy_id, tag_id).await?;
            map.push((old_id, tag_id));
        }
        tag_maps.push(map);
    }
    let category_tags = tag_maps.pop().unwrap_or_default();
    let group_tags = tag_maps.pop().unwrap_or_default();

    replicate(
        "bouquets",
        ("custom_playlist_id", source.id),
        &[],
        &[("custom_playlist_id", &copy_id.to_string(), "bigint")],
        &now,
    )
    .await?;

    Ok(Links {
        source_id: source.id,
        copy_id,
        source_uuid: source.uuid.clone(),
        group_tags,
        category_tags,
    })
}

/// `$playlist->groups()` / `categories()` ordered by `order_column`: each tag's id, its name in
/// the app locale (the `name` attribute HasTranslations reads) and its order.
pub(crate) async fn tags_of(
    custom_playlist_id: i64,
    tag_type: &str,
) -> laravel::Result<Vec<(i64, Option<String>, Option<i64>)>> {
    let locale = laravel::config().app.locale.clone();
    db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .select([
            db::raw!("tags.id").alias("id"),
            db::raw!("tags.name ->> {locale}").alias("name"),
            db::raw!("tags.order_column").alias("order_column"),
        ])
        .filter(
            col("taggables.taggable_id").eq(custom_playlist_id)
                & col("taggables.taggable_type").eq(CUSTOM_PLAYLIST_MORPH)
                & col("tags.type").eq(tag_type),
        )
        .order_by(col("tags.order_column").asc())
        .order_by(col("tags.id").asc())
        .get::<(i64, Option<String>, Option<i64>)>()
        .await
}

/// `replicate(except: [...])` then `saveQuietly()` for each row where `filter` holds, in id
/// order: every column but the id, the timestamps (stamped `now`), `except` and `values` (each
/// a value and the type it's cast to) is copied. The new ids, in the same order.
async fn replicate(
    table: &str,
    filter: (&str, i64),
    except: &[&str],
    values: &[(&str, &str, &str)],
    now: &str,
) -> laravel::Result<Vec<i64>> {
    let connection = crate::playlist::import::sql::connection()?;
    let columns: Vec<String> = connection
        .query("select column_name::text from information_schema.columns where table_schema = current_schema() and table_name = $1 order by ordinal_position")
        .bind(table)
        .select()
        .await?
        .iter()
        .map(|row| row.try_get::<String>(0))
        .collect::<Result<_, _>>()?;
    let copied: Vec<&String> = columns
        .iter()
        .filter(|column| {
            !matches!(column.as_str(), "id" | "created_at" | "updated_at")
                && !except.contains(&column.as_str())
                && !values.iter().any(|(name, _, _)| name == column)
        })
        .collect();
    let mut targets: Vec<String> = copied.iter().map(|column| format!("\"{column}\"")).collect();
    let mut selects: Vec<String> = copied.iter().map(|column| format!("\"{column}\"")).collect();
    for (index, (column, _, cast)) in values.iter().enumerate() {
        targets.push(format!("\"{column}\""));
        selects.push(format!("${}::text::{cast}", index + 3));
    }
    targets.extend(["\"created_at\"".to_owned(), "\"updated_at\"".to_owned()]);
    selects.extend(["$2::timestamp".to_owned(), "$2::timestamp".to_owned()]);
    let (filter_column, filter_value) = filter;
    let mut query = connection
        .query(AssertSqlSafe(format!(
            "insert into \"{table}\" ({}) select {} from \"{table}\" where \"{filter_column}\" = $1 order by id returning id",
            targets.join(", "),
            selects.join(", ")
        )))
        .bind(filter_value)
        .bind(now);
    for (_, value, _) in values {
        query = query.bind(*value);
    }
    let mut ids = query
        .insert_returning_all()
        .await?
        .iter()
        .map(|row| row.try_get::<i64>("id"))
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    Ok(ids)
}

async fn copy_rows(options: &Links) -> laravel::Result<(u64, u64)> {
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
        .bind(crate::playlist::import::sql::int_array(&old))
        .bind(crate::playlist::import::sql::int_array(&new))
        .statement()
        .await?;
    }

    Ok((channels, series))
}

/// `notifyDuplicated()`: the toast and the bell differ.
async fn notify_duplicated(source: &Source, copy_name: &str) -> laravel::Result<()> {
    let Some(user_id) = source.user_id else {
        return Ok(());
    };
    let name = &source.name;
    Notification::success()
        .title("Custom Playlist Duplicated")
        .body(format!("\"{name}\" has been duplicated successfully."))
        .broadcast(user_id)
        .await;
    Notification::success()
        .title("Custom Playlist Duplicated")
        .body(format!(
            "\"{name}\" has been duplicated successfully, new playlist: \"{copy_name}\""
        ))
        .send_to_database(user_id)
        .await?;
    Ok(())
}

/// `notifyFailed()`: the failure logged, then the toast and the bell.
async fn notify_failed(source: &Source, message: &str) -> laravel::Result<()> {
    let name = &source.name;
    tracing::error!("Error duplicating \"{name}\": {message}");
    let Some(user_id) = source.user_id else {
        return Ok(());
    };
    Notification::danger()
        .title(format!("Error duplicating \"{name}\""))
        .body("Please view your notifications for details.")
        .broadcast(user_id)
        .await;
    Notification::danger()
        .title(format!("Error duplicating \"{name}\""))
        .body(message)
        .send_to_database(user_id)
        .await?;
    Ok(())
}
