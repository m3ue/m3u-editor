//! An EPG map's page: its last run, the candidate review (apply, change, skip, bulk actions,
//! build and reset) and the mapped channels (unmap).

use app::jobs::BuildEpgMapCandidates;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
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

struct Setup {
    alice: User,
    bob: User,
    map: i64,
    news: i64,
    sports: i64,
    extra: i64,
    news_epg: i64,
    sports_epg: i64,
    other_epg: i64,
}

async fn setup() -> laravel::Result<Setup> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = insert(
        "epgs",
        Values::new()
            .set("name", "Guide")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    let provider = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    let map = insert(
        "epg_maps",
        Values::new()
            .set("name", "Guide -> Provider mapping")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id)
            .set("epg_id", guide)
            .set("playlist_id", provider)
            .set("status", "completed")
            .set("progress", 100.0)
            .set("total_channel_count", 2)
            .set("created_at", laravel::now()),
    )
    .await?;
    let epg_channel = |name: &'static str, display: &'static str| {
        let user_id = alice.id;
        async move {
            insert(
                "epg_channels",
                Values::new()
                    .set("name", name)
                    .set("display_name", display)
                    .set("channel_id", format!("{}.example", name.to_lowercase()))
                    .set("epg_id", guide)
                    .set("user_id", user_id),
            )
            .await
        }
    };
    let news_epg = epg_channel("News", "News HD").await?;
    let sports_epg = epg_channel("Sports", "").await?;
    let other_epg = epg_channel("Other", "Other Channel").await?;
    let channel = |name: &'static str| {
        let user_id = alice.id;
        async move {
            insert(
                "channels",
                Values::new()
                    .set("name", name)
                    .set("title", name)
                    .set("user_id", user_id)
                    .set("playlist_id", provider)
                    .set("is_vod", false),
            )
            .await
        }
    };
    let news = channel("News Channel").await?;
    let sports = channel("Sports Channel").await?;
    let extra = channel("Extra Channel").await?;
    Ok(Setup {
        alice,
        bob,
        map,
        news,
        sports,
        extra,
        news_epg,
        sports_epg,
        other_epg,
    })
}

async fn candidate(map: i64, channel: i64, name: &str, epg: Option<i64>, values: Values) -> laravel::Result<i64> {
    insert(
        "epg_map_candidates",
        values
            .set("epg_map_id", map)
            .set("channel_id", channel)
            .set("original_name", name)
            .set("epg_channel_id", epg),
    )
    .await
}

async fn mapped(channel: i64) -> laravel::Result<Option<i64>> {
    db::table("channels")
        .filter(col("id").eq(channel))
        .value::<Option<i64>>("epg_channel_id")
        .await
        .map(Option::flatten)
}

async fn status(candidate: i64) -> laravel::Result<String> {
    db::table("epg_map_candidates")
        .filter(col("id").eq(candidate))
        .value::<String>("status")
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn shows_the_candidate_review(app: Application) -> laravel::Result<()> {
    let s = setup().await?;
    let news = candidate(
        s.map,
        s.news,
        "News Channel",
        Some(s.news_epg),
        Values::new()
            .set("normalized_name", "news channel")
            .set("top_confidence", 92)
            .set("top_reason", "exact")
            .set("top_matched_value", "News HD")
            .set("is_exact", true)
            .set(
                "alternatives",
                json!([{"epg_channel_id": s.other_epg, "display_name": "Other Channel", "confidence": 61, "reason": "fuzzy"}]),
            ),
    )
    .await?;
    let sports = candidate(
        s.map,
        s.sports,
        "Sports Channel",
        Some(s.sports_epg),
        Values::new().set("top_confidence", 65),
    )
    .await?;
    candidate(s.map, s.extra, "Old", None, Values::new().set("status", "skipped")).await?;

    app.get(format!("/epg-maps/{}", s.map))
        .acting_as(&s.alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epg-maps/Show")
        .equals("map.status", "Completed")
        .equals("map.progress", "Complete")
        .equals("map.active", false)
        .equals("relation", "candidates")
        .equals("candidate_count", 3)
        .equals("mapped_count", 0)
        .equals("actions.0.name", "build")
        .equals("actions.0.label", "Rebuild Candidates")
        .equals("table.active_tab", "pending")
        .equals("table.tabs.0.badge", 2)
        .equals("table.tabs.2.badge", 1)
        .equals("table.tabs.4.badge", 3)
        .equals("table.pagination.total", 2)
        .equals("table.rows.0.key", news.to_string())
        .equals("table.rows.0.cells.top_confidence", "92%")
        .equals("table.rows.0.cells.alternatives", "1")
        .equals("table.rows.0.cells.status", "Pending")
        .equals("table.rows.0.actions", json!(["apply", "change", "skip"]))
        .equals("table.rows.0.values.epg_channel_id", s.news_epg.to_string())
        .equals(
            "table.rows.0.overrides.apply.confirm.description",
            "Set News Channel to News HD?",
        )
        .equals("table.rows.1.key", sports.to_string())
        // Without a matched value, the confirmation names the EPG channel
        .equals(
            "table.rows.1.overrides.apply.confirm.description",
            "Set Sports Channel to Sports?",
        )
        .equals("table.rows.1.actions", json!(["apply", "skip"]));

    // The skipped tab, and someone else's map
    app.get(format!("/epg-maps/{}?activeTab=skipped", s.map))
        .acting_as(&s.alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.actions", json!([]));
    app.get(format!("/epg-maps/{}", s.map))
        .acting_as(&s.bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn applying_changing_and_skipping_candidates(app: Application) -> laravel::Result<()> {
    let s = setup().await?;
    let news = candidate(
        s.map,
        s.news,
        "News Channel",
        Some(s.news_epg),
        Values::new().set("alternatives", json!([{"epg_channel_id": s.other_epg}])),
    )
    .await?;
    let sports = candidate(s.map, s.sports, "Sports Channel", Some(s.sports_epg), Values::new()).await?;
    let path = format!("/epg-maps/{}", s.map);

    // A channel outside the row's candidates is refused, then an alternative applies
    app.post(format!("{path}/candidates/{news}/change"))
        .acting_as(&s.alice)
        .from(&path)
        .json(json!({"epg_channel_id": s.sports_epg.to_string(), "manual_epg_channel_id": []}))
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.news).await?, None);
    app.post(format!("{path}/candidates/{news}/change"))
        .acting_as(&s.alice)
        .from(&path)
        .json(json!({"epg_channel_id": s.other_epg.to_string(), "manual_epg_channel_id": []}))
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.news).await?, Some(s.other_epg));
    assert_eq!(status(news).await?, "applied");

    // Someone else can't, and a skip resolves the row
    app.post(format!("{path}/candidates/{sports}/skip"))
        .acting_as(&s.bob)
        .await
        .assert_not_found();
    app.post(format!("{path}/candidates/{sports}/skip"))
        .acting_as(&s.alice)
        .from(&path)
        .await
        .assert_redirect_to(&path);
    assert_eq!(status(sports).await?, "skipped");

    // The bulk apply takes only pending rows with a top candidate
    let again = candidate(s.map, s.extra, "Extra Channel", Some(s.sports_epg), Values::new()).await?;
    app.post(format!("{path}/candidates/apply"))
        .acting_as(&s.alice)
        .from(&path)
        .json(json!({"keys": [sports.to_string(), again.to_string()]}))
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.sports).await?, None);
    assert_eq!(mapped(s.extra).await?, Some(s.sports_epg));
    assert_eq!(status(again).await?, "applied");

    // The manual search: the map's EPG's channels
    let found = app
        .get(format!("{path}/epg-channels?search=other"))
        .acting_as(&s.alice)
        .await;
    found.assert_ok();
    assert_eq!(found.json()[0]["value"], json!(s.other_epg.to_string()));
    assert_eq!(found.json()[0]["label"], json!("Other [Guide]"));

    app.delete(format!("{path}/candidates"))
        .acting_as(&s.alice)
        .from(&path)
        .json(json!({"keys": [news.to_string()]}))
        .await
        .assert_redirect_to(&path);
    assert_eq!(db::table("epg_map_candidates").count().await?, 2);
    Ok(())
}

#[laravel::test]
async fn building_and_resetting_candidates(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<BuildEpgMapCandidates>();
    let s = setup().await?;
    candidate(s.map, s.news, "News Channel", Some(s.news_epg), Values::new()).await?;
    let path = format!("/epg-maps/{}", s.map);

    app.post(format!("{path}/candidates/build"))
        .acting_as(&s.alice)
        .from(&path)
        .await
        .assert_redirect_to(&path);
    queue.assert_pushed_times::<BuildEpgMapCandidates>(1);
    assert_eq!(db::table("epg_map_candidates").count().await?, 0);

    // While it builds: polling fast, a progress bar, Reset, and no second build
    app.get(&path)
        .acting_as(&s.alice)
        .await
        .assert_inertia()
        .equals("map.active", true)
        .equals("map.building", 0.0)
        .equals("actions.0.disabled", true)
        .equals("actions.1.name", "reset");
    app.post(format!("{path}/candidates/build"))
        .acting_as(&s.alice)
        .await
        .assert_forbidden();

    app.post(format!("{path}/candidates/reset"))
        .acting_as(&s.alice)
        .from(&path)
        .await
        .assert_redirect_to(&path);
    let building: bool = db::table("epg_maps")
        .filter(col("id").eq(s.map))
        .value("candidates_building")
        .await?
        .or_abort(404)?;
    assert!(!building);
    Ok(())
}

#[laravel::test]
async fn applying_a_candidate_clears_the_playlists_cached_guide(app: Application) -> laravel::Result<()> {
    let s = setup().await?;
    let news = candidate(s.map, s.news, "News Channel", Some(s.news_epg), Values::new()).await?;
    let sports = candidate(s.map, s.sports, "Sports Channel", Some(s.sports_epg), Values::new()).await?;
    let path = format!("/epg-maps/{}", s.map);
    let playlist_id: i64 = db::table("channels")
        .filter(col("id").eq(s.news))
        .value("playlist_id")
        .await?
        .or_abort(404)?;
    let root = app::support::storage::disk_root("local").expect("the local disk");
    let guides = [false, true].map(|compressed| {
        let extension = if compressed { "xml.gz" } else { "xml" };
        root.join(format!(
            "playlist-epg-files/playlists-{playlist_id}-epg.{}.{extension}",
            app::playlist::output::epg::CACHE_VERSION
        ))
    });
    let cache = || -> std::io::Result<()> {
        for guide in &guides {
            std::fs::create_dir_all(guide.parent().expect("the folder"))?;
            std::fs::write(guide, "<tv/>")?;
        }
        Ok(())
    };

    // Apply
    cache()?;
    app.post(format!("{path}/candidates/{news}/apply"))
        .acting_as(&s.alice)
        .from(&path)
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.news).await?, Some(s.news_epg));
    assert!(guides.iter().all(|guide| !guide.exists()));

    // Change
    cache()?;
    app.post(format!("{path}/candidates/{sports}/change"))
        .acting_as(&s.alice)
        .from(&path)
        .json(json!({"epg_channel_id": s.sports_epg.to_string(), "manual_epg_channel_id": []}))
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.sports).await?, Some(s.sports_epg));
    assert!(guides.iter().all(|guide| !guide.exists()));
    Ok(())
}

#[laravel::test]
async fn a_reset_or_newer_build_stops_the_builds_queued_before_it(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<BuildEpgMapCandidates>();
    let s = setup().await?;
    let path = format!("/epg-maps/{}", s.map);
    for step in ["build", "reset", "build", "reset", "build"] {
        app.post(format!("{path}/candidates/{step}"))
            .acting_as(&s.alice)
            .from(&path)
            .await
            .assert_redirect_to(&path);
    }
    let builds = queue.pushed::<BuildEpgMapCandidates>();
    let builds: Vec<BuildEpgMapCandidates> = builds
        .iter()
        .map(|pushed| {
            let job = pushed.job();
            BuildEpgMapCandidates {
                options: job.options.clone(),
                timezone: job.timezone.clone(),
                queued_at: job.queued_at,
            }
        })
        .collect();
    assert_eq!(builds.len(), 3);
    // The worker runs them
    drop(queue);

    let mut builds = builds.into_iter();
    // Queued before a reset: they leave the review alone and don't notify
    for build in builds.by_ref().take(2) {
        build.dispatch_sync().await?;
        assert_eq!(db::table("epg_map_candidates").count().await?, 0);
        assert_eq!(db::table("notifications").count().await?, 0);
    }
    // The one asked for after the last reset completes the review, once
    builds.next().expect("the newest build").dispatch_sync().await?;
    let building: Option<bool> = db::table("epg_maps")
        .filter(col("id").eq(s.map))
        .value("candidates_building")
        .await?;
    assert_eq!(building, Some(false));
    assert_eq!(db::table("notifications").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn listing_and_unmapping_mapped_channels(app: Application) -> laravel::Result<()> {
    let s = setup().await?;
    for (channel, epg) in [(s.news, s.news_epg), (s.sports, s.sports_epg)] {
        db::table("channels")
            .filter(col("id").eq(channel))
            .update(Values::new().set("epg_channel_id", epg))
            .await?;
    }
    let path = format!("/epg-maps/{}", s.map);

    app.get(format!("{path}/mapped"))
        .acting_as(&s.alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("relation", "mapped")
        .equals("mapped_count", 2)
        .equals("table.rows.0.cells.title", "News Channel")
        .equals("table.rows.0.cells.epg_channel", "News HD")
        .equals("table.rows.0.descriptions.epg_channel", "news.example")
        .equals("table.rows.1.cells.epg_channel", "Sports");
    // Searching by the EPG channel's id
    app.get(format!("{path}/mapped?search=sports.example"))
        .acting_as(&s.alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1);

    app.post(format!("{path}/mapped/{}/unmap", s.news))
        .acting_as(&s.alice)
        .from(&path)
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.news).await?, None);
    app.post(format!("{path}/mapped/unmap"))
        .acting_as(&s.alice)
        .from(&path)
        .json(json!({"keys": [s.sports.to_string()]}))
        .await
        .assert_redirect_to(&path);
    assert_eq!(mapped(s.sports).await?, None);
    Ok(())
}
