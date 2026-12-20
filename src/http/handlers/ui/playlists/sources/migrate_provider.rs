//! A source's Migrate Provider page (`MigrateProvider`): preview how its curated live lineup
//! maps onto a working replacement playlist, resolve the ambiguous and unmatched channels by
//! hand, then apply the reviewed plan. The preview's rows are `provider_migration_plan_rows`;
//! its session key, fingerprint and options stay in the session, as the page's state did.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::session::Session;
use laravel::str::Uuid;
use laravel_rust_wayfinder::Page;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::find;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, TableFilter, TableQuery,
    Tone, toast,
};
use crate::models::{Playlist, ProviderMigrationPlanRow, User};
use crate::notifications::{Notification, existing_user};
use crate::playlist::provider_migration::{
    self, Applied, DEFAULT_FIELDS, DEFAULT_PASSES, LiveChannel, MigrationOptions, PASS_NAME, PASS_TITLE, PASS_TVG_ID,
};
use crate::support::lang;

/// The review table's searchable and sortable columns.
const SEARCHABLE: &[&str] = &[
    "source_name",
    "source_stream_id",
    "matched_target_name",
    "matched_target_stream_id",
];
const SORTABLE: &[&str] = &["source_name", "source_group", "bucket"];

/// The page.
#[derive(Page)]
#[page("sources/MigrateProvider")]
pub struct MigrateProviderPage {
    title: String,
    subheading: String,
    form: Form,
    table: Table,
}

/// The preview being reviewed, and the options it was built with.
#[derive(Clone, Serialize, Deserialize)]
struct Review {
    session_key: Uuid,
    fingerprint: String,
    target_playlist_id: i64,
    passes: Vec<String>,
    fields: Vec<String>,
    preserve_epg: bool,
    overwrite: bool,
    disable_target_only: bool,
    migrate_custom_playlists: bool,
}

fn session_name(playlist_id: i64) -> String {
    format!("migrate_provider.{playlist_id}")
}

/// The source, unless it's a network's or a media server's (`mount()`).
async fn source(user: &User, id: i64) -> laravel::Result<Playlist> {
    let playlist = find(user, id).await?;
    laravel::abort_if(playlist.is_network_playlist || super::is_media_server(&playlist), 404)?;
    Ok(playlist)
}

/// The session's preview of this source, while its rows are still there.
async fn review(session: &Session, playlist_id: i64) -> laravel::Result<Option<Review>> {
    let Some(review) = session.get::<Review>(&session_name(playlist_id)) else {
        return Ok(None);
    };
    let exists = ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(review.session_key))
        .exists()
        .await?;
    Ok(exists.then_some(review))
}

/// The review table's query: the table's own, and its filters.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ReviewQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    bucket: Option<String>,
    include: Option<String>,
    in_custom_playlist: Option<String>,
}

pub async fn show(
    user: Authenticated<User>,
    session: Session,
    Params(id): Params<i64>,
    Query(query): Query<ReviewQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = source(&user, id).await?;
    provider_migration::prune_stale_rows(fresh_timestamp().await?).await?;
    let review = review(&session, playlist.id).await?;

    let targets: Vec<(String, String)> = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .filter(Playlist::id.ne(playlist.id))
        .filter(Playlist::is_network_playlist.eq(false))
        .order_by(Playlist::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|target| (target.id.to_string(), target.name))
        .collect();
    let options = |items: &[(&str, &str)]| -> Vec<(String, String, Option<String>)> {
        items
            .iter()
            .map(|(value, label)| ((*value).to_owned(), (*label).to_owned(), None))
            .collect()
    };
    let form = Form {
        url: format!("/playlists/{}/migrate-provider/preview", playlist.id),
        method: Method::Post,
        tabs: vec![FormTab::new(
            "configure",
            "Configure",
            vec![
                FormSection::new(
                    Some("Configure"),
                    vec![
                        Field::select("target_playlist_id", "Replacement source", targets)
                            .required()
                            .help("The working source whose channels should receive this lineup.")
                            .column_span_full(),
                        Field::checkboxes(
                            "passes",
                            "Match passes (in order)",
                            options(&[
                                (PASS_TVG_ID, "Unique shared TVG-ID / Stream ID"),
                                (PASS_NAME, "Unique normalized channel name"),
                                (PASS_TITLE, "Unique normalized channel title"),
                            ]),
                        )
                        .required()
                        .bulk_toggleable(),
                        Field::checkboxes(
                            "fields",
                            "Configuration to copy onto matched channels",
                            options(&[
                                ("enabled", "Enabled / disabled state"),
                                ("group", "Group assignment and order"),
                                ("sort", "Channel sort order"),
                                ("channel", "Channel number"),
                                ("shift", "TVG shift"),
                                ("name", "Name override"),
                                ("title", "Title override"),
                                ("logo", "Logo override"),
                                ("station_id", "Station ID"),
                            ]),
                        )
                        .required()
                        .bulk_toggleable(),
                        Field::toggle("preserve_epg", "Preserve EPG mappings").help(
                            "Re-point matched channels at the replacement provider's equivalent EPG channel where one exists, otherwise copy the existing mapping. An expired provider's EPG may no longer publish programme data.",
                        ),
                        Field::toggle("overwrite", "Overwrite existing values").help(
                            "Keep this on for a lineup migration. When off, only empty fields on the replacement channels are filled, so already-set values like the enabled state, channel number and sort order are left untouched.",
                        ),
                        Field::toggle("disable_target_only", "Disable channels that are not in this lineup").help(
                            "Turns off replacement channels with no match here, for a strict curated-lineup migration. Nothing is deleted.",
                        ),
                        Field::toggle("migrate_custom_playlists", "Update Custom Playlist membership").help(
                            "Keeps any Custom Playlist that curated channels from this playlist pointed at the matched replacement channel. Affected channels are listed in the \"Custom Playlists\" column below once the preview is built.",
                        ),
                    ],
                )
                .description("Choose the replacement source and what to carry across, then build the preview.")
                .columns(2),
            ],
        )],
        values: form_values(review.as_ref()),
        submit_label: if review.is_some() {
            "Rebuild preview"
        } else {
            "Build preview"
        }
        .to_owned(),
    };

    Ok(MigrateProviderPage {
        title: lang::trans("Migrate Provider", &[]),
        subheading: lang::trans(
            "Move the curated Live TV lineup from \":name\" onto a working replacement source. The replacement keeps its own stream URLs and provider identity.",
            &[("name", &playlist.name)],
        ),
        form,
        table: table(&playlist, review.as_ref(), &query).await?,
    }
    .render())
}

/// The form's values: the preview's options, else the page's defaults.
fn form_values(review: Option<&Review>) -> BTreeMap<String, Value> {
    let defaults = |list: &[&str]| json!(list);
    BTreeMap::from([
        (
            "target_playlist_id".to_owned(),
            review.map_or(Value::Null, |review| json!(review.target_playlist_id.to_string())),
        ),
        (
            "passes".to_owned(),
            review.map_or_else(|| defaults(&DEFAULT_PASSES), |review| json!(review.passes)),
        ),
        (
            "fields".to_owned(),
            review.map_or_else(|| defaults(&DEFAULT_FIELDS), |review| json!(review.fields)),
        ),
        (
            "preserve_epg".to_owned(),
            json!(review.is_none_or(|review| review.preserve_epg)),
        ),
        (
            "overwrite".to_owned(),
            json!(review.is_none_or(|review| review.overwrite)),
        ),
        (
            "disable_target_only".to_owned(),
            json!(review.is_some_and(|review| review.disable_target_only)),
        ),
        (
            "migrate_custom_playlists".to_owned(),
            json!(review.is_none_or(|review| review.migrate_custom_playlists)),
        ),
    ])
}

/// The review table: included rows first, then by name.
async fn table(playlist: &Playlist, review: Option<&Review>, query: &ReviewQuery) -> laravel::Result<Table> {
    let base = format!("/playlists/{}/migrate-provider", playlist.id);
    let table_query = TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let mut records = ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(review.map_or_else(Uuid::nil, |review| review.session_key)));
    if let Some(bucket @ ("matched" | "ambiguous" | "unmatched")) = query.bucket.as_deref() {
        records = records.filter(ProviderMigrationPlanRow::bucket.eq(bucket));
    }
    match query.include.as_deref() {
        Some("1") => records = records.filter(ProviderMigrationPlanRow::include.eq(true)),
        Some("0") => records = records.filter(ProviderMigrationPlanRow::include.eq(false)),
        _ => {}
    }
    match query.in_custom_playlist.as_deref() {
        Some("1") => records = records.filter(ProviderMigrationPlanRow::custom_playlist_names.is_not_null()),
        Some("0") => records = records.filter(ProviderMigrationPlanRow::custom_playlist_names.is_null()),
        _ => {}
    }
    let records = records
        .order_by(ProviderMigrationPlanRow::include.desc())
        .order_by(ProviderMigrationPlanRow::source_name.asc());
    let (plan_rows, sort, pagination) = resource::paginate(records, &table_query, SEARCHABLE, SORTABLE, "id").await?;

    // The change match field names each row's current replacement, and an ambiguous row's
    // candidates show under its replacement cell
    let mut labels = BTreeMap::new();
    let mut rows = Vec::with_capacity(plan_rows.len());
    for plan_row in &plan_rows {
        let candidates = candidate_labels(plan_row, review).await?;
        if let (Some(id), Some(name)) = (plan_row.matched_target_channel_id, &plan_row.matched_target_name) {
            let stream = plan_row.matched_target_stream_id.clone().unwrap_or_default();
            labels.insert(id.to_string(), format!("{name} ({stream})").trim().to_owned());
        }
        let custom_playlists: Vec<String> = plan_row
            .custom_playlist_names
            .as_ref()
            .and_then(|names| serde_json::from_value(names.clone()).ok())
            .unwrap_or_default();
        let mut row = Row::new(plan_row.id.to_string())
            .cell("include", plan_row.include)
            .cell("source_name", plan_row.source_name.clone())
            .cell("matched_target_name", plan_row.matched_target_name.clone())
            .cell("source_group", plan_row.source_group.clone())
            .cell("custom_playlist_names", json!(custom_playlists))
            .cell("bucket", plan_row.bucket.clone())
            .cell(
                "match_pass",
                plan_row
                    .match_pass
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |pass| pass.replace('_', " ")),
            )
            .cell("epg_status", plan_row.epg_status.clone())
            .cell("epg_confirmed", plan_row.epg_confirmed)
            .value(
                "matched_target_channel_id",
                json!(
                    plan_row
                        .matched_target_channel_id
                        .map(|id| vec![id.to_string()])
                        .unwrap_or_default()
                ),
            )
            .actions(&["change_match"]);
        if let Some(stream_id) = &plan_row.source_stream_id {
            row = row.description("source_name", stream_id.clone());
        }
        match (&plan_row.matched_target_stream_id, candidates) {
            (_, Some(candidates)) => {
                row = row.description(
                    "matched_target_name",
                    lang::trans("Candidates: :list", &[("list", &candidates)]),
                );
            }
            (Some(stream_id), None) => row = row.description("matched_target_name", stream_id.clone()),
            (None, None) => {}
        }
        if plan_row.epg_status != "conflict" {
            row = row.disable("epg_confirmed");
        }
        rows.push(row);
    }

    let bool_options = |yes: &str, no: &str| vec![Choice::new("1", yes), Choice::new("0", no)];
    let migrate_custom = review.is_none_or(|review| review.migrate_custom_playlists);
    let apply_description = format!(
        "{} {}",
        lang::trans(
            "Only the rows marked \"Include\" that point at a replacement channel are migrated. Their settings are copied onto the replacement source and the original source is left unchanged, so existing clients must be switched to the replacement source's URLs to use the new provider.",
            &[],
        ),
        if migrate_custom {
            lang::trans(
                "Custom Playlists that curated channels from this playlist will be repointed at their replacement, keeping per-custom-playlist channel numbers, sort order and custom groups. Source-only rows with no replacement match are left in place.",
                &[],
            )
        } else {
            lang::trans(
                "Custom Playlist membership is not part of this migration; playlists that curated channels from this source will keep pointing at the old channels.",
                &[],
            )
        }
    );
    let header_actions = if review.is_some() {
        vec![
            Action::post("apply", "Apply migration", format!("{base}/apply"))
                .icon(Icon::Rocket)
                .variant(resource::Variant::Default)
                .confirm("Apply migration", Some(&apply_description), "Apply migration"),
        ]
    } else {
        Vec::new()
    };

    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::toggle("include", "Include", format!("{base}/rows/{{key}}")),
            Column::text("source_name", "Source channel").sortable(),
            Column::text("matched_target_name", "Replacement channel"),
            Column::text("source_group", "Source group").sortable().toggleable(),
            Column::badge("custom_playlist_names", "Custom Playlists").toggleable(),
            Column::badge("bucket", "Match").sortable().colors(&[
                ("matched", Tone::Success),
                ("ambiguous", Tone::Warning),
                ("unmatched", Tone::Gray),
            ]),
            Column::text("match_pass", "Matched by").toggleable(),
            Column::badge("epg_status", "EPG").toggleable().colors(&[
                ("ok", Tone::Success),
                ("conflict", Tone::Warning),
                ("unavailable", Tone::Danger),
                ("none", Tone::Gray),
            ]),
            Column::toggle("epg_confirmed", "Replace EPG", format!("{base}/rows/{{key}}")).toggleable(),
        ],
        rows,
        search: query.search.clone(),
        searchable: true,
        sort,
        pagination,
        header_actions,
        row_actions: vec![
            Action::post("change_match", "Change match", format!("{base}/rows/{{key}}/match"))
                .icon(Icon::ArrowLeftRight)
                .field(
                    Field::search_select(
                        "matched_target_channel_id",
                        "Replacement channel",
                        format!("{base}/target-channels"),
                        &[],
                        labels,
                    )
                    .single()
                    .placeholder("Not migrated"),
                ),
        ],
        bulk_actions: vec![
            Action::post("include", "Include selected", format!("{base}/include")).icon(Icon::Check),
            Action::post("exclude", "Exclude selected", format!("{base}/exclude")).icon(Icon::X),
        ],
        empty: lang::trans(
            "No preview is available yet. Choose a replacement source and build the preview to see how the lineup will migrate.",
            &[],
        ),
        record_action: None,
        poll: None,
        select_all: None,
        filters: vec![
            TableFilter::new(
                "bucket",
                "Match",
                vec![
                    Choice::new("matched", "Matched"),
                    Choice::new("ambiguous", "Ambiguous"),
                    Choice::new("unmatched", "Unmatched"),
                ],
                query.bucket.clone(),
            ),
            TableFilter::new("include", "Included", bool_options("Yes", "No"), query.include.clone()),
            TableFilter::new(
                "in_custom_playlist",
                "Custom Playlist membership",
                bool_options("In a Custom Playlist", "Not in a Custom Playlist"),
                query.in_custom_playlist.clone(),
            ),
        ],
    })
}

/// `candidateLabels()`: an ambiguous row's candidate replacements, by name.
async fn candidate_labels(row: &ProviderMigrationPlanRow, review: Option<&Review>) -> laravel::Result<Option<String>> {
    if row.bucket != "ambiguous" {
        return Ok(None);
    }
    let ids: Vec<i64> = row
        .candidate_target_channel_ids
        .as_ref()
        .and_then(|ids| serde_json::from_value(ids.clone()).ok())
        .unwrap_or_default();
    let Some(review) = review.filter(|_| !ids.is_empty()) else {
        return Ok(Some("-".to_owned()));
    };
    let channels = target_channels(review.target_playlist_id)
        .filter(col("id").is_in(ids))
        .get::<LiveChannel>()
        .await?;
    Ok(Some(
        channels
            .iter()
            .map(|channel| channel.display_name().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(", "),
    ))
}

/// `scopedTargetChannels()`: the replacement's live channels (the review only names one of
/// the user's own).
fn target_channels(target_id: i64) -> db::Builder {
    db::table("channels")
        .filter(col("playlist_id").eq(target_id))
        .filter(col("is_vod").eq(false))
        .select([
            "id",
            "name",
            "name_custom",
            "title",
            "title_custom",
            "stream_id",
            "stream_id_custom",
            "group",
            "epg_channel_id",
        ])
}

/// The configure form.
#[laravel::input]
#[validate(anyone)]
pub struct Configure {
    #[validate(required, label = "Replacement source")]
    target_playlist_id: Option<String>,
    #[serde(default)]
    #[validate(required, label = "Match passes (in order)")]
    passes: Vec<String>,
    #[serde(default)]
    #[validate(required, label = "Configuration to copy onto matched channels")]
    fields: Vec<String>,
    #[serde(default)]
    preserve_epg: bool,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    disable_target_only: bool,
    #[serde(default)]
    migrate_custom_playlists: bool,
}

/// The user's playlist the review targets (`resolveTarget()`).
async fn target(user: &User, id: i64) -> laravel::Result<Playlist> {
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .find(id)
        .await?
        .or_abort(404)
}

/// "Build preview" (`buildPreview()`).
pub async fn preview(
    user: Authenticated<User>,
    session: Session,
    Params(id): Params<i64>,
    Valid(input): Valid<Configure>,
) -> laravel::Result<Redirect> {
    let playlist = source(&user, id).await?;
    let target_id = input.target_playlist_id.as_deref().and_then(|id| id.parse().ok());
    let target = target(&user, target_id.unwrap_or_default()).await?;
    // The known passes, in the order picked
    let passes: Vec<&'static str> = input
        .passes
        .iter()
        .filter_map(|pass| DEFAULT_PASSES.iter().find(|known| *known == pass).copied())
        .collect();
    let preview = provider_migration::build_preview(
        user.id,
        &playlist,
        &target,
        &passes,
        input.preserve_epg,
        fresh_timestamp().await?,
    )
    .await?;
    session.put(
        &session_name(playlist.id),
        &Review {
            session_key: preview.session_key,
            fingerprint: preview.fingerprint,
            target_playlist_id: target.id,
            passes: input.passes,
            fields: input.fields,
            preserve_epg: input.preserve_epg,
            overwrite: input.overwrite,
            disable_target_only: input.disable_target_only,
            migrate_custom_playlists: input.migrate_custom_playlists,
        },
    );
    let body = lang::choice(
        "{1}:matched of :total channel matched. Review and apply below.|[2,*]:matched of :total channels matched. Review and apply below.",
        preview.total as i64,
        &[
            ("matched", &preview.matched.to_string()),
            ("total", &preview.total.to_string()),
        ],
    );
    toast("success", "Preview ready", Some(&body))?;
    Ok(Redirect::to(format!("/playlists/{}/migrate-provider", playlist.id)))
}

/// A row's own switches.
#[laravel::input]
#[validate(anyone)]
pub struct RowSwitches {
    include: Option<bool>,
    epg_confirmed: Option<bool>,
}

/// The Include and Replace EPG switches (Replace EPG only on a conflict).
pub async fn update_row(
    user: Authenticated<User>,
    session: Session,
    Params((id, row_id)): Params<(i64, i64)>,
    Valid(input): Valid<RowSwitches>,
) -> laravel::Result<Redirect> {
    let playlist = source(&user, id).await?;
    let review = review(&session, playlist.id).await?.or_abort(404)?;
    let row = ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(review.session_key))
        .find(row_id)
        .await?
        .or_abort(404)?;
    let mut values = Values::new().set("updated_at", fresh_timestamp().await?);
    if let Some(include) = input.include {
        values = values.set("include", include);
    }
    if let Some(confirmed) = input.epg_confirmed {
        laravel::abort_if(row.epg_status != "conflict", 403)?;
        values = values.set("epg_confirmed", confirmed);
    }
    db::table("provider_migration_plan_rows")
        .filter(col("id").eq(row.id))
        .update(values)
        .await?;
    Ok(Redirect::back())
}

/// "Include selected" and "Exclude selected".
#[laravel::input]
#[validate(anyone)]
pub struct SelectedRows {
    #[validate(required)]
    keys: Vec<String>,
}

async fn set_included(user: &User, session: &Session, id: i64, keys: &[String], include: bool) -> laravel::Result<()> {
    let playlist = source(user, id).await?;
    let review = review(session, playlist.id).await?.or_abort(404)?;
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    db::table("provider_migration_plan_rows")
        .filter(col("session_key").eq(review.session_key) & col("id").is_in(ids))
        .update(
            Values::new()
                .set("include", include)
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    Ok(())
}

pub async fn include(
    user: Authenticated<User>,
    session: Session,
    Params(id): Params<i64>,
    Valid(input): Valid<SelectedRows>,
) -> laravel::Result<Redirect> {
    set_included(&user, &session, id, &input.keys, true).await?;
    Ok(Redirect::back())
}

pub async fn exclude(
    user: Authenticated<User>,
    session: Session,
    Params(id): Params<i64>,
    Valid(input): Valid<SelectedRows>,
) -> laravel::Result<Redirect> {
    set_included(&user, &session, id, &input.keys, false).await?;
    Ok(Redirect::back())
}

/// The replacement channels a search finds (`searchTargetChannels()`).
#[laravel::query]
pub struct ChannelSearch {
    search: Option<String>,
}

pub async fn target_channel_search(
    user: Authenticated<User>,
    session: Session,
    Params(id): Params<i64>,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let playlist = source(&user, id).await?;
    let Some(review) = review(&session, playlist.id).await? else {
        return Ok(Json(Vec::new()));
    };
    // Only the user's own replacement, and not a network's
    let owned = Playlist::query()
        .filter(Playlist::user_id.eq(user.id) & Playlist::is_network_playlist.eq(false))
        .filter(Playlist::id.eq(review.target_playlist_id))
        .exists()
        .await?;
    if !owned {
        return Ok(Json(Vec::new()));
    }
    let mut channels = target_channels(review.target_playlist_id);
    if let Some(search) = query.search.as_deref().filter(|search| !search.is_empty()) {
        channels = channels.filter(db::any([
            col("name").like(format!("%{search}%")),
            col("name_custom").like(format!("%{search}%")),
            col("title").like(format!("%{search}%")),
            col("title_custom").like(format!("%{search}%")),
            col("stream_id").like(format!("%{search}%")),
        ]));
    }
    let found: Vec<LiveChannel> = channels.order_by(col("name").asc()).limit(50).get().await?;
    Ok(Json(
        found
            .iter()
            .map(|channel| Choice::new(&channel.id.to_string(), &channel.label()))
            .collect(),
    ))
}

/// "Change match"'s pick (a list of one, or none).
#[laravel::input]
#[validate(anyone)]
pub struct MatchChoice {
    #[serde(default)]
    matched_target_channel_id: Vec<String>,
}

/// "Change match" (`applyMatchChoice()`).
pub async fn change_match(
    user: Authenticated<User>,
    session: Session,
    Params((id, row_id)): Params<(i64, i64)>,
    Valid(input): Valid<MatchChoice>,
) -> laravel::Result<Redirect> {
    let playlist = source(&user, id).await?;
    let review = review(&session, playlist.id).await?.or_abort(404)?;
    let target = target(&user, review.target_playlist_id).await?;
    let channel = match input
        .matched_target_channel_id
        .first()
        .and_then(|id| id.parse::<i64>().ok())
    {
        Some(channel_id) if !target.is_network_playlist => {
            target_channels(target.id)
                .filter(col("id").eq(channel_id))
                .first::<LiveChannel>()
                .await?
        }
        _ => None,
    };
    let change = provider_migration::change_match(
        row_id,
        review.session_key,
        &playlist,
        &target,
        channel.as_ref(),
        review.preserve_epg,
        fresh_timestamp().await?,
    )
    .await?;
    if let Some(first) = change.displaced.first() {
        let body = lang::choice(
            "{1}:name was already pointing at that replacement channel and has been unset.|[2,*]:count source channels were pointing at that replacement channel and have been unset.",
            change.displaced.len() as i64,
            &[("name", first), ("count", &change.displaced.len().to_string())],
        );
        toast("warning", "Match reassigned", Some(&body))?;
    }
    Ok(Redirect::back())
}

/// "Apply migration" (`apply()`): back to the source's page once it's queued.
pub async fn apply(user: Authenticated<User>, session: Session, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let playlist = source(&user, id).await?;
    let Some(review) = review(&session, playlist.id).await? else {
        toast(
            "warning",
            "Nothing to migrate",
            Some(&lang::trans("No channels are selected for migration.", &[])),
        )?;
        return Ok(Redirect::back());
    };
    let target = target(&user, review.target_playlist_id).await?;
    let options = MigrationOptions {
        fields: review.fields.clone(),
        overwrite: review.overwrite,
        preserve_epg: review.preserve_epg,
        disable_target_only: review.disable_target_only,
        migrate_custom_playlists: review.migrate_custom_playlists,
    };
    match provider_migration::apply(
        &playlist,
        &target,
        review.session_key,
        Some(&review.fingerprint),
        &options,
    )
    .await?
    {
        Applied::Migrating(0) => {
            toast(
                "warning",
                "Nothing to migrate",
                Some(&lang::trans("No channels are selected for migration.", &[])),
            )?;
            Ok(Redirect::back())
        }
        Applied::Migrating(_) => {
            session.forget(&session_name(playlist.id));
            toast(
                "success",
                "Provider migration started",
                Some(&lang::trans(
                    "The lineup is being migrated onto \":name\" in the background. You will be notified on completion.",
                    &[("name", &target.name)],
                )),
            )?;
            Ok(Redirect::to(format!("/playlists/{}", playlist.id)))
        }
        // `CopyAttributesToPlaylist`'s refusal, told here and in the notifications
        Applied::Stale => {
            let body = format!(
                "The channels on \"{}\" or \"{}\" changed since the preview was generated. Please re-open the migration preview and try again.",
                playlist.name, target.name
            );
            if let Some(user_id) = existing_user(playlist.user_id).await? {
                Notification::danger()
                    .title("Migration preview is out of date")
                    .body(body.clone())
                    .send_to(user_id)
                    .await?;
            }
            toast("error", "Migration preview is out of date", Some(&body))?;
            Ok(Redirect::back())
        }
    }
}
