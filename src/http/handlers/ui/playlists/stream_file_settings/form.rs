//! A stream file setting's create and edit form (`StreamFileSettingResource::form()`): where
//! the .strm files go, how their folders and names are built (with the path preview), and the
//! NFO files and media server scan after a sync.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{access, find, now};
use crate::http::handlers::ui::resource::rules::LocalDirectory;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, Form, FormSection, FormTab, Method, PreviewPanel, Tone, toast,
};
use crate::models::{MediaServerIntegration, StreamFileSetting, User};
use crate::playlist::strm_sync::make_filesystem_safe;
use crate::support::lang;

/// A setting's form page.
#[derive(Page)]
#[page("stream-file-settings/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

const SERIES_FOLDERS: [&str; 3] = ["category", "series", "season"];
const VOD_FOLDERS: [&str; 2] = ["group", "title"];
const TRASH_COMPONENTS: [&str; 4] = ["quality", "video", "audio", "hdr"];

fn choices(options: &[(&str, &str)]) -> Vec<Choice> {
    options.iter().map(|(value, label)| Choice::new(value, label)).collect()
}

fn checkbox_options(options: &[(&str, &str)]) -> Vec<(String, String, Option<String>)> {
    options
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned(), None))
        .collect()
}

/// The user's media servers that can be told to scan: Jellyfin, Emby and Plex connected with an
/// API key (a user login can't start the admin-only library refresh).
async fn media_servers(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(MediaServerIntegration::query()
        .filter(
            MediaServerIntegration::user_id.eq(user.id)
                & MediaServerIntegration::kind.is_in(vec!["jellyfin", "emby", "plex"])
                & MediaServerIntegration::auth_method.eq("api_key"),
        )
        .get()
        .await?
        .into_iter()
        .map(|server| (server.id.to_string(), server.name))
        .collect())
}

/// The form (`form()`).
async fn form(user: &User, setting: Option<&StreamFileSetting>) -> laravel::Result<Form> {
    let mut kind = Field::select(
        "type",
        "Type",
        [("series", "Series"), ("vod", "VOD")].map(|(value, label)| (value.to_owned(), label.to_owned())),
    )
    .required()
    .help("Determines which path structure options are available and where this profile can be assigned")
    .sets_on_change(
        Some(json!("series")),
        &[
            ("path_structure", json!(SERIES_FOLDERS)),
            ("folder_metadata", json!([])),
            ("filename_metadata", json!([])),
        ],
    )
    .sets_on_change(
        Some(json!("vod")),
        &[
            ("path_structure", json!(VOD_FOLDERS)),
            ("folder_metadata", json!(["year", "tmdb_id"])),
            ("filename_metadata", json!([])),
        ],
    );
    if setting.is_some() {
        kind = kind.disabled(true);
    }
    let main = vec![
        Field::text("name", "Profile Name")
            .required()
            .help("A descriptive name for this stream file setting profile"),
        kind,
        Field::textarea("description", "Description")
            .help("Optional description of this profile")
            .column_span_full(),
        Field::toggle("enabled", "Enable .strm file generation").on().column_span_full(),
        Field::select(
            "url_type",
            "URL Type",
            [("proxy", "M3U Editor (default)"), ("original", "Original Source URL")]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
        )
        .required()
        .info("When routing through M3U Editor, the generated .strm files will use URLs that point to the editor, which then proxies the request to the original media source, or redirects to the original source if proxy is disabled. Use original source URLs if your media server can access the original media source directly and you want to avoid the extra hop through m3u-editor. Note that using original source URLs may expose the location of your media files to clients, so ensure that your media server is properly secured if you choose this option.")
        .help("Default routes through M3U Editor for dynamic routing.")
        .column_span_full(),
        Field::text("location", "Sync Location")
            .required()
            .help("Local directory path where .strm files will be written.")
            .placeholder("/Movies")
            .placeholder_when("type", "series", "/Series")
            .visible_when("enabled")
            .column_span_full(),
        Field::preview(
            "path_preview",
            "Path Preview",
            "/stream-file-settings/preview",
            &[
                "type",
                "location",
                "path_structure",
                "filename_metadata",
                "folder_metadata",
                "tmdb_id_format",
                "tmdb_id_apply_to",
                "replace_char",
                "trash_guide_naming_enabled",
                "trash_movie_components",
                "trash_episode_components",
                "group_versions",
            ],
            "",
        )
        .visible_when("enabled")
        .column_span_full(),
        Field::checkboxes(
            "path_structure",
            "Path structure (folders)",
            checkbox_options(&[("group", "Group"), ("title", "Title")]),
        )
        .options_when(
            "type",
            "series",
            choices(&[("category", "Category"), ("series", "Series"), ("season", "Season")]),
        )
        .visible_when("enabled")
        .column_span_full(),
    ];

    let metadata = FormSection::new(
        Some("Include Metadata"),
        vec![
            Field::checkboxes(
                "folder_metadata",
                "Title folder metadata",
                checkbox_options(&[("year", "Year"), ("tmdb_id", "TMDB ID")]),
            )
            .help("Added to the title folder name")
            .visible_when_equals("type", "vod")
            .visible_when_equals("path_structure", "title"),
            Field::checkboxes(
                "filename_metadata",
                "Filename metadata",
                checkbox_options(&[("year", "Year"), ("tmdb_id", "TMDB ID"), ("group", "Group")]),
            )
            .options_when(
                "type",
                "series",
                choices(&[("year", "Year"), ("tmdb_id", "TMDB ID"), ("category", "Category")]),
            )
            .options_when_all(
                &[("type", json!("vod")), ("path_structure", json!("title"))],
                choices(&[("year", "Year"), ("group", "Group")]),
            ),
            Field::buttons(
                "tmdb_id_format",
                "TMDB ID format",
                choices(&[("square", "[square]"), ("curly", "{curly}")]),
            ),
            Field::buttons(
                "tmdb_id_apply_to",
                "Apply TMDB ID to",
                choices(&[("episodes", "Episodes"), ("series", "Series folder"), ("both", "Both")]),
            )
            .help("How should the TMDB ID be used.")
            .visible_when_equals("type", "series")
            .visible_when_equals("filename_metadata", "tmdb_id"),
            Field::toggle("trash_guide_naming_enabled", "Enable Trash Guide naming (extra components)")
                .help("When enabled, appends edition + a quality/codec/audio/HDR bracket to the filename built from \"Filename metadata\" above. Both work together.")
                .column_span_full(),
            Field::callout(
                "trash_guide_note",
                None,
                lang::get("Note: Quality, video codec, audio and HDR placeholders require stream probing. Channels/episodes that have not been probed will fall back to manual values from the playlist source - some placeholders may render empty."),
                Tone::Info,
            )
            .visible_when("trash_guide_naming_enabled")
            .column_span_full(),
            Field::checkboxes(
                "trash_movie_components",
                "Movie extra components",
                checkbox_options(&[
                    ("edition", "Edition"),
                    ("quality", "Quality"),
                    ("video", "Video"),
                    ("audio", "Audio"),
                    ("hdr", "HDR"),
                ]),
            )
            .help("Appended to the standard filename. Title/Year/TMDB/Group come from \"Filename metadata\" above.")
            .visible_when_equals("type", "vod")
            .visible_when("trash_guide_naming_enabled")
            .column_span_full(),
            Field::checkboxes(
                "trash_episode_components",
                "Episode extra components",
                checkbox_options(&[("quality", "Quality"), ("video", "Video"), ("audio", "Audio"), ("hdr", "HDR")]),
            )
            .help("Appended to the standard episode filename (Series, Season/Episode, Episode title come from the standard naming).")
            .visible_when_equals("type", "series")
            .visible_when("trash_guide_naming_enabled")
            .column_span_full(),
            Field::toggle("group_versions", "Use Plex/Jellyfin/Emby multi-version markers")
                .on()
                .help("When enabled, the edition is written as {edition-Name} (Plex marker). All versions of a movie land in the same folder so media servers offer a version switch (e.g. 1080p / 4K / Director's Cut). When disabled, the edition is written as a plain suffix.")
                .visible_when_equals("type", "vod")
                .visible_when("trash_guide_naming_enabled")
                .visible_when_equals("trash_movie_components", "edition")
                .column_span_full(),
        ],
    )
    .columns(2)
    .visible_when("enabled");

    let cleansing = FormSection::new(
        Some("Filename Cleansing"),
        vec![
            Field::toggle("clean_special_chars", "Clean special characters")
                .on()
                .help("Remove or replace special characters in filenames"),
            Field::toggle("remove_consecutive_chars", "Remove consecutive replacement characters").on(),
            Field::buttons(
                "replace_char",
                "Replace with",
                choices(&[
                    ("space", "Space"),
                    ("dash", "-"),
                    ("underscore", "_"),
                    ("period", "."),
                    ("remove", "Remove"),
                ]),
            )
            .column_span_full(),
        ],
    )
    .columns(2)
    .visible_when("enabled");

    let filtering = FormSection::new(
        Some("Name Filtering"),
        vec![
            Field::toggle("name_filter_enabled", "Enable name filtering")
                .help("Remove specific words or symbols from folder and file names"),
            Field::tags("name_filter_patterns", "Patterns to remove", &[])
                .placeholder("Add pattern (e.g. \"DE • \" or \"EN |\")")
                .help("Enter words, symbols or prefixes to remove. Press Enter after each pattern.")
                .visible_when("name_filter_enabled")
                .column_span_full(),
        ],
    )
    .visible_when("enabled");

    let nfo = FormSection::new(
        Some("NFO File Generation"),
        vec![
            Field::toggle("generate_nfo", "Generate NFO files")
                .help("Create movie.nfo files for Kodi, Emby, and Jellyfin compatibility")
                .help_when_all(
                    &[("type", json!("series"))],
                    "Create tvshow.nfo and episode.nfo files for Kodi, Emby, and Jellyfin compatibility",
                ),
        ],
    )
    .visible_when("enabled");

    let scan = FormSection::new(
        Some("Media Server Library Scan"),
        vec![
            Field::toggle("refresh_media_server", "Scan media server library after sync")
                .help("Automatically trigger a library scan on your media server after .strm files are synced")
                .column_span_full(),
            Field::select("media_server_integration_id", "Media Server", media_servers(user).await?)
                .required()
                .help("Select which media server to scan (Jellyfin, Emby, or Plex). Servers connected with a username and password are not listed, since scans require an admin API key.")
                .visible_when("refresh_media_server"),
            Field::number("refresh_delay_seconds", "Delay before scan (seconds)", Some(0), Some(300))
                .help("Wait this many seconds after sync completes before triggering the library scan")
                .visible_when("refresh_media_server"),
        ],
    )
    .columns(2)
    .visible_when("enabled");

    let (url, method, submit) = match setting {
        Some(setting) => (
            format!("/stream-file-settings/{}", setting.id),
            Method::Put,
            "Save changes",
        ),
        None => ("/stream-file-settings".to_owned(), Method::Post, "Create"),
    };
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab {
            name: "setting".to_owned(),
            label: "Stream File Setting".to_owned(),
            icon: None,
            sections: vec![
                FormSection::new(None, main).columns(2),
                metadata,
                cleansing,
                filtering,
                nfo,
                scan,
            ],
        }],
        values: values(setting),
        submit_label: submit.to_owned(),
    })
}

/// A JSON list column's values, else `default`.
fn list(value: Option<&Value>, default: &[&str]) -> Value {
    match value {
        Some(Value::Array(items)) => Value::Array(items.clone()),
        Some(Value::Object(items)) => Value::Array(items.values().cloned().collect()),
        _ => json!(default),
    }
}

/// The form's values: a new setting's defaults, else the record's.
fn values(setting: Option<&StreamFileSetting>) -> BTreeMap<String, Value> {
    let Some(setting) = setting else {
        return BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("url_type".to_owned(), json!("proxy")),
            ("path_structure".to_owned(), json!(VOD_FOLDERS)),
            ("folder_metadata".to_owned(), json!(["year", "tmdb_id"])),
            ("filename_metadata".to_owned(), json!([])),
            ("tmdb_id_format".to_owned(), json!("square")),
            ("tmdb_id_apply_to".to_owned(), json!("episodes")),
            ("trash_guide_naming_enabled".to_owned(), json!(false)),
            ("trash_movie_components".to_owned(), json!(TRASH_COMPONENTS)),
            ("trash_episode_components".to_owned(), json!(TRASH_COMPONENTS)),
            ("group_versions".to_owned(), json!(true)),
            ("clean_special_chars".to_owned(), json!(true)),
            ("remove_consecutive_chars".to_owned(), json!(true)),
            ("replace_char".to_owned(), json!("space")),
            ("name_filter_enabled".to_owned(), json!(false)),
            ("name_filter_patterns".to_owned(), json!([])),
            ("generate_nfo".to_owned(), json!(false)),
            ("refresh_media_server".to_owned(), json!(false)),
            ("refresh_delay_seconds".to_owned(), json!(5)),
        ]);
    };
    let folders: &[&str] = if setting.kind == "series" {
        &SERIES_FOLDERS
    } else {
        &VOD_FOLDERS
    };
    BTreeMap::from([
        ("name".to_owned(), json!(setting.name)),
        ("type".to_owned(), json!(setting.kind)),
        ("description".to_owned(), json!(setting.description)),
        ("enabled".to_owned(), json!(setting.enabled.unwrap_or(true))),
        (
            "url_type".to_owned(),
            json!(setting.url_type.as_deref().unwrap_or("proxy")),
        ),
        ("location".to_owned(), json!(setting.location)),
        (
            "path_structure".to_owned(),
            list(setting.path_structure.as_ref(), folders),
        ),
        (
            "folder_metadata".to_owned(),
            list(setting.folder_metadata.as_ref(), &[]),
        ),
        (
            "filename_metadata".to_owned(),
            list(setting.filename_metadata.as_ref(), &[]),
        ),
        (
            "tmdb_id_format".to_owned(),
            json!(setting.tmdb_id_format.as_deref().unwrap_or("square")),
        ),
        (
            "tmdb_id_apply_to".to_owned(),
            json!(setting.tmdb_id_apply_to.as_deref().unwrap_or("episodes")),
        ),
        (
            "trash_guide_naming_enabled".to_owned(),
            json!(setting.trash_guide_naming_enabled.unwrap_or(false)),
        ),
        (
            "trash_movie_components".to_owned(),
            list(setting.trash_movie_components.as_ref(), &TRASH_COMPONENTS),
        ),
        (
            "trash_episode_components".to_owned(),
            list(setting.trash_episode_components.as_ref(), &TRASH_COMPONENTS),
        ),
        (
            "group_versions".to_owned(),
            json!(setting.group_versions.unwrap_or(true)),
        ),
        (
            "clean_special_chars".to_owned(),
            json!(setting.clean_special_chars.unwrap_or(true)),
        ),
        (
            "remove_consecutive_chars".to_owned(),
            json!(setting.remove_consecutive_chars.unwrap_or(true)),
        ),
        (
            "replace_char".to_owned(),
            json!(setting.replace_char.as_deref().unwrap_or("space")),
        ),
        (
            "name_filter_enabled".to_owned(),
            json!(setting.name_filter_enabled.unwrap_or(false)),
        ),
        (
            "name_filter_patterns".to_owned(),
            list(setting.name_filter_patterns.as_ref(), &[]),
        ),
        ("generate_nfo".to_owned(), json!(setting.generate_nfo.unwrap_or(false))),
        (
            "refresh_media_server".to_owned(),
            json!(setting.refresh_media_server.unwrap_or(false)),
        ),
        (
            "media_server_integration_id".to_owned(),
            json!(setting.media_server_integration_id.map(|id| id.to_string())),
        ),
        (
            "refresh_delay_seconds".to_owned(),
            json!(setting.refresh_delay_seconds.unwrap_or(5)),
        ),
    ])
}

/// The create page.
pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get("New Setting"),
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
    let setting = find(&user, id).await?;
    Ok(Edit {
        title: setting.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/stream-file-settings/{}", setting.id)).confirm(
                "Delete Stream File Setting",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&setting)).await?,
    }
    .render())
}

/// The form, each field sent only while it shows.
#[laravel::input]
#[validate(anyone)]
pub struct SettingForm {
    #[validate(required, max_length(255), label = "Profile Name")]
    name: String,
    #[validate(one_of(["series", "vod"]), label = "Type")]
    r#type: Option<String>,
    #[validate(max_length(255), label = "Description")]
    description: Option<String>,
    enabled: Sometimes<bool>,
    #[validate(one_of(["proxy", "original"]), label = "URL Type")]
    url_type: Sometimes<Option<String>>,
    #[validate(max_length(255), LocalDirectory, label = "Sync Location")]
    location: Sometimes<Option<String>>,
    path_structure: Sometimes<Vec<String>>,
    folder_metadata: Sometimes<Vec<String>>,
    filename_metadata: Sometimes<Vec<String>>,
    #[validate(one_of(["square", "curly"]), label = "TMDB ID format")]
    tmdb_id_format: Sometimes<Option<String>>,
    #[validate(one_of(["episodes", "series", "both"]), label = "Apply TMDB ID to")]
    tmdb_id_apply_to: Sometimes<Option<String>>,
    trash_guide_naming_enabled: Sometimes<bool>,
    trash_movie_components: Sometimes<Vec<String>>,
    trash_episode_components: Sometimes<Vec<String>>,
    group_versions: Sometimes<bool>,
    clean_special_chars: Sometimes<bool>,
    remove_consecutive_chars: Sometimes<bool>,
    #[validate(one_of(["space", "dash", "underscore", "period", "remove"]), label = "Replace with")]
    replace_char: Sometimes<Option<String>>,
    name_filter_enabled: Sometimes<bool>,
    name_filter_patterns: Sometimes<Vec<String>>,
    generate_nfo: Sometimes<bool>,
    refresh_media_server: Sometimes<bool>,
    media_server_integration_id: Sometimes<Option<Value>>,
    #[validate(min_value(0), max_value(300), label = "Delay before scan (seconds)")]
    refresh_delay_seconds: Sometimes<Option<i64>>,
}

/// A required field's message.
fn required(label: &str) -> String {
    lang::trans("The :attribute field is required.", &[("attribute", &lang::get(label))])
}

/// The columns the form saves: the fields it sent (a hidden one keeps its column).
async fn saved(user: &User, input: SettingForm) -> laravel::Result<Values> {
    let mut values = Values::new()
        .set("name", input.name.trim().to_owned())
        .set("description", input.description.filter(|text| !text.is_empty()));
    if let Sometimes::Present(enabled) = input.enabled {
        values = values.set("enabled", enabled);
        if enabled {
            let location = match &input.location {
                Sometimes::Present(location) => location.clone().filter(|path| !path.trim().is_empty()),
                Sometimes::Missing => None,
            };
            let Some(location) = location else {
                laravel::validation::invalid!(location => required("Sync Location"));
            };
            values = values.set("location", location);
        }
    }
    for (column, value) in [
        ("url_type", input.url_type),
        ("tmdb_id_format", input.tmdb_id_format),
        ("tmdb_id_apply_to", input.tmdb_id_apply_to),
        ("replace_char", input.replace_char),
    ] {
        if let Sometimes::Present(Some(value)) = value {
            values = values.set(column, value);
        }
    }
    for (column, value) in [
        ("path_structure", input.path_structure),
        ("folder_metadata", input.folder_metadata),
        ("filename_metadata", input.filename_metadata),
        ("trash_movie_components", input.trash_movie_components),
        ("trash_episode_components", input.trash_episode_components),
        ("name_filter_patterns", input.name_filter_patterns),
    ] {
        if let Sometimes::Present(items) = value {
            values = values.set(column, json!(items));
        }
    }
    for (column, value) in [
        ("trash_guide_naming_enabled", input.trash_guide_naming_enabled),
        ("group_versions", input.group_versions),
        ("clean_special_chars", input.clean_special_chars),
        ("remove_consecutive_chars", input.remove_consecutive_chars),
        ("name_filter_enabled", input.name_filter_enabled),
        ("generate_nfo", input.generate_nfo),
        ("refresh_media_server", input.refresh_media_server),
    ] {
        if let Sometimes::Present(on) = value {
            values = values.set(column, on);
        }
    }
    if let Sometimes::Present(server) = input.media_server_integration_id {
        let id = match server {
            Some(Value::Number(number)) => number.as_i64(),
            Some(Value::String(text)) => text.trim().parse().ok(),
            _ => None,
        };
        let allowed: Vec<i64> = media_servers(user)
            .await?
            .into_iter()
            .filter_map(|(id, _)| id.parse().ok())
            .collect();
        let Some(id) = id.filter(|id| allowed.contains(id)) else {
            laravel::validation::invalid!(media_server_integration_id => required("Media Server"));
        };
        values = values.set("media_server_integration_id", id);
    }
    if let Sometimes::Present(delay) = input.refresh_delay_seconds {
        values = values.set("refresh_delay_seconds", delay.unwrap_or(5) as i32);
    }
    Ok(values)
}

/// Create the setting, then on to its edit page.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<SettingForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let Some(kind) = input.r#type.clone() else {
        laravel::validation::invalid!(r#type => required("Type"));
    };
    let now = now().await?;
    let values = saved(&user, input)
        .await?
        .set("type", kind)
        .set("user_id", user.id)
        .set("created_at", now)
        .set("updated_at", now);
    let id: i64 = db::table("stream_file_settings").insert_get_id(values, "id").await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("/stream-file-settings/{id}/edit")))
}

/// Save the setting (its type stays, `disabledOn('edit')`).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SettingForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let setting = find(&user, id).await?;
    let values = saved(&user, input).await?.set("updated_at", now().await?);
    StreamFileSetting::query()
        .filter(StreamFileSetting::id.eq(setting.id))
        .update_values(values)
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// The form's values the preview is sent (lists comma-joined).
#[laravel::query]
pub struct PreviewQuery {
    r#type: Option<String>,
    location: Option<String>,
    path_structure: Option<String>,
    filename_metadata: Option<String>,
    folder_metadata: Option<String>,
    tmdb_id_format: Option<String>,
    tmdb_id_apply_to: Option<String>,
    replace_char: Option<String>,
    trash_guide_naming_enabled: Option<String>,
    trash_movie_components: Option<String>,
    trash_episode_components: Option<String>,
    group_versions: Option<String>,
}

/// A comma-joined list, else `default` when it wasn't sent (`$get(...) ?? default`).
fn picks(value: Option<&str>, default: &[&str]) -> Vec<String> {
    match value {
        Some(text) => text
            .split(',')
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        None => default.iter().map(|item| (*item).to_owned()).collect(),
    }
}

/// A sent toggle (`(bool) $get(...)`).
fn on(value: Option<&str>, default: bool) -> bool {
    value.map_or(default, |text| matches!(text, "true" | "1"))
}

/// `preg_replace('/\s+/', ' ', ...)` then `trim()`.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The trash guide's bracket of sample components (`[1080p x264 DTS HDR10]`).
fn bracket(components: &[String], sample: &[(&str, &str)]) -> Option<String> {
    let parts: Vec<&str> = sample
        .iter()
        .filter(|(name, value)| !value.is_empty() && components.iter().any(|picked| picked == name))
        .map(|(_, value)| *value)
        .collect();
    (!parts.is_empty()).then(|| format!(" [{}]", parts.join(" ")))
}

/// The path a sync would write for the example VOD (`PlaylistService::getVodExample()`).
fn vod_path(query: &PreviewQuery) -> String {
    let (title, year, group, tmdb_id) = ("John Wick Chapter 4", "2023", "4K", "603692");
    let structure = picks(query.path_structure.as_deref(), &[]);
    let filename_metadata = picks(query.filename_metadata.as_deref(), &[]);
    let folder_metadata = picks(query.folder_metadata.as_deref(), &[]);
    let has = |list: &[String], item: &str| list.iter().any(|picked| picked == item);
    let replace = query.replace_char.as_deref().or(Some("space"));
    let (open, close) = if query.tmdb_id_format.as_deref() == Some("curly") {
        ('{', '}')
    } else {
        ('[', ']')
    };

    let mut path = query.location.clone().unwrap_or_default();
    if has(&structure, "group") {
        path.push('/');
        path.push_str(&make_filesystem_safe(group, replace));
    }
    if has(&structure, "title") {
        let mut folder = make_filesystem_safe(title, replace);
        if has(&folder_metadata, "year") && !folder.contains(&format!("({year})")) {
            folder.push_str(&format!(" ({year})"));
        }
        if has(&folder_metadata, "tmdb_id") {
            folder.push_str(&format!(" {open}tmdb-{tmdb_id}{close}"));
        }
        path.push('/');
        path.push_str(&folder);
    }
    let mut filename = make_filesystem_safe(title, replace);
    if has(&filename_metadata, "year") && !filename.contains(&format!("({year})")) {
        filename.push_str(&format!(" ({year})"));
    }
    if has(&filename_metadata, "tmdb_id") {
        filename.push_str(&format!(" {open}tmdb-{tmdb_id}{close}"));
    }
    if has(&filename_metadata, "group") {
        filename.push_str(&format!(" - {}", make_filesystem_safe(group, replace)));
    }
    if on(query.trash_guide_naming_enabled.as_deref(), false) {
        let components = picks(query.trash_movie_components.as_deref(), &TRASH_COMPONENTS);
        if has(&components, "edition") {
            if on(query.group_versions.as_deref(), true) {
                filename.push_str(" {edition-Directors.Cut}");
            } else {
                filename.push_str(" Directors Cut");
            }
        }
        if let Some(bracket) = bracket(
            &components,
            &[
                ("quality", "1080p"),
                ("video", "x264"),
                ("audio", "DTS"),
                ("hdr", "HDR10"),
            ],
        ) {
            filename.push_str(&bracket);
        }
        filename = collapse(&filename);
    }
    format!("{path}/{filename}.strm")
}

/// The path a sync would write for the example episode (`PlaylistService::getEpisodeExample()`).
fn episode_path(query: &PreviewQuery) -> String {
    let (category, series, release_year, series_tmdb, episode_tmdb) =
        ("Anime", "My Hero Academia (2016)", "2016", "65930", "1176693");
    let structure = picks(query.path_structure.as_deref(), &[]);
    let filename_metadata = picks(query.filename_metadata.as_deref(), &[]);
    let has = |list: &[String], item: &str| list.iter().any(|picked| picked == item);
    let replace = query.replace_char.as_deref().or(Some("space"));
    let apply_to = query.tmdb_id_apply_to.as_deref().unwrap_or("episodes");
    let (open, close) = if query.tmdb_id_format.as_deref() == Some("curly") {
        ('{', '}')
    } else {
        ('[', ']')
    };
    let tmdb = has(&filename_metadata, "tmdb_id");

    let mut path = query.location.clone().unwrap_or_default();
    if has(&structure, "category") {
        path.push('/');
        path.push_str(category);
    }
    if has(&structure, "series") {
        let mut folder = series.to_owned();
        if !folder.contains(&format!("({release_year})")) {
            folder.push_str(&format!(" ({release_year})"));
        }
        // The example has no TVDB or IMDB id, so only the TMDB id can be added
        if tmdb && ["series", "both"].contains(&apply_to) {
            folder.push_str(&format!(" {open}tmdb-{series_tmdb}{close}"));
        }
        path.push('/');
        path.push_str(&folder);
    }
    if has(&structure, "season") {
        path.push_str("/Season 01");
    }
    let mut filename = make_filesystem_safe("S01E01 - Izuku Midoriya: Origin", replace);
    if has(&filename_metadata, "year") {
        filename.push_str(&format!(" ({release_year})"));
    }
    if tmdb && ["episodes", "both"].contains(&apply_to) {
        filename.push_str(&format!(" {open}tmdb-{episode_tmdb}{close}"));
    }
    if has(&filename_metadata, "category") {
        filename.push_str(&format!(" - {}", make_filesystem_safe(category, replace)));
    }
    if on(query.trash_guide_naming_enabled.as_deref(), false) {
        let components = picks(query.trash_episode_components.as_deref(), &TRASH_COMPONENTS);
        if let Some(bracket) = bracket(
            &components,
            &[
                ("quality", "1080p"),
                ("video", "x264"),
                ("audio", "DDP5.1"),
                ("hdr", ""),
            ],
        ) {
            filename.push_str(&bracket);
        }
        filename = collapse(&filename);
    }
    format!("{path}/{filename}.strm")
}

/// "Path Preview": the file a sync would write for an example title, as the form is set.
pub async fn preview(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<PreviewQuery>,
) -> laravel::Result<Json<PreviewPanel>> {
    access(&user)?;
    let path = if query.r#type.as_deref() == Some("vod") {
        vod_path(&query)
    } else {
        episode_path(&query)
    };
    Ok(Json(PreviewPanel {
        heading: lang::get("Path Preview"),
        notice: Some(path),
        ..PreviewPanel::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(kind: &str) -> PreviewQuery {
        PreviewQuery {
            r#type: Some(kind.to_owned()),
            location: Some("/media".to_owned()),
            path_structure: None,
            filename_metadata: None,
            folder_metadata: None,
            tmdb_id_format: None,
            tmdb_id_apply_to: None,
            replace_char: None,
            trash_guide_naming_enabled: None,
            trash_movie_components: None,
            trash_episode_components: None,
            group_versions: None,
        }
    }

    #[test]
    fn previews_a_movie_as_the_resource_does() {
        let mut movie = query("vod");
        movie.path_structure = Some("group,title".to_owned());
        movie.folder_metadata = Some("year,tmdb_id".to_owned());
        movie.filename_metadata = Some("year".to_owned());
        movie.trash_guide_naming_enabled = Some("true".to_owned());
        movie.trash_movie_components = Some("edition,quality,hdr".to_owned());
        assert_eq!(
            vod_path(&movie),
            "/media/4K/John Wick Chapter 4 (2023) [tmdb-603692]/John Wick Chapter 4 (2023) {edition-Directors.Cut} [1080p HDR10].strm"
        );
    }

    #[test]
    fn previews_an_episode_as_the_resource_does() {
        let mut episode = query("series");
        episode.path_structure = Some("category,series,season".to_owned());
        episode.filename_metadata = Some("tmdb_id,category".to_owned());
        episode.tmdb_id_format = Some("curly".to_owned());
        episode.tmdb_id_apply_to = Some("both".to_owned());
        episode.replace_char = Some("dash".to_owned());
        assert_eq!(
            episode_path(&episode),
            "/media/Anime/My Hero Academia (2016) {tmdb-65930}/Season 01/S01E01 - Izuku Midoriya- Origin {tmdb-1176693} - Anime.strm"
        );
    }
}
