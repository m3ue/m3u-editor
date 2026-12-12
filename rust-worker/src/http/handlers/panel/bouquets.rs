//! The bouquet actions other resources share (`App\Panel\Bouquets\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Call, hand_back};
use crate::http::response::php_json;
use crate::models::{Bouquet, Category, Group};
use crate::playlist::bouquets::{self, Added, Named};
use crate::playlist::groups::groups;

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
    let records = records
        .into_iter()
        .map(|(_, playlist_id, name)| Named { playlist_id, name })
        .collect();

    let now = call.fresh_timestamp();
    Ok(
        match bouquets::add(call.user.id, input.bouquet, &input.r#type, records, now).await? {
            Added::NotFound => php_json(200, &json!({ "status": "not_found" })),
            Added::Mismatch => php_json(200, &json!({ "status": "mismatch" })),
            // anything but the shape the editor writes is left to it
            Added::Malformed => return Err(hand_back()),
            Added::Added { added, existing } => {
                php_json(200, &json!({ "status": "added", "added": added, "existing": existing }))
            }
        },
    )
}

/// `CleanUpBouquets`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `bouquets/clean-up` (`CleanUpBouquets`): each bouquet's selections that no longer resolve
/// on its target are removed (`Bouquet::removeStaleSelectionNames()`); answers with the names
/// removed (`staleSelectionNames()`, unique across the bouquets).
pub(super) async fn clean_up(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let bouquets = call
        .owned_records(
            Bouquet::query(),
            Bouquet::id,
            Bouquet::user_id,
            &ids,
            "Bouquet not found.",
        )
        .await?;
    let mut removed: Vec<String> = Vec::new();
    for bouquet in bouquets {
        let names = bouquets::remove_stale(bouquet, call.fresh_timestamp())
            .await?
            .ok_or_else(hand_back)?;
        for name in names {
            if !removed.contains(&name) {
                removed.push(name);
            }
        }
    }
    Ok(php_json(200, &json!({ "removed": removed })))
}
