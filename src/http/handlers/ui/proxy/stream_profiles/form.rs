//! A stream profile's create and edit form (`StreamProfileResource::form()`): its backend's
//! arguments and format, a resolver's cookies file (verified by the proxy) and connection
//! limit, and an adaptive profile's rules.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use super::{access, find, now, owned};
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, toast,
};
use crate::models::User;
use crate::proxy::stream_profile::StreamProfile;
use laravel::lang;

/// A profile's form page.
#[derive(Page)]
#[page("stream-profiles/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

const BACKENDS: [(&str, &str); 4] = [
    ("ffmpeg", "FFmpeg (transcoding)"),
    ("streamlink", "Streamlink"),
    ("ytdlp", "yt-dlp"),
    ("adaptive", "Adaptive (rule-based)"),
];

const FORMATS: [(&str, &str); 11] = [
    ("mp4", "MP4 (.mp4)"),
    ("mov", "MOV (.mov)"),
    ("mkv", "Matroska (.mkv)"),
    ("webm", "WebM (.webm)"),
    ("ts", "MPEG-TS (.ts)"),
    ("mpeg", "MPEG (.mpeg)"),
    ("m3u8", "HLS (.m3u8)"),
    ("mpd", "DASH (.mpd)"),
    ("flv", "FLV (.flv)"),
    ("ogg", "OGG (.ogg)"),
    ("mp3", "MP3 (.mp3)"),
];

/// `ruleFieldOptions()`, grouped by stream: value, group and label.
const RULE_FIELDS: [(&str, &str, &str); 11] = [
    ("video.codec_name", "Video", "Codec"),
    ("video.height", "Video", "Height (px)"),
    ("video.width", "Video", "Width (px)"),
    ("video.bit_rate", "Video", "Bitrate (bps)"),
    ("video.frame_rate", "Video", "Frame rate (fps)"),
    ("video.profile", "Video", "Profile"),
    ("video.display_aspect_ratio", "Video", "Aspect ratio"),
    ("audio.codec_name", "Audio", "Codec"),
    ("audio.channels", "Audio", "Channels"),
    ("audio.sample_rate", "Audio", "Sample rate (Hz)"),
    ("format.format_name", "Format", "Format name"),
];

/// The fields compared as numbers (`operatorsForField()`).
const NUMERIC_FIELDS: [&str; 6] = [
    "video.height",
    "video.width",
    "video.bit_rate",
    "video.frame_rate",
    "audio.channels",
    "audio.sample_rate",
];

/// The operators a value is typed for; `in` and `not_in` take a list.
const SINGLE_VALUE_OPS: [&str; 6] = ["=", "!=", ">", ">=", "<", "<="];

/// `defaultArgsForBackend()`.
fn default_args(backend: &str) -> &'static str {
    match backend {
        "streamlink" => "best --hls-live-edge 3",
        "ytdlp" => "bestvideo+bestaudio/best --no-playlist",
        _ => {
            "-i {input_url} -c:v libx264 -preset faster -crf {crf|23} -maxrate {maxrate|2500k} -bufsize {bufsize|5000k} -c:a aac -b:a {audio_bitrate|192k} -f mpegts {output_args|pipe:1}"
        }
    }
}

/// `valuePlaceholder()`.
fn value_placeholder(field: &str) -> &'static str {
    match field {
        "video.codec_name" => "hevc",
        "video.height" => "1080",
        "video.width" => "1920",
        "video.bit_rate" => "5000000",
        "video.frame_rate" => "60",
        "video.profile" => "High",
        "video.display_aspect_ratio" => "16:9",
        "audio.codec_name" => "aac",
        "audio.channels" => "2",
        "audio.sample_rate" => "48000",
        "format.format_name" => "hls",
        _ => "",
    }
}

fn choices(options: &[(&str, &str)]) -> Vec<(String, String)> {
    options
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

/// `transcodingProfileOptions()`: the user's other profiles that aren't adaptive (no chaining,
/// no self-reference), by name.
async fn transcoding_profiles(user: &User, profile_id: i64) -> laravel::Result<Vec<(String, String)>> {
    Ok(owned(user)
        .filter(StreamProfile::backend.ne("adaptive") & StreamProfile::id.ne(profile_id))
        .order_by(StreamProfile::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|profile| (profile.id.to_string(), profile.name.unwrap_or_default()))
        .collect())
}

/// The condition card's fields: the probe field, its operators, and a value or a list.
fn condition_fields() -> Vec<Field> {
    let string_ops = [
        Choice::new("=", "="),
        Choice::new("!=", "≠"),
        Choice::new("in", "is one of"),
        Choice::new("not_in", "is not one of"),
    ];
    let numeric_ops = vec![
        Choice::new("=", "="),
        Choice::new("!=", "≠"),
        Choice::new(">", ">"),
        Choice::new(">=", "≥"),
        Choice::new("<", "<"),
        Choice::new("<=", "≤"),
    ];
    let mut op = Field::select(
        "op",
        "Operator",
        string_ops
            .iter()
            .map(|choice| (choice.value.clone(), choice.label.clone())),
    );
    for field in NUMERIC_FIELDS {
        op = op.options_when("field", field, numeric_ops.clone());
    }
    let mut value = Field::text("value", "Value").visible_when_equals("op", json!(SINGLE_VALUE_OPS));
    for (field, _, _) in RULE_FIELDS {
        value = value.placeholder_when("field", field, value_placeholder(field));
    }
    vec![
        Field::select(
            "field",
            "Field",
            RULE_FIELDS
                .iter()
                .map(|(value, group, label)| ((*value).to_owned(), format!("{group}: {label}"))),
        ),
        op,
        value,
        Field::tags("values", "Values", &[])
            .visible_when_equals("op", json!(["in", "not_in"]))
            .help("Press Enter, comma, or Tab after each value."),
    ]
}

/// Whether the user may set a profile's cookies file, a path on the proxy's host: only an admin, as
/// with any file there. A profile an admin shared keeps its own.
fn sets_cookies(user: &User) -> bool {
    user.is_admin
}

/// The form (`form()`).
async fn form(user: &User, profile: Option<&StreamProfile>) -> laravel::Result<Form> {
    let id = profile.map_or(0, |profile| profile.id);
    let targets = transcoding_profiles(user, id).await?;
    let backend = Field::select("backend", "Stream Backend", choices(&BACKENDS))
        .help("FFmpeg re-encodes the stream. Streamlink and yt-dlp extract and deliver streams directly from supported platforms (Twitch, YouTube, etc.) without re-encoding. Adaptive delegates to one of your existing transcoding profiles based on probed channel metadata.")
        .sets_defaults_on_change(Some(json!("ffmpeg")), &[("args", json!(default_args("ffmpeg")))])
        .sets_defaults_on_change(Some(json!("streamlink")), &[("args", json!(default_args("streamlink")))])
        .sets_defaults_on_change(Some(json!("ytdlp")), &[("args", json!(default_args("ytdlp")))])
        .column_span_full();
    let not_adaptive = json!(["ffmpeg", "streamlink", "ytdlp"]);
    let resolver = json!(["streamlink", "ytdlp"]);
    let args = Field::textarea("args", "FFmpeg Template")
        .visible_when_equals("backend", not_adaptive.clone())
        .label_when("backend", "streamlink", "Quality & Options")
        .label_when("backend", "ytdlp", "Format Selector & Options")
        .placeholder(default_args("ffmpeg"))
        .placeholder_when("backend", "streamlink", default_args("streamlink"))
        .placeholder_when("backend", "ytdlp", default_args("ytdlp"))
        .help("FFmpeg arguments for transcoding. Use placeholders like {crf|23} for configurable parameters with defaults. Hardware acceleration will be applied automatically by the proxy server.")
        .help_when_all(
            &[("backend", json!("streamlink"))],
            "Quality selector (best, worst, 720p, etc.) followed by optional Streamlink flags. Example: best --hls-live-edge 3",
        )
        .help_when_all(
            &[("backend", json!("ytdlp"))],
            "yt-dlp format selector followed by optional flags. Example: bestvideo+bestaudio/best --no-playlist",
        )
        .link("View Docs", "https://m3ue.sparkison.dev/docs/proxy/transcoding")
        .column_span_full();
    let format = Field::select("format", "Stream Format", choices(&FORMATS))
        .visible_when_equals("backend", not_adaptive)
        .help("The container format FFmpeg will produce. Must match the -f muxer argument in your FFmpeg template above.")
        .help_when_all(
            &[("backend", json!("streamlink"))],
            "The container format Streamlink will output. This sets the URL extension (e.g. .ts, .mp4) so players know how to handle the stream. Must match the format Streamlink actually produces for the selected quality.",
        )
        .help_when_all(
            &[("backend", json!("ytdlp"))],
            "The container format yt-dlp will output. This sets the URL extension (e.g. .ts, .mp4) so players know how to handle the stream. Must match the format produced by your yt-dlp format selector.",
        )
        .column_span_full();
    let rules = Field::repeater(
        "rules",
        "Rules",
        vec![
            Field::repeater(
                "conditions",
                "All of these conditions must be true (AND)",
                condition_fields(),
                3,
            )
            .repeater_items(
                "Add condition",
                &["field", "op", "value"],
                "New condition",
                BTreeMap::new(),
            )
            .item_label_joined()
            .column_span_full(),
            Field::select("stream_profile_id", "Use this profile", targets.clone()),
        ],
        1,
    )
    .repeater_items("Add rule", &["stream_profile_id"], "New rule", BTreeMap::new())
    .reorderable()
    .column_span_full();

    let mut fields = vec![
        Field::text("name", "Profile Name")
            .help("A descriptive name for this profile (e.g., \"720p Standard\", \"Twitch Stream\")")
            .column_span_full(),
        Field::textarea("description", "Description")
            .help("Optional description of what this profile does")
            .column_span_full(),
        backend,
        args,
    ];
    if sets_cookies(user) {
        fields.push(
            Field::text("cookies_path", "Cookies File Path")
                .placeholder("/app/cookies/cookies.txt")
                .help("Absolute path to a Netscape-format cookies.txt file on the proxy host. Mount the file into the proxy container and enter its container path here.")
                .visible_when_equals("backend", resolver.clone())
                .action(
                    FieldAction::new("verify_cookies_path", "Verify", "/stream-profiles/verify-cookies")
                        .icon(Icon::CircleCheck)
                        .sends(&["cookies_path"]),
                )
                .column_span_full(),
        );
    }
    fields.extend([
        Field::number("max_connections", "Connection Limit", Some(1), None)
            .placeholder("Unlimited")
            .visible_when_equals("backend", resolver)
            .help("Maximum concurrent active streams for this profile across all channels. When the limit is reached the oldest stream is stopped automatically. Leave blank for no limit."),
        format,
    ]);
    let adaptive = FormSection::new(
        Some("Adaptive rules"),
        vec![
            rules,
            Field::select("else_stream_profile_id", "Otherwise (fallback)", targets)
                .help("Used when no rule matches and when probe data is missing for a channel."),
        ],
    )
    .description("Pick a transcoding profile based on probed channel metadata. Rules are evaluated top to bottom; the first matching rule wins. Conditions inside a rule are ANDed; to express OR, add another rule pointing at the same profile.")
    .visible_when_equals("backend", "adaptive");

    let (url, method, submit) = match profile {
        Some(profile) => (format!("/stream-profiles/{}", profile.id), Method::Put, "Save changes"),
        None => ("/stream-profiles".to_owned(), Method::Post, "Create"),
    };
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab {
            name: "profile".to_owned(),
            label: "Profile".to_owned(),
            icon: None,
            sections: vec![FormSection::new(None, fields).columns(2), adaptive],
        }],
        values: values(profile),
        submit_label: submit.to_owned(),
    }
    .rules_from::<ProfileForm>())
}

/// The form's values: a new profile's defaults, else the record's (each condition's value in
/// `value` or, for a list operator, `values`).
fn values(profile: Option<&StreamProfile>) -> BTreeMap<String, Value> {
    let Some(profile) = profile else {
        return BTreeMap::from([
            ("backend".to_owned(), json!("ffmpeg")),
            ("args".to_owned(), json!(default_args("ffmpeg"))),
            ("format".to_owned(), json!("ts")),
        ]);
    };
    let rules: Vec<Value> = super::rules_of(profile.rules.as_ref())
        .into_iter()
        .map(|rule| {
            let conditions: Vec<Value> = match rule.get("conditions") {
                Some(Value::Array(items)) => items.iter().collect::<Vec<_>>(),
                Some(Value::Object(items)) => items.values().collect(),
                _ => Vec::new(),
            }
            .into_iter()
            .map(|condition| {
                let value = condition.get("value").cloned().unwrap_or(Value::Null);
                let (single, list) = match value {
                    Value::Array(items) => (Value::Null, Value::Array(items)),
                    Value::Null => (Value::Null, json!([])),
                    other => (Value::String(crate::support::json::to_string(&other)), json!([])),
                };
                json!({
                    "field": condition.get("field").cloned().unwrap_or(Value::Null),
                    "op": condition.get("op").cloned().unwrap_or(Value::Null),
                    "value": single,
                    "values": list,
                })
            })
            .collect();
            json!({
                "conditions": conditions,
                "stream_profile_id": rule.get("stream_profile_id").map(crate::support::json::to_string),
            })
        })
        .collect();
    BTreeMap::from([
        ("name".to_owned(), json!(profile.name)),
        ("description".to_owned(), json!(profile.description)),
        (
            "backend".to_owned(),
            json!(profile.backend.clone().unwrap_or_else(|| "ffmpeg".to_owned())),
        ),
        ("args".to_owned(), json!(profile.args)),
        ("cookies_path".to_owned(), json!(profile.cookies_path)),
        ("max_connections".to_owned(), json!(profile.max_connections)),
        (
            "format".to_owned(),
            json!(profile.format.clone().unwrap_or_else(|| "ts".to_owned())),
        ),
        ("rules".to_owned(), Value::Array(rules)),
        (
            "else_stream_profile_id".to_owned(),
            json!(profile.else_stream_profile_id.map(|id| id.to_string())),
        ),
    ])
}

/// The create page.
pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get!("New Profile"),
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
    access(&user)?;
    let profile = find(&user, id).await?;
    Ok(Edit {
        title: profile.name.clone().unwrap_or_default(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/stream-profiles/{}", profile.id)).confirm(
                "Delete Stream Profile",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&profile)).await?,
    }
    .render())
}

/// A rule's condition, as the form sends it.
#[laravel::input]
pub struct ConditionInput {
    #[validate(required, label = "Field")]
    field: Option<String>,
    #[validate(required, label = "Operator")]
    op: Option<String>,
    #[validate(required_if(op, ["=", "!=", ">", ">=", "<", "<="]).message("The :attribute field is required."), label = "Value")]
    value: Option<Value>,
    #[validate(required_if(op, ["in", "not_in"]).message("The :attribute field is required."), label = "Values")]
    values: Option<Vec<String>>,
}

/// An adaptive rule, as the form sends it.
#[laravel::input]
pub struct RuleInput {
    #[serde(default)]
    #[validate(required, label = "Conditions")]
    conditions: Vec<ConditionInput>,
    #[validate(required, label = "Use this profile")]
    stream_profile_id: Option<Value>,
}

/// The form, each field sent only while it shows.
#[laravel::input]
#[validate(anyone)]
pub struct ProfileForm {
    #[validate(required, max_length(255), label = "Profile Name")]
    name: String,
    #[validate(max_length(255), label = "Description")]
    description: Option<String>,
    #[validate(
        required,
        one_of(["ffmpeg", "streamlink", "ytdlp", "adaptive"]),
        label = "Stream Backend"
    )]
    backend: String,
    #[validate(required_unless(backend, "adaptive").message("The :attribute field is required."), label = "FFmpeg Template")]
    args: Option<String>,
    cookies_path: Sometimes<Option<String>>,
    #[validate(min_value(1), label = "Connection Limit")]
    max_connections: Sometimes<Option<i64>>,
    #[validate(
        required_unless(backend, "adaptive").message("The :attribute field is required."),
        one_of(["mp4", "mov", "mkv", "webm", "ts", "mpeg", "m3u8", "mpd", "flv", "ogg", "mp3"]),
        label = "Stream Format"
    )]
    format: Option<String>,
    #[validate(required_if(backend, "adaptive").message("The :attribute field is required."), label = "Rules")]
    rules: Option<Vec<RuleInput>>,
    #[validate(required_if(backend, "adaptive").message("The :attribute field is required."), label = "Otherwise (fallback)")]
    else_stream_profile_id: Option<Value>,
}

/// A required field's message.
fn required(label: &str) -> String {
    lang::get!("The :attribute field is required.", attribute = lang::get!(label))
}

/// A profile id the form may point at: one of the user's other non-adaptive profiles.
fn target(value: Option<&Value>, allowed: &[i64]) -> Option<i64> {
    let id = match value? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }?;
    allowed.contains(&id).then_some(id)
}

/// The columns the form saves, checked: an adaptive profile's rules and fallback, else its
/// backend's arguments and format.
async fn saved(user: &User, profile_id: i64, input: ProfileForm) -> laravel::Result<Values> {
    let mut values = Values::new()
        .set("name", input.name.trim().to_owned())
        .set("description", input.description.filter(|text| !text.is_empty()))
        .set("backend", input.backend.clone());
    if input.backend != "adaptive" {
        values = values.set("args", input.args).set("format", input.format);
        if input.backend == "streamlink" || input.backend == "ytdlp" {
            let limit = match input.max_connections {
                Sometimes::Present(limit) => limit,
                Sometimes::Missing => None,
            };
            values = values.set("max_connections", limit);
            if sets_cookies(user) {
                let cookies = match input.cookies_path {
                    Sometimes::Present(path) => path.filter(|path| !path.trim().is_empty()),
                    Sometimes::Missing => None,
                };
                values = values.set("cookies_path", cookies);
            }
        }
        return Ok(values);
    }

    let allowed: Vec<i64> = transcoding_profiles(user, profile_id)
        .await?
        .into_iter()
        .filter_map(|(id, _)| id.parse().ok())
        .collect();
    let mut saved_rules = Vec::new();
    for (index, rule) in input.rules.unwrap_or_default().into_iter().enumerate() {
        let mut conditions = Vec::new();
        for (at, condition) in rule.conditions.into_iter().enumerate() {
            let path = format!("rules.{index}.conditions.{at}");
            let Some(field) = condition
                .field
                .filter(|field| RULE_FIELDS.iter().any(|(known, _, _)| known == field))
            else {
                laravel::validation::invalid!(format!("{path}.field") => required("Field"));
            };
            let numeric = NUMERIC_FIELDS.contains(&field.as_str());
            let Some(op) = condition.op.filter(|op| {
                if numeric {
                    SINGLE_VALUE_OPS.contains(&op.as_str())
                } else {
                    ["=", "!=", "in", "not_in"].contains(&op.as_str())
                }
            }) else {
                laravel::validation::invalid!(format!("{path}.op") => required("Operator"));
            };
            let value = if op == "in" || op == "not_in" {
                let list: Vec<String> = condition.values.unwrap_or_default();
                if list.is_empty() {
                    laravel::validation::invalid!(format!("{path}.values") => required("Values"));
                }
                json!(list)
            } else {
                match condition.value {
                    Some(Value::String(text)) if !text.is_empty() => Value::String(text),
                    Some(Value::Number(number)) => Value::String(number.to_string()),
                    _ => laravel::validation::invalid!(format!("{path}.value") => required("Value")),
                }
            };
            conditions.push(json!({"field": field, "op": op, "value": value}));
        }
        let Some(target) = target(rule.stream_profile_id.as_ref(), &allowed) else {
            laravel::validation::invalid!(format!("rules.{index}.stream_profile_id") => required("Use this profile"));
        };
        let mut saved_rule = Map::new();
        saved_rule.insert("conditions".to_owned(), Value::Array(conditions));
        saved_rule.insert("stream_profile_id".to_owned(), json!(target));
        saved_rules.push(Value::Object(saved_rule));
    }
    let Some(fallback) = target(input.else_stream_profile_id.as_ref(), &allowed) else {
        laravel::validation::invalid!(else_stream_profile_id => required("Otherwise (fallback)"));
    };
    Ok(values
        .set("rules", Value::Array(saved_rules))
        .set("else_stream_profile_id", fallback))
}

/// Create the profile, then on to its edit page.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ProfileForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let now = now().await?;
    let values = saved(&user, 0, input)
        .await?
        .set("user_id", user.id)
        .set("created_at", now)
        .set("updated_at", now);
    let id: i64 = db::table("stream_profiles").insert_get_id(values, "id").await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("/stream-profiles/{id}/edit")))
}

/// Save the profile.
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ProfileForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let profile = find(&user, id).await?;
    let values = saved(&user, profile.id, input).await?.set("updated_at", now().await?);
    StreamProfile::query()
        .filter(StreamProfile::id.eq(profile.id))
        .update_values(values)
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct CookiesPath {
    cookies_path: Option<String>,
}

/// "Verify": asks the proxy whether it can read the cookies file.
pub async fn verify_cookies(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<CookiesPath>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    laravel::abort_if(!sets_cookies(&user), 403)?;
    let Some(path) = input.cookies_path.filter(|path| !path.is_empty()) else {
        toast("warning", "No path entered", None)?;
        return Ok(Redirect::back());
    };
    let (valid, message) = crate::proxy::client::validate_cookies_file(&path).await;
    if valid {
        toast("success", "File verified", Some(&message))?;
    } else {
        toast("error", "Verification failed", Some(&message))?;
    }
    Ok(Redirect::back())
}
