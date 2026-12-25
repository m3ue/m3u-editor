//! `DuplicatePlaylist`: a playlist copied with its source groups and categories, groups,
//! channels (and their failover links), bouquets, categories, series, seasons and episodes, in
//! one transaction, then the notifications.
//!
//! PHP copies each row with `replicate()` and `save()`, so the copy has every column of the
//! original (including ones the worker's models don't carry); here each table's rows are copied
//! with one `INSERT ... SELECT` of all its columns, raw SQL for that reason. Rows are inserted
//! in the order PHP saves them (its relation reads, unordered as PHP's are), so every table's
//! sequence hands out the ids PHP's would. The model hooks those saves run are applied too: a
//! channel inherits its group's stream profile (`ChannelObserver::creating`), and the merged
//! group and category rules hold (`assertMerged*RulesHold`, `ChannelObserver::saving`).

use std::collections::HashMap;

use laravel::db::{AssertSqlSafe, Connection, Row, Transaction};
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::notifications::Notification;
use crate::playlist::import::sql;
use crate::playlist::import::xtream::wall_clock;
use crate::support::app_time;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    /// The copy's name (`$name ?? "{$playlist->name} (Copy)"`).
    pub name: String,
}

/// The copy's id and name, for the notifications.
#[derive(Debug, Default, Serialize)]
pub struct Copied {
    pub playlist_id: i64,
    pub name: String,
}

/// A failure the PHP job would raise (its message is the notification's).
type Failure = String;

/// `DuplicatePlaylist::notifyDuplicated()` or `notifyFailed()`: the toast and the bell differ.
pub async fn notify(options: &Options, outcome: &Result<Copied, Failure>) -> laravel::Result<()> {
    let Some(playlist) = crate::models::Playlist::find(options.playlist_id).await? else {
        return Ok(());
    };
    let Some(user_id) = playlist.user_id else {
        return Ok(());
    };
    let name = &playlist.name;
    match outcome {
        Ok(copied) => {
            Notification::success()
                .title("Playlist Duplicated")
                .body(format!("\"{name}\" has been duplicated successfully."))
                .broadcast(user_id)
                .await;
            Notification::success()
                .title("Playlist Duplicated")
                .body(format!(
                    "\"{name}\" has been duplicated successfully, new playlist: \"{}\"",
                    copied.name
                ))
                .send_to_database(user_id)
                .await?;
        }
        Err(message) => {
            tracing::error!("Error duplicating \"{name}\": {message}");
            Notification::danger()
                .title(format!("Error duplicating \"{name}\""))
                .body("Please view your notifications for details.")
                .broadcast(user_id)
                .await;
            Notification::danger()
                .title(format!("Error duplicating \"{name}\""))
                .body(message.clone())
                .send_to_database(user_id)
                .await?;
        }
    }
    Ok(())
}

pub async fn duplicate(options: &Options, timezone: &TimeZone) -> Result<Copied, Failure> {
    let connection = sql::connection().map_err(|error| error.to_string())?;
    let mut tx = connection.begin().await.map_err(|error| error.to_string())?;
    let now = wall_clock(app_time::instant(), timezone);
    let copied = copy_playlist(&connection, &mut tx, options, &now).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(copied)
}

fn db_error(error: laravel::Error) -> Failure {
    error.to_string()
}

async fn copy_playlist(
    connection: &Connection,
    tx: &mut Transaction<'_>,
    options: &Options,
    now: &str,
) -> Result<Copied, Failure> {
    let mut copier = Copier {
        connection,
        columns: HashMap::new(),
        now: now.to_string(),
    };
    let source = options.playlist_id;

    // The playlist itself (short URLs left to their defaults, as `replicate()` excepts them)
    let uuid = laravel::str::uuid7().to_string();
    let playlist = copier
        .copy(
            tx,
            "playlists",
            &[source],
            &["name", "uuid", "short_urls_enabled", "short_urls"],
            vec![("name", Value::Text(options.name.clone())), ("uuid", Value::Text(uuid))],
        )
        .await?[0];

    // Source groups and categories
    let ids = ids(
        tx,
        "select id from source_groups where source_groups.playlist_id = $1 and source_groups.playlist_id is not null order by id",
        source,
    )
    .await?;
    copier
        .copy(
            tx,
            "source_groups",
            &ids,
            &[],
            vec![("playlist_id", Value::Int(playlist))],
        )
        .await?;
    let ids = ids_of(tx, "select id from source_categories where source_categories.playlist_id = $1 and source_categories.playlist_id is not null order by id", source).await?;
    copier
        .copy(
            tx,
            "source_categories",
            &ids,
            &[],
            vec![("playlist_id", Value::Int(playlist))],
        )
        .await?;

    // Groups (not trashed), each one's channels (not failover clones) and their failover links
    let groups = rows(
        tx,
        "select id, parent_id, is_merged, type from groups where groups.playlist_id = $1 and groups.playlist_id is not null and groups.deleted_at is null order by id",
        source,
    )
    .await?;
    let group_ids: Vec<i64> = groups.iter().map(|group| group.id).collect();
    let new_groups = copier
        .copy(
            tx,
            "groups",
            &group_ids,
            &["parent_id"],
            vec![("playlist_id", Value::Int(playlist))],
        )
        .await?;
    let group_map: HashMap<i64, i64> = group_ids.iter().copied().zip(new_groups.iter().copied()).collect();

    let mut channel_ids = Vec::new();
    let mut channel_groups = Vec::new();
    let mut failover_ids = Vec::new();
    let mut failover_channels = Vec::new();
    for group in &groups {
        let channels = ids_of(
            tx,
            "select id from channels where channels.group_id = $1 and channels.group_id is not null and is_aio_failover_clone = false order by id",
            group.id,
        )
        .await?;
        if channels.is_empty() {
            continue;
        }
        // `ChannelObserver::saving`: a channel can't be assigned to a merged group
        if group.is_merged {
            return Err(
                "Channels cannot be assigned to a merged group; assign them to one of its child groups instead.".into(),
            );
        }
        // `->with('failovers')`: one read for the group's channels, in id order
        // Eloquent inlines integer keys (`whereIntegerInRaw`): the same SQL, the same row order
        let list = channels.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
        let failovers = tx
            .query(AssertSqlSafe(format!(
                "select id, channel_id from channel_failovers where channel_failovers.channel_id in ({list}) order by id"
            )))
            .select()
            .await
        .map_err(db_error)?;
        let mut by_channel: HashMap<i64, Vec<i64>> = HashMap::new();
        for failover in &failovers {
            by_channel
                .entry(failover.try_get::<i64>("channel_id").map_err(db_error)?)
                .or_default()
                .push(failover.try_get::<i64>("id").map_err(db_error)?);
        }
        for channel in channels {
            channel_ids.push(channel);
            channel_groups.push(group_map[&group.id]);
            for failover in by_channel.remove(&channel).unwrap_or_default() {
                failover_ids.push(failover);
                failover_channels.push(channel_ids.len() - 1);
            }
        }
    }
    let channel_uuids: Vec<String> = channel_ids.iter().map(|_| laravel::str::uuid7().to_string()).collect();
    let new_channels = copier
        .copy(
            tx,
            "channels",
            &channel_ids,
            &["uuid", "group_id"],
            vec![
                ("uuid", Value::Texts(channel_uuids)),
                ("group_id", Value::Ints(channel_groups.clone())),
                ("playlist_id", Value::Int(playlist)),
                // `ChannelObserver::creating`: no profile of its own takes the group's
                (
                    "stream_profile_id",
                    Value::Sql(
                        "coalesce(src.stream_profile_id, (select g.stream_profile_id from groups g where g.id = ({group_ids})[o.ord] and g.deleted_at is null))"
                            .into(),
                    ),
                ),
            ],
        )
        .await?;
    let failover_targets: Vec<i64> = failover_channels.iter().map(|index| new_channels[*index]).collect();
    copier
        .copy(
            tx,
            "channel_failovers",
            &failover_ids,
            &[
                "auto_merge_playlist_id",
                "origin_unknown",
                "regex_matched",
                "review_notified_at",
            ],
            vec![("channel_id", Value::Ints(failover_targets))],
        )
        .await?;

    // Merged parents, once every copy exists
    for group in &groups {
        if let Some(parent) = group.parent_id {
            fold(tx, "groups", "group", group, parent, &group_map, &groups, &copier.now).await?;
        }
    }

    // Bouquets (`saveQuietly()` stamps them now)
    let ids = ids_of(tx, "select id from bouquets where playlist_id = $1 order by id", source).await?;
    copier
        .copy(tx, "bouquets", &ids, &[], vec![("playlist_id", Value::Int(playlist))])
        .await?;

    // Categories, their series, each series' seasons (by number) and each season's episodes
    let categories = rows(
        tx,
        "select id, parent_id, is_merged, null::text as type from categories where categories.playlist_id = $1 and categories.playlist_id is not null order by id",
        source,
    )
    .await?;
    let category_ids: Vec<i64> = categories.iter().map(|category| category.id).collect();
    let new_categories = copier
        .copy(
            tx,
            "categories",
            &category_ids,
            &["parent_id"],
            vec![("playlist_id", Value::Int(playlist))],
        )
        .await?;
    let category_map: HashMap<i64, i64> = category_ids
        .iter()
        .copied()
        .zip(new_categories.iter().copied())
        .collect();

    let mut series_ids = Vec::new();
    let mut series_categories = Vec::new();
    for category in &categories {
        for series in ids_of(
            tx,
            "select id from series where series.category_id = $1 and series.category_id is not null order by id",
            category.id,
        )
        .await?
        {
            series_ids.push(series);
            series_categories.push(category_map[&category.id]);
        }
    }
    let new_series = copier
        .copy(
            tx,
            "series",
            &series_ids,
            &[],
            vec![
                ("category_id", Value::Ints(series_categories.clone())),
                ("playlist_id", Value::Int(playlist)),
            ],
        )
        .await?;

    let mut season_ids = Vec::new();
    let mut season_series = Vec::new();
    let mut season_categories = Vec::new();
    for (index, series) in series_ids.iter().enumerate() {
        for season in ids_of(
            tx,
            "select id from seasons where seasons.series_id = $1 and seasons.series_id is not null order by season_number asc, id asc",
            *series,
        )
        .await?
        {
            season_ids.push(season);
            season_series.push(new_series[index]);
            season_categories.push(series_categories[index]);
        }
    }
    let new_seasons = copier
        .copy(
            tx,
            "seasons",
            &season_ids,
            &[],
            vec![
                ("series_id", Value::Ints(season_series.clone())),
                ("category_id", Value::Ints(season_categories)),
                ("playlist_id", Value::Int(playlist)),
            ],
        )
        .await?;

    let mut episode_ids = Vec::new();
    let mut episode_seasons = Vec::new();
    let mut episode_series = Vec::new();
    for (index, season) in season_ids.iter().enumerate() {
        for episode in ids_of(
            tx,
            "select id from episodes where episodes.season_id = $1 and episodes.season_id is not null and is_aio_failover_clone = false order by id",
            *season,
        )
        .await?
        {
            episode_ids.push(episode);
            episode_seasons.push(new_seasons[index]);
            episode_series.push(season_series[index]);
        }
    }
    copier
        .copy(
            tx,
            "episodes",
            &episode_ids,
            &[],
            vec![
                ("season_id", Value::Ints(episode_seasons)),
                ("series_id", Value::Ints(episode_series)),
                ("playlist_id", Value::Int(playlist)),
            ],
        )
        .await?;

    for category in &categories {
        if let Some(parent) = category.parent_id {
            fold(
                tx,
                "categories",
                "category",
                category,
                parent,
                &category_map,
                &categories,
                &copier.now,
            )
            .await?;
        }
    }

    Ok(Copied {
        playlist_id: playlist,
        name: options.name.clone(),
    })
}

/// A group or category row, as the merge rules read it.
struct Parentable {
    id: i64,
    parent_id: Option<i64>,
    is_merged: bool,
    kind: Option<String>,
}

async fn rows(tx: &mut Transaction<'_>, query: &str, id: i64) -> Result<Vec<Parentable>, Failure> {
    let rows = tx
        .query(AssertSqlSafe(query.to_string()))
        .bind(id)
        .select()
        .await
        .map_err(db_error)?;
    rows.iter()
        .map(|row| {
            Ok(Parentable {
                id: row.try_get("id")?,
                parent_id: row.try_get("parent_id")?,
                is_merged: row.try_get("is_merged")?,
                kind: row.try_get("type")?,
            })
        })
        .collect::<laravel::Result<_>>()
        .map_err(db_error)
}

async fn ids(tx: &mut Transaction<'_>, query: &str, id: i64) -> Result<Vec<i64>, Failure> {
    ids_of(tx, query, id).await
}

async fn ids_of(tx: &mut Transaction<'_>, query: &str, id: i64) -> Result<Vec<i64>, Failure> {
    let rows = tx
        .query(AssertSqlSafe(query.to_string()))
        .bind(id)
        .select()
        .await
        .map_err(db_error)?;
    first_column(&rows)
}

fn first_column(rows: &[Row]) -> Result<Vec<i64>, Failure> {
    rows.iter()
        .map(|row| row.try_get::<i64>(0))
        .collect::<laravel::Result<_>>()
        .map_err(db_error)
}

/// The second `save()` that points a copied child at its copied merged parent, with the
/// merged rules it checks.
#[allow(clippy::too_many_arguments)]
async fn fold(
    tx: &mut Transaction<'_>,
    table: &str,
    noun: &str,
    child: &Parentable,
    parent: i64,
    map: &HashMap<i64, i64>,
    all: &[Parentable],
    now: &str,
) -> Result<(), Failure> {
    // `$newGroups[$parentId]` of a parent that wasn't copied
    let Some(new_parent) = map.get(&parent) else {
        return Err(format!("Undefined array key {parent}"));
    };
    if child.is_merged {
        return Err(format!("A merged {noun} cannot be nested inside another {noun}."));
    }
    let parent_row = all.iter().find(|row| row.id == parent);
    if !parent_row.is_some_and(|row| row.is_merged) {
        return Err(format!("A {noun} can only be folded into a merged {noun}."));
    }
    if table == "groups" && parent_row.is_some_and(|row| row.kind != child.kind) {
        return Err("A merged group must belong to the same playlist and type as its children.".into());
    }
    tx.query(AssertSqlSafe(format!(
        "update \"{table}\" set parent_id = $1, updated_at = $2::timestamp where id = $3"
    )))
    .bind(*new_parent)
    .bind(now)
    .bind(map[&child.id])
    .statement()
    .await
    .map_err(db_error)?;
    Ok(())
}

/// A copied column's value: one for every row, one per row (by position), or an expression.
enum Value {
    Int(i64),
    Text(String),
    Ints(Vec<i64>),
    Texts(Vec<String>),
    /// SQL over `src` (the original row) and `o.ord` (its position); `{group_ids}` is the
    /// `group_id` override's array.
    Sql(String),
}

struct Copier<'a> {
    connection: &'a Connection,
    columns: HashMap<String, Vec<String>>,
    now: String,
}

impl Copier<'_> {
    async fn table_columns(&mut self, table: &str) -> Result<Vec<String>, Failure> {
        if let Some(columns) = self.columns.get(table) {
            return Ok(columns.clone());
        }
        let columns: Vec<String> = self
            .connection
            .query("select column_name::text from information_schema.columns where table_schema = current_schema() and table_name = $1 order by ordinal_position")
            .bind(table)
            .select()
            .await
            .map_err(db_error)?
            .iter()
            .map(|row| row.try_get::<String>(0))
            .collect::<laravel::Result<_>>()
            .map_err(db_error)?;
        self.columns.insert(table.to_string(), columns.clone());
        Ok(columns)
    }

    /// `replicate(except: [...])` then `save()` for each row, in `ids`' order: every column but
    /// the id, the timestamps (stamped now) and `except` is copied; `values` set the rest. The
    /// new ids, in the same order.
    async fn copy(
        &mut self,
        tx: &mut Transaction<'_>,
        table: &str,
        ids: &[i64],
        except: &[&str],
        values: Vec<(&str, Value)>,
    ) -> Result<Vec<i64>, Failure> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let skipped = |column: &str| {
            matches!(column, "id" | "created_at" | "updated_at")
                || except.contains(&column)
                || values.iter().any(|(name, _)| *name == column)
        };
        let all_columns = self.table_columns(table).await?;
        let copied: Vec<&String> = all_columns.iter().filter(|column| !skipped(column)).collect();

        let mut targets: Vec<String> = copied.iter().map(|column| format!("\"{column}\"")).collect();
        let mut selects: Vec<String> = copied.iter().map(|column| format!("src.\"{column}\"")).collect();
        let mut binds: Vec<Value> = Vec::new();
        let placeholder = |value: Value, binds: &mut Vec<Value>| {
            let cast = match &value {
                Value::Int(_) => "::bigint",
                Value::Text(_) => "::text",
                Value::Ints(_) => "::bigint[]",
                Value::Texts(_) => "::text[]",
                Value::Sql(_) => "",
            };
            binds.push(value);
            format!("${}{cast}", binds.len() + 1)
        };
        let mut group_ids = String::new();
        let mut deferred = Vec::new();
        for (column, value) in values {
            match value {
                Value::Sql(expression) => deferred.push((column, expression)),
                Value::Ints(values) => {
                    let array = placeholder(Value::Ints(values), &mut binds);
                    if column == "group_id" {
                        group_ids = format!("({array})");
                    }
                    targets.push(format!("\"{column}\""));
                    selects.push(format!("({array})[o.ord]"));
                }
                Value::Texts(values) => {
                    let array = placeholder(Value::Texts(values), &mut binds);
                    targets.push(format!("\"{column}\""));
                    selects.push(format!("({array})[o.ord]"));
                }
                value => {
                    let scalar = placeholder(value, &mut binds);
                    targets.push(format!("\"{column}\""));
                    selects.push(scalar);
                }
            }
        }
        for (column, expression) in deferred {
            targets.push(format!("\"{column}\""));
            selects.push(expression.replace("({group_ids})", &group_ids));
        }
        let stamp = placeholder(Value::Text(self.now.clone()), &mut binds);
        targets.push("\"created_at\"".into());
        selects.push(format!("{stamp}::timestamp"));
        targets.push("\"updated_at\"".into());
        selects.push(format!("{stamp}::timestamp"));

        let statement = format!(
            "insert into \"{table}\" ({}) select {} from \"{table}\" as src \
             join unnest($1::bigint[]) with ordinality as o(id, ord) on src.id = o.id order by o.ord returning id",
            targets.join(", "),
            selects.join(", ")
        );
        let mut query = tx.query(AssertSqlSafe(statement)).bind(sql::int_array(ids));
        for bind in binds {
            query = match bind {
                Value::Int(value) => query.bind(value),
                Value::Text(value) => query.bind(value),
                Value::Ints(values) => query.bind(sql::int_array(&values)),
                Value::Texts(values) => query.bind(sql::text_array(values.iter().map(Some))),
                Value::Sql(_) => query,
            };
        }
        // Ids come from the table's sequence in insertion order, so sorted they line up with `ids`
        let rows = query.insert_returning_all().await.map_err(db_error)?;
        let mut new_ids = first_column(&rows)?;
        new_ids.sort_unstable();
        Ok(new_ids)
    }
}
