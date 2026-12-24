//! Recording Rules (`DvrRecordingRuleResource`): the user's DVR rules, with their type filter,
//! the Enabled switch (re-enabling one schedules it at once) and the deletes. The create and
//! edit form, with the series rule's upcoming airings, is in `form`.

pub(in crate::http::handlers::ui) mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use super::recordings::{access, names};
use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Icon, Row, Table, TableFilter, Tone, Variant, toast,
};
use crate::models::{DvrRecordingRule, DvrSetting, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format};
use laravel::lang;

/// The rules' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/dvr-recording-rules", index);
    route.post("/dvr-recording-rules", form::store);
    route.delete("/dvr-recording-rules", destroy_selected);
    route.get("/dvr-recording-rules/create", form::create);
    route.get("/dvr-recording-rules/channels", form::channels);
    route.get("/dvr-recording-rules/airings", form::airings);
    route.get("/dvr-recording-rules/{record}/edit", form::edit);
    route.put("/dvr-recording-rules/{record}", form::update);
    route.put("/dvr-recording-rules/{record}/flags", flags);
    route.delete("/dvr-recording-rules/{record}", destroy);
}

/// `DvrRuleType`: each type with its label and color.
pub(in crate::http::handlers::ui) const TYPES: [(&str, &str, Tone); 3] = [
    ("once", "Once", Tone::Info),
    ("series", "Series", Tone::Success),
    ("manual", "Manual", Tone::Warning),
];

/// `DvrSeriesMode`'s colors.
pub(in crate::http::handlers::ui) const MODE_TONES: [(&str, Tone); 3] = [
    ("all", Tone::Info),
    ("new_flag", Tone::Warning),
    ("unique_se", Tone::Success),
];

pub(in crate::http::handlers::ui) fn label(options: &[(&str, &str, Tone)], value: &str) -> String {
    options
        .iter()
        .find(|(option, ..)| *option == value)
        .map_or_else(|| value.to_owned(), |(_, label, _)| lang::get!(label))
}

pub(in crate::http::handlers::ui) fn mode_label(mode: &str) -> String {
    crate::models::DVR_SERIES_MODES
        .iter()
        .find(|(value, _)| *value == mode)
        .map_or_else(|| mode.to_owned(), |(_, label)| lang::get!(label))
}

/// The user's rules (`HasUserFiltering`).
fn owned(user: &User) -> db::Builder<DvrRecordingRule> {
    DvrRecordingRule::query().filter(DvrRecordingRule::user_id.eq(user.id))
}

pub(super) async fn find(user: &User, id: i64) -> laravel::Result<DvrRecordingRule> {
    access(user)?;
    owned(user).find(id).await?.or_abort(404)
}

/// The rules.
#[derive(Page)]
#[page("dvr-recording-rules/Index")]
pub struct Index {
    table: Table,
}

/// The table's query, with its type filter.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct RuleQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    r#type: Option<String>,
}

/// The columns the table sorts by.
const SORTABLE: &[&str] = &["type", "enabled", "series_title", "created_at"];

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<RuleQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let filters = vec![TableFilter::new(
        "type",
        "Type",
        TYPES
            .iter()
            .map(|(value, label, _)| Choice::new(value, &lang::get!(label)))
            .collect(),
        query.r#type.clone(),
    )];
    let mut builder = owned(&user);
    if let Some(kind) = filters[0].value.clone() {
        builder = builder.filter(DvrRecordingRule::r#type.eq(kind));
    }
    // The search reads the title and the channel's title
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
    {
        let channels = db::table("channels")
            .select(["id"])
            .filter(col("title").contains(search));
        builder = builder.filter(db::any([
            col("series_title").contains(search),
            col("channel_id").is_in(channels),
        ]));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("created_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let (rules, sort, pagination) = resource::paginate(builder, &table_query, &[], SORTABLE, "id").await?;

    let channels = names(
        "channels",
        "title",
        rules.iter().filter_map(|rule| rule.channel_id).collect(),
    )
    .await?;
    // `dvrSetting.playlist.name`: the setting's standard playlist only, as the column read it
    let setting_playlists: HashMap<i64, i64> = DvrSetting::query()
        .filter(DvrSetting::id.is_in(rules.iter().map(|rule| rule.dvr_setting_id).collect::<Vec<_>>()))
        .get()
        .await?
        .into_iter()
        .filter_map(|setting| Some((setting.id, setting.playlist_id?)))
        .collect();
    let playlists = names("playlists", "name", setting_playlists.values().copied().collect()).await?;
    // A one-time rule shows its programme's title
    let programme_ids: Vec<i64> = rules
        .iter()
        .filter(|rule| rule.r#type == "once" && rule.series_title.is_none())
        .filter_map(|rule| rule.programme_id.as_deref()?.parse().ok())
        .collect();
    let programmes = names("epg_programmes", "title", programme_ids).await?;

    let rows = rules
        .into_iter()
        .map(|rule| {
            let title = rule.series_title.clone().or_else(|| {
                (rule.r#type == "once")
                    .then(|| rule.programme_id.as_deref()?.parse::<i64>().ok())
                    .flatten()
                    .and_then(|id| programmes.get(&id).cloned())
            });
            let description = match rule.r#type.as_str() {
                "once" => lang::get!("One-time recording"),
                // `manual_start->format('d M Y H:i')`, in the app timezone
                "manual" => rule.manual_start.map_or_else(
                    || "-".to_owned(),
                    |at| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), "d M Y H:i"),
                ),
                _ => String::new(),
            };
            // The column holds the editor's wall clock, which reads back as UTC
            let created = rule
                .created_at
                .map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format));
            Row::new(rule.id.to_string())
                .cell("type", label(&TYPES, &rule.r#type))
                .cell("enabled", rule.enabled)
                .cell("series_title", title.unwrap_or_else(|| "-".to_owned()))
                .description("series_title", description)
                .cell(
                    "channel",
                    rule.channel_id
                        .and_then(|id| channels.get(&id).cloned())
                        .unwrap_or_else(|| "-".to_owned()),
                )
                .cell(
                    "playlist",
                    json!(
                        setting_playlists
                            .get(&rule.dvr_setting_id)
                            .and_then(|id| playlists.get(id))
                    ),
                )
                .cell(
                    "series_mode",
                    json!((rule.r#type == "series").then(|| mode_label(&rule.series_mode))),
                )
                .cell("created_at", json!(created))
                .actions(&["delete", "edit"])
        })
        .collect();

    let type_colors: Vec<(String, Tone)> = TYPES
        .iter()
        .map(|(_, label, tone)| (lang::get!(label), *tone))
        .collect();
    let mode_colors: Vec<(String, Tone)> = MODE_TONES
        .iter()
        .map(|(mode, tone)| (mode_label(mode), *tone))
        .collect();
    let type_colors: Vec<(&str, Tone)> = type_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .collect();
    let mode_colors: Vec<(&str, Tone)> = mode_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::badge("type", "Type").colors(&type_colors).sortable(),
            Column::toggle("enabled", "Enabled", "/dvr-recording-rules/{key}/flags")
                .sortable()
                .toggleable(),
            Column::text("series_title", "Title / Pattern").sortable(),
            Column::text("channel", "Channel"),
            Column::text("playlist", "Playlist").toggleable(),
            Column::badge("series_mode", "Mode").colors(&mode_colors).toggleable(),
            Column::text("created_at", "Created at").sortable().hidden(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New recording rule", "/dvr-recording-rules/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", "/dvr-recording-rules/{key}")
                .icon_only()
                .confirm(
                    "Delete Recording Rule",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            Action::visit("edit", "Edit", "/dvr-recording-rules/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/dvr-recording-rules").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters,
        empty: "No recording rules".to_owned(),
    };
    Ok(Index { table }.render())
}

/// The Enabled switch.
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: bool,
}

pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let rule = find(&user, id).await?;
    form::save_enabled(&rule, input.enabled).await?;
    Ok(Redirect::back())
}

/// The rules deleted (`$rule->delete()`; their recordings keep, without the rule).
async fn delete(ids: Vec<i64>) -> laravel::Result<()> {
    for id in ids {
        crate::dvr::actions::delete_rule(id).await?;
    }
    Ok(())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let rule = find(&user, id).await?;
    delete(vec![rule.id]).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::to("/dvr-recording-rules"))
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let owned: Vec<i64> = owned(&user)
        .filter(DvrRecordingRule::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|rule| rule.id)
        .collect();
    delete(owned).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// `now()` as the editor writes it into a plain `timestamp` column.
pub(in crate::http::handlers::ui) fn wall_now(timezone: &TimeZone) -> laravel::time::Timestamp {
    app_time::to_second(app_time::now(timezone))
}
