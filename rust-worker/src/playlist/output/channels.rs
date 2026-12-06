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
use laravel::db::{self, AnyRow, Builder, Condition, IntoCondition, Raw, Selection, col};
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

    /// A query builder condition, compiled by the framework and appended in parentheses with
    /// its binds renumbered after this statement's. It bridges the statements not yet on the
    /// query builder to the conditions that are.
    pub fn condition(&mut self, condition: impl IntoCondition) -> laravel::Result<&mut Self> {
        const PREFIX: &str = "select * from \"channels\" where ";
        let compiled = db::table("channels").filter(condition).to_sql()?;
        let Some(text) = compiled.text().strip_prefix(PREFIX) else {
            return Ok(self.push("1 = 1"));
        };
        let offset = self.binds.len();
        let mut renumbered = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find('$') {
            renumbered.push_str(&rest[..at]);
            let digits = rest[at + 1..].chars().take_while(char::is_ascii_digit).count();
            let number: usize = rest[at + 1..at + 1 + digits].parse().unwrap_or(0);
            renumbered.push_str(&format!("${}", number + offset));
            rest = &rest[at + 1 + digits..];
        }
        renumbered.push_str(rest);
        self.text.push('(');
        self.text.push_str(&renumbered);
        self.text.push(')');
        for value in compiled.bindings() {
            self.binds.push(match value {
                db::Value::Boolean(Some(value)) => Bind::Bool(*value),
                db::Value::SmallInteger(Some(value)) => Bind::Int(i64::from(*value)),
                db::Value::Integer(Some(value)) => Bind::Int(i64::from(*value)),
                db::Value::BigInteger(Some(value)) => Bind::Int(*value),
                db::Value::Text(Some(value)) => Bind::Text(value.to_string()),
                db::Value::Boolean(None)
                | db::Value::SmallInteger(None)
                | db::Value::Integer(None)
                | db::Value::BigInteger(None)
                | db::Value::Text(None) => Bind::Null,
                other => return Err(laravel::Error::msg(format!("unsupported bind {other:?}"))),
            });
        }
        Ok(self)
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

/// A clause a caller adds to a statement not yet on the query builder.
pub type Clause<'a> = &'a (dyn Fn(&mut Sql) + Sync);

/// `getChannelQuery($playlist, $isVod)`'s joins and conditions, without its columns or
/// ordering: the playlist's enabled channels of the asked types, for a caller selecting its
/// own columns.
pub async fn scope(playlist: &Playlist, vod: Vod) -> laravel::Result<Builder> {
    let is_vod = match vod {
        Vod::Only => Some(true),
        Vod::None => Some(false),
        Vod::PerPlaylist if !playlist.numbering.include_vod_in_m3u => Some(false),
        Vod::PerPlaylist => None,
    };
    Ok(join_relation(playlist, db::table("channels"))
        .left_join("groups", col("channels.group_id").eq(col("groups.id")))
        .left_join(
            "groups as parent_groups",
            col("groups.parent_id").eq(col("parent_groups.id")),
        )
        .left_join(
            "epg_channels",
            col("channels.epg_channel_id").eq(col("epg_channels.id")),
        )
        .filter(relation_condition(playlist).await?)
        .filter(col("channels.enabled").eq(true))
        .when_some(is_vod, |query, is_vod| query.filter(col("channels.is_vod").eq(is_vod)))
        .filter(col("channels.is_aio_failover_clone").eq(false)))
}

/// `getChannelQuery($playlist, $isVod)`: the output columns, in output order.
pub async fn query(playlist: &Playlist, vod: Vod) -> laravel::Result<Builder> {
    let query = scope(playlist, vod).await?.select(columns(playlist));
    Ok(order(playlist, query))
}

/// The output query's columns: the channel, its group, linked catch-up and EPG channel, a
/// custom playlist's group tag, and the relation's own columns (`BelongsToMany`'s pivot,
/// `HasManyThrough`'s through key).
fn columns(playlist: &Playlist) -> Vec<Selection> {
    let mut columns: Vec<Selection> = vec![
        "channels.*".into(),
        "groups.name as group_name".into(),
        "parent_groups.name as merged_group_name".into(),
        "parent_groups.id as merged_group_id".into(),
        db::raw!("COALESCE(parent_groups.sort_order, groups.sort_order)").alias("group_sort_order"),
        "groups.aed_profile_id as group_aed_profile_id".into(),
        db::raw!("(SELECT linked.catchup FROM channels linked WHERE linked.id = channels.catchup_channel_id AND linked.id != channels.id AND linked.user_id = channels.user_id AND linked.is_vod = false AND channels.is_vod = false)").alias("linked_catchup"),
        db::raw!("(SELECT linked.shift FROM channels linked WHERE linked.id = channels.catchup_channel_id AND linked.id != channels.id AND linked.user_id = channels.user_id AND linked.is_vod = false AND channels.is_vod = false)").alias("linked_catchup_shift"),
        "epg_channels.epg_id as epg_id".into(),
        "epg_channels.icon as epg_icon".into(),
        "epg_channels.icon_custom as epg_icon_custom".into(),
        "epg_channels.channel_id as epg_channel_key".into(),
        "epg_channels.lang as epg_lang".into(),
    ];
    if is_custom_context(playlist) {
        let (morph, tag_type) = (CHANNEL_MORPH, tag_type(playlist));
        columns.push(db::raw!("(SELECT MIN(t.order_column) FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = {morph} AND t.type = {tag_type})").alias("custom_order"));
        columns.push(db::raw!("(SELECT t.name FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = {morph} AND t.type = {tag_type} ORDER BY t.order_column ASC LIMIT 1)").alias("custom_group_name"));
    }
    match relation(playlist) {
        Relation::CustomPivot { with_sort } => {
            columns.extend([
                "channel_custom_playlist.channel_id as pivot_channel_id".into(),
                "channel_custom_playlist.custom_playlist_id as pivot_custom_playlist_id".into(),
                "channel_custom_playlist.channel_number as pivot_channel_number".into(),
                "channel_custom_playlist.channel_minor as pivot_channel_minor".into(),
            ]);
            if with_sort {
                columns.push("channel_custom_playlist.sort as pivot_sort".into());
            }
        }
        Relation::Merged(_) => {
            columns.push("merged_playlist_playlist.merged_playlist_id as laravel_through_key".into())
        }
        Relation::ThroughPlaylist(_) => columns.push("playlists.id as laravel_through_key".into()),
        Relation::Own(_) => {}
    }
    columns
}

/// The output ordering: by channel number when the playlist sorts by it, then by an alias's
/// group order, the group (a custom playlist's tag), the channel's sort, number and title.
pub fn order(playlist: &Playlist, query: Builder) -> Builder {
    let custom = is_custom_context(playlist);
    let mut query = query;
    if playlist.numbering.sort_by_channel_number {
        query = if custom {
            query
                .order_by(db::raw!("CASE WHEN COALESCE(NULLIF(channel_custom_playlist.channel_number, 0), NULLIF(channels.channel, 0)) IS NULL THEN 1 ELSE 0 END"))
                .order_by(db::raw!("COALESCE(NULLIF(channel_custom_playlist.channel_number, 0), NULLIF(channels.channel, 0))"))
                .order_by(custom_minor_order())
        } else {
            query
                .order_by(db::raw!(
                    "CASE WHEN NULLIF(channels.channel, 0) IS NULL THEN 1 ELSE 0 END"
                ))
                .order_by(db::raw!("NULLIF(channels.channel, 0)"))
                .order_by(db::raw!("COALESCE(channels.channel_minor, 0)"))
        };
    }

    let group_order = playlist
        .alias
        .as_ref()
        .and_then(|alias| alias.live_group_sort_order())
        .unwrap_or_default();
    if custom {
        let (morph, tag_type) = (CHANNEL_MORPH, tag_type(playlist));
        query
            .in_order_of(
                db::raw!("COALESCE((SELECT \"t\".\"name\"->>'en' FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = {morph} AND t.type = {tag_type} ORDER BY t.order_column ASC LIMIT 1), \"channels\".\"group\")"),
                group_order,
            )
            .order_by(db::raw!("COALESCE((SELECT MIN(t.order_column) FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = {morph} AND t.type = {tag_type}), groups.sort_order)"))
            .order_by(db::raw!("COALESCE(channel_custom_playlist.sort, channels.sort)"))
            .order_by(db::raw!("COALESCE(channel_custom_playlist.channel_number, channels.channel)"))
            .order_by(custom_minor_order())
            .order_by(col("channels.title").asc())
    } else {
        query
            .in_order_of("channels.group_internal", group_order)
            .order_by(db::raw!("COALESCE(parent_groups.sort_order, groups.sort_order)"))
            .order_by(col("groups.sort_order").asc())
            .order_by(col("channels.sort").asc())
            .order_by(col("channels.channel").asc())
            .order_by(db::raw!("COALESCE(channels.channel_minor, 0)"))
            .order_by(col("channels.title").asc())
    }
}

/// `CUSTOM_CHANNEL_MINOR_ORDER`.
fn custom_minor_order() -> Raw {
    db::raw!(
        "COALESCE(CASE WHEN NULLIF(channel_custom_playlist.channel_number, 0) IS NOT NULL THEN channel_custom_playlist.channel_minor ELSE channels.channel_minor END, 0)"
    )
}

/// The relation's joins, for a statement not yet on the query builder.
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

/// The relation's joins.
fn join_relation<M>(playlist: &Playlist, query: Builder<M>) -> Builder<M> {
    match relation(playlist) {
        Relation::CustomPivot { .. } => query.join(
            "channel_custom_playlist",
            col("channels.id").eq(col("channel_custom_playlist.channel_id")),
        ),
        Relation::Merged(_) => query.join(
            "merged_playlist_playlist",
            col("merged_playlist_playlist.playlist_id").eq(col("channels.playlist_id")),
        ),
        Relation::ThroughPlaylist(_) => query.join("playlists", col("playlists.id").eq(col("channels.playlist_id"))),
        Relation::Own(_) => query,
    }
}

/// The relation's constraints, then an alias's content filters.
async fn relation_condition(playlist: &Playlist) -> laravel::Result<Condition> {
    let mut condition = match relation(playlist) {
        Relation::Own(id) => col("channels.playlist_id").eq(id) & col("channels.playlist_id").is_not_null(),
        Relation::CustomPivot { .. } => {
            let id = playlist
                .alias
                .as_ref()
                .and_then(|alias| alias.custom_playlist_id)
                .unwrap_or(playlist.id);
            col("channel_custom_playlist.custom_playlist_id").eq(id)
        }
        Relation::Merged(id) => col("merged_playlist_playlist.merged_playlist_id").eq(id) & merged_channel_rules(),
        Relation::ThroughPlaylist(id) => col("playlists.id").eq(id),
    };
    if let Some(alias) = &playlist.alias
        && let Some(filters) = alias.channel_condition().await?
    {
        condition &= filters;
    }
    Ok(condition)
}

/// `$playlist->channels()`: the relation's joins and conditions, with the clone scope, for the
/// caller to filter, select from or count.
pub async fn related(playlist: &Playlist) -> laravel::Result<Builder> {
    Ok(join_relation(playlist, db::table("channels"))
        .filter(relation_condition(playlist).await?)
        .filter(col("channels.is_aio_failover_clone").eq(false)))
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
    sql.condition(relation_condition(playlist).await?)?;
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
fn merged_channel_rules() -> Condition {
    ((col("channels.is_vod").eq(false) & col("merged_playlist_playlist.include_live").eq(true))
        | (col("channels.is_vod").eq(true) & col("merged_playlist_playlist.include_vod").eq(true)))
        & only_unmatched_channels()
}

/// `MergedPlaylist::onlyUnmatchedChannels()`: a source's `only_unmatched` movies hidden while
/// an enabled provider movie in the merge serves them.
pub fn only_unmatched_channels() -> Condition {
    let merge_copies = db::table("merged_playlist_playlist as merge_copies")
        .select(["merge_copies.playlist_id"])
        .filter(col("merge_copies.merged_playlist_id").eq(col("merged_playlist_playlist.merged_playlist_id")));
    let served_elsewhere = db::table("channels as copies").filter(
        col("copies.playlist_id").is_in(merge_copies)
            & col("copies.tmdb_id").eq(col("channels.tmdb_id"))
            & col("copies.id").ne(col("channels.id"))
            & db::exists(enabled_movie_matches().filter(
                col("media_source_matches.media_channel_id").eq(col("copies.id"))
                    & col("media_source_matches.playlist_id").ne(col("channels.playlist_id")),
            )),
    );
    col("merged_playlist_playlist.only_unmatched").eq(false)
        | (!db::exists(
            enabled_movie_matches().filter(col("media_source_matches.media_channel_id").eq(col("channels.id"))),
        ) & !db::exists(served_elsewhere))
}

/// `enabledMovieMatches()`: matches whose provider movie is enabled and whose provider
/// contributes VOD to the merge.
fn enabled_movie_matches() -> Builder {
    let vod_sources = db::table("merged_playlist_playlist as merge_sources")
        .select(["merge_sources.playlist_id"])
        .filter(
            col("merge_sources.merged_playlist_id").eq(col("merged_playlist_playlist.merged_playlist_id"))
                & col("merge_sources.include_vod").eq(true),
        );
    db::table("media_source_matches")
        .join(
            "channels as provider_channels",
            col("provider_channels.id").eq(col("media_source_matches.channel_id")),
        )
        .filter(col("provider_channels.enabled").eq(true) & col("media_source_matches.playlist_id").is_in(vod_sources))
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

impl db::FromRow for OutputChannel {
    /// A `channels` row, with whichever of the output query's joined columns the statement
    /// selected.
    fn from_row(row: &AnyRow) -> laravel::Result<Self> {
        let columns = row.column_names();
        let optional = |column: &str| columns.contains(&column);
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
            is_custom: row.try_get::<Option<bool>>("is_custom")?.unwrap_or(false),
            is_vod: row.try_get::<Option<bool>>("is_vod")?.unwrap_or(false),
            enable_proxy: row.try_get::<Option<bool>>("enable_proxy")?.unwrap_or(false),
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
            merged_group_name: optional_column(row, optional("merged_group_name"), "merged_group_name")?,
            linked_catchup: optional_column(row, optional("linked_catchup"), "linked_catchup")?,
            linked_catchup_shift: optional_column(row, optional("linked_catchup_shift"), "linked_catchup_shift")?,
            epg_icon: optional_column(row, optional("epg_icon"), "epg_icon")?,
            epg_icon_custom: optional_column(row, optional("epg_icon_custom"), "epg_icon_custom")?,
            epg_id: optional_column(row, optional("epg_id"), "epg_id")?,
            epg_channel_key: optional_column(row, optional("epg_channel_key"), "epg_channel_key")?,
            epg_lang: optional_column(row, optional("epg_lang"), "epg_lang")?,
            epg_channel_id: optional_column(row, optional("epg_channel_id"), "epg_channel_id")?,
            network_id: row.try_get("network_id")?,
            group_internal: row.try_get("group_internal")?,
            aed_profile_id: row.try_get("aed_profile_id")?,
            group_aed_profile_id: optional_column(row, optional("group_aed_profile_id"), "group_aed_profile_id")?,
            custom_group_name: optional_column(row, optional("custom_group_name"), "custom_group_name")?,
            pivot_channel_number: optional_column(row, optional("pivot_channel_number"), "pivot_channel_number")?,
            pivot_channel_minor: optional_column(row, optional("pivot_channel_minor"), "pivot_channel_minor")?,
            created_at: row.try_get("created_at")?,
            group_id: row.try_get("group_id")?,
            merged_group_id: optional_column(row, optional("merged_group_id"), "merged_group_id")?,
            stream_stats: row.try_get("stream_stats")?,
            rating: row.try_get("rating")?,
            rating_5based: row.try_get("rating_5based")?,
            source_added_at: row.try_get("source_added_at")?,
            year: row.try_get("year")?,
            custom_group_id: optional_column(row, optional("custom_group_id"), "custom_group_id")?,
            ccp_channel_number: optional_column(row, optional("ccp_channel_number"), "ccp_channel_number")?,
            ccp_channel_minor: optional_column(row, optional("ccp_channel_minor"), "ccp_channel_minor")?,
        })
    }
}

/// A column only some statements select.
fn optional_column<T: db::Decode>(row: &AnyRow, selected: bool, column: &str) -> laravel::Result<Option<T>> {
    if selected {
        row.try_get::<Option<T>>(column)
    } else {
        Ok(None)
    }
}

/// A `timestamp without time zone` column, as the wall-clock reading models give
/// (`Timestamp` read as UTC).
pub fn wall_clock(row: &PgRow, column: &str) -> Result<Option<laravel::time::Timestamp>, sqlx::Error> {
    let value: Option<sqlx::types::time::PrimitiveDateTime> = row.try_get(column)?;
    Ok(value
        .and_then(|value| laravel::time::Timestamp::from_nanosecond(value.assume_utc().unix_timestamp_nanos()).ok()))
}

/// The playlist's channels in output order, read as the editor's `cursor()` reads them: a
/// task streams the rows, a page ahead of the response.
pub async fn stream(
    playlist: &Playlist,
    vod: Vod,
) -> laravel::Result<BoxStream<'static, laravel::Result<OutputChannel>>> {
    Ok(prefetch(query(playlist, vod).await?.cursor()))
}

/// A query's rows, read by a task a page ahead of the consumer.
pub fn prefetch<T: Send + 'static>(
    mut rows: BoxStream<'static, laravel::Result<T>>,
) -> BoxStream<'static, laravel::Result<T>> {
    let (sender, receiver) = tokio::sync::mpsc::channel::<laravel::Result<T>>(256);
    laravel::task::spawn(async move {
        while let Some(item) = rows.next().await {
            let failed = item.is_err();
            if sender.send(item).await.is_err() || failed {
                break;
            }
        }
    });
    futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    })
    .boxed()
}

/// A statement not yet on the query builder: its rows, decoded, streamed from a task that
/// runs it.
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
