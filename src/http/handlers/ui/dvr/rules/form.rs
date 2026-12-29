//! A recording rule's create and edit form (`DvrRecordingRuleResource::form()`), a page each
//! rather than the panel's slide-overs: the DVR setting, the rule type and its manual window,
//! channel or series title, the padding and retention, and a series rule's upcoming airings
//! (`HasDvrMatchedAirings`).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::validation::{InvalidInput, Sometimes};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::super::recordings::{access, owner_names};
use super::{TYPES, find, wall_now};
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, Form, FormSection, FormTab, Method, PreviewList, PreviewPanel, toast,
};
use crate::models::{DVR_SERIES_MODES, DvrRecordingRule, DvrSetting, User};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// A rule's form page.
#[derive(Page)]
#[page("dvr-recording-rules/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// "From Original Source": a rule following its programme's source channel rather than a
/// channel of the playlist's.
pub(in crate::http::handlers::ui) const ORIGINAL_SOURCE: &str = "0";

/// The largest padding either way (`DvrPaddingFields::MAX_SECONDS`).
pub(in crate::http::handlers::ui) const MAX_PADDING: i64 = 86_400;

/// The fields the airings preview sends.
const PREVIEWED: [&str; 6] = [
    "type",
    "series_title",
    "series_mode",
    "dvr_setting_id",
    "channel_id",
    "sports_dedup_days",
];

/// The user's enabled DVR settings, by their playlist's name (`DVR #id` without one).
pub(in crate::http::handlers::ui::dvr) async fn settings_options(
    user: &User,
) -> laravel::Result<Vec<(String, String)>> {
    let settings: Vec<i64> = DvrSetting::query()
        .filter(DvrSetting::user_id.eq(user.id) & DvrSetting::enabled.eq(true))
        .order_by(DvrSetting::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|setting| setting.id)
        .collect();
    let owners = owner_names(settings.clone()).await?;
    Ok(settings
        .into_iter()
        .map(|id| {
            let name = owners.get(&id).cloned().unwrap_or_else(|| format!("DVR #{id}"));
            (id.to_string(), name)
        })
        .collect())
}

/// `DvrPaddingFields::make()`: the direction, unit and amount a padding is edited as.
pub(in crate::http::handlers::ui) fn padding_fields(field: &str, is_start: bool) -> [Field; 3] {
    let (extend, trim) = if is_start { ("Early", "Late") } else { ("Late", "Early") };
    [
        Field::buttons(
            &format!("{field}_direction"),
            "Direction",
            vec![Choice::new("extend", extend), Choice::new("trim", trim)],
        )
        .default("extend"),
        Field::buttons(
            &format!("{field}_unit"),
            "Unit",
            vec![Choice::new("sec", "sec"), Choice::new("min", "min")],
        )
        .default("sec"),
        Field::number(&format!("{field}_amount"), "Amount", Some(0), None)
            .placeholder("Leave blank to use playlist default")
            .column_span_full(),
    ]
}

/// `DvrPaddingFields::fromSeconds()`: the amount, unit and direction stored seconds edit as.
pub(in crate::http::handlers::ui) fn padding_parts(seconds: Option<i32>) -> (Option<i64>, &'static str, &'static str) {
    let Some(seconds) = seconds else {
        return (None, "sec", "extend");
    };
    let absolute = i64::from(seconds).abs();
    let direction = if seconds < 0 { "trim" } else { "extend" };
    if absolute != 0 && absolute % 60 == 0 {
        (Some(absolute / 60), "min", direction)
    } else {
        (Some(absolute), "sec", direction)
    }
}

/// `DvrPaddingFields::toSeconds()`: none without an amount.
pub(in crate::http::handlers::ui) fn padding_seconds(
    amount: Option<i64>,
    unit: Option<&str>,
    direction: Option<&str>,
) -> Option<i64> {
    let seconds = amount? * if unit == Some("min") { 60 } else { 1 };
    Some(if direction == Some("trim") { -seconds } else { seconds })
}

async fn form(user: &User, rule: Option<&DvrRecordingRule>) -> laravel::Result<Form> {
    let series = || json!("series");
    let manual = || json!("manual");
    let [start_direction, start_unit, start_amount] = padding_fields("start_early_seconds", true);
    let [end_direction, end_unit, end_amount] = padding_fields("end_late_seconds", false);
    let mut labels = BTreeMap::new();
    if let Some(rule) = rule {
        if let Some(channel_id) = rule.channel_id {
            let label: Option<(Option<String>, Option<String>)> = db::table("channels")
                .select(["title", "name"])
                .filter(col("id").eq(channel_id))
                .first()
                .await?;
            if let Some((title, name)) = label {
                labels.insert(
                    channel_id.to_string(),
                    title.filter(|title| !title.is_empty()).or(name).unwrap_or_default(),
                );
            }
        } else if rule.source_channel_id.is_some() {
            labels.insert(ORIGINAL_SOURCE.to_owned(), lang::get!("From Original Source"));
        }
    }
    let fields = vec![
        Field::toggle("enabled", "Enabled").on().column_span_full(),
        Field::select("dvr_setting_id", "DVR Setting (Playlist)", settings_options(user).await?)
            .sets_on_change(None, &[("channel_id", json!([]))]),
        Field::select(
            "type",
            "Rule Type",
            TYPES.iter().map(|(value, label, _)| ((*value).to_owned(), (*label).to_owned())),
        ),
        Field::datetime("manual_start", "Manual Start").visible_when_equals("type", manual()),
        Field::datetime("manual_end", "Manual End").visible_when_equals("type", manual()),
        Field::search_select(
            "channel_id",
            "Channel",
            "/dvr-recording-rules/channels",
            &["dvr_setting_id"],
            labels,
        )
        .single()
        .help_when_all(
            &[("type", series())],
            "Series rules only match against channels with EPG data mapped. If a rule never records, confirm this channel has an EPG source assigned.",
        ),
        Field::text("series_title", "Series Title")
            .placeholder("e.g. Breaking Bad")
            .visible_when_equals("type", series()),
        Field::select(
            "series_mode",
            "Record Episodes",
            DVR_SERIES_MODES
                .iter()
                .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
        )
        .help("Set per-playlist defaults under Playlists → Edit → DVR Settings.")
        .visible_when_equals("type", series()),
        Field::number("sports_dedup_days", "Sports Dedup Window (Days)", Some(0), None)
            .placeholder("Playlist default")
            .help("For sports airings without season/episode data: a same-title airing within this many days of a recent game is treated as a replay (skipped); beyond it, a new event is recorded. Blank uses the playlist default (2 days); 0 records every same-title airing.")
            .visible_when_equals("type", series()),
        Field::select(
            "enable_comskip",
            "Commercial Detection (Comskip)",
            [
                ("1".to_owned(), "Enable".to_owned()),
                ("0".to_owned(), "Disable".to_owned()),
            ],
        )
        .placeholder("Inherit from DVR Setting")
        .info("When not set, the DVR Setting default is used. Comskip detects and marks commercials in recordings. The Emby.ComSkiper plugin for Emby is available at https://github.com/BillOatmanWork/Emby.ComSkipper"),
        Field::number("keep_last", "Keep Last N Recordings", Some(1), None).placeholder("Leave blank to keep all"),
        Field::number("priority", "Priority", None, None),
    ];
    let sections = vec![
        FormSection::new(None, fields).columns(2),
        FormSection::new(Some("Start Padding"), vec![start_direction, start_unit, start_amount]).columns(2),
        FormSection::new(Some("End Padding"), vec![end_direction, end_unit, end_amount]).columns(2),
        FormSection::new(
            Some("Upcoming Airings"),
            vec![
                Field::preview(
                    "airings",
                    "Upcoming Airings",
                    "/dvr-recording-rules/airings",
                    &PREVIEWED,
                    "",
                )
                .column_span_full(),
            ],
        )
        .visible_when_equals("type", series()),
    ];
    let (url, method, submit) = match rule {
        Some(rule) => (format!("/dvr-recording-rules/{}", rule.id), Method::Put, "Save changes"),
        None => ("/dvr-recording-rules".to_owned(), Method::Post, "Create"),
    };
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("rule", "Recording Rule", sections)],
        values: values(rule, &timezone),
        submit_label: submit.to_owned(),
    }
    .rules_from::<RuleForm>())
}

/// The form's values: a new rule's defaults, else the record's.
fn values(rule: Option<&DvrRecordingRule>, timezone: &TimeZone) -> BTreeMap<String, Value> {
    let Some(rule) = rule else {
        return BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("type".to_owned(), json!("once")),
            ("series_mode".to_owned(), json!("unique_se")),
            ("priority".to_owned(), json!(50)),
            ("channel_id".to_owned(), json!([])),
            ("start_early_seconds_unit".to_owned(), json!("sec")),
            ("start_early_seconds_direction".to_owned(), json!("extend")),
            ("end_late_seconds_unit".to_owned(), json!("sec")),
            ("end_late_seconds_direction".to_owned(), json!("extend")),
        ]);
    };
    // The manual window is an instant, edited in the app timezone
    let local = |at: Option<Timestamp>| {
        at.map(|at| {
            at.to_zoned_datetime(timezone.clone())
                .strftime("%Y-%m-%dT%H:%M")
                .to_string()
        })
    };
    // A rule following its source channel shows "From Original Source"
    let channel = match (rule.channel_id, rule.source_channel_id) {
        (Some(channel_id), _) => vec![channel_id.to_string()],
        (None, Some(_)) => vec![ORIGINAL_SOURCE.to_owned()],
        (None, None) => Vec::new(),
    };
    let mut values = BTreeMap::from([
        ("enabled".to_owned(), json!(rule.enabled)),
        ("dvr_setting_id".to_owned(), json!(rule.dvr_setting_id.to_string())),
        ("type".to_owned(), json!(rule.r#type)),
        ("manual_start".to_owned(), json!(local(rule.manual_start))),
        ("manual_end".to_owned(), json!(local(rule.manual_end))),
        ("channel_id".to_owned(), json!(channel)),
        ("series_title".to_owned(), json!(rule.series_title)),
        ("series_mode".to_owned(), json!(rule.series_mode)),
        ("sports_dedup_days".to_owned(), json!(rule.sports_dedup_days)),
        (
            "enable_comskip".to_owned(),
            json!(rule.enable_comskip.map(|on| if on { "1" } else { "0" })),
        ),
        ("keep_last".to_owned(), json!(rule.keep_last)),
        ("priority".to_owned(), json!(rule.priority)),
    ]);
    for (field, seconds) in [
        ("start_early_seconds", rule.start_early_seconds),
        ("end_late_seconds", rule.end_late_seconds),
    ] {
        let (amount, unit, direction) = padding_parts(seconds);
        values.insert(format!("{field}_amount"), json!(amount));
        values.insert(format!("{field}_unit"), json!(unit));
        values.insert(format!("{field}_direction"), json!(direction));
    }
    values
}

/// The create page.
pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get!("New recording rule"),
        actions: Vec::new(),
        form: form(&user, None).await?,
    }
    .render())
}

/// The edit page.
pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let rule = find(&user, id).await?;
    let title = rule
        .series_title
        .clone()
        .unwrap_or_else(|| lang::get!("Recording Rule"));
    Ok(Edit {
        title,
        actions: vec![
            Action::delete("delete", "Delete", format!("/dvr-recording-rules/{}", rule.id)).confirm(
                "Delete Recording Rule",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&rule)).await?,
    }
    .render())
}

/// The form.
#[laravel::input]
#[validate(anyone)]
pub struct RuleForm {
    enabled: Option<bool>,
    #[validate(required, label = "DVR Setting (Playlist)")]
    dvr_setting_id: String,
    #[validate(required, label = "Rule Type")]
    r#type: String,
    #[validate(required_if(r#type, "manual").message("The :attribute field is required."), label = "Manual Start")]
    manual_start: Option<String>,
    #[validate(required_if(r#type, "manual").message("The :attribute field is required."), label = "Manual End")]
    manual_end: Option<String>,
    // A manual window has no guide programme to find a channel by
    #[validate(required_if(r#type, "manual").message("The :attribute field is required."), label = "Channel")]
    channel_id: Option<Vec<String>>,
    #[validate(required_if(r#type, "series").message("The :attribute field is required."), max_length(255), label = "Series Title")]
    series_title: Option<String>,
    // Required when sent; a request without it records unique episodes
    #[validate(required, label = "Record Episodes")]
    series_mode: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Sports Dedup Window (Days)")]
    sports_dedup_days: Option<i64>,
    enable_comskip: Option<String>,
    start_early_seconds_amount: Option<i64>,
    start_early_seconds_unit: Option<String>,
    start_early_seconds_direction: Option<String>,
    end_late_seconds_amount: Option<i64>,
    end_late_seconds_unit: Option<String>,
    end_late_seconds_direction: Option<String>,
    #[validate(min_value(1), label = "Keep Last N Recordings")]
    keep_last: Option<i64>,
    #[validate(required, label = "Priority")]
    priority: i64,
}

pub(in crate::http::handlers::ui) fn message(rule: &str, attribute: &str) -> String {
    lang::get!(rule, attribute = lang::get!(attribute))
}

/// A picked time in the app timezone as an instant.
pub(in crate::http::handlers::ui) fn parse_local(
    picked: Option<&str>,
    timezone: &TimeZone,
) -> Result<Option<Timestamp>, ()> {
    let Some(picked) = picked.filter(|picked| !picked.is_empty()) else {
        return Ok(None);
    };
    picked
        .get(..16)
        .unwrap_or(picked)
        .replace(' ', "T")
        .parse::<DateTime>()
        .ok()
        .and_then(|at| at.to_zoned_datetime(timezone.clone()).ok())
        .map(|at| Some(at.timestamp()))
        .ok_or(())
}

/// The columns the form saves, once its checks pass. `source` is the rule's source channel,
/// kept for "From Original Source".
async fn saved(user: &User, input: RuleForm, source: Option<i64>) -> laravel::Result<Values> {
    let timezone = GeneralSettings::load().await?.timezone();
    let mut errors = InvalidInput::new();
    let setting_id = input.dvr_setting_id.parse::<i64>().ok();
    let setting_owned = match setting_id {
        Some(id) => {
            DvrSetting::query()
                .filter(DvrSetting::id.eq(id) & DvrSetting::user_id.eq(user.id) & DvrSetting::enabled.eq(true))
                .exists()
                .await?
        }
        None => false,
    };
    if !setting_owned {
        errors.add(
            "dvr_setting_id",
            message("The selected :attribute is invalid.", "DVR Setting (Playlist)"),
        );
    }
    if !TYPES.iter().any(|(value, ..)| *value == input.r#type) {
        errors.add("type", message("The selected :attribute is invalid.", "Rule Type"));
    }
    let series_mode = input
        .series_mode
        .present()
        .cloned()
        .flatten()
        .unwrap_or_else(|| "unique_se".to_owned());
    if !DVR_SERIES_MODES.iter().any(|(value, _)| *value == series_mode) {
        errors.add(
            "series_mode",
            message("The selected :attribute is invalid.", "Record Episodes"),
        );
    }
    let is_series = input.r#type == "series";
    let start = parse_local(input.manual_start.as_deref(), &timezone);
    let end = parse_local(input.manual_end.as_deref(), &timezone);
    for (field, label, parsed) in [
        ("manual_start", "Manual Start", &start),
        ("manual_end", "Manual End", &end),
    ] {
        if parsed.is_err() {
            errors.add(field, message("The :attribute field must be a valid date.", label));
        }
    }
    let (start, end) = (start.unwrap_or(None), end.unwrap_or(None));
    if let (Some(start), Some(end)) = (start, end)
        && end <= start
    {
        errors.add(
            "manual_end",
            lang::get!(
                "The :attribute field must be a date after :date.",
                attribute = lang::get!("Manual End"),
                date = lang::get!("Manual Start")
            ),
        );
    }
    let series_title = input
        .series_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    // The channel: one of the setting's owner's, or the rule's original source
    let picked = input
        .channel_id
        .as_ref()
        .and_then(|picked| picked.first().cloned())
        .filter(|picked| !picked.is_empty());
    let (channel_id, source_channel_id) = match picked.as_deref() {
        None => (None, None),
        Some(ORIGINAL_SOURCE) => (None, source),
        Some(picked) => {
            let id = picked.parse::<i64>().ok();
            let owned = match (id, setting_id.filter(|_| setting_owned)) {
                (Some(id), Some(setting)) => owner_channels(setting).await?.is_some_and(|ids| ids.contains(&id)),
                _ => false,
            };
            if !owned {
                errors.add("channel_id", message("The selected :attribute is invalid.", "Channel"));
            }
            (id, None)
        }
    };
    let mut paddings = Vec::new();
    for (field, amount, unit, direction) in [
        (
            "start_early_seconds",
            input.start_early_seconds_amount,
            input.start_early_seconds_unit.as_deref(),
            input.start_early_seconds_direction.as_deref(),
        ),
        (
            "end_late_seconds",
            input.end_late_seconds_amount,
            input.end_late_seconds_unit.as_deref(),
            input.end_late_seconds_direction.as_deref(),
        ),
    ] {
        if amount.is_some_and(|amount| amount < 0) {
            errors.add(
                format!("{field}_amount"),
                lang::get!(
                    "The :attribute field must be at least :min.",
                    attribute = lang::get!("Amount"),
                    min = "0"
                ),
            );
        }
        let seconds = padding_seconds(amount, unit, direction);
        if seconds.is_some_and(|seconds| seconds.abs() > MAX_PADDING) {
            errors.add(
                format!("{field}_amount"),
                lang::get!(
                    "The padding may not be greater than :max seconds.",
                    max = MAX_PADDING.to_string()
                ),
            );
        }
        paddings.push((field, seconds));
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    let mut values = Values::new()
        .set("enabled", input.enabled.unwrap_or(true))
        .set("dvr_setting_id", setting_id.unwrap_or_default())
        .set("type", input.r#type.clone())
        .set("manual_start", start.map(app_time::to_second))
        .set("manual_end", end.map(app_time::to_second))
        .set("channel_id", channel_id)
        .set("source_channel_id", source_channel_id)
        .set("series_title", series_title.clone())
        // The model's `saving` hook keeps the legacy flag and the mode in step; PHP's reset
        // a picked "New Episodes Only" to "All Episodes" while `new_only` was off
        .set("series_mode", series_mode.clone())
        .set("new_only", series_mode == "new_flag")
        .set("sports_dedup_days", input.sports_dedup_days.map(|days| days as i16))
        .set(
            "enable_comskip",
            match input.enable_comskip.as_deref() {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
        )
        .set("keep_last", input.keep_last.map(|keep| keep as i16))
        .set("priority", input.priority as i16);
    for (field, seconds) in paddings {
        values = values.set(field, seconds.map(|seconds| seconds as i32));
    }
    // The `saving` hook: a series rule's normalized title and series key
    if is_series && let (Some(title), Some(setting)) = (series_title.as_deref(), setting_id) {
        let normalized = crate::xtream::normalize_series_title(title);
        values = values
            .set("normalized_title", (!normalized.is_empty()).then_some(normalized))
            .set("series_key", crate::dvr::scheduler::series_key(setting, title));
    }
    Ok(values)
}

pub(in crate::http::handlers::ui) fn clock_settings(settings: &GeneralSettings) -> crate::dvr::actions::Clock<'_> {
    crate::dvr::actions::Clock {
        now: app_time::instant(),
        timezone: settings.timezone(),
        settings,
    }
}

/// Create the rule (scheduled at once when enabled), then back to the list.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<RuleForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let values = saved(&user, input, None).await?.set("user_id", user.id);
    let settings = GeneralSettings::load().await?;
    crate::dvr::actions::create_rule(&clock_settings(&settings), values).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to("/dvr-recording-rules"))
}

/// Save the rule; re-enabling it schedules it at once (the `saving` hook).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RuleForm>,
) -> laravel::Result<Redirect> {
    let rule = find(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    let values = saved(&user, input, rule.source_channel_id).await?;
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule.id))
        .update_values(values.set("updated_at", wall_now(&settings.timezone())))
        .await?;
    schedule_if_enabled(&settings, &rule).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// The `saving` hook's scheduling: a rule switched on is scheduled at once.
pub(in crate::http::handlers::ui) async fn schedule_if_enabled(
    settings: &GeneralSettings,
    before: &DvrRecordingRule,
) -> laravel::Result<()> {
    if before.enabled {
        return Ok(());
    }
    let Some(rule) = DvrRecordingRule::query().find(before.id).await? else {
        return Ok(());
    };
    if rule.enabled {
        let clock = clock_settings(settings);
        crate::dvr::scheduler::Scheduler {
            now: clock.now,
            timezone: clock.timezone.clone(),
            settings,
        }
        .schedule_rule_immediately(&rule)
        .await;
    }
    Ok(())
}

/// The Enabled switch's save.
pub(in crate::http::handlers::ui) async fn save_enabled(rule: &DvrRecordingRule, enabled: bool) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule.id))
        .update_values(
            Values::new()
                .set("enabled", enabled)
                .set("updated_at", wall_now(&settings.timezone())),
        )
        .await?;
    schedule_if_enabled(&settings, rule).await
}

/// The setting's owner's channels (`ownerChannelsSubquery()`), when it has an owner.
pub(in crate::http::handlers::ui) async fn owner_channels(setting_id: i64) -> laravel::Result<Option<Vec<i64>>> {
    let Some(setting) = DvrSetting::query().find(setting_id).await? else {
        return Ok(None);
    };
    let Some(owner) = crate::dvr::scheduler::Scheduler::owner(&setting).await? else {
        return Ok(None);
    };
    let ids: Vec<i64> = crate::playlist::output::channels::related(&owner)
        .await?
        .select(["channels.id"])
        .pluck("channels.id")
        .await?;
    Ok(Some(ids))
}

#[laravel::query]
pub struct ChannelSearch {
    search: Option<String>,
    /// The picked setting, as a list of one (a search select sends every field as a list).
    dvr_setting_id: Option<Vec<String>>,
}

/// The Channel select's search: the setting's owner's channels by title or name, one per
/// label, with "From Original Source" first.
pub async fn channels(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    access(&user)?;
    let picked = query.dvr_setting_id.as_ref().and_then(|picked| picked.first());
    let Some(setting) = picked.and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(Json(Vec::new()));
    };
    let Some(setting) = DvrSetting::query()
        .filter(DvrSetting::id.eq(setting) & DvrSetting::user_id.eq(user.id))
        .first()
        .await?
    else {
        return Ok(Json(Vec::new()));
    };
    Ok(Json(
        channel_choices(&setting, query.search.as_deref().unwrap_or_default(), true).await?,
    ))
}

/// The setting's owner's channels whose title or name has the search, one per label, with
/// "From Original Source" first when `original` (the guest panel offers it only on edit).
pub(in crate::http::handlers::ui) async fn channel_choices(
    setting: &DvrSetting,
    search: &str,
    original: bool,
) -> laravel::Result<Vec<Choice>> {
    let Some(owner) = crate::dvr::scheduler::Scheduler::owner(setting).await? else {
        return Ok(Vec::new());
    };
    let search = search.trim().to_owned();
    let owned = crate::playlist::output::channels::related(&owner)
        .await?
        .select(["channels.id"]);
    let found: Vec<(i64, Option<String>, Option<String>)> = db::table("channels")
        .select(["id", "title", "name"])
        .filter(col("id").is_in(owned))
        .filter(col("title").contains(&search) | col("name").contains(&search))
        .order_by(col("title").asc())
        .limit(50)
        .get()
        .await?;
    let mut choices = Vec::new();
    let original_label = lang::get!("From Original Source");
    if original && (search.is_empty() || original_label.to_lowercase().contains(&search.to_lowercase())) {
        choices.push(Choice::new(ORIGINAL_SOURCE, &original_label));
    }
    let mut seen = std::collections::HashSet::new();
    for (id, title, name) in found {
        let label = title.filter(|title| !title.is_empty()).or(name).unwrap_or_default();
        if seen.insert(label.clone()) {
            choices.push(Choice::new(&id.to_string(), &label));
        }
    }
    Ok(choices)
}

#[laravel::query]
pub struct AiringsQuery {
    pub(in crate::http::handlers::ui) r#type: Option<String>,
    pub(in crate::http::handlers::ui) series_title: Option<String>,
    pub(in crate::http::handlers::ui) series_mode: Option<String>,
    dvr_setting_id: Option<String>,
    pub(in crate::http::handlers::ui) channel_id: Option<String>,
    pub(in crate::http::handlers::ui) sports_dedup_days: Option<String>,
}

/// A guide programme as the airings preview lists it. Its times are the editor's wall clock.
#[derive(db::FromRow)]
struct Airing {
    id: i64,
    epg_channel_id: String,
    title: String,
    subtitle: Option<String>,
    start_time: Timestamp,
    season: Option<i16>,
    episode: Option<i16>,
    is_new: bool,
    premiere: bool,
}

/// "Upcoming Airings": the series rule's matches over the next 14 days, each marked as
/// recorded or skipped by the scheduler's dry run (`resolveMatchedAirings()`).
pub async fn airings(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<AiringsQuery>,
) -> laravel::Result<Json<PreviewPanel>> {
    access(&user)?;
    let setting = match query.dvr_setting_id.as_deref().and_then(|id| id.parse::<i64>().ok()) {
        Some(id) => {
            DvrSetting::query()
                .filter(DvrSetting::id.eq(id) & DvrSetting::user_id.eq(user.id))
                .first()
                .await?
        }
        None => None,
    };
    Ok(Json(airings_preview(&query, setting, Some(user.id)).await?))
}

/// The airings preview for a rule's form values, over its DVR setting.
pub(in crate::http::handlers::ui) async fn airings_preview(
    query: &AiringsQuery,
    setting: Option<DvrSetting>,
    user_id: Option<i64>,
) -> laravel::Result<PreviewPanel> {
    let heading = lang::get!("Upcoming Airings");
    let empty = |notice: &str| PreviewPanel {
        heading: heading.clone(),
        notice: Some(lang::get!(notice)),
        ..PreviewPanel::default()
    };
    let title = query
        .series_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let (Some(title), Some(setting), Some("series")) = (title, setting, query.r#type.as_deref()) else {
        return Ok(empty(
            "Enter a series title and pick a DVR setting to see the upcoming airings.",
        ));
    };
    let series_mode = query
        .series_mode
        .clone()
        .filter(|mode| DVR_SERIES_MODES.iter().any(|(value, _)| value == mode))
        .unwrap_or_else(|| "unique_se".to_owned());
    let (channel_id, source_channel_id) = match query.channel_id.as_deref().filter(|id| !id.is_empty()) {
        Some(ORIGINAL_SOURCE) | None => (None, None),
        Some(id) => (id.parse::<i64>().ok(), None),
    };
    let rule = DvrRecordingRule {
        id: 0,
        user_id,
        dvr_setting_id: setting.id,
        playlist_auth_id: None,
        r#type: "series".into(),
        programme_id: None,
        series_title: Some(title.to_owned()),
        channel_id,
        epg_channel_id: None,
        source_channel_id,
        new_only: series_mode == "new_flag",
        priority: 50,
        start_early_seconds: None,
        end_late_seconds: None,
        keep_last: None,
        enabled: true,
        manual_start: None,
        manual_end: None,
        series_key: crate::dvr::scheduler::series_key(setting.id, title),
        normalized_title: None,
        series_mode,
        match_mode: "contains".into(),
        tmdb_id: None,
        enable_comskip: None,
        sports_dedup_days: query
            .sports_dedup_days
            .as_deref()
            .and_then(|days| days.trim().parse::<i16>().ok()),
        created_at: None,
        updated_at: None,
        __connection: Default::default(),
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let result = crate::dvr::scheduler::Scheduler {
        now: app_time::instant(),
        timezone: timezone.clone(),
        settings: &settings,
    }
    .match_series_rule_dry_run(&rule, 14 * 24 * 60)
    .await?;
    let matched: Vec<i64> = result.scheduled.iter().chain(&result.skipped).copied().collect();
    if matched.is_empty() {
        return Ok(empty("No upcoming airings found for this series in the next 14 days."));
    }
    let airings: Vec<Airing> = db::table("epg_programmes")
        .select([
            "id",
            "epg_channel_id",
            "title",
            "subtitle",
            "start_time",
            "season",
            "episode",
            "is_new",
            "premiere",
        ])
        .filter(col("id").is_in(matched.clone()))
        .order_by(col("start_time").asc())
        .get()
        .await?;
    let total = airings.len();
    let recording = result.scheduled.len();
    let items = airings
        .into_iter()
        .map(|airing| {
            // `format('D M j, g:ia')` in the app timezone
            let start = app_time::from_wall_clock(airing.start_time, &timezone)
                .to_zoned_datetime(timezone.clone())
                .strftime("%a %b %-d, %-I:%M%P")
                .to_string();
            let episode = match (airing.season, airing.episode) {
                (Some(season), Some(episode)) => format!(" S{season:02}E{episode:02}"),
                _ => String::new(),
            };
            let subtitle = airing
                .subtitle
                .filter(|subtitle| !subtitle.is_empty())
                .map(|subtitle| format!(" - {subtitle}"))
                .unwrap_or_default();
            let mut flags = Vec::new();
            if airing.is_new {
                flags.push(lang::get!("New"));
            }
            if airing.premiere {
                flags.push(lang::get!("Premiere"));
            }
            let flags = if flags.is_empty() {
                String::new()
            } else {
                format!(" ({})", flags.join(", "))
            };
            let status = if result.scheduled.contains(&airing.id) {
                lang::get!("Will Record")
            } else {
                lang::get!("Skipped")
            };
            format!(
                "[{status}] {start} · {}{episode}{subtitle}{flags} · {}",
                airing.title, airing.epg_channel_id
            )
        })
        .collect();
    Ok(PreviewPanel {
        cards: Vec::new(),
        heading,
        notice: None,
        badge: None,
        summary: Some(format!("{recording} / {total} {}", lang::get!("in next 14 days"))),
        lists: vec![PreviewList {
            title: lang::get!("Upcoming Airings"),
            count: Some(total),
            items,
            checked: false,
            more: None,
        }],
    })
}
