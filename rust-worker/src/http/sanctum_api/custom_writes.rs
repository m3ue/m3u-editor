//! The token API's Custom Playlist writes (`CustomPlaylistController`): attaching and
//! detaching channels (queued for the editor's jobs, as the controller queues them), a
//! channel's pivot and group, and the playlist's group tags. Group tags are Spatie tags; a
//! name this module would create or rename is printable ASCII in the `en` locale, so its
//! JSON and slug read the same as the editor writes them.

use laravel::db::sqlx::Row as _;
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::super::response::php_json;
use super::writes::{Field, all_exist, answer, fresh_timestamp, integer, numeric, refuse, string, unprocessable};
use super::{Call, Refused, not_found, owned_custom_playlist};
use crate::playlist::output::Playlist;
use crate::playlist::output::alias::tag_name;
use crate::playlist::output::channels::Sql;

/// The morph types the tag pivot (`taggables`) stores.
const CHANNEL_MORPH: &str = "App\\Models\\Channel";
const CUSTOM_PLAYLIST_MORPH: &str = "custom_playlist";

/// The playlist, or the editor's 404 or 403.
async fn playlist(call: &Call<'_>, uuid: &str) -> Result<Result<Playlist, Response>, Refused> {
    Ok(owned_custom_playlist(call, uuid).await?)
}

/// Whether the app locale is the `en` the tag JSON is keyed by.
fn english() -> bool {
    crate::config::editor()
        .app_locale
        .as_deref()
        .is_none_or(|locale| locale == "en")
}

/// A tag name this module may create or rename (see the module docs).
fn tag_text(input: &Map<String, Value>, key: &str) -> Result<Field<String>, Refused> {
    let field = string(input, key, 255)?;
    if let Some(Some(text)) = &field
        && !(english() && text.bytes().all(|byte| (0x20..0x7f).contains(&byte)))
    {
        return refuse();
    }
    Ok(field)
}

/// `Str::slug()` of printable ASCII (which `Str::ascii()` leaves alone).
fn slug(title: &str) -> String {
    let replaced = collapse_underscores(title).replace('@', "-at-").to_lowercase();
    let kept: String = replaced
        .chars()
        .filter(|character| *character == '-' || character.is_alphanumeric() || character.is_whitespace())
        .collect();
    let mut slug = String::with_capacity(kept.len());
    let mut in_run = false;
    for character in kept.chars() {
        if character == '-' || character.is_whitespace() {
            if !in_run {
                slug.push('-');
            }
            in_run = true;
        } else {
            slug.push(character);
            in_run = false;
        }
    }
    slug.trim_matches('-').to_owned()
}

/// `preg_replace('![_]+!u', '-', $title)`.
fn collapse_underscores(title: &str) -> String {
    let mut collapsed = String::with_capacity(title.len());
    let mut in_run = false;
    for character in title.chars() {
        if character == '_' {
            if !in_run {
                collapsed.push('-');
            }
            in_run = true;
        } else {
            collapsed.push(character);
            in_run = false;
        }
    }
    collapsed
}

/// A translatable column's JSON as `HasTranslations` writes one `en` value.
fn translation(text: &str) -> String {
    json!({ "en": text }).to_string()
}

/// A tag row's id, `name` JSON and sort position.
struct TagRow {
    id: i64,
    name: Value,
    order_column: Option<i64>,
}

impl TagRow {
    /// `CustomPlaylistGroupResource`.
    fn resource(&self) -> Value {
        json!({ "id": self.id, "name": tag_name(&self.name), "order_column": self.order_column })
    }
}

fn decoded(text: Option<String>) -> Value {
    text.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

/// `Tag::findOrCreate($name, $type)`: the first tag of the type whose `en` name or slug is
/// the name, else a new one at the end of every tag's order.
async fn find_or_create_tag(call: &Call<'_>, name: &str, kind: &str) -> Result<TagRow, Refused> {
    let mut sql = Sql::default();
    sql.push("select \"id\", \"name\"::text as \"name\", \"slug\"::text as \"slug\", \"order_column\" from \"tags\" where \"type\" = ")
        .text(kind.to_owned())
        .push(" and ((\"name\"->>'en') in (")
        .text(name.to_owned())
        .push(") or (\"slug\"->>'en') in (")
        .text(name.to_owned())
        .push("))");
    for row in sql.fetch_all().await? {
        let tag_name = decoded(row.try_get("name")?);
        let tag_slug = decoded(row.try_get("slug")?);
        // `matchesString()`
        if tag_name.get("en").and_then(Value::as_str) == Some(name)
            || tag_slug.get("en").and_then(Value::as_str) == Some(name)
        {
            return Ok(TagRow {
                id: row.try_get("id")?,
                name: tag_name,
                order_column: row.try_get::<Option<i32>, _>("order_column")?.map(i64::from),
            });
        }
    }

    let now = fresh_timestamp(call);
    let mut insert = Sql::default();
    insert
        .push("insert into \"tags\" (\"name\", \"type\", \"slug\", \"order_column\", \"updated_at\", \"created_at\") values (cast(")
        .text(translation(name))
        .push(" as json), ")
        .text(kind.to_owned())
        .push(", cast(")
        .text(translation(&slug(name)))
        .push(" as json), (select coalesce(max(\"order_column\"), 0) + 1 from \"tags\"), cast(")
        .text(now.clone())
        .push(" as timestamp), cast(")
        .text(now)
        .push(" as timestamp)) returning \"id\", \"order_column\"");
    let rows = insert.fetch_all().await?;
    let Some(row) = rows.first() else {
        return refuse();
    };
    Ok(TagRow {
        id: row.try_get("id")?,
        name: json!({ "en": name }),
        order_column: row.try_get::<Option<i32>, _>("order_column")?.map(i64::from),
    })
}

/// `attachTag()` (`syncWithoutDetaching()` on the tag pivot).
async fn attach_tag(tag_id: i64, taggable_id: i64, morph: &str) -> laravel::Result<()> {
    let mut sql = Sql::default();
    sql.push("insert into \"taggables\" (\"tag_id\", \"taggable_id\", \"taggable_type\") values (")
        .int(tag_id)
        .push(", ")
        .int(taggable_id)
        .push(", ")
        .text(morph.to_owned())
        .push(") on conflict do nothing");
    sql.fetch_all().await?;
    Ok(())
}

/// `$playlist->groupTags()` ids, as a subquery.
fn group_tag_ids(sql: &mut Sql, playlist: &Playlist) {
    sql.push("select \"tags\".\"id\" from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" where \"taggables\".\"taggable_id\" = ")
        .int(playlist.id)
        .push(" and \"taggables\".\"taggable_type\" = ")
        .text(CUSTOM_PLAYLIST_MORPH)
        .push(" and \"type\" = ")
        .text(playlist.uuid.clone());
}

/// `CustomPlaylistController::createGroup()`.
pub(super) async fn create_group(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    answer(call, create_group_response(call, uuid).await)
}

async fn create_group_response(call: &Call<'_>, uuid: &str) -> Result<Response, Refused> {
    let playlist = match playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let Some(Some(name)) = tag_text(call.input.all(), "name")? else {
        return refuse();
    };
    let tag = find_or_create_tag(call, &name, &playlist.uuid).await?;
    attach_tag(tag.id, playlist.id, CUSTOM_PLAYLIST_MORPH).await?;
    Ok(php_json(
        201,
        &json!({ "success": true, "message": "Group created successfully", "data": tag.resource() }),
    ))
}

/// `CustomPlaylistController::updateGroup()`.
pub(super) async fn update_group(call: &Call<'_>, uuid: &str, id: i64) -> laravel::Result<Response> {
    answer(call, update_group_response(call, uuid, id).await)
}

async fn update_group_response(call: &Call<'_>, uuid: &str, id: i64) -> Result<Response, Refused> {
    let playlist = match playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let mut sql = Sql::default();
    sql.push("select \"tags\".\"id\", \"tags\".\"name\"::text as \"name\", \"tags\".\"slug\"::text as \"slug\", \"tags\".\"order_column\" from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" where \"taggables\".\"taggable_id\" = ")
        .int(playlist.id)
        .push(" and \"taggables\".\"taggable_type\" = ")
        .text(CUSTOM_PLAYLIST_MORPH)
        .push(" and \"type\" = ")
        .text(playlist.uuid.clone())
        .push(" and \"tags\".\"id\" = ")
        .int(id)
        .push(" limit 1");
    let Some(row) = sql.fetch_all().await?.into_iter().next() else {
        return Ok(not_found("Group not found"));
    };

    let input = call.input.all();
    let name = match tag_text(input, "name")? {
        Some(None) => return refuse(),
        name => name.flatten(),
    };
    let order_column = match integer(input, "order_column", 0, i64::from(i32::MAX))? {
        Some(None) => return refuse(),
        order_column => order_column.flatten(),
    };
    if name.is_none() && order_column.is_none() {
        return Ok(unprocessable("No changes provided"));
    }

    // Only a tag translated into `en` alone is renamed here (`setTranslation()` merges)
    let only_english = |value: &Value, null_ok: bool| match value {
        Value::Object(map) => map.keys().all(|key| key == "en"),
        Value::Null => null_ok,
        _ => false,
    };
    let current_name = decoded(row.try_get("name")?);
    let current_slug = decoded(row.try_get("slug")?);
    let Some(current_text) = current_name.get("en").and_then(Value::as_str).map(str::to_owned) else {
        return refuse();
    };
    if !only_english(&current_name, false) || !only_english(&current_slug, true) {
        return refuse();
    }
    let current_order = row.try_get::<Option<i32>, _>("order_column")?.map(i64::from);

    // `save()`: the `saving` hook regenerates the slug from the (new) name first
    let new_text = name.unwrap_or_else(|| current_text.clone());
    let new_slug = json!({ "en": slug(&new_text) });
    let mut update = Sql::default();
    update.push("update \"tags\" set ");
    let mut dirty = false;
    if new_text != current_text {
        update
            .push("\"name\" = cast(")
            .text(translation(&new_text))
            .push(" as json), ");
        dirty = true;
    }
    if new_slug != current_slug {
        update
            .push("\"slug\" = cast(")
            .text(new_slug.to_string())
            .push(" as json), ");
        dirty = true;
    }
    if let Some(order) = order_column
        && Some(order) != current_order
    {
        update.push("\"order_column\" = ").int(order).push(", ");
        dirty = true;
    }
    if dirty {
        update
            .push("\"updated_at\" = cast(")
            .text(fresh_timestamp(call))
            .push(" as timestamp) where \"id\" = ")
            .int(id);
        update.fetch_all().await?;
    }

    let tag = TagRow {
        id,
        name: json!({ "en": new_text }),
        order_column: order_column.or(current_order),
    };
    Ok(php_json(
        200,
        &json!({ "success": true, "message": "Group updated successfully", "data": tag.resource() }),
    ))
}

/// `required|array|min:1` channel ids the user owns.
async fn channel_ids(call: &Call<'_>) -> Result<Vec<i64>, Refused> {
    let Some(Value::Array(items)) = call.input.all().get("ids") else {
        return refuse();
    };
    let ids: Vec<i64> = items
        .iter()
        .map(|item| item.as_i64().ok_or(Refused::Editor))
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return refuse();
    }
    all_exist("channels", &ids, call.user_id).await?;
    Ok(ids)
}

/// `CustomPlaylistController::attachChannels()`.
pub(super) async fn attach_channels(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    answer(call, attach_channels_response(call, uuid).await)
}

async fn attach_channels_response(call: &Call<'_>, uuid: &str) -> Result<Response, Refused> {
    let playlist = match playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let input = call.input.all();
    let group = string(input, "group", 255)?.flatten();
    let channel_number = integer(input, "channel_number", 0, i64::from(i32::MAX))?.flatten();
    let channel_minor = integer(input, "channel_minor", 1, 9999)?.flatten();
    let ids = channel_ids(call).await?;
    let channel_minor = channel_number.and(channel_minor);

    if channel_number.is_some() && ids.len() != 1 {
        return Ok(unprocessable(
            "channel_number can only be set when attaching a single channel",
        ));
    }
    if let Some(number) = channel_number {
        // The pivot row now, so the number applies before the queued attach runs
        let mut sql = Sql::default();
        sql.push("insert into \"channel_custom_playlist\" (\"channel_id\", \"custom_playlist_id\") select ")
            .int(ids[0])
            .push(", ")
            .int(playlist.id)
            .push(" where not exists (select 1 from \"channel_custom_playlist\" where \"custom_playlist_id\" = ")
            .int(playlist.id)
            .push(" and \"channel_id\" = ")
            .int(ids[0])
            .push(")");
        sql.fetch_all().await?;
        let mut update = Sql::default();
        update
            .push("update \"channel_custom_playlist\" set \"channel_number\" = ")
            .int(number)
            .push(", \"channel_minor\" = ");
        match channel_minor {
            Some(minor) => update.int(minor),
            None => update.push("null"),
        };
        update
            .push(" where \"custom_playlist_id\" = ")
            .int(playlist.id)
            .push(" and \"channel_id\" in (")
            .int(ids[0])
            .push(")");
        update.fetch_all().await?;
    }

    let mut data = json!({ "mode": "select" });
    if let Some(group) = &group {
        data["category"] = json!(group);
    }
    super::request_job(
        "custom_playlist_attach",
        json!({ "user_id": call.user_id, "item_ids": ids, "custom_playlist_id": playlist.id, "data": data }),
    )
    .await?;
    Ok(php_json(
        202,
        &json!({
            "success": true,
            "message": format!("Attach job for {} channel(s) has been queued", ids.len()),
            "data": {
                "custom_playlist_uuid": playlist.uuid,
                "queued_channel_ids": ids,
                "group": group,
                "channel_number_applied": channel_number,
                "channel_minor_applied": channel_minor,
            },
        }),
    ))
}

/// `CustomPlaylistController::detachChannels()`.
pub(super) async fn detach_channels(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    answer(call, detach_channels_response(call, uuid).await)
}

async fn detach_channels_response(call: &Call<'_>, uuid: &str) -> Result<Response, Refused> {
    let playlist = match playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let ids = channel_ids(call).await?;
    super::request_job(
        "custom_playlist_detach",
        json!({ "user_id": call.user_id, "item_ids": ids, "custom_playlist_id": playlist.id }),
    )
    .await?;
    Ok(php_json(
        202,
        &json!({
            "success": true,
            "message": format!("Detach job for {} channel(s) has been queued", ids.len()),
            "data": { "custom_playlist_uuid": playlist.uuid, "queued_channel_ids": ids },
        }),
    ))
}

/// `CustomPlaylistController::updateChannelPivot()`.
pub(super) async fn update_channel_pivot(call: &Call<'_>, uuid: &str, id: i64) -> laravel::Result<Response> {
    answer(call, update_channel_pivot_response(call, uuid, id).await)
}

async fn update_channel_pivot_response(call: &Call<'_>, uuid: &str, id: i64) -> Result<Response, Refused> {
    let playlist = match playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let mut attached = Sql::default();
    attached
        .push("select \"channels\".\"id\" from \"channels\" inner join \"channel_custom_playlist\" on \"channels\".\"id\" = \"channel_custom_playlist\".\"channel_id\" where \"channel_custom_playlist\".\"custom_playlist_id\" = ")
        .int(playlist.id)
        .push(" and \"channels\".\"user_id\" = ")
        .int(call.user_id)
        .push(" and \"channels\".\"id\" = ")
        .int(id)
        .push(" and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(" limit 1");
    if attached.fetch_all().await?.is_empty() {
        return Ok(not_found("Channel is not attached to this custom playlist"));
    }

    let input = call.input.all();
    let group = tag_text(input, "group")?;
    let channel_number = integer(input, "channel_number", 0, i64::from(i32::MAX))?;
    let channel_minor = integer(input, "channel_minor", 1, 9999)?;
    let sort = numeric(input, "sort")?;
    if group.is_none() && channel_number.is_none() && channel_minor.is_none() && sort.is_none() {
        return Ok(unprocessable("No changes provided"));
    }

    // A new number replaces the whole number, sub-channel part included
    let channel_minor = match channel_number {
        Some(number) => Some(number.and(channel_minor.flatten())),
        None => channel_minor,
    };
    let mut pivot = Sql::default();
    pivot.push("update \"channel_custom_playlist\" set ");
    let mut assignments = 0;
    for (column, value) in [("channel_number", channel_number), ("channel_minor", channel_minor)] {
        if let Some(value) = value {
            if assignments > 0 {
                pivot.push(", ");
            }
            pivot.push(&format!("\"{column}\" = "));
            match value {
                Some(value) => pivot.int(value),
                None => pivot.push("null"),
            };
            assignments += 1;
        }
    }
    if let Some(sort) = &sort {
        if assignments > 0 {
            pivot.push(", ");
        }
        match sort {
            Some((_, text)) => pivot.push("\"sort\" = cast(").text(text.clone()).push(" as numeric)"),
            None => pivot.push("\"sort\" = null"),
        };
        assignments += 1;
    }
    if assignments > 0 {
        pivot
            .push(" where \"custom_playlist_id\" = ")
            .int(playlist.id)
            .push(" and \"channel_id\" in (")
            .int(id)
            .push(")");
        pivot.fetch_all().await?;
    }

    match group {
        // `detachTags($playlist->groupTags()->get())`
        Some(None) => {
            let mut detach = Sql::default();
            detach
                .push("delete from \"taggables\" where \"taggable_type\" = ")
                .text(CHANNEL_MORPH)
                .push(" and \"taggable_id\" = ")
                .int(id)
                .push(" and \"tag_id\" in (");
            group_tag_ids(&mut detach, &playlist);
            detach.push(")");
            detach.fetch_all().await?;
        }
        // `retagItems()` onto the (new) tag
        Some(Some(name)) => {
            let tag = find_or_create_tag(call, &name, &playlist.uuid).await?;
            attach_tag(tag.id, playlist.id, CUSTOM_PLAYLIST_MORPH).await?;
            let mut untag = Sql::default();
            untag
                .push("delete from \"taggables\" where \"taggable_type\" = ")
                .text(CHANNEL_MORPH)
                .push(" and \"taggable_id\" in (")
                .int(id)
                .push(") and \"tag_id\" in (");
            group_tag_ids(&mut untag, &playlist);
            untag.push(")");
            untag.fetch_all().await?;
            attach_tag(tag.id, id, CHANNEL_MORPH).await?;
        }
        None => {}
    }

    let mut reload = Sql::default();
    reload
        .push("select \"channel_number\", \"channel_minor\", \"sort\"::float8 as \"sort\", (select \"tags\".\"name\"::text from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" where \"taggables\".\"taggable_id\" = ")
        .int(id)
        .push(" and \"taggables\".\"taggable_type\" = ")
        .text(CHANNEL_MORPH)
        .push(" and \"type\" = ")
        .text(playlist.uuid.clone())
        .push(" order by \"order_column\" asc limit 1) as \"tag\" from \"channel_custom_playlist\" where \"custom_playlist_id\" = ")
        .int(playlist.id)
        .push(" and \"channel_id\" = ")
        .int(id)
        .push(" limit 1");
    let Some(row) = reload.fetch_all().await?.into_iter().next() else {
        return refuse();
    };
    let sort = row.try_get::<Option<f64>, _>("sort")?;
    // PHP writes other floats in exponent form
    if sort.is_some_and(|sort| sort.abs() >= 1e15 || (sort != 0.0 && sort.abs() < 1e-4)) {
        return refuse();
    }
    let tag: Option<String> = row.try_get("tag")?;
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Channel updated successfully",
            "data": {
                "id": id,
                "group": tag.map(|name| tag_name(&decoded(Some(name)))),
                "channel_number": row.try_get::<Option<i32>, _>("channel_number")?,
                "channel_minor": row.try_get::<Option<i16>, _>("channel_minor")?,
                "sort": sort,
            },
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_like_str_slug() {
        for (title, expected) in [
            ("Sports HD", "sports-hd"),
            ("a_b--c", "a-b-c"),
            ("Foo@Bar", "foo-at-bar"),
            ("  x  y ", "x-y"),
            ("News & Talk!", "news-talk"),
            ("-lead-", "lead"),
            ("A.B/C", "abc"),
            ("100% Pure", "100-pure"),
            ("a__b", "a-b"),
        ] {
            assert_eq!(slug(title), expected, "{title}");
        }
    }
}
