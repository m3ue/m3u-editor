//! An AED profile's create and edit form (`AedProfileResource::getForm()`): the Sports API
//! game matching, the patterns that read an event from a channel title, how the programme is
//! written, and Test Extraction over sample titles loaded from a group or channel.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::{InvalidInput, Sometimes};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{find, now, sports_enabled};
use crate::epg::aed::{AedProfile as Extraction, Extractor};
use crate::epg::aed_ai;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, PreviewList, PreviewPanel, Tone,
    fill_form, toast,
};
use crate::models::{AedProfile, User};
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// A profile's form page.
#[derive(Page)]
#[page("aed-profiles/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// The fields Test Extraction sends: the profile's, and the sample titles.
const TESTED: [&str; 20] = [
    "title_regex",
    "time_regex",
    "time_format",
    "source_timezone",
    "date_regex",
    "date_format",
    "team_delimiter",
    "output_timezone",
    "event_duration_minutes",
    "title_format",
    "description_format",
    "no_event_format",
    "pre_event_format",
    "post_event_format",
    "sports_matching",
    "sports_league_ids",
    "sports_title_format",
    "sports_event_duration_minutes",
    "category",
    "samples",
];

/// `timezone_identifiers_list()`.
fn timezones() -> Vec<(String, String)> {
    let mut names: Vec<String> = laravel::time::tz::db()
        .available()
        .map(|name| name.as_str().to_owned())
        .filter(|name| name.contains('/') || name == "UTC")
        .collect();
    names.sort();
    names.dedup();
    names.into_iter().map(|name| (name.clone(), name)).collect()
}

/// `SportsService::leagueOptions()`: the leagues the Sports API offers (ESPN's while it's off),
/// by sport, with the picked ones kept.
async fn league_options(selected: &[String]) -> laravel::Result<Vec<Choice>> {
    let settings = GeneralSettings::load().await?;
    let sports = crate::sports::Sports::new(&settings, laravel::now().timestamp(), settings.timezone());
    let mut choices: Vec<Choice> = if sports.is_enabled() {
        sports
            .leagues()
            .iter()
            .map(|league| {
                let id = crate::support::json::to_string(&league["id"]);
                let sport = league["sport_name"].as_str().unwrap_or_default();
                let name = league["name"].as_str().unwrap_or_default();
                Choice::new(&id, &format!("{sport}: {name}"))
            })
            .collect()
    } else {
        crate::sports::Sports::league_scope_options(true, false, &[])
            .into_iter()
            .flat_map(|(sport, leagues)| {
                leagues
                    .into_iter()
                    .map(move |(id, name)| Choice::new(&id, &format!("{sport}: {name}")))
            })
            .collect()
    };
    for (sport, leagues) in crate::sports::Sports::league_scope_options(true, true, selected) {
        for (id, name) in leagues {
            if selected.contains(&id) && !choices.iter().any(|choice| choice.value == id) {
                choices.push(Choice::new(&id, &format!("{sport}: {name}")));
            }
        }
    }
    Ok(choices)
}

/// A JSON list column's items as strings.
fn strings(value: Option<&Value>) -> Vec<String> {
    crate::playlist::output::items(value)
        .iter()
        .map(crate::support::json::to_string)
        .collect()
}

/// The user's live groups, for the sample loader.
async fn groups(user: &User) -> laravel::Result<Vec<(String, String)>> {
    #[derive(db::FromRow)]
    struct Named {
        id: i64,
        name: String,
    }
    let rows: Vec<Named> = db::table("groups")
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id) & col("type").eq("live"))
        .order_by(col("name").asc())
        .get()
        .await?;
    Ok(rows.into_iter().map(|row| (row.id.to_string(), row.name)).collect())
}

/// The form (`getForm()`).
async fn form(user: &User, profile: Option<&AedProfile>) -> laravel::Result<Form> {
    let selected = strings(profile.and_then(|profile| profile.sports_league_ids.as_ref()));
    let timezones = timezones();

    let mut sports_fields = Vec::new();
    if !sports_enabled().await? {
        sports_fields.push(
            Field::callout(
                "sports_off",
                Some("Sports API is turned off"),
                lang::get!("Enable it under Settings > Integrations > Sports API to use game matching."),
                Tone::Warning,
            )
            .column_span_full(),
        );
    }
    sports_fields.extend([
        Field::toggle("sports_matching", "Match real games").column_span_full(),
        Field::multi_select("sports_league_ids", "Leagues", league_options(&selected).await?)
            .placeholder("All leagues")
            .hint("Recommended")
            .help("Pick the leagues these channels carry. Channels then only match games in those leagues, which reduces incorrect matches and speeds up syncs and guide builds. Leave empty to check every league available from the Sports API.")
            .visible_when("sports_matching")
            .column_span_full(),
        Field::text("sports_title_format", "Game Title Format")
            .placeholder("{away} at {home}")
            .help("Variables: {home}, {away}, {league}, {venue}, {event}, {channel}, {date}, {time}. Leave empty for \"{away} at {home}\" (\"{home} vs {away}\" for soccer).")
            .visible_when("sports_matching"),
        Field::number("sports_event_duration_minutes", "Game Duration (minutes)", Some(15), Some(720))
            .placeholder("By sport")
            .help("Leave empty to use a typical length per sport (e.g. 165 for hockey, 210 for football).")
            .visible_when("sports_matching"),
    ]);

    // AI Regex (`ai_regex`): while the Copilot is on, the configured provider suggests the
    // profile's fields from the sample titles, filled into the form to review and test
    let ai_enabled = GeneralSettings::load().await?.bool("copilot_enabled", false);
    let mut load_actions = vec![
        FieldAction::new("load", "Load sample titles", "/aed-profiles/samples")
            .icon(Icon::Download)
            .sends(&["group_id", "channel_id"]),
    ];
    let mut ai_fields = Vec::new();
    if ai_enabled {
        load_actions.push(
            FieldAction::new("suggest", "Suggest with AI", "/aed-profiles/suggest")
                .icon(Icon::Sparkles)
                .sends(&["samples", "ai_language", "ai_custom_language"]),
        );
        ai_fields.extend([
            Field::select(
                "ai_language",
                "Output Language",
                aed_ai::LANGUAGES.map(|language| (language.to_owned(), language.to_owned())),
            )
            .help("Human-facing output formats generated by AI will use this language."),
            Field::text("ai_custom_language", "Custom Output Language")
                .placeholder("e.g. Danish")
                .visible_when_equals("ai_language", json!("Custom")),
        ]);
    }

    let sections = vec![
        FormSection::new(
            None,
            vec![
                Field::text("name", "Profile Name").placeholder("e.g. DAZN PPV"),
                Field::toggle("override", "Override")
                    .help("Only use this profile if no EPG channel is assigned.")
                    .help_when_all(
                        &[("override", json!(true))],
                        "Always use this profile, even if an EPG channel is assigned.",
                    ),
            ],
        )
        .columns(2),
        FormSection::new(Some("Sports API"), sports_fields)
            .description("Match channel titles to real games by team names, in any title format. Unmatched channels fall back to the regex extraction below.")
            .columns(2),
        FormSection::new(
            Some("Source Extraction"),
            vec![
                Field::text("title_regex", "Title Regex")
                    .placeholder("^(.*?)\\s*\\[DAZN\\]")
                    .help("Extracts the event title. Leave blank to use the full channel title."),
                Field::text("team_delimiter", "Team Delimiter (Optional)")
                    .placeholder("vs.")
                    .help("Split the extracted title into {team1} / {team2} using this delimiter."),
                Field::text("time_regex", "Time Regex")
                    .placeholder("\\((\\d{1,2}:\\d{2}\\s*[AP]M)\\s+ET\\)")
                    .help("Extracts the start time string. Capture group 1 recommended."),
                Field::text("time_format", "Time Format")
                    .placeholder("g:i A|H:i")
                    .help("PHP date format(s) to parse the extracted time. Separate multiple with |"),
                Field::text("date_regex", "Date Regex (Leave Blank if Entry Contains no Date)")
                    .placeholder("\\((\\d{2}\\.\\d{2})\\s")
                    .help("Extracts the start date. Leave blank if the title contains no date."),
                Field::text("date_format", "Date Format (Leave Blank if Entry Contains no Date)")
                    .placeholder("m.d")
                    .help("PHP date format(s) to parse the extracted date. Separate multiple with |"),
                Field::select("source_timezone", "Timezone of Source", timezones.clone()),
                Field::text("logo_url", "Logo URL (Optional)").asset_picker().placeholder("https://example.com/logo.png"),
            ],
        )
        .description("Define regex patterns to extract event data from the channel title. Capture group 1 is used when present; otherwise the full match.")
        .columns(2),
        FormSection::new(
            Some("Output Format"),
            vec![
                Field::select("output_timezone", "Output Timezone", timezones),
                Field::number("event_duration_minutes", "Event Duration (minutes)", Some(1), Some(1440))
                    .help("How long the generated EPG event lasts (default: 180 = 3 hours)."),
                Field::text("title_format", "Title Output Format")
                    .help("Available: {title}, {team1}, {team2}, {channel}, {date}, {time}"),
                Field::text("description_format", "Description Output Format")
                    .placeholder("{title} - {date} at {time}")
                    .help("Leave blank to use the title. Same variables as title format."),
                Field::text("pre_event_format", "Pre-Event Format")
                    .help("Padding slots before the event. Leave blank to disable. Available: {time_until}, {title}, {channel}, {date}, {time}"),
                Field::text("post_event_format", "Post-Event Format")
                    .help("Padding slots after the event ends. Leave blank to disable. Available: {title}, {channel}, {date}, {time}"),
                Field::text("no_event_format", "No Event Format (Optional)")
                    .help("Used when regex extraction fails entirely. {channel} = original channel title. Leave blank to skip generating any programme for channels with no detected event."),
                Field::text("category", "EPG Category (Optional)").placeholder("Sports"),
                Field::number("dummy_epg_days", "Dummy EPG Length (days)", Some(1), Some(14))
                    .placeholder("Use playlist default")
                    .help("How many days of EPG data to generate for channels using this profile. Leave blank to use the playlist's dummy EPG length.")
                    .column_span_full(),
            ],
        )
        .description("Define how the extracted data is formatted in the generated EPG programme.")
        .columns(2),
        FormSection::new(
            Some("Test Extraction"),
            vec![
                Field::select("group_id", "Filter by Group", groups(user).await?).placeholder("All groups"),
                Field::search_select(
                    "channel_id",
                    "Specific Channel",
                    "/aed-profiles/channels",
                    &["group_id"],
                    BTreeMap::new(),
                )
                .single()
                .placeholder("Search channels..."),
                Field::buttons_row("load_samples", load_actions)
                .column_span_full(),
                Field::textarea("samples", "Sample Titles")
                    .placeholder("Select a group or channel above, or paste titles here - one per line")
                    .column_span_full(),
                Field::preview("run_test", "Run Test", "/aed-profiles/test", &TESTED, "").column_span_full(),
            ]
            .into_iter()
            .chain(ai_fields)
            .collect(),
        )
        .description("Select a group or channel to load sample titles, then run the test to see extraction results inline.")
        .columns(2),
    ];

    let (url, method, submit) = match profile {
        Some(profile) => (format!("/aed-profiles/{}", profile.id), Method::Put, "Save changes"),
        None => ("/aed-profiles".to_owned(), Method::Post, "Create"),
    };
    let default_timezone = crate::config::editor()
        .timezone_override()
        .map_or_else(|| "UTC".to_owned(), str::to_owned);
    let mut values = values(profile, &default_timezone, selected);
    if ai_enabled {
        let locale = user
            .locale
            .clone()
            .filter(|locale| !locale.is_empty())
            .unwrap_or_else(|| laravel::config().app.locale.clone());
        values.insert("ai_language".to_owned(), json!(aed_ai::default_language(&locale)));
    }
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("profile", "AED Profile", sections)],
        values,
        submit_label: submit.to_owned(),
    }
    .rules_from::<ProfileForm>()
    .rules_from::<SuggestInput>())
}

/// The form's values: a new profile's defaults, else the record's.
fn values(profile: Option<&AedProfile>, default_timezone: &str, leagues: Vec<String>) -> BTreeMap<String, Value> {
    let Some(profile) = profile else {
        return BTreeMap::from([
            ("override".to_owned(), json!(true)),
            ("sports_matching".to_owned(), json!(false)),
            ("sports_league_ids".to_owned(), json!([])),
            ("source_timezone".to_owned(), json!("UTC")),
            ("output_timezone".to_owned(), json!(default_timezone)),
            ("event_duration_minutes".to_owned(), json!(180)),
            ("title_format".to_owned(), json!("{title}")),
            ("pre_event_format".to_owned(), json!("Live in {time_until}: {title}")),
            ("post_event_format".to_owned(), json!("Signing Off")),
            ("no_event_format".to_owned(), json!("{channel}")),
        ]);
    };
    BTreeMap::from([
        ("name".to_owned(), json!(profile.name)),
        ("override".to_owned(), json!(profile.r#override)),
        ("sports_matching".to_owned(), json!(profile.sports_matching)),
        ("sports_league_ids".to_owned(), json!(leagues)),
        ("sports_title_format".to_owned(), json!(profile.sports_title_format)),
        (
            "sports_event_duration_minutes".to_owned(),
            json!(profile.sports_event_duration_minutes),
        ),
        ("title_regex".to_owned(), json!(profile.title_regex)),
        ("team_delimiter".to_owned(), json!(profile.team_delimiter)),
        ("time_regex".to_owned(), json!(profile.time_regex)),
        ("time_format".to_owned(), json!(profile.time_format)),
        ("date_regex".to_owned(), json!(profile.date_regex)),
        ("date_format".to_owned(), json!(profile.date_format)),
        ("source_timezone".to_owned(), json!(profile.source_timezone)),
        ("logo_url".to_owned(), json!(profile.logo_url)),
        ("output_timezone".to_owned(), json!(profile.output_timezone)),
        (
            "event_duration_minutes".to_owned(),
            json!(profile.event_duration_minutes),
        ),
        ("title_format".to_owned(), json!(profile.title_format)),
        ("description_format".to_owned(), json!(profile.description_format)),
        ("pre_event_format".to_owned(), json!(profile.pre_event_format)),
        ("post_event_format".to_owned(), json!(profile.post_event_format)),
        ("no_event_format".to_owned(), json!(profile.no_event_format)),
        ("category".to_owned(), json!(profile.category)),
        ("dummy_epg_days".to_owned(), json!(profile.dummy_epg_days)),
    ])
}

/// The create page.
pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    Ok(Edit {
        title: lang::get!("New AED profile"),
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
    let profile = find(&user, id).await?;
    Ok(Edit {
        title: profile.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/aed-profiles/{}", profile.id)).confirm(
                "Delete AED Profile",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&profile)).await?,
    }
    .render())
}

/// The form.
#[laravel::input]
#[validate(anyone)]
pub struct ProfileForm {
    #[validate(required, max_length(255), label = "Profile Name")]
    name: String,
    #[serde(rename = "override")]
    overrides: Sometimes<bool>,
    sports_matching: Sometimes<bool>,
    sports_league_ids: Sometimes<Vec<String>>,
    #[validate(max_length(255), label = "Game Title Format")]
    sports_title_format: Sometimes<Option<String>>,
    #[validate(min_value(15), max_value(720), label = "Game Duration (minutes)")]
    sports_event_duration_minutes: Sometimes<Option<i64>>,
    #[validate(max_length(500), label = "Title Regex")]
    title_regex: Option<String>,
    #[validate(max_length(20), label = "Team Delimiter (Optional)")]
    team_delimiter: Option<String>,
    #[validate(max_length(500), label = "Time Regex")]
    time_regex: Option<String>,
    #[validate(max_length(100), label = "Time Format")]
    time_format: Option<String>,
    #[validate(max_length(500), label = "Date Regex (Leave Blank if Entry Contains no Date)")]
    date_regex: Option<String>,
    #[validate(max_length(100), label = "Date Format (Leave Blank if Entry Contains no Date)")]
    date_format: Option<String>,
    // Required when sent; a request without it gets UTC
    #[validate(required, label = "Timezone of Source")]
    source_timezone: Sometimes<Option<String>>,
    #[validate(max_length(500), url, label = "Logo URL (Optional)")]
    logo_url: Option<String>,
    #[validate(required, label = "Output Timezone")]
    output_timezone: Sometimes<Option<String>>,
    #[validate(min_value(1), max_value(1440), label = "Event Duration (minutes)")]
    event_duration_minutes: Option<i64>,
    #[validate(max_length(500), label = "Title Output Format")]
    title_format: Option<String>,
    #[validate(max_length(500), label = "Description Output Format")]
    description_format: Option<String>,
    #[validate(max_length(500), label = "Pre-Event Format")]
    pre_event_format: Option<String>,
    #[validate(max_length(500), label = "Post-Event Format")]
    post_event_format: Option<String>,
    #[validate(max_length(500), label = "No Event Format (Optional)")]
    no_event_format: Option<String>,
    #[validate(max_length(100), label = "EPG Category (Optional)")]
    category: Option<String>,
    #[validate(min_value(1), max_value(14), label = "Dummy EPG Length (days)")]
    dummy_epg_days: Option<i64>,
}

/// A blank text as null (Filament's dehydrated empty string).
fn filled(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

/// The columns the form saves, once the timezones are known ones.
fn saved(input: ProfileForm) -> laravel::Result<Values> {
    let mut errors = InvalidInput::new();
    let known = |zone: &Option<String>| {
        zone.as_deref()
            .is_none_or(|zone| laravel::time::tz::TimeZone::get(zone).is_ok())
    };
    if !known(&input.source_timezone.present().cloned().flatten()) {
        errors.add(
            "source_timezone",
            lang::get!(
                "The selected :attribute is invalid.",
                attribute = lang::get!("Timezone of Source")
            ),
        );
    }
    if !known(&input.output_timezone.present().cloned().flatten()) {
        errors.add(
            "output_timezone",
            lang::get!(
                "The selected :attribute is invalid.",
                attribute = lang::get!("Output Timezone")
            ),
        );
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    let mut values = Values::new()
        .set("name", input.name.trim().to_owned())
        .set("title_regex", filled(input.title_regex))
        .set("team_delimiter", filled(input.team_delimiter))
        .set("time_regex", filled(input.time_regex))
        .set("time_format", filled(input.time_format))
        .set("date_regex", filled(input.date_regex))
        .set("date_format", filled(input.date_format))
        .set(
            "source_timezone",
            filled(input.source_timezone.present().cloned().flatten()).unwrap_or_else(|| "UTC".to_owned()),
        )
        .set("logo_url", filled(input.logo_url))
        .set(
            "output_timezone",
            filled(input.output_timezone.present().cloned().flatten()).unwrap_or_else(|| "UTC".to_owned()),
        )
        .set(
            "event_duration_minutes",
            input.event_duration_minutes.unwrap_or(180) as i16,
        )
        .set(
            "title_format",
            filled(input.title_format).unwrap_or_else(|| "{title}".to_owned()),
        )
        .set("description_format", filled(input.description_format))
        .set("pre_event_format", filled(input.pre_event_format))
        .set("post_event_format", filled(input.post_event_format))
        .set("no_event_format", filled(input.no_event_format))
        .set("category", filled(input.category))
        .set("dummy_epg_days", input.dummy_epg_days.map(|days| days as i16));
    if let Sometimes::Present(on) = input.overrides {
        values = values.set("override", on);
    }
    if let Sometimes::Present(on) = input.sports_matching {
        values = values.set("sports_matching", on);
    }
    if let Sometimes::Present(leagues) = input.sports_league_ids {
        values = values.set("sports_league_ids", (!leagues.is_empty()).then(|| json!(leagues)));
    }
    if let Sometimes::Present(format) = input.sports_title_format {
        values = values.set("sports_title_format", filled(format));
    }
    if let Sometimes::Present(minutes) = input.sports_event_duration_minutes {
        values = values.set("sports_event_duration_minutes", minutes.map(|minutes| minutes as i16));
    }
    Ok(values)
}

/// Create the profile, then on to its edit page.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ProfileForm>,
) -> laravel::Result<Redirect> {
    let now = now().await?;
    let values = saved(input)?
        .set("user_id", user.id)
        .set("created_at", now)
        .set("updated_at", now);
    let id: i64 = db::table("aed_profiles").insert_get_id(values, "id").await?;
    toast(
        "success",
        "AED Profile created",
        Some(&lang::get!(
            "Assign this profile to channels or groups to enable smart EPG extraction."
        )),
    )?;
    Ok(Redirect::to(format!("/aed-profiles/{id}/edit")))
}

/// Save the profile.
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ProfileForm>,
) -> laravel::Result<Redirect> {
    let profile = find(&user, id).await?;
    let values = saved(input)?.set("updated_at", now().await?);
    AedProfile::query()
        .filter(AedProfile::id.eq(profile.id))
        .update_values(values)
        .await?;
    crate::playlist::output::epg::clear_cache_for_aed_profile(profile.id).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// `$record->replicate()`: every column but the key, owner and timestamps.
pub(super) fn replica(profile: &AedProfile) -> Values {
    Values::new()
        .set("name", profile.name.clone())
        .set("title_regex", profile.title_regex.clone())
        .set("time_regex", profile.time_regex.clone())
        .set("time_format", profile.time_format.clone())
        .set("source_timezone", profile.source_timezone.clone())
        .set("date_regex", profile.date_regex.clone())
        .set("date_format", profile.date_format.clone())
        .set("team_delimiter", profile.team_delimiter.clone())
        .set("logo_url", profile.logo_url.clone())
        .set("event_duration_minutes", profile.event_duration_minutes)
        .set("output_timezone", profile.output_timezone.clone())
        .set("title_format", profile.title_format.clone())
        .set("description_format", profile.description_format.clone())
        .set("no_event_format", profile.no_event_format.clone())
        .set("pre_event_format", profile.pre_event_format.clone())
        .set("post_event_format", profile.post_event_format.clone())
        .set("category", profile.category.clone())
        .set("override", profile.r#override)
        .set("dummy_epg_days", profile.dummy_epg_days)
        .set("sports_matching", profile.sports_matching)
        .set("sports_league_ids", profile.sports_league_ids.clone())
        .set("sports_title_format", profile.sports_title_format.clone())
        .set("sports_event_duration_minutes", profile.sports_event_duration_minutes)
}

#[laravel::query]
pub struct ChannelSearch {
    search: Option<String>,
    /// The picked group, as a list of one (a search select sends every field as a list).
    group_id: Option<Vec<String>>,
}

/// The Specific Channel select's search: the user's channels by title, name or stream ID, in
/// the picked group, labeled "{title} [{playlist}]".
pub async fn channels(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    #[derive(db::FromRow)]
    struct Found {
        id: i64,
        title: Option<String>,
        title_custom: Option<String>,
        playlist: Option<String>,
    }
    let Some(term) = query.search.as_deref().map(str::trim).filter(|term| !term.is_empty()) else {
        return Ok(Json(Vec::new()));
    };
    let mut builder = db::table("channels")
        .left_join("playlists", col("playlists.id").eq(col("channels.playlist_id")))
        .select(["channels.id", "channels.title", "channels.title_custom"])
        .add_select([col("playlists.name").alias("playlist")])
        .filter(col("channels.user_id").eq(user.id))
        .filter(db::any(
            [
                "channels.title",
                "channels.title_custom",
                "channels.name",
                "channels.name_custom",
                "channels.stream_id",
                "channels.stream_id_custom",
            ]
            .map(|column| col(column).contains(term)),
        ));
    let picked = query.group_id.as_ref().and_then(|picked| picked.first());
    if let Some(group) = picked.and_then(|id| id.parse::<i64>().ok()) {
        builder = builder.filter(col("channels.group_id").eq(group));
    }
    let found: Vec<Found> = builder.limit(50).get().await?;
    Ok(Json(
        found
            .into_iter()
            .map(|channel| {
                let title = channel.title_custom.filter(|title| !title.is_empty()).or(channel.title);
                Choice::new(
                    &channel.id.to_string(),
                    &format!(
                        "{} [{}]",
                        title.unwrap_or_default(),
                        channel.playlist.unwrap_or_else(|| "Unknown".to_owned())
                    ),
                )
            })
            .collect(),
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct SampleSource {
    group_id: Option<Value>,
    channel_id: Option<Value>,
}

/// What "Suggest with AI" sends.
#[laravel::input]
#[validate(anyone)]
pub struct SuggestInput {
    samples: Option<String>,
    // Required when sent; a request without it gets the user's language
    #[validate(required, label = "Output Language")]
    ai_language: Sometimes<Option<String>>,
    ai_custom_language: Option<String>,
}

/// "Suggest with AI" (`ai_regex`'s Generate Regex): the configured provider's suggestion for
/// the sample titles, filled into the profile's fields.
pub async fn suggest(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<SuggestInput>,
) -> laravel::Result<Redirect> {
    let settings = GeneralSettings::load().await?;
    laravel::abort_if(!settings.bool("copilot_enabled", false), 403)?;
    let titles: Vec<String> = input
        .samples
        .as_deref()
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .collect();
    if titles.is_empty() {
        toast(
            "warning",
            "No titles to analyse",
            Some("Select a group or channel, or paste titles into the box above."),
        )?;
        return Ok(Redirect::back());
    }
    let Some(provider) = crate::ai::Provider::configured(&settings) else {
        toast(
            "warning",
            "Choose an AI provider under Settings > AI Copilot first",
            None,
        )?;
        return Ok(Redirect::back());
    };
    let locale = user
        .locale
        .clone()
        .filter(|locale| !locale.is_empty())
        .unwrap_or_else(|| laravel::config().app.locale.clone());
    let language = match input.ai_language.present().cloned().flatten().as_deref() {
        Some("Custom") => filled(input.ai_custom_language),
        language => filled(language.map(str::to_owned)),
    }
    .unwrap_or_else(|| aed_ai::default_language(&locale).to_owned());

    let answer = provider
        .prompt(
            &aed_ai::system_prompt(&language),
            &aed_ai::user_prompt(&titles, &language),
        )
        .await;
    let suggested = match answer {
        Ok(text) => aed_ai::parse(&text).ok_or_else(|| {
            format!(
                "AI returned invalid JSON: {}",
                text.chars().take(300).collect::<String>()
            )
        }),
        Err(error) => Err(error.to_string()),
    };
    let mut fields = match suggested {
        Ok(fields) => fields,
        Err(message) => {
            toast("error", "AI generation failed", Some(&message))?;
            return Ok(Redirect::back());
        }
    };
    // The form's number field: `(int)` as the action applied it
    let minutes = match &fields["event_duration_minutes"] {
        Value::Number(number) => number.as_f64().unwrap_or(180.0) as i64,
        Value::String(text) => text.trim().parse::<f64>().map_or(0, |minutes| minutes as i64),
        _ => 0,
    };
    fields.insert("event_duration_minutes".to_owned(), json!(minutes));
    fill_form(fields.into_iter().collect())?;
    toast(
        "success",
        "Suggestions applied",
        Some("Review the suggested fields and run the test before saving."),
    )?;
    Ok(Redirect::back())
}

/// An id sent as a number or a string.
fn id_of(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        Some(Value::Array(items)) => id_of(items.first()),
        _ => None,
    }
}

/// "Load sample titles": the picked channel's title, else up to 100 of the group's distinct
/// titles, into Sample Titles.
pub async fn samples(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<SampleSource>,
) -> laravel::Result<Redirect> {
    let titles: Vec<String> = if let Some(channel) = id_of(input.channel_id.as_ref()) {
        let found: Option<(Option<String>, Option<String>)> = db::table("channels")
            .select(["title", "name"])
            .filter(col("id").eq(channel) & col("user_id").eq(user.id))
            .first()
            .await?;
        found.and_then(|(title, name)| title.or(name)).into_iter().collect()
    } else if let Some(group) = id_of(input.group_id.as_ref()) {
        let titles: Vec<Option<String>> = db::table("channels")
            .filter(col("user_id").eq(user.id) & col("group_id").eq(group))
            .limit(100)
            .pluck("title")
            .await?;
        let mut unique: Vec<String> = Vec::new();
        for title in titles.into_iter().flatten().filter(|title| !title.is_empty()) {
            if !unique.contains(&title) {
                unique.push(title);
            }
        }
        unique
    } else {
        toast("warning", "Select a group or channel first", None)?;
        return Ok(Redirect::back());
    };
    fill_form(BTreeMap::from([("samples".to_owned(), json!(titles.join("\n")))]))?;
    Ok(Redirect::back())
}

/// Test Extraction's fields, as the preview sends them.
#[laravel::query]
pub struct TestQuery {
    title_regex: Option<String>,
    time_regex: Option<String>,
    time_format: Option<String>,
    source_timezone: Option<String>,
    date_regex: Option<String>,
    date_format: Option<String>,
    team_delimiter: Option<String>,
    output_timezone: Option<String>,
    event_duration_minutes: Option<String>,
    title_format: Option<String>,
    description_format: Option<String>,
    no_event_format: Option<String>,
    pre_event_format: Option<String>,
    post_event_format: Option<String>,
    sports_matching: Option<String>,
    sports_league_ids: Option<String>,
    sports_title_format: Option<String>,
    sports_event_duration_minutes: Option<String>,
    category: Option<String>,
    samples: Option<String>,
}

/// "Run Test": each sample title's game match or extraction (`run_test`).
pub async fn test(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TestQuery>,
    request: Request,
) -> laravel::Result<Json<PreviewPanel>> {
    let heading = lang::get!("Test Extraction");
    let titles: Vec<String> = query
        .samples
        .as_deref()
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .collect();
    if titles.is_empty() {
        return Ok(Json(PreviewPanel {
            heading,
            notice: Some(lang::get!(
                "Select a group or channel, or paste titles into the box above."
            )),
            ..PreviewPanel::default()
        }));
    }
    let text = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    let number = |value: &Option<String>| value.as_deref().and_then(|text| text.trim().parse::<i16>().ok());
    let profile = Extraction {
        id: 0,
        user_id: user.id,
        title_regex: text(&query.title_regex),
        time_regex: text(&query.time_regex),
        time_format: text(&query.time_format),
        source_timezone: text(&query.source_timezone).unwrap_or_else(|| "UTC".to_owned()),
        date_regex: text(&query.date_regex),
        date_format: text(&query.date_format),
        team_delimiter: text(&query.team_delimiter),
        logo_url: None,
        event_duration_minutes: number(&query.event_duration_minutes).unwrap_or(180),
        output_timezone: text(&query.output_timezone).unwrap_or_else(|| "UTC".to_owned()),
        title_format: text(&query.title_format).unwrap_or_else(|| "{title}".to_owned()),
        description_format: text(&query.description_format),
        no_event_format: Some(text(&query.no_event_format).unwrap_or_else(|| "{channel}".to_owned())),
        pre_event_format: text(&query.pre_event_format),
        post_event_format: text(&query.post_event_format),
        category: text(&query.category),
        r#override: true,
        dummy_epg_days: None,
        sports_matching: matches!(query.sports_matching.as_deref(), Some("true" | "1")),
        sports_league_ids: text(&query.sports_league_ids)
            .map(|ids| json!(ids.split(',').filter(|id| !id.is_empty()).collect::<Vec<_>>())),
        sports_event_duration_minutes: number(&query.sports_event_duration_minutes),
        sports_title_format: text(&query.sports_title_format),
    };

    let settings = GeneralSettings::load().await?;
    let now = laravel::now().timestamp();
    let timezone = settings.timezone();
    let sports = crate::sports::aed::SportsAed::new(
        &settings,
        now,
        timezone,
        crate::playlist::output::m3u::Environment::new(crate::http::base_url::root_url(&request), settings.clone()),
    );
    let applies = profile.sports_matching && sports.applies();
    let extractor = Extractor::new(now);
    let mut items = Vec::with_capacity(titles.len());
    let mut matched = 0;
    for title in &titles {
        let game = if applies {
            sports
                .event(&profile, title, extractor.start_time(&profile, title).as_ref(), 1)
                .await?
        } else {
            None
        };
        let is_game = game.is_some();
        let result = game.or_else(|| extractor.extract(&profile, title));
        let status = match (&result, is_game) {
            (Some(_), true) => lang::get!("Game match"),
            (Some(_), false) => lang::get!("Match"),
            (None, _) => lang::get!("No match"),
        };
        if result.is_some() {
            matched += 1;
        }
        let detail = result.map(|event| {
            let time = match (&event.start, &event.end) {
                (Some(start), Some(end)) => format!(
                    " ({} - {})",
                    crate::support::php_date_format::format(start, "M j g:i A T"),
                    crate::support::php_date_format::format(end, "g:i A")
                ),
                _ => String::new(),
            };
            format!("{}{time}", event.title)
        });
        items.push(match detail {
            Some(detail) => format!("[{status}] {title} => {detail}"),
            None => format!("[{status}] {title}"),
        });
    }
    let total = titles.len();
    Ok(Json(PreviewPanel {
        cards: Vec::new(),
        heading,
        notice: None,
        badge: None,
        summary: Some(format!("{matched} of {total} titles matched")),
        lists: vec![PreviewList {
            title: lang::get!("Results"),
            count: Some(total),
            items,
            checked: false,
            more: None,
        }],
    }))
}
