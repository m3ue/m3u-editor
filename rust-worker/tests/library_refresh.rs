//! A media server's library scan (the editor's `RefreshMediaServerLibraryJob`, now
//! `RefreshMediaServerLibrary`): Emby's one refresh, Plex's movie and show sections with the
//! failed ones named, a server user's sign-in refused, the owner's notification, and the
//! unique lock the editor shares that collapses a bulk sync's refreshes into one.

use app::jobs::RefreshMediaServerLibrary;
use app::media::library_refresh;
use app::proxy::media_server::Integration;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;

struct Fixture {
    user_id: i64,
}

impl Fixture {
    async fn new() -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "owner")
                    .set("email", laravel::str::uuid().to_string() + "@example.test")
                    .set("password", "secret"),
                "id",
            )
            .await?;
        Ok(Self { user_id })
    }

    async fn integration(&self, kind: &str, attributes: Values) -> laravel::Result<Integration> {
        let id: i64 = db::table("media_server_integrations")
            .insert_get_id(
                attributes
                    .set("name", "Den")
                    .set("type", kind)
                    .set("host", "media.test")
                    .set("port", 8096)
                    .set("api_key", "secret-key")
                    .set("user_id", self.user_id),
                "id",
            )
            .await?;
        Ok(Integration::query()
            .filter(Integration::id.eq(id))
            .first()
            .await?
            .expect("the integration"))
    }

    async fn bell(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("notifications")
            .select([
                db::raw!("data::json->>'title'").alias("title"),
                db::raw!("data::json->>'body'").alias("body"),
            ])
            .filter(col("notifiable_id").eq(self.user_id))
            .get()
            .await
    }
}

fn plex_sections() -> serde_json::Value {
    json!({"MediaContainer": {"Directory": [
        {"key": "1", "type": "movie", "title": "Movies"},
        {"key": "2", "type": "artist", "title": "Music"},
        {"key": "3", "type": "show", "title": "Shows"},
        {"key": "4", "type": "show", "title": "Kids"},
    ]}})
}

#[laravel::test]
async fn scans_emby_and_tells_the_owner(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("media.test:8096/Library/Refresh", 204);
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("emby", Values::new()).await?;

    RefreshMediaServerLibrary {
        integration_id: integration.id,
        notify: true,
    }
    .dispatch_sync()
    .await?;

    http.assert_sent(|request| {
        request.method() == "POST"
            && request.url() == "http://media.test:8096/Library/Refresh"
            && request.header("X-Emby-Token") == Some("secret-key")
    });
    assert_eq!(
        fixture.bell().await?,
        vec![(
            "Media Server Library Scan".into(),
            "Library scan triggered on \"Den\".".into()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn refuses_a_server_users_sign_in(_app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let fixture = Fixture::new().await?;
    let integration = fixture
        .integration("jellyfin", Values::new().set("auth_method", "user"))
        .await?;

    let outcome = library_refresh::refresh(&integration).await;

    assert!(!outcome.success);
    assert_eq!(
        outcome.message,
        "Library refresh requires an administrator API key. This integration signs in as a server user."
    );
    http.assert_sent_count(0);
    Ok(())
}

#[laravel::test]
async fn reports_emby_refusing_the_scan(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("media.test:8096/Library/Refresh", 403);
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("emby", Values::new()).await?;

    let outcome = library_refresh::refresh(&integration).await;

    assert_eq!(
        (outcome.success, outcome.message.as_str()),
        (false, "Server returned status: 403")
    );
    Ok(())
}

#[laravel::test]
async fn scans_plex_movie_and_show_sections_naming_the_failed(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with("/library/sections/1/refresh", 200)
        .with("/library/sections/3/refresh", 500)
        .with("/library/sections/4/refresh", 200)
        .with("/library/sections", plex_sections());
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("plex", Values::new()).await?;

    let outcome = library_refresh::refresh(&integration).await;

    assert_eq!(
        (outcome.success, outcome.message.as_str()),
        (true, "Library refresh triggered for 2 section(s). Failed: Shows")
    );
    http.assert_sent(|request| request.header("X-Plex-Token") == Some("secret-key"));
    // The music section is left alone
    assert!(
        !http
            .recorded()
            .iter()
            .any(|(request, _)| request.url().contains("/sections/2/"))
    );
    Ok(())
}

#[laravel::test]
async fn reports_plex_without_movie_or_show_sections(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with(
        "/library/sections",
        json!({"MediaContainer": {"Directory": [{"key": "2", "type": "artist"}]}}),
    );
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("plex", Values::new()).await?;

    let outcome = library_refresh::refresh(&integration).await;

    assert_eq!(
        (outcome.success, outcome.message.as_str()),
        (true, "No movie or TV libraries found to refresh")
    );
    Ok(())
}

#[laravel::test]
async fn tells_the_owner_a_scan_failed(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("/library/sections", client::failed_connection());
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("plex", Values::new()).await?;

    RefreshMediaServerLibrary {
        integration_id: integration.id,
        notify: true,
    }
    .dispatch_sync()
    .await?;

    let bell = fixture.bell().await?;
    assert_eq!(bell.len(), 1);
    assert_eq!(bell[0].0, "Media Server Library Scan Failed");
    assert!(
        bell[0]
            .1
            .starts_with("Failed to trigger library scan on \"Den\": Failed to trigger refresh: ")
    );
    Ok(())
}

#[laravel::test]
async fn queues_one_refresh_per_server_until_it_ran(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RefreshMediaServerLibrary>();
    let _http = client::fake();
    let fixture = Fixture::new().await?;
    // An id no other test's server has: the lock lives in Redis, which the tests share
    let integration = fixture.integration("emby", Values::new().set("id", 900_101)).await?;
    RefreshMediaServerLibrary::forget_lock(integration.id).await;

    RefreshMediaServerLibrary::queue_after(integration.id, false, 30).await?;
    RefreshMediaServerLibrary::queue_after(integration.id, false, 30).await?;
    assert_eq!(queue.pushed::<RefreshMediaServerLibrary>().len(), 1);

    // Once it ran, the next request queues again
    RefreshMediaServerLibrary {
        integration_id: integration.id,
        notify: false,
    }
    .dispatch_sync()
    .await?;
    RefreshMediaServerLibrary::queue_after(integration.id, false, 30).await?;
    assert_eq!(queue.pushed::<RefreshMediaServerLibrary>().len(), 2);
    assert!(fixture.bell().await?.is_empty());
    Ok(())
}
