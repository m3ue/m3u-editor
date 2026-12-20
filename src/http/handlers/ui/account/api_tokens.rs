//! API Tokens (`PersonalAccessTokenResource`): the user's own Sanctum tokens, created, edited
//! and deleted in dialogs. The plain-text token shows once, when it's created.

use laravel::auth::Authenticated;
use laravel::db::Values;
use laravel::model::Model;
use laravel::prelude::*;
use laravel::time::civil::Date;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use laravel_rust_wayfinder::Page;
use laravel_sanctum::{HasApiTokens, PersonalAccessToken};
use serde_json::json;

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Column, Field, Icon, Row, Table, TableQuery, Variant, persistent_toast, toast,
};
use crate::models::{OutputUser, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, php_date_format};

/// The permissions a token may hold.
const ABILITIES: [(&str, &str); 4] = [
    ("create", "Create"),
    ("view", "View"),
    ("update", "Update"),
    ("delete", "Delete"),
];

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name"];

/// The user's tokens.
#[derive(Page)]
#[page("api-tokens/Index")]
pub struct Index {
    table: Table,
}

/// `canAccess()`: the "Use Tools" permission.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_tools"), 403)
}

/// The user's tokens (`getTableQuery()`): theirs by `tokenable_id`, as the panel scoped them.
fn tokens(user: &User) -> laravel::db::Builder<PersonalAccessToken> {
    PersonalAccessToken::query().filter(
        PersonalAccessToken::tokenable_type.eq(OutputUser::META.morph) & PersonalAccessToken::tokenable_id.eq(user.id),
    )
}

/// `getForm()`, for creating and editing a token.
fn token_fields(action: Action) -> Action {
    action
        .field(
            Field::text("name", "Token Name")
                .required()
                .placeholder("Enter Token Name"),
        )
        .field(
            Field::multi_select(
                "abilities",
                "Permissions",
                ABILITIES
                    .iter()
                    .map(|(value, label)| resource::Choice::new(value, label))
                    .collect(),
            )
            .defaults(&["create", "view", "update"])
            .required(),
        )
        .field(
            Field::date("expires_at", "Expiration Date")
                .help("Select Expiration Date, or leave empty for no expiration"),
        )
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // `DateFormatService::format()`: the columns hold the editor's wall clock, read as UTC
    let formatted = |at: Option<Timestamp>, format: &str| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), format))
    };

    let (records, sort, pagination) = resource::paginate(
        tokens(&user),
        &query,
        SEARCHABLE,
        &["abilities", "last_used_at", "expires_at", "created_at", "updated_at"],
        "id",
    )
    .await?;
    let rows = records
        .into_iter()
        .map(|token| {
            let abilities = token.ability_list();
            let expires_at = token
                .expires_at
                .map(|at| at.to_zoned_datetime(TimeZone::UTC).date().to_string());
            Row::new(token.id.to_string())
                .cell("name", token.name.clone())
                .cell("abilities", json!(abilities))
                .cell("last_used_at", json!(formatted(token.last_used_at, &date_format)))
                .cell("expires_at", json!(formatted(token.expires_at, "M j, Y")))
                .cell("created_at", json!(formatted(token.created_at, &date_format)))
                .cell("updated_at", json!(formatted(token.updated_at, &date_format)))
                .value("name", token.name)
                .value("abilities", json!(abilities))
                .value("expires_at", json!(expires_at))
                .actions(&["edit", "delete"])
        })
        .collect();

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Token Name"),
            Column::badge("abilities", "Abilities").sortable(),
            Column::text("last_used_at", "Last used at").sortable(),
            Column::text("expires_at", "Expires at").sortable(),
            Column::text("created_at", "Created at").sortable().toggleable().hidden(),
            Column::text("updated_at", "Updated at").sortable().toggleable().hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            token_fields(
                Action::post("create", "Add new API Token", "/personal-access-tokens")
                    .icon(Icon::KeyRound)
                    .variant(Variant::Default)
                    .confirm(
                        "Add new API Token",
                        Some("Enter a name for the new API token, and select the permissions it should have. Permissions can be changed later."),
                        "Create Token",
                    ),
            ),
            Action::link("view_api_docs", "API Docs", "/docs/api").icon(Icon::ExternalLink),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", "/personal-access-tokens/{key}")
                .icon_only()
                .confirm(
                    "Delete",
                    Some("Are you sure you want to delete this token? This action cannot be undone."),
                    "Delete",
                ),
            token_fields(
                Action::put("edit", "Edit", "/personal-access-tokens/{key}")
                    .icon(Icon::Pencil)
                    .icon_only()
                    .confirm("Edit Personal Access Token", None, "Save changes"),
            ),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/personal-access-tokens").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No personal access tokens".to_owned(),
    };
    Ok(Index { table }.render())
}

/// A token's form.
#[laravel::input]
#[validate(anyone)]
pub struct TokenForm {
    #[validate(required, max_length(255), label = "Token Name")]
    name: String,
    #[validate(required, each(one_of(["create", "view", "update", "delete"])), label = "Permissions")]
    abilities: Vec<String>,
    expires_at: Option<String>,
}

/// The expiry picked, at midnight (`Carbon::parse()` of the picker's date), between tomorrow
/// and ten years out (the picker's `minDate()` and `maxDate()` rules).
fn expiry(input: &TokenForm, timezone: &TimeZone) -> laravel::Result<Option<Timestamp>> {
    let Some(date) = input.expires_at.as_deref().filter(|date| !date.is_empty()) else {
        return Ok(None);
    };
    let attribute = lang::get("Expiration Date");
    let Ok(picked) = date.get(..10).unwrap_or(date).parse::<Date>() else {
        laravel::validation::invalid!(expires_at => lang::trans("The :attribute field must be a valid date.", &[("attribute", &attribute)]));
    };
    let today = app_time::instant().to_zoned_datetime(timezone.clone()).date();
    let earliest = today.tomorrow().unwrap_or(today);
    let latest = today.checked_add(10.years()).unwrap_or(today);
    if picked < earliest {
        laravel::validation::invalid!(expires_at => lang::trans(
            "The :attribute field must be a date after or equal to :date.",
            &[("attribute", &attribute), ("date", &earliest.to_string())],
        ));
    }
    if picked > latest {
        laravel::validation::invalid!(expires_at => lang::trans(
            "The :attribute field must be a date before or equal to :date.",
            &[("attribute", &attribute), ("date", &latest.to_string())],
        ));
    }
    Ok(picked
        .to_datetime(laravel::time::civil::Time::midnight())
        .to_zoned_datetime(TimeZone::UTC)
        .ok()
        .map(|midnight| midnight.timestamp()))
}

/// The editor's wall clock, to the second, as a `timestamp` column holds it.
fn wall_clock(timezone: &TimeZone) -> laravel::time::civil::DateTime {
    app_time::to_second(app_time::now(timezone))
        .to_zoned_datetime(TimeZone::UTC)
        .datetime()
}

/// "Add new API Token": the token, shown once in a notification that stays up.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<TokenForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let expires_at = expiry(&input, &timezone)?;
    let owner = OutputUser::query().find(user.id).await?.or_abort(404)?;
    let token = owner
        .create_token(input.name)
        .abilities(input.abilities)
        .expires_at(expires_at)
        .await?;
    // Eloquent's timestamps, in the editor's timezone (the crate stamps UTC)
    let now = wall_clock(&timezone);
    PersonalAccessToken::query()
        .filter(PersonalAccessToken::id.eq(token.access_token.id))
        .update_values(Values::new().set("created_at", now).set("updated_at", now))
        .await?;
    persistent_toast(
        "success",
        "API Token Created",
        Some(&lang::trans(
            "Copy this token and store it in a safe place, it won't be shown again: :token",
            &[("token", &token.plain_text_token)],
        )),
    )?;
    Ok(Redirect::back())
}

/// A token of the user's, by id.
async fn find(user: &User, id: i64) -> laravel::Result<PersonalAccessToken> {
    tokens(user).find(id).await?.or_abort(404)
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<TokenForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let expires_at = expiry(&input, &timezone)?;
    let token = find(&user, id).await?;
    let abilities = serde_json::to_string(&input.abilities).unwrap_or_else(|_| "[]".to_owned());
    PersonalAccessToken::query()
        .filter(PersonalAccessToken::id.eq(token.id))
        .update_values(
            Values::new()
                .set("name", input.name)
                .set("abilities", abilities)
                .set(
                    "expires_at",
                    expires_at.map(|at| at.to_zoned_datetime(TimeZone::UTC).datetime()),
                )
                .set("updated_at", wall_clock(&timezone)),
        )
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    find(&user, id).await?.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// Delete the selected tokens (of the user's).
pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for token in tokens(&user).filter(PersonalAccessToken::id.is_in(ids)).get().await? {
        token.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
