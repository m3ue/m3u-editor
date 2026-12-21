//! The Find & Replace actions the content tables share (`FindReplaceService`): a bulk action's
//! form, a header action's (with its playlist scope), the header's undo, and the queued run.

use laravel::prelude::*;
use laravel::validation::{Rules, Sometimes};
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::{Action, Field, Icon, RegexTester, Variant, toast};
use crate::jobs::FindAndReplace;
use crate::models::{Playlist, User};
use crate::playlist::find_replace::Options;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// `FindReplaceService::getSavedPatterns()`: the user's playlists' saved rules for `target`,
/// labeled "{playlist} - {rule}".
async fn saved_patterns(user: &User, target: &str) -> laravel::Result<Vec<(String, Value)>> {
    let playlists = Playlist::query().filter(Playlist::user_id.eq(user.id)).get().await?;
    let mut patterns = Vec::new();
    for playlist in playlists {
        let Some(Value::Array(rules)) = playlist.find_replace_rules else {
            continue;
        };
        for rule in rules {
            if !rule.is_object() || rule.get("target").and_then(Value::as_str).unwrap_or("channels") != target {
                continue;
            }
            let name = rule.get("name").and_then(Value::as_str).unwrap_or("Unnamed");
            patterns.push((format!("{} - {name}", playlist.name), rule));
        }
    }
    Ok(patterns)
}

/// "Load saved pattern": picking one fills the form from it (and its column, when the form
/// has `columns`).
fn saved_pattern_field(patterns: &[(String, Value)], columns: &[(&str, &str)]) -> Option<Field> {
    if patterns.is_empty() {
        return None;
    }
    let options = patterns
        .iter()
        .enumerate()
        .map(|(index, (label, _))| (index.to_string(), label.clone()));
    let mut field =
        Field::select("saved_pattern", "Load saved pattern", options).placeholder("Select a saved pattern...");
    for (index, (_, rule)) in patterns.iter().enumerate() {
        let text = |key: &str| rule.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut values = vec![
            (
                "use_regex",
                json!(rule.get("use_regex").and_then(Value::as_bool).unwrap_or(true)),
            ),
            ("find_replace", json!(text("find_replace"))),
            ("replace_with", json!(text("replace_with"))),
        ];
        if let Some((first, _)) = columns.first() {
            let column = rule.get("column").and_then(Value::as_str).unwrap_or(first);
            values.push(("column", json!(column)));
        }
        field = field.sets_on_change(Some(json!(index.to_string())), &values);
    }
    Some(field)
}

fn use_regex_field() -> Field {
    Field::toggle("use_regex", "Use Regex")
        .on()
        .help("Use regex patterns to find and replace. If disabled, will use direct string comparison.")
}

/// The pattern (with the regex tester over `target`'s samples) and its replacement.
fn pattern_fields(action: Action, target: &str) -> Action {
    action
        .field(
            Field::text("find_replace", "Pattern to replace")
                .label_when("use_regex", false, "String to replace")
                .placeholder("^(US- |UK- |CA- )")
                .placeholder_when("use_regex", false, "US -")
                .help_when_all(
                    &[("use_regex", json!(false))],
                    "This is the string you want to find and replace.",
                )
                .help("This is the regex pattern you want to find. Make sure to use valid regex syntax.")
                .regex_tester(
                    RegexTester::new("u", target)
                        .applies(Some("replace_with"))
                        .visible_when_equals("use_regex", true),
                ),
        )
        .field(Field::text("replace_with", "Replace with (optional)").placeholder("Leave empty to remove"))
        .rules_from::<Pattern>()
}

fn column_field(label: &str, columns: &[(&str, &str)]) -> Field {
    let options = columns
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()));
    Field::select("column", label, options).default(columns[0].0)
}

/// The playlist scope of a header action: "All Sources" (`all_on` by default), else one.
fn playlist_fields(
    action: Action,
    playlists: &[(String, String)],
    all_on: bool,
    help: &str,
    playlist_help: &str,
) -> Action {
    let mut all = Field::toggle("all_playlists", "All Sources").help(help);
    if all_on {
        all = all.on();
    }
    action.field(all).field(
        Field::select("playlist", "Playlist", playlists.to_vec())
            .visible_when_equals("all_playlists", false)
            .help(playlist_help),
    )
}

/// `getBulkActionSchema()`: the bulk action, over the selected rows (with the `columns` it may
/// edit, when it edits more than one).
pub async fn bulk_action(
    user: &User,
    target: &str,
    url: &str,
    description: &str,
    columns: &[(&str, &str)],
) -> laravel::Result<Action> {
    let patterns = saved_patterns(user, target).await?;
    let mut action = Action::post("find-replace", "Find & Replace", url)
        .icon(Icon::Search)
        .confirm("Find & Replace", Some(description), "Replace now");
    if let Some(field) = saved_pattern_field(&patterns, columns) {
        action = action.field(field);
    }
    action = action.field(use_regex_field());
    if !columns.is_empty() {
        action = action.field(column_field("Column to modify", columns));
    }
    Ok(pattern_fields(action, target).rules_from::<FindReplaceForm>())
}

/// The bulk "Undo Find & Replace" (with the `columns` it may reset, when there are several).
pub fn bulk_reset_action(url: &str, description: &str, columns: &[(&str, &str)]) -> Action {
    let mut action = Action::post("find-replace-reset", "Undo Find & Replace", url)
        .icon(Icon::Undo2)
        .variant(Variant::Outline)
        .confirm("Undo Find & Replace", Some(description), "Reset now");
    if !columns.is_empty() {
        action = action.field(column_field("Column to reset", columns));
    }
    action.rules_from::<FindReplaceForm>()
}

/// `getHeaderActionSchema()`: the header action, over a playlist's rows or all of them
/// (with the `columns` it may edit, when it edits more than one).
pub async fn header_action(
    user: &User,
    target: &str,
    url: &str,
    description: &str,
    playlists: &[(String, String)],
    columns: &[(&str, &str)],
) -> laravel::Result<Action> {
    let patterns = saved_patterns(user, target).await?;
    let mut action = Action::post("find-replace", "Find & Replace", url)
        .icon(Icon::Search)
        .confirm("Find & Replace", Some(description), "Replace now");
    if let Some(field) = saved_pattern_field(&patterns, columns) {
        action = action.field(field);
    }
    action = playlist_fields(
        action,
        playlists,
        true,
        "Apply find and replace to all sources? If disabled, it will only apply to the selected source.",
        "Select the source you would like to apply changes to.",
    )
    .field(use_regex_field());
    if !columns.is_empty() {
        action = action.field(column_field("Column to modify", columns));
    }
    Ok(pattern_fields(action, target).rules_from::<FindReplaceForm>())
}

/// The Series list's header action (`ListSeries`' `find-replace`): over all the user's series,
/// else one, found as the user types at `series_url`.
pub async fn series_header_action(user: &User, url: &str, series_url: &str) -> laravel::Result<Action> {
    const COLUMNS: &[(&str, &str)] = &[("name", "Series Name"), ("genre", "Genre"), ("plot", "Plot")];
    let patterns = saved_patterns(user, "series").await?;
    let mut action = Action::post("find-replace", "Find & Replace", url)
        .icon(Icon::Search)
        .confirm(
            "Find & Replace",
            Some("Select what you would like to find and replace in your channels list."),
            "Replace now",
        );
    if let Some(field) = saved_pattern_field(&patterns, COLUMNS) {
        action = action.field(field);
    }
    action = action
        .field(
            Field::toggle("all_series", "All Series")
                .on()
                .help("Apply find and replace to all Series? If disabled, it will only apply to the selected Series."),
        )
        .field(
            Field::search_select("series", "Series", series_url, &[], std::collections::BTreeMap::new())
                .single()
                .visible_when_equals("all_series", false)
                .help("Select the Series you would like to apply changes to."),
        )
        .field(use_regex_field())
        .field(column_field("Column to modify", COLUMNS));
    Ok(pattern_fields(action, "series").rules_from::<super::series::FindReplaceForm>())
}

/// `getHeaderResetSchema()`: the header's "Undo Find & Replace".
pub fn header_reset_action(
    url: &str,
    description: &str,
    playlists: &[(String, String)],
    columns: &[(&str, &str)],
) -> Action {
    let mut action = playlist_fields(
        Action::post("find-replace-reset", "Undo Find & Replace", url)
            .icon(Icon::Undo2)
            .confirm("Undo Find & Replace", Some(description), "Reset now"),
        playlists,
        false,
        "Apply reset to all sources? If disabled, it will only apply to the selected source.",
        "Select the source you would like to apply the reset to.",
    );
    if !columns.is_empty() {
        action = action.field(column_field("Column to reset", columns));
    }
    action.rules_from::<FindReplaceForm>()
}

/// What the Find & Replace forms post: a bulk action's `keys`, or a header action's playlist
/// scope.
#[laravel::input]
#[validate(anyone)]
pub struct FindReplaceForm {
    #[serde(default)]
    pub keys: Vec<String>,
    /// Select all's rows instead (`list::Selection`).
    pub selection: Option<crate::http::handlers::ui::resource::list::Selection>,
    pub all_playlists: Option<bool>,
    #[validate(required_if(all_playlists, false).message("The :attribute field is required."), label = "Playlist")]
    pub playlist: Option<String>,
    /// Drawn only when the target has several columns.
    #[validate(required, label = "Column")]
    pub column: Sometimes<Option<String>>,
}

/// What a Find & Replace run looks for, and what it puts in its place (an undo has neither).
#[laravel::input]
#[validate(anyone, rules = Self::rules)]
pub struct Pattern {
    #[serde(default)]
    pub use_regex: bool,
    #[validate(required, label = "Pattern to replace")]
    pub find_replace: Option<String>,
    pub replace_with: Option<String>,
}

impl Pattern {
    /// The pattern is a plain string while regex is off, and its message says so.
    async fn rules(&self, _request: &Request, rules: Rules) -> laravel::Result<Rules> {
        Ok(if self.use_regex {
            rules
        } else {
            rules.label("find_replace", "String to replace")
        })
    }

    pub fn find(&self) -> String {
        self.find_replace.clone().unwrap_or_default()
    }

    pub fn replacement(&self) -> String {
        self.replace_with.clone().unwrap_or_default()
    }

    /// A run's regex switch, pattern and replacement, or an undo's (`None`): none of them.
    pub fn parts(pattern: Option<&Self>) -> (bool, String, String) {
        pattern.map_or((false, String::new(), String::new()), |pattern| {
            (pattern.use_regex, pattern.find(), pattern.replacement())
        })
    }
}

impl FindReplaceForm {
    /// The picked column, when the form drew one.
    pub fn column(&self) -> Option<String> {
        self.column.present().cloned().flatten()
    }

    /// A header action's playlist: none for "All Sources" (or a bulk action), else the user's
    /// chosen one.
    pub async fn playlist_id(&self, user: &User) -> laravel::Result<Option<i64>> {
        if !self.keys.is_empty() || self.all_playlists != Some(false) {
            return Ok(None);
        }
        let playlist_id = self.playlist.as_deref().and_then(|id| id.parse::<i64>().ok());
        let playlist = Playlist::query()
            .filter(Playlist::id.eq(playlist_id.unwrap_or_default()) & Playlist::user_id.eq(user.id))
            .first()
            .await?
            .or_abort(404)?;
        Ok(Some(playlist.id))
    }
}

/// Queues the Rust run of the editor's `job` (`GroupFindAndReplace`, ...), which notifies the
/// user when it's done.
pub async fn queue(user: &User, job: &str, options: Options) -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone_name();
    FindAndReplace {
        options,
        timezone: Some(timezone),
        context: json!({ "job": format!("App\\Jobs\\{job}"), "user_id": user.id, "notify": true, "chain": null }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Find & Replace started".
pub fn started() -> laravel::Result<()> {
    toast(
        "success",
        "Find & Replace started",
        Some(&lang::get(
            "Find & Replace working in the background. You will be notified once the process is complete.",
        )),
    )
}

/// "Find & Replace reset started".
pub fn reset_started() -> laravel::Result<()> {
    toast(
        "success",
        "Find & Replace reset started",
        Some(&lang::get(
            "Find & Replace reset working in the background. You will be notified once the process is complete.",
        )),
    )
}
