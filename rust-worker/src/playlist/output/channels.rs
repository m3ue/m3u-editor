//! `PlaylistGenerateController::getChannelQuery()`: a playlist's enabled channels in output
//! order, with their group, EPG channel, linked catch-up and (custom playlists) tag names.
//!
//! Raw SQL: the editor builds this query from raw select and order expressions (COALESCE,
//! CASE, correlated subqueries) that the query builder has no form for. The statement keeps
//! the editor's text, joins and ordering, so PostgreSQL plans it the same way and channels
//! that tie on every sort key come out in the same order.

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use laravel::db::sqlx::{self, Postgres, Row, postgres::PgRow};
use serde_json::Value;

use super::{Kind, Playlist};
use crate::playlist::import::sql;

pub const CHANNEL_MORPH: &str = "App\\Models\\Channel";
pub const SERIES_MORPH: &str = "App\\Models\\Series";

/// A value bound to a statement, typed as PHP's PDO binds it.
#[derive(Debug, Clone)]
pub enum Bind {
    Bool(bool),
    Int(i64),
    Text(String),
    Null,
}

/// A statement under construction: its text and its `$n` binds.
#[derive(Debug, Default, Clone)]
pub struct Sql {
    pub text: String,
    pub binds: Vec<Bind>,
}

impl Sql {
    pub fn push(&mut self, text: &str) -> &mut Self {
        self.text.push_str(text);
        self
    }

    pub fn bind(&mut self, value: Bind) -> &mut Self {
        self.binds.push(value);
        self.text.push_str(&format!("${}", self.binds.len()));
        self
    }

    pub fn bool(&mut self, value: bool) -> &mut Self {
        self.bind(Bind::Bool(value))
    }

    pub fn int(&mut self, value: i64) -> &mut Self {
        self.bind(Bind::Int(value))
    }

    pub fn text(&mut self, value: impl Into<String>) -> &mut Self {
        self.bind(Bind::Text(value.into()))
    }

    /// `where $column = $value`, or `is null` for a null value (as Laravel compiles it).
    pub fn equals_text(&mut self, column: &str, value: Option<&str>) -> &mut Self {
        match value {
            Some(value) => self.push(&format!("{column} = ")).text(value),
            None => self.push(&format!("{column} is null")),
        }
    }

    /// `whereIn($column, $values)`: `0 = 1` for an empty list, as Laravel compiles it.
    pub fn in_texts(&mut self, column: &str, values: &[String]) -> &mut Self {
        if values.is_empty() {
            return self.push("0 = 1");
        }
        self.push(&format!("{column} in ("));
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                self.push(", ");
            }
            self.text(value.clone());
        }
        self.push(")")
    }

    /// `whereIn()` over integers.
    pub fn in_ints(&mut self, column: &str, values: &[i64]) -> &mut Self {
        if values.is_empty() {
            return self.push("0 = 1");
        }
        self.push(&format!("{column} in ("));
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                self.push(", ");
            }
            self.int(*value);
        }
        self.push(")")
    }

    /// The statement, owning its text and binds.
    /// Runs the statement and returns its rows.
    pub async fn fetch_all(self) -> laravel::Result<Vec<PgRow>> {
        let pool = sql::pool().await?;
        Ok(self.into_query().fetch_all(&pool).await?)
    }

    pub fn into_query(self) -> sqlx::query::Query<'static, Postgres, sqlx::postgres::PgArguments> {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(self.text));
        for bind in self.binds {
            query = match bind {
                Bind::Bool(value) => query.bind(value),
                Bind::Int(value) => query.bind(value),
                Bind::Text(value) => query.bind(value),
                Bind::Null => query.bind(None::<String>),
            };
        }
        query
    }
}

/// `CUSTOM_CHANNEL_MINOR_ORDER`.
const CUSTOM_CHANNEL_MINOR_ORDER: &str = "COALESCE(CASE WHEN NULLIF(channel_custom_playlist.channel_number, 0) IS NOT NULL THEN channel_custom_playlist.channel_minor ELSE channels.channel_minor END, 0)";

/// The tag type a custom context's group tags carry: the custom playlist's uuid.
pub fn tag_type(playlist: &Playlist) -> String {
    match &playlist.alias {
        Some(alias) if alias.custom_playlist_id.is_some() => alias
            .custom_playlist_uuid
            .clone()
            .unwrap_or_else(|| playlist.uuid.clone()),
        _ => playlist.uuid.clone(),
    }
}

/// Whether the playlist groups channels by custom playlist tags (a custom playlist, or an
/// alias of one).
pub fn is_custom_context(playlist: &Playlist) -> bool {
    playlist.kind == Kind::Custom
        || playlist
            .alias
            .as_ref()
            .is_some_and(|alias| alias.custom_playlist_id.is_some())
}

/// Which channels a query takes: `null` honours the playlist's `include_vod_in_m3u`.
#[derive(Debug, Clone, Copy)]
pub enum Vod {
    Only,
    None,
    PerPlaylist,
}

/// A clause a caller adds to the channel query.
pub type Clause<'a> = &'a (dyn Fn(&mut Sql) + Sync);

/// How a caller changes the channel query.
#[derive(Default, Clone, Copy)]
pub struct Options<'a> {
    /// `select('channels.id', 'channels.channel', 'channels.channel_minor')` (and a custom
    /// playlist's pivot numbers) in place of the output columns.
    pub light: bool,
    /// `select('channels.id')`.
    pub ids_only: bool,
    /// More output columns (`selectRaw()`), each pushed with its leading comma.
    pub select: Option<Clause<'a>>,
    /// More conditions, each pushed with its leading ` and `.
    pub filter: Option<Clause<'a>>,
    /// A replacement ordering (`reorder()->orderBy(...)`), pushed with ` order by `.
    pub reorder: Option<Clause<'a>>,
    /// `reorder()` alone: no ordering at all.
    pub unordered: bool,
}

/// The statement for `getChannelQuery($playlist, $isVod)`.
pub async fn query(playlist: &Playlist, vod: Vod) -> laravel::Result<Sql> {
    query_with(playlist, vod, Options::default()).await
}

/// `getChannelQuery()` with a caller's changes.
pub async fn query_with(playlist: &Playlist, vod: Vod, options: Options<'_>) -> laravel::Result<Sql> {
    let custom = is_custom_context(playlist);
    let tag_type = tag_type(playlist);
    let mut sql = Sql::default();

    if options.ids_only || options.light {
        let mut columns = "select \"channels\".\"id\"".to_owned();
        if options.light {
            columns.push_str(", \"channels\".\"channel\", \"channels\".\"channel_minor\"");
            if custom {
                columns.push_str(", \"channel_custom_playlist\".\"channel_number\" as \"pivot_channel_number\", \"channel_custom_playlist\".\"channel_minor\" as \"pivot_channel_minor\"");
            }
        }
        sql.push(&columns);
        if let Some(select) = options.select {
            select(&mut sql);
        }
        return finish(playlist, vod, options, sql, custom, &tag_type).await;
    }

    sql.push("select channels.*, groups.name as group_name, parent_groups.name as merged_group_name, parent_groups.id as merged_group_id, COALESCE(parent_groups.sort_order, groups.sort_order) as group_sort_order, groups.aed_profile_id as group_aed_profile_id, ");
    for (index, column) in ["catchup", "shift"].iter().enumerate() {
        sql.push(&format!(
            "(SELECT linked.{column} FROM channels linked WHERE linked.id = channels.catchup_channel_id AND linked.id != channels.id AND linked.user_id = channels.user_id AND linked.is_vod = "
        ))
        .bool(false)
        .push(" AND channels.is_vod = ")
        .bool(false)
        .push(if index == 0 { ") as linked_catchup, " } else { ") as linked_catchup_shift, " });
    }
    sql.push("epg_channels.epg_id as epg_id, epg_channels.icon as epg_icon, epg_channels.icon_custom as epg_icon_custom, epg_channels.channel_id as epg_channel_key, epg_channels.lang as epg_lang");
    if custom {
        sql.push(", (SELECT MIN(t.order_column) FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = ")
            .text(CHANNEL_MORPH)
            .push(" AND t.type = ")
            .text(&tag_type)
            .push(") as custom_order, (SELECT t.name FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = ")
            .text(CHANNEL_MORPH)
            .push(" AND t.type = ")
            .text(&tag_type)
            .push(" ORDER BY t.order_column ASC LIMIT 1) as custom_group_name");
    }
    // The relation's own columns (BelongsToMany's pivot, HasManyThrough's through key)
    match relation(playlist) {
        Relation::CustomPivot { with_sort } => {
            sql.push(", \"channel_custom_playlist\".\"channel_id\" as \"pivot_channel_id\", \"channel_custom_playlist\".\"custom_playlist_id\" as \"pivot_custom_playlist_id\", \"channel_custom_playlist\".\"channel_number\" as \"pivot_channel_number\", \"channel_custom_playlist\".\"channel_minor\" as \"pivot_channel_minor\"");
            if with_sort {
                sql.push(", \"channel_custom_playlist\".\"sort\" as \"pivot_sort\"");
            }
        }
        Relation::Merged(_) => {
            sql.push(", \"merged_playlist_playlist\".\"merged_playlist_id\" as \"laravel_through_key\"");
        }
        Relation::ThroughPlaylist(_) => {
            sql.push(", \"playlists\".\"id\" as \"laravel_through_key\"");
        }
        Relation::Own(_) => {}
    }
    if let Some(select) = options.select {
        select(&mut sql);
    }
    finish(playlist, vod, options, sql, custom, &tag_type).await
}

/// The query's joins, conditions and ordering.
async fn finish(
    playlist: &Playlist,
    vod: Vod,
    options: Options<'_>,
    mut sql: Sql,
    custom: bool,
    tag_type: &str,
) -> laravel::Result<Sql> {
    let tag_type = tag_type.to_owned();
    sql.push(" from \"channels\"");
    relation_join(playlist, &mut sql);
    sql.push(" left join \"groups\" on \"channels\".\"group_id\" = \"groups\".\"id\" left join \"groups\" as \"parent_groups\" on \"groups\".\"parent_id\" = \"parent_groups\".\"id\" left join \"epg_channels\" on \"channels\".\"epg_channel_id\" = \"epg_channels\".\"id\" where ");
    relation_constraints(playlist, &mut sql).await?;

    sql.push(" and \"channels\".\"enabled\" = ").bool(true);
    match vod {
        Vod::Only => {
            sql.push(" and \"channels\".\"is_vod\" = ").bool(true);
        }
        Vod::None => {
            sql.push(" and \"channels\".\"is_vod\" = ").bool(false);
        }
        Vod::PerPlaylist if !playlist.numbering.include_vod_in_m3u => {
            sql.push(" and \"channels\".\"is_vod\" = ").bool(false);
        }
        Vod::PerPlaylist => {}
    }
    sql.push(" and \"channels\".\"is_aio_failover_clone\" = ").bool(false);
    if let Some(filter) = options.filter {
        filter(&mut sql);
    }
    if let Some(reorder) = options.reorder {
        sql.push(" order by ");
        reorder(&mut sql);
        return Ok(sql);
    }
    if options.unordered {
        return Ok(sql);
    }

    // Ordering
    let mut orders: Vec<String> = Vec::new();
    let mut order = |sql: &mut Sql, build: &dyn Fn(&mut Sql)| {
        let mut part = Sql {
            text: String::new(),
            binds: std::mem::take(&mut sql.binds),
        };
        build(&mut part);
        sql.binds = part.binds;
        orders.push(part.text);
    };
    if playlist.numbering.sort_by_channel_number {
        if custom {
            order(&mut sql, &|sql| {
                sql.push("CASE WHEN COALESCE(NULLIF(channel_custom_playlist.channel_number, 0), NULLIF(channels.channel, 0)) IS NULL THEN 1 ELSE 0 END");
            });
            order(&mut sql, &|sql| {
                sql.push("COALESCE(NULLIF(channel_custom_playlist.channel_number, 0), NULLIF(channels.channel, 0))");
            });
            order(&mut sql, &|sql| {
                sql.push(CUSTOM_CHANNEL_MINOR_ORDER);
            });
        } else {
            order(&mut sql, &|sql| {
                sql.push("CASE WHEN NULLIF(channels.channel, 0) IS NULL THEN 1 ELSE 0 END");
            });
            order(&mut sql, &|sql| {
                sql.push("NULLIF(channels.channel, 0)");
            });
            order(&mut sql, &|sql| {
                sql.push("COALESCE(channels.channel_minor, 0)");
            });
        }
    }

    let custom_sort = playlist.alias.as_ref().and_then(|alias| alias.live_group_sort_order());
    if custom {
        if let Some(group_order) = &custom_sort {
            order(&mut sql, &|sql| {
                sql.push("CASE COALESCE((SELECT \"t\".\"name\"->>'en' FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = ")
                    .text(CHANNEL_MORPH)
                    .push(" AND t.type = ")
                    .text(&tag_type)
                    .push(" ORDER BY t.order_column ASC LIMIT 1), \"channels\".\"group\")");
                for (index, name) in group_order.iter().enumerate() {
                    sql.push(" WHEN ").text(name.clone()).push(&format!(" THEN {index}"));
                }
                sql.push(&format!(" ELSE {} END", group_order.len()));
            });
        }
        order(&mut sql, &|sql| {
            sql.push("COALESCE((SELECT MIN(t.order_column) FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = ")
                .text(CHANNEL_MORPH)
                .push(" AND t.type = ")
                .text(&tag_type)
                .push("), groups.sort_order)");
        });
        order(&mut sql, &|sql| {
            sql.push("COALESCE(channel_custom_playlist.sort, channels.sort)");
        });
        order(&mut sql, &|sql| {
            sql.push("COALESCE(channel_custom_playlist.channel_number, channels.channel)");
        });
        order(&mut sql, &|sql| {
            sql.push(CUSTOM_CHANNEL_MINOR_ORDER);
        });
        order(&mut sql, &|sql| {
            sql.push("\"channels\".\"title\" asc");
        });
    } else {
        if let Some(group_order) = &custom_sort {
            order(&mut sql, &|sql| {
                sql.push("CASE channels.group_internal");
                for (index, name) in group_order.iter().enumerate() {
                    sql.push(" WHEN ").text(name.clone()).push(&format!(" THEN {index}"));
                }
                sql.push(&format!(" ELSE {} END", group_order.len()));
            });
        }
        for expression in [
            "COALESCE(parent_groups.sort_order, groups.sort_order)",
            "\"groups\".\"sort_order\" asc",
            "\"channels\".\"sort\" asc",
            "\"channels\".\"channel\" asc",
            "COALESCE(channels.channel_minor, 0)",
            "\"channels\".\"title\" asc",
        ] {
            order(&mut sql, &|sql| {
                sql.push(expression);
            });
        }
    }
    sql.push(" order by ");
    sql.push(&orders.join(", "));
    Ok(sql)
}

/// The relation's joins.
fn relation_join(playlist: &Playlist, sql: &mut Sql) {
    match relation(playlist) {
        Relation::CustomPivot { .. } => {
            sql.push(" inner join \"channel_custom_playlist\" on \"channels\".\"id\" = \"channel_custom_playlist\".\"channel_id\"");
        }
        Relation::Merged(_) => {
            sql.push(" inner join \"merged_playlist_playlist\" on \"merged_playlist_playlist\".\"playlist_id\" = \"channels\".\"playlist_id\"");
        }
        Relation::ThroughPlaylist(_) => {
            sql.push(" inner join \"playlists\" on \"playlists\".\"id\" = \"channels\".\"playlist_id\"");
        }
        Relation::Own(_) => {}
    }
}

/// The relation's constraints, then an alias's content filters.
async fn relation_constraints(playlist: &Playlist, sql: &mut Sql) -> laravel::Result<()> {
    match relation(playlist) {
        Relation::Own(id) => {
            sql.push("\"channels\".\"playlist_id\" = ")
                .int(id)
                .push(" and \"channels\".\"playlist_id\" is not null");
        }
        Relation::CustomPivot { .. } => {
            let id = playlist
                .alias
                .as_ref()
                .and_then(|alias| alias.custom_playlist_id)
                .unwrap_or(playlist.id);
            sql.push("\"channel_custom_playlist\".\"custom_playlist_id\" = ")
                .int(id);
        }
        Relation::Merged(id) => {
            sql.push("\"merged_playlist_playlist\".\"merged_playlist_id\" = ")
                .int(id);
            merged_channel_rules(sql);
        }
        Relation::ThroughPlaylist(id) => {
            sql.push("\"playlists\".\"id\" = ").int(id);
        }
    }
    if let Some(alias) = &playlist.alias {
        alias.channel_filters(sql).await?;
    }
    Ok(())
}

/// `$playlist->channels()` as a plain relation query (the clone scope last), with the
/// caller's conditions and no ordering, for lookups whose row order is the table's.
pub async fn relation_query(playlist: &Playlist, filter: Clause<'_>) -> laravel::Result<Sql> {
    let mut sql = Sql::default();
    relation_select(playlist, "\"channels\".*", "", &mut sql, filter).await?;
    Ok(sql)
}

/// `$playlist->channels()->getQuery()` selecting `columns`, with the caller's joins after the
/// relation's and its conditions before the clone scope, pushed onto `sql` (as a subquery of
/// a larger statement, or the whole of one).
pub async fn relation_select(
    playlist: &Playlist,
    columns: &str,
    joins: &str,
    sql: &mut Sql,
    filter: Clause<'_>,
) -> laravel::Result<()> {
    sql.push("select ").push(columns).push(" from \"channels\"");
    relation_join(playlist, sql);
    sql.push(joins);
    sql.push(" where ");
    relation_constraints(playlist, sql).await?;
    filter(sql);
    sql.push(" and \"channels\".\"is_aio_failover_clone\" = ").bool(false);
    Ok(())
}

/// The relation a playlist's channels come through.
enum Relation {
    /// `Playlist::channels()`: the playlist's own.
    Own(i64),
    /// A custom playlist's pivot (an alias of one selects no pivot `sort`).
    CustomPivot { with_sort: bool },
    /// The merged playlist (of this id)'s sources.
    Merged(i64),
    /// An alias of a standard playlist (of this id): through the playlists table.
    ThroughPlaylist(i64),
}

fn relation(playlist: &Playlist) -> Relation {
    match (&playlist.kind, &playlist.alias) {
        (Kind::Standard, _) => Relation::Own(playlist.id),
        (Kind::Custom, _) => Relation::CustomPivot { with_sort: true },
        (Kind::Merged, _) => Relation::Merged(playlist.id),
        (_, Some(alias)) => {
            if let Some(merged) = alias.merged_playlist_id {
                Relation::Merged(merged)
            } else if alias.custom_playlist_id.is_some() {
                Relation::CustomPivot { with_sort: false }
            } else {
                Relation::ThroughPlaylist(alias.playlist_id.unwrap_or(0))
            }
        }
        (Kind::Alias, None) => Relation::Own(playlist.id),
    }
}

/// `MergedPlaylist::channels()`' rules: each source's live / VOD toggles, and its
/// `only_unmatched` movies hidden while an enabled provider movie in the merge serves them
/// (`onlyUnmatchedChannels()`).
fn merged_channel_rules(sql: &mut Sql) {
    sql.push(" and ((\"channels\".\"is_vod\" = ")
        .bool(false)
        .push(" and \"merged_playlist_playlist\".\"include_live\" = ")
        .bool(true)
        .push(") or (\"channels\".\"is_vod\" = ")
        .bool(true)
        .push(" and \"merged_playlist_playlist\".\"include_vod\" = ")
        .bool(true)
        .push("))");
    sql.push(" and ");
    only_unmatched_channels(sql);
}

/// `MergedPlaylist::onlyUnmatchedChannels()`: a source's `only_unmatched` movies hidden while
/// an enabled provider movie in the merge serves them.
pub fn only_unmatched_channels(sql: &mut Sql) {
    sql.push("(\"merged_playlist_playlist\".\"only_unmatched\" = ")
        .bool(false)
        .push(" or (not exists (");
    enabled_movie_matches(sql);
    sql.push(" and \"media_source_matches\".\"media_channel_id\" = \"channels\".\"id\") and not exists (select 1 from \"channels\" as \"copies\" where \"copies\".\"playlist_id\" in (select \"merge_copies\".\"playlist_id\" from \"merged_playlist_playlist\" as \"merge_copies\" where \"merge_copies\".\"merged_playlist_id\" = \"merged_playlist_playlist\".\"merged_playlist_id\") and \"copies\".\"tmdb_id\" = \"channels\".\"tmdb_id\" and \"copies\".\"id\" != \"channels\".\"id\" and exists (");
    enabled_movie_matches(sql);
    sql.push(" and \"media_source_matches\".\"media_channel_id\" = \"copies\".\"id\" and \"media_source_matches\".\"playlist_id\" != \"channels\".\"playlist_id\"))))");
}

/// `enabledMovieMatches()`: matches whose provider movie is enabled and whose provider
/// contributes VOD to the merge.
fn enabled_movie_matches(sql: &mut Sql) {
    sql.push("select 1 from \"media_source_matches\" inner join \"channels\" as \"provider_channels\" on \"provider_channels\".\"id\" = \"media_source_matches\".\"channel_id\" where \"provider_channels\".\"enabled\" = ")
        .bool(true)
        .push(" and \"media_source_matches\".\"playlist_id\" in (select \"merge_sources\".\"playlist_id\" from \"merged_playlist_playlist\" as \"merge_sources\" where \"merge_sources\".\"merged_playlist_id\" = \"merged_playlist_playlist\".\"merged_playlist_id\" and \"merge_sources\".\"include_vod\" = ")
        .bool(true)
        .push(")");
}

/// A channel as the outputs read it.
#[derive(Debug, Clone)]
pub struct OutputChannel {
    pub id: i64,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub title: Option<String>,
    pub title_custom: Option<String>,
    pub name: Option<String>,
    pub name_custom: Option<String>,
    pub url: Option<String>,
    pub url_custom: Option<String>,
    pub is_custom: bool,
    pub is_vod: bool,
    pub enable_proxy: bool,
    pub logo: Option<String>,
    pub logo_internal: Option<String>,
    pub logo_type: Option<String>,
    pub channel: Option<i32>,
    pub channel_minor: Option<i16>,
    pub shift: Option<i32>,
    pub catchup: Option<String>,
    pub catchup_source: Option<String>,
    pub station_id: Option<String>,
    pub tvg_shift: Option<String>,
    pub tmdb_id: Option<String>,
    pub info: Option<Value>,
    pub movie_data: Option<Value>,
    pub extvlcopt: Option<Value>,
    pub kodidrop: Option<Value>,
    pub container_extension: Option<String>,
    pub source_id: Option<String>,
    pub stream_id: Option<String>,
    pub stream_id_custom: Option<String>,
    pub tvg_type: Option<String>,
    pub stream_type: Option<String>,
    pub group: Option<String>,
    pub merged_group_name: Option<String>,
    pub linked_catchup: Option<String>,
    pub linked_catchup_shift: Option<i32>,
    pub epg_icon: Option<String>,
    pub epg_icon_custom: Option<String>,
    /// The mapped EPG channel (`epgChannel`): its EPG, `channel_id` and `lang`.
    pub epg_id: Option<i64>,
    pub epg_channel_key: Option<String>,
    pub epg_lang: Option<String>,
    /// The channel's own `epg_channel_id` column.
    pub epg_channel_id: Option<i64>,
    pub network_id: Option<i64>,
    pub group_internal: Option<String>,
    pub aed_profile_id: Option<i64>,
    pub group_aed_profile_id: Option<i64>,
    pub custom_group_name: Option<Value>,
    pub pivot_channel_number: Option<i32>,
    pub pivot_channel_minor: Option<i16>,
    pub created_at: Option<laravel::time::Timestamp>,
    pub group_id: Option<i64>,
    pub merged_group_id: Option<i64>,
    pub stream_stats: Option<Value>,
    pub rating: Option<String>,
    pub rating_5based: Option<f64>,
    pub source_added_at: Option<laravel::time::Timestamp>,
    pub year: Option<String>,
    /// Columns the Xtream listings add: a custom playlist's first tag and pivot numbers.
    pub custom_group_id: Option<i64>,
    pub ccp_channel_number: Option<i32>,
    pub ccp_channel_minor: Option<i16>,
}

impl OutputChannel {
    /// A plain `channels` row (`select *`), without the output query's joined columns.
    pub fn from_plain_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Self::from_row(row, false)
    }

    pub fn from_row(row: &PgRow, custom: bool) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            playlist_id: row.try_get("playlist_id")?,
            custom_playlist_id: row.try_get("custom_playlist_id")?,
            title: row.try_get("title")?,
            title_custom: row.try_get("title_custom")?,
            name: row.try_get("name")?,
            name_custom: row.try_get("name_custom")?,
            url: row.try_get("url")?,
            url_custom: row.try_get("url_custom")?,
            is_custom: row.try_get::<Option<bool>, _>("is_custom")?.unwrap_or(false),
            is_vod: row.try_get::<Option<bool>, _>("is_vod")?.unwrap_or(false),
            enable_proxy: row.try_get::<Option<bool>, _>("enable_proxy")?.unwrap_or(false),
            logo: row.try_get("logo")?,
            logo_internal: row.try_get("logo_internal")?,
            logo_type: row.try_get("logo_type")?,
            channel: row.try_get("channel")?,
            channel_minor: row.try_get("channel_minor")?,
            shift: row.try_get("shift")?,
            catchup: row.try_get("catchup")?,
            catchup_source: row.try_get("catchup_source")?,
            station_id: row.try_get("station_id")?,
            tvg_shift: row.try_get("tvg_shift")?,
            tmdb_id: row.try_get("tmdb_id")?,
            info: row.try_get("info")?,
            movie_data: row.try_get("movie_data")?,
            extvlcopt: row.try_get("extvlcopt")?,
            kodidrop: row.try_get("kodidrop")?,
            container_extension: row.try_get("container_extension")?,
            source_id: row.try_get("source_id")?,
            stream_id: row.try_get("stream_id")?,
            stream_id_custom: row.try_get("stream_id_custom")?,
            tvg_type: row.try_get("tvg_type")?,
            stream_type: row.try_get("stream_type")?,
            group: row.try_get("group")?,
            merged_group_name: optional(row, "merged_group_name")?,
            linked_catchup: optional(row, "linked_catchup")?,
            linked_catchup_shift: optional(row, "linked_catchup_shift")?,
            epg_icon: optional(row, "epg_icon")?,
            epg_icon_custom: optional(row, "epg_icon_custom")?,
            epg_id: optional(row, "epg_id")?,
            epg_channel_key: optional(row, "epg_channel_key")?,
            epg_lang: optional(row, "epg_lang")?,
            epg_channel_id: optional(row, "epg_channel_id")?,
            network_id: row.try_get("network_id")?,
            group_internal: row.try_get("group_internal")?,
            aed_profile_id: row.try_get("aed_profile_id")?,
            group_aed_profile_id: optional(row, "group_aed_profile_id")?,
            custom_group_name: if custom {
                row.try_get("custom_group_name")?
            } else {
                None
            },
            pivot_channel_number: if custom {
                row.try_get("pivot_channel_number")?
            } else {
                None
            },
            pivot_channel_minor: if custom {
                row.try_get("pivot_channel_minor")?
            } else {
                None
            },
            created_at: wall_clock(row, "created_at")?,
            group_id: row.try_get("group_id")?,
            merged_group_id: optional(row, "merged_group_id")?,
            stream_stats: row.try_get("stream_stats")?,
            rating: row.try_get("rating")?,
            rating_5based: row.try_get("rating_5based")?,
            source_added_at: wall_clock(row, "source_added_at")?,
            year: row.try_get("year")?,
            custom_group_id: optional(row, "custom_group_id")?,
            ccp_channel_number: optional(row, "ccp_channel_number")?,
            ccp_channel_minor: optional(row, "ccp_channel_minor")?,
        })
    }
}

/// A `timestamp without time zone` column, as the wall-clock reading models give
/// (`Timestamp` read as UTC).
pub fn wall_clock(row: &PgRow, column: &str) -> Result<Option<laravel::time::Timestamp>, sqlx::Error> {
    let value: Option<sqlx::types::time::PrimitiveDateTime> = row.try_get(column)?;
    Ok(value
        .and_then(|value| laravel::time::Timestamp::from_nanosecond(value.assume_utc().unix_timestamp_nanos()).ok()))
}

/// A column only some statements select.
fn optional<'r, T>(row: &'r PgRow, column: &str) -> Result<Option<T>, sqlx::Error>
where
    T: sqlx::Decode<'r, Postgres> + sqlx::Type<Postgres>,
{
    if row
        .columns()
        .iter()
        .any(|candidate| sqlx::Column::name(candidate) == column)
    {
        row.try_get(column)
    } else {
        Ok(None)
    }
}

/// The playlist's channels in output order, read as the editor's `cursor()` reads them: a
/// task streams the rows, a page ahead of the response.
pub async fn stream(
    playlist: &Playlist,
    vod: Vod,
) -> laravel::Result<BoxStream<'static, laravel::Result<OutputChannel>>> {
    let statement = query(playlist, vod).await?;
    let custom = matches!(relation(playlist), Relation::CustomPivot { .. });
    rows(statement, move |row| OutputChannel::from_row(row, custom)).await
}

/// A statement's rows, decoded, streamed from a task that runs it.
pub async fn rows<T: Send + 'static>(
    statement: Sql,
    decode: impl Fn(&PgRow) -> Result<T, sqlx::Error> + Send + 'static,
) -> laravel::Result<BoxStream<'static, laravel::Result<T>>> {
    let pool = sql::pool().await?;
    let (sender, receiver) = tokio::sync::mpsc::channel::<laravel::Result<T>>(256);
    laravel::task::spawn(async move {
        let mut rows = statement.into_query().fetch(&pool);
        while let Some(row) = rows.next().await {
            let item = row.and_then(|row| decode(&row)).map_err(laravel::Error::from);
            let failed = item.is_err();
            if sender.send(item).await.is_err() || failed {
                break;
            }
        }
    });
    Ok(futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    })
    .boxed())
}
