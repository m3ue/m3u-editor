//! A user's table columns (Filament's column manager with `reorderableColumns()`): which
//! toggleable columns show and the order they're in, kept per table in
//! `table_column_preferences`, as the old panel's `SyncTableColumnPreferences` kept them, so they
//! follow the user across sessions and browsers. Every page gets them in its shared props.

use std::collections::BTreeMap;

use laravel::db::{self, Values};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::models::{TableColumnPreference, User};

/// The new UI's keys, apart from the old panel's hashed ones.
const PREFIX: &str = "ui:";

/// The most columns a table's preference holds.
const MAX_COLUMNS: usize = 200;

/// The user's saved columns, by table key.
pub async fn for_user(user_id: i64) -> laravel::Result<BTreeMap<String, Value>> {
    Ok(TableColumnPreference::query()
        .filter(TableColumnPreference::user_id.eq(user_id))
        .filter(TableColumnPreference::table_key.like(format!("{PREFIX}%")))
        .get()
        .await?
        .into_iter()
        .map(|preference| (preference.table_key, preference.value))
        .collect())
}

#[laravel::input]
#[validate(anyone)]
pub struct SaveInput {
    #[validate(required, max_length(255))]
    key: String,
    /// Every column's name, in the order they're shown.
    #[serde(default)]
    order: Vec<String>,
    /// The toggleable columns the user switched on or off.
    #[serde(default)]
    shown: BTreeMap<String, bool>,
}

/// Saves a table's columns.
pub async fn save(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<SaveInput>,
) -> laravel::Result<Json<Value>> {
    laravel::abort_if(
        !input.key.starts_with(PREFIX) || input.order.len() > MAX_COLUMNS || input.shown.len() > MAX_COLUMNS,
        422,
    )?;
    let encoded = json!({"order": input.order, "shown": input.shown}).to_string();
    let now = laravel::now();
    let existing = TableColumnPreference::query()
        .filter(TableColumnPreference::user_id.eq(user.id))
        .filter(TableColumnPreference::table_key.eq(&input.key))
        .first()
        .await?;
    match existing {
        Some(preference) => {
            db::table("table_column_preferences")
                .filter(db::col("id").eq(preference.id))
                .update(
                    Values::new()
                        .set("value", db::raw!("{encoded}::json"))
                        .set("updated_at", now),
                )
                .await?;
        }
        None => {
            db::table("table_column_preferences")
                .insert_get_id(
                    Values::new()
                        .set("user_id", user.id)
                        .set("table_key", input.key)
                        .set("value", db::raw!("{encoded}::json"))
                        .set("created_at", now.clone())
                        .set("updated_at", now),
                    "id",
                )
                .await?;
        }
    }
    Ok(Json(json!({"saved": true})))
}

#[laravel::input]
#[validate(anyone)]
pub struct ResetInput {
    #[validate(required, max_length(255))]
    key: String,
}

/// Puts a table's columns back to their defaults.
pub async fn reset(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ResetInput>,
) -> laravel::Result<Json<Value>> {
    laravel::abort_if(!input.key.starts_with(PREFIX), 422)?;
    TableColumnPreference::query()
        .filter(TableColumnPreference::user_id.eq(user.id))
        .filter(TableColumnPreference::table_key.eq(&input.key))
        .delete()
        .await?;
    Ok(Json(json!({"reset": true})))
}
