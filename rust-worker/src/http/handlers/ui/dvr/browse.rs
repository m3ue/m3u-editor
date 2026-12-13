//! Browse Shows (`App\Filament\Pages\BrowseShows`): the upcoming shows of the user's guide data,
//! searched and narrowed to a DVR setting's channels (`crate::dvr::browse`), with their posters
//! (loaded after the page, as the panel did), a show's airings and the Once and Series rules
//! made from them.

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use crate::dvr::browse::{Browse, Filters, PER_PAGE, Recorded, SeriesOptions, ShowCard, ShowDetail};
use crate::http::handlers::ui::resource::{Choice, toast};
use crate::models::{DvrSetting, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

use super::recordings::access;
use super::rules::form::{MAX_PADDING, padding_seconds, settings_options};

pub(super) fn routes(route: &mut Router) {
    route.get("/browse-shows", index);
    route.post("/browse-shows/posters", posters);
    route.get("/browse-shows/show", show);
    route.get("/browse-shows/channels", channels);
    route.post("/browse-shows/record-once", record_once);
    route.post("/browse-shows/record-next", record_next);
    route.post("/browse-shows/record-series", record_series);
}

/// The look-ahead windows offered, in days.
const DAYS: [i64; 3] = [7, 14, 30];

#[derive(Page)]
#[page("browse-shows/Index")]
pub struct BrowseShows {
    browse: BrowseState,
}

/// What the page draws, for the main UI's page and the playlist viewer's.
#[typescript]
#[derive(Serialize)]
pub struct BrowseState {
    /// Where its routes are: `/browse-shows`, or the playlist viewer's.
    base: String,
    /// The DVR setting is the playlist's own, so there's no picker (the playlist viewer's).
    fixed_setting: bool,
    /// The user's enabled DVR settings, by their playlist's name.
    settings: Vec<Choice>,
    /// The picked setting's playlist's channel groups.
    groups: Vec<Choice>,
    dvr_setting_id: Option<i64>,
    keyword: String,
    category: String,
    description_keyword: String,
    group_id: Option<i64>,
    channel_id: Option<i64>,
    /// The picked Channel filter's label.
    channel_label: Option<String>,
    days: i64,
    searched: bool,
    page: usize,
    shows: Vec<ShowCard>,
    total: usize,
    pages: usize,
    /// No timezone is set, so airings show in UTC (`getTimezoneNotSetProperty()`).
    timezone_not_set: bool,
}

/// The search, kept in the page's URL (and sent along with the record actions).
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct BrowseQuery {
    dvr_setting_id: Option<i64>,
    keyword: Option<String>,
    category: Option<String>,
    description_keyword: Option<String>,
    group_id: Option<i64>,
    channel_id: Option<i64>,
    days: Option<i64>,
    searched: Option<String>,
    /// The show a detail is for.
    title: Option<String>,
    /// The Channel pickers' search.
    search: Option<String>,
    /// The Series rule's channel picker, which offers disabled channels too.
    series: Option<String>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
}

impl BrowseQuery {
    pub(in crate::http::handlers::ui) fn filters(&self) -> Filters {
        let text = |value: &Option<String>| value.as_deref().map(str::trim).unwrap_or_default().to_owned();
        Filters {
            keyword: text(&self.keyword),
            category: text(&self.category),
            description_keyword: text(&self.description_keyword),
            group_id: self.group_id.filter(|id| *id > 0),
            channel_id: self.channel_id.filter(|id| *id > 0),
            days: self.days.filter(|days| DAYS.contains(days)).unwrap_or(14),
        }
    }
}

/// The picked DVR setting, else (`mount()`) the user's first.
async fn browse(user: &User, query: &BrowseQuery) -> laravel::Result<Browse> {
    let setting_id = match query.dvr_setting_id {
        Some(id) => Some(id),
        None => DvrSetting::query()
            .filter(DvrSetting::user_id.eq(user.id))
            .order_by(DvrSetting::id.asc())
            .first()
            .await?
            .map(|setting| setting.id),
    };
    let timezone = GeneralSettings::load().await?.timezone();
    Browse::new(user.id, setting_id, timezone).await
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let browse = browse(&user, &query).await?;
    let settings: Vec<Choice> = settings_options(&user)
        .await?
        .into_iter()
        .map(|(value, label)| Choice::new(&value, &label))
        .collect();
    Ok(BrowseShows {
        browse: state(&browse, &query, "/browse-shows", Some(settings)).await?,
    }
    .render())
}

/// The page's state over the setting: `settings` to pick from, else the fixed setting of the
/// playlist viewer (which has no timezone notice).
pub(in crate::http::handlers::ui) async fn state(
    browse: &Browse,
    query: &BrowseQuery,
    base: &str,
    settings: Option<Vec<Choice>>,
) -> laravel::Result<BrowseState> {
    let filters = query.filters();
    let searched = query.searched.as_deref().is_some_and(|searched| searched == "1");
    let (shows, total) = if searched {
        browse.page(&filters, query.page).await?
    } else {
        (Vec::new(), 0)
    };
    let groups = browse
        .groups()
        .await?
        .into_iter()
        .map(|(id, name)| Choice::new(&id.to_string(), &name))
        .collect();
    let channel_label = match filters.channel_id {
        Some(id) => Browse::channel_name(id).await?,
        None => None,
    };
    let general = GeneralSettings::load().await?;
    let editor = crate::config::editor();
    let timezone_not_set = settings.is_some()
        && editor.tz.as_deref().is_none_or(str::is_empty)
        && general.string("app_timezone").is_none_or(|zone| zone.is_empty());
    Ok(BrowseState {
        base: base.to_owned(),
        fixed_setting: settings.is_none(),
        settings: settings.unwrap_or_default(),
        groups,
        dvr_setting_id: browse.setting.as_ref().map(|setting| setting.id),
        keyword: filters.keyword,
        category: filters.category,
        description_keyword: filters.description_keyword,
        group_id: filters.group_id,
        channel_id: filters.channel_id,
        channel_label,
        days: filters.days,
        searched,
        page: query.page,
        shows,
        total,
        pages: total.div_ceil(PER_PAGE),
        timezone_not_set,
    })
}

#[laravel::input]
#[validate(anyone)]
pub struct PosterLookup {
    titles: Vec<String>,
}

/// `loadPosters()`: the page's shows' poster URLs, by title.
pub async fn posters(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<PosterLookup>,
) -> laravel::Result<Json<HashMap<String, Option<String>>>> {
    access(&user)?;
    Ok(Json(poster_urls(input).await))
}

pub(in crate::http::handlers::ui) async fn poster_urls(input: PosterLookup) -> HashMap<String, Option<String>> {
    let titles: Vec<String> = input.titles.into_iter().take(PER_PAGE).collect();
    crate::dvr::show_metadata::resolve_posters(&titles).await
}

/// A show's details (`openShowDetail()`), with the channel its first airing is on.
#[derive(Serialize)]
pub struct ShowAnswer {
    show: Option<ShowDetail>,
    source_channel_id: Option<i64>,
    source_channel_name: Option<String>,
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Json<ShowAnswer>> {
    access(&user)?;
    let browse = browse(&user, &query).await?;
    Ok(Json(show_answer(&browse, &query).await?))
}

pub(in crate::http::handlers::ui) async fn show_answer(
    browse: &Browse,
    query: &BrowseQuery,
) -> laravel::Result<ShowAnswer> {
    let filters = query.filters();
    let title = query.title.clone().unwrap_or_default();
    let source = browse.source_channel(&filters, &title).await?;
    Ok(ShowAnswer {
        show: browse.detail(&filters, &title).await?,
        source_channel_id: source.as_ref().map(|(id, _)| *id),
        source_channel_name: source.and_then(|(_, name)| name),
    })
}

/// The Channel pickers' search (`getSearchResultsUsing()`).
pub async fn channels(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    access(&user)?;
    let browse = browse(&user, &query).await?;
    Ok(Json(channel_choices(&browse, &query).await?))
}

pub(in crate::http::handlers::ui) async fn channel_choices(
    browse: &Browse,
    query: &BrowseQuery,
) -> laravel::Result<Vec<Choice>> {
    let series = query.series.as_deref() == Some("1");
    let found = browse
        .search_channels(
            query.search.as_deref().unwrap_or_default().trim(),
            !series,
            if series { 48 } else { 50 },
        )
        .await?;
    Ok(found
        .into_iter()
        .map(|(id, label)| Choice::new(&id.to_string(), &label))
        .collect())
}

/// The toast a rule's making ends with.
fn recorded(result: Recorded, kind: &str) -> laravel::Result<Redirect> {
    match result {
        Recorded::Created(title) => {
            let message = match kind {
                "once" => "Once rule created for \":title\"",
                _ => "Series rule created for \":title\"",
            };
            toast("success", &lang::trans(message, &[("title", &title)]), None)?;
        }
        Recorded::NoSetting => toast("warning", "Select a DVR Setting first.", None)?,
        Recorded::NotFound => toast("error", "Programme not found.", None)?,
        Recorded::Exists(title) => match kind {
            "once" => toast("warning", "A Once rule for this programme already exists.", None)?,
            _ => toast(
                "warning",
                &lang::trans("A Series rule for \":title\" already exists.", &[("title", &title)]),
                None,
            )?,
        },
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct RecordOnce {
    #[validate(required)]
    programme_id: i64,
}

/// `recordOnce()`.
pub async fn record_once(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
    Valid(input): Valid<RecordOnce>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let browse = browse(&user, &query).await?;
    record_once_with(&browse, input).await
}

pub(in crate::http::handlers::ui) async fn record_once_with(
    browse: &Browse,
    input: RecordOnce,
) -> laravel::Result<Redirect> {
    recorded(browse.record_once(input.programme_id).await?, "once")
}

#[laravel::input]
#[validate(anyone)]
pub struct RecordTitle {
    #[validate(required)]
    title: String,
}

/// `quickRecordNextAiring()`: a Once rule for the show's next airing.
pub async fn record_next(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
    Valid(input): Valid<RecordTitle>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let browse = browse(&user, &query).await?;
    record_next_with(&browse, &query, input).await
}

pub(in crate::http::handlers::ui) async fn record_next_with(
    browse: &Browse,
    query: &BrowseQuery,
    input: RecordTitle,
) -> laravel::Result<Redirect> {
    if browse.setting.is_none() {
        return recorded(Recorded::NoSetting, "once");
    }
    match browse.next_airing(&query.filters(), &input.title).await? {
        Some(programme) => recorded(browse.record_once(programme.id).await?, "once"),
        None => {
            toast(
                "warning",
                &lang::trans("No upcoming airings found for \":title\"", &[("title", &input.title)]),
                None,
            )?;
            Ok(Redirect::back())
        }
    }
}

#[laravel::input]
#[validate(anyone)]
pub struct RecordSeries {
    #[validate(required)]
    title: String,
    /// The setting's defaults (`recordSeriesDefaults()`) rather than the Advanced options.
    defaults: Option<bool>,
    new_only: Option<bool>,
    /// A channel's id, `0` for "From Original Source" or `-1` for "Any channel".
    channel: Option<i64>,
    #[validate(min_value(1), max_value(99), label = "Priority")]
    priority: Option<i64>,
    start_amount: Option<i64>,
    start_unit: Option<String>,
    start_direction: Option<String>,
    end_amount: Option<i64>,
    end_unit: Option<String>,
    end_direction: Option<String>,
    #[validate(min_value(1), label = "Keep last N recordings")]
    keep_last: Option<i64>,
}

/// `recordSeriesDefaults()` and `recordSeriesWithOptions()`.
pub async fn record_series(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
    Valid(input): Valid<RecordSeries>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let browse = browse(&user, &query).await?;
    record_series_with(&browse, &query, input).await
}

pub(in crate::http::handlers::ui) async fn record_series_with(
    browse: &Browse,
    query: &BrowseQuery,
    input: RecordSeries,
) -> laravel::Result<Redirect> {
    let filters = query.filters();
    if input.defaults.unwrap_or(false) {
        return recorded(browse.record_series_defaults(&filters, &input.title).await?, "series");
    }
    let padding = |amount: Option<i64>, unit: &Option<String>, direction: &Option<String>| {
        let seconds = padding_seconds(Some(amount.unwrap_or(0)), unit.as_deref(), direction.as_deref()).unwrap_or(0);
        seconds.clamp(-MAX_PADDING, MAX_PADDING) as i32
    };
    let channel = input.channel.unwrap_or(0);
    let source = if channel == 0 {
        browse.source_channel(&filters, &input.title).await?.map(|(id, _)| id)
    } else {
        None
    };
    let new_only = input.new_only.unwrap_or(false);
    let options = SeriesOptions {
        series_mode: if new_only { "new_flag" } else { "all" }.to_owned(),
        new_only,
        channel_id: (channel > 0).then_some(channel),
        source_channel_id: source,
        priority: input.priority.unwrap_or(50) as i16,
        start_early_seconds: Some(padding(input.start_amount, &input.start_unit, &input.start_direction)),
        end_late_seconds: Some(padding(input.end_amount, &input.end_unit, &input.end_direction)),
        keep_last: input.keep_last.map(|keep| keep.min(i64::from(i16::MAX)) as i16),
    };
    recorded(browse.record_series(&input.title, options).await?, "series")
}
