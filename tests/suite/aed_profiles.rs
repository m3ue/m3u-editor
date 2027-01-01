//! AED Profiles: the list with its channel counts, the create and edit form, Test Extraction,
//! Copy to User and the deletes.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn an_aed_profile_is_created_tested_copied_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    app.get("/aed-profiles/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("aed-profiles/Edit")
        .equals("form.values.title_format", "{title}")
        .equals("form.values.event_duration_minutes", 180);

    // A duration past a day is refused
    app.post("/aed-profiles")
        .acting_as(&alice)
        .json(json!({"name": "Sports", "event_duration_minutes": 2000}))
        .await
        .assert_invalid(&["event_duration_minutes"]);

    app.post("/aed-profiles")
        .acting_as(&alice)
        .json(json!({
            "name": "Sports",
            "title_regex": "^(?<title>.+?) \\d",
            "time_regex": "(?<time>\\d{1,2}:\\d{2})",
            "time_format": "H:i",
            "source_timezone": "UTC",
            "output_timezone": "UTC",
            "event_duration_minutes": 120,
            "title_format": "{title}",
        }))
        .await
        .assert_redirect();
    let profile: i64 = db::table("aed_profiles")
        .filter(col("name").eq("Sports"))
        .value("id")
        .await?
        .or_abort(404)?;

    app.get("/aed-profiles")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("aed-profiles/Index")
        .equals("table.rows.0.cells.name", "Sports")
        .equals("table.rows.0.cells.channels_count", 0)
        .equals("table.rows.0.cells.event_duration_minutes", 120)
        .equals("table.rows.0.actions", json!(["copy", "delete", "edit"]));
    app.get("/aed-profiles")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);
    app.get(format!("/aed-profiles/{profile}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    app.put(format!("/aed-profiles/{profile}"))
        .acting_as(&alice)
        .json(json!({"name": "Games", "event_duration_minutes": 90, "output_timezone": "America/New_York"}))
        .await
        .assert_redirect();
    let (name, duration, output): (String, i16, String) = db::table("aed_profiles")
        .select(["name", "event_duration_minutes", "output_timezone"])
        .filter(col("id").eq(profile))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(
        (name.as_str(), duration, output.as_str()),
        ("Games", 90, "America/New_York")
    );

    // Test Extraction reads the form's patterns, not the saved ones
    app.get(
        "/aed-profiles/test?title_regex=%5E(%3F%3Ctitle%3E.%2B%3F)%20%5Cd&samples=Lakers%20vs%20Celtics%207%3A30%0A%0A",
    )
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_json_path("summary", "1 of 1 titles matched")
    .assert_json_path("lists.0.items.0", "[Match] Lakers vs Celtics 7:30 => Lakers vs Celtics");
    app.get("/aed-profiles/test").acting_as(&alice).await.assert_json_path(
        "notice",
        "Select a group or channel, or paste titles into the box above.",
    );

    // Copy to User is for admins
    app.post(format!("/aed-profiles/{profile}/copy"))
        .acting_as(&alice)
        .json(json!({"user_ids": [bob.id.to_string()]}))
        .await
        .assert_redirect();
    let copies: Vec<i64> = db::table("aed_profiles")
        .filter(col("user_id").eq(bob.id) & col("name").eq("Games"))
        .pluck("id")
        .await?;
    assert_eq!(copies.len(), 1);

    // Refresh Games needs sports matching on
    app.post(format!("/aed-profiles/{profile}/refresh-games"))
        .acting_as(&alice)
        .await
        .assert_unprocessable();

    app.delete(format!("/aed-profiles/{profile}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.delete("/aed-profiles")
        .acting_as(&bob)
        .json(json!({"keys": [copies[0].to_string()]}))
        .await
        .assert_redirect();
    app.delete(format!("/aed-profiles/{profile}"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/aed-profiles");
    assert!(!db::table("aed_profiles").exists().await?);
    Ok(())
}

async fn setting(name: &str, payload: serde_json::Value) -> laravel::Result<()> {
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", payload),
            ],
            ["group", "name"],
            ["payload"],
        )
        .await?;
    Ok(())
}

#[laravel::test]
async fn ai_suggests_a_profile_from_sample_titles(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", true).await?;

    // Off until the Copilot is on
    app.get("/aed-profiles/create")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .missing("form.values.ai_language");
    app.post("/aed-profiles/suggest")
        .acting_as(&alice)
        .json(json!({"samples": "PPV 1: A vs B"}))
        .await
        .assert_forbidden();

    setting("copilot_enabled", json!(true)).await?;
    setting("copilot_provider", json!("anthropic")).await?;
    setting("copilot_api_key", json!("sk-test")).await?;
    app.get("/aed-profiles/create")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("form.values.ai_language", "English");

    let http = client::fake().with(
        "https://api.anthropic.com/v1/messages",
        json!({"content": [{"type": "text", "text": "```json\n{\"title_regex\":\"^PPV \\\\d+:\\\\s*(.+)$\",\"team_delimiter\":\" vs \",\"category\":\"Sport\",\"event_duration_minutes\":\"150\"}\n```"}]}),
    );
    let response = app
        .post("/aed-profiles/suggest")
        .acting_as(&alice)
        .from("/aed-profiles/create")
        .json(json!({"samples": "ESPN\nPPV 1: A vs B\n", "ai_language": "Custom", "ai_custom_language": "Danish"}))
        .await;
    response.assert_redirect();
    let page = app
        .get("/aed-profiles/create")
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia();
    page.flash("toast.message", "Suggestions applied")
        .flash("form_state.title_regex", "^PPV \\d+:\\s*(.+)$")
        .flash("form_state.team_delimiter", " vs ")
        .flash("form_state.event_duration_minutes", 150)
        .flash("form_state.no_event_format", "{channel}");
    http.assert_sent(|request| {
        let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.header("x-api-key") == Some("sk-test")
            && body["model"] == json!("claude-sonnet-4-6")
            && body["system"]
                .as_str()
                .is_some_and(|system| system.contains("human-facing text in Danish"))
            && body["messages"][0]["content"][0]["text"]
                == json!("Target output language: Danish\n\nAnalyse these channel titles:\n\nPPV 1: A vs B")
    });

    // A provider error is shown, and nothing is filled
    let _failing = client::fake().with(
        "https://api.anthropic.com/v1/messages",
        client::response()
            .json(json!({"error": {"message": "invalid x-api-key"}}))
            .status(401),
    );
    let response = app
        .post("/aed-profiles/suggest")
        .acting_as(&alice)
        .from("/aed-profiles/create")
        .json(json!({"samples": "PPV 1: A vs B", "ai_language": "English"}))
        .await;
    app.get("/aed-profiles/create")
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "AI generation failed")
        .flash("toast.description", "The AI provider answered 401: invalid x-api-key");
    Ok(())
}

/// A saved or deleted profile clears the cached guides its programmes were in, which otherwise
/// kept serving the old ones (#1930).
#[laravel::test]
async fn saving_or_deleting_a_profile_clears_the_guides_it_built(app: Application) -> laravel::Result<()> {
    let disk = laravel::storage::fake("local")?;
    let alice = user("alice@example.com", true).await?;
    let profile: i64 = db::table("aed_profiles")
        .insert_get_id(
            Values::new()
                .set("name", "Sports")
                .set("user_id", alice.id)
                .set("title_format", "ONE {title}")
                .set("event_duration_minutes", 120),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", uuid.clone())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let group: i64 = db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", "Events")
                .set("name_internal", "Events")
                .set("user_id", alice.id)
                .set("playlist_id", playlist)
                .set("aed_profile_id", profile),
            "id",
        )
        .await?;
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "QA: Köln vs Zürich")
                .set("name", "QA: Köln vs Zürich")
                .set("enabled", true)
                .set("user_id", alice.id)
                .set("playlist_id", playlist)
                .set("group_id", group)
                .set("group", "Events"),
            "id",
        )
        .await?;
    let cached = async || -> laravel::Result<usize> {
        use laravel::stream::TryStreamExt;
        Ok(disk.files("playlist-epg-files").try_collect::<Vec<_>>().await?.len())
    };

    app.get(format!("/{uuid}/epg.xml")).await.assert_ok();
    assert_eq!(cached().await?, 1, "the guide was cached");
    app.put(format!("/aed-profiles/{profile}"))
        .acting_as(&alice)
        .json(json!({"name": "Sports", "event_duration_minutes": 90, "title_format": "TWO {title}"}))
        .await
        .assert_redirect();
    assert_eq!(cached().await?, 0, "a save clears it");

    app.get(format!("/{uuid}/epg.xml")).await.assert_ok();
    assert_eq!(cached().await?, 1);
    app.delete(format!("/aed-profiles/{profile}"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/aed-profiles");
    assert_eq!(cached().await?, 0, "a delete clears it");
    Ok(())
}

// The form sends the picked group in a list, which the search took for no group (#2002)
#[laravel::test]
async fn the_channel_search_keeps_to_the_picked_group(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", true).await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let mut groups = Vec::new();
    for name in ["Sports", "News"] {
        let group: i64 = db::table("groups")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("name_internal", name)
                    .set("user_id", alice.id)
                    .set("playlist_id", playlist),
                "id",
            )
            .await?;
        db::table("channels")
            .insert(
                Values::new()
                    .set("title", format!("{name} HD"))
                    .set("name", format!("{name} HD"))
                    .set("user_id", alice.id)
                    .set("playlist_id", playlist)
                    .set("group_id", group),
            )
            .await?;
        groups.push(group);
    }

    app.get("/aed-profiles/channels?search=HD")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count(2);
    app.get(format!("/aed-profiles/channels?search=HD&group_id%5B%5D={}", groups[1]))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count(1)
        .assert_json_path("0.label", "News HD [Provider]");
    Ok(())
}
