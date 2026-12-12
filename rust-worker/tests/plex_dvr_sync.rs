//! A Plex DVR's channel map synced to its tuners' HDHR lineups (the editor's `SyncPlexDvrJob`,
//! now `SyncPlexDvr`): HDHR channels matched to Plex's lineup by number, a map already in sync
//! left alone, a DVR Plex dropped forgotten locally, a tuner's failure named, and the debounced
//! queuing the editor's unique lock shares.

use app::jobs::SyncPlexDvr;
use app::media::plex_dvr::{self, Outcome, Waits};
use app::proxy::media_server::Integration;
use laravel::db::{self, Json, Values};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::Value;

const PLAYLIST: &str = "11111111-2222-4333-8444-555555555555";
const LINEUP: &str =
    "lineup://tv.plex.providers.epg.xmltv/http%3A%2F%2Feditor.test%2Fepg.xml#m3u-editor%20XMLTV%20Guide";

async fn integration(attributes: Values) -> laravel::Result<Integration> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let tuners = json!([{
        "device_key": "dev-1",
        "playlist_uuid": PLAYLIST,
        "hdhr_base_url": "http://editor.test/hdhr/",
    }]);
    let id: i64 = db::table("media_server_integrations")
        .insert_get_id(
            attributes
                .set("name", "Den")
                .set("type", "plex")
                .set("host", "plex.test")
                .set("port", 32400)
                .set("api_key", "plex-token")
                .set("enabled", true)
                .set("plex_management_enabled", true)
                .set("plex_dvr_id", "7")
                .set("plex_dvr_tuners", Json(tuners))
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok(Integration::query()
        .filter(Integration::id.eq(id))
        .first()
        .await?
        .expect("the integration"))
}

/// Plex's DVR 7, its XMLTV lineup and its one device mapping `mapped`.
fn dvrs(mapped: Value) -> Value {
    json!({"MediaContainer": {"Dvr": [{
        "key": "7",
        "Lineup": [{"id": LINEUP, "title": "m3u-editor XMLTV Guide"}],
        "Device": [{"key": "dev-1", "ChannelMapping": mapped}],
    }]}})
}

/// Plex's lineup channels, as one (associative) lineup.
fn lineup_channels() -> Value {
    json!({"MediaContainer": {"Lineup": {"Channel": [
        {"channelVcn": "5", "identifier": "plex-5"},
        {"channelVcn": "7", "identifier": "plex-7"},
    ]}}})
}

/// The HDHR lineup: channel 5 Plex knows, 6 it doesn't, and 5 again.
fn hdhr_lineup() -> Value {
    json!([{"GuideNumber": "5"}, {"GuideNumber": "6"}, {"GuideNumber": "5"}])
}

#[laravel::test]
async fn maps_hdhr_channels_to_the_plex_lineup(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with("editor.test/hdhr/lineup.json", hdhr_lineup())
        .with("/butler/RefreshEPGGuides", 200)
        .with("/media/grabbers/devices/dev-1/scan", 200)
        .with("/media/grabbers/devices/dev-1/channelmap*", 200)
        .with("/media/grabbers/devices", json!({"MediaContainer": {"Device": []}}))
        .with("/livetv/epg/lineupchannels*", lineup_channels())
        .with("/livetv/dvrs", dvrs(json!([{"lineupIdentifier": "plex-9"}])));
    let integration = integration(Values::new()).await?;

    let outcome = plex_dvr::sync_channels(&integration, Waits::NONE).await;

    assert_eq!(
        outcome,
        Outcome {
            success: true,
            message: "2 channels synced across 1 tuner(s) - EPG refresh triggered".into(),
            mapped_channels: 2,
            changed: true,
        }
    );
    http.assert_sent(|request| {
        request.method() == "PUT"
            && request.url()
                == "http://plex.test:32400/media/grabbers/devices/dev-1/channelmap?channelsEnabled=plex-5%2C6&channelMappingByKey%5Bplex-5%5D=plex-5&channelMapping%5Bplex-5%5D=plex-5&channelMappingByKey%5B6%5D=6&channelMapping%5B6%5D=6"
            && request.header("X-Plex-Token") == Some("plex-token")
            && request.header("X-Plex-Product") == Some("m3u-editor")
    });
    http.assert_sent(|request| {
        request
            .url()
            .starts_with("http://plex.test:32400/livetv/epg/lineupchannels?lineup=")
            && request.url().contains("tv.plex.providers.epg.xmltv")
    });
    Ok(())
}

#[laravel::test]
async fn leaves_a_map_already_in_sync(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with("editor.test/hdhr/lineup.json", hdhr_lineup())
        .with("/butler/RefreshEPGGuides", 500)
        .with("/media/grabbers/devices/dev-1/scan", 200)
        .with("/media/grabbers/devices", 500)
        .with("/livetv/epg/lineupchannels*", lineup_channels())
        .with(
            "/livetv/dvrs",
            dvrs(json!([
                {"lineupIdentifier": "6"},
                {"channelKey": "plex-5", "enabled": "1"},
                {"lineupIdentifier": "plex-8", "enabled": "0"},
            ])),
        );
    let integration = integration(Values::new()).await?;

    let outcome = plex_dvr::sync_channels(&integration, Waits::NONE).await;

    assert_eq!(
        (outcome.success, outcome.message.as_str(), outcome.changed),
        (true, "2 channels in sync across 1 tuner(s)", false)
    );
    assert!(!http.recorded().iter().any(|(request, _)| request.method() == "PUT"));
    Ok(())
}

#[laravel::test]
async fn forgets_a_dvr_plex_no_longer_has(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("/livetv/dvrs", json!({"MediaContainer": {"Dvr": [{"key": "8"}]}}));
    let integration = integration(Values::new()).await?;

    let outcome = plex_dvr::sync_channels(&integration, Waits::NONE).await;

    assert!(!outcome.success);
    assert_eq!(
        outcome.message,
        "DVR no longer exists in Plex. Local state has been cleaned up. Please re-register the DVR tuner."
    );
    let stored = Integration::query()
        .filter(Integration::id.eq(integration.id))
        .first()
        .await?
        .expect("the integration");
    assert_eq!((stored.plex_dvr_id, stored.plex_dvr_tuners.is_none()), (None, true));
    Ok(())
}

#[laravel::test]
async fn names_the_tuner_that_failed(_app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("editor.test/hdhr/lineup.json", 404)
        .with("/butler/RefreshEPGGuides", client::failed_connection())
        .with("/livetv/dvrs", dvrs(json!([])));
    let integration = integration(Values::new()).await?;

    let outcome = plex_dvr::sync_channels(&integration, Waits::NONE).await;

    assert_eq!(
        (outcome.success, outcome.message),
        (false, format!("{PLAYLIST}: Could not fetch HDHR lineup (HTTP 404)"))
    );
    Ok(())
}

#[laravel::test]
async fn queues_one_debounced_sync_until_it_ran(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncPlexDvr>();
    let _http = client::fake()
        .with("editor.test/hdhr/lineup.json", 404)
        .with("/butler/RefreshEPGGuides", 500)
        .with("/livetv/dvrs", dvrs(json!([])));
    // An id no other test's integration has: the lock lives in Redis, which the tests share
    let id = Some(900_201);
    SyncPlexDvr::forget_lock(id).await;

    // Nothing to sync yet
    assert!(!SyncPlexDvr::queue_if_configured(id, "channel_toggle").await?);
    integration(Values::new().set("id", 900_201)).await?;

    assert!(SyncPlexDvr::queue_if_configured(id, "channel_toggle").await?);
    assert!(SyncPlexDvr::queue_if_configured(id, "group_enable").await?);
    let pushed = queue.pushed::<SyncPlexDvr>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().trigger, "channel_toggle");
    assert_eq!(pushed[0].delay().as_secs(), 30);

    // Once it ran, the next request queues again
    SyncPlexDvr {
        integration_id: id,
        trigger: "channel_toggle".into(),
    }
    .dispatch_sync()
    .await?;
    SyncPlexDvr::queue_if_configured(id, "channel_toggle").await?;
    assert_eq!(queue.pushed::<SyncPlexDvr>().len(), 2);
    Ok(())
}

#[laravel::test]
async fn verifies_a_dvrs_sync(_app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("editor.test/hdhr/lineup.json", hdhr_lineup())
        .with("/livetv/epg/lineupchannels*", lineup_channels())
        .with(
            "/livetv/dvrs/7",
            dvrs(json!([{"channelKey": "5"}, {"channelKey": "6", "enabled": "0"}])),
        )
        .with("/livetv/dvrs", dvrs(json!([])));
    let integration = integration(Values::new()).await?;

    let report = plex_dvr::verify_sync(&integration).await?;
    assert_eq!(report.status, "warning");
    assert_eq!(
        report.summary,
        "1 channel(s) not yet in Plex; 1 channel(s) missing EPG mapping. Try \"Force Sync Channels\" to fix."
    );
    assert_eq!(
        (report.total_channels, report.total_in_plex, report.total_epg_mapped),
        (3, 2, 2)
    );

    // Nothing registered
    db::table("media_server_integrations")
        .filter(db::col("id").eq(integration.id))
        .update(Values::new().set("plex_dvr_id", None::<String>))
        .await?;
    let bare = Integration::query()
        .filter(Integration::id.eq(integration.id))
        .first()
        .await?
        .expect("it");
    assert_eq!(plex_dvr::verify_sync(&bare).await?.status, "not_configured");
    Ok(())
}

#[laravel::test]
async fn removing_the_last_tuner_removes_the_dvr(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("/livetv/dvrs/7", 200);
    let integration = integration(Values::new()).await?;

    assert_eq!(
        plex_dvr::remove_tuner(&integration, "dev-1").await,
        Ok("DVR removed from Plex".to_owned())
    );
    assert!(http.sent().iter().any(|request| *request.method() == "DELETE"));
    let stored = Integration::query()
        .filter(Integration::id.eq(integration.id))
        .first()
        .await?
        .expect("it");
    assert!(stored.plex_dvr_id.is_none() && stored.plex_dvr_tuners.is_none());
    Ok(())
}

#[laravel::test]
async fn scans_every_library(_app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "/library/sections",
            json!({"MediaContainer": {"Directory": [
                {"key": "1", "title": "Films", "type": "movie"},
                {"key": "2", "title": "TV", "type": "show", "refreshing": true},
            ]}}),
        )
        .with("/library/sections/1/refresh", 200)
        .with("/library/sections/2/refresh", 500);
    let integration = integration(Values::new()).await?;

    let libraries = plex_dvr::libraries(&integration).await.expect("libraries");
    assert_eq!(libraries.len(), 2);
    assert!(libraries[1].refreshing);
    assert_eq!(
        plex_dvr::scan_all_libraries(&integration).await,
        Ok("Scan started for 1 libraries. Failed: TV".to_owned())
    );
    Ok(())
}
