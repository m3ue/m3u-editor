//! Plugins installed from an uploaded zip or a GitHub repository: reviewed first, trusted by the
//! admin who installs them, updated through another review, uninstalled with or without their
//! data, and the starter plugin Create Plugin makes, which installs and runs as it is.

use std::io::Write;
use std::path::PathBuf;

use app::models::{ExtensionPlugin, PluginInstallReview, User};
use app::plugins::{installs, manager, official};
use laravel::db::{self, Values, col};
use laravel::http::client::{self, Attachment};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const REPO: &str = "someone/sample-plugin";

async fn admin() -> laravel::Result<User> {
    let id = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "admin")
                .set("email", "admin@example.com")
                .set("password", "unused")
                .set("is_admin", true),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn zipped(files: &[(&str, &str)]) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buffer);
    for (name, contents) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(contents.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    buffer.into_inner()
}

fn manifest(id: &str, version: &str, permissions: &[&str]) -> Value {
    // Its action needs `queue_jobs`
    let permissions: Vec<&str> = permissions.iter().copied().chain(["queue_jobs"]).collect();
    json!({
        "id": id, "name": "Sample", "version": version, "api_version": "2.1.0", "entrypoint": "plugin.js",
        // Only a claim: updates come from where it was downloaded
        "repository": "m3ue/tv-logos-plugin",
        "permissions": permissions, "actions": [{"id": "go", "label": "Go"}],
        "settings": [{"id": "color", "label": "Color", "type": "text"}],
    })
}

fn archive(id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    zipped(&[
        ("plugin.json", &manifest(id, version, permissions).to_string()),
        (
            "plugin.js",
            "export function runAction(a, b, ctx) { return ctx.success('ran'); }",
        ),
    ])
}

/// The plugin's folder, gone before and after the test.
struct Folder(PathBuf);

impl Folder {
    fn new(id: &str) -> Self {
        let folder = Self(app::support::version::base_path().join("plugins").join(id));
        let _ = std::fs::remove_dir_all(&folder.0);
        folder
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn review(id: i64) -> laravel::Result<PluginInstallReview> {
    PluginInstallReview::query()
        .filter(PluginInstallReview::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

async fn latest_review() -> laravel::Result<PluginInstallReview> {
    PluginInstallReview::query()
        .order_by(PluginInstallReview::id.desc())
        .first()
        .await?
        .or_abort(404)
}

async fn plugin(id: &str) -> laravel::Result<ExtensionPlugin> {
    installs::existing(id).await?.or_abort(404)
}

fn github(id: &str, version: &str, permissions: &[&str]) -> client::HttpFake {
    let tag = format!("v{version}");
    let zip = archive(id, version, permissions);
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{id}-{tag}.zip");
    client::fake()
        .with(
            &format!("api.github.com/repos/{REPO}/releases*"),
            json!([{
                "tag_name": tag, "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
                "assets": [{
                    "name": format!("{id}-{tag}.zip"), "browser_download_url": url,
                    "digest": format!("sha256:{}", hex::encode(Sha256::digest(&zip))),
                }],
            }]),
        )
        .with(
            &format!("raw.githubusercontent.com/{REPO}/{tag}/plugin.json"),
            manifest(id, version, permissions),
        )
        .with(
            &format!("github.com/{REPO}/releases/download/*"),
            client::response().body(zip),
        )
}

#[laravel::test]
async fn an_uploaded_plugin_waits_for_its_review(app: Application) -> laravel::Result<()> {
    let folder = Folder::new("sample-upload");
    let admin = admin().await?;
    let upload = async |bytes: Vec<u8>| {
        app.post("/plugin-install-reviews/upload")
            .acting_as(&admin)
            .attach("archive", Attachment::from_data(bytes, "sample.zip"))
            .await
    };

    // Not a plugin at all: nothing to review
    for bytes in [
        b"not a zip".to_vec(),
        zipped(&[("readme.txt", "hi")]),
        zipped(&[("../plugin.json", "{}")]),
    ] {
        upload(bytes).await.assert_invalid(&["archive"]);
    }
    assert_eq!(PluginInstallReview::query().count().await?, 0);

    // A plugin that can't run here is shown with what's wrong, and can't be installed
    upload(archive("sample-upload", "1.0.0", &["everything"]))
        .await
        .assert_redirect();
    let broken = latest_review().await?;
    let page = app
        .get(format!("/plugin-install-reviews/{}", broken.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("review.problems.0", "Unknown permission [everything]")
        .equals("actions.0.name", "discard");
    app.post(format!("/plugin-install-reviews/{}/install", broken.id))
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert!(!folder.0.exists());

    // A good one takes the broken one's place, and only its approval puts it in the folder
    upload(archive("sample-upload", "1.0.0", &["db_read"]))
        .await
        .assert_redirect();
    let waiting = latest_review().await?;
    assert_eq!(review(broken.id).await?.status, "discarded");
    assert!(!folder.0.exists());
    assert!(installs::existing("sample-upload").await?.is_none());
    app.get(format!("/plugin-install-reviews/{}", waiting.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("actions.0.name", "install")
        .equals("review.permissions.0.name", "db_read");
    let archive_path = app::support::storage::local_disk().join(waiting.archive_path.clone().unwrap());
    assert!(archive_path.is_file());
    app.post(format!("/plugin-install-reviews/{}/install", waiting.id))
        .acting_as(&admin)
        .json(json!({"enable": true}))
        .await
        .assert_redirect();
    let installed = plugin("sample-upload").await?;
    assert_eq!(installed.source_type, "uploaded_archive");
    assert!(installed.can_run());
    assert!(folder.0.join("plugin.js").is_file());
    assert!(!archive_path.exists());
    assert_eq!(review(waiting.id).await?.status, "installed");
    // Approved once
    assert!(installs::approve(&waiting, admin.id, false).await.is_err());

    // Uninstalling keeps its data, which installing it again finds
    db::table("extension_plugins")
        .filter(col("id").eq(installed.id))
        .update(Values::new().set("settings", json!({"color": "red"})))
        .await?;
    app.post(format!("/plugins/{}/uninstall", installed.id))
        .acting_as(&admin)
        .json(json!({"purge": false}))
        .await
        .assert_redirect();
    assert!(!folder.0.exists());
    let kept = plugin("sample-upload").await?;
    assert_eq!(
        (kept.id, kept.path.as_deref(), kept.enabled),
        (installed.id, None, false)
    );
    let again = installs::stage_upload(archive("sample-upload", "1.0.1", &[]), "sample.zip", admin.id).await?;
    let again = installs::approve(&review(again).await?, admin.id, false).await?;
    assert_eq!(again.settings, Some(json!({"color": "red"})));

    // Unless its data is deleted too, once no run of it is going
    let run = manager::queue_run(
        &again,
        manager::Kind::Action("go".into()),
        json!({}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    let run_is = async |status: &str| {
        db::table("extension_plugin_runs")
            .filter(col("id").eq(run))
            .update(Values::new().set("status", status))
            .await
    };
    run_is("running").await?;
    assert!(installs::uninstall(&again, true).await.is_err());
    assert!(folder.0.exists());
    run_is("completed").await?;
    let data = app::support::storage::local_disk().join("plugin-data/sample-upload");
    std::fs::create_dir_all(&data)?;
    installs::uninstall(&again, true).await?;
    assert!(!folder.0.exists() && !data.exists());
    assert!(installs::existing("sample-upload").await?.is_none());
    Ok(())
}

#[laravel::test]
async fn a_github_plugin_updates_through_another_review(app: Application) -> laravel::Result<()> {
    let folder = Folder::new("sample-github");
    let admin = admin().await?;
    {
        let _http = github("sample-github", "1.0.0", &["db_read"]);
        app.post("/plugin-install-reviews/github")
            .acting_as(&admin)
            .json(json!({"repository": format!("https://github.com/{REPO}")}))
            .await
            .assert_redirect();
    }
    let first = latest_review().await?;
    assert_eq!(
        (first.source_origin.as_deref(), first.tag().as_deref()),
        (Some(REPO), Some("v1.0.0"))
    );
    let installed = installs::approve(&first, admin.id, true).await?;
    assert_eq!(installed.repository.as_deref(), Some(REPO));
    // Reading its files again doesn't hand its updates to the repository it claims
    let installed = manager::validate(&installed).await?;
    assert_eq!(installed.repository.as_deref(), Some(REPO));
    assert_eq!(
        manager::register(&folder.0, "local_directory").await?.source_type,
        "github_release"
    );

    let _http = github("sample-github", "1.1.0", &["db_read", "network_egress"]);
    official::check_for_update(&installed).await?;
    app.get(format!("/plugins/{}", installed.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("actions.0.label", "Update to 1.1.0");
    app.get("/plugins-dashboard")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("updates.0.badge", "v1.1.0");
    app.post(format!("/plugins/{}/install", installed.id))
        .acting_as(&admin)
        .await
        .assert_redirect();
    // Still the old version, until the new permission is seen and approved
    assert_eq!(plugin("sample-github").await?.version.as_deref(), Some("1.0.0"));
    let update = latest_review().await?;
    app.get(format!("/plugin-install-reviews/{}", update.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("review.installed_version", "1.0.0")
        .equals("review.new_permissions", json!(["network_egress"]));
    let updated = installs::approve(&update, admin.id, true).await?;
    assert_eq!(updated.version.as_deref(), Some("1.1.0"));
    assert!(updated.can_run() && !updated.has_update_available());

    // A release of some other plugin isn't this one's update
    drop(_http);
    let _http = github("sample-other", "2.0.0", &[]);
    assert!(
        installs::stage_release(REPO, Some("sample-github"), admin.id)
            .await
            .is_err()
    );
    Ok(())
}

#[laravel::test]
async fn an_approval_says_whether_the_plugin_is_on(app: Application) -> laravel::Result<()> {
    let _folder = Folder::new("sample-toggle");
    let admin = admin().await?;
    let stage = async || {
        let id = installs::stage_upload(archive("sample-toggle", "1.0.0", &[]), "sample.zip", admin.id).await?;
        review(id).await
    };
    assert!(installs::approve(&stage().await?, admin.id, true).await?.enabled);
    // The same files again, which stay trusted
    assert!(!installs::approve(&stage().await?, admin.id, false).await?.enabled);

    // An approval the app stopped in the middle of can be made again, once it can't be running
    let cut_short = stage().await?;
    let approved = async |minutes: i64| {
        db::table("plugin_install_reviews")
            .filter(col("id").eq(cut_short.id))
            .update(
                Values::new()
                    .set("status", "approved")
                    .set("updated_at", laravel::now() - minutes.minutes()),
            )
            .await
    };
    for (minutes, action) in [(1, json!([])), (11, json!("install"))] {
        approved(minutes).await?;
        let page = app
            .get(format!("/plugin-install-reviews/{}", cut_short.id))
            .acting_as(&admin)
            .await
            .assert_ok()
            .assert_inertia();
        if action.is_string() {
            page.equals("actions.0.name", action);
        } else {
            page.equals("actions", action);
        }
    }
    installs::approve(&review(cut_short.id).await?, admin.id, true).await?;
    Ok(())
}

#[laravel::test]
async fn a_manifest_too_long_to_record_is_a_problem_to_read(app: Application) -> laravel::Result<()> {
    let folder = Folder::new("sample-long");
    let admin = admin().await?;
    let mut long = manifest("sample-long", "1.0.0", &[]);
    long["name"] = json!("n".repeat(300));
    long["description"] = json!("a\0b");
    let zip = zipped(&[("plugin.json", &long.to_string()), ("plugin.js", "")]);
    let staged = installs::stage_upload(zip, "sample.zip", admin.id).await?;
    app.get(format!("/plugin-install-reviews/{staged}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals(
            "review.problems.0",
            "Manifest field [name] is longer than 255 characters.",
        );
    // Found on disk, too
    std::fs::create_dir_all(&folder.0)?;
    std::fs::write(folder.0.join("plugin.json"), long.to_string())?;
    std::fs::write(folder.0.join("plugin.js"), "")?;
    let found = manager::register(&folder.0, "local_directory").await?;
    assert_eq!((found.name.len(), found.validation_status.as_str()), (255, "invalid"));
    Ok(())
}

#[laravel::test]
async fn only_an_installed_plugin_has_an_update(_app: Application) -> laravel::Result<()> {
    let repository = official::OFFICIAL[0].repository;
    let id = official::OFFICIAL[0].id;
    let release = |size: usize| {
        json!([{
            "tag_name": "v9.0.0",
            "assets": [{
                "name": format!("{id}-v9.0.0.zip"), "size": size, "digest": format!("sha256:{}", "a".repeat(64)),
                "browser_download_url": format!("https://github.com/{repository}/releases/download/v9.0.0/{id}-v9.0.0.zip"),
            }],
        }])
    };
    // Too large to download: the zip's own URL isn't faked, so asking for it would fail otherwise
    let _http = client::fake()
        .with(
            &format!("api.github.com/repos/{repository}/releases*"),
            release(installs::MAX_ARCHIVE_BYTES + 1),
        )
        .with("api.github.com/*", json!([]))
        .with("raw.githubusercontent.com/*", manifest(id, "9.0.0", &[]));
    assert_eq!(official::check_updates().await?, (0, Vec::new()));
    assert_eq!(plugin(id).await?.latest_version.as_deref(), Some("9.0.0"));
    let error = installs::stage_release(repository, None, 1).await.unwrap_err();
    assert!(error.to_string().contains("larger than"), "{error}");
    Ok(())
}

#[laravel::test]
async fn a_folder_put_there_by_hand_is_left_alone(_app: Application) -> laravel::Result<()> {
    let folder = Folder::new("sample-manual");
    let admin = admin().await?;
    std::fs::create_dir_all(&folder.0)?;
    std::fs::write(
        folder.0.join("plugin.json"),
        manifest("sample-manual", "0.1.0", &[]).to_string(),
    )?;
    std::fs::write(folder.0.join("plugin.js"), "// mine")?;
    let manual = manager::register(&folder.0, "local_directory").await?;
    let staged = installs::stage_upload(archive("sample-manual", "1.0.0", &[]), "sample.zip", admin.id).await?;
    let error = installs::approve(&review(staged).await?, admin.id, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
    // It can still be installed once the folder is moved away
    assert!(review(staged).await?.is_waiting());
    assert!(installs::uninstall(&manual, true).await.is_err());
    assert_eq!(std::fs::read_to_string(folder.0.join("plugin.js"))?, "// mine");

    // Nor is an installed plugin someone has since made a checkout of
    std::fs::remove_dir_all(&folder.0)?;
    let installed = installs::approve(&review(staged).await?, admin.id, false).await?;
    std::fs::create_dir_all(folder.0.join(".git"))?;
    assert!(installs::uninstall(&installed, false).await.is_err());
    assert!(folder.0.join("plugin.js").is_file());
    Ok(())
}

#[laravel::test]
async fn a_created_plugin_installs_and_runs(app: Application) -> laravel::Result<()> {
    let folder = Folder::new("my-sample");
    let admin = admin().await?;
    let create = async |body: Value| app.post("/create-plugin").acting_as(&admin).json(&body).await;
    create(json!({"name": ""})).await.assert_invalid(&["name"]);
    create(json!({"name": "日本"})).await.assert_invalid(&["name"]);
    create(json!({"name": "A", "plugin_id": "Not An Id", "repository": "nope"}))
        .await
        .assert_invalid(&["plugin_id", "repository"]);

    let answers = json!({
        "name": "My Sample", "description": "It's a \"sample\".", "repository": REPO,
        "capabilities": ["channel_processor"], "hooks": ["playlist.synced"], "permissions": ["db_read", "schema_manage"],
        "scheduled": true, "schedule": "0 4 * * *", "release_workflow": true, "ai_notes": true,
    });
    app.post("/create-plugin")
        .acting_as(&admin)
        .json(&answers)
        .await
        .assert_redirect_to("/create-plugin/ready")
        .assert_session_where("plugin_blueprint", |blueprint: Value| {
            blueprint["id"] == "my-sample" && blueprint["permissions"] == json!(["db_read"])
        });
    let blueprint: app::plugins::scaffold::Blueprint = serde_json::from_value(json!({
        "id": "my-sample", "name": "My Sample", "description": "It's a \"sample\".", "repository": REPO,
        "capabilities": ["channel_processor"], "hooks": ["playlist.synced"], "permissions": ["db_read"],
        "schedule": "0 4 * * *", "release_workflow": true, "ai_notes": true,
    }))?;
    app.get("/create-plugin/ready")
        .acting_as(&admin)
        .with_session(json!({"plugin_blueprint": blueprint}))
        .await
        .assert_ok()
        .assert_inertia()
        .equals("files.0.path", "plugin.json");
    app.get("/create-plugin/download")
        .acting_as(&admin)
        .with_session(json!({"plugin_blueprint": blueprint}))
        .await
        .assert_ok()
        .assert_header("content-type", "application/zip");

    // The zip goes through the same review, and each thing it does runs
    let staged = installs::stage_upload(blueprint.zip()?, "my-sample.zip", admin.id).await?;
    let plugin = installs::approve(&review(staged).await?, admin.id, true).await?;
    assert!(folder.0.join(".github/workflows/release.yml").is_file());
    for (kind, summary) in [
        (
            manager::Kind::Action("health_check".into()),
            "Ready, with 0 playlist(s).",
        ),
        (manager::Kind::Action("scheduled_run".into()), "Done."),
        (
            manager::Kind::Hook("playlist.synced".into()),
            "Handled playlist.synced.",
        ),
    ] {
        let run = manager::queue_run(&plugin, kind, json!({}), "manual", false, Some(admin.id)).await?;
        manager::execute(run).await?;
        let (status, said): (String, String) = db::table("extension_plugin_runs")
            .filter(col("id").eq(run))
            .select(["status", "summary"])
            .first()
            .await?
            .or_abort(404)?;
        assert_eq!((status.as_str(), said.as_str()), ("completed", summary));
    }
    app.get("/plugins-dashboard")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("stats.0.value", "1")
        .equals("installed.0.title", "My Sample");
    Ok(())
}
