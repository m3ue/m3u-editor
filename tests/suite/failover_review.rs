//! A source's failover review: which links it lists, keeping and removing them, and the
//! notification a merge sends once per link.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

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

async fn playlist(user: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn channel(user: &User, playlist: i64, title: &str, stream_id: &str, values: Values) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            values
                .set("title", title)
                .set("name", title)
                .set("stream_id", stream_id)
                .set("user_id", user.id)
                .set("playlist_id", playlist)
                .set("enabled", true)
                .set("can_merge", true),
            "id",
        )
        .await
}

async fn link(user: &User, master: i64, failover: i64, values: Values) -> laravel::Result<i64> {
    db::table("channel_failovers")
        .insert_get_id(
            values
                .set("channel_id", master)
                .set("channel_failover_id", failover)
                .set("user_id", user.id)
                .set("sort", 1),
            "id",
        )
        .await
}

/// The links left, with whether each is the user's own.
async fn left() -> laravel::Result<Vec<(i64, Option<i64>, bool)>> {
    db::table("channel_failovers")
        .select(["id", "auto_merge_playlist_id", "origin_unknown"])
        .order_by("id")
        .get()
        .await
}

#[laravel::test]
async fn it_lists_the_links_a_merge_would_not_make(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    let other = playlist(&alice, "Backups").await?;
    let owned = || Values::new().set("auto_merge_playlist_id", source);
    let main = channel(&alice, source, "ESPN", "espn", Values::new()).await?;
    let food = channel(&alice, other, "Food", "food", Values::new()).await?;
    let news = channel(&alice, other, "News", "news", Values::new()).await?;
    let same = channel(&alice, other, "ESPN 2", " ESPN ", Values::new()).await?;
    let renamed = channel(
        &alice,
        other,
        "ESPN 3",
        "x",
        Values::new().set("stream_id_custom", "espn"),
    )
    .await?;

    let stale = link(&alice, main, food, owned()).await?;
    let older = link(&alice, main, news, Values::new().set("origin_unknown", true)).await?;
    // A match, by hand, by a regex pattern and through the API
    link(&alice, main, same, owned()).await?;
    link(&alice, main, renamed, owned()).await?;
    link(&alice, main, food, Values::new()).await?;
    link(&alice, main, food, owned().set("regex_matched", true)).await?;
    link(&alice, main, food, owned().set("metadata", json!({"from": "api"}))).await?;

    // The same film under two stream ids, and another one
    let vod = |tmdb: &str| Values::new().set("is_vod", true).set("tmdb_id", tmdb.to_owned());
    let film = channel(&alice, source, "Film", "1", vod("603")).await?;
    let copy = channel(&alice, other, "Film HD", "2", vod("603")).await?;
    let sequel = channel(&alice, other, "Sequel", "3", vod("604")).await?;
    link(&alice, film, copy, owned()).await?;
    let wrong = link(&alice, film, sequel, owned()).await?;

    let page = format!("/playlists/{source}/failover-review");
    app.get(&page)
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/SyncList")
        .has_count("table.rows", 2)
        .equals("table.tabs.0.badge", 2)
        .equals("table.tabs.1.badge", 1)
        .equals("table.rows.0.key", stale.to_string())
        .equals("table.rows.0.cells.channel", "ESPN")
        .equals("table.rows.0.cells.failover", "Food")
        .equals("table.rows.0.cells.source", "Backups")
        .equals("table.rows.0.cells.origin", "Auto-merge")
        .equals("table.rows.0.descriptions.failover", "food")
        .equals("table.rows.1.key", older.to_string())
        .equals("table.rows.1.cells.origin", "Unknown");
    app.get(format!("{page}?activeTab=vod"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.key", wrong.to_string());
    app.get(format!("{page}?search=NEWS"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.key", older.to_string());
    // Listed under the master's source, not the failover's
    app.get(format!("/playlists/{other}/failover-review"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 0);

    // A sync that gives the failover its id back takes it off
    db::table("channels")
        .filter(col("id").eq(food))
        .update(Values::new().set("stream_id", "espn"))
        .await?;
    app.get(&page)
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 1);
    Ok(())
}

#[laravel::test]
async fn links_are_kept_or_removed(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    let main = channel(&alice, source, "Main", "main", Values::new()).await?;
    let mut links = Vec::new();
    for name in ["a", "b", "c", "d", "e"] {
        let failover = channel(&alice, source, &format!("Failover {name}"), name, Values::new()).await?;
        links.push(
            link(
                &alice,
                main,
                failover,
                Values::new().set("auto_merge_playlist_id", source),
            )
            .await?,
        );
    }
    let matching = channel(&alice, source, "Match", "main", Values::new()).await?;
    let matched = link(
        &alice,
        main,
        matching,
        Values::new().set("auto_merge_playlist_id", source),
    )
    .await?;
    let page = format!("/playlists/{source}/failover-review");
    let [a, b, c, d, e] = links[..] else { unreachable!() };

    app.post(format!("{page}/{a}/keep"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    app.delete(format!("{page}/{b}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    // The matching link isn't the review's to change
    app.post(format!("{page}/keep"))
        .acting_as(&alice)
        .json(json!({"keys": [c.to_string(), matched.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        left().await?,
        [
            (a, None, false),
            (c, None, false),
            (d, Some(source), false),
            (e, Some(source), false),
            (matched, Some(source), false),
        ]
    );

    // Select all takes the table's rows but the unticked, and only those
    app.delete(&page)
        .acting_as(&alice)
        .json(json!({
            "keys": [a.to_string()],
            "selection": {"scope": {"playlist": source}, "query": {"activeTab": "live"}, "except": [d.to_string()]},
        }))
        .await
        .assert_redirect();
    assert_eq!(
        left().await?,
        [
            (a, None, false),
            (c, None, false),
            (d, Some(source), false),
            (matched, Some(source), false),
        ]
    );
    // The channels stay
    assert_eq!(db::table("channels").count().await?, 7);
    Ok(())
}

#[laravel::test]
async fn a_merge_tells_the_user_once_per_link(app: Application) -> laravel::Result<()> {
    use app::jobs::MergePlaylistChannels;
    use app::playlist::channel_merge::AutoMerge;

    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    for name in ["One", "Two"] {
        channel(&alice, source, name, "one", Values::new().set("new", true)).await?;
    }
    for name in ["Sky Sports A", "Sky Sports B"] {
        channel(&alice, source, name, name, Values::new().set("new", true)).await?;
    }
    // The default settings: only new channels merge, and nothing is cleaned up
    let config = json!({"regex_patterns": ["/^Sky Sports/"]});
    let merge = async || {
        MergePlaylistChannels {
            playlist_id: source,
            merges: vec![
                AutoMerge {
                    playlist_id: source,
                    user_id: alice.id,
                    config: &config,
                    deactivate_failover: false,
                }
                .channel_merge("live"),
            ],
            timezone: None,
            context: Value::Null,
        }
        .dispatch_sync()
        .await
    };
    let notices = async || -> laravel::Result<Vec<Value>> {
        let rows: Vec<Value> = db::table("notifications").order_by("created_at").pluck("data").await?;
        Ok(rows
            .into_iter()
            .filter(|data| data["title"] == "Failovers to review")
            .collect())
    };
    merge().await?;
    let regex: Vec<bool> = db::table("channel_failovers")
        .order_by("id")
        .pluck("regex_matched")
        .await?;
    assert_eq!(regex, [false, true]);
    assert_eq!(notices().await?, Vec::<Value>::new());

    // The provider reuses the failover's stream id
    let failover: i64 = db::table("channel_failovers")
        .filter(col("regex_matched").eq(false))
        .value("channel_failover_id")
        .await?
        .or_abort(404)?;
    db::table("channels").update(Values::new().set("new", false)).await?;
    db::table("channels")
        .filter(col("id").eq(failover))
        .update(Values::new().set("stream_id", "two"))
        .await?;
    merge().await?;
    merge().await?;
    let sent = notices().await?;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["body"],
        "1 failover in \"Provider\" may now be a different channel."
    );

    let feed: Value = app.get("/notifications").acting_as(&alice).await.assert_ok().json();
    let items = feed["items"].as_array().cloned().unwrap_or_default();
    let item = items
        .iter()
        .find(|item| item["title"] == "Failovers to review")
        .cloned();
    assert_eq!(
        item.map(|item| item["link"].clone()),
        Some(json!({"label": "Review Failovers", "url": format!("/playlists/{source}/failover-review")}))
    );
    assert!(items.iter().any(|item| item["link"].is_null()));
    Ok(())
}

/// The review notifications sent.
async fn notices() -> laravel::Result<Vec<Value>> {
    let rows: Vec<Value> = db::table("notifications").order_by("id").pluck("data").await?;
    Ok(rows
        .into_iter()
        .filter(|data| data["title"] == "Failovers to review")
        .collect())
}

#[laravel::test]
async fn merges_at_once_tell_the_user_once(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    for index in 0..10 {
        let source = playlist(&alice, &format!("Provider {index}")).await?;
        let main = channel(&alice, source, "Main", "main", Values::new()).await?;
        let failover = channel(&alice, source, "Failover", "other", Values::new()).await?;
        link(
            &alice,
            main,
            failover,
            Values::new().set("auto_merge_playlist_id", source),
        )
        .await?;
    }
    let now = laravel::time::Timestamp::now();
    let notify = || app::playlist::failover_review::notify(alice.id, now);
    let (a, b, c, d) = laravel::task::join!(notify(), notify(), notify(), notify());
    for told in [a, b, c, d] {
        told?;
    }
    let sent = notices().await?;
    assert_eq!(sent.len(), 10, "{sent:?}");
    Ok(())
}

#[laravel::test]
async fn the_notification_opens_the_tab_with_the_links(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    let owned = || Values::new().set("auto_merge_playlist_id", source);
    let film = channel(&alice, source, "Film", "1", Values::new().set("is_vod", true)).await?;
    let sequel = channel(&alice, source, "Sequel", "2", Values::new().set("is_vod", true)).await?;
    link(&alice, film, sequel, owned()).await?;
    let notify = || app::playlist::failover_review::notify(alice.id, laravel::time::Timestamp::now());
    notify().await?;
    let page = format!("/playlists/{source}/failover-review");
    let vod_tab = format!("{page}?activeTab=vod");
    let sent = notices().await?;
    assert_eq!(sent[0]["actions"][0]["url"], vod_tab);

    db::table("notifications").delete().await?;
    let main = channel(&alice, source, "Main", "main", Values::new()).await?;
    let other = channel(&alice, source, "Other", "other", Values::new()).await?;
    link(&alice, main, other, owned()).await?;
    notify().await?;
    assert_eq!(notices().await?[0]["actions"][0]["url"], page);
    Ok(())
}

#[laravel::test]
async fn a_full_merge_forgets_a_pattern_that_no_longer_matches(_app: Application) -> laravel::Result<()> {
    use app::playlist::channel_merge::{AutoMerge, merge};

    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    for name in ["Sky A", "Sky B"] {
        channel(&alice, source, name, "sky", Values::new()).await?;
    }
    let run = async |patterns: Value| {
        let config = json!({"force_complete_remerge": true, "new_channels_only": false, "regex_patterns": patterns});
        let options = AutoMerge {
            playlist_id: source,
            user_id: alice.id,
            config: &config,
            deactivate_failover: false,
        }
        .channel_merge("live");
        merge(&options, &laravel::time::tz::TimeZone::UTC).await?;
        db::table("channel_failovers").pluck::<bool>("regex_matched").await
    };
    // Matched by stream id and by the pattern, then by the stream id alone
    assert_eq!(run(json!(["/^Sky/"])).await?, [true]);
    assert_eq!(run(json!(["/^Sky/"])).await?, [true]);
    assert_eq!(run(json!([])).await?, [false]);
    Ok(())
}
