//! "Add Series" (`ListSeries`' header action over `SeriesResource::getFormSteps()`): one of
//! an Xtream source's provider categories, and its series picked (or all of them), imported
//! with their episodes and metadata by `SyncXtreamSeries`.

use laravel::auth::Authenticated;
use laravel::model::create;
use laravel::prelude::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::PATH;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Choice, Field, Icon, toast};
use crate::jobs::SyncXtreamSeries;
use crate::media::vod_metadata::{Session, Xtream};
use crate::models::{Category, Playlist, User};
use crate::playlist::xtream_account::SeriesOptions;
use crate::playlist::xtream_connection;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json, lang, php_cache, strings};

/// The header action, offered while the user has an Xtream source.
pub fn action(sources: &[(String, String)]) -> Action {
    let no_source = [("playlist", Value::Null)];
    Action::post("add_series", "Add Series", format!("{PATH}/add"))
        .icon(Icon::Plus)
        .confirm(
            "Add Series",
            Some("Select the source Series you would like to add."),
            "Import Series Episodes & Metadata",
        )
        .field(
            Field::select("playlist", "Source", sources.to_vec())
                .required()
                .help("Select the Xtream source to add Series from.")
                .sets_on_change(None, &[("category", Value::Null), ("series", json!([]))]),
        )
        .field(
            Field::select("category", "Series Category", Vec::<(String, String)>::new())
                .required()
                .placeholder("Select a category")
                .options_from(format!("{PATH}/add/categories"), &["playlist"])
                .help("Select the category you would like to add Series from.")
                .sets_on_change(None, &[("series", json!([]))])
                .hidden_when_all(&no_source),
        )
        .field(
            Field::toggle("import_all", "Import all Series from this category")
                .hint("This could take a while depending on the number of Series in the category.")
                .hidden_when_all(&[("category", Value::Null)]),
        )
        .field(
            Field::multi_select("series", "Series", Vec::new())
                .options_from(format!("{PATH}/add/series"), &["playlist", "category"])
                .help("Select the Series you would like to import.")
                .hidden_when_all(&[("import_all", json!(true))]),
        )
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ListingQuery {
    playlist: Option<String>,
    category: Option<String>,
}

/// What "Add Series" posts.
#[laravel::input]
#[validate(anyone)]
pub struct AddForm {
    #[validate(required, label = "Source")]
    playlist: i64,
    #[validate(required, label = "Series Category")]
    category: i64,
    #[serde(default)]
    series: Vec<Value>,
    #[serde(default)]
    import_all: bool,
}

/// The user's Xtream source, with its provider connection.
async fn source(user: &User, playlist: Option<&str>) -> laravel::Result<Option<(Playlist, Xtream)>> {
    let Some(id) = playlist.and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(None);
    };
    let Some(playlist) = Playlist::query()
        .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user.id) & Playlist::xtream.eq(true))
        .first()
        .await?
    else {
        return Ok(None);
    };
    Ok(xtream_connection::connection(playlist.id)
        .await?
        .map(|xtream| (playlist, xtream)))
}

/// A provider listing, cached a minute as the wizard's `Cache::remember()` keeps it.
async fn listing(xtream: &Xtream, action: &str, category: Option<&str>) -> laravel::Result<Vec<Value>> {
    let account = format!(
        "{}|{}|{}|{action}|{}",
        xtream.server,
        xtream.username,
        xtream.password,
        category.unwrap_or_default()
    );
    let key = format!("ui_add_series:{}", hex::encode(Sha256::digest(account.as_bytes())));
    if let Some(Value::Array(items)) = php_cache::get(&key).await {
        return Ok(items);
    }
    let settings = GeneralSettings::load().await?;
    let rate_limited = xtream_connection::is_rate_limited(xtream).await;
    let session = Session::new(
        xtream.clone(),
        xtream_connection::provider_throttle(&settings),
        rate_limited,
    );
    let url = match category {
        Some(id) => session.action_url(action, "category_id", id),
        None => session.listing_url(action),
    };
    let items = match session.provider.throttled_task(|| session.call(&url, 60)).await {
        Ok(Ok(Value::Array(items))) => items,
        Ok(Ok(Value::Object(items))) => items.into_iter().map(|(_, item)| item).collect(),
        _ => Vec::new(),
    };
    if !items.is_empty() {
        php_cache::put(&key, &Value::Array(items.clone()), 60).await;
    }
    Ok(items)
}

fn text(item: &Value, key: &str) -> String {
    item.get(key).map(json::to_string).unwrap_or_default()
}

/// The source's provider series categories.
pub async fn categories(
    user: Authenticated<User>,
    Query(query): Query<ListingQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let Some((_, xtream)) = source(&user, query.playlist.as_deref()).await? else {
        return Ok(Json(Vec::new()));
    };
    let choices = listing(&xtream, "get_series_categories", None)
        .await?
        .iter()
        .map(|category| Choice::new(&text(category, "category_id"), &text(category, "category_name")))
        .filter(|choice| !choice.value.is_empty())
        .collect();
    Ok(Json(choices))
}

/// The category's provider series.
pub async fn series(
    user: Authenticated<User>,
    Query(query): Query<ListingQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let (Some((_, xtream)), Some(category)) = (
        source(&user, query.playlist.as_deref()).await?,
        query.category.filter(|id| !id.is_empty()),
    ) else {
        return Ok(Json(Vec::new()));
    };
    let choices = listing(&xtream, "get_series", Some(&category))
        .await?
        .iter()
        .map(|series| Choice::new(&text(series, "series_id"), &text(series, "name")))
        .filter(|choice| !choice.value.is_empty())
        .collect();
    Ok(Json(choices))
}

/// "Add Series" (`ImportSeries`, then `SyncXtreamSeries::handle()`): the category made when
/// the source doesn't have it, then the import queued.
pub async fn add(user: Authenticated<User>, Valid(input): Valid<AddForm>) -> laravel::Result<Redirect> {
    let Some((playlist, xtream)) = source(&user, Some(&input.playlist.to_string())).await? else {
        laravel::validation::invalid!(playlist => lang::get("The selected source is not an Xtream source."));
    };
    let owner = playlist.user_id.unwrap_or(user.id);
    let source_category_id = input.category;
    let category_name = listing(&xtream, "get_series_categories", None)
        .await?
        .iter()
        .find(|category| text(category, "category_id") == source_category_id.to_string())
        .map(|category| text(category, "category_name"))
        .unwrap_or_default();

    let existing = Category::query()
        .filter(Category::playlist_id.eq(playlist.id) & Category::source_category_id.eq(source_category_id as i32))
        .first()
        .await?;
    let category = match existing {
        Some(category) => category,
        None => {
            let name = category_name.replace(" | ", " - ").trim().to_owned();
            let now = fresh_timestamp().await?;
            create!(Category {
                playlist_id: Some(playlist.id),
                user_id: Some(owner),
                name: Some(name.clone()),
                name_internal: Some(name),
                source_category_id: Some(source_category_id as i32),
                created_at: Some(now),
                updated_at: Some(now),
                ..
            })
            .await?
        }
    };

    let settings = GeneralSettings::load().await?;
    let rate_limited = xtream_connection::is_rate_limited(&xtream).await;
    SyncXtreamSeries {
        options: SeriesOptions {
            playlist_id: playlist.id,
            user_id: owner,
            category_id: category.id,
            source_category_id,
            series: if input.import_all { Vec::new() } else { input.series },
            import_all: input.import_all,
            batch_no: strings::ordered_uuid(app_time::instant()),
            xtream,
            rate_limited,
            throttle: xtream_connection::provider_throttle(&settings),
        },
        timezone: None,
        context: json!({"playlist_id": playlist.id, "category_id": source_category_id}),
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Series have been added and are being processed.",
        Some(&lang::get("You will be notified when the process is complete.")),
    )?;
    Ok(Redirect::back())
}
