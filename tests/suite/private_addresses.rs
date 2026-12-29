//! Servers and streams on private addresses: an admin's always, and other users' only with
//! `allow_private_addresses` on.

use app::http::input::Input;
use app::jobs::StartDvrRecording;
use app::media::aiostreams;
use app::media::arr::Arr;
use app::media::plex_dvr::{self, Waits};
use app::media::server_sync::{self, FormConnection, Login};
use app::models::ArrIntegration;
use app::proxy::failover::{self as resolver, Lookup};
use app::proxy::media_server::Integration;
use app::proxy::source::StreamChannel;
use app::proxy::streams::{self, Failure, StreamRequest};
use app::support::network_guard;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const PRIVATE: &str = "192.168.7.7";

async fn owner(is_admin: bool) -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "unused")
                .set("is_admin", is_admin),
            "id",
        )
        .await
}

async fn server(user_id: i64, host: &str) -> laravel::Result<Integration> {
    let id: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "Den")
                .set("type", "emby")
                .set("host", host)
                .set("port", 8096)
                .set("api_key", "secret-key")
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Integration::query()
        .filter(Integration::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

async fn allow() -> laravel::Result<()> {
    GeneralSettings::save(vec![("allow_private_addresses".into(), json!(true))]).await
}

fn form(user_id: i64, host: &str) -> FormConnection {
    FormConnection {
        user_id,
        kind: "emby".into(),
        host: Some(host.into()),
        port: Some(8096),
        api_key: Some("key".into()),
        ..FormConnection::default()
    }
}

#[laravel::test]
async fn only_an_admins_server_reaches_a_private_address_until_allowed(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", json!({"ServerName": "Den", "Version": "4.9"}));
    let zone = app::support::app_time::timezone(None);
    let member = owner(false).await?;
    let admins = server(owner(true).await?, PRIVATE).await?;
    let members = server(member, PRIVATE).await?;
    let public = server(member, "93.184.216.34").await?;

    // Refused before anything is sent, with the reason
    assert!(!members.is_reachable().await);
    let test = server_sync::test_form_connection(&form(member, PRIVATE), &zone).await?;
    assert!(!test.success);
    assert!(test.message.contains("Settings > General"), "{}", test.message);
    let login = server_sync::authenticate_by_name(&form(member, PRIVATE), "ann", "pw").await;
    assert!(matches!(login, Login::Failed(message) if message.contains("private addresses")));
    let manifest = format!("http://{PRIVATE}/manifest.json");
    assert!(
        server_sync::fetch_manifest(&manifest, member, &zone)
            .await?
            .is_err_and(|message| message.contains("private addresses"))
    );
    assert!(aiostreams::get_owned(&manifest, 5, Some(member)).await.is_err());
    // Nor handed to m3u-proxy or FFmpeg
    assert_eq!(members.direct_stream_url(&Input::default(), "9", "mkv").await, "");
    http.assert_nothing_sent();

    assert!(admins.is_reachable().await);
    assert!(public.is_reachable().await);

    allow().await?;
    assert!(members.is_reachable().await);
    assert!(
        server_sync::test_form_connection(&form(member, PRIVATE), &zone)
            .await?
            .success
    );
    assert!(aiostreams::get_owned(&manifest, 5, Some(member)).await.is_ok());
    assert!(
        members
            .direct_stream_url(&Input::default(), "9", "mkv")
            .await
            .contains(PRIVATE)
    );
    Ok(())
}

/// The transport's own limits, for a name that turns private after the check: a real local
/// server, which nothing may reach by name.
#[laravel::test]
async fn a_guarded_connection_only_reaches_public_addresses(_app: Application) -> laravel::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://localhost:{}/", listener.local_addr()?.port());
    let connected = laravel::task::spawn(async move { listener.accept().await.is_ok() });

    let refused = network_guard::public_only(client::get(url.clone())).send().await;
    assert!(refused.is_err());
    assert!(!connected.is_finished());

    // The same request unguarded does connect
    let _ = client::get(url).timeout(laravel::time::ToSpan::seconds(1)).send().await;
    assert!(connected.await.is_ok_and(|accepted| accepted));
    Ok(())
}

const REFUSAL: &str = "Only admins can use private addresses";

async fn channel(user_id: i64, url: &str) -> laravel::Result<i64> {
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "One")
                .set("url", url)
                .set("user_id", user_id)
                .set("playlist_id", playlist),
            "id",
        )
        .await
}

async fn failover(user_id: i64, channel_id: i64, url: &str, sort: i64) -> laravel::Result<()> {
    let backup = channel(user_id, url).await?;
    db::table("channel_failovers")
        .insert(
            Values::new()
                .set("channel_id", channel_id)
                .set("channel_failover_id", backup)
                .set("sort", sort)
                .set("user_id", user_id),
        )
        .await?;
    Ok(())
}

/// Plays a channel, answering what the proxy was asked to create.
async fn play(channel_id: i64) -> Result<Value, Failure> {
    let http = client::fake()
        .with(
            "*/streams/by-metadata*",
            json!({"matching_streams": [], "total_matching": 0}),
        )
        .with("*/streams", json!({"stream_id": "one"}));
    let settings = GeneralSettings::load().await?;
    let root = "http://editor.example".to_owned();
    let request = StreamRequest {
        input: Input::default(),
        ip: None,
        user_agent: None,
        root_url: root.clone(),
        scheme_and_host: root.clone(),
        base_url: root,
        timezone: settings.timezone(),
        settings,
        requested_channel_id: None,
        requested_episode_id: None,
    };
    let channel = StreamChannel::find(channel_id, false).await?.expect("the channel");
    let playlist = channel.effective_playlist().await?.expect("its playlist");
    streams::channel_url(&request, playlist, channel, None, None, None, true).await?;
    Ok(http
        .sent()
        .into_iter()
        .find(|request| request.url().ends_with("/streams"))
        .expect("a stream")
        .json()
        .expect("a JSON body"))
}

#[laravel::test]
async fn radarr_and_sonarr_are_held_to_it(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", json!({"version": "5.1.0"}));
    let arr = |user_id: i64, url: String| async move {
        let id: i64 = db::table("arr_integrations")
            .insert_get_id(
                Values::new()
                    .set("name", "Radarr")
                    .set("type", "radarr")
                    .set("url", url)
                    .set("api_key", laravel::crypt::encrypt_string("key")?)
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        ArrIntegration::query().find(id).await?.or_abort(404)
    };
    let member = owner(false).await?;
    let members = arr(member, format!("http://{PRIVATE}:7878")).await?;
    let error = Arr::make(&members)?.status().await.expect_err("refused");
    assert!(error.contains(REFUSAL), "{error}");
    assert!(Arr::make(&members)?.search("Dune").await.is_err());
    http.assert_nothing_sent();

    let admins = arr(owner(true).await?, format!("http://{PRIVATE}:7878")).await?;
    assert!(Arr::make(&admins)?.status().await.is_ok());
    let public = arr(member, "http://93.184.216.34:7878".into()).await?;
    assert!(Arr::make(&public)?.status().await.is_ok());
    allow().await?;
    assert!(Arr::make(&members)?.status().await.is_ok());
    Ok(())
}

#[laravel::test]
async fn a_channel_on_a_private_address_only_plays_for_an_admin_until_allowed(
    _app: Application,
) -> laravel::Result<()> {
    let url = format!("http://{PRIVATE}/live.ts");
    let member = owner(false).await?;
    let members = channel(member, &url).await?;
    let admins = channel(owner(true).await?, &url).await?;

    let Err(Failure::Error(error)) = play(members).await else {
        panic!("a private channel played");
    };
    assert!(error.to_string().contains(REFUSAL), "{error}");
    // An admin's plays, with no limit on the proxy's redirects
    let sent = play(admins).await.expect("played");
    assert_eq!(sent["url"], json!(url));
    assert_eq!(sent.get("private_origins"), None);

    // A public one plays held to public addresses, without its private failover
    let public = channel(member, "http://93.184.216.34/live.ts").await?;
    failover(member, public, &url, 1).await?;
    failover(member, public, "http://93.184.216.35/live.ts", 2).await?;
    let sent = play(public).await.expect("played");
    assert_eq!(
        sent["private_origins"],
        json!(network_guard::stream_origins(Some(member)).await)
    );
    assert_eq!(sent["failover_urls"], json!(["http://93.184.216.35/live.ts"]));
    // Nor does the resolver the proxy asks later hand it out
    let next = resolver::resolve_channel(
        public,
        Lookup {
            playlist_uuid: "",
            context_uuid: "",
            source_uuid: None,
            current_url: "http://93.184.216.34/live.ts",
            index: 0,
            status_code: None,
        },
    )
    .await;
    assert_eq!(next["next_url"], json!("http://93.184.216.35/live.ts"));

    allow().await?;
    assert_eq!(play(members).await.expect("played").get("private_origins"), None);
    Ok(())
}

/// The editor serves its own recordings, on whatever address it has.
#[laravel::test]
async fn the_editors_own_urls_stream_for_everyone(_app: Application) -> laravel::Result<()> {
    let origins = network_guard::stream_origins(Some(owner(false).await?)).await;
    let own = format!("{}/dvr/signed/one.ts", app::support::url::console_root());
    assert!(
        network_guard::check_stream_source(&own, origins.as_deref())
            .await
            .is_ok()
    );
    // The same host on another port isn't the editor
    for url in [
        "http://localhost:9/one.ts",
        "http://169.254.169.254/latest",
        "http://[::1]:5432/",
    ] {
        assert!(
            network_guard::check_stream_source(url, origins.as_deref())
                .await
                .is_err(),
            "{url}"
        );
    }
    Ok(())
}

#[laravel::test]
async fn a_recording_is_held_to_its_owners_reach(_app: Application) -> laravel::Result<()> {
    let _broadcasts = laravel::broadcast::fake();
    let http = client::fake().with("*", json!({"matching_streams": []}));
    let member = owner(false).await?;
    let channel_id = channel(member, &format!("http://{PRIVATE}/live.ts")).await?;
    let playlist_id: i64 = db::table("channels")
        .filter(db::col("id").eq(channel_id))
        .value("playlist_id")
        .await?
        .expect("a playlist");
    let setting_id: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", member)
                .set("playlist_id", playlist_id)
                .set("enabled", true),
            "id",
        )
        .await?;
    // Its start lock is in the shared Redis, by id
    let id: i64 = 910_900;
    db::table("dvr_recordings")
        .insert(
            Values::new()
                .set("id", id)
                .set("uuid", laravel::str::uuid())
                .set("user_id", member)
                .set("dvr_setting_id", setting_id)
                .set("channel_id", channel_id)
                .set("title", "Show")
                .set("status", "scheduled")
                .set("scheduled_start", laravel::now())
                .set("scheduled_end", laravel::now()),
        )
        .await?;
    let _ = StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await;

    let message: Option<String> = db::table("dvr_recordings")
        .filter(db::col("id").eq(id))
        .value("error_message")
        .await?;
    assert!(message.is_some_and(|message| message.contains(REFUSAL)));
    assert!(!http.sent().iter().any(|request| request.url().contains("/broadcast/")));
    Ok(())
}

async fn allow_sources() -> laravel::Result<()> {
    GeneralSettings::save(vec![("allow_private_sources".into(), json!(true))]).await
}

/// Playlist and EPG sources have a setting of their own, which their channels follow.
#[laravel::test]
async fn sources_follow_their_own_setting(_app: Application) -> laravel::Result<()> {
    let member = owner(false).await?;
    allow().await?;
    assert!(!network_guard::sources_reach_private(member).await?);

    GeneralSettings::save(vec![("allow_private_addresses".into(), json!(false))]).await?;
    allow_sources().await?;
    assert!(network_guard::sources_reach_private(member).await?);
    assert!(network_guard::stream_origins(Some(member)).await.is_none());
    assert!(!network_guard::servers_reach_private(Some(member)).await);
    Ok(())
}

fn sources_refused_app() -> Application {
    app::testing::configure()
        .with_env("ALLOW_PRIVATE_SOURCE_URLS", "false")
        .create()
}

fn sources_allowed_app() -> Application {
    app::testing::configure()
        .with_env("ALLOW_PRIVATE_SOURCE_URLS", "true")
        .create()
}

#[laravel::test(app = sources_refused_app)]
async fn the_environment_refuses_sources_the_setting_allows(_app: Application) -> laravel::Result<()> {
    allow_sources().await?;
    assert!(!network_guard::sources_reach_private(owner(false).await?).await?);
    assert!(network_guard::sources_reach_private(owner(true).await?).await?);
    Ok(())
}

/// The toggle shows the environment's value, locked, and saving leaves the setting alone.
#[laravel::test(app = sources_allowed_app)]
async fn the_environment_locks_the_sources_toggle(app: Application) -> laravel::Result<()> {
    assert!(network_guard::sources_reach_private(owner(false).await?).await?);
    let id = owner(true).await?;
    let admin = app::models::User::query()
        .filter(app::models::User::id.eq(id))
        .first()
        .await?
        .or_abort(404)?;
    app.get("/settings/general")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.allow_private_sources", true);
    app.put("/settings/general")
        .acting_as(&admin)
        .json(json!({"allow_private_sources": true}))
        .await
        .assert_redirect();
    assert!(!GeneralSettings::load().await?.bool("allow_private_sources", false));
    Ok(())
}

fn override_app() -> Application {
    app::testing::configure()
        .with_env("PROXY_URL_OVERRIDE", "http://192.168.7.1:36400/")
        .create()
}

/// Network channels are written with the Proxy URL Override, from the environment or the setting.
#[laravel::test(app = override_app)]
async fn the_environments_url_override_is_the_editors_own(_app: Application) -> laravel::Result<()> {
    assert_own_address("http://192.168.7.1:36400", "http://192.168.7.1:6379").await
}

#[laravel::test]
async fn the_url_override_setting_is_the_editors_own(_app: Application) -> laravel::Result<()> {
    GeneralSettings::save(vec![("url_override".into(), json!("http://192.168.7.1:36400"))]).await?;
    assert_own_address("http://192.168.7.1:36400", "http://192.168.7.1:6379").await
}

async fn assert_own_address(own: &str, other: &str) -> laravel::Result<()> {
    let member = owner(false).await?;
    let network = channel(member, &format!("{own}/network/one/live.m3u8")).await?;
    assert!(play(network).await.is_ok());
    let elsewhere = channel(member, &format!("{other}/live.ts")).await?;
    assert!(play(elsewhere).await.is_err());
    Ok(())
}

/// Registering a tuner fetches whatever address the server's owner typed.
#[laravel::test]
async fn a_tuner_is_only_fetched_where_its_owner_may_reach(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", json!([{"GuideNumber": "1"}]));
    let member = owner(false).await?;
    let plex = server(member, "93.184.216.34").await?;
    let waits = Waits {
        guide_refresh: std::time::Duration::ZERO,
        device_scan: std::time::Duration::ZERO,
    };
    let register =
        async |hdhr: &str| plex_dvr::add_device(&plex, hdhr, "http://epg.test", "us", "en", "one", waits).await;

    let private = format!("http://{PRIVATE}:5004/hdhr");
    let refused = register(&private).await.unwrap_err();
    assert!(refused.contains("private addresses"), "{refused}");
    http.assert_nothing_sent();

    // The editor's own tuner still is
    let own = format!("{}/one/hdhr", app::support::url::console_root());
    let _ = register(&own).await;
    http.assert_sent(|request| request.url() == format!("{own}/discover.json"));

    allow().await?;
    let _ = register(&private).await;
    http.assert_sent(|request| request.url() == format!("{private}/discover.json"));
    Ok(())
}

/// What a recording of a public channel sends the proxy, which has the channel open or not.
async fn recorded(id: i64, owner: i64, open: bool) -> laravel::Result<Value> {
    let _broadcasts = laravel::broadcast::fake();
    let channel_id = channel(owner, "http://93.184.216.34/live.ts").await?;
    let live = json!({"stream_id": "live", "metadata": {"original_channel_id": channel_id}});
    let streams = if open { vec![live] } else { Vec::new() };
    let http = client::fake()
        .with("/streams/by-metadata*", json!({"matching_streams": streams}))
        .with("/broadcast/*/start", json!({"status": "running"}));
    let playlist_id: i64 = db::table("channels")
        .filter(db::col("id").eq(channel_id))
        .value("playlist_id")
        .await?
        .expect("a playlist");
    let setting_id: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", owner)
                .set("playlist_id", playlist_id)
                .set("enabled", true),
            "id",
        )
        .await?;
    db::table("dvr_recordings")
        .insert(
            Values::new()
                .set("id", id)
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner)
                .set("dvr_setting_id", setting_id)
                .set("channel_id", channel_id)
                .set("title", "Show")
                .set("status", "scheduled")
                .set("scheduled_start", laravel::now())
                .set("scheduled_end", laravel::now()),
        )
        .await?;
    StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await?;
    let start = http
        .sent()
        .into_iter()
        .find(|request| request.url().ends_with("/start"));
    Ok(start.expect("a broadcast start").json().expect("a JSON body"))
}

/// The proxy holds a recording's redirects and playlists to what its source is held to.
#[laravel::test]
async fn a_recording_is_sent_with_its_owners_limits(_app: Application) -> laravel::Result<()> {
    let member = owner(false).await?;
    let own = network_guard::stream_origins(Some(member)).await.expect("limited");
    let sent = recorded(910_901, member, false).await?;
    assert_eq!(sent["private_origins"], json!(own));

    // The proxy's own stream is reached wherever the proxy is
    let sent = recorded(910_902, member, true).await?;
    let url = sent["stream_url"].as_str().expect("a URL");
    assert!(url.ends_with("/stream/live"), "{url}");
    let reachable: Vec<&str> = own.iter().map(String::as_str).chain([url]).collect();
    assert_eq!(sent["private_origins"], json!(reachable));

    let sent = recorded(910_903, owner(true).await?, false).await?;
    assert_eq!(sent.get("private_origins"), None);
    Ok(())
}
