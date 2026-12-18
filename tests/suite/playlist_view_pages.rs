//! The view pages of Sources, Merged and Custom Playlists, Series and VOD.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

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

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn playlist(table: &str, owner: &User, name: &str) -> laravel::Result<i64> {
    insert(
        table,
        Values::new()
            .set("name", name)
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", owner.id),
    )
    .await
}

async fn channel(owner: &User, playlist: i64, title: &str, vod: bool, enabled: bool) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("title", title)
            .set("name", title)
            .set("url", format!("http://provider.test/{title}"))
            .set("is_vod", vod)
            .set("enabled", enabled)
            .set("user_id", owner.id)
            .set("playlist_id", playlist),
    )
    .await
}

#[laravel::test]
async fn playlists_have_view_pages(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist("playlists", &alice, "Provider").await?;
    channel(&alice, source, "News", false, true).await?;
    channel(&alice, source, "Sports", false, false).await?;
    channel(&alice, source, "Heat", true, true).await?;
    let custom = playlist("custom_playlists", &alice, "Favorites").await?;
    let merged = playlist("merged_playlists", &alice, "Everything").await?;
    db::table("merged_playlist_playlist")
        .insert(
            Values::new()
                .set("merged_playlist_id", merged)
                .set("playlist_id", source),
        )
        .await?;

    let page = app.get(format!("/playlists/{source}")).acting_as(&alice).await;
    page.assert_ok()
        .assert_inertia()
        .component("playlists/Show")
        .equals("title", "Provider")
        .equals("stats.0.value", "2")
        .equals("stats.0.description", "Enabled: 1")
        .equals("stats.1.value", "1")
        .has_count("links", 4);
    page.assert_inertia().equals(
        "viewer.groups_api_url",
        json!(format!("/api/epg/playlist/{}/groups", uuid("playlists", source).await?)),
    );
    app.get(format!("/playlists/{source}"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    app.get(format!("/custom-playlists/{custom}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/Show")
        .equals("title", "Favorites");
    app.get(format!("/merged-playlists/{merged}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("title", "Everything")
        .equals("stats.0.value", "2");
    app.get(format!("/merged-playlists/{merged}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

async fn uuid(table: &str, id: i64) -> laravel::Result<String> {
    db::table(table)
        .filter(col("id").eq(id))
        .value("uuid")
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn series_and_vod_have_view_pages(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist("playlists", &alice, "Provider").await?;
    let series = insert(
        "series",
        Values::new()
            .set("name", "The Show")
            .set("import_batch_no", "batch")
            .set("user_id", alice.id)
            .set("playlist_id", source)
            .set("enabled", true)
            .set("genre", "Drama")
            .set("tmdb_id", "1399")
            .set("backdrop_path", json!("[\"https:\\/\\/image.test\\/backdrop.jpg\"]")),
    )
    .await?;
    let season = insert(
        "seasons",
        Values::new()
            .set("name", "")
            .set("season_number", 1)
            .set("series_id", series)
            .set("playlist_id", source)
            .set("user_id", alice.id)
            .set("import_batch_no", "batch"),
    )
    .await?;
    insert(
        "episodes",
        Values::new()
            .set("title", "Pilot")
            .set("season", 1)
            .set("episode_num", 1)
            .set("season_id", season)
            .set("series_id", series)
            .set("playlist_id", source)
            .set("user_id", alice.id)
            .set("import_batch_no", "batch")
            .set("info", json!({"air_date": "2020-01-01", "duration_secs": 2700})),
    )
    .await?;
    let vod = channel(&alice, source, "Heat", true, false).await?;
    db::table("channels")
        .filter(col("id").eq(vod))
        .update(Values::new().set(
            "info",
            json!({"plot": "A heist.", "duration_secs": 10200, "releasedate": "1995-12-15"}),
        ))
        .await?;

    app.get(format!("/series/{series}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("media/Show")
        .equals("media.name", "The Show")
        .equals("media.backdrop", "https://image.test/backdrop.jpg")
        .equals("media.badges.0", "Drama")
        .equals("media.links.0", json!(["TMDB", "https://www.themoviedb.org/tv/1399"]))
        .has_count("seasons", 1)
        .equals("seasons.0.name", "Season 1")
        .equals("seasons.0.episodes.0.title", "Pilot")
        .equals("seasons.0.episodes.0.badges", json!(["2020-01-01", "45m"]));
    app.get(format!("/series/{series}"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    app.post(format!("/series/{series}/toggle-enabled"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    let enabled: Option<bool> = db::table("series")
        .filter(col("id").eq(series))
        .value("enabled")
        .await?
        .flatten();
    assert_eq!(enabled, Some(false));

    app.get(format!("/vods/{vod}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("media/Show")
        .equals("media.plot", "A heist.")
        .equals("media.badges", json!(["1995", "2h 50m"]))
        .equals("media.enabled", false)
        .has_count("seasons", 0);
    app.post(format!("/vods/{vod}/toggle-enabled"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn a_playlist_shows_its_mediaflow_proxy_links_while_one_is_set_up(app: Application) -> laravel::Result<()> {
    use app::support::hash::base64_encode;
    use app::support::url::urlencode;

    let alice = user("alice@example.com").await?;
    let source = playlist("playlists", &alice, "Provider").await?;
    db::table("playlists")
        .filter(col("id").eq(source))
        .update(Values::new().set("user_agent", "VLC/3"))
        .await?;
    let auth = insert(
        "playlist_auths",
        Values::new()
            .set("name", "Living room")
            .set("username", "tv")
            .set("password", "pw")
            .set("user_id", alice.id),
    )
    .await?;
    db::table("authenticatables")
        .insert(
            Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", source),
        )
        .await?;

    let page = app
        .get(format!("/playlists/{source}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(page.prop("mediaflow").cloned(), Some(json!(null)));

    app::support::settings::GeneralSettings::save(vec![
        ("mediaflow_proxy_url".into(), json!("http://mediaflow.test/")),
        ("mediaflow_proxy_password".into(), json!("mf-secret")),
        ("mediaflow_proxy_playlist_user_agent".into(), json!(true)),
    ])
    .await?;
    let page = app
        .get(format!("/playlists/{source}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia();
    let root = page
        .prop("xtream.url")
        .and_then(|url| url.as_str())
        .unwrap_or_default()
        .to_owned();
    let uuid = uuid("playlists", source).await?;
    let login = |username: &str| base64_encode(format!("{root}:{username}:mf-secret").as_bytes());
    assert_eq!(
        page.prop("mediaflow").cloned(),
        Some(json!({
            "enabled": true,
            "m3u": format!(
                "http://mediaflow.test/proxy/hls/manifest.m3u8?d={}&h_user-agent=VLC%2F3&api_password=mf-secret",
                urlencode(&format!("{root}/{uuid}/playlist.m3u?username=tv&password=pw"))
            ),
            "epg": format!(
                "http://mediaflow.test/proxy/epg?d={}&api_password=mf-secret",
                urlencode(&format!("{root}/{uuid}/epg.xml"))
            ),
            "server": "http://mediaflow.test",
            "default": { "name": "Default Authentication", "username": login("alice@example.com"), "password": uuid },
            "auths": [{ "name": "Living room", "username": login("tv"), "password": "pw" }],
        }))
    );
    Ok(())
}
