//! AED Profiles (`AedProfileResource`): the user's Auto Event Detection profiles, which build a
//! guide for channels from their titles (or real games), with their channel and group counts,
//! Copy to User, Refresh Games and the deletes. The create and edit form, with Test Extraction,
//! is in `form`.

mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableQuery, Variant, toast,
};
use crate::models::{AedProfile, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format};
use laravel::lang;

/// The profiles' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/aed-profiles", index);
    route.post("/aed-profiles", form::store);
    route.delete("/aed-profiles", destroy_selected);
    route.get("/aed-profiles/create", form::create);
    route.get("/aed-profiles/test", form::test);
    route.post("/aed-profiles/samples", form::samples);
    route.post("/aed-profiles/suggest", form::suggest);
    route.get("/aed-profiles/channels", form::channels);
    route.get("/aed-profiles/{record}/edit", form::edit);
    route.put("/aed-profiles/{record}", form::update);
    route.delete("/aed-profiles/{record}", destroy);
    route.post("/aed-profiles/{record}/copy", copy_to_users);
    route.post("/aed-profiles/{record}/refresh-games", refresh_games);
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name"];

/// The columns the table sorts by.
const SORTABLE: &[&str] = &["name", "event_duration_minutes", "output_timezone", "created_at"];

/// The profiles.
#[derive(Page)]
#[page("aed-profiles/Index")]
pub struct Index {
    table: Table,
}

/// The user's profiles.
fn owned(user: &User) -> db::Builder<AedProfile> {
    AedProfile::query().filter(AedProfile::user_id.eq(user.id))
}

/// A profile of the user's.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<AedProfile> {
    owned(user).find(id).await?.or_abort(404)
}

/// The editor's wall clock, as the `timestamp(0)` columns hold it (read back as UTC).
pub(super) async fn now() -> laravel::Result<Timestamp> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::to_second(app_time::now(&timezone)))
}

/// Whether the Sports API is on (`SportsService::isEnabled()`).
pub(super) async fn sports_enabled() -> laravel::Result<bool> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    Ok(crate::sports::Sports::new(&settings, laravel::now().timestamp(), timezone).is_enabled())
}

#[derive(db::FromRow)]
struct Counted {
    aed_profile_id: i64,
    total: i64,
}

/// `withCount()` of the profiles' rows in `table`.
async fn counts(table: &str, ids: &[i64]) -> laravel::Result<HashMap<i64, i64>> {
    let rows: Vec<Counted> = db::table(table)
        .filter(col("aed_profile_id").is_in(ids.to_vec()))
        .group_by(["aed_profile_id"])
        .select(["aed_profile_id"])
        .add_select([col("id").count().alias("total")])
        .get()
        .await?;
    Ok(rows.into_iter().map(|row| (row.aed_profile_id, row.total)).collect())
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let (profiles, sort, pagination) = resource::paginate(owned(&user), &query, SEARCHABLE, SORTABLE, "id").await?;
    let ids: Vec<i64> = profiles.iter().map(|profile| profile.id).collect();
    let channels = counts("channels", &ids).await?;
    let groups = counts("groups", &ids).await?;
    let sports = sports_enabled().await?;
    let users = if user.is_admin {
        copy_choices(&user).await?
    } else {
        Vec::new()
    };
    let rows = profiles
        .into_iter()
        .map(|profile| {
            let count = |counts: &HashMap<i64, i64>| counts.get(&profile.id).copied().unwrap_or(0);
            // The column holds the editor's wall clock, which reads back as UTC
            let created = profile
                .created_at
                .map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format));
            let refresh = profile.sports_matching && sports;
            let mut actions = Vec::with_capacity(4);
            if user.is_admin {
                actions.push("copy");
            }
            if refresh {
                actions.push("refresh_games");
            }
            actions.extend(["delete", "edit"]);
            let mut row = Row::new(profile.id.to_string())
                .cell("name", profile.name.clone())
                .cell("channels_count", count(&channels))
                .cell("groups_count", count(&groups))
                .cell("event_duration_minutes", profile.event_duration_minutes)
                .cell("output_timezone", profile.output_timezone.clone())
                .cell("created_at", json!(created))
                .actions(&actions);
            if refresh {
                row = row.action(menu(&user, Some(&profile.name), &users));
            }
            row
        })
        .collect();

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("channels_count", "Channels").toggleable(),
            Column::text("groups_count", "Groups").toggleable(),
            Column::text("event_duration_minutes", "Duration (min)")
                .sortable()
                .toggleable(),
            Column::text("output_timezone", "Output TZ").sortable().hidden(),
            Column::text("created_at", "Created at").sortable().hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New AED profile", "/aed-profiles/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            menu(&user, None, &users),
            Action::visit("edit", "Edit", "/aed-profiles/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/aed-profiles").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No AED profiles".to_owned(),
    };
    Ok(Index { table }.render())
}

/// A row's menu: Copy to User (admins), Refresh Games (for the profile named, when it matches
/// sports games and the Sports API is on) and delete.
fn menu(user: &User, refresh: Option<&str>, users: &[Choice]) -> Action {
    let mut items = Vec::new();
    if user.is_admin {
        items.push(
            Action::post("copy", "Copy to User", "/aed-profiles/{key}/copy")
                .icon(Icon::UserPlus)
                .confirm(
                    "Copy to Users",
                    Some("Select one or more users to copy this record to."),
                    "Copy",
                )
                .field(Field::multi_select("user_ids", "Users", users.to_vec()))
                .rules_from::<CopyTargets>(),
        );
    }
    if let Some(name) = refresh {
        items.push(
            Action::post("refresh_games", "Refresh Games", "/aed-profiles/{key}/refresh-games")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Refresh Games",
                    Some(&lang::get!("Fetch \":name\" games fresh from your sports providers and rebuild the guide for every playlist using this profile. Games already refresh on their own every 15 minutes, so this is only needed when a schedule change should show up right away.", name = name)),
                    "Refresh now",
                ),
        );
    }
    items.push(Action::delete("delete", "Delete", "/aed-profiles/{key}").confirm(
        "Delete AED Profile",
        Some("Are you sure you would like to do this?"),
        "Delete",
    ));
    Action::group("menu", "Actions", items)
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    delete(find(&user, id).await?).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::to("/aed-profiles"))
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for profile in owned(&user).filter(AedProfile::id.is_in(ids)).get().await? {
        delete(profile).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The profile deleted, and the cached guides its programmes were in cleared (`AedProfile`'s
/// `deleting` and `deleted` hooks, #1930).
async fn delete(profile: AedProfile) -> laravel::Result<()> {
    let cached = crate::playlist::output::epg::aed_profile_cache_targets(profile.id).await?;
    profile.delete().await?;
    cached.clear().await
}

#[laravel::input]
#[validate(anyone)]
pub struct CopyTargets {
    #[validate(required, label = "Users")]
    user_ids: Vec<String>,
}

/// `CopyToUserAction`: a copy of the profile for each picked user (admins only).
pub async fn copy_to_users(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CopyTargets>,
) -> laravel::Result<Redirect> {
    laravel::abort_if(!user.is_admin, 403)?;
    let profile = find(&user, id).await?;
    let now = now().await?;
    let mut copied = 0;
    for target in input.user_ids.iter().filter_map(|id| id.parse::<i64>().ok()) {
        if User::query().find(target).await?.is_none() {
            continue;
        }
        db::table("aed_profiles")
            .insert(
                form::replica(&profile)
                    .set("user_id", target)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
        copied += 1;
    }
    let body = if copied == 1 {
        lang::get!("Copied to 1 user.")
    } else {
        lang::get!("Copied to :count users.", count = copied.to_string())
    };
    toast("success", "Copied successfully", Some(&body))?;
    Ok(Redirect::back())
}

/// "Refresh Games": the profile's games refetched in the background, once every two minutes.
pub async fn refresh_games(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Redirect> {
    let profile = find(&user, id).await?;
    laravel::abort_if(!(profile.sports_matching && sports_enabled().await?), 422)?;
    // A forced refresh refetches every league's games, so one per profile every couple of
    // minutes is plenty (`RateLimiter::hit($key, 120)`)
    let key = format!("sports-aed-refresh:{}", profile.id);
    if !crate::support::php_cache::add_number(&key, 1, 120).await {
        toast("warning", "Games were just refreshed", None)?;
        return Ok(Redirect::back());
    }
    crate::jobs::RefreshSportsAedProfile::queue_forced(profile.id).await?;
    toast(
        "success",
        "Refreshing games",
        Some(&lang::get!(
            "Games are being fetched in the background. The guide rebuilds the next time it is requested after that."
        )),
    )?;
    Ok(Redirect::back())
}

/// The users a profile can be copied to: everyone but the user.
async fn copy_choices(user: &User) -> laravel::Result<Vec<Choice>> {
    Ok(User::query()
        .filter(User::id.ne(user.id))
        .order_by(col("name").asc())
        .get()
        .await?
        .into_iter()
        .map(|other| Choice::new(&other.id.to_string(), &other.name))
        .collect())
}
