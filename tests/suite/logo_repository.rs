//! The logo repository (`/logo-repository`), while its setting is on: the enabled live channels'
//! logos under file names of their own, which redirect to the logo.

use app::support::settings::GeneralSettings;
use laravel::db::{self, Values};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

#[laravel::test]
async fn live_channels_logos_are_listed_and_served_by_name(app: Application) -> laravel::Result<()> {
    let owner = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.com")
            .set("password", "unused"),
    )
    .await?;
    let playlist = |name: &'static str, proxied: bool| {
        insert(
            "playlists",
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("enable_logo_proxy", proxied)
                .set("user_id", owner),
        )
    };
    let direct = playlist("Direct", false).await?;
    let proxied = playlist("Proxied", true).await?;
    let epg = insert(
        "epgs",
        Values::new()
            .set("name", "Guide")
            .set("uuid", laravel::str::uuid())
            .set("user_id", owner),
    )
    .await?;
    let epg_channel = insert(
        "epg_channels",
        Values::new()
            .set("name", "Guide News")
            .set("channel_id", "news.guide")
            .set("icon", "http://guide.test/news.png")
            .set("epg_id", epg)
            .set("user_id", owner),
    )
    .await?;
    let channel = |playlist: i64, name: &'static str, values: Values| {
        insert(
            "channels",
            values
                .set("name", name)
                .set("title", name)
                .set("user_id", owner)
                .set("playlist_id", playlist),
        )
    };
    let shown = || Values::new().set("enabled", true);
    let logo = |url: &str| shown().set("logo_internal", url);
    let first = channel(direct, "News HD", logo("http://logos.test/news.png")).await?;
    let second = channel(direct, "news-hd", logo("http://logos.test/other.png")).await?;
    let sports = channel(proxied, "Sports", logo("http://logos.test/sports.png")).await?;
    let guide = channel(
        direct,
        "Guide",
        shown().set("epg_channel_id", epg_channel).set("logo_type", "epg"),
    )
    .await?;
    channel(direct, "Without a logo", shown()).await?;
    channel(
        direct,
        "Hidden",
        Values::new().set("logo_internal", "http://logos.test/hidden.png"),
    )
    .await?;
    channel(direct, "Movie", logo("http://logos.test/movie.png").set("is_vod", true)).await?;

    // Off until an admin turns it on
    app.get("/logo-repository").await.assert_not_found();
    app.get("/logo-repository/logos/news-hd.png").await.assert_not_found();
    GeneralSettings::save(vec![("logo_repository_enabled".into(), json!(true))]).await?;

    let index = app.get("/logo-repository").await.assert_ok().json();
    let entries = index["logos"].as_array().cloned().unwrap_or_default();
    let of = |id: i64, key: &str| {
        entries
            .iter()
            .find(|entry| entry["channel_id"] == json!(id))
            .map_or(Value::Null, |entry| entry[key].clone())
    };
    assert_eq!(index["count"], json!(4), "{index}");
    // A name taken by an earlier channel is numbered
    assert_eq!(of(first, "filename"), json!("news-hd.png"));
    assert_eq!(of(second, "filename"), json!("news-hd-2.png"));
    assert_eq!(of(first, "logo"), json!("http://logos.test/news.png"));
    assert_eq!(of(guide, "logo"), json!("http://guide.test/news.png"));
    // Through the logo proxy where the channel's playlist asks for it
    let logo = of(sports, "logo").as_str().unwrap_or_default().to_owned();
    assert!(logo.contains("/logo-proxy/") && !logo.contains("logos.test"), "{logo}");

    for (file, url) in [
        ("news-hd.png", "http://logos.test/news.png"),
        ("NEWS HD.svg", "http://logos.test/news.png"),
        ("news-hd-2.png", "http://logos.test/other.png"),
    ] {
        app.get(format!("/logo-repository/logos/{}", file.replace(' ', "%20")))
            .await
            .assert_redirect_to(url);
    }
    app.get("/logo-repository/logos/hidden.png").await.assert_not_found();

    // Each reader gets the address they came by, whoever asked for the index first
    for host in ["elsewhere.test", "logos.test", "editor.test"] {
        let index = app
            .get("/logo-repository")
            .header("host", host)
            .await
            .assert_ok()
            .json();
        let entries = index["logos"].as_array().cloned().unwrap_or_default();
        assert_eq!(entries.len(), 4);
        for entry in &entries {
            let url = entry["repository_url"].as_str().unwrap_or_default();
            assert!(
                url.starts_with(&format!("http://{host}/logo-repository/logos/")),
                "{host}: {url}"
            );
        }
        let logo = |id: i64| {
            let entry = entries.iter().find(|entry| entry["channel_id"] == json!(id));
            entry
                .and_then(|entry| entry["logo"].as_str())
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(logo(first), "http://logos.test/news.png");
        assert!(
            logo(sports).starts_with(&format!("http://{host}/logo-proxy/")),
            "{host}: {}",
            logo(sports)
        );
    }
    Ok(())
}
