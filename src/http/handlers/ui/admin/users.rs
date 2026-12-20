//! Users (`App\Filament\Resources\Users\UserResource`): the accounts besides the admins, with
//! creating, editing, notifying, impersonating and deleting them. Admins only, and gone with
//! `AUTO_LOGIN` on, where there's a single user.

use laravel::auth::{Auth, Authenticated, policy};
use laravel::db::{self, Values, col};
use laravel::hash::Password;
use laravel::model::{create, update};
use laravel::prelude::*;
use laravel::session::Session;
use laravel::time::tz::TimeZone;
use laravel_impersonate::ImpersonateManager;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::{self, Action, Column, Field, Icon, Row, Table, TableQuery, Variant, toast};
use crate::models::User;
use crate::notifications::{Notification, Status};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang};

/// `UserResource::canAccess()`.
pub struct UserPolicy;

#[policy]
impl UserPolicy {
    pub fn manage(user: &User) -> bool {
        user.is_admin && !crate::config::auto_login()
    }
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name", "email"];

/// The users.
#[derive(Page)]
#[page("users/Index")]
pub struct Index {
    table: Table,
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    user.authorize(UserPolicy::manage, ()).await?;

    let (users, sort, pagination) = resource::paginate(
        User::query().filter(User::is_admin.eq(false)),
        &query,
        SEARCHABLE,
        &[],
        "id",
    )
    .await?;
    let permissions = permission_choices();
    let rows = users
        .into_iter()
        .map(|record| {
            let names = record.permission_names();
            let labels: Vec<&str> = User::PERMISSIONS
                .iter()
                .filter(|(name, _)| names.iter().any(|held| held == name))
                .map(|(_, label)| *label)
                .collect();
            Row::new(record.id.to_string())
                .cell("name", record.name.clone())
                .cell("email", record.email.clone())
                .cell("permissions", json!(labels))
                .value("name", record.name)
                .value("email", record.email)
                .value("permissions", json!(names))
                .value("must_change_password", record.must_change_password)
                .actions(&["edit", "notify", "impersonate", "delete"])
        })
        .collect();

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Username"),
            Column::text("email", "Email address"),
            Column::badge("permissions", "Permissions"),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            notify_fields(
                Action::post("notify", "Notify All Users", "/users/notify-all")
                    .icon(Icon::BellRing)
                    .confirm("Notify All Users", None, "Submit"),
            ),
            user_fields(
                Action::post("create", "New user", "/users")
                    .icon(Icon::UserPlus)
                    .variant(Variant::Default)
                    .confirm("Create User", None, "Create"),
                &permissions,
            )
            .field(Field::password("password", "Password").generate().required()),
        ],
        row_actions: vec![
            user_fields(
                Action::put("edit", "Edit", "/users/{key}")
                    .icon(Icon::Pencil)
                    .icon_only()
                    .confirm("Edit User", None, "Save changes"),
                &permissions,
            )
            .field(Field::toggle("update_password", "Update Password"))
            .field(
                Field::password("password", "Password")
                    .generate()
                    .required()
                    .visible_when("update_password"),
            ),
            notify_fields(
                Action::post("notify", "Notify User", "/users/{key}/notify")
                    .icon(Icon::BellRing)
                    .icon_only()
                    .confirm("Notify User", None, "Submit"),
            ),
            Action::post("impersonate", "Login as this user", "/users/{key}/impersonate")
                .icon(Icon::VenetianMask)
                .icon_only(),
            Action::delete("delete", "Delete", "/users/{key}").icon_only().confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        bulk_actions: vec![
            notify_fields(
                Action::post("notify", "Notify Users", "/users/notify")
                    .icon(Icon::BellRing)
                    .confirm("Notify Users", None, "Submit"),
            ),
            Action::delete("delete", "Delete selected", "/users").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No users".to_owned(),
    };
    Ok(Index { table }.render())
}

/// The form's fields shared by creating and editing a user.
fn user_fields(action: Action, permissions: &[(String, String, Option<String>)]) -> Action {
    action
        .field(Field::text("name", "Username").required())
        .field(Field::email("email", "Email address").required())
        .field(Field::checkboxes("permissions", "Select Permissions", permissions.to_vec()).bulk_toggleable())
        .field(
            Field::toggle("must_change_password", "Force password change on next login").help(
                "When enabled, the user will be prompted to set a new password before they can use the application.",
            ),
        )
}

/// The permissions to pick from: DVR only while DVR and the proxy integration are on.
fn permission_choices() -> Vec<(String, String, Option<String>)> {
    User::PERMISSIONS
        .iter()
        .filter(|(name, _)| *name != "use_dvr" || dvr_available())
        .map(|(name, label)| {
            let description = match *name {
                "use_proxy" => "Allow this user to access proxy features and stream via the m3u-proxy server",
                "use_integrations" => "Allow this user to access media server integrations and related features",
                "use_tools" => "Allow this user to access tools like API Tokens and Post Processing",
                "use_stream_file_sync" => "Allow this user to access stream file sync features",
                "use_scrubber" => "Allow this user to access the Channel Scrubber feature",
                "view_release_logs" => "Allow this user to view release logs and the release logs page",
                "use_ai_copilot" => "Allow this user to access and use the AI Copilot chat assistant",
                _ => "Allow this user to access DVR features, manage recording rules, and view recordings",
            };
            ((*name).to_owned(), (*label).to_owned(), Some(description.to_owned()))
        })
        .collect()
}

/// `config('dvr.dvr_enabled', true) && config('proxy.proxy_integration_enabled', true)`.
fn dvr_available() -> bool {
    crate::xtream::features::dvr_enabled() && crate::xtream::features::proxy_integration_enabled()
}

/// The notification form (`getNotifySchema()`).
fn notify_fields(action: Action) -> Action {
    action
        .field(Field::text("subject", "Notification Subject").required())
        .field(Field::textarea("message", "Notification Message").required())
        .field(
            Field::select(
                "type",
                "Notification Type",
                [
                    ("info", "Info"),
                    ("success", "Success"),
                    ("warning", "Warning"),
                    ("danger", "Danger"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .default("info")
            .required(),
        )
        .field(
            Field::toggle("notify_self", "Notify Myself")
                .help("Send the notification to yourself as well (for testing purposes)"),
        )
}

#[laravel::input]
#[validate(authorize(UserPolicy::manage))]
pub struct NewUser {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, email, max_length(255), unique(User::email))]
    email: String,
    #[serde(default)]
    #[validate(each(one_of([
        "use_proxy",
        "use_integrations",
        "use_tools",
        "use_stream_file_sync",
        "use_scrubber",
        "view_release_logs",
        "use_ai_copilot",
        "use_dvr"
    ])))]
    permissions: Vec<String>,
    #[serde(default)]
    must_change_password: bool,
    #[validate(required)]
    password: Password,
}

/// Create a user.
pub async fn store(Valid(input): Valid<NewUser>) -> laravel::Result<Redirect> {
    let permissions = offered(input.permissions, &[]);
    let user = create!(User {
        name: input.name,
        email: input.email,
        avatar_url: None,
        password: &input.password,
        remember_token: None,
        app_authentication_secret: None,
        two_factor_secret: None,
        two_factor_recovery_codes: None,
        two_factor_confirmed_at: None,
        oidc_id: None,
        permissions: Some(json!(permissions)),
        must_change_password: input.must_change_password,
        is_admin: false,
        locale: None,
    })
    .await?;
    stamp(user.id, true).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authorize(UserPolicy::manage))]
pub struct UpdatedUser {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, email, max_length(255), unique(User::email, ignore = route("record")))]
    email: String,
    #[serde(default)]
    #[validate(each(one_of([
        "use_proxy",
        "use_integrations",
        "use_tools",
        "use_stream_file_sync",
        "use_scrubber",
        "view_release_logs",
        "use_ai_copilot",
        "use_dvr"
    ])))]
    permissions: Vec<String>,
    #[serde(default)]
    must_change_password: bool,
    #[serde(default)]
    update_password: bool,
    #[validate(required_if(update_password, true))]
    password: Option<Password>,
}

/// Save a user. The password only changes with "Update Password" on.
pub async fn update(Params(id): Params<i64>, Valid(input): Valid<UpdatedUser>) -> laravel::Result<Redirect> {
    let mut user = find(id).await?;
    let permissions = offered(input.permissions, &user.permission_names());
    update!(user {
        name: input.name,
        email: input.email,
        permissions: Some(json!(permissions)),
        must_change_password: input.must_change_password,
    })
    .await?;
    if input.update_password
        && let Some(password) = &input.password
    {
        update!(user { password: password }).await?;
    }
    stamp(user.id, false).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// The picked permissions, keeping DVR as it was while the form can't offer it (Filament
/// dropped it from the form, and a save would have failed its `in` rule).
fn offered(picked: Vec<String>, current: &[String]) -> Vec<String> {
    let mut permissions: Vec<String> = picked
        .into_iter()
        .filter(|name| name != "use_dvr" || dvr_available())
        .collect();
    if !dvr_available() && current.iter().any(|name| name == "use_dvr") {
        permissions.push("use_dvr".to_owned());
    }
    permissions
}

/// Eloquent's timestamps, in the editor's timezone. The model leaves them out so the
/// framework's auth writes (which stamp UTC) don't touch them.
pub(crate) async fn stamp(id: i64, created: bool) -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::to_second(app_time::now(&timezone))
        .to_zoned_datetime(TimeZone::UTC)
        .datetime();
    let mut values = Values::new().set("updated_at", now);
    if created {
        values = values.set("created_at", now);
    }
    db::table("users").filter(col("id").eq(id)).update(values).await?;
    Ok(())
}

#[laravel::input]
#[validate(authorize(UserPolicy::manage))]
pub struct Notify {
    #[validate(required, max_length(255))]
    subject: String,
    #[validate(required, max_length(255))]
    message: String,
    #[serde(rename = "type")]
    #[validate(required, one_of(["info", "success", "warning", "danger"]))]
    kind: String,
    #[serde(default)]
    notify_self: bool,
    #[serde(default)]
    keys: Vec<String>,
}

impl Notify {
    fn notification(&self) -> Notification {
        let status = match self.kind.as_str() {
            "success" => Status::Success,
            "warning" => Status::Warning,
            "danger" => Status::Danger,
            _ => Status::Info,
        };
        Notification::make()
            .status(status)
            .title(self.subject.clone())
            .body(self.message.clone())
    }

    /// "Notify Myself": a copy for the sender, to see how it looks.
    async fn copy_to(&self, sender: &User) -> laravel::Result<()> {
        if self.notify_self {
            self.notification().send_to(sender.id).await?;
        }
        Ok(())
    }
}

/// Notify one user.
pub async fn notify(
    sender: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Notify>,
) -> laravel::Result<Redirect> {
    let user = find(id).await?;
    input.notification().send_to(user.id).await?;
    input.copy_to(&sender).await?;
    toast(
        "success",
        "Notifications Sent",
        Some(&lang::trans("Sent notification to :name.", &[("name", &user.name)])),
    )?;
    Ok(Redirect::back())
}

/// Notify the selected users.
pub async fn notify_selected(sender: Authenticated<User>, Valid(input): Valid<Notify>) -> laravel::Result<Redirect> {
    let users = selected(&input.keys).await?;
    for user in &users {
        input.notification().send_to(user.id).await?;
    }
    input.copy_to(&sender).await?;
    toast(
        "success",
        "Notifications Sent",
        Some(&lang::trans(
            "Sent notification to :count users.",
            &[("count", &users.len())],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Notify All Users": every account, admins included, and the sender only with "Notify
/// Myself". The count is of those notified (PHP counted every user).
pub async fn notify_all(sender: Authenticated<User>, Valid(input): Valid<Notify>) -> laravel::Result<Redirect> {
    let mut users = User::query();
    if !input.notify_self {
        users = users.filter(User::id.ne(sender.id));
    }
    let users = users.get().await?;
    for user in &users {
        input.notification().send_to(user.id).await?;
    }
    toast(
        "success",
        "Notifications Sent",
        Some(&lang::trans(
            "Sent notification to :count users.",
            &[("count", &users.len())],
        )),
    )?;
    Ok(Redirect::back())
}

/// Sign in as the user (the Filament impersonate plugin's action), then go to the dashboard.
pub async fn impersonate(auth: Auth<User>, session: Session, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let admin = auth.user().await?.or_abort(401)?;
    admin.authorize(UserPolicy::manage, ()).await?;
    laravel::abort_if(ImpersonateManager::is_impersonating(&session), 403)?;
    let user = find(id).await?;
    ImpersonateManager::take(&auth, &session, &admin, &user).await?;
    Ok(Redirect::to("/"))
}

/// Stop impersonating, back on the Users page.
pub async fn leave(auth: Auth<User>, session: Session) -> laravel::Result<Redirect> {
    laravel::abort_if(!ImpersonateManager::is_impersonating(&session), 403)?;
    ImpersonateManager::leave(&auth, &session).await?;
    Ok(Redirect::to("/users"))
}

/// Delete a user.
pub async fn destroy(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    user.authorize(UserPolicy::manage, ()).await?;
    find(id).await?.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authorize(UserPolicy::manage))]
pub struct SelectedUsers {
    #[validate(required)]
    keys: Vec<String>,
}

/// Delete the selected users.
pub async fn destroy_selected(Valid(input): Valid<SelectedUsers>) -> laravel::Result<Redirect> {
    for user in selected(&input.keys).await? {
        user.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// A listed user: admins aren't, so they can't be reached by id.
async fn find(id: i64) -> laravel::Result<User> {
    User::query()
        .filter(User::is_admin.eq(false))
        .find(id)
        .await?
        .or_abort(404)
}

/// The listed users the keys name.
async fn selected(keys: &[String]) -> laravel::Result<Vec<User>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    User::query()
        .filter(User::is_admin.eq(false) & User::id.is_in(ids))
        .get()
        .await
}
