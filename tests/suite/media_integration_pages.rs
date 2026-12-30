//! The Media Servers cluster's Sonarr & Radarr, AIOStreams Profiles and Request Content pages.

use app::jobs::MonitorArrSearch;
use app::models::User;
use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, permissions: Value) -> laravel::Result<User> {
    // `.test` hosts may resolve to private addresses
    app::support::settings::GeneralSettings::save(vec![("allow_private_addresses".into(), json!(true))]).await?;
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn arr(owner: &User, kind: &str) -> laravel::Result<i64> {
    db::table("arr_integrations")
        .insert_get_id(arr_values(owner, kind)?, "id")
        .await
}

/// A server with an id of its own: Request Content caches each server's library in the shared
/// Redis by its id (`arr_library_tmdb_ids_{id}`), which every test database starts at 1.
async fn arr_with_id(owner: &User, kind: &str, id: i64) -> laravel::Result<i64> {
    app::support::php_cache::forget_many(&[format!("arr_library_tmdb_ids_{id}")]).await;
    db::table("arr_integrations")
        .insert_get_id(arr_values(owner, kind)?.set("id", id), "id")
        .await
}

fn arr_values(owner: &User, kind: &str) -> laravel::Result<Values> {
    Ok(Values::new()
        .set("name", format!("My {kind}"))
        .set("type", kind)
        .set("url", format!("http://{kind}.test"))
        .set("api_key", crypt::encrypt_string("arr-key")?)
        .set("user_id", owner.id)
        .set("enabled", true)
        .set("quality_profile_id", 1)
        .set("root_folder_path", "/media"))
}

#[laravel::test]
async fn sonarr_and_radarr_servers_are_added_discovered_and_edited(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let bob = user("bob@example.com", json!([])).await?;
    let http = client::fake()
        .with("radarr.test/api/v3/system/status", json!({"version": "5.1.0"}))
        .with(
            "radarr.test/api/v3/qualityprofile",
            json!([{"id": 4, "name": "HD-1080p"}, {"id": 6, "name": "Ultra-HD"}]),
        )
        .with("radarr.test/api/v3/rootfolder", json!([{"path": "/movies"}]));

    app.get("/media-server-integrations/arr")
        .acting_as(&bob)
        .await
        .assert_forbidden();
    app.get("/media-server-integrations/arr/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("arr-integrations/Edit");

    // Discover fills the profile and folder options, and picks the first of each
    app.post("/media-server-integrations/arr/create/discover")
        .acting_as(&alice)
        .json(json!({"type": "radarr", "url": "http://radarr.test", "api_key": "arr-key"}))
        .await
        .assert_redirect();
    http.assert_sent(|request| {
        request.url() == "http://radarr.test/api/v3/qualityprofile" && request.header("X-Api-Key") == Some("arr-key")
    });

    // The API key is required on create
    app.post("/media-server-integrations/arr")
        .acting_as(&alice)
        .json(json!({"name": "Movies", "type": "radarr", "url": "http://radarr.test"}))
        .await
        .assert_invalid(&["api_key"]);
    app.post("/media-server-integrations/arr")
        .acting_as(&alice)
        .json(json!({
            "name": "Movies",
            "type": "radarr",
            "url": "http://radarr.test",
            "api_key": "arr-key",
            "quality_profile_id": "6",
            "quality_profiles_options": [{"value": "4", "label": "HD-1080p"}, {"value": "6", "label": "Ultra-HD"}],
            "root_folder_path": "/movies",
        }))
        .await
        .assert_redirect();
    let (id, name, secret): (i64, Option<String>, Option<String>) = db::table("arr_integrations")
        .select(["id", "quality_profile_name", "webhook_secret"])
        .filter(col("user_id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(name.as_deref(), Some("Ultra-HD"));
    assert!(secret.is_some_and(|secret| !secret.is_empty()));

    app.get("/media-server-integrations/arr")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("arr-integrations/Index")
        .equals("table.rows.0.cells.name", "Movies")
        .equals("table.rows.0.cells.type", "Radarr")
        .equals("table.rows.0.cells.quality_profile_name", "Ultra-HD");

    // A blank key on edit keeps the saved one
    let saved: Option<String> = db::table("arr_integrations")
        .filter(col("id").eq(id))
        .value("api_key")
        .await?
        .flatten();
    app.put(format!("/media-server-integrations/arr/{id}"))
        .acting_as(&alice)
        .json(json!({"name": "Films", "url": "http://radarr.test", "api_key": "", "quality_profile_id": 6, "root_folder_path": "/movies"}))
        .await
        .assert_redirect();
    let (renamed, key, profile): (String, Option<String>, Option<String>) = db::table("arr_integrations")
        .select(["name", "api_key", "quality_profile_name"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(renamed, "Films");
    assert_eq!(key, saved);
    assert_eq!(profile.as_deref(), Some("Ultra-HD"));

    app.delete(format!("/media-server-integrations/arr/{id}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/media-server-integrations/arr");
    assert_eq!(db::table("arr_integrations").filter(col("id").eq(id)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn syncing_profiles_and_folders_reports_the_lists_it_could_not_read(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let unset = arr_values(&alice, "radarr")?
        .set("quality_profile_id", None::<i32>)
        .set("root_folder_path", None::<String>);
    let id = db::table("arr_integrations").insert_get_id(unset, "id").await?;
    let sync = async || {
        let response = app
            .post(format!("/media-server-integrations/arr/{id}/sync-profiles"))
            .acting_as(&alice)
            .from("/media-server-integrations/arr")
            .await;
        app.get("/media-server-integrations/arr")
            .acting_as(&alice)
            .with_cookies_from(&response)
            .await
    };

    // Both lists down: a failed sync, not "found 0", and nothing set
    let http = client::fake()
        .with("radarr.test/api/v3/qualityprofile", 503)
        .with("radarr.test/api/v3/rootfolder", 503);
    sync()
        .await
        .assert_inertia()
        .flash("toast.message", "Sync Failed")
        .flash(
            "toast.description",
            "The quality profiles and root folders could not be read: the HTTP request to http://radarr.test/api/v3/qualityprofile returned 503 Service Unavailable",
        );
    drop(http);

    // Only the folders read: they're saved, and the toast names the profiles it couldn't read
    let _http = client::fake()
        .with("radarr.test/api/v3/qualityprofile", 503)
        .with("radarr.test/api/v3/rootfolder", json!([{"path": "/movies"}]));
    sync()
        .await
        .assert_inertia()
        .flash("toast.message", "Partially Synced")
        .flash(
            "toast.description",
            "The quality profiles could not be read: the HTTP request to http://radarr.test/api/v3/qualityprofile returned 503 Service Unavailable. Found 0 profiles and 1 root folders.",
        );
    let (profile, folder): (Option<i32>, Option<String>) = db::table("arr_integrations")
        .select(["quality_profile_id", "root_folder_path"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(profile, None);
    assert_eq!(folder.as_deref(), Some("/movies"));
    Ok(())
}

#[laravel::test]
async fn aiostreams_profiles_are_created_summarized_and_edited(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let bob = user("bob@example.com", json!(["use_integrations"])).await?;
    const PATH: &str = "/media-server-integrations/aiostreams-profiles";

    app.get(format!("{PATH}/create"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("aiostreams-profiles/Edit")
        .equals("form.values.prefer_cached", true)
        .equals("form.values.when_no_match", "best_available");

    app.post(PATH)
        .acting_as(&alice)
        .json(json!({"name": "", "max_candidates": 30}))
        .await
        .assert_invalid(&["name", "max_candidates"]);
    app.post(PATH)
        .acting_as(&alice)
        .json(json!({
            "name": "4K English",
            "description": "Falls back to 1080p",
            "resolutions": ["2160", "1080", "2160", "999"],
            "languages": ["en", "original"],
            "excluded_keywords": [" CAM ", ""],
            "max_audio_channels": "5.1",
            "min_size_gb": 1.5,
            "prefer_cached": true,
            "when_no_match": "leave_unresolved",
        }))
        .await
        .assert_redirect();
    let (id, rules): (i64, Value) = db::table("aio_streams_match_profiles")
        .select(["id", "rules"])
        .filter(col("user_id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(rules["resolutions"], json!(["2160", "1080"]));
    assert_eq!(rules["languages"], json!(["en", "original"]));
    assert_eq!(rules["excluded_keywords"], json!(["CAM"]));
    assert_eq!(rules["max_audio_channels"], json!("5.1"));
    assert_eq!(rules["min_size_gb"], json!(1.5));
    assert_eq!(rules["when_no_match"], json!("leave_unresolved"));

    app.get(PATH)
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("aiostreams-profiles/Index")
        .equals("table.rows.0.cells.name", "4K English")
        .equals(
            "table.rows.0.cells.summary",
            "4K (2160p) > 1080p · English > Original audio (no language tag) · Excludes: CAM",
        );
    app.get(PATH)
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);
    app.get(format!("{PATH}/{id}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    // A save keeps the rules the form doesn't edit
    db::table("aio_streams_match_profiles")
        .filter(col("id").eq(id))
        .update(Values::new().set(
            "rules",
            db::raw!("'{{\"resolutions\":[\"2160\"],\"future_rule\":7}}'::json"),
        ))
        .await?;
    app.get(format!("{PATH}/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("form.values.resolutions", json!(["2160"]))
        .equals("form.values.prefer_cached", true);
    app.put(format!("{PATH}/{id}"))
        .acting_as(&alice)
        .json(json!({"name": "Renamed", "resolutions": ["720"]}))
        .await
        .assert_redirect();
    let rules: Value = db::table("aio_streams_match_profiles")
        .filter(col("id").eq(id))
        .value("rules")
        .await?
        .or_abort(404)?;
    assert_eq!(rules["future_rule"], json!(7));
    assert_eq!(rules["resolutions"], json!(["720"]));
    assert_eq!(rules["prefer_cached"], json!(false));

    app.get(PATH)
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.summary", "720p");
    app.delete(PATH)
        .acting_as(&alice)
        .json(json!({"keys": [id.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(db::table("aio_streams_match_profiles").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn content_is_searched_and_requested_across_servers(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let radarr = arr(&alice, "radarr").await?;
    let sonarr = arr(&alice, "sonarr").await?;
    let http = client::fake()
        .with(
            "radarr.test/api/v3/movie/lookup*",
            json!([{"tmdbId": 949, "title": "Heat", "titleSlug": "heat-949", "year": 1995}]),
        )
        .with(
            "sonarr.test/api/v3/series/lookup*",
            json!([{"tvdbId": 81189, "title": "Heat Wave", "titleSlug": "heat-wave", "seasons": [{"seasonNumber": 0}, {"seasonNumber": 1}, {"seasonNumber": 2}]}]),
        )
        .with("radarr.test/api/v3/movie", json!({"id": 3}))
        .with("sonarr.test/api/v3/series", json!({"id": 5}));
    let queue = queue::fake().only::<MonitorArrSearch>();

    app.get("/media-server-integrations/request-content")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("request-content/Index")
        .equals("servers", 2);

    let found = app
        .get("/media-server-integrations/request-content/search?q=heat")
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    let results = found.as_array().cloned().unwrap_or_default();
    assert_eq!(results.len(), 2);
    let movie = results
        .iter()
        .find(|result| result["integrationId"] == json!(radarr))
        .cloned()
        .unwrap_or_default();
    let series = results
        .iter()
        .find(|result| result["integrationId"] == json!(sonarr))
        .cloned()
        .unwrap_or_default();
    assert_eq!(movie["title"], json!("Heat"));
    assert_eq!(series["integrationType"], json!("sonarr"));

    app.post("/media-server-integrations/request-content/request")
        .acting_as(&alice)
        .json(json!({"integration_id": radarr, "item": movie}))
        .await
        .assert_ok()
        .assert_json_path("success", true);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "POST" && request.url() == "http://radarr.test/api/v3/movie" && body["tmdbId"] == json!(949)
    });
    // Radarr's releases are checked half a minute on
    queue.assert_pushed_where::<MonitorArrSearch>(|job| {
        job.integration_id == radarr
            && job.content_id == 3
            && job.content_title == "Heat"
            && job.user_id == alice.id
            && job.delay() == 30.seconds()
    });

    // No season picked is refused before anything is sent
    app.post("/media-server-integrations/request-content/request")
        .acting_as(&alice)
        .json(json!({"integration_id": sonarr, "item": series, "seasons": []}))
        .await
        .assert_json_path("success", false);
    app.post("/media-server-integrations/request-content/request")
        .acting_as(&alice)
        .json(json!({"integration_id": sonarr, "item": series, "seasons": [2]}))
        .await
        .assert_json_path("success", true);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "POST"
            && request.url() == "http://sonarr.test/api/v3/series"
            && body["seasons"]
                == json!([
                    {"seasonNumber": 0, "monitored": false},
                    {"seasonNumber": 1, "monitored": false},
                    {"seasonNumber": 2, "monitored": true},
                ])
    });
    queue.assert_pushed_times::<MonitorArrSearch>(1);

    // Someone else's server isn't searched or used
    let bob = user("bob@example.com", json!(["use_integrations"])).await?;
    app.post("/media-server-integrations/request-content/request")
        .acting_as(&bob)
        .json(json!({"integration_id": radarr, "item": movie}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn request_content_browses_tmdb_and_resolves_titles_to_servers(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let radarr = arr_with_id(&alice, "radarr", 9101).await?;
    let sonarr = arr_with_id(&alice, "sonarr", 9102).await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    let http = client::fake()
        .with(
            "*/trending/all/week*",
            json!({"results": [
                {"id": 949, "media_type": "movie", "title": "Heat", "release_date": "1995-12-15", "poster_path": "/heat.jpg", "vote_average": 7.94},
                {"id": 1396, "media_type": "tv", "name": "Breaking Bad", "first_air_date": "2008-01-20"},
                {"id": 31, "media_type": "person", "name": "Tom Hanks"},
            ]}),
        )
        .with("*/movie/popular*", json!({"results": []}))
        .with("*/tv/popular*", json!({"results": []}))
        .with("*/movie/upcoming*", json!({"results": []}))
        .with("*/tv/1396/external_ids*", json!({"tvdb_id": 81189}))
        .with(
            "radarr.test/api/v3/movie/lookup*",
            json!([{"tmdbId": 949, "title": "Heat", "titleSlug": "heat-949", "year": 1995}]),
        )
        .with(
            "sonarr.test/api/v3/series/lookup*",
            json!([{"tvdbId": 81189, "title": "Breaking Bad", "titleSlug": "breaking-bad", "seasons": [{"seasonNumber": 1}]}]),
        )
        .with("radarr.test/api/v3/movie", json!([{"tmdbId": 949, "hasFile": true}]))
        .with("sonarr.test/api/v3/series", json!([]));

    app.get("/media-server-integrations/request-content")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("tmdb", true);

    // Only the trending row has titles; a person isn't one, and Heat is on Radarr with its file
    let rows = app
        .get("/media-server-integrations/request-content/discover")
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    let rows = rows.as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], json!("trending"));
    let items = rows[0]["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], json!("Heat"));
    assert_eq!(items[0]["year"], json!("1995"));
    assert_eq!(items[0]["vote_average"], json!(7.9));
    assert_eq!(
        items[0]["poster_url"],
        json!("https://image.tmdb.org/t/p/w500/heat.jpg")
    );
    assert_eq!(items[0]["isDownloaded"], json!(true));
    assert_eq!(items[1]["media_type"], json!("tv"));
    assert_eq!(items[1]["existsInLibrary"], json!(false));

    // A movie resolves on Radarr by its TMDB id, a show on Sonarr by its TVDB id
    let movie = app
        .get("/media-server-integrations/request-content/resolve?tmdb_id=949&media_type=movie&title=Heat")
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(movie[0]["integrationId"], json!(radarr));
    assert_eq!(movie[0]["title"], json!("Heat"));
    http.assert_sent(|request| request.url().contains("/movie/lookup") && request.url().contains("tmdb%3A949"));
    let show = app
        .get("/media-server-integrations/request-content/resolve?tmdb_id=1396&media_type=tv&title=Breaking%20Bad")
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(show[0]["integrationId"], json!(sonarr));
    assert_eq!(show[0]["resolvedTmdbId"], json!(1396));
    http.assert_sent(|request| request.url().contains("/series/lookup") && request.url().contains("tvdb%3A81189"));
    Ok(())
}

#[laravel::test]
async fn a_movie_whose_releases_are_all_rejected_warns_its_requester(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let radarr = arr(&alice, "radarr").await?;
    let check = |content_id: i64| MonitorArrSearch {
        integration_id: radarr,
        content_id,
        content_title: "Heat".to_owned(),
        user_id: alice.id,
    };
    let _http = client::fake()
        .with(
            "radarr.test/api/v3/release?movieId=3",
            json!([{"guid": "a", "title": "Heat.2160p", "rejections": ["Not wanted in profile"]}]),
        )
        .with(
            "radarr.test/api/v3/release?movieId=4",
            json!([
                {"guid": "b", "title": "Heat.720p", "rejections": ["Not wanted in profile"]},
                {"guid": "c", "title": "Heat.1080p", "rejections": []},
            ]),
        );

    check(4).dispatch_sync().await?;
    assert_eq!(db::table("notifications").count().await?, 0);

    check(3).dispatch_sync().await?;
    let data: String = db::table("notifications").value("data").await?.expect("the warning");
    let data: Value = serde_json::from_str(&data)?;
    assert_eq!(data["title"], json!("No Approved Releases"));
    assert!(data["body"].as_str().unwrap_or_default().contains("\"Heat\""));
    Ok(())
}

#[laravel::test]
async fn the_detail_sheet_searches_downloads_and_requests_episodes(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let radarr = arr(&alice, "radarr").await?;
    let sonarr = arr(&alice, "sonarr").await?;
    let queue = queue::fake().only::<MonitorArrSearch>();
    let http = client::fake()
        .with(
            "radarr.test/api/v3/release?movieId=3",
            json!([
                {"guid": "bad", "title": "Heat.CAM", "indexerId": 1, "size": 700, "quality": {"quality": {"name": "CAM"}}, "rejections": ["Not wanted"]},
                {"guid": "good", "title": "Heat.1080p", "indexerId": 2, "size": 8_000_000_000_i64, "quality": {"quality": {"name": "Bluray-1080p"}}, "rejections": []},
            ]),
        )
        .with("radarr.test/api/v3/release", json!({}))
        .with("radarr.test/api/v3/command", json!({}))
        .with("sonarr.test/api/v3/episode?seriesId=5&seasonNumber=1", json!([{"id": 51, "episodeNumber": 2}]))
        .with("sonarr.test/api/v3/release?seriesId=5&episodeId=51", json!([]))
        .with("*api.tvmaze.com/lookup/shows*", json!({"id": 77}))
        .with(
            "*api.tvmaze.com/shows/77/episodes*",
            json!([{"season": 1, "number": 2, "name": "Pilot Two", "airdate": "2020-01-08", "summary": "<p>More.</p>"}]),
        )
        .with("sonarr.test/api/v3/episode?seriesId=5", json!([{"seasonNumber": 1, "episodeNumber": 2, "hasFile": true}]));
    let movie =
        json!({"title": "Heat", "tmdbId": 949, "libraryId": 3, "existsInLibrary": true, "integrationId": radarr});
    let series = json!({"title": "Heat Wave", "tvdbId": 81189, "libraryId": 5, "existsInLibrary": true, "integrationId": sonarr});
    const BASE: &str = "/media-server-integrations/request-content";

    // The approved release first
    let found = app
        .post(format!("{BASE}/releases"))
        .acting_as(&alice)
        .json(json!({"integration_id": radarr, "item": movie}))
        .await
        .assert_ok()
        .json();
    assert_eq!(found["success"], json!(true));
    assert_eq!(found["library_id"], json!(3));
    assert_eq!(found["releases"][0]["guid"], json!("good"));
    assert_eq!(found["releases"][0]["quality"], json!("Bluray-1080p"));
    assert_eq!(found["releases"][1]["approved"], json!(false));

    app.post(format!("{BASE}/download"))
        .acting_as(&alice)
        .json(json!({"integration_id": radarr, "library_id": 3, "guid": "bad", "indexer_id": 1}))
        .await
        .assert_json_path("success", true);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "POST"
            && request.url() == "http://radarr.test/api/v3/release"
            && body == json!({"guid": "bad", "indexerId": 1, "movieId": 3})
    });

    app.post(format!("{BASE}/automatic-search"))
        .acting_as(&alice)
        .json(json!({"integration_id": radarr, "item": movie}))
        .await
        .assert_json_path("success", true);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.url() == "http://radarr.test/api/v3/command" && body == json!({"name": "MoviesSearch", "movieIds": [3]})
    });
    queue.assert_pushed_where::<MonitorArrSearch>(|job| job.content_id == 3 && job.delay() == 30.seconds());

    // A series' episodes from TVMaze, with those Sonarr has
    let listed = app
        .post(format!("{BASE}/episodes"))
        .acting_as(&alice)
        .json(json!({"integration_id": sonarr, "item": series}))
        .await
        .assert_ok()
        .json();
    assert_eq!(listed["episodes"][0]["title"], json!("Pilot Two"));
    assert_eq!(listed["episodes"][0]["overview"], json!("More."));
    assert_eq!(listed["downloaded"], json!(["1:2"]));

    let episode = app
        .post(format!("{BASE}/releases"))
        .acting_as(&alice)
        .json(json!({"integration_id": sonarr, "item": series, "season": 1, "episode": 2}))
        .await
        .json();
    assert_eq!(
        (episode["episode_id"].clone(), episode["label"].clone()),
        (json!(51), json!("S01E02"))
    );

    // Someone else's server isn't used
    let bob = user("bob@example.com", json!(["use_integrations"])).await?;
    app.post(format!("{BASE}/releases"))
        .acting_as(&bob)
        .json(json!({"integration_id": radarr, "item": movie}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn request_content_browses_tmdb_by_genre_with_filters(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    arr_with_id(&alice, "radarr", 9201).await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    let http = client::fake()
        .with("*/genre/movie/list*", json!({"genres": [{"id": 28, "name": "Action"}, {"id": 80, "name": "Crime"}]}))
        .with("*/genre/tv/list*", json!({"genres": [{"id": 18, "name": "Drama"}]}))
        .with(
            "*/discover/movie*",
            json!({"total_pages": 3, "results": [
                {"id": 949, "title": "Heat", "release_date": "1995-12-15", "poster_path": "/heat.jpg", "vote_average": 7.9},
            ]}),
        )
        .with("*/watch/providers/movie*", json!({"results": [{"provider_id": 8, "provider_name": "Netflix", "display_priority": 1}]}))
        .with("radarr.test/api/v3/movie", json!([{"tmdbId": 949, "hasFile": false}]));
    const BASE: &str = "/media-server-integrations/request-content";

    let genres = app
        .get(format!("{BASE}/genres"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(genres["movie"][1], json!({"id": 80, "name": "Crime"}));
    assert_eq!(genres["tv"][0]["name"], json!("Drama"));

    let page = app
        .get(format!("{BASE}/browse?type=movie&genres=28,80&page=2&sort=rating&year_from=1990&min_rating=7&providers=8,9&region=GB"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(page["total_pages"], json!(3));
    assert_eq!(page["results"][0]["title"], json!("Heat"));
    assert_eq!(page["results"][0]["existsInLibrary"], json!(true));
    assert_eq!(page["providers"][0], json!({"id": 8, "name": "Netflix"}));
    http.assert_sent(|request| {
        let url = request.url();
        url.contains("/discover/movie?")
            && url.contains("with_genres=28%2C80")
            && url.contains("page=2")
            && url.contains("sort_by=vote_average.desc")
            && url.contains("primary_release_date.gte=1990-01-01")
            && url.contains("vote_average.gte=7")
            // A rating floor brings a vote floor with it
            && url.contains("vote_count.gte=50")
            && url.contains("with_watch_providers=8%7C9")
            && url.contains("watch_region=GB")
    });

    // A region's streaming services, before the filters apply
    app.get(format!("{BASE}/providers?type=movie&region=CA"))
        .acting_as(&alice)
        .await
        .assert_json_path("0.name", "Netflix");

    // No genre picked browses the kind by the filters alone
    app.get(format!("{BASE}/browse?type=movie&genres=&sort=newest"))
        .acting_as(&alice)
        .await
        .assert_json_path("total_pages", 3);
    http.assert_sent(|request| {
        let url = request.url();
        url.contains("/discover/movie?")
            && !url.contains("with_genres")
            && url.contains("sort_by=primary_release_date.desc")
    });
    Ok(())
}

#[laravel::test]
async fn an_aiostreams_profile_is_tested_on_a_title_before_saving(app: Application) -> laravel::Result<()> {
    let _http = client::fake().with(
        "https://aiostreams.test/abc/stream/*",
        json!({"streams": [
            {"name": "Movie.720p", "url": "https://example.com/720p.mkv"},
            {"name": "Movie.2160p.HDR10", "url": "https://example.com/2160p.mkv", "description": "4K\nHDR"},
            {"name": "Movie.1080p", "url": "https://example.com/1080p.mkv"},
        ]}),
    );
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    const PATH: &str = "/media-server-integrations/aiostreams-profiles";
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let integration: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "AIOStreams")
                .set("type", "aiostreams")
                .set("enabled", true)
                .set("manifest_url", "https://aiostreams.test/abc/manifest.json")
                .set("playlist_id", playlist)
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let movie: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("playlist_id", playlist)
                .set("title", "The Odyssey")
                .set("is_custom", true)
                .set("is_vod", true)
                .set("enabled", true)
                .set("aio_integration_id", integration)
                .set("aio_item_id", "tt1234567")
                .set("aio_type", "movie"),
            "id",
        )
        .await?;
    let profile: i64 = db::table("aio_streams_match_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("name", "No HDR")
                .set("rules", json!({})),
            "id",
        )
        .await?;

    // The edit page offers the test; the title search finds the movie
    app.get(format!("{PATH}/{profile}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("form.tabs.0.sections.6.fields.1.input.post", true);
    app.get(format!("{PATH}/test-titles?search=odys"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.value", format!("channel:{movie}"))
        .assert_json_path("0.label", "Movie: The Odyssey");

    // And an episode by its series' name or its own title
    let item = |values: Values| {
        values
            .set("user_id", alice.id)
            .set("playlist_id", playlist)
            .set("import_batch_no", "batch")
    };
    let series: i64 = db::table("series")
        .insert_get_id(item(Values::new().set("name", "Severance")), "id")
        .await?;
    let season: i64 = db::table("seasons")
        .insert_get_id(
            item(Values::new().set("name", "Season 1").set("series_id", series)),
            "id",
        )
        .await?;
    let episode: i64 = db::table("episodes")
        .insert_get_id(
            item(Values::new())
                .set("title", "Good News About Hell")
                .set("season", 1)
                .set("episode_num", 1)
                .set("series_id", series)
                .set("season_id", season)
                .set("is_custom", true)
                .set("aio_item_id", "tt11280740:1:1"),
            "id",
        )
        .await?;
    for search in ["sever", "hell"] {
        app.get(format!("{PATH}/test-titles?search={search}"))
            .acting_as(&alice)
            .await
            .assert_ok()
            .assert_json_count(1)
            .assert_json_path("0.value", format!("episode:{episode}"))
            .assert_json_path("0.label", "Severance S01E01");
    }

    // The form's unsaved rules: HDR is skipped, the rest rank primary then failover
    app.post(format!("{PATH}/test"))
        .acting_as(&alice)
        .json(json!({"test_item": [format!("channel:{movie}")], "name": "No HDR", "avoid_hdr": true, "max_candidates": 1}))
        .await
        .assert_ok()
        .assert_json_count_at("cards", 3)
        .assert_json_path("cards.0.title", "Movie.1080p")
        .assert_json_path("cards.0.badge.label", "Primary")
        .assert_json_path("cards.1.badge.label", "Not selected")
        .assert_json_path("cards.2.title", "Movie.2160p.HDR10")
        .assert_json_path("cards.2.badge.label", "Excluded: HDR")
        .assert_json_path("cards.2.badge.tone", "danger")
        .assert_json_path("cards.2.details", "4K\nHDR");
    app.post(format!("{PATH}/test"))
        .acting_as(&alice)
        .json(json!({"name": "No HDR"}))
        .await
        .assert_ok()
        .assert_json_path("notice", "Pick a title to test the profile on.");
    Ok(())
}
