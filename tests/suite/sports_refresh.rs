//! A sports AED profile's background refresh (the editor's `RefreshSportsAedProfile` and
//! `SportsAedRefresher`): batches of leagues fetched one step at a time with a pause between,
//! soccer kept together, team lists a rate limit holds back waited for by a release, the profile's cached guides cleared only when its games changed (or on
//! a manual refresh), and one queued refresh per profile.

use app::jobs::RefreshSportsAedProfile;
use app::sports::Sports;
use app::sports::refresh::Refresher;
use app::support::php_cache;
use app::support::settings::GeneralSettings;
use app::support::{app_time, storage};
use laravel::db::{self, Json, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::json;
use std::sync::atomic::{AtomicI64, Ordering};

/// The profiles' ids: every test database numbers its rows from 1, and the cache keys named by
/// them are in the Redis the tests running beside each other share.
static PROFILE_IDS: AtomicI64 = AtomicI64::new(8101);

struct Fixture {
    user_id: i64,
}

impl Fixture {
    /// ESPN on, TheSportsDB off.
    async fn new() -> laravel::Result<Self> {
        Self::with_providers(true, false).await
    }

    async fn with_providers(espn: bool, the_sports_db: bool) -> laravel::Result<Self> {
        setting("sports_espn_enabled", json!(espn)).await?;
        setting("sports_tsdb_enabled", json!(the_sports_db)).await?;
        setting("sports_tsdb_api_key", json!("test-paid-key")).await?;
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

    async fn profile(&self, league_ids: &[String]) -> laravel::Result<i64> {
        let id: i64 = db::table("aed_profiles")
            .insert_get_id(
                Values::new()
                    .set("id", PROFILE_IDS.fetch_add(1, Ordering::Relaxed))
                    .set("name", "Sports")
                    .set("user_id", self.user_id)
                    .set("sports_matching", true)
                    .set("sports_league_ids", Json(json!(league_ids)))
                    .set("dummy_epg_days", 2_i16),
                "id",
            )
            .await?;
        // The test Redis outlives the database, whose ids restart
        php_cache::forget_many(&[
            format!("sports:aed:fingerprint:{id}"),
            format!("sports:aed:missing-teams:{id}"),
        ])
        .await;
        Ok(id)
    }
}

async fn setting(name: &str, value: serde_json::Value) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq(name))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", Json(value)),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

/// The leagues offered by the providers that are on.
async fn league_ids() -> laravel::Result<Vec<String>> {
    let sports = Sports::new(&GeneralSettings::load().await?, app_time::instant(), TimeZone::UTC);
    Ok(sports
        .leagues()
        .iter()
        .map(|league| app::support::json::to_string(&league["id"]))
        .collect())
}

/// Each step's release delay, run as the queue would until the job finishes.
async fn run_like_the_queue(job: &RefreshSportsAedProfile) -> laravel::Result<Vec<i64>> {
    let mut delays = Vec::new();
    for attempt in 1..=100 {
        match job.step(attempt).await? {
            Some(delay) => delays.push(delay),
            None => return Ok(delays),
        }
    }
    panic!("the job never finished");
}

fn empty_espn() -> client::HttpFake {
    client::fake().with("*", json!({"events": [], "leagues": [], "sports": []}))
}

#[laravel::test]
async fn gives_way_between_batches_keeping_soccer_together(_app: Application) -> laravel::Result<()> {
    let _http = empty_espn();
    let fixture = Fixture::new().await?;
    let league_ids = league_ids().await?;
    let soccer: Vec<String> = league_ids
        .iter()
        .filter(|id| id.starts_with("soccer/"))
        .cloned()
        .collect();
    let profile_id = fixture.profile(&league_ids).await?;
    let profile = app::epg::aed::AedProfile::find_many(vec![profile_id], None)
        .await?
        .pop()
        .expect("the profile");

    let batches = Refresher::new(&GeneralSettings::load().await?, app_time::instant()).game_batches(&profile);

    assert_eq!(batches[0], soccer);
    assert!(batches[1..].iter().all(|batch| batch.len() <= 30));
    let mut all: Vec<String> = batches.concat();
    all.sort();
    let mut expected = league_ids.clone();
    expected.sort();
    assert_eq!(all, expected);

    let delays = run_like_the_queue(&RefreshSportsAedProfile {
        profile_id,
        force: false,
    })
    .await?;
    assert_eq!(delays[..batches.len() - 1], vec![5; batches.len() - 1]);
    Ok(())
}

#[laravel::test]
async fn clears_the_cached_guides_only_when_games_change(_app: Application) -> laravel::Result<()> {
    let _http = empty_espn();
    let fixture = Fixture::new().await?;
    // The games' fingerprint is cached in Redis by profile id, which the tests running beside
    // this one share. Their profiles are id 1 in their own databases, so this one takes an id of
    // its own, or their refreshes could store the fingerprint this test's first run compares with
    let first = fixture.profile(&["hockey/nhl".to_owned()]).await?;
    let profile_id: i64 = 4_242;
    db::table("aed_profiles")
        .filter(col("id").eq(first))
        .update(Values::new().set("id", profile_id))
        .await?;
    php_cache::forget_many(&[format!("sports:aed:fingerprint:{profile_id}")]).await;
    // Its own playlist id too: the guide's file name has it, in the folder those tests share
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("id", 4_242_i64)
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;
    db::table("channels")
        .insert(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("playlist_id", playlist_id)
                .set("title", "ESPN+ 1")
                .set("aed_profile_id", profile_id),
        )
        .await?;
    let root = storage::disk_root("local").expect("the local disk");
    let guide = root.join(format!(
        "playlist-epg-files/playlists-{playlist_id}-epg.{}.xml",
        app::playlist::output::epg::CACHE_VERSION
    ));
    std::fs::create_dir_all(guide.parent().expect("the folder"))?;
    let refresh = |force| RefreshSportsAedProfile { profile_id, force };

    // The first run has nothing to compare with
    std::fs::write(&guide, "<tv/>")?;
    run_like_the_queue(&refresh(false)).await?;
    assert!(!guide.exists());

    // Unchanged games keep the guide
    std::fs::write(&guide, "<tv/>")?;
    run_like_the_queue(&refresh(false)).await?;
    assert!(guide.exists());

    // A manual refresh clears it whatever changed
    run_like_the_queue(&refresh(true)).await?;
    assert!(!guide.exists());
    Ok(())
}

#[laravel::test]
async fn queues_one_refresh_per_profile(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RefreshSportsAedProfile>();
    let fixture = Fixture::new().await?;
    let profile_id = fixture.profile(&["hockey/nhl".to_owned()]).await?;

    RefreshSportsAedProfile::queue(profile_id).await?;
    RefreshSportsAedProfile::queue(profile_id).await?;

    let pushed = queue.pushed::<RefreshSportsAedProfile>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().profile_id, profile_id);
    assert!(!pushed[0].job().force);
    Ok(())
}

#[laravel::test]
async fn reads_a_few_soccer_leagues_back_after_a_batched_refresh(_app: Application) -> laravel::Result<()> {
    let _http = empty_espn();
    let fixture = Fixture::new().await?;
    let soccer: Vec<String> = league_ids()
        .await?
        .into_iter()
        .filter(|id| id.starts_with("soccer/"))
        .take(5)
        .collect();
    let profile_id = fixture.profile(&soccer).await?;

    run_like_the_queue(&RefreshSportsAedProfile {
        profile_id,
        force: false,
    })
    .await?;

    let now = app_time::instant().as_second();
    let at = |seconds: i64| laravel::time::Timestamp::from_second(seconds).expect("a time");
    let sports = Sports::new(&GeneralSettings::load().await?, app_time::instant(), TimeZone::UTC);
    let (_, complete) = sports
        .cached_fixtures(&soccer, at(now - 12 * 3600), at(now + 2 * 86_400))
        .await;
    assert!(complete);
    Ok(())
}

#[laravel::test]
async fn waits_for_team_lists_by_releasing_never_by_sleeping(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::with_providers(false, true).await?;
    let leagues: Vec<String> = league_ids().await?.into_iter().take(50).collect();
    let today = app_time::instant()
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();
    let events: Vec<serde_json::Value> = leagues
        .iter()
        .enumerate()
        .map(|(index, league)| {
            json!({
                "idEvent": index.to_string(),
                "idLeague": league.rsplit("tsdb.").next(),
                "strEvent": "Vancouver Canucks vs Anaheim Ducks",
                "strTimestamp": format!("{today}T23:00:00"),
                "strStatus": "NS",
                "strPostponed": "no",
                "strHomeTeam": "Vancouver Canucks",
                "strAwayTeam": "Anaheim Ducks",
                "idHomeTeam": "10",
                "idAwayTeam": "20",
            })
        })
        .collect();
    let _http = client::fake()
        .with(
            "www.thesportsdb.com/api/v1/json/*/eventsday.php*",
            json!({"events": events}),
        )
        .with(
            "www.thesportsdb.com/api/v1/json/*/search_all_teams.php*",
            json!({"teams": []}),
        )
        .with(
            "www.thesportsdb.com/api/v2/json/livescore/all",
            json!({"livescore": []}),
        );
    let profile_id = fixture.profile(&leagues).await?;
    // The team lists and the minute's request budget live in the shared test Redis
    let minute = app_time::instant()
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y%m%d%H%M")
        .to_string();
    let mut keys: Vec<String> = leagues
        .iter()
        .map(|league| format!("sports:tsdb:v1:teams:{league}"))
        .collect();
    keys.push(format!("sports:tsdb:v1:budget:{minute}"));
    keys.push("sports:tsdb:v1:paused".to_owned());
    php_cache::forget_many(&keys).await;

    let started = std::time::Instant::now();
    let delays = run_like_the_queue(&RefreshSportsAedProfile {
        profile_id,
        force: false,
    })
    .await?;

    // More team lists than a minute's budget: the job comes back for the rest
    assert!(delays.contains(&60), "{delays:?}");
    assert!(started.elapsed().as_secs() < 30);
    Ok(())
}

#[laravel::test]
async fn the_schedule_queues_each_sports_matching_profile_while_sports_is_on(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RefreshSportsAedProfile>();
    let fixture = Fixture::with_providers(false, false).await?;
    let matching = fixture.profile(&[]).await?;
    db::table("aed_profiles")
        .insert(
            Values::new()
                .set("name", "Plain")
                .set("user_id", fixture.user_id)
                .set("sports_matching", false),
        )
        .await?;
    assert_eq!(app::sports::refresh::queue_aed_refreshes().await?, 0);
    queue.assert_nothing_pushed();

    setting("sports_espn_enabled", json!(true)).await?;
    assert_eq!(app::sports::refresh::queue_aed_refreshes().await?, 1);
    // Already queued
    assert_eq!(app::sports::refresh::queue_aed_refreshes().await?, 1);
    queue.assert_pushed_times::<RefreshSportsAedProfile>(1);
    queue.assert_pushed_where::<RefreshSportsAedProfile>(|job| job.profile_id == matching && !job.force);
    Ok(())
}

#[laravel::test]
async fn forced_refresh_is_not_dropped_by_scheduled_refresh(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RefreshSportsAedProfile>();
    let fixture = Fixture::new().await?;
    let profile_id = fixture.profile(&[]).await?;

    RefreshSportsAedProfile::queue(profile_id).await?;
    RefreshSportsAedProfile::queue_forced(profile_id).await?;
    // A second forced click still deduplicates.
    RefreshSportsAedProfile::queue_forced(profile_id).await?;

    queue.assert_pushed_times::<RefreshSportsAedProfile>(2);
    queue.assert_pushed_where::<RefreshSportsAedProfile>(|job| job.profile_id == profile_id && !job.force);
    queue.assert_pushed_where::<RefreshSportsAedProfile>(|job| job.profile_id == profile_id && job.force);
    Ok(())
}
