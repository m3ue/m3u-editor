//! The Episodes actions of the Series pages (`App\Panel\Episodes\...`).

use laravel::db::{Builder, Condition, Values};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::{Boolean, Call, Size, hand_back};
use crate::http::response::php_json;
use crate::models::{Episode, Series};

/// `Episode::query()`: the episodes, without AIOStreams failover clones.
fn episodes() -> Builder<Episode> {
    Episode::query().filter(Episode::is_aio_failover_clone.eq(false))
}

/// `PanelAction::owned($user, $input, Episode::class)`.
async fn owned(call: &Call<'_>, ids: &[i64]) -> laravel::Result<()> {
    call.owned(episodes(), Episode::id, Episode::user_id, ids, "Episode not found.")
        .await
}

/// `UpdateEpisodes`: the selected episodes (`ids`) or every episode of the selected series
/// (`series_ids`), and the one column to set.
#[laravel::input]
#[validate(anyone)]
struct Update {
    ids: Option<Vec<i64>>,
    series_ids: Option<Vec<i64>>,
    #[validate(required, nested, allowed_keys("enabled", "probe_enabled"), Size(1))]
    values: Columns,
}

/// `UpdateEpisodes::COLUMNS`.
#[laravel::input]
#[validate(anyone)]
struct Columns {
    #[validate(Boolean)]
    enabled: Sometimes<bool>,
    #[validate(Boolean)]
    probe_enabled: Sometimes<bool>,
}

/// `episodes/update` (`UpdateEpisodes`): sets one column, 100 ids at a time. Selected episodes
/// change only where they differ (their Filament actions saved model by model); a series'
/// episodes are a plain mass update. Probing is never enabled on AIOStreams-managed episodes.
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    let (column, value) = match (input.values.enabled, input.values.probe_enabled) {
        (Sometimes::Present(value), _) => ("enabled", value),
        (_, Sometimes::Present(value)) => ("probe_enabled", value),
        _ => return Err(hand_back()),
    };
    let (ids, by_series) = match (input.ids, input.series_ids) {
        (Some(ids), _) => {
            owned(call, &ids).await?;
            (ids, false)
        }
        (None, Some(series_ids)) => {
            call.owned(
                Series::query(),
                Series::id,
                Series::user_id,
                &series_ids,
                "Series not found.",
            )
            .await?;
            (series_ids, true)
        }
        (None, None) => return Err(hand_back()),
    };

    let not_aio_managed = (column == "probe_enabled" && value).then(|| Episode::aio_item_id.is_null());
    let differs: Option<Condition> =
        (!by_series && not_aio_managed.is_none()).then(|| laravel::db::col(column).ne(value));
    let values = Values::new()
        .set(column, value)
        .set("updated_at", call.fresh_timestamp());
    let mut updated = 0;
    for chunk in ids.chunks(100) {
        let mut query = if by_series {
            episodes().filter(Episode::series_id.is_in(chunk.iter().copied()))
        } else {
            episodes().filter(Episode::id.is_in(chunk.iter().copied()))
        };
        for scope in [&not_aio_managed, &differs].into_iter().flatten() {
            query = query.filter(scope.clone());
        }
        updated += query.update_values(values.clone()).await?;
    }
    Ok(php_json(200, &json!({ "updated": updated })))
}

/// A selection of episodes.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `episodes/probe` (`ProbeEpisodes`): queues the probe of the selected episodes.
pub(super) async fn probe(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    call.queue().await
}
