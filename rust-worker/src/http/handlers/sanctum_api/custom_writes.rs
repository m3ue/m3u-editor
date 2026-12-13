//! The token API's Custom Playlist writes (`CustomPlaylistController`): attaching and
//! detaching channels (queued for the editor's jobs, as the controller queues them), a
//! channel's pivot and group, and the playlist's group tags, each after its rules (`rules`).
//! Group tags are Spatie tags, keyed by the `en` locale this module writes them in.

use laravel::db::{self, Builder, Raw, Selection, Values, col};
use laravel::numeric::Decimal;
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::writes::{Field, answer, fresh_timestamp, integer, numeric, refuse, string, unprocessable};
use super::{Call, Refused, not_found, owned_custom_playlist, rules, validated};
use crate::custom_playlist::items::Request;
use crate::http::response::php_json;
use crate::jobs::{AddItemsToCustomPlaylist, DetachItemsFromCustomPlaylist};
use crate::models::Tag;
use crate::playlist::output::Playlist;
use crate::playlist::output::alias::tag_name;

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

/// A validated tag name. Another app locale would key the tag's JSON by itself, which this
/// module doesn't write: the editor's 500.
fn tag_text(input: &Map<String, Value>, key: &str) -> Result<Field<String>, Refused> {
    let field = string(input, key, 255)?;
    if matches!(field, Some(Some(_))) && !english() {
        return refuse();
    }
    Ok(field)
}

/// `Str::slug()`: printable ASCII as `Str::ascii()` leaves it, other text transliterated.
fn slug(title: &str) -> String {
    if !title.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return crate::support::strings::slug(title);
    }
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

/// JSON text for a `json` column, stored as written: the builder binds JSON as `jsonb`,
/// whose text Postgres respaces.
fn json_text(text: String) -> Raw {
    db::raw!("cast({text} as json)")
}

/// A tag's columns as `findOrCreate()` and `updateGroup()` compare them.
#[derive(db::FromRow)]
struct StoredTag {
    id: i64,
    name: Value,
    slug: Value,
    order_column: Option<i32>,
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

/// `Tag::findOrCreate($name, $type)`: the first tag of the type whose `en` name or slug is
/// the name, else a new one at the end of every tag's order.
async fn find_or_create_tag(call: &Call<'_>, name: &str, kind: &str) -> Result<TagRow, Refused> {
    let candidates = db::table("tags")
        .select(["id", "name", "slug", "order_column"])
        .filter(col("type").eq(kind))
        .filter(col("name->en").eq(name) | col("slug->en").eq(name))
        .get::<StoredTag>()
        .await?;
    for tag in candidates {
        // `matchesString()`
        if tag.name.get("en").and_then(Value::as_str) == Some(name)
            || tag.slug.get("en").and_then(Value::as_str) == Some(name)
        {
            return Ok(TagRow {
                id: tag.id,
                name: tag.name,
                order_column: tag.order_column.map(i64::from),
            });
        }
    }

    // `SortableTrait`: one past the highest order of every tag
    let order_column = db::table("tags").max::<i32>("order_column").await?.unwrap_or(0) + 1;
    let now = fresh_timestamp(call);
    let id = db::table("tags")
        .insert_get_id(
            Values::new()
                // Through Eloquent's `array` cast (see `auto_sync::find_or_create_tag()`)
                .set(
                    "name",
                    json_text(crate::support::json::json_encode_ascii(&json!({ "en": name }))),
                )
                .set("type", kind)
                .set("slug", json_text(translation(&slug(name))))
                .set("order_column", order_column)
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await?;
    Ok(TagRow {
        id,
        name: json!({ "en": name }),
        order_column: Some(i64::from(order_column)),
    })
}

/// `attachTag()` (`syncWithoutDetaching()` on the tag pivot).
async fn attach_tag(tag_id: i64, taggable_id: i64, morph: &str) -> laravel::Result<()> {
    db::table("taggables")
        .insert_or_ignore(
            Values::new()
                .set("tag_id", tag_id)
                .set("taggable_id", taggable_id)
                .set("taggable_type", morph),
        )
        .await?;
    Ok(())
}

/// `$playlist->groupTags()`.
fn group_tags(playlist: &Playlist) -> Builder {
    Tag::query()
        .select_column("tags.id")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_id").eq(playlist.id))
        .filter(col("taggables.taggable_type").eq(CUSTOM_PLAYLIST_MORPH))
        .filter(col("type").eq(playlist.uuid.clone()))
}

/// A channel's group tags in the playlist (`detachTags($playlist->groupTags()->get())`), as
/// pivot rows.
fn channel_tags(id: i64, playlist: &Playlist) -> Builder {
    db::table("taggables")
        .filter(col("taggable_type").eq(CHANNEL_MORPH))
        .filter(col("taggable_id").eq(id))
        .filter(col("tag_id").is_in(group_tags(playlist)))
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
    let input = validated!(call, &[("name", "required|string|max:255")]);
    let Some(Some(name)) = tag_text(&input, "name")? else {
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
    let Some(row) = group_tags(&playlist)
        .add_select(["tags.name", "tags.slug", "tags.order_column"])
        .filter(col("tags.id").eq(id))
        .first::<StoredTag>()
        .await?
    else {
        return Ok(not_found("Group not found"));
    };

    let input = &validated!(
        call,
        &[
            ("name", "sometimes|string|max:255"),
            ("order_column", "sometimes|integer|min:0")
        ]
    );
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
    let (current_name, current_slug) = (row.name, row.slug);
    let Some(current_text) = current_name.get("en").and_then(Value::as_str).map(str::to_owned) else {
        return refuse();
    };
    if !only_english(&current_name, false) || !only_english(&current_slug, true) {
        return refuse();
    }
    let current_order = row.order_column.map(i64::from);

    // `save()`: the `saving` hook regenerates the slug from the (new) name first
    let new_text = name.unwrap_or_else(|| current_text.clone());
    let new_slug = json!({ "en": slug(&new_text) });
    let mut values = Values::new();
    let mut dirty = false;
    if new_text != current_text {
        values = values.set("name", json_text(translation(&new_text)));
        dirty = true;
    }
    if new_slug != current_slug {
        values = values.set("slug", json_text(new_slug.to_string()));
        dirty = true;
    }
    if let Some(order) = order_column
        && Some(order) != current_order
    {
        values = values.set("order_column", order);
        dirty = true;
    }
    if dirty {
        Tag::query()
            .filter(Tag::id.eq(id))
            .update_values(values.set("updated_at", fresh_timestamp(call)))
            .await?;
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

/// The validated `ids`.
fn channel_ids(input: &Map<String, Value>) -> Result<Vec<i64>, Refused> {
    let Some(Value::Array(items)) = input.get("ids") else {
        return refuse();
    };
    items.iter().map(|item| item.as_i64().ok_or(Refused::Editor)).collect()
}

/// The `ids` rules attaching and detaching share.
const IDS: [(&str, &str); 2] = [("ids", "required|array|min:1"), ("ids.*", "integer|exists:channels")];

/// `CustomPlaylistController::attachChannels()`.
pub(super) async fn attach_channels(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    answer(call, attach_channels_response(call, uuid).await)
}

async fn attach_channels_response(call: &Call<'_>, uuid: &str) -> Result<Response, Refused> {
    let playlist = match playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let input = &validated!(
        call,
        &[
            IDS[0],
            IDS[1],
            ("group", "sometimes|nullable|string|max:255"),
            ("channel_number", "sometimes|nullable|integer|min:0"),
            ("channel_minor", "sometimes|nullable|integer|min:1|max:9999"),
        ]
    );
    let group = string(input, "group", 255)?.flatten();
    let channel_number = integer(input, "channel_number", 0, i64::from(i32::MAX))?.flatten();
    let channel_minor = integer(input, "channel_minor", 1, 9999)?.flatten();
    let ids = channel_ids(input)?;
    let channel_minor = channel_number.and(channel_minor);

    if channel_number.is_some() && ids.len() != 1 {
        return Ok(unprocessable(
            "channel_number can only be set when attaching a single channel",
        ));
    }
    if let Some(number) = channel_number {
        // The pivot row now, so the number applies before the queued attach runs
        let pivot = || {
            db::table("channel_custom_playlist")
                .filter(col("custom_playlist_id").eq(playlist.id))
                .filter(col("channel_id").eq(ids[0]))
        };
        if !pivot().exists().await? {
            db::table("channel_custom_playlist")
                .insert(
                    Values::new()
                        .set("channel_id", ids[0])
                        .set("custom_playlist_id", playlist.id),
                )
                .await?;
        }
        pivot()
            .update(
                Values::new()
                    .set("channel_number", number)
                    .set("channel_minor", channel_minor),
            )
            .await?;
    }

    let mut data = json!({ "mode": "select" });
    if let Some(group) = &group {
        data["category"] = json!(group);
    }
    AddItemsToCustomPlaylist {
        request: Request {
            user_id: call.user_id,
            custom_playlist_id: playlist.id,
            ids: ids.clone(),
            data,
            r#type: "channel".into(),
        },
    }
    .dispatch()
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
    let input = validated!(call, &IDS);
    let ids = channel_ids(&input)?;
    DetachItemsFromCustomPlaylist {
        request: Request {
            user_id: call.user_id,
            custom_playlist_id: playlist.id,
            ids: ids.clone(),
            data: Value::Null,
            r#type: "channel".into(),
        },
    }
    .dispatch()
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
    let attached = db::table("channels")
        .join(
            "channel_custom_playlist",
            col("channels.id").eq(col("channel_custom_playlist.channel_id")),
        )
        .filter(col("channel_custom_playlist.custom_playlist_id").eq(playlist.id))
        .filter(col("channels.user_id").eq(call.user_id))
        .filter(col("channels.id").eq(id))
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .exists()
        .await?;
    if !attached {
        return Ok(not_found("Channel is not attached to this custom playlist"));
    }

    let input = &validated!(
        call,
        &[
            ("group", "sometimes|nullable|string|max:255"),
            ("channel_number", "sometimes|nullable|integer|min:0"),
            ("channel_minor", "sometimes|nullable|integer|min:1|max:9999"),
            ("sort", "sometimes|nullable|numeric|min:0"),
        ]
    );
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
    let mut values = Values::new();
    let mut assignments = 0;
    for (column, value) in [("channel_number", channel_number), ("channel_minor", channel_minor)] {
        if let Some(value) = value {
            values = values.set(column, value);
            assignments += 1;
        }
    }
    if let Some(sort) = &sort {
        let sort = sort.as_ref().and_then(|(_, text)| text.parse::<Decimal>().ok());
        values = values.set("sort", sort);
        assignments += 1;
    }
    if assignments > 0 {
        db::table("channel_custom_playlist")
            .filter(col("custom_playlist_id").eq(playlist.id))
            .filter(col("channel_id").eq(id))
            .update(values)
            .await?;
    }

    match group {
        // `detachTags($playlist->groupTags()->get())`
        Some(None) => {
            channel_tags(id, &playlist).delete().await?;
        }
        // `retagItems()` onto the (new) tag
        Some(Some(name)) => {
            let tag = find_or_create_tag(call, &name, &playlist.uuid).await?;
            attach_tag(tag.id, playlist.id, CUSTOM_PLAYLIST_MORPH).await?;
            channel_tags(id, &playlist).delete().await?;
            attach_tag(tag.id, id, CHANNEL_MORPH).await?;
        }
        None => {}
    }

    let tag = Tag::query()
        .select_column("tags.name")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_id").eq(id))
        .filter(col("taggables.taggable_type").eq(CHANNEL_MORPH))
        .filter(col("type").eq(playlist.uuid.clone()))
        .order_by(col("order_column").asc())
        .limit(1);
    let Some((channel_number, channel_minor, sort, tag)) = db::table("channel_custom_playlist")
        .select([
            col("channel_number").into(),
            col("channel_minor").into(),
            col("sort").into(),
            db::expr(tag).alias("tag"),
        ] as [Selection; 4])
        .filter(col("custom_playlist_id").eq(playlist.id))
        .filter(col("channel_id").eq(id))
        .first::<(Option<i32>, Option<i16>, Option<Decimal>, Option<Value>)>()
        .await?
    else {
        return refuse();
    };
    // `(float)` of the decimal: its nearest double, as `::float8` reads it
    let sort = sort.and_then(|sort| sort.to_f64());
    // PHP writes other floats in exponent form
    if sort.is_some_and(|sort| sort.abs() >= 1e15 || (sort != 0.0 && sort.abs() < 1e-4)) {
        return refuse();
    }
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Channel updated successfully",
            "data": {
                "id": id,
                "group": tag.map(|name| tag_name(&name)),
                "channel_number": channel_number,
                "channel_minor": channel_minor,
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
