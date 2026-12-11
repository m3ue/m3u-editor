//! The Series table's actions (`App\Panel\Series\...`).

use laravel::db::Values;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Boolean, Call, PhpArray, Size, hand_back};
use crate::http::response::php_json;
use crate::media::logo_cache;
use crate::models::{Category, CategoryPolicy, Playlist, PlaylistPolicy, Series, SeriesPolicy};

/// `PanelAction::owned($user, $input, Series::class)`.
async fn owned(call: &Call<'_>, ids: &[i64]) -> laravel::Result<()> {
    call.owned(Series::query(), Series::id, Series::user_id, ids, "Series not found.")
        .await
}

/// A selection of series.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `MoveSeries`: a selection and the category it moves to.
#[laravel::input]
#[validate(anyone)]
struct Move {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    category_id: i64,
}

/// `series/move` (`MoveSeries`): the selected series of the category's playlist join it, 100
/// ids at a time, only those not already in it changing; the others are skipped by name.
pub(super) async fn move_to_category(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Move = call.input().await?;
    owned(call, &input.ids).await?;
    let category = call
        .authorized(
            Category::query(),
            &[input.category_id],
            CategoryPolicy::update,
            "Category not found.",
        )
        .await?
        .remove(0);
    if category.is_merged {
        // Only a merged category's children hold series; the editor words the error
        return Err(hand_back());
    }

    let now = call.fresh_timestamp();
    let mut moved = 0;
    let mut skipped: Vec<String> = Vec::new();
    for chunk in input.ids.chunks(100) {
        let selected = || Series::query().filter(Series::id.is_in(chunk.iter().copied()));
        skipped.extend(
            selected()
                .filter(Series::playlist_id.is_distinct_from(category.playlist_id))
                .order_by(Series::id)
                .pluck(Series::name)
                .await?
                .into_iter()
                .map(Option::unwrap_or_default),
        );
        moved += selected()
            .filter(Series::playlist_id.eq(category.playlist_id) & Series::category_id.is_distinct_from(category.id))
            .update_values(Values::new().set("category_id", category.id).set("updated_at", now))
            .await?;
    }
    Ok(php_json(
        200,
        &json!({ "category": category.name, "moved": moved, "skipped": skipped }),
    ))
}

/// `UpdateSeries`: a selection and the one column to set on it.
#[laravel::input]
#[validate(anyone)]
struct Update {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, nested, allowed_keys("enabled", "cover"), Size(1))]
    values: Columns,
}

/// `UpdateSeries::COLUMNS`.
#[laravel::input]
#[validate(anyone)]
struct Columns {
    #[validate(Boolean)]
    enabled: Sometimes<bool>,
    #[validate(string)]
    cover: Sometimes<Option<String>>,
}

/// `series/update` (`UpdateSeries`): sets one column on every selected series, 100 ids at a
/// time (an empty poster URL clears it).
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    owned(call, &input.ids).await?;
    let values = Values::new().set("updated_at", call.fresh_timestamp());
    let values = match (input.values.enabled, input.values.cover) {
        (Sometimes::Present(enabled), _) => values.set("enabled", enabled),
        (_, Sometimes::Present(cover)) => values.set("cover", cover.filter(|cover| !cover.is_empty() && cover != "0")),
        _ => return Err(hand_back()),
    };
    let mut updated = 0;
    for chunk in input.ids.chunks(100) {
        updated += Series::query()
            .filter(Series::id.is_in(chunk.iter().copied()))
            .update_values(values.clone())
            .await?;
    }
    Ok(php_json(200, &json!({ "updated": updated })))
}

/// `series/refresh-logo-cache` (`RefreshSeriesPosters`): the cached posters of the selected
/// series removed.
pub(super) async fn refresh_logo_cache(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    let mut covers = Vec::new();
    for chunk in input.ids.chunks(500) {
        covers.extend(
            Series::query()
                .filter(Series::id.is_in(chunk.iter().copied()))
                .pluck(Series::cover)
                .await?
                .into_iter()
                .flatten()
                .filter(|cover| !cover.is_empty() && cover != "0"),
        );
    }
    let cleared = logo_cache::clear_by_urls(covers.iter().map(String::as_str));
    Ok(php_json(200, &json!({ "cleared": cleared })))
}

/// The selected series (`ids`), one playlist's (`playlist_id`), or all the user's
/// (`all_playlists`).
#[laravel::input]
#[validate(anyone)]
struct Scoped {
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_playlists: bool,
    playlist_id: Option<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite_existing: bool,
    #[serde(default)]
    #[validate(Boolean)]
    sync_stream_files: bool,
}

/// `series/process` (`ProcessSeries`): queues the metadata fetch once its scope is the user's.
pub(super) async fn process(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Scoped = call.input().await?;
    scope(call, &input).await?;
    call.queue().await
}

/// `series/sync-strm` (`SyncSeriesStrm`): queues the STRM sync once its scope is the user's.
pub(super) async fn sync_strm(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Scoped = call.input().await?;
    scope(call, &input).await?;
    call.queue().await
}

async fn scope(call: &Call<'_>, input: &Scoped) -> laravel::Result<()> {
    call.scope(
        Series::query(),
        Series::id,
        Series::user_id,
        (input.ids.as_deref(), input.all_playlists, input.playlist_id),
        "Series not found.",
    )
    .await
}

/// `FindReplaceSeries`: what to replace, and in which series.
#[laravel::input]
#[validate(anyone)]
struct FindReplace {
    #[validate(required, one_of("name", "genre", "plot"))]
    column: String,
    #[serde(default)]
    #[validate(Boolean)]
    use_regex: bool,
    #[validate(required)]
    find_replace: String,
    #[serde(default)]
    replace_with: Option<String>,
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_series: bool,
    series_id: Option<i64>,
}

/// `series/find-replace` (`FindReplaceSeries`): queues the replace once its series are the
/// user's.
pub(super) async fn find_replace(call: &Call<'_>) -> laravel::Result<Response> {
    let input: FindReplace = call.input().await?;
    match (input.ids.as_deref(), input.all_series, input.series_id) {
        (Some(ids), _, _) => owned(call, ids).await?,
        (None, true, _) => {}
        (None, false, Some(id)) => {
            call.authorized(Series::query(), &[id], SeriesPolicy::update, "Series not found.")
                .await?;
        }
        (None, false, None) => return Err(hand_back()),
    }
    call.queue().await
}

/// `series/probe` (`ProbeSeries`): queues the probe of the selected series' episodes.
pub(super) async fn probe(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    call.queue().await
}

/// `ImportSeries`: the Xtream playlist, the provider category, and its series to import.
#[laravel::input]
#[validate(anyone)]
struct Import {
    playlist: i64,
    category: i64,
    #[validate(required, string)]
    category_name: String,
    #[serde(default)]
    #[validate(PhpArray)]
    series: Option<Value>,
    #[serde(default)]
    #[validate(Boolean)]
    import_all: bool,
}

/// `series/import` (`ImportSeries`): queues the import once the playlist is the user's.
pub(super) async fn import(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Import = call.input().await?;
    call.authorized(
        Playlist::query(),
        &[input.playlist],
        PlaylistPolicy::update,
        "Playlist not found.",
    )
    .await?;
    call.queue().await
}
