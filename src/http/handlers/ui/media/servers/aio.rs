//! An AIOStreams integration's Movies and Series tables (`AioStreamsMoviesRelationManager`,
//! `AioStreamsSeriesRelationManager`): the VOD and Series lists over its added titles, with
//! their resolution status and "Rescan" (`AioStreamsRescanAction`): automatic, or the manual
//! stream picker, which the episodes' own Rescan shares.

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Sometimes;
use serde_json::Value;

use super::timezone;
use crate::http::handlers::ui::content::series::{SeriesQuery, aio_table as series_aio_table};
use crate::http::handlers::ui::content::vods::{VodQuery, aio_table as vod_aio_table};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{Action, Choice, Column, Field, Icon, Table, Tone, toast};
use crate::jobs::{NotifyAioStreamsResolutionComplete, ResolveAioStreamsChannel, ResolveAioStreamsEpisode};
use crate::media::aiostreams_candidates::{CandidateRow, Item, Resolver};
use crate::models::{AioStreamsMatchProfile, Channel, Episode, Series, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;
use crate::xtream::features::Integration;

const MOVIES: &str = "/media-server-integrations/aio-movies";
const SERIES: &str = "/media-server-integrations/aio-series";

/// `AioStreamsMatchProfileResource::profileOptions()`.
pub(super) async fn profile_options(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(AioStreamsMatchProfile::query()
        .filter(AioStreamsMatchProfile::user_id.eq(user.id))
        .order_by(AioStreamsMatchProfile::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|profile| (profile.id.to_string(), profile.name))
        .collect())
}

/// `AioStreamsRescanAction::profileSelect()`.
fn profile_select(profiles: Vec<(String, String)>, help: &str) -> Field {
    Field::select("profile_id", "Match profile", profiles)
        .placeholder("Integration default")
        .help(help)
}

/// The Rescan dialog's fields (`AioStreamsRescanAction`'s steps): Automatic or Manual, a movie's
/// match profile for Automatic, and the stream picker over `streams_url` for Manual.
pub(crate) fn rescan_fields(streams_url: String, profile: Option<Field>) -> Vec<Field> {
    let mut fields = vec![
        Field::buttons(
            "mode",
            "Stream selection",
            vec![
                Choice::new("automatic", "Automatic")
                    .icon(Icon::Sparkles)
                    .description("Let the auto-matcher pick the best streams. Replaces any manually chosen streams."),
                Choice::new("manual", "Manual").icon(Icon::Hand).description(
                    "Choose the streams to use and drag them into order. The first is played, the rest are failovers. Your picks are kept when links are refreshed.",
                ),
            ],
        )
        .default("automatic")
        ,
    ];
    if let Some(profile) = profile {
        fields.push(profile.visible_when_equals("mode", "automatic"));
    }
    fields.push(Field::stream_picker("candidates", "Streams", streams_url).visible_when_equals("mode", "manual"));
    fields
}

/// What the picker sends with Rescan: the mode, and in Manual mode the picked keys in order.
pub(crate) fn is_manual_rescan(mode: Option<&str>) -> bool {
    mode == Some("manual")
}

/// The resolver for an item, while its integration exists.
async fn resolver_for(integration_id: Option<i64>) -> laravel::Result<Option<Resolver>> {
    let Some(id) = integration_id else {
        return Ok(None);
    };
    let Some(integration) = Integration::query().filter(Integration::id.eq(id)).first().await? else {
        return Ok(None);
    };
    Ok(Some(Resolver::new(integration, GeneralSettings::load().await?)))
}

/// A movie, or an episode with its series, as the candidate service takes it.
pub(crate) async fn episode_item(episode: Episode) -> laravel::Result<Option<(Item, Option<i64>)>> {
    let Some(series) = (match episode.series_id {
        Some(id) => Series::query().filter(Series::id.eq(id)).first().await?,
        None => None,
    }) else {
        return Ok(None);
    };
    let integration = series.aio_integration_id;
    Ok(Some((Item::Episode { episode, series }, integration)))
}

/// The picker's streams (`loadManualCandidates()`); empty when none can be fetched.
pub(crate) async fn manual_candidates(item: &Item, integration_id: Option<i64>) -> laravel::Result<Vec<CandidateRow>> {
    let Some(resolver) = resolver_for(integration_id).await? else {
        return Ok(Vec::new());
    };
    match resolver.load_manual_candidates(item).await {
        Ok(rows) => Ok(rows),
        Err(error) => {
            tracing::warn!("AioStreamsRescanAction: fetching streams failed: {error}");
            Ok(Vec::new())
        }
    }
}

/// The profile tester's dry run (`previewRules()`); empty when no streams can be fetched.
pub(crate) async fn preview(
    item: &Item,
    integration_id: Option<i64>,
    rules: &Value,
) -> laravel::Result<Vec<CandidateRow>> {
    let Some(resolver) = resolver_for(integration_id).await? else {
        return Ok(Vec::new());
    };
    match resolver.preview_rules(item, rules).await {
        Ok(rows) => Ok(rows),
        Err(error) => {
            tracing::warn!("Test AIOStreams profile: fetching streams failed: {error}");
            Ok(Vec::new())
        }
    }
}

/// `applyManual()`: the picked streams stored, in order, with the toast that says how it went.
pub(crate) async fn apply_manual(item: &Item, integration_id: Option<i64>, keys: &[String]) -> laravel::Result<()> {
    let keys: Vec<String> = keys.iter().filter(|key| !key.is_empty()).cloned().collect();
    if keys.is_empty() {
        laravel::validation::invalid!(candidates => lang::get("Select at least one stream"));
    }
    let stored = match resolver_for(integration_id).await? {
        Some(resolver) => resolver.apply_manual_selection(item, &keys).await?,
        None => 0,
    };
    if stored == 0 {
        return toast("danger", "The stream list expired, please rescan again", None);
    }
    toast(
        "success",
        &lang::trans(":count stream(s) saved", &[("count", &stored.to_string())]),
        None,
    )
}

/// The movie's streams for the picker.
pub async fn movie_streams(
    user: Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::http::Json<Vec<CandidateRow>>> {
    let channel = movie(&user, id).await?;
    let integration = channel.aio_integration_id;
    Ok(laravel::http::Json(
        manual_candidates(&Item::Movie(channel), integration).await?,
    ))
}

/// `AioStreamsCandidateService::isManual()`: a manual pick is kept under `aiostreams.manual_keys`.
fn is_manual(data: Option<&Value>) -> bool {
    data.and_then(|data| data.pointer("/aiostreams/manual_keys"))
        .and_then(Value::as_array)
        .is_some_and(|keys| !keys.is_empty())
}

/// `clearManualSelection()`: the data without its manual pick, if it had one.
fn without_manual(data: Option<&Value>) -> Option<Value> {
    let mut data = data?.clone();
    data.get_mut("aiostreams")?.as_object_mut()?.remove("manual_keys")?;
    Some(data)
}

/// The movies table: the VOD list over the integration's added movies, plus its status columns.
pub(super) async fn movies_table(
    user: &User,
    playlist_id: i64,
    query: &VodQuery,
    root: &str,
) -> laravel::Result<Table> {
    let mut table = vod_aio_table(user, playlist_id, query, root).await?;
    let ids: Vec<i64> = table.rows.iter().filter_map(|row| row.key.parse().ok()).collect();
    let channels: HashMap<i64, Channel> = Channel::query()
        .filter(Channel::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|channel| (channel.id, channel))
        .collect();
    let now = Timestamp::now();
    let timezone = timezone().await?;
    for row in &mut table.rows {
        let Some(channel) = row.key.parse().ok().and_then(|id: i64| channels.get(&id)) else {
            continue;
        };
        let status = channel.aio_resolution_status.clone().unwrap_or_default();
        row.cells
            .insert("aio_resolution_status".into(), status_label(&status).into());
        if is_manual(channel.movie_data.as_ref()) {
            row.descriptions
                .insert("aio_resolution_status".into(), lang::get("Manually selected"));
        }
        row.cells.insert(
            "aio_last_resolved_at".into(),
            channel
                .aio_last_resolved_at
                .map_or_else(|| lang::get("Never"), |at| since(at, now, &timezone))
                .into(),
        );
        row.actions.insert(0, "rescan".into());
        row.values.insert(
            "profile_id".into(),
            channel.aio_match_profile_id.map(|id| id.to_string()).into(),
        );
    }
    table.columns.extend(status_columns());
    table.row_actions.insert(
        0,
        Action::post(
            "rescan",
            "Rescan for stream candidates",
            format!("{MOVIES}/{{key}}/rescan"),
        )
        .icon(Icon::RefreshCw)
        .icon_only()
        .confirm("Rescan for stream candidates", None, "Rescan")
        .with_fields(rescan_fields(
            format!("{MOVIES}/{{key}}/streams"),
            Some(profile_select(
                profile_options(user).await?,
                "Rules for which streams the auto-matcher picks for this title. Manage profiles under AIOStreams Profiles.",
            )),
        ))
        .rules_from::<RescanForm>(),
    );
    table.bulk_actions.insert(
        0,
        Action::post("rescan", "Rescan", format!("{MOVIES}/rescan")).icon(Icon::RefreshCw),
    );
    Ok(table)
}

/// The series table: the Series list over the integration's added series, plus its episodes'
/// resolution counts.
pub(super) async fn series_table(
    user: &User,
    playlist_id: i64,
    query: &SeriesQuery,
    root: &str,
) -> laravel::Result<Table> {
    let mut table = series_aio_table(user, playlist_id, query, root).await?;
    let ids: Vec<i64> = table.rows.iter().filter_map(|row| row.key.parse().ok()).collect();
    let profiles: HashMap<i64, Option<i64>> = Series::query()
        .filter(Series::id.is_in(ids.iter().copied()))
        .get()
        .await?
        .into_iter()
        .map(|series| (series.id, series.aio_match_profile_id))
        .collect();
    let counts = episode_counts(&ids).await?;
    let mut scheduled = false;
    let mut failed = false;
    for row in &mut table.rows {
        let Ok(id) = row.key.parse::<i64>() else {
            continue;
        };
        let count = |status: &str| counts.get(&(id, status.to_owned())).copied().unwrap_or(0);
        scheduled |= count("scheduled") > 0;
        failed |= count("failed") > 0;
        row.cells
            .insert("resolved_episodes_count".into(), count("resolved").into());
        row.cells
            .insert("scheduled_episodes_count".into(), count("scheduled").into());
        row.cells.insert("failed_episodes_count".into(), count("failed").into());
        row.actions.insert(0, "rescan".into());
        row.values.insert(
            "profile_id".into(),
            profiles.get(&id).copied().flatten().map(|id| id.to_string()).into(),
        );
    }
    table.columns.push(
        Column::badge("resolved_episodes_count", "Resolved")
            .colors(&[("*", Tone::Success)])
            .toggleable(),
    );
    // Shown only when a series on the page has any (the columns' `visible()`)
    if scheduled {
        table.columns.push(
            Column::badge("scheduled_episodes_count", "Awaiting Air Date")
                .colors(&[("*", Tone::Gray)])
                .toggleable(),
        );
    }
    if failed {
        table.columns.push(
            Column::badge("failed_episodes_count", "Failed")
                .colors(&[("*", Tone::Danger)])
                .toggleable(),
        );
    }
    table.row_actions.insert(
        0,
        Action::post("rescan", "Rescan episodes for stream candidates", format!("{SERIES}/{{key}}/rescan"))
            .icon(Icon::RefreshCw)
            .icon_only()
            .confirm("Rescan episodes for stream candidates", None, "Rescan")
            .field(profile_select(
                profile_options(user).await?,
                "Rules for which streams the auto-matcher picks for every episode of this series. Episodes with manually chosen streams keep them.",
            )),
    );
    table.bulk_actions.insert(
        0,
        Action::post("rescan", "Rescan", format!("{SERIES}/rescan")).icon(Icon::RefreshCw),
    );
    Ok(table)
}

#[derive(db::FromRow)]
struct StatusCount {
    series_id: i64,
    aio_resolution_status: String,
    total: i64,
}

/// The `withCount()`s: each series' resolved, failed and scheduled episodes.
async fn episode_counts(series_ids: &[i64]) -> laravel::Result<HashMap<(i64, String), i64>> {
    if series_ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(db::table("episodes")
        .filter(
            col("series_id").is_in(series_ids.iter().copied())
                & col("aio_resolution_status").is_in(["resolved", "failed", "scheduled"])
                & col("is_aio_failover_clone").eq(false),
        )
        .group_by(["series_id", "aio_resolution_status"])
        .select(["series_id", "aio_resolution_status"])
        .add_select([col("id").count().alias("total")])
        .get::<StatusCount>()
        .await?
        .into_iter()
        .map(|row| ((row.series_id, row.aio_resolution_status), row.total))
        .collect())
}

/// The status badge's value, which the table translates.
fn status_label(status: &str) -> &'static str {
    match status {
        "resolved" => "Resolved",
        "partial" => "Partial",
        "failed" => "Failed",
        "pending" => "Resolving...",
        _ => "Unknown",
    }
}

fn status_columns() -> [Column; 2] {
    [
        Column::badge("aio_resolution_status", "Status")
            .colors(&[
                ("Resolved", Tone::Success),
                ("Partial", Tone::Warning),
                ("Failed", Tone::Danger),
            ])
            .toggleable(),
        Column::text("aio_last_resolved_at", "Last Resolved").toggleable(),
    ]
}

#[laravel::input]
#[validate(anyone)]
pub struct RescanForm {
    #[serde(default)]
    profile_id: Option<String>,
    // Required when sent; a request without it rescans automatically
    #[validate(required, label = "Mode")]
    mode: Sometimes<Option<String>>,
    /// The picked streams' keys, in order (Manual).
    #[serde(default)]
    candidates: Vec<String>,
}

/// The profile picked, if it's one of the user's own.
async fn owned_profile(user: &User, picked: Option<&str>) -> laravel::Result<Option<i64>> {
    let Some(id) = picked.and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(None);
    };
    Ok(AioStreamsMatchProfile::query()
        .filter(AioStreamsMatchProfile::user_id.eq(user.id) & AioStreamsMatchProfile::id.eq(id))
        .first()
        .await?
        .map(|profile| profile.id))
}

fn title_of(channel: &Channel) -> String {
    channel
        .title_custom
        .clone()
        .or_else(|| channel.title.clone())
        .or_else(|| channel.name.clone())
        .unwrap_or_default()
}

pub(crate) async fn notify(
    channel_ids: Vec<i64>,
    episode_ids: Vec<i64>,
    user_id: i64,
    context: String,
) -> laravel::Result<()> {
    NotifyAioStreamsResolutionComplete {
        channel_ids,
        episode_ids,
        user_id: Some(user_id),
        context,
        attempt: 1,
    }
    .dispatch()
    .delay(laravel::time::ToSpan::seconds(15))
    .await?;
    Ok(())
}

/// The user's VOD channel.
async fn movie(user: &User, id: i64) -> laravel::Result<Channel> {
    Channel::query()
        .filter(Channel::id.eq(id) & Channel::user_id.eq(user.id) & Channel::is_vod.eq(true))
        .first()
        .await?
        .or_abort(404)
}

/// "Rescan for stream candidates" on a movie, in its Automatic mode (`rescanAutomatically()`):
/// drops any manual pick and resolves it again under the profile picked.
pub async fn rescan_movie(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RescanForm>,
) -> laravel::Result<Redirect> {
    let channel = movie(&user, id).await?;
    if is_manual_rescan(input.mode.present().and_then(|mode| mode.as_deref())) {
        let integration = channel.aio_integration_id;
        apply_manual(&Item::Movie(channel), integration, &input.candidates).await?;
        return Ok(Redirect::back());
    }
    let mut values = Values::new()
        .set(
            "aio_match_profile_id",
            owned_profile(&user, input.profile_id.as_deref()).await?,
        )
        .set("aio_resolution_status", "pending")
        .set("updated_at", fresh_timestamp().await?);
    if let Some(data) = without_manual(channel.movie_data.as_ref()) {
        values = values.set("movie_data", data);
    }
    Channel::query()
        .filter(Channel::id.eq(channel.id))
        .update_values(values)
        .await?;
    ResolveAioStreamsChannel::queue(channel.id).await?;
    notify(vec![channel.id], Vec::new(), user.id, title_of(&channel)).await?;
    toast("success", "Rescanning stream, check back shortly", None)?;
    Ok(Redirect::back())
}

/// The movies' bulk "Rescan".
pub async fn rescan_movies(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = match &input.selection {
        Some(selection) => crate::http::handlers::ui::content::selection::channel_ids(&user, selection).await?,
        None => {
            let keys: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
            Channel::query()
                .filter(Channel::user_id.eq(user.id) & Channel::is_vod.eq(true) & Channel::id.is_in(keys))
                .order_by(Channel::id.asc())
                .pluck(Channel::id)
                .await?
        }
    };
    let now = fresh_timestamp().await?;
    for chunk in ids.chunks(crate::playlist::channels::UPDATE_BATCH) {
        Channel::query()
            .filter(Channel::id.is_in(chunk.iter().copied()))
            .update_values(
                Values::new()
                    .set("aio_resolution_status", "pending")
                    .set("updated_at", now),
            )
            .await?;
    }
    for id in &ids {
        ResolveAioStreamsChannel::queue(*id).await?;
    }
    let count = ids.len().to_string();
    notify(ids, Vec::new(), user.id, lang::get("Movie rescan")).await?;
    toast(
        "success",
        &lang::trans(":count movie(s) rescanning, check back shortly", &[("count", &count)]),
        None,
    )?;
    Ok(Redirect::back())
}

/// `rescanSeriesEpisodes()`: every aired episode (not one still awaiting its air date) resolved
/// again. Returns the ids queued.
async fn rescan_episodes(series_id: i64) -> laravel::Result<Vec<i64>> {
    let ids: Vec<i64> = Episode::query()
        .filter(
            Episode::series_id.eq(series_id)
                & Episode::is_aio_failover_clone.eq(false)
                // `where('aio_resolution_status', '!=', 'scheduled')` leaves out nulls too
                & Episode::aio_resolution_status.ne("scheduled"),
        )
        .order_by(Episode::id.asc())
        .pluck(Episode::id)
        .await?;
    let now = fresh_timestamp().await?;
    for chunk in ids.chunks(crate::playlist::channels::UPDATE_BATCH) {
        Episode::query()
            .filter(Episode::id.is_in(chunk.iter().copied()))
            .update_values(
                Values::new()
                    .set("aio_resolution_status", "pending")
                    .set("updated_at", now),
            )
            .await?;
    }
    for id in &ids {
        ResolveAioStreamsEpisode::queue(*id).await?;
    }
    Ok(ids)
}

fn episodes_toast(count: usize) -> laravel::Result<()> {
    toast(
        "success",
        &lang::trans(
            ":count episode(s) rescanning, check back shortly",
            &[("count", &count.to_string())],
        ),
        None,
    )
}

/// A series' "Rescan": its profile set, then its episodes resolved again.
pub async fn rescan_series(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RescanForm>,
) -> laravel::Result<Redirect> {
    let series = Series::query()
        .filter(Series::id.eq(id) & Series::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    Series::query()
        .filter(Series::id.eq(series.id))
        .update_values(
            Values::new()
                .set(
                    "aio_match_profile_id",
                    owned_profile(&user, input.profile_id.as_deref()).await?,
                )
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    let ids = rescan_episodes(series.id).await?;
    let count = ids.len();
    notify(Vec::new(), ids, user.id, series.name.clone().unwrap_or_default()).await?;
    episodes_toast(count)?;
    Ok(Redirect::back())
}

/// The series' bulk "Rescan".
pub async fn rescan_series_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let series: Vec<i64> = match &input.selection {
        Some(selection) => crate::http::handlers::ui::content::selection::series_ids(&user, selection).await?,
        None => {
            let keys: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
            Series::query()
                .filter(Series::user_id.eq(user.id) & Series::id.is_in(keys))
                .order_by(Series::id.asc())
                .pluck(Series::id)
                .await?
        }
    };
    let mut ids = Vec::new();
    for series_id in series {
        ids.extend(rescan_episodes(series_id).await?);
    }
    let count = ids.len();
    notify(Vec::new(), ids, user.id, lang::get("Series rescan")).await?;
    episodes_toast(count)?;
    Ok(Redirect::back())
}

pub(in crate::http::handlers::ui::media) fn routes(route: &mut Router) {
    route
        .post(&format!("{MOVIES}/rescan"), rescan_movies)
        .middleware(crate::http::handlers::ui::content::selection::timeout());
    route.post(&format!("{MOVIES}/{{record}}/rescan"), rescan_movie);
    route.get(&format!("{MOVIES}/{{record}}/streams"), movie_streams);
    route
        .post(&format!("{SERIES}/rescan"), rescan_series_selected)
        .middleware(crate::http::handlers::ui::content::selection::timeout());
    route.post(&format!("{SERIES}/{{record}}/rescan"), rescan_series);
}
