//! A rule or scheduled recording pinned to a channel that's deleted keeps a channel (#1928): it
//! moves to the playlist's channel of the same name (a sync makes a new row when a channel's
//! group changes), and a series rule with nothing left to pin it is switched off rather than
//! matching every channel.

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

struct Setup {
    user: i64,
    playlist: i64,
    setting: i64,
}

async fn setup() -> laravel::Result<Setup> {
    let user: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "bob")
                .set("email", "bob@example.com")
                .set("password", "unused")
                .set("is_admin", false)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user),
            "id",
        )
        .await?;
    let setting: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", user)
                .set("playlist_id", playlist)
                .set("storage_disk", "dvr")
                .set("enabled", true),
            "id",
        )
        .await?;
    Ok(Setup {
        user,
        playlist,
        setting,
    })
}

async fn channel(setup: &Setup, title: &str, tvg_id: &str) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", title)
                .set("name", title)
                .set("stream_id", tvg_id)
                .set("enabled", true)
                .set("user_id", setup.user)
                .set("playlist_id", setup.playlist)
                .set("import_batch_no", "channels"),
            "id",
        )
        .await
}

async fn series_rule(setup: &Setup, title: &str, channel: i64) -> laravel::Result<i64> {
    db::table("dvr_recording_rules")
        .insert_get_id(
            Values::new()
                .set("user_id", setup.user)
                .set("dvr_setting_id", setup.setting)
                .set("type", "series")
                .set("series_title", title)
                .set("channel_id", channel)
                .set("enabled", true),
            "id",
        )
        .await
}

async fn rule(id: i64) -> laravel::Result<(Option<i64>, bool)> {
    db::table("dvr_recording_rules")
        .select(["channel_id", "enabled"])
        .filter(col("id").eq(id))
        .first::<(Option<i64>, bool)>()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn a_rule_and_its_timer_follow_the_channel_a_sync_remade(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let before = channel(&setup, "Küsten TV", "legacy.11").await?;
    let other = channel(&setup, "Stadt TV", "legacy.12").await?;
    // The same channel after a group change: a new row
    let after = channel(&setup, "Küsten TV", "legacy.11").await?;
    let rule_id = series_rule(&setup, "Audit Series", before).await?;
    let control = series_rule(&setup, "Control Show", other).await?;
    let start = laravel::now();
    let timer: i64 = db::table("dvr_recordings")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", setup.user)
                .set("dvr_setting_id", setup.setting)
                .set("dvr_recording_rule_id", rule_id)
                .set("channel_id", before)
                .set("title", "Audit Series One")
                .set("status", "scheduled")
                .set("scheduled_start", start.clone())
                .set("scheduled_end", start),
            "id",
        )
        .await?;

    app::playlist::channels::delete(&[before]).await?;

    assert_eq!(rule(rule_id).await?, (Some(after), true));
    assert_eq!(rule(control).await?, (Some(other), true));
    let pinned: Option<i64> = db::table("dvr_recordings")
        .filter(col("id").eq(timer))
        .value("channel_id")
        .await?
        .flatten();
    assert_eq!(pinned, Some(after));
    Ok(())
}

#[laravel::test]
async fn a_series_rule_left_without_a_channel_is_switched_off(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let gone = channel(&setup, "Küsten TV", "legacy.11").await?;
    channel(&setup, "Stadt TV", "legacy.12").await?;
    let rule_id = series_rule(&setup, "Audit Series", gone).await?;

    app::playlist::channels::delete(&[gone]).await?;

    // Not left enabled with no channel, which matches every channel of the playlist
    assert_eq!(rule(rule_id).await?, (None, false));
    let told: u64 = db::table("notifications")
        .filter(col("notifiable_id").eq(setup.user) & col("data").like("%Audit Series%"))
        .count()
        .await?;
    assert_eq!(told, 1);
    Ok(())
}

#[laravel::test]
async fn a_rule_pinned_to_its_guide_channel_keeps_running(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let gone = channel(&setup, "Küsten TV", "legacy.11").await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", "Guide")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", setup.user),
            "id",
        )
        .await?;
    let epg_channel: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "Küsten TV")
                .set("channel_id", "legacy.11")
                .set("epg_id", epg)
                .set("user_id", setup.user),
            "id",
        )
        .await?;
    let rule_id = series_rule(&setup, "Audit Series", gone).await?;
    db::table("dvr_recording_rules")
        .filter(col("id").eq(rule_id))
        .update(Values::new().set("epg_channel_id", epg_channel))
        .await?;

    app::playlist::channels::delete(&[gone]).await?;

    // Its guide channel still scopes it
    assert_eq!(rule(rule_id).await?, (None, true));
    Ok(())
}

#[laravel::test]
async fn a_sync_that_regroups_a_channel_keeps_its_rule_on_it(_app: Application) -> laravel::Result<()> {
    use app::playlist::import::complete;

    let setup = setup().await?;
    let group = |name: &str, batch: &str| {
        db::table("groups").insert_get_id(
            Values::new()
                .set("name", name)
                .set("user_id", setup.user)
                .set("playlist_id", setup.playlist)
                .set("import_batch_no", batch.to_owned()),
            "id",
        )
    };
    let nord: i64 = group("Nord", "previous").await?;
    let sud: i64 = group("Süd", "this-run").await?;
    let in_group = |id: i64, group: i64, batch: &'static str| {
        db::table("channels")
            .filter(col("id").eq(id))
            .update(Values::new().set("group_id", group).set("import_batch_no", batch))
    };
    // A in Nord from the previous run, and this run's A (now in Süd, so a new row) and B
    let before = channel(&setup, "Küsten TV", "legacy.11").await?;
    in_group(before, nord, "previous").await?;
    let after = channel(&setup, "Küsten TV", "legacy.11").await?;
    in_group(after, sud, "this-run").await?;
    let other = channel(&setup, "Stadt TV", "legacy.12").await?;
    in_group(other, sud, "this-run").await?;
    let rule_id = series_rule(&setup, "Audit Series", before).await?;

    complete::complete(&complete::Options {
        playlist_id: setup.playlist,
        user_id: setup.user,
        batch_no: "this-run".into(),
        started_at: 0.0,
        is_new: false,
        max_hit: false,
        running_live_import: true,
        running_vod_import: false,
        running_series_import: false,
        previous_series_batch_no: None,
        invalidate: complete::Invalidation {
            enabled: false,
            threshold: 100,
            group_threshold: 50,
            series_threshold: 100,
        },
        sync_logs_disabled: true,
        log_limit: 250_000,
        timezone: None,
        queued_at: None,
    })
    .await?;

    let left: u64 = db::table("channels").filter(col("id").eq(before)).count().await?;
    assert_eq!(left, 0, "the sync removed A's old row");
    assert_eq!(rule(rule_id).await?, (Some(after), true));
    Ok(())
}
