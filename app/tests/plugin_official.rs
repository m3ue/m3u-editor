//! Official plugins: listed as installable, installed from the newest GitHub release built for
//! this host's plugin API (a pre-release counts, an older API's release doesn't), checked
//! against its checksum, trusted because it came from the org's repository, and offered as an
//! update once a newer release is published.

use std::io::Write;

use app::models::{ExtensionPlugin, User};
use app::plugins::official;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const REPO: &str = "m3ue/tv-logos-plugin";

async fn admin() -> laravel::Result<User> {
    let id = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "admin")
                .set("email", "admin@example.com")
                .set("password", "unused")
                .set("is_admin", true)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn manifest(version: &str, api_version: &str) -> Value {
    json!({
        "id": "tv-logos",
        "name": "TV Logos",
        "version": version,
        "api_version": api_version,
        "description": "Logos.",
        "entrypoint": "plugin.js",
        "repository": REPO,
        "capabilities": ["channel_processor"],
        "hooks": [],
        "permissions": ["db_read", "queue_jobs"],
        "settings": [],
        "actions": [{"id": "health_check", "label": "Health Check", "fields": []}],
    })
}

/// A release zip as the plugin repos' `package-plugin.sh` builds it: the files at its root.
fn archive(manifest: &Value) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("plugin.json", options).unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.js", options).unwrap();
        zip.write_all(b"export function runAction() { return 'ok'; }").unwrap();
        zip.finish().unwrap();
    }
    buffer.into_inner()
}

fn release(tag: &str, prerelease: bool) -> Value {
    json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": prerelease,
        "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
        "assets": [
            {
                "name": format!("tv-logos-{tag}.zip"),
                "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/tv-logos-{tag}.zip"),
            },
            {
                "name": format!("tv-logos-{tag}.zip.sha256"),
                "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/tv-logos-{tag}.zip.sha256"),
            },
        ],
    })
}

/// GitHub for one JavaScript release (`tag`), published as a pre-release, beside an older
/// PHP one, with the zip's checksum `checksum` (its real one when `None`).
fn github(releases: Vec<(&str, &str, &str)>, checksum: Option<&str>) -> client::HttpFake {
    let mut fake = client::fake().with(
        &format!("api.github.com/repos/{REPO}/releases*"),
        json!(
            releases
                .iter()
                .map(|(tag, _, api)| release(tag, *api == "2.0.0"))
                .collect::<Vec<_>>()
        ),
    );
    for (tag, version, api) in releases {
        let zip = archive(&manifest(version, api));
        let sha = checksum.map_or_else(|| hex::encode(Sha256::digest(&zip)), str::to_owned);
        fake = fake
            .with(
                &format!("raw.githubusercontent.com/{REPO}/{tag}/plugin.json"),
                manifest(version, api),
            )
            .with(
                &format!("github.com/{REPO}/releases/download/{tag}/tv-logos-{tag}.zip.sha256"),
                client::response().body(format!("{sha}  tv-logos-{tag}.zip\n")),
            )
            .with(
                &format!("github.com/{REPO}/releases/download/{tag}/tv-logos-{tag}.zip"),
                client::response().body(zip),
            );
    }
    fake
}

/// The tests share the plugins folder (`plugins/tv-logos`), so they take turns.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn tv_logos() -> laravel::Result<ExtensionPlugin> {
    ExtensionPlugin::query()
        .filter(ExtensionPlugin::plugin_id.eq("tv-logos"))
        .first()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn an_official_plugin_installs_from_its_release_and_updates(app: Application) -> laravel::Result<()> {
    let _turn = TURN.lock().await;
    let plugins_root = app::support::version::base_path().join("plugins");
    let _ = std::fs::remove_dir_all(plugins_root.join("tv-logos"));
    let admin = admin().await?;

    // Listed as installable, with nothing on disk yet
    assert_eq!(official::seed().await?, 3);
    assert_eq!(official::seed().await?, 0);
    let stub = tv_logos().await?;
    assert_eq!(stub.source_type, "official");
    assert!(stub.path.is_none());
    app.get(format!("/plugins/{}", stub.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("actions.0.name", "install");

    // A checksum that doesn't match is refused, and nothing is installed
    {
        let _http = github(vec![("v2.0.0", "2.0.0", "2.0.0")], Some(&"0".repeat(64)));
        app.post(format!("/plugins/{}/install", stub.id))
            .acting_as(&admin)
            .await
            .assert_redirect();
        assert!(!plugins_root.join("tv-logos").exists());
        assert!(tv_logos().await?.path.is_none());
    }

    // The JavaScript pre-release is picked over the older PHP release, installed and trusted
    {
        let _http = github(vec![("v2.0.0", "2.0.0", "2.0.0"), ("v1.0.9", "1.0.9", "1.0.0")], None);
        app.post(format!("/plugins/{}/install", stub.id))
            .acting_as(&admin)
            .await
            .assert_redirect();
    }
    let installed = tv_logos().await?;
    assert_eq!(installed.version.as_deref(), Some("2.0.0"));
    assert_eq!(installed.source_type, "official");
    assert_eq!(installed.validation_status, "valid");
    assert_eq!(installed.trust_state, "trusted");
    assert_eq!(installed.integrity_status, "verified");
    assert_eq!(installed.installation_status, "installed");
    assert!(plugins_root.join("tv-logos/plugin.js").is_file());

    // Only an older API's release: no update
    {
        let _http = github(vec![("v1.0.9", "1.0.9", "1.0.0")], None);
        official::check_for_update(&installed).await?;
        assert!(!tv_logos().await?.has_update_available());
    }

    // A newer release is offered, and installing it keeps the plugin trusted and enabled
    app::plugins::manager::set_enabled(&installed, true)
        .await
        .map_err(laravel::Error::msg)?;
    {
        let _http = github(vec![("v2.1.0", "2.1.0", "2.0.0"), ("v2.0.0", "2.0.0", "2.0.0")], None);
        let (updates, failed) = official::check_updates().await?;
        assert_eq!((updates, failed.len()), (1, 0));
        let offered = tv_logos().await?;
        assert_eq!(offered.latest_version.as_deref(), Some("2.1.0"));
        app.get(format!("/plugins/{}", offered.id))
            .acting_as(&admin)
            .await
            .assert_ok()
            .assert_inertia()
            .equals("actions.0.label", "Update to 2.1.0");
        app.post(format!("/plugins/{}/install", offered.id))
            .acting_as(&admin)
            .await
            .assert_redirect();
    }
    let updated = tv_logos().await?;
    assert_eq!(updated.version.as_deref(), Some("2.1.0"));
    assert_eq!(updated.trust_state, "trusted");
    assert!(updated.enabled);
    assert!(updated.latest_version.is_none());

    let _ = std::fs::remove_dir_all(plugins_root.join("tv-logos"));
    Ok(())
}

#[laravel::test]
async fn a_plugin_folder_placed_by_hand_is_never_replaced(app: Application) -> laravel::Result<()> {
    let _turn = TURN.lock().await;
    let admin = admin().await?;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("tv-logos");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.json"), manifest("1.0.9", "1.0.0").to_string()).unwrap();
    std::fs::write(dir.join("plugin.js"), "").unwrap();
    let plugin = app::plugins::manager::register(&dir, "local_dev").await?;

    let http = github(vec![("v2.0.0", "2.0.0", "2.0.0")], None);
    app.post(format!("/plugins/{}/install", plugin.id))
        .acting_as(&admin)
        .await
        .assert_redirect();
    // Not official here, so nothing is downloaded and the checkout keeps its files
    http.assert_nothing_sent();
    assert_eq!(tv_logos().await?.path.as_deref(), dir.to_str());
    assert_eq!(
        std::fs::read_to_string(dir.join("plugin.json")).unwrap(),
        manifest("1.0.9", "1.0.0").to_string()
    );
    Ok(())
}

/// A plugin record as the PHP app left it: trusted, enabled and installed at `path`.
async fn php_era_plugin(plugin_id: &str, path: &std::path::Path) -> laravel::Result<i64> {
    std::fs::create_dir_all(path).unwrap();
    let mut php = manifest("1.0.9", "1.0.0");
    php["id"] = json!(plugin_id);
    php["entrypoint"] = json!("Plugin.php");
    std::fs::write(path.join("plugin.json"), php.to_string()).unwrap();
    std::fs::write(path.join("Plugin.php"), "<?php").unwrap();
    db::table("extension_plugins")
        .insert_get_id(
            Values::new()
                .set("plugin_id", plugin_id)
                .set("name", plugin_id)
                .set("version", "1.0.9")
                .set("api_version", "1.0.0")
                .set("source_type", "local_directory")
                .set("path", path.to_string_lossy().to_string())
                .set("available", true)
                .set("enabled", true)
                .set("validation_status", "valid")
                .set("installation_status", "installed")
                .set("trust_state", "trusted")
                .set("integrity_status", "verified")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await
}

#[laravel::test]
async fn an_upgrades_php_plugins_are_retired(app: Application) -> laravel::Result<()> {
    let _turn = TURN.lock().await;
    let plugins_root = app::support::version::base_path().join("plugins");
    let official_dir = plugins_root.join("tv-logos");
    let _ = std::fs::remove_dir_all(&official_dir);
    let admin = admin().await?;
    php_era_plugin("tv-logos", &official_dir).await?;
    let folder = tempfile::tempdir().unwrap();
    let other = php_era_plugin("my-php-plugin", &folder.path().join("my-php-plugin")).await?;

    // What plugins:sync-official does at boot
    assert_eq!(app::plugins::manager::retire_incompatible().await?, 2);
    official::seed().await?;

    // The PHP plugin is kept but switched off and not listed
    let retired = ExtensionPlugin::query()
        .filter(ExtensionPlugin::id.eq(other))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(retired.installation_status, "incompatible");
    assert!(!retired.enabled);
    // Nor do it and the official plugins not installed yet wait on a review the dashboard flags
    let dashboard = app.get("/").acting_as(&admin).await.assert_ok().assert_inertia();
    let attention = dashboard.prop("attention").cloned().unwrap_or_default();
    assert!(
        !attention
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["key"] == "plugins"),
        "{attention}"
    );
    let list = app.get("/plugins").acting_as(&admin).await.assert_ok().assert_inertia();
    let rows = list.prop("table.rows").cloned().unwrap_or_default();
    let names: Vec<String> = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["cells"]["name"].as_str().map(str::to_owned))
        .collect();
    assert!(!names.contains(&"my-php-plugin".to_owned()), "{names:?}");
    assert!(names.contains(&"TV Logos".to_owned()), "{names:?}");

    // The official one is installable again, and its install replaces the PHP copy
    let stub = tv_logos().await?;
    assert!(stub.path.is_none());
    assert!(!stub.enabled);
    {
        let _http = github(vec![("v2.0.0", "2.0.0", "2.0.0")], None);
        app.post(format!("/plugins/{}/install", stub.id))
            .acting_as(&admin)
            .await
            .assert_redirect();
    }
    let installed = tv_logos().await?;
    assert_eq!(installed.version.as_deref(), Some("2.0.0"));
    assert_eq!(installed.trust_state, "trusted");
    assert!(official_dir.join("plugin.js").is_file());
    assert!(!official_dir.join("Plugin.php").exists());

    let _ = std::fs::remove_dir_all(&official_dir);
    Ok(())
}
