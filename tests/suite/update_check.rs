//! `app:update-check`: the published version for the build's branch, and the recent releases
//! (up to 15 of each kind) saved for the release logs page.

use app::support::update_check::{self, App, fetch_releases, releases_path, stored_releases};
use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn release(tag: &str) -> Value {
    json!({"tag_name": tag, "name": tag, "body": "Notes / fixes"})
}

#[laravel::test]
async fn reads_the_published_version_and_saves_releases_by_kind(_app: Application) -> laravel::Result<()> {
    let _ = std::fs::remove_file(releases_path());
    let http = client::fake()
        .with(
            "raw.githubusercontent.com/*",
            client::response().json(json!({
                "version": "99.0.0",
                "dev_version": "99.0.1-dev",
                "experimental_version": "99.0.1-exp",
                "repo": "m3ue/m3u-editor",
                "tv_repo": "m3ue/m3u-tv",
                "tv_releases_url": "https://m3ue.sparkison.dev/tv",
                "support_url": "https://ko-fi.com/sparkison",
            })),
        )
        .with("api.github.com/*", |request: &Request| {
            // A full first page (20 releases, 10 dev) and a short second one
            let page: Vec<Value> = if request.url().contains("page=1") && !request.url().contains("page=1&") {
                (0..30)
                    .map(|n| match n % 3 {
                        0 => release(&format!("0.{n}.0")),
                        1 => release(&format!("0.{n}.0-dev")),
                        _ => release(&format!("0.{n}.0")),
                    })
                    .collect()
            } else {
                vec![release("0.0.1-exp"), release("0.0.2")]
            };
            client::response().json(page)
        });

    let check = update_check::run().await;

    assert_eq!(check.remote, "99.0.0");
    assert!(check.update_available());
    let saved = stored_releases();
    assert_eq!(saved.len(), check.releases);
    let tags: Vec<&str> = saved
        .iter()
        .filter_map(|release| release["tag_name"].as_str())
        .collect();
    // Latest first (capped at 15), then dev, then experimental
    assert_eq!(tags.iter().filter(|tag| !tag.contains('-')).count(), 15);
    assert_eq!(tags.iter().filter(|tag| tag.ends_with("-dev")).count(), 10);
    assert_eq!(tags.last(), Some(&"0.0.1-exp"));
    assert!(!tags[..15].iter().any(|tag| tag.contains('-')));
    // PHP's `json_encode()`: escaped slashes
    let file = std::fs::read_to_string(releases_path())?;
    assert!(file.contains("Notes \\/ fixes"), "{file}");
    http.assert_sent(|request| {
        request.url().contains("per_page=30") && request.header("User-Agent") == Some("m3u-editor")
    });
    drop(http);

    keeps_the_saved_releases_when_github_fails().await
}

/// Run after the fetch above, in the same test: both use the one releases file.
async fn keeps_the_saved_releases_when_github_fails() -> laravel::Result<()> {
    std::fs::create_dir_all(releases_path().parent().expect("a directory"))?;
    std::fs::write(releases_path(), r#"[{"tag_name":"0.1.0"}]"#)?;
    let _http = client::fake().with("*", client::response().status(500));

    let releases = fetch_releases(15).await;

    assert_eq!(releases, vec![json!({"tag_name": "0.1.0"})]);
    assert_eq!(update_check::remote_version().await, "");
    Ok(())
}

/// A server that can't reach GitHub waits for it once, not on every page.
#[laravel::test]
async fn a_failed_version_check_is_remembered(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", client::response().status(500));
    for app in [App::Editor, App::Proxy, App::Tv] {
        assert_eq!(app.cached_version().await, None);
        assert_eq!(app.latest_version().await, "");
        assert_eq!(app.latest_version().await, "");
        assert_eq!(app.cached_version().await.as_deref(), Some(""));
    }
    http.assert_sent_count(3);
    Ok(())
}
