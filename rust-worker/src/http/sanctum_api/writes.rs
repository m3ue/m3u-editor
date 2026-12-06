//! The token API's channel writes: `ChannelController::update()`, `toggle()` and
//! `bulkUpdate()`. Only a JSON body the validator would pass is answered here; anything it
//! might refuse (and the `url` rule's checks) stays the editor's.

use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::postgres::PgRow;
use laravel::prelude::*;
use serde_json::{Map, Number, Value, json};

use super::super::response::{editor, php_json};
use super::{Call, Refused, forbidden, not_found, trimmed};
use crate::playlist::output::channels::Sql;
use crate::playlist::output::{self, Kind};

/// Whether a write's input is one this module reads: no query string (it would merge into
/// the body), and either no body or a JSON object.
pub(super) fn readable(request: &Request) -> bool {
    if request.uri().query().is_some_and(|query| !query.is_empty()) {
        return false;
    }
    let Some(body) = request.content().filter(|body| !body.is_empty()) else {
        return true;
    };
    let is_json = request
        .headers()
        .get(laravel::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("/json") || value.contains("+json"));
    is_json && matches!(serde_json::from_slice::<Value>(body), Ok(Value::Object(_)))
}

/// A validated field: `None` when absent, `Some(None)` for an explicit null.
pub(super) type Field<T> = Option<Option<T>>;

/// The editor's for any value the rule might refuse.
pub(super) fn refuse<T>() -> Result<T, Refused> {
    Err(Refused::Editor)
}

/// `sometimes|nullable|string|max:$max`, for text `TrimStrings` and
/// `ConvertEmptyStringsToNull` leave alone.
pub(super) fn string(input: &Map<String, Value>, key: &str, max: usize) -> Result<Field<String>, Refused> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(text)) if !text.is_empty() && trimmed(text) == text && text.chars().count() <= max => {
            Ok(Some(Some(text.clone())))
        }
        Some(_) => refuse(),
    }
}

/// `sometimes|nullable|integer|min:$min|max:$max`, for a JSON integer.
pub(super) fn integer(input: &Map<String, Value>, key: &str, min: i64, max: i64) -> Result<Field<i64>, Refused> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(value) if (min..=max).contains(&value) => Ok(Some(Some(value))),
            _ => refuse(),
        },
        Some(_) => refuse(),
    }
}

/// `sometimes|boolean`, for a JSON boolean.
pub(super) fn boolean(input: &Map<String, Value>, key: &str) -> Result<Option<bool>, Refused> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => refuse(),
    }
}

/// A `numeric|min:0` JSON number and the text PHP binds for it (`(string)` of the int or
/// float): only floats whose text PHP's 14-digit precision writes the same way.
pub(super) fn numeric(input: &Map<String, Value>, key: &str) -> Result<Field<(Number, String)>, Refused> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Number(number)) => {
            let text = match (number.as_i64(), number.as_f64()) {
                (Some(value), _) if value >= 0 => value.to_string(),
                (None, Some(value)) if value.is_finite() && (0.0001..1e9).contains(&value) || value == 0.0 => {
                    let text = value.to_string();
                    let digits = text
                        .trim_start_matches(['0', '.'])
                        .bytes()
                        .filter(u8::is_ascii_digit)
                        .count();
                    if digits > 14 {
                        return refuse();
                    }
                    text
                }
                _ => return refuse(),
            };
            Ok(Some(Some((number.clone(), text))))
        }
        Some(_) => refuse(),
    }
}

/// `sometimes|nullable|numeric` for `tvg_shift` (a text column): a JSON integer or a plain
/// decimal string, kept as sent for the response.
fn shift(input: &Map<String, Value>, key: &str) -> Result<Field<(Value, String)>, Refused> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(value) => Ok(Some(Some((json!(value), value.to_string())))),
            None => refuse(),
        },
        Some(Value::String(text)) if plain_decimal(text) => Ok(Some(Some((json!(text), text.clone())))),
        Some(_) => refuse(),
    }
}

fn plain_decimal(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "1"));
    !whole.is_empty()
        && !fraction.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.bytes().all(|byte| byte.is_ascii_digit())
}

/// `sometimes|string|in:channel,epg`.
fn logo_type(input: &Map<String, Value>) -> Result<Option<String>, Refused> {
    match input.get("logo_type") {
        None => Ok(None),
        Some(Value::String(text)) if matches!(text.as_str(), "channel" | "epg") => Ok(Some(text.clone())),
        Some(_) => refuse(),
    }
}

/// `required|array|min:1` of integers (`ids.*`), as a JSON list.
fn ids(value: Option<&Value>) -> Result<Vec<i64>, Refused> {
    let Some(Value::Array(items)) = value else {
        return refuse();
    };
    if items.is_empty() {
        return refuse();
    }
    items.iter().map(|item| item.as_i64().ok_or(Refused::Editor)).collect()
}

/// `Rule::exists($table, 'id')->where('user_id', $user)` for each id (trashed rows count).
pub(super) async fn all_exist(table: &str, ids: &[i64], user_id: i64) -> Result<(), Refused> {
    let mut sql = Sql::default();
    sql.push(&format!("select distinct \"id\" from \"{table}\" where \"user_id\" = "))
        .int(user_id)
        .push(" and ")
        .in_ints("\"id\"", ids);
    let found = sql.fetch_all().await?.len();
    let mut unique = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    if found == unique.len() { Ok(()) } else { refuse() }
}

/// A new column value, bound as the editor binds it.
#[derive(Clone)]
enum Assign {
    Text(Option<String>),
    Int(Option<i64>),
    Bool(bool),
    /// `sort`: the number's text, cast to the column's numeric type.
    Numeric(Option<String>),
}

impl Assign {
    fn bind(&self, sql: &mut Sql) {
        match self {
            Self::Text(Some(text)) => {
                sql.text(text.clone());
            }
            Self::Int(Some(value)) => {
                sql.int(*value);
            }
            Self::Bool(value) => {
                sql.bool(*value);
            }
            Self::Numeric(Some(text)) => {
                sql.push("cast(").text(text.clone()).push(" as numeric)");
            }
            Self::Text(None) | Self::Int(None) | Self::Numeric(None) => {
                sql.push("null");
            }
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Self::Text(None) | Self::Int(None) | Self::Numeric(None))
    }
}

/// The validated input both `update()` and `bulkUpdate()` hand `buildChannelUpdates()`.
#[derive(Default)]
struct ChannelInput {
    title: Field<String>,
    name: Field<String>,
    logo: Field<String>,
    stream_id: Field<String>,
    enabled: Option<bool>,
    group: Field<String>,
    group_id: Field<i64>,
    epg_channel_id: Field<i64>,
    channel_number: Field<i64>,
    channel_minor: Field<i64>,
    sort_order: Field<(Number, String)>,
    logo_type: Option<String>,
    use_epg_logo: Option<bool>,
    epg_map_enabled: Option<bool>,
    tvg_shift: Field<(Value, String)>,
}

impl ChannelInput {
    /// The rules `update()` and `bulkUpdate()`'s `updates.*` share (the `exists` rules run
    /// in `check_exists()`); `url` is the editor's.
    fn parse(input: &Map<String, Value>) -> Result<Self, Refused> {
        if input.contains_key("url") {
            return refuse();
        }
        Ok(Self {
            title: string(input, "title", 500)?,
            name: string(input, "name", 500)?,
            logo: string(input, "logo", 2500)?,
            stream_id: string(input, "stream_id", 500)?,
            enabled: boolean(input, "enabled")?,
            group: string(input, "group", 500)?,
            group_id: integer(input, "group_id", i64::MIN, i64::MAX)?,
            epg_channel_id: integer(input, "epg_channel_id", i64::MIN, i64::MAX)?,
            channel_number: integer(input, "channel_number", 0, i64::MAX)?,
            channel_minor: integer(input, "channel_minor", 1, 9999)?,
            sort_order: numeric(input, "sort_order")?,
            logo_type: logo_type(input)?,
            use_epg_logo: boolean(input, "use_epg_logo")?,
            epg_map_enabled: boolean(input, "epg_map_enabled")?,
            tvg_shift: shift(input, "tvg_shift")?,
        })
    }

    async fn check_exists(&self, user_id: i64) -> Result<(), Refused> {
        if let Some(Some(id)) = self.group_id {
            all_exist("groups", &[id], user_id).await?;
        }
        if let Some(Some(id)) = self.epg_channel_id {
            all_exist("epg_channels", &[id], user_id).await?;
        }
        Ok(())
    }

    /// `resolveUserGroup()`: the chosen group's name, when it is the user's and not trashed.
    async fn group_name(&self, user_id: i64) -> laravel::Result<Option<String>> {
        let Some(Some(id)) = self.group_id else {
            return Ok(None);
        };
        let mut sql = Sql::default();
        sql.push("select \"id\", \"name\" from \"groups\" where \"user_id\" = ")
            .int(user_id)
            .push(" and \"groups\".\"id\" = ")
            .int(id)
            .push(" and \"groups\".\"deleted_at\" is null limit 1");
        Ok(match sql.fetch_all().await?.first() {
            Some(row) => row.try_get::<Option<String>, _>("name")?,
            None => None,
        })
    }

    /// `buildChannelUpdates()`: the columns to write and the `updates_applied` echo.
    fn updates(&self, group_name: Option<String>) -> (Vec<(&'static str, Assign)>, Map<String, Value>) {
        let mut updates = Vec::new();
        let mut applied = Map::new();
        let mut text = |column: &'static str, key: &str, field: &Field<String>, updates: &mut Vec<_>| {
            if let Some(value) = field {
                updates.push((column, Assign::Text(value.clone())));
                applied.insert(key.into(), json!(value));
            }
        };
        text("title_custom", "title", &self.title, &mut updates);
        text("name_custom", "name", &self.name, &mut updates);
        text("logo", "logo", &self.logo, &mut updates);
        text("stream_id_custom", "stream_id", &self.stream_id, &mut updates);
        if let Some(enabled) = self.enabled {
            updates.push(("enabled", Assign::Bool(enabled)));
            applied.insert("enabled".into(), json!(enabled));
        }
        match self.group_id {
            Some(group_id) => {
                updates.push(("group_id", Assign::Int(group_id)));
                applied.insert("group_id".into(), json!(group_id));
                match (group_id, &self.group, group_name) {
                    // Keeps the group title unless one is sent with the null
                    (None, Some(group), _) => {
                        updates.push(("group", Assign::Text(group.clone())));
                        applied.insert("group".into(), json!(group));
                    }
                    (Some(_), _, Some(name)) => {
                        updates.push(("group", Assign::Text(Some(name.clone()))));
                        applied.insert("group".into(), json!(name));
                    }
                    _ => {}
                }
            }
            None => {
                if let Some(group) = &self.group {
                    updates.push(("group", Assign::Text(group.clone())));
                    applied.insert("group".into(), json!(group));
                }
            }
        }
        if let Some(epg_channel_id) = self.epg_channel_id {
            updates.push(("epg_channel_id", Assign::Int(epg_channel_id)));
            applied.insert("epg_channel_id".into(), json!(epg_channel_id));
        }
        match self.channel_number {
            Some(number) => {
                updates.push(("channel", Assign::Int(number)));
                applied.insert("channel_number".into(), json!(number));
                // A new number replaces the whole number, sub-channel part included
                let minor = number.and(self.channel_minor.flatten());
                updates.push(("channel_minor", Assign::Int(minor)));
                applied.insert("channel_minor".into(), json!(minor));
            }
            None => {
                if let Some(minor) = self.channel_minor {
                    updates.push(("channel_minor", Assign::Int(minor)));
                    applied.insert("channel_minor".into(), json!(minor));
                }
            }
        }
        if let Some(sort_order) = &self.sort_order {
            updates.push((
                "sort",
                Assign::Numeric(sort_order.as_ref().map(|(_, text)| text.clone())),
            ));
            applied.insert(
                "sort_order".into(),
                sort_order
                    .as_ref()
                    .map_or(Value::Null, |(number, _)| Value::Number(number.clone())),
            );
        }
        let logo_type = self.logo_type.clone().or_else(|| {
            self.use_epg_logo
                .map(|epg| if epg { "epg" } else { "channel" }.to_owned())
        });
        if let Some(logo_type) = logo_type {
            applied.insert("logo_type".into(), json!(logo_type));
            applied.insert("use_epg_logo".into(), json!(logo_type == "epg"));
            updates.push(("logo_type", Assign::Text(Some(logo_type))));
        }
        if let Some(epg_map_enabled) = self.epg_map_enabled {
            updates.push(("epg_map_enabled", Assign::Bool(epg_map_enabled)));
            applied.insert("epg_map_enabled".into(), json!(epg_map_enabled));
        }
        if let Some(tvg_shift) = &self.tvg_shift {
            updates.push((
                "tvg_shift",
                Assign::Text(tvg_shift.as_ref().map(|(_, text)| text.clone())),
            ));
            applied.insert(
                "tvg_shift".into(),
                tvg_shift.as_ref().map_or(Value::Null, |(value, _)| value.clone()),
            );
        }
        (updates, applied)
    }
}

/// Maps a handler's refusal to the editor.
pub(super) fn answer(call: &Call<'_>, result: Result<Response, Refused>) -> laravel::Result<Response> {
    match result {
        Ok(response) => Ok(response),
        Err(Refused::Editor) => Ok(editor(call.request)),
        Err(Refused::Error(error)) => Err(error),
    }
}

pub(super) fn unprocessable(message: &str) -> Response {
    php_json(422, &json!({ "success": false, "message": message }))
}

/// `freshTimestamp()` as the `updated_at` column stores it.
pub(super) fn fresh_timestamp(call: &Call<'_>) -> String {
    crate::support::app_time::to_second(crate::support::app_time::wall_clock(call.now, &call.timezone))
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// `ChannelController::update()`.
pub(super) async fn channel_update(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    answer(call, channel_update_response(call, id).await)
}

async fn channel_update_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    let mut sql = Sql::default();
    sql.push("select \"id\", \"user_id\", \"title\", \"title_custom\", \"name\", \"name_custom\", \"logo\", \"logo_internal\", \"url\", \"url_custom\", \"stream_id\", \"stream_id_custom\", \"enabled\", \"channel\", \"channel_minor\", round(\"sort\", 4)::text as \"sort_scaled\", \"group\", \"group_id\", \"epg_channel_id\", \"logo_type\", \"epg_map_enabled\", \"tvg_shift\" from \"channels\" where \"channels\".\"id\" = ")
        .int(id)
        .push(" and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(" limit 1");
    let Some(row) = sql.fetch_all().await?.into_iter().next() else {
        return Ok(not_found("Channel not found"));
    };
    if row.try_get::<i64, _>("user_id")? != call.user_id {
        return Ok(forbidden("You do not have permission to update this channel"));
    }

    let input = ChannelInput::parse(call.input.all())?;
    input.check_exists(call.user_id).await?;
    let group_name = input.group_name(call.user_id).await?;
    let (updates, _) = input.updates(group_name);

    // The attributes after assignment, and which of them `isDirty()` sees as changed
    let current = Current::read(&row)?;
    let mut after = current.clone();
    let mut dirty = Vec::new();
    for (column, assign) in &updates {
        let changed = match (column, assign) {
            (&"sort", Assign::Numeric(text)) => {
                let scaled = match text {
                    Some(text) => scaled(text).await?,
                    None => None,
                };
                let changed = scaled != current.sort_scaled;
                after.sort_scaled = scaled;
                changed
            }
            _ => after.assign(column, assign),
        };
        if changed {
            dirty.push((*column, assign.clone()));
        }
    }
    if let Some(shift) = &input.tvg_shift {
        after.tvg_shift_echo = Some(shift.as_ref().map_or(Value::Null, |(value, _)| value.clone()));
    }

    if !dirty.is_empty() {
        // The Channel observer's `saving()`: a merged group can't own channels
        if let Some((_, Assign::Int(Some(group_id)))) = dirty.iter().find(|(column, _)| *column == "group_id") {
            let mut merged = Sql::default();
            merged
                .push("select \"is_merged\" from \"groups\" where \"groups\".\"id\" = ")
                .int(*group_id)
                .push(" and \"groups\".\"deleted_at\" is null limit 1");
            if let Some(row) = merged.fetch_all().await?.first()
                && row.try_get::<Option<bool>, _>("is_merged")?.unwrap_or(false)
            {
                return refuse();
            }
        }
        let mut update = Sql::default();
        update.push("update \"channels\" set ");
        for (column, assign) in &dirty {
            update.push(&format!("\"{column}\" = "));
            assign.bind(&mut update);
            update.push(", ");
        }
        update
            .push("\"updated_at\" = cast(")
            .text(fresh_timestamp(call))
            .push(" as timestamp) where \"id\" = ")
            .int(id);
        update.fetch_all().await?;
        // The observer's `updated()`: Plex DVR sync when `enabled` changed
        if dirty.iter().any(|(column, _)| *column == "enabled") {
            super::request_job("plex_dvr_sync", json!({})).await?;
        }
    }

    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Channel updated successfully",
            "data": after.response(id),
        }),
    ))
}

/// `$value` cast with `decimal:4`, as Postgres rounds it (half away from zero, as
/// `RoundingMode::HalfUp` does for these non-negative values).
async fn scaled(text: &str) -> laravel::Result<Option<String>> {
    let mut sql = Sql::default();
    sql.push("select round(cast(")
        .text(text.to_owned())
        .push(" as numeric), 4)::text as \"scaled\"");
    Ok(match sql.fetch_all().await?.first() {
        Some(row) => row.try_get::<Option<String>, _>("scaled")?,
        None => None,
    })
}

/// The channel attributes `update()` reads back for its response.
#[derive(Clone)]
struct Current {
    title: Option<String>,
    title_custom: Option<String>,
    name: Option<String>,
    name_custom: Option<String>,
    logo: Option<String>,
    logo_internal: Option<String>,
    url: Option<String>,
    url_custom: Option<String>,
    stream_id: Option<String>,
    stream_id_custom: Option<String>,
    enabled: bool,
    channel: Option<i64>,
    channel_minor: Option<i64>,
    sort_scaled: Option<String>,
    group: Option<String>,
    group_id: Option<i64>,
    epg_channel_id: Option<i64>,
    logo_type: String,
    epg_map_enabled: bool,
    tvg_shift: Option<String>,
    /// The `tvg_shift` attribute as assigned (uncast), when it was.
    tvg_shift_echo: Option<Value>,
}

impl Current {
    fn read(row: &PgRow) -> laravel::Result<Self> {
        let text = |column: &str| row.try_get::<Option<String>, _>(column);
        Ok(Self {
            title: text("title")?,
            title_custom: text("title_custom")?,
            name: text("name")?,
            name_custom: text("name_custom")?,
            logo: text("logo")?,
            logo_internal: text("logo_internal")?,
            url: text("url")?,
            url_custom: text("url_custom")?,
            stream_id: text("stream_id")?,
            stream_id_custom: text("stream_id_custom")?,
            enabled: row.try_get("enabled")?,
            channel: row.try_get::<Option<i32>, _>("channel")?.map(i64::from),
            channel_minor: row.try_get::<Option<i16>, _>("channel_minor")?.map(i64::from),
            sort_scaled: text("sort_scaled")?,
            group: text("group")?,
            group_id: row.try_get("group_id")?,
            epg_channel_id: row.try_get("epg_channel_id")?,
            logo_type: row.try_get("logo_type")?,
            epg_map_enabled: row.try_get("epg_map_enabled")?,
            tvg_shift: text("tvg_shift")?,
            tvg_shift_echo: None,
        })
    }

    /// Assigns a column (all but `sort`), returning whether `originalIsEquivalent()` sees
    /// a change.
    fn assign(&mut self, column: &str, assign: &Assign) -> bool {
        fn set<T: PartialEq + Clone>(slot: &mut T, value: &T) -> bool {
            let changed = slot != value;
            *slot = value.clone();
            changed
        }
        match (column, assign) {
            ("title_custom", Assign::Text(value)) => set(&mut self.title_custom, value),
            ("name_custom", Assign::Text(value)) => set(&mut self.name_custom, value),
            ("logo", Assign::Text(value)) => set(&mut self.logo, value),
            ("stream_id_custom", Assign::Text(value)) => set(&mut self.stream_id_custom, value),
            ("group", Assign::Text(value)) => set(&mut self.group, value),
            // A text column compared to an int by its digits, the same text either way
            ("tvg_shift", Assign::Text(value)) => set(&mut self.tvg_shift, value),
            ("logo_type", Assign::Text(Some(value))) => set(&mut self.logo_type, value),
            ("enabled", Assign::Bool(value)) => set(&mut self.enabled, value),
            ("epg_map_enabled", Assign::Bool(value)) => set(&mut self.epg_map_enabled, value),
            ("group_id", Assign::Int(value)) => set(&mut self.group_id, value),
            ("epg_channel_id", Assign::Int(value)) => set(&mut self.epg_channel_id, value),
            ("channel", Assign::Int(value)) => set(&mut self.channel, value),
            ("channel_minor", Assign::Int(value)) => set(&mut self.channel_minor, value),
            _ => unreachable!("buildChannelUpdates() has no {column} column"),
        }
    }

    fn response(&self, id: i64) -> Value {
        let or = |first: &Option<String>, second: &Option<String>| json!(first.clone().or_else(|| second.clone()));
        json!({
            "id": id,
            "title": or(&self.title_custom, &self.title),
            "name": or(&self.name_custom, &self.name),
            "logo": or(&self.logo, &self.logo_internal),
            "url": or(&self.url_custom, &self.url),
            "stream_id": or(&self.stream_id_custom, &self.stream_id),
            "enabled": self.enabled,
            "channel_number": self.channel,
            "channel_minor": self.channel_minor,
            "sort_order": self.sort_scaled,
            "group": self.group,
            "group_id": self.group_id,
            "epg_channel_id": self.epg_channel_id,
            "logo_type": self.logo_type,
            "use_epg_logo": self.logo_type == "epg",
            "epg_map_enabled": self.epg_map_enabled,
            "tvg_shift": self.tvg_shift_echo.clone().unwrap_or_else(|| json!(self.tvg_shift)),
        })
    }
}

/// `ChannelController::toggle()`.
pub(super) async fn channel_toggle(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, channel_toggle_response(call).await)
}

async fn channel_toggle_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = call.input.all();
    let ids = ids(input.get("ids"))?;
    let Some(enabled) = boolean(input, "enabled")? else {
        return refuse();
    };
    all_exist("channels", &ids, call.user_id).await?;

    let mut sql = Sql::default();
    sql.push("with \"updated\" as (update \"channels\" set \"enabled\" = ")
        .bool(enabled)
        .push(", \"updated_at\" = cast(")
        .text(fresh_timestamp(call))
        .push(" as timestamp) where \"user_id\" = ")
        .int(call.user_id)
        .push(" and ")
        .in_ints("\"id\"", &ids)
        .push(" and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(" returning 1) select count(*) as \"aggregate\" from \"updated\"");
    let updated = super::count(sql).await?;

    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": format!("{updated} channel(s) updated successfully"),
            "data": {
                "updated_count": updated,
                "enabled": enabled,
                "channel_ids": ids,
            },
        }),
    ))
}

/// `ChannelController::bulkUpdate()`.
pub(super) async fn channel_bulk_update(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, channel_bulk_update_response(call).await)
}

async fn channel_bulk_update_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = call.input.all();
    let ids = match input.get("ids") {
        None => None,
        value => Some(ids(value)?),
    };
    let filter = match input.get("filter") {
        None => None,
        Some(Value::Object(filter)) => Some(Filter {
            playlist_uuid: match string(filter, "playlist_uuid", usize::MAX)? {
                Some(Some(uuid)) => Some(uuid),
                None => None,
                Some(None) => return refuse(),
            },
            group_id: match integer(filter, "group_id", i64::MIN, i64::MAX)? {
                Some(Some(id)) => Some(id),
                None => None,
                Some(None) => return refuse(),
            },
            enabled: boolean(filter, "enabled")?,
            is_vod: boolean(filter, "is_vod")?,
        }),
        Some(_) => return refuse(),
    };
    let updates_input = match input.get("updates") {
        Some(Value::Object(updates)) if !updates.is_empty() => updates,
        _ => return refuse(),
    };
    let updates = ChannelInput::parse(updates_input)?;
    // Validated, but not columns `buildChannelUpdates()` writes
    integer(updates_input, "channel", 0, i64::MAX)?;
    numeric(updates_input, "sort")?;
    // A text column compared to a bound integer is a Postgres error in the editor
    if matches!(updates.tvg_shift, Some(Some((Value::Number(_), _)))) {
        return refuse();
    }
    if let Some(ids) = &ids {
        all_exist("channels", ids, call.user_id).await?;
    }
    updates.check_exists(call.user_id).await?;

    if ids.is_none() && filter.is_none() {
        return Ok(unprocessable("Either ids or filter must be provided"));
    }

    // `resolvePlaylistByUuid()`; an unknown uuid filters nothing
    let mut playlist_id = None;
    if let Some(uuid) = filter.as_ref().and_then(|filter| filter.playlist_uuid.as_ref())
        && let Some(playlist) = output::resolve(uuid).await?
    {
        // Another kind's id would be read as a standard playlist's
        if playlist.kind != Kind::Standard {
            return refuse();
        }
        playlist_id = Some(playlist.id);
    }

    let group_name = updates.group_name(call.user_id).await?;
    let (columns, applied) = updates.updates(group_name);
    if columns.is_empty() {
        return Ok(unprocessable("No valid updates were provided"));
    }

    let mut sql = Sql::default();
    sql.push("with \"updated\" as (update \"channels\" set ");
    for (column, assign) in &columns {
        sql.push(&format!("\"{column}\" = "));
        assign.bind(&mut sql);
        sql.push(", ");
    }
    sql.push("\"updated_at\" = cast(")
        .text(fresh_timestamp(call))
        .push(" as timestamp) where \"user_id\" = ")
        .int(call.user_id);
    if let Some(ids) = &ids {
        sql.push(" and ").in_ints("\"id\"", ids);
    }
    if let Some(playlist_id) = playlist_id {
        sql.push(" and \"playlist_id\" = ").int(playlist_id);
    }
    if let Some(filter) = &filter {
        if let Some(group_id) = filter.group_id {
            sql.push(" and \"group_id\" = ").int(group_id);
        }
        if let Some(enabled) = filter.enabled {
            sql.push(" and \"enabled\" = ").bool(enabled);
        }
        if let Some(is_vod) = filter.is_vod {
            sql.push(" and \"is_vod\" = ").bool(is_vod);
        }
    }
    // Only rows where at least one target column differs
    sql.push(" and (");
    for (index, (column, assign)) in columns.iter().enumerate() {
        if index > 0 {
            sql.push(" or ");
        }
        if assign.is_null() {
            sql.push(&format!("\"{column}\" is not null"));
        } else {
            sql.push(&format!("(\"{column}\" is null or \"{column}\" != "));
            assign.bind(&mut sql);
            sql.push(")");
        }
    }
    sql.push(") and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(" returning 1) select count(*) as \"aggregate\" from \"updated\"");
    let updated = super::count(sql).await?;

    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": format!("{updated} channel(s) updated successfully"),
            "data": {
                "updated_count": updated,
                "updates_applied": applied,
            },
        }),
    ))
}

/// `bulkUpdate()`'s `filter`.
struct Filter {
    playlist_uuid: Option<String>,
    group_id: Option<i64>,
    enabled: Option<bool>,
    is_vod: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: Value) -> Result<ChannelInput, Refused> {
        ChannelInput::parse(body.as_object().unwrap())
    }

    #[test]
    fn hands_the_editor_values_its_validator_might_refuse() {
        for body in [
            json!({ "url": "https://stream.test/a" }),
            json!({ "title": " padded" }),
            json!({ "title": "" }),
            json!({ "title": 5 }),
            json!({ "enabled": 1 }),
            json!({ "enabled": null }),
            json!({ "tvg_shift": 1.5 }),
            json!({ "tvg_shift": "1e3" }),
            json!({ "channel_minor": 0 }),
            json!({ "channel_number": -1 }),
            json!({ "sort_order": -1 }),
            json!({ "sort_order": 0.1234567890123456 }),
            json!({ "logo_type": null }),
            json!({ "group_id": 1.0 }),
        ] {
            assert!(parse(body.clone()).is_err(), "{body}");
        }
    }

    #[test]
    fn binds_numbers_as_php_casts_them() {
        let input = parse(json!({ "sort_order": 2.0, "tvg_shift": "-1.5" })).ok().unwrap();
        assert_eq!(input.sort_order.flatten().map(|(_, text)| text), Some("2".into()));
        assert_eq!(input.tvg_shift.flatten().map(|(_, text)| text), Some("-1.5".into()));
        let input = parse(json!({ "sort_order": 3, "tvg_shift": 4 })).ok().unwrap();
        assert_eq!(input.sort_order.flatten().map(|(_, text)| text), Some("3".into()));
        assert_eq!(input.tvg_shift.flatten().map(|(_, text)| text), Some("4".into()));
    }

    #[test]
    fn builds_updates_like_build_channel_updates() {
        let input = parse(json!({ "channel_number": 7, "channel_minor": 2, "group_id": null, "group": "Loose", "use_epg_logo": false }))
            .ok()
            .unwrap();
        let (updates, applied) = input.updates(None);
        let columns: Vec<_> = updates.iter().map(|(column, _)| *column).collect();
        assert_eq!(columns, ["group_id", "group", "channel", "channel_minor", "logo_type"]);
        assert_eq!(
            Value::Object(applied),
            json!({ "group_id": null, "group": "Loose", "channel_number": 7, "channel_minor": 2, "logo_type": "channel", "use_epg_logo": false })
        );
    }
}
