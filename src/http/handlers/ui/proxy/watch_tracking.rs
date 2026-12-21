//! Watch Tracking (`WatchHistoryIntegrationResource`): the Trakt, SIMKL and MDBList accounts
//! the server sends Playlist Auth watch progress to, with their device sign-in (a page here,
//! the panel's modal), connection test, on-demand import and export
//! (`crate::jobs::SyncWatchHistoryIntegration`), disconnect and deletes. The services' requests
//! are `crate::media::watch_history::Client`'s.

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::session::Session;
use laravel::time::Timestamp;
use laravel::validation::InvalidInput;
use laravel_http::validation::ValidAll;
use laravel_rust_wayfinder::Page;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Row, Table,
    TableFilter, Tone, Variant, persistent_toast, toast,
};
use crate::jobs::SyncWatchHistoryIntegration;
use crate::media::watch_history::{Client, DeviceAuth, DeviceAuthStatus, Error};
use crate::models::{User, WatchHistoryIntegration, WatchHistoryProvider};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// The accounts' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/watch-history-integrations", index);
    route.post("/watch-history-integrations", store);
    route.delete("/watch-history-integrations", destroy_selected);
    route.put("/watch-history-integrations/{record}", update);
    route.delete("/watch-history-integrations/{record}", destroy);
    route.put("/watch-history-integrations/{record}/flags", flags);
    route.get("/watch-history-integrations/{record}/connect", connect);
    route.post("/watch-history-integrations/{record}/connect", approve);
    route.post("/watch-history-integrations/{record}/connect/renew", renew);
    route.post("/watch-history-integrations/{record}/test", test_connection);
    route.post("/watch-history-integrations/{record}/sync", sync);
    route.post("/watch-history-integrations/{record}/disconnect", disconnect);
}

/// The pivot between accounts and the Playlist Auths whose progress they receive.
const PIVOT: &str = "playlist_auth_watch_history_integration";

const PROVIDERS: [WatchHistoryProvider; 3] = [
    WatchHistoryProvider::Trakt,
    WatchHistoryProvider::Simkl,
    WatchHistoryProvider::Mdblist,
];

const SEARCHABLE: &[&str] = &["name"];

const SORTABLE: &[&str] = &[
    "name",
    "provider",
    "enabled",
    "push_progress",
    "last_pushed_at",
    "last_synced_at",
];

/// `WatchHistoryProvider::options()`.
fn provider_options() -> Vec<(String, String)> {
    PROVIDERS
        .iter()
        .map(|provider| (provider.value().to_owned(), provider.label().to_owned()))
        .collect()
}

/// `getColor()`.
fn provider_tone(provider: WatchHistoryProvider) -> Tone {
    match provider {
        WatchHistoryProvider::Trakt => Tone::Danger,
        WatchHistoryProvider::Simkl => Tone::Info,
        WatchHistoryProvider::Mdblist => Tone::Warning,
    }
}

/// `canAccess()`.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_integrations"), 403)
}

fn owned(user: &User) -> db::Builder<WatchHistoryIntegration> {
    WatchHistoryIntegration::query().filter(WatchHistoryIntegration::user_id.eq(user.id))
}

async fn find(user: &User, id: i64) -> laravel::Result<WatchHistoryIntegration> {
    access(user)?;
    owned(user).find(id).await?.or_abort(404)
}

/// `isConnected()`.
fn is_connected(integration: &WatchHistoryIntegration) -> bool {
    integration
        .access_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
}

fn provider_label(integration: &WatchHistoryIntegration) -> &'static str {
    integration.provider_kind().map_or("", WatchHistoryProvider::label)
}

async fn client(integration: WatchHistoryIntegration) -> laravel::Result<Client> {
    let timezone = GeneralSettings::load().await?.timezone();
    Client::new(integration, timezone).or_abort(404)
}

/// The user's Playlist Auths, by name.
async fn playlist_auths(user: &User) -> laravel::Result<Vec<(i64, String)>> {
    db::table("playlist_auths")
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .get()
        .await
}

/// Each account's attached Playlist Auths, by name.
async fn attached(ids: Vec<i64>) -> laravel::Result<HashMap<i64, Vec<(i64, String)>>> {
    let rows: Vec<(i64, i64, String)> = db::table(PIVOT)
        .join(
            "playlist_auths",
            col("playlist_auths.id").eq(col(format!("{PIVOT}.playlist_auth_id"))),
        )
        .select([
            format!("{PIVOT}.watch_history_integration_id"),
            "playlist_auths.id".to_owned(),
            "playlist_auths.name".to_owned(),
        ])
        .filter(col(format!("{PIVOT}.watch_history_integration_id")).is_in(ids))
        .order_by(col("playlist_auths.name").asc())
        .get()
        .await?;
    let mut found: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    for (integration, id, name) in rows {
        found.entry(integration).or_default().push((id, name));
    }
    Ok(found)
}

/// The page.
#[derive(Page)]
#[page("watch-tracking/Index")]
pub struct Index {
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct TrackingQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    provider: Option<String>,
}

/// The Add Account and Edit forms (`form()`).
fn account_fields(action: Action, auths: &[(i64, String)], editing: bool) -> Action {
    let mut provider = Field::select("provider", "Service", provider_options()).disabled(editing);
    for choice in PROVIDERS {
        provider = provider.sets_defaults_on_change(
            Some(json!(choice.value())),
            &[("name", json!(lang::get(choice.label())))],
        );
    }
    let action = action
        .field(provider)
        .field(
            Field::text("name", "Display Name")
                .placeholder("e.g., Trakt - Living Room")
                ,
        )
        .field(
            Field::multi_select(
                "playlist_auths",
                "Playlist Auths",
                auths
                    .iter()
                    .map(|(id, name)| Choice::new(&id.to_string(), name))
                    .collect(),
            )
            .help("Watch progress from every viewer signed in with these Playlist Auths is sent to this account."),
        )
        .field(
            Field::toggle("enabled", "Enabled")
                .on()
                .help("Disable to pause this account without disconnecting it."),
        )
        .field(
            Field::toggle("push_progress", "Send watch progress")
                .on()
                .help("Mark titles watched when they are finished, and save the position when someone stops part-way. Sent about a minute after playback stops.")
                .info("Only movies and episodes with a TMDB, IMDb or TVDB id are sent. An M3U TV device signed in to the same service sends its own progress instead."),
        )
        .rules_from::<AccountInput>();
    if editing {
        action
    } else {
        action.rules_from::<NewAccount>()
    }
}

/// `syncAction()`, offering the account's own Playlist Auths.
fn sync_action(auths: &[(i64, String)], provider: &str) -> Action {
    let modes = vec![
        Choice::new("import", &lang::get("Import from the account")).description(&lang::get(
            "Adds watched titles and resume points. Local progress that is newer is kept.",
        )),
        Choice::new("export", &lang::get("Export to the account")).description(&lang::get(
            "Marks titles watched locally as watched on the account. Titles it already has are skipped. Resume points are not exported.",
        )),
        Choice::new("sync", &lang::get("Import, then export")).description(&lang::get(
            "Both of the above, so each side ends up with the other's watched titles.",
        )),
        Choice::new("replace", &lang::get("Replace local progress with the account's")).description(&lang::get(
            "Deletes this Playlist Auth's movie and episode progress, then imports. This cannot be undone.",
        )),
    ];
    Action::post("sync", "Import / Export", "/watch-history-integrations/{key}/sync")
        .icon(Icon::ArrowLeftRight)
        .confirm(
            &lang::trans("Sync with :provider", &[("provider", &provider)]),
            Some("Runs in the background; you get a notification when it finishes. Only titles in the library with a TMDB, IMDb or TVDB id are matched."),
            "Start",
        )
        .field(
            Field::select(
                "playlist_auth_id",
                "Playlist Auth",
                auths.iter().map(|(id, name)| (id.to_string(), name.clone())),
            )
            .help("Only Playlist Auths attached to this account are listed.")
            ,
        )
        .field(Field::buttons("mode", "What to do", modes).default("import"))
        .rules_from::<SyncInput>()
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TrackingQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let providers: Vec<Choice> = provider_options()
        .into_iter()
        .map(|(value, label)| Choice::new(&value, &label))
        .collect();
    let filters = vec![TableFilter::new(
        "provider",
        "Service",
        providers,
        query.provider.clone(),
    )];
    let mut builder = owned(&user);
    if let Some(provider) = filters[0].value.clone() {
        builder = builder.filter(WatchHistoryIntegration::provider.eq(provider));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("name".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Asc)),
        page: query.page,
    };
    let (integrations, sort, pagination) =
        resource::paginate(builder, &table_query, SEARCHABLE, SORTABLE, "id").await?;
    let auths = playlist_auths(&user).await?;
    let attached = attached(integrations.iter().map(|integration| integration.id).collect()).await?;
    let now = Timestamp::now();
    let ago = |at: Option<Timestamp>| at.map(|at| since(at, now, &timezone));
    let not_connected = lang::get("Not connected");

    let rows = integrations
        .into_iter()
        .map(|integration| {
            let connected = is_connected(&integration);
            let own = attached.get(&integration.id).cloned().unwrap_or_default();
            let account = if connected {
                integration
                    .account_name
                    .clone()
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| lang::get("Connected"))
            } else {
                not_connected.clone()
            };
            let mut actions = vec!["connect"];
            if connected {
                actions.extend(["test", "sync", "disconnect"]);
            }
            actions.extend(["delete", "edit"]);
            // `fillForm()`: the only attached Playlist Auth, picked
            let only = (own.len() == 1).then(|| own[0].0.to_string());
            let mut row = Row::new(integration.id.to_string())
                .cell("name", integration.name.clone())
                .cell("provider", provider_label(&integration))
                .cell("account_name", account)
                .cell("enabled", integration.enabled)
                .cell("push_progress", integration.push_progress)
                .cell("playlist_auths_count", own.len())
                .cell("last_pushed_at", json!(ago(integration.last_pushed_at)))
                .placeholder("last_pushed_at", lang::get("Never"))
                .cell("last_synced_at", json!(ago(integration.last_synced_at)))
                .placeholder("last_synced_at", lang::get("Never"))
                .value("provider", integration.provider.clone())
                .value("name", integration.name.clone())
                .value(
                    "playlist_auths",
                    json!(own.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>()),
                )
                .value("enabled", integration.enabled)
                .value("push_progress", integration.push_progress)
                .value("playlist_auth_id", json!(only))
                .value("mode", "import")
                .action(sync_action(&own, provider_label(&integration)))
                .action(disconnect_action(provider_label(&integration)))
                .actions(&actions);
            if let Some(error) = integration.last_error.clone().filter(|error| !error.is_empty()) {
                row = row.tooltip("account_name", error);
            }
            if connected {
                let mut reconnect = connect_action();
                reconnect.label = "Reconnect".to_owned();
                row = row.action(reconnect);
            }
            row
        })
        .collect();

    let mut provider_colors: Vec<(&str, Tone)> = PROVIDERS
        .iter()
        .map(|provider| (provider.label(), provider_tone(*provider)))
        .collect();
    provider_colors.push(("*", Tone::Gray));
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::badge("provider", "Service").colors(&provider_colors).sortable(),
            Column::badge("account_name", "Account").colors(&[(&not_connected, Tone::Gray), ("*", Tone::Success)]),
            Column::toggle("enabled", "Enabled", "/watch-history-integrations/{key}/flags").sortable(),
            Column::toggle(
                "push_progress",
                "Send Progress",
                "/watch-history-integrations/{key}/flags",
            )
            .sortable(),
            Column::badge("playlist_auths_count", "Playlist Auths"),
            Column::text("last_pushed_at", "Last Sent").sortable().toggleable(),
            Column::text("last_synced_at", "Last Synced").sortable().toggleable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![account_fields(
            Action::post("create", "Add Account", "/watch-history-integrations")
                .icon(Icon::Plus)
                .variant(Variant::Default),
            &auths,
            false,
        )],
        row_actions: vec![
            Action::group(
                "actions",
                "Actions",
                vec![
                    connect_action(),
                    Action::post("test", "Test Connection", "/watch-history-integrations/{key}/test")
                        .icon(Icon::Signal),
                    sync_action(&[], ""),
                    disconnect_action(""),
                    Action::delete("delete", "Delete", "/watch-history-integrations/{key}").confirm(
                        "Delete",
                        Some("Are you sure you would like to do this?"),
                        "Delete",
                    ),
                ],
            ),
            account_fields(
                Action::put("edit", "Edit", "/watch-history-integrations/{key}")
                    .icon(Icon::Pencil)
                    .icon_only(),
                &auths,
                true,
            ),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/watch-history-integrations").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters,
        empty: "No watch tracking accounts".to_owned(),
    };
    Ok(Index { table }.render())
}

/// `disconnectAction()`.
fn disconnect_action(provider: &str) -> Action {
    let description = lang::trans(
        "Signs out of :provider and stops sending progress. The Playlist Auths stay attached so you can reconnect later.",
        &[("provider", &provider)],
    );
    Action::post(
        "disconnect",
        "Disconnect",
        "/watch-history-integrations/{key}/disconnect",
    )
    .icon(Icon::Unlink)
    .variant(Variant::Destructive)
    .confirm("Disconnect", Some(&description), "Confirm")
}

fn connect_action() -> Action {
    Action::visit("connect", "Connect", "/watch-history-integrations/{key}/connect").icon(Icon::Link)
}

#[laravel::input]
#[validate(anyone)]
pub struct AccountInput {
    #[validate(required, max_length(255), label = "Display Name")]
    name: String,
    #[serde(default)]
    playlist_auths: Vec<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    push_progress: Option<bool>,
}

/// A new account's service, which an edit keeps.
#[laravel::input]
#[validate(anyone)]
pub struct NewAccount {
    #[validate(required, label = "Service")]
    provider: Option<String>,
}

/// The picked Playlist Auths, kept to the user's own.
async fn picked_auths(user: &User, picked: &[String]) -> laravel::Result<Vec<i64>> {
    let ids: Vec<i64> = picked.iter().filter_map(|id| id.parse().ok()).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    db::table("playlist_auths")
        .filter(col("user_id").eq(user.id))
        .filter(col("id").is_in(ids))
        .pluck("id")
        .await
}

/// `->relationship('playlistAuths')`'s save: the pivot synced to the picks.
async fn sync_auths(integration_id: i64, ids: &[i64], now: Timestamp) -> laravel::Result<()> {
    let mut dropped = db::table(PIVOT).filter(col("watch_history_integration_id").eq(integration_id));
    if !ids.is_empty() {
        dropped = dropped.filter(col("playlist_auth_id").is_not_in(ids.to_vec()));
    }
    dropped.delete().await?;
    let existing: Vec<i64> = db::table(PIVOT)
        .filter(col("watch_history_integration_id").eq(integration_id))
        .pluck("playlist_auth_id")
        .await?;
    for id in ids.iter().filter(|id| !existing.contains(id)) {
        db::table(PIVOT)
            .insert(
                Values::new()
                    .set("playlist_auth_id", *id)
                    .set("watch_history_integration_id", integration_id)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
    }
    Ok(())
}

/// Add Account, then straight on to signing in to it.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    ValidAll((input, new), _): ValidAll<(AccountInput, NewAccount)>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let provider = new.provider.as_deref().and_then(WatchHistoryProvider::from_value);
    let Some(provider) = provider else {
        let field = lang::get("Service");
        let mut errors = InvalidInput::new();
        errors.add(
            "provider",
            lang::trans("The selected :attribute is invalid.", &[("attribute", &field)]),
        );
        return Err(errors.into());
    };
    let auths = picked_auths(&user, &input.playlist_auths).await?;
    let now = fresh_timestamp().await?;
    let id: i64 = db::table("watch_history_integrations")
        .insert_get_id(
            Values::new()
                .set("user_id", user.id)
                .set("name", input.name.trim().to_owned())
                .set("provider", provider.value())
                .set("enabled", input.enabled.unwrap_or(true))
                .set("push_progress", input.push_progress.unwrap_or(true))
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    sync_auths(id, &auths, now).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("/watch-history-integrations/{id}/connect")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<AccountInput>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let auths = picked_auths(&user, &input.playlist_auths).await?;
    let now = fresh_timestamp().await?;
    // The service can't change once the account exists (`disabledOn('edit')`)
    let mut values = Values::new()
        .set("name", input.name.trim().to_owned())
        .set("updated_at", now);
    if let Some(enabled) = input.enabled {
        values = values.set("enabled", enabled);
    }
    if let Some(push_progress) = input.push_progress {
        values = values.set("push_progress", push_progress);
    }
    WatchHistoryIntegration::query()
        .filter(WatchHistoryIntegration::id.eq(integration.id))
        .update_values(values)
        .await?;
    sync_auths(integration.id, &auths, now).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
    push_progress: Option<bool>,
}

/// The Enabled and Send Progress switches.
pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let mut values = Values::new().set("updated_at", fresh_timestamp().await?);
    if let Some(enabled) = input.enabled {
        values = values.set("enabled", enabled);
    }
    if let Some(push_progress) = input.push_progress {
        values = values.set("push_progress", push_progress);
    }
    WatchHistoryIntegration::query()
        .filter(WatchHistoryIntegration::id.eq(integration.id))
        .update_values(values)
        .await?;
    Ok(Redirect::back())
}

/// A started sign-in, kept while the user approves it, so trying again doesn't ask the
/// service for a new code (the panel kept it in the modal's form).
#[derive(Clone, Serialize, Deserialize)]
struct PendingSignIn {
    auth: DeviceAuth,
    /// When the code expires, as a Unix timestamp.
    expires_at: i64,
}

fn session_name(id: i64) -> String {
    format!("watch_tracking.sign_in.{id}")
}

/// The sign-in page.
#[derive(Page)]
#[page("watch-tracking/Connect")]
pub struct Connect {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// `connectAction()`'s modal: a code from the service, which the user approves elsewhere.
pub async fn connect(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Response> {
    let integration = find(&user, id).await?;
    let label = provider_label(&integration);
    let now = Timestamp::now().as_second();
    let pending = session
        .get::<PendingSignIn>(&session_name(id))
        .filter(|pending| pending.expires_at > now);
    let pending = match pending {
        Some(pending) => pending,
        None => match client(integration).await?.start_device_auth().await {
            Ok(auth) => {
                let pending = PendingSignIn {
                    expires_at: now + auth.expires_in,
                    auth,
                };
                session.put(&session_name(id), &pending);
                pending
            }
            Err(Error::Remote(failure)) => {
                toast("error", "Could not start the sign-in", Some(&failure.message))?;
                return Ok(Redirect::to("/watch-history-integrations").into_response());
            }
            Err(Error::App(error)) => return Err(error),
        },
    };
    let path = format!("/watch-history-integrations/{id}/connect");
    let fields = vec![
        Field::text("user_code", "Code").copyable().disabled(true),
        Field::text("verification_url", "Link")
            .copyable()
            .disabled(true)
            .action(FieldAction::link(
                "open",
                "Open",
                pending.auth.verification_url.clone(),
                true,
            )),
    ];
    let form = Form {
        url: path.clone(),
        method: Method::Post,
        tabs: vec![FormTab {
            name: "connect".to_owned(),
            label: lang::trans("Sign in to :provider", &[("provider", &label)]),
            icon: None,
            sections: vec![
                FormSection::new(None, fields).description(
                    "Open the link on any device, sign in, and enter the code. Then come back and select \"I've approved it\".",
                ),
            ],
        }],
        values: BTreeMap::from([
            ("user_code".to_owned(), json!(pending.auth.user_code)),
            ("verification_url".to_owned(), json!(pending.auth.verification_url)),
        ]),
        submit_label: "I've approved it".to_owned(),
    };
    Ok(Connect {
        title: lang::trans("Sign in to :provider", &[("provider", &label)]),
        actions: vec![
            Action::post("renew", "Get a new code", format!("{path}/renew")).icon(Icon::RefreshCw),
            Action::visit("back", "Back to Watch Tracking", "/watch-history-integrations").icon(Icon::ArrowLeft),
        ],
        form,
    }
    .render()
    .into_response())
}

/// "I've approved it": whether the service has the approval yet.
pub async fn approve(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let label = provider_label(&integration);
    let Some(pending) = session.get::<PendingSignIn>(&session_name(id)) else {
        return Ok(Redirect::back());
    };
    let mut client = client(integration).await?;
    let status = match client
        .poll_device_auth(&pending.auth.device_code, &pending.auth.code_verifier)
        .await
    {
        Ok(status) => status,
        Err(Error::Remote(failure)) => {
            toast("error", "Sign-in failed", Some(&failure.message))?;
            return Ok(Redirect::back());
        }
        Err(Error::App(error)) => return Err(error),
    };
    match status {
        DeviceAuthStatus::Connected => {
            session.forget(&session_name(id));
            let title = lang::trans("Connected to :provider", &[("provider", &label)]);
            let body = client
                .integration()
                .account_name
                .clone()
                .filter(|name| !name.is_empty())
                .map(|account| lang::trans("Signed in as :account.", &[("account", &account)]));
            toast("success", &title, body.as_deref())?;
            Ok(Redirect::to("/watch-history-integrations"))
        }
        DeviceAuthStatus::Pending | DeviceAuthStatus::SlowDown => {
            toast(
                "warning",
                "Not approved yet",
                Some("Enter the code at the link, then try again."),
            )?;
            Ok(Redirect::back())
        }
        DeviceAuthStatus::Expired | DeviceAuthStatus::Denied => {
            session.forget(&session_name(id));
            toast(
                "danger",
                "The code expired or was declined",
                Some("Select Connect again for a new code."),
            )?;
            Ok(Redirect::to("/watch-history-integrations"))
        }
    }
}

/// A new code, dropping the one being approved.
pub async fn renew(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    find(&user, id).await?;
    session.forget(&session_name(id));
    Ok(Redirect::back())
}

/// `testConnectionAction()`.
pub async fn test_connection(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let label = provider_label(&integration);
    match client(integration).await?.test_connection().await {
        Ok(account) => toast(
            "success",
            "Connection Successful",
            Some(&lang::trans(
                "Signed in to :provider as :account.",
                &[("provider", &label), ("account", &account)],
            )),
        )?,
        Err(Error::Remote(failure)) if failure.signed_out => toast(
            "danger",
            &lang::trans(":provider sign-in is no longer valid", &[("provider", &label)]),
            Some("Select Connect to sign in again."),
        )?,
        Err(Error::Remote(failure)) => persistent_toast(
            "danger",
            &lang::trans("Could not reach :provider", &[("provider", &label)]),
            Some(&failure.message),
        )?,
        Err(Error::App(error)) => return Err(error),
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct SyncInput {
    #[validate(required, label = "Playlist Auth")]
    playlist_auth_id: String,
    #[validate(required, one_of(["import", "export", "sync", "replace"]), label = "What to do")]
    mode: String,
}

/// `syncAction()`: queued for one of the account's Playlist Auths.
pub async fn sync(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SyncInput>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let Ok(playlist_auth_id) = input.playlist_auth_id.parse::<i64>() else {
        return Ok(Redirect::back());
    };
    let attached = db::table(PIVOT)
        .filter(col("watch_history_integration_id").eq(integration.id))
        .filter(col("playlist_auth_id").eq(playlist_auth_id))
        .exists()
        .await?;
    if !attached {
        return Ok(Redirect::back());
    }
    SyncWatchHistoryIntegration::queue(integration.id, playlist_auth_id, &input.mode).await?;
    toast(
        "success",
        "Sync started",
        Some("You will get a notification when it finishes."),
    )?;
    Ok(Redirect::back())
}

/// `disconnectAction()`: revoked at the service, then signed out here.
pub async fn disconnect(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let mut client = client(integration).await?;
    client.revoke().await;
    client.disconnect().await?;
    toast("success", "Disconnected", None)?;
    Ok(Redirect::back())
}

/// Revoked at the service first (`DeleteAction::before()`), then deleted; the pivot and
/// sync states go with it.
async fn delete(integration: WatchHistoryIntegration) -> laravel::Result<()> {
    let id = integration.id;
    client(integration).await?.revoke().await;
    WatchHistoryIntegration::query()
        .filter(WatchHistoryIntegration::id.eq(id))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    delete(find(&user, id).await?).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for integration in owned(&user)
        .filter(WatchHistoryIntegration::id.is_in(ids))
        .get()
        .await?
    {
        delete(integration).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_badge_in_their_panel_colors() {
        assert_eq!(provider_tone(WatchHistoryProvider::Trakt), Tone::Danger);
        assert_eq!(provider_tone(WatchHistoryProvider::Simkl), Tone::Info);
        assert_eq!(provider_tone(WatchHistoryProvider::Mdblist), Tone::Warning);
        assert_eq!(provider_options().len(), 3);
    }
}
