//! AIOStreams Profiles (`AioStreamsMatchProfileResource`, in the Media Servers cluster at
//! `/media-server-integrations/aiostreams-profiles`): the rules the auto-matcher ranks and
//! filters a title's streams by, listed with a summary, and their create and edit form.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, Tone, Variant, toast,
};
use crate::media::aiostreams_candidates::Item;
use crate::models::{Channel, Episode, Series, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

const PATH: &str = "/media-server-integrations/aiostreams-profiles";
const TABLE: &str = "aio_streams_match_profiles";

pub(super) fn routes(route: &mut Router) {
    route.get(PATH, index);
    route.post(PATH, store);
    route.delete(PATH, destroy_selected);
    route.get(&format!("{PATH}/create"), create);
    route.get(&format!("{PATH}/{{record}}/edit"), edit);
    route.put(&format!("{PATH}/{{record}}"), update);
    route.delete(&format!("{PATH}/{{record}}"), destroy);
    route.get(&format!("{PATH}/test-titles"), test_titles);
    route.post(&format!("{PATH}/test"), test);
}

/// `resolutionOptions()`.
const RESOLUTIONS: [(&str, &str); 5] = [
    ("2160", "4K (2160p)"),
    ("1440", "1440p"),
    ("1080", "1080p"),
    ("720", "720p"),
    ("480", "SD (480p)"),
];

/// `languageOptions()`: `AioStreamsQualityParser::languageCodes()` with their names (the panel
/// named them through intl in the app locale; these are the English names, translated as
/// strings).
const LANGUAGES: [(&str, &str); 26] = [
    ("original", "Original audio (no language tag)"),
    ("multi", "Multi-audio (MULTi / DUAL)"),
    ("en", "English"),
    ("fr", "French"),
    ("de", "German"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("ru", "Russian"),
    ("uk", "Ukrainian"),
    ("pl", "Polish"),
    ("nl", "Dutch"),
    ("sv", "Swedish"),
    ("da", "Danish"),
    ("no", "Norwegian"),
    ("fi", "Finnish"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh", "Chinese"),
    ("hi", "Hindi"),
    ("ar", "Arabic"),
    ("tr", "Turkish"),
    ("he", "Hebrew"),
    ("cs", "Czech"),
    ("hu", "Hungarian"),
    ("el", "Greek"),
];

/// `sourceOptions()`.
const SOURCES: [(&str, &str); 10] = [
    ("remux", "Remux"),
    ("bluray", "BluRay"),
    ("web-dl", "WEB-DL"),
    ("webrip", "WEBRip"),
    ("hdtv", "HDTV"),
    ("dvd", "DVD"),
    ("screener", "Screener"),
    ("telecine", "Telecine"),
    ("telesync", "Telesync (TS)"),
    ("cam", "CAM"),
];

const CODECS: [(&str, &str); 3] = [("av1", "AV1"), ("hevc", "HEVC (H.265)"), ("avc", "AVC (H.264)")];

/// The rule keys the form edits; the column's other keys are kept.
const LIST_RULES: [&str; 6] = [
    "resolutions",
    "languages",
    "excluded_sources",
    "avoid_codecs",
    "excluded_keywords",
    "preferred_keywords",
];
const FLAG_RULES: [&str; 7] = [
    "only_listed_resolutions",
    "require_language",
    "avoid_hdr",
    "avoid_dv",
    "avoid_lossless_audio",
    "prefer_smaller",
    "prefer_cached",
];

/// `canAccess()`.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_integrations"), 403)
}

#[derive(db::FromRow, Clone, Debug)]
struct ProfileRow {
    id: i64,
    name: String,
    description: Option<String>,
    rules: Option<Value>,
    updated_at: Option<laravel::time::civil::DateTime>,
}

const COLUMNS: [&str; 5] = ["id", "name", "description", "rules", "updated_at"];

async fn find(user: &User, id: i64) -> laravel::Result<ProfileRow> {
    access(user)?;
    db::table(TABLE)
        .select(COLUMNS)
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .first::<ProfileRow>()
        .await?
        .or_abort(404)
}

fn label_of(options: &[(&str, &str)], value: &Value) -> String {
    let value = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    options
        .iter()
        .find(|(key, _)| *key == value)
        .map_or(value, |(_, label)| lang::get(label))
}

fn strings(rules: &Value, key: &str) -> Vec<Value> {
    rules.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `summarize()`: the resolutions, languages and excluded keywords, or "Default ranking".
fn summarize(rules: &Value) -> String {
    let mut parts = Vec::new();
    let resolutions: Vec<String> = strings(rules, "resolutions")
        .iter()
        .map(|value| label_of(&RESOLUTIONS, value))
        .collect();
    if !resolutions.is_empty() {
        parts.push(resolutions.join(" > "));
    }
    let languages: Vec<String> = strings(rules, "languages")
        .iter()
        .map(|value| label_of(&LANGUAGES, value))
        .collect();
    if !languages.is_empty() {
        parts.push(languages.join(" > "));
    }
    let keywords: Vec<String> = strings(rules, "excluded_keywords")
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    if !keywords.is_empty() {
        parts.push(lang::trans(
            "Excludes: :keywords",
            &[("keywords", &keywords.join(", "))],
        ));
    }
    if parts.is_empty() {
        lang::get("Default ranking")
    } else {
        parts.join(" · ")
    }
}

#[derive(Page)]
#[page("aiostreams-profiles/Index")]
pub struct Index {
    table: Table,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<resource::TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let mut builder = db::table(TABLE).select(COLUMNS).filter(col("user_id").eq(user.id));
    if let Some(search) = query.search() {
        builder = builder.filter(col("name").contains(search));
    }
    let sort = query.sort.clone().filter(|sort| sort == "name" || sort == "updated_at");
    let descending = matches!(query.direction, Some(resource::Direction::Desc));
    builder = match sort.as_deref() {
        Some(column) if descending => builder.order_by(col(column).desc()),
        Some(column) => builder.order_by(col(column).asc()),
        None => builder.order_by(col("id").asc()),
    };
    let profiles: Vec<ProfileRow> = builder.get().await?;
    let now = laravel::now().timestamp();
    let rows = profiles
        .iter()
        .map(|profile| {
            let rules = profile.rules.clone().unwrap_or(Value::Null);
            let updated = profile
                .updated_at
                .and_then(|at| at.to_zoned_datetime(laravel::time::tz::TimeZone::UTC).ok())
                .map(|at| {
                    since(
                        at.timestamp(),
                        crate::support::app_time::wall_clock(now, &timezone),
                        &timezone,
                    )
                });
            let mut row = Row::new(profile.id.to_string())
                .cell("name", profile.name.clone())
                .cell("summary", summarize(&rules))
                .cell("updated_at", updated);
            if let Some(description) = profile
                .description
                .clone()
                .filter(|description| !description.is_empty())
            {
                row = row.description("name", description);
            }
            row
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("summary", "Rules"),
            Column::text("updated_at", "Updated").sortable().toggleable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort: sort.map(|column| resource::Sort {
            column,
            direction: if descending {
                resource::Direction::Desc
            } else {
                resource::Direction::Asc
            },
        }),
        pagination: resource::Pagination {
            page: 1,
            per_page: profiles.len().max(1),
            total: profiles.len(),
            last_page: 1,
        },
        header_actions: vec![
            Action::visit("create", "New AIOStreams Profile", format!("{PATH}/create"))
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::visit("edit", "Edit", format!("{PATH}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
            Action::delete("delete", "Delete", format!("{PATH}/{{key}}"))
                .icon(Icon::Trash2)
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", PATH).confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::get("No AIOStreams profiles"),
    }
    .offer_every_row_action();
    Ok(Index { table }.render())
}

#[derive(Page)]
#[page("aiostreams-profiles/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

fn choices(options: &[(&str, &str)]) -> Vec<Choice> {
    options
        .iter()
        .map(|(value, label)| Choice::new(value, &lang::get(label)))
        .collect()
}

fn checkbox_options(options: &[(&str, &str)]) -> Vec<(String, String, Option<String>)> {
    options
        .iter()
        .map(|(value, label)| ((*value).to_owned(), lang::get(label), None))
        .collect()
}

/// The form (`form()`).
fn form(profile: Option<&ProfileRow>) -> Form {
    let mut sections = vec![
        FormSection::new(
            Some("Profile"),
            vec![
                Field::text("name", "Name")
                    .placeholder("e.g. 4K English, fall back to 1080p")
                    ,
                Field::text("description", "Description"),
            ],
        )
        .columns(2),
        FormSection::new(
            Some("Resolution"),
            vec![
                Field::multi_select("resolutions", "Resolutions", choices(&RESOLUTIONS))
                    .reorderable()
                    .column_span_full(),
                Field::toggle("only_listed_resolutions", "Only allow these resolutions")
                    .help("Skip streams in any other (or an unknown) resolution, instead of just ranking them lower.")
                    .column_span_full(),
            ],
        )
        .description("Preferred resolutions, best first. Drag to reorder. Leave empty to prefer the highest resolution available."),
        FormSection::new(
            Some("Audio language"),
            vec![
                Field::multi_select("languages", "Languages", choices(&LANGUAGES))
                    .reorderable()
                    .column_span_full(),
                Field::toggle("require_language", "Only allow these languages")
                    .help("Skip streams whose audio language is not in the list, e.g. foreign-language dubs and voice-overs.")
                    .column_span_full(),
            ],
        )
        .description("Preferred audio languages, best first. Drag to reorder. Most releases do not tag their audio language and are in the original language of the title, so add \"Original audio\" to rank those too."),
        FormSection::new(
            Some("Quality"),
            vec![
                Field::checkboxes("excluded_sources", "Exclude sources", checkbox_options(&SOURCES)).column_span_full(),
                Field::toggle("avoid_hdr", "Exclude HDR"),
                Field::toggle("avoid_dv", "Exclude Dolby Vision"),
                Field::toggle("avoid_lossless_audio", "Exclude lossless audio (TrueHD, DTS)").column_span_full(),
                Field::checkboxes("avoid_codecs", "Exclude video codecs", checkbox_options(&CODECS)).column_span_full(),
                Field::select(
                    "max_audio_channels",
                    "Maximum audio channels",
                    [("2", "2.0"), ("5.1", "5.1"), ("7.1", "7.1")]
                        .map(|(value, label)| (value.to_owned(), label.to_owned())),
                )
                .placeholder("Any")
                .column_span_full(),
            ],
        )
        .columns(2),
        FormSection::new(
            Some("Keywords and size"),
            vec![
                Field::tags("excluded_keywords", "Exclude keywords", &[])
                    .placeholder("e.g. CAM, Dubbed")
                    .help("Skip any stream that mentions one of these.")
                    .column_span_full(),
                Field::tags("preferred_keywords", "Preferred keywords", &[])
                    .placeholder("e.g. REMUX, Atmos")
                    .help("Rank streams that mention more of these higher, after language and resolution.")
                    .column_span_full(),
                Field::number("min_size_gb", "Minimum size (GB)", Some(0), None).step(0.01),
                Field::number("max_size_gb", "Maximum size (GB)", Some(0), None).step(0.01),
                Field::toggle("prefer_smaller", "Prefer smaller files")
                    .help("Break ties with the smallest file instead of the largest.")
                    .column_span_full(),
            ],
        )
        .description("Keywords match the stream name, description and release filename, ignoring case.")
        .columns(2),
        FormSection::new(
            Some("Selection"),
            vec![
                Field::toggle("prefer_cached", "Prefer cached streams")
                    .on()
                    .help("Rank streams your debrid service already has cached first."),
                Field::number("max_candidates", "Streams to keep", Some(1), Some(20))
                    .help("How many streams to store (the first plays, the rest are failovers). Leave empty to use the global setting."),
                Field::buttons(
                    "when_no_match",
                    "When no stream matches",
                    vec![
                        Choice::new("best_available", &lang::get("Use the best available stream")),
                        Choice::new("leave_unresolved", &lang::get("Leave unresolved")),
                    ],
                )
                .default("best_available")
                .help("\"Leave unresolved\" keeps the title unplayable until a matching release appears (it is retried hourly).")
                .column_span_full(),
            ],
        )
        .columns(2),
    ];
    // "Test profile" (`testProfileAction()`): the rules as they stand, unsaved edits included,
    // tried on one of the user's AIOStreams titles
    if profile.is_some() {
        sections.push(
            FormSection::new(
                Some("Test profile"),
                vec![
                    Field::search_select("test_item", "Title", format!("{PATH}/test-titles"), &[], BTreeMap::new())
                        .single()
                        .help("Movies and episodes added to your library from AIOStreams."),
                    Field::preview(
                        "test",
                        "Test profile",
                        format!("{PATH}/test"),
                        &[
                            "test_item",
                            "name",
                            "resolutions",
                            "languages",
                            "excluded_sources",
                            "avoid_codecs",
                            "excluded_keywords",
                            "preferred_keywords",
                            "only_listed_resolutions",
                            "require_language",
                            "avoid_hdr",
                            "avoid_dv",
                            "avoid_lossless_audio",
                            "prefer_smaller",
                            "prefer_cached",
                            "max_audio_channels",
                            "min_size_gb",
                            "max_size_gb",
                            "max_candidates",
                            "when_no_match",
                        ],
                        "",
                    )
                    .preview_by_post(),
                ],
            )
            .description(
                "See how the rules on this page, including unsaved changes, rank the streams AIOStreams offers for one of your titles right now. Nothing is changed.",
            ),
        );
    }

    let rules = profile.and_then(|profile| profile.rules.clone()).unwrap_or(Value::Null);
    let mut values = BTreeMap::from([
        ("name".to_owned(), json!(profile.map(|profile| profile.name.clone()))),
        (
            "description".to_owned(),
            json!(profile.and_then(|profile| profile.description.clone())),
        ),
        (
            "when_no_match".to_owned(),
            json!(
                rules
                    .get("when_no_match")
                    .and_then(Value::as_str)
                    .unwrap_or("best_available")
            ),
        ),
        (
            "max_audio_channels".to_owned(),
            match rules.get("max_audio_channels") {
                Some(Value::String(text)) if !text.is_empty() => json!(text),
                Some(Value::Number(number)) => json!(number.to_string()),
                _ => Value::Null,
            },
        ),
    ]);
    for key in LIST_RULES {
        let list: Vec<String> = strings(&rules, key)
            .iter()
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect();
        values.insert(key.to_owned(), json!(list));
    }
    for key in FLAG_RULES {
        let default = key == "prefer_cached";
        let on = rules
            .get(key)
            .filter(|value| !value.is_null())
            .map_or(default, crate::support::json::truthy);
        values.insert(key.to_owned(), json!(on));
    }
    for key in ["min_size_gb", "max_size_gb", "max_candidates"] {
        values.insert(
            key.to_owned(),
            rules
                .get(key)
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    let (url, method, submit) = match profile {
        Some(profile) => (format!("{PATH}/{}", profile.id), Method::Put, "Save changes"),
        None => (PATH.to_owned(), Method::Post, "Create"),
    };
    Form {
        url,
        method,
        tabs: vec![FormTab::new("profile", "AIOStreams Profile", sections)],
        values,
        submit_label: submit.to_owned(),
    }
    .rules_from::<ProfileForm>()
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get("New AIOStreams Profile"),
        actions: Vec::new(),
        form: form(None),
    }
    .render())
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let profile = find(&user, id).await?;
    Ok(Edit {
        title: profile.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("{PATH}/{}?to=index", profile.id)).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(Some(&profile)),
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct ProfileForm {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    #[validate(max_length(255), label = "Description")]
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    resolutions: Vec<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    excluded_sources: Vec<String>,
    #[serde(default)]
    avoid_codecs: Vec<String>,
    #[serde(default)]
    excluded_keywords: Vec<String>,
    #[serde(default)]
    preferred_keywords: Vec<String>,
    #[serde(default)]
    only_listed_resolutions: bool,
    #[serde(default)]
    require_language: bool,
    #[serde(default)]
    avoid_hdr: bool,
    #[serde(default)]
    avoid_dv: bool,
    #[serde(default)]
    avoid_lossless_audio: bool,
    #[serde(default)]
    prefer_smaller: bool,
    #[serde(default)]
    prefer_cached: bool,
    #[serde(default)]
    max_audio_channels: Option<String>,
    #[validate(min_value(0.0), label = "Minimum size (GB)")]
    #[serde(default)]
    min_size_gb: Option<f64>,
    #[validate(min_value(0.0), label = "Maximum size (GB)")]
    #[serde(default)]
    max_size_gb: Option<f64>,
    #[validate(min_value(1), max_value(20), label = "Streams to keep")]
    #[serde(default)]
    max_candidates: Option<i64>,
    #[serde(default)]
    when_no_match: Option<String>,
}

/// The rules column: the form's keys over the column's others (offered values only, each list
/// once, as Filament's `distinct()` repeaters and option lists keep them).
fn rules(input: &ProfileForm, existing: Option<&Value>) -> Value {
    let mut rules: Map<String, Value> = existing.and_then(Value::as_object).cloned().unwrap_or_default();
    let offered = |picked: &[String], options: &[(&str, &str)]| -> Value {
        let mut kept: Vec<String> = Vec::new();
        for value in picked {
            if options.iter().any(|(key, _)| key == value) && !kept.contains(value) {
                kept.push(value.clone());
            }
        }
        json!(kept)
    };
    let tags = |picked: &[String]| -> Value {
        json!(
            picked
                .iter()
                .map(|tag| tag.trim().to_owned())
                .filter(|tag| !tag.is_empty())
                .collect::<Vec<_>>()
        )
    };
    rules.insert("resolutions".into(), offered(&input.resolutions, &RESOLUTIONS));
    rules.insert("languages".into(), offered(&input.languages, &LANGUAGES));
    rules.insert("excluded_sources".into(), offered(&input.excluded_sources, &SOURCES));
    rules.insert("avoid_codecs".into(), offered(&input.avoid_codecs, &CODECS));
    rules.insert("excluded_keywords".into(), tags(&input.excluded_keywords));
    rules.insert("preferred_keywords".into(), tags(&input.preferred_keywords));
    for (key, on) in [
        ("only_listed_resolutions", input.only_listed_resolutions),
        ("require_language", input.require_language),
        ("avoid_hdr", input.avoid_hdr),
        ("avoid_dv", input.avoid_dv),
        ("avoid_lossless_audio", input.avoid_lossless_audio),
        ("prefer_smaller", input.prefer_smaller),
        ("prefer_cached", input.prefer_cached),
    ] {
        rules.insert(key.into(), json!(on));
    }
    let channels = input
        .max_audio_channels
        .clone()
        .filter(|channels| ["2", "5.1", "7.1"].contains(&channels.as_str()));
    rules.insert("max_audio_channels".into(), json!(channels));
    rules.insert("min_size_gb".into(), json!(input.min_size_gb));
    rules.insert("max_size_gb".into(), json!(input.max_size_gb));
    rules.insert("max_candidates".into(), json!(input.max_candidates));
    let when = input
        .when_no_match
        .clone()
        .filter(|when| when == "best_available" || when == "leave_unresolved")
        .unwrap_or_else(|| "best_available".to_owned());
    rules.insert("when_no_match".into(), json!(when));
    Value::Object(rules)
}

/// The columns to save; `rules` is a `json` column, written as PHP's `json_encode` text.
fn values(input: &ProfileForm, existing: Option<&Value>) -> laravel::Result<Values> {
    let encoded = crate::support::json::json_encode(&rules(input, existing));
    Ok(Values::new()
        .set("name", input.name.trim().to_owned())
        .set(
            "description",
            input
                .description
                .clone()
                .map(|description| description.trim().to_owned())
                .filter(|description| !description.is_empty()),
        )
        .set("rules", db::raw!("{encoded}::json")))
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ProfileForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let now = fresh_timestamp().await?;
    let id: i64 = db::table(TABLE)
        .insert_get_id(
            values(&input, None)?
                .set("user_id", user.id)
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{PATH}/{id}/edit")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ProfileForm>,
) -> laravel::Result<Redirect> {
    let profile = find(&user, id).await?;
    db::table(TABLE)
        .filter(col("id").eq(profile.id))
        .update(values(&input, profile.rules.as_ref())?.set("updated_at", fresh_timestamp().await?))
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct AfterDeleteQuery {
    to: Option<String>,
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<AfterDeleteQuery>,
) -> laravel::Result<Redirect> {
    let profile = find(&user, id).await?;
    delete(user.id, &[profile.id]).await?;
    toast("success", "Deleted", None)?;
    Ok(if query.to.as_deref() == Some("index") {
        Redirect::to(PATH)
    } else {
        Redirect::back()
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    delete(user.id, &ids).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The user's profiles deleted, with the model's `deleting` hook: the movies and series that
/// picked one go back to the default (their column has no foreign key to clear it).
async fn delete(user_id: i64, ids: &[i64]) -> laravel::Result<()> {
    let ids: Vec<i64> = db::table(TABLE)
        .filter(col("user_id").eq(user_id) & col("id").is_in(ids.iter().copied()))
        .pluck("id")
        .await?;
    if ids.is_empty() {
        return Ok(());
    }
    for table in ["channels", "series"] {
        db::table(table)
            .filter(col("user_id").eq(user_id) & col("aio_match_profile_id").is_in(ids.iter().copied()))
            .update(Values::new().set("aio_match_profile_id", None::<i64>))
            .await?;
    }
    db::table(TABLE).filter(col("id").is_in(ids)).delete().await?;
    Ok(())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct TitleSearch {
    search: Option<String>,
}

/// The titles a profile can be tried on (`titleOptions()`): the user's newest 25 AIOStreams
/// movies and 25 episodes matching the search, as `channel:{id}` and `episode:{id}`.
pub async fn test_titles(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TitleSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    access(&user)?;
    let search = query.search.unwrap_or_default().trim().to_owned();
    let mut movies = Channel::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::is_custom.eq(true))
        .filter(Channel::is_vod.eq(true))
        .filter(Channel::aio_integration_id.is_not_null());
    if !search.is_empty() {
        movies = movies.filter(col("title").contains(search.as_str()));
    }
    let movies = movies.order_by(Channel::id.desc()).limit(25).get().await?;
    let mut options: Vec<Choice> = movies
        .iter()
        .map(|channel| {
            let title = channel
                .title
                .clone()
                .or_else(|| channel.name.clone())
                .unwrap_or_default();
            Choice::new(
                &format!("channel:{}", channel.id),
                &lang::trans("Movie: :title", &[("title", &title)]),
            )
        })
        .collect();

    let mut episodes = Episode::query()
        .filter(Episode::user_id.eq(user.id))
        .filter(Episode::is_custom.eq(true))
        .filter(Episode::aio_item_id.is_not_null());
    if !search.is_empty() {
        let series: Vec<i64> = Series::query()
            .filter(col("name").contains(search.as_str()))
            .pluck(Series::id)
            .await?;
        episodes = episodes.filter(db::any([
            col("title").contains(search.as_str()),
            Episode::series_id.is_in(series),
        ]));
    }
    for episode in episodes.order_by(Episode::id.desc()).limit(25).get().await? {
        let series = match episode.series_id {
            Some(id) => Series::query()
                .filter(Series::id.eq(id))
                .value(Series::name)
                .await?
                .flatten(),
            None => None,
        };
        let label = format!(
            "{} S{:02}E{:02}",
            series.or_else(|| episode.title.clone()).unwrap_or_default(),
            episode.season.unwrap_or(0),
            episode.episode_num.unwrap_or(0),
        );
        options.push(Choice::new(&format!("episode:{}", episode.id), &label));
    }
    Ok(Json(options))
}

#[laravel::input]
#[validate(anyone)]
pub struct TestPick {
    #[serde(default)]
    test_item: Vec<String>,
}

/// "Test profile": the form's rules tried on the picked title's streams (`previewRules()`),
/// each stream as a card with what the profile makes of it.
pub async fn test(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Json<resource::PreviewPanel>> {
    access(&user)?;
    let profile: ProfileForm = request.validate().await?;
    let input: TestPick = request.validate().await?;
    let heading = lang::get("Test profile");
    let notice = |text: &str| resource::PreviewPanel {
        heading: heading.clone(),
        notice: Some(lang::get(text)),
        ..Default::default()
    };
    let picked = input.test_item.first().cloned().unwrap_or_default();
    let (kind, id) = picked.split_once(':').unwrap_or(("", ""));
    let id: i64 = id.parse().unwrap_or(0);
    let found = match kind {
        "channel" => match Channel::query()
            .filter(Channel::id.eq(id) & Channel::user_id.eq(user.id))
            .filter(Channel::aio_integration_id.is_not_null())
            .first()
            .await?
        {
            Some(channel) => {
                let integration = channel.aio_integration_id;
                Some((Item::Movie(channel), integration))
            }
            None => None,
        },
        "episode" => match Episode::query()
            .filter(Episode::id.eq(id) & Episode::user_id.eq(user.id))
            .filter(Episode::aio_item_id.is_not_null())
            .first()
            .await?
        {
            Some(episode) => crate::http::handlers::ui::media::servers::aio::episode_item(episode).await?,
            None => None,
        },
        _ => None,
    };
    let Some((item, integration)) = found else {
        return Ok(Json(notice("Pick a title to test the profile on.")));
    };
    let rows =
        crate::http::handlers::ui::media::servers::aio::preview(&item, integration, &rules(&profile, None)).await?;
    if rows.is_empty() {
        return Ok(Json(notice("No streams found for this title right now")));
    }
    let cards = rows
        .into_iter()
        .map(|row| resource::PreviewCard {
            title: row.name,
            badge: row.outcome.map(|label| resource::PreviewBadge {
                label,
                tone: if row.excluded.is_some() {
                    Tone::Danger
                } else {
                    Tone::Success
                },
            }),
            subtitle: Some(row.tags),
            details: Some(row.details).filter(|details| !details.is_empty()),
        })
        .collect();
    Ok(Json(resource::PreviewPanel {
        heading,
        cards,
        ..Default::default()
    }))
}
