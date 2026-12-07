//! The bouquet actions other resources share (`App\Panel\Bouquets\...`).

use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::groups::groups;
use super::{Call, hand_back};
use crate::http::response::php_json;
use crate::models::{Bouquet, Category, Group};
use crate::support::strings;

/// `AddGroupsToBouquet`: the bouquet, and the groups or categories whose names join it.
#[laravel::input]
#[validate(anyone)]
struct AddGroups {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    bouquet: i64,
    #[validate(required, one_of("live", "vod", "category"))]
    r#type: String,
}

/// `bouquets/add-groups` (`AddGroupsToBouquet`): merges the records' stable names into the
/// bouquet's selections, once the bouquet is the user's and on the records' one playlist.
pub(super) async fn add_groups(call: &Call<'_>) -> laravel::Result<Response> {
    let input: AddGroups = call.input().await?;
    // (playlist_id, name_internal ?? name) per record, in the order the ids came
    let records: Vec<(i64, Option<i64>, Option<String>)> = if input.r#type == "category" {
        call.owned(
            Category::query(),
            Category::id,
            Category::user_id,
            &input.ids,
            "Category not found.",
        )
        .await?;
        Category::query()
            .find_many(input.ids.iter().copied())
            .await?
            .into_iter()
            .map(|category| {
                (
                    category.id,
                    category.playlist_id,
                    category.name_internal.or(category.name),
                )
            })
            .collect()
    } else {
        call.owned(groups(), Group::id, Group::user_id, &input.ids, "Group not found.")
            .await?;
        groups()
            .filter(Group::id.is_in(input.ids.iter().copied()))
            .get()
            .await?
            .into_iter()
            .map(|group| (group.id, group.playlist_id, group.name_internal.or(group.name)))
            .collect()
    };
    let mut records = records;
    records.sort_by_key(|(id, ..)| input.ids.iter().position(|selected| selected == id));

    let bouquet = Bouquet::query()
        .filter(Bouquet::user_id.eq(call.user.id))
        .find(input.bouquet)
        .await?;
    let Some(mut bouquet) = bouquet.filter(|bouquet| bouquet.playlist_id.is_some()) else {
        return Ok(php_json(200, &json!({ "status": "not_found" })));
    };

    let mut playlists: Vec<Option<i64>> = Vec::new();
    for (_, playlist_id, _) in &records {
        if !playlists.contains(playlist_id) {
            playlists.push(*playlist_id);
        }
    }
    if playlists.len() != 1 || playlists[0].unwrap_or(0) != bouquet.playlist_id.unwrap_or(0) {
        return Ok(php_json(200, &json!({ "status": "mismatch" })));
    }

    let key = match input.r#type.as_str() {
        "vod" => "selected_vod_groups",
        "category" => "selected_categories",
        _ => "selected_groups",
    };

    // `->filter()->unique()`: drops PHP-falsy names, keeps each name's first occurrence
    let mut names: Vec<String> = Vec::new();
    for (.., name) in records {
        if let Some(name) = name.filter(|name| !strings::falsy(name))
            && !names.contains(&name)
        {
            names.push(name);
        }
    }

    // `$bouquet->group_selections ?? []`; anything but an object (or an empty list) is
    // left to the editor
    let mut selections = match &bouquet.group_selections {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Array(list)) if list.is_empty() => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(hand_back()),
    };
    let current: Vec<String> = match selections.get(key) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(hand_back)?,
        Some(_) => return Err(hand_back()),
    };

    // `array_values(array_unique(array_merge($current, $names)))`
    let mut updated: Vec<String> = Vec::new();
    for name in current.iter().chain(&names) {
        if !updated.contains(name) {
            updated.push(name.clone());
        }
    }
    let added = updated.len() as i64 - current.len() as i64;
    selections.insert(key.into(), json!(updated));

    let selections = Value::Object(selections);
    if bouquet.group_selections.as_ref() != Some(&selections) {
        let now = call.fresh_timestamp();
        bouquet
            .update()
            .group_selections(Some(selections))
            .updated_at(Some(now))
            .await?;
    }

    Ok(php_json(
        200,
        &json!({ "status": "added", "added": added, "existing": names.len() as i64 - added }),
    ))
}
