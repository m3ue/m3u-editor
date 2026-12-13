//! The playlist viewer's DVR (`GuestDvrRecordingResource`, `GuestDvrRuleResource`): each
//! login sees and changes only its own recordings and rules.

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

struct Fixture {
    uuid: String,
    user_id: i64,
    playlist_id: i64,
    setting_id: i64,
    viewer_id: i64,
    mine: i64,
    owners: i64,
    others: i64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Owner")
                .set("email", "owner@example.com")
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Family")
                .set("uuid", uuid.clone())
                .set("user_id", user_id)
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    let setting_id: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", user_id)
                .set("playlist_id", playlist_id)
                .set("enabled", true),
            "id",
        )
        .await?;
    let mut auths = Vec::new();
    for (name, username) in [("Den", "viewer"), ("Kids", "other")] {
        let auth_id: i64 = db::table("playlist_auths")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("username", username)
                    .set("password", "secret")
                    .set("enabled", true)
                    .set("dvr_enabled", true)
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        db::table("authenticatables")
            .insert(
                Values::new()
                    .set("playlist_auth_id", auth_id)
                    .set("authenticatable_type", "playlist")
                    .set("authenticatable_id", playlist_id),
            )
            .await?;
        auths.push(auth_id);
    }
    let start = laravel::now().timestamp() + std::time::Duration::from_secs(3600);
    let end = start + std::time::Duration::from_secs(3600);
    let mut recordings = Vec::new();
    for (title, auth) in [("Mine", Some(auths[0])), ("Owner's", None), ("Theirs", Some(auths[1]))] {
        let id: i64 = db::table("dvr_recordings")
            .insert_get_id(
                Values::new()
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", user_id)
                    .set("dvr_setting_id", setting_id)
                    .set("playlist_auth_id", auth)
                    .set("title", title)
                    .set("status", "scheduled")
                    .set("scheduled_start", start)
                    .set("scheduled_end", end),
                "id",
            )
            .await?;
        recordings.push(id);
    }
    Ok(Fixture {
        uuid,
        user_id,
        playlist_id,
        setting_id,
        viewer_id: auths[0],
        mine: recordings[0],
        owners: recordings[1],
        others: recordings[2],
    })
}

#[laravel::test]
async fn a_playlist_auth_sees_only_its_own_recordings(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let base = format!("/playlist/v/{}", fixture.uuid);
    let signed_in = app
        .post(format!("{base}/login"))
        .form([("username", "viewer"), ("password", "secret")])
        .await;

    // The DVR pages join the navigation, the DVR's with the session's scheduled count
    app.get(format!("{base}/live"))
        .with_cookies_from(&signed_in)
        .await
        .assert_inertia()
        .equals("shell.nav.3.key", "dvr")
        .equals("shell.nav.3.badge", "1")
        .equals("shell.nav.4.key", "dvr-rules")
        .equals("shell.nav.5.key", "browse-shows");

    app.get(format!("{base}/dvr"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/Dvr")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.title", "Mine")
        .equals("table.rows.0.actions", serde_json::json!(["view", "cancel"]));
    app.get(format!("{base}/dvr/{}", fixture.mine))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/Details")
        .equals("details.0.value", "Mine");
    for other in [fixture.owners, fixture.others] {
        app.get(format!("{base}/dvr/{other}"))
            .with_cookies_from(&signed_in)
            .await
            .assert_not_found();
        app.post(format!("{base}/dvr/{other}/cancel"))
            .with_cookies_from(&signed_in)
            .await
            .assert_not_found();
    }
    Ok(())
}

#[laravel::test]
async fn a_playlist_auth_keeps_its_own_recording_rules(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let base = format!("/playlist/v/{}", fixture.uuid);
    let signed_in = app
        .post(format!("{base}/login"))
        .form([("username", "viewer"), ("password", "secret")])
        .await;

    // A series rule needs its title
    app.post(format!("{base}/dvr-rules"))
        .with_cookies_from(&signed_in)
        .from(&format!("{base}/dvr-rules/create"))
        .form([("type", "series"), ("series_title", "")])
        .await
        .assert_redirect_back_with_errors(&["series_title"]);
    app.post(format!("{base}/dvr-rules"))
        .with_cookies_from(&signed_in)
        .form([("type", "series"), ("series_title", "The Show"), ("enabled", "0")])
        .await
        .assert_redirect_to(format!("{base}/dvr-rules"));
    let (rule_id, auth_id, setting_id): (i64, Option<i64>, i64) = db::table("dvr_recording_rules")
        .select(["id", "playlist_auth_id", "dvr_setting_id"])
        .filter(col("series_title").eq("The Show"))
        .first()
        .await?
        .expect("the rule was created");
    assert_eq!(auth_id, Some(fixture.viewer_id));
    assert_eq!(setting_id, fixture.setting_id);

    app.get(format!("{base}/dvr-rules"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/List")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.created_by", "viewer")
        .equals("table.rows.0.cells.enabled", false);
    app.get(format!("{base}/dvr-rules/{rule_id}/edit"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/RuleForm")
        .equals("form.values.series_title", "The Show");
    app.put(format!("{base}/dvr-rules/{rule_id}/enabled"))
        .with_cookies_from(&signed_in)
        .json(serde_json::json!({"enabled": true}))
        .await
        .assert_redirect();
    let enabled: Option<bool> = db::table("dvr_recording_rules")
        .filter(col("id").eq(rule_id))
        .value("enabled")
        .await?;
    assert_eq!(enabled, Some(true));

    // Another login can't reach it
    let other = app
        .post(format!("{base}/login"))
        .form([("username", "other"), ("password", "secret")])
        .await;
    app.get(format!("{base}/dvr-rules/{rule_id}/edit"))
        .with_cookies_from(&other)
        .await
        .assert_not_found();
    app.delete(format!("{base}/dvr-rules/{rule_id}"))
        .with_cookies_from(&other)
        .await
        .assert_not_found();

    app.delete(format!("{base}/dvr-rules/{rule_id}"))
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to(format!("{base}/dvr-rules"));
    let left = db::table("dvr_recording_rules")
        .filter(col("id").eq(rule_id))
        .count()
        .await?;
    assert_eq!(left, 0);
    Ok(())
}

#[laravel::test]
async fn a_playlist_auth_browses_the_guide_and_records_for_itself(app: Application) -> laravel::Result<()> {
    let _queue = laravel::queue::fake().only::<app::jobs::DvrSchedulerTick>();
    let fixture = fixture().await?;
    db::table("channels")
        .insert(
            Values::new()
                .set("title", "News HD")
                .set("name", "News HD")
                .set("stream_id", "news.us")
                .set("enabled", true)
                .set("user_id", fixture.user_id)
                .set("playlist_id", fixture.playlist_id)
                .set("import_batch_no", "browse"),
        )
        .await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", fixture.user_id), "id")
        .await?;
    let start = laravel::now().timestamp() + std::time::Duration::from_secs(3600);
    db::table("epg_programmes")
        .insert(
            Values::new()
                .set("epg_id", epg)
                .set("epg_channel_id", "news.us")
                .set("title", "Evening News")
                .set("start_time", start)
                .set("end_time", start + std::time::Duration::from_secs(3600)),
        )
        .await?;
    let base = format!("/playlist/v/{}/browse-shows", fixture.uuid);
    let signed_in = app
        .post(format!("/playlist/v/{}/login", fixture.uuid))
        .form([("username", "viewer"), ("password", "secret")])
        .await;

    app.get(format!("{base}?searched=1"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/BrowseShows")
        .equals("browse.fixed_setting", true)
        .equals("browse.base", base.clone())
        .equals("browse.dvr_setting_id", fixture.setting_id)
        .equals("browse.total", 1)
        .equals("browse.shows.0.title", "Evening News");

    app.post(format!("{base}/record-series"))
        .with_cookies_from(&signed_in)
        .json(serde_json::json!({"title": "Evening News", "defaults": true}))
        .await
        .assert_redirect();
    let (auth_id, setting_id): (Option<i64>, i64) = db::table("dvr_recording_rules")
        .select(["playlist_auth_id", "dvr_setting_id"])
        .filter(col("series_title").eq("Evening News"))
        .first()
        .await?
        .expect("the series rule was made");
    assert_eq!(auth_id, Some(fixture.viewer_id));
    assert_eq!(setting_id, fixture.setting_id);
    Ok(())
}
