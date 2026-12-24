//! An EPG's create and edit form: saving it (with the model's hooks), and its SchedulesDirect
//! account calls (the connection test, the lineup search, and the lineups taken off the
//! account).

use std::sync::{Arc, Mutex};

use app::jobs::ProcessEpgImport;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client::{self, FakeHandler, Request};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const API: &str = "https://json.schedulesdirect.org/20141201";

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn epg(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn column<T: laravel::db::Decode + Send + 'static>(epg_id: i64, name: &str) -> laravel::Result<T> {
    db::table("epgs")
        .filter(col("id").eq(epg_id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

async fn is_null(epg_id: i64, name: &str) -> laravel::Result<bool> {
    Ok(db::table("epgs")
        .filter(col("id").eq(epg_id) & col(name).is_null())
        .count()
        .await?
        == 1)
}

/// The edit page a test's redirect goes back to, with the toast it flashed.
async fn toast_after(
    app: &Application,
    user: &User,
    epg_id: i64,
    response: &laravel::testing::TestResponse,
) -> laravel::inertia::AssertablePage {
    response.assert_redirect();
    app.get(format!("/epgs/{epg_id}/edit"))
        .acting_as(user)
        .with_cookies_from(response)
        .await
        .assert_ok()
        .assert_inertia()
}

#[laravel::test]
async fn creating_an_epg_queues_its_first_import(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;

    app.get("/epgs/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epgs/Edit")
        .equals("form.url", "/epgs")
        .equals("form.values.source_type", "url")
        .equals("form.values.auto_sync", true)
        .equals("form.values.sd_country", "USA");

    app.post("/epgs")
        .acting_as(&alice)
        .json(json!({"name": "", "source_type": "url", "user_agent": "Agent"}))
        .await
        .assert_invalid(&["name"]);
    // A file, URL or path EPG needs one or the other
    app.post("/epgs")
        .acting_as(&alice)
        .json(json!({"name": "Guide", "source_type": "url", "user_agent": "Agent"}))
        .await
        .assert_invalid(&["url"]);

    let response = app
        .post("/epgs")
        .acting_as(&alice)
        .json(json!({
            "name": "Guide",
            "source_type": "url",
            "url": "http://guide.example.test/epg.xml",
            "user_agent": "Agent",
            "auto_sync": true,
            "sync_interval": "",
            "preferred_local": "en",
        }))
        .await;
    let id: i64 = db::table("epgs")
        .filter(col("user_id").eq(alice.id))
        .value("id")
        .await?
        .or_abort(404)?;
    response.assert_redirect_to(format!("/epgs/{id}/edit"));
    assert_eq!(column::<String>(id, "sync_interval").await?, "0 */6 * * *");
    assert_eq!(column::<String>(id, "preferred_local").await?, "en");
    assert!(!is_null(id, "uuid").await?);
    queue.assert_pushed_where::<ProcessEpgImport>(|job| job.epg_id == id && !job.force);

    app.get(format!("/epgs/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epgs/Edit")
        .equals("form.url", format!("/epgs/{id}"))
        .equals("form.values.url", "http://guide.example.test/epg.xml");
    Ok(())
}

#[laravel::test]
async fn saving_applies_the_models_hooks(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new()
            .set("source_type", "schedules_direct")
            .set("sd_username", "viewer")
            .set("sd_password", "old")
            .set("sd_auth_blocked_code", 4003)
            .set("sd_auth_blocked_message", "Rejected")
            .set("sd_metadata", json!({"enabled": false, "other": 1})),
    )
    .await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let custom = playlist(&alice, "Custom", Values::new()).await?;
    let others = playlist(&bob, "Bob's", Values::new()).await?;
    for (name, playlist_id) in [
        ("Guide -> Provider mapping", Some(provider)),
        ("My own name", Some(custom)),
        ("Guide custom channel mapping", None),
    ] {
        db::table("epg_maps")
            .insert(
                Values::new()
                    .set("name", name)
                    .set("uuid", laravel::str::uuid())
                    .set("epg_id", guide)
                    .set("playlist_id", playlist_id)
                    .set("user_id", alice.id),
            )
            .await?;
    }

    app.put(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .json(json!({"name": "Guide", "playlist_id": others.to_string(), "sync_interval": "nope"}))
        .await
        .assert_invalid(&["sync_interval"]);
    app.put(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .json(json!({"name": "Guide", "playlist_id": others.to_string()}))
        .await
        .assert_invalid(&["playlist_id"]);

    app.put(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({
            "name": "Listings",
            "sd_username": "viewer",
            "sd_password": "new",
            "sd_country": "CAN",
            "sd_postal_code": "K1A 0B1",
            "sd_lineup_ids": ["CAN-A"],
            "sd_days_to_import": 5,
            "sd_metadata_enabled": true,
            "auto_sync": true,
            "sync_interval": "0 3 * * *",
        }))
        .await
        .assert_redirect_to(format!("/epgs/{guide}/edit"));

    assert_eq!(column::<String>(guide, "name").await?, "Listings");
    assert_eq!(column::<String>(guide, "sd_country").await?, "CAN");
    assert_eq!(column::<i64>(guide, "sd_days_to_import").await?, 5);
    assert_eq!(column::<Value>(guide, "sd_lineup_ids").await?, json!(["CAN-A"]));
    assert_eq!(
        column::<Value>(guide, "sd_metadata").await?,
        json!({"enabled": true, "other": 1})
    );
    // New credentials lift the recorded rejection
    assert!(is_null(guide, "sd_auth_blocked_code").await?);
    assert!(is_null(guide, "sd_auth_blocked_message").await?);
    // Generated map names follow the rename, a custom one stays
    let names: Vec<String> = db::table("epg_maps")
        .filter(col("epg_id").eq(guide))
        .order_by(col("id").asc())
        .pluck("name")
        .await?;
    assert_eq!(
        names,
        [
            "Listings -> Provider mapping",
            "My own name",
            "Listings custom channel mapping"
        ]
    );
    Ok(())
}

/// A fake SchedulesDirect: its logins, a postal code's headends, and the account's lineups.
#[derive(Default)]
struct Account {
    lineups: Vec<String>,
    removed: Vec<String>,
}

impl Account {
    fn respond(&mut self, request: &Request) -> FakeHandler {
        let endpoint = request.url().trim_start_matches(API).to_owned();
        let body = if endpoint == "/token" {
            if request.data()["password"] == json!(app::support::hash::sha1("wrong")) {
                json!({"code": 4003, "response": "INVALID_USER", "message": "Invalid user"})
            } else {
                json!({"code": 0, "token": "form-token", "tokenExpires": 4_102_444_800_i64})
            }
        } else if request.header("token") != Some("form-token") {
            return client::response()
                .status(403)
                .json(json!({"response": "TOKEN_MISSING", "code": 1004, "message": "Token required"}))
                .into();
        } else if endpoint.starts_with("/headends?") {
            json!([
                {"transport": "Cable", "lineups": [{"lineup": "USA-A", "name": "Comcast"}, {"lineup": "USA-B", "name": "Spectrum"}]},
                {"transport": "Antenna", "lineups": [{"lineup": "USA-OTA", "name": "Local Over the Air"}]},
            ])
        } else if endpoint == "/lineups" {
            json!({"code": 0, "lineups": self.lineups.iter().map(|id| json!({"lineup": id, "name": format!("Name {id}"), "transport": "Cable"})).collect::<Vec<_>>()})
        } else if let Some(id) = endpoint.strip_prefix("/lineups/") {
            self.removed.push(id.to_owned());
            json!({"code": 0})
        } else {
            json!({"code": 0})
        };
        client::response().json(body).into()
    }
}

#[laravel::test]
async fn the_schedules_direct_buttons_use_the_forms_account(app: Application) -> laravel::Result<()> {
    let account = Arc::new(Mutex::new(Account::default()));
    let answering = account.clone();
    let _http = client::fake()
        .with("json.schedulesdirect.org/*", move |request: &Request| {
            answering.lock().unwrap().respond(request)
        })
        .prevent_stray_requests();
    let alice = user("alice@example.com").await?;
    // Unique per run, since form logins are cached by their credentials
    let username = format!("{}@example.test", laravel::str::uuid());
    let guide = epg(&alice, "Guide", Values::new().set("source_type", "schedules_direct")).await?;

    let response = app
        .post(format!("/epgs/{guide}/test-sd"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({"sd_username": username}))
        .await;
    toast_after(&app, &alice, guide, &response)
        .await
        .flash("toast.message", "Missing credentials");

    let response = app
        .post(format!("/epgs/{guide}/test-sd"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({"sd_username": format!("other-{username}"), "sd_password": "wrong"}))
        .await;
    toast_after(&app, &alice, guide, &response)
        .await
        .flash("toast.message", "Connection failed")
        .flash(
            "toast.description",
            "SchedulesDirect rejected the username or password. Update the credentials to resume syncing.",
        );
    // A form's failed login records nothing on the EPG
    assert!(is_null(guide, "sd_auth_blocked_code").await?);

    let response = app
        .post(format!("/epgs/{guide}/test-sd"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({"sd_username": username, "sd_password": "secret"}))
        .await;
    toast_after(&app, &alice, guide, &response)
        .await
        .flash("toast.message", "Connection successful!");

    // The lineup search, posted as the select sends it (each field a list)
    let found: Value = app
        .post(format!("/epgs/{guide}/sd-lineups"))
        .acting_as(&alice)
        .json(json!({
            "search": "spec",
            "sd_country": ["USA"],
            "sd_postal_code": ["10001"],
            "sd_username": [username],
            "sd_password": ["secret"],
        }))
        .await
        .assert_ok()
        .json();
    assert_eq!(
        found,
        json!([{"value": "USA-B", "label": "Spectrum - USA-B (Cable)", "description": null, "icon": null}])
    );

    let response = app
        .post(format!("/epgs/{guide}/browse-sd-lineups"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({"sd_country": "USA", "sd_postal_code": "10001", "sd_username": username, "sd_password": "secret"}))
        .await;
    toast_after(&app, &alice, guide, &response)
        .await
        .flash("toast.message", "Found 3 available lineups")
        .flash("toast.persistent", true);
    Ok(())
}

#[laravel::test]
async fn lineups_come_off_the_account_unless_another_epg_uses_them(app: Application) -> laravel::Result<()> {
    let account = Arc::new(Mutex::new(Account {
        lineups: vec!["USA-A".into(), "USA-B".into()],
        ..Account::default()
    }));
    let answering = account.clone();
    let _http = client::fake()
        .with("json.schedulesdirect.org/*", move |request: &Request| {
            answering.lock().unwrap().respond(request)
        })
        .prevent_stray_requests();
    let alice = user("alice@example.com").await?;
    let username = format!("{}@example.test", laravel::str::uuid());
    let sd = |lineups: Value| {
        Values::new()
            .set("source_type", "schedules_direct")
            .set("sd_username", username.as_str())
            .set("sd_password", "secret")
            .set("sd_lineup_ids", lineups)
    };
    let guide = epg(&alice, "Guide", sd(json!(["USA-A", "USA-B"]))).await?;
    epg(&alice, "Sibling", sd(json!(["USA-B"]))).await?;

    let options: Value = app
        .get(format!("/epgs/{guide}/sd-account-lineups"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(options[0]["label"], "Name USA-A - USA-A (Cable)");

    app.post(format!("/epgs/{guide}/manage-sd-lineups"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({"lineup_to_remove": "USA-B"}))
        .await
        .assert_redirect_to(format!("/epgs/{guide}/edit"));
    assert_eq!(account.lock().unwrap().removed, ["USA-B"]);

    // Deleting removes only the lineups no other EPG of the account uses
    app.delete(format!("/epgs/{guide}?to=index"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}/edit"))
        .json(json!({"delete_sd_lineup": true}))
        .await
        .assert_redirect_to("/epgs");
    assert_eq!(account.lock().unwrap().removed, ["USA-B", "USA-A"]);
    assert_eq!(db::table("epgs").filter(col("id").eq(guide)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn an_edit_page_draws_its_types_sections(app: Application) -> laravel::Result<()> {
    let account = Arc::new(Mutex::new(Account::default()));
    let answering = account.clone();
    let _http = client::fake()
        .with("json.schedulesdirect.org/*", move |request: &Request| {
            answering.lock().unwrap().respond(request)
        })
        .prevent_stray_requests();
    let alice = user("alice@example.com").await?;
    let username = format!("{}@example.test", laravel::str::uuid());
    let listings = epg(
        &alice,
        "Listings",
        Values::new()
            .set("source_type", "schedules_direct")
            .set("sd_username", username.as_str())
            .set("sd_password", "secret")
            .set("sd_country", "USA")
            .set("sd_postal_code", "10001")
            .set("sd_lineup_ids", json!(["USA-A"])),
    )
    .await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new().set("url", "http://guide.example.test/epg.xml"),
    )
    .await?;

    // The second visit reuses the cached login, still sending its token
    for _ in 0..2 {
        app.get(format!("/epgs/{listings}/edit"))
            .acting_as(&alice)
            .await
            .assert_ok()
            .assert_inertia()
            .equals("form.tabs.0.sections.1.label", "SchedulesDirect Configuration")
            .equals("form.tabs.0.sections.2.label", "Scheduling")
            .equals(
                "form.tabs.0.sections.1.fields.4.input.labels.USA-A",
                "Comcast - USA-A (Cable)",
            );
    }
    app.get(format!("/epgs/{guide}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.tabs.0.sections.1.label", "XMLTV File, URL or Path")
        .equals("form.tabs.0.sections.2.label", "Provider")
        .equals("form.tabs.0.sections.3.label", "Scheduling");
    Ok(())
}

#[laravel::test]
async fn only_an_admin_enters_a_local_path(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<ProcessEpgImport>();
    let file = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    std::fs::write(&file, "<tv/>")?;
    let path = file.display().to_string();
    let form = json!({"name": "Local", "source_type": "url", "url": path, "user_agent": "Agent"});

    let alice = user("alice@example.com").await?;
    app.post("/epgs")
        .acting_as(&alice)
        .json(form.clone())
        .await
        .assert_invalid(&["url"]);
    assert_eq!(db::table("epgs").filter(col("user_id").eq(alice.id)).count().await?, 0);
    // Nor onto an EPG of theirs
    let guide = epg(
        &alice,
        "Guide",
        Values::new().set("url", "http://guide.example.test/epg.xml"),
    )
    .await?;
    app.put(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .json(json!({"url": path}))
        .await
        .assert_invalid(&["url"]);
    assert_eq!(
        column::<String>(guide, "url").await?,
        "http://guide.example.test/epg.xml"
    );

    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    let admin = User::query().find(alice.id).await?.or_abort(404)?;
    app.post("/epgs").acting_as(&admin).json(form).await.assert_redirect();
    assert_eq!(
        db::table("epgs")
            .filter(col("user_id").eq(alice.id) & col("url").eq(path.as_str()))
            .count()
            .await?,
        1
    );

    std::fs::remove_file(file)?;
    Ok(())
}
