//! A Channel Scrubber's checks (`channel_scrubber::scrub()`): which streams count as dead, over
//! HTTP and ffprobe, and what that writes to the channels, the scrubber and its log. The run
//! around them is `channel_scrubber`'s.

use app::playlist::channel_scrubber::{self, Counts, Options};
use laravel::db::{self, AssertSqlSafe, Json, Values, col};
use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const BATCH: &str = "00000000-0000-4000-8000-000000000101";
const HOST: &str = "http://203.0.113.10";

struct Scrubber {
    user_id: i64,
    playlist_id: i64,
    id: i64,
    log_id: i64,
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A scrubber mid-run, with its log. An admin's checks may reach this machine.
async fn scrubber(admin: bool) -> laravel::Result<Scrubber> {
    let user_id = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.test")
            .set("password", "secret")
            .set("is_admin", admin),
    )
    .await?;
    let playlist_id = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", user_id),
    )
    .await?;
    let id = insert(
        "channel_scrubbers",
        Values::new()
            .set("name", "Scrubber")
            .set("user_id", user_id)
            .set("playlist_id", playlist_id)
            .set("uuid", db::raw!("{BATCH}::uuid"))
            .set("status", "processing")
            .set("progress", 3.0),
    )
    .await?;
    let log_id = insert(
        "channel_scrubber_logs",
        Values::new()
            .set("channel_scrubber_id", id)
            .set("user_id", user_id)
            .set("playlist_id", playlist_id),
    )
    .await?;
    Ok(Scrubber {
        user_id,
        playlist_id,
        id,
        log_id,
    })
}

impl Scrubber {
    /// An enabled channel.
    async fn channel(&self, title: &str, url: &str) -> laravel::Result<i64> {
        insert(
            "channels",
            Values::new()
                .set("title", title)
                .set("url", url)
                .set("enabled", true)
                .set("user_id", self.user_id)
                .set("playlist_id", self.playlist_id),
        )
        .await
    }

    /// A channel at each path of the provider, titled with it.
    async fn channels(&self, paths: &[&str]) -> laravel::Result<Vec<i64>> {
        let mut ids = Vec::new();
        for path in paths {
            ids.push(self.channel(path, &format!("{HOST}/{path}")).await?);
        }
        Ok(ids)
    }

    async fn scrub(&self, ids: &[i64], changes: Value) -> laravel::Result<Counts> {
        let mut options = json!({
            "scrubber_id": self.id, "log_id": self.log_id, "batch_no": BATCH, "channel_ids": ids,
            "check_method": "http", "total_channels": ids.len(), "probe_timeout": 1, "disable_dead": true,
            "enable_live": false, "protect_failover_channels": true,
        });
        for (key, value) in changes.as_object().expect("an object") {
            options[key] = value.clone();
        }
        let options: Options = serde_json::from_value(options)?;
        channel_scrubber::scrub(&options, &TimeZone::UTC).await
    }

    /// The channels the log lists as dead, by title.
    async fn logged(&self) -> laravel::Result<Vec<String>> {
        let mut titles = db::table("channel_scrubber_log_channels")
            .filter(col("channel_scrubber_log_id").eq(self.log_id))
            .pluck::<String>("title")
            .await?;
        titles.sort();
        Ok(titles)
    }

    /// The titles of the channels last found live.
    async fn live(&self) -> laravel::Result<Vec<String>> {
        db::table("channels")
            .filter(col("last_scrubber_live").eq(true))
            .order_by(col("id").asc())
            .pluck::<String>("title")
            .await
    }

    async fn failover(&self, channel_id: i64, failover_id: i64) -> laravel::Result<()> {
        insert(
            "channel_failovers",
            Values::new()
                .set("user_id", self.user_id)
                .set("channel_id", channel_id)
                .set("channel_failover_id", failover_id),
        )
        .await
        .map(|_| ())
    }
}

async fn row(table: &str, id: i64) -> laravel::Result<Value> {
    let (row,): (Json<Value>,) = db::table(table)
        .select([db::raw!(AssertSqlSafe(format!("to_jsonb({table})"))).alias("row")])
        .filter(col("id").eq(id))
        .first()
        .await?
        .expect("the row");
    Ok(row.0)
}

async fn enabled(id: i64) -> laravel::Result<Value> {
    Ok(row("channels", id).await?["enabled"].clone())
}

async fn change(table: &str, id: i64, values: Values) -> laravel::Result<()> {
    db::table(table).filter(col("id").eq(id)).update(values).await?;
    Ok(())
}

/// The provider: a path starting with a status answers it, `to-X` redirects to `/X` and `loop`
/// to itself.
fn provider() -> client::HttpFake {
    client::fake().with("*", |request: &Request| {
        let url: &str = request.url();
        let path = url.rsplit('/').next().unwrap_or_default();
        if path == "loop" {
            return client::response().status(302).header("Location", "/loop");
        }
        if let Some(next) = path.strip_prefix("to-") {
            return client::response().status(302).header("Location", &format!("/{next}"));
        }
        let status = path.get(..3).and_then(|status| status.parse().ok()).unwrap_or(200);
        client::response().status(status)
    })
}

#[laravel::test]
async fn a_dead_channel_is_logged_and_switched_off(_app: Application) -> laravel::Result<()> {
    let http = provider();
    let scrubber = scrubber(false).await?;
    let ids = scrubber
        .channels(&["200 plays", "404 gone", "500 broken", "to-200", "to-404"])
        .await?;
    let no_url = scrubber.channel("no url", "").await?;
    let custom = scrubber.channel("custom url", &format!("{HOST}/404")).await?;
    change(
        "channels",
        custom,
        Values::new().set("url_custom", format!("{HOST}/200")),
    )
    .await?;
    let already_off = scrubber.channel("404 off", &format!("{HOST}/404")).await?;
    change("channels", already_off, Values::new().set("enabled", false)).await?;
    let all = [&ids[..], &[no_url, custom, already_off]].concat();

    let counts = scrubber.scrub(&all, json!({})).await?;

    assert!(http.sent().iter().all(|request| request.method() == "HEAD"));
    assert_eq!(
        (counts.dead, counts.disabled, counts.live, counts.enabled_changed),
        (5, 4, 3, true)
    );
    assert_eq!(scrubber.live().await?, ["200 plays", "to-200", "custom url"]);
    assert_eq!(
        scrubber.logged().await?,
        ["404 gone", "404 off", "500 broken", "no url", "to-404"]
    );
    for (id, on) in all.iter().zip([true, false, false, true, false, false, true, false]) {
        let channel = row("channels", *id).await?;
        assert_eq!(channel["enabled"], on, "{}", channel["title"]);
        assert_eq!(channel["last_scrubber_live"], on, "{}", channel["title"]);
        assert!(channel["last_scrubbed_at"].is_string(), "{}", channel["title"]);
    }
    let log = row("channel_scrubber_logs", scrubber.log_id).await?;
    assert_eq!((&log["disabled_count"], &log["live_count"]), (&json!(4), &json!(3)));
    let run = row("channel_scrubbers", scrubber.id).await?;
    assert_eq!((&run["dead_count"], &run["progress"]), (&json!(5), &json!(93)));
    Ok(())
}

#[laravel::test]
async fn dead_channels_can_be_left_on(_app: Application) -> laravel::Result<()> {
    let _http = provider();
    let scrubber = scrubber(false).await?;
    let ids = scrubber.channels(&["404"]).await?;

    let counts = scrubber.scrub(&ids, json!({"disable_dead": false})).await?;

    assert_eq!((counts.dead, counts.disabled, counts.enabled_changed), (1, 0, false));
    assert_eq!(enabled(ids[0]).await?, true);
    assert_eq!(scrubber.logged().await?, ["404"]);
    Ok(())
}

#[laravel::test]
async fn a_live_channel_is_switched_on_unless_its_a_failover(_app: Application) -> laravel::Result<()> {
    let _http = provider();
    let scrubber = scrubber(false).await?;
    let ids = scrubber.channels(&["200 off", "200 backup", "200 primary"]).await?;
    for id in &ids {
        change("channels", *id, Values::new().set("enabled", false)).await?;
    }
    // The primary has a backup, which only protects the backup
    scrubber.failover(ids[2], ids[1]).await?;
    let on = async || -> laravel::Result<Vec<Value>> {
        let mut on = Vec::new();
        for id in &ids {
            on.push(enabled(*id).await?);
        }
        Ok(on)
    };

    let counts = scrubber.scrub(&ids, json!({})).await?;
    assert_eq!((counts.live, counts.enabled_changed), (3, false));
    assert_eq!(on().await?, [false, false, false]);

    let counts = scrubber.scrub(&ids, json!({"enable_live": true})).await?;
    assert!(counts.enabled_changed);
    assert_eq!(on().await?, [true, false, true]);

    scrubber
        .scrub(&ids, json!({"enable_live": true, "protect_failover_channels": false}))
        .await?;
    assert_eq!(on().await?, [true, true, true]);
    Ok(())
}

#[laravel::test]
async fn a_stale_or_cancelled_run_checks_nothing(_app: Application) -> laravel::Result<()> {
    let http = provider();
    let scrubber = scrubber(false).await?;
    let ids = scrubber.channels(&["404"]).await?;

    let other = "00000000-0000-4000-8000-000000000102";
    scrubber.scrub(&ids, json!({"batch_no": other})).await?;
    change(
        "channel_scrubbers",
        scrubber.id,
        Values::new().set("status", "cancelled"),
    )
    .await?;
    scrubber.scrub(&ids, json!({})).await?;

    assert_eq!(http.sent().len(), 0);
    assert_eq!(enabled(ids[0]).await?, true);
    assert_eq!(scrubber.logged().await?, Vec::<String>::new());
    Ok(())
}

#[laravel::test]
async fn a_channel_the_checks_may_not_reach_is_skipped(_app: Application) -> laravel::Result<()> {
    let _http = provider();
    let scrubber = scrubber(false).await?;
    let id = scrubber.channel("Private", "http://192.168.1.5/404").await?;

    let counts = scrubber.scrub(&[id], json!({})).await?;

    assert_eq!((counts.dead, counts.live), (0, 0));
    let channel = row("channels", id).await?;
    assert_eq!(
        (&channel["enabled"], &channel["last_scrubbed_at"]),
        (&json!(true), &Value::Null)
    );
    Ok(())
}

#[laravel::test]
async fn every_chunk_is_checked_whatever_runs_at_once(_app: Application) -> laravel::Result<()> {
    let _http = provider();
    let scrubber = scrubber(false).await?;
    // Two chunks and part of a third
    let paths: Vec<String> = (0..120)
        .map(|index| format!("{} {index}", if index % 3 == 0 { 404 } else { 200 }))
        .collect();
    let ids = scrubber
        .channels(&paths.iter().map(String::as_str).collect::<Vec<_>>())
        .await?;
    let throttle = json!({"enabled": true, "max_concurrent": 2, "delay_ms": 0});
    for changes in [
        json!({}),
        json!({"use_batching": true, "concurrency": 10}),
        json!({"use_batching": true, "throttle": throttle}),
    ] {
        change(
            "channel_scrubbers",
            scrubber.id,
            Values::new().set("progress", 3.0).set("dead_count", 0),
        )
        .await?;
        let counts = scrubber.scrub(&ids, changes.clone()).await?;
        assert_eq!((counts.dead, counts.live), (40, 80), "{changes}");
        let run = row("channel_scrubbers", scrubber.id).await?;
        assert_eq!(run["dead_count"], 40, "{changes}");
        let progress = run["progress"].as_f64().expect("progress");
        assert!((progress - 93.0).abs() < 0.001, "{progress} {changes}");
    }

    // A scan that found no channels has nothing to do
    let counts = scrubber.scrub(&[], json!({"use_batching": true})).await?;
    assert_eq!((counts.dead, counts.live), (0, 0));
    Ok(())
}

#[laravel::test]
async fn a_title_too_long_for_the_log_is_cut(_app: Application) -> laravel::Result<()> {
    let _http = provider();
    let scrubber = scrubber(false).await?;
    let id = scrubber.channel(&"é".repeat(400), &format!("{HOST}/404")).await?;

    let counts = scrubber.scrub(&[id], json!({})).await?;

    assert_eq!((counts.dead, counts.disabled), (1, 1));
    let logged = scrubber.logged().await?;
    assert!(logged[0].starts_with("ééé") && logged[0].chars().count() <= 255);
    assert_eq!(enabled(id).await?, false);
    Ok(())
}

/// A server on this machine: `/slow` never answers, `/to-ok` redirects, `/loop` redirects to
/// itself, `/gone` answers 404 and anything else a web page.
async fn local_server() -> laravel::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let host = format!("http://{}", listener.local_addr()?);
    laravel::task::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            laravel::task::spawn(async move {
                let mut head = [0; 2048];
                let read = stream.read(&mut head).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..read]).into_owned();
                let answer = match head.split(' ').nth(1).unwrap_or_default() {
                    "/slow" => return laravel::task::sleep(std::time::Duration::from_secs(30)).await,
                    "/to-ok" => "302 Found\r\nLocation: /ok",
                    "/loop" => "302 Found\r\nLocation: /loop",
                    "/gone" => "404 Not Found",
                    _ => "200 OK\r\nContent-Type: text/html",
                };
                let answer = format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    Ok(host)
}

#[laravel::test]
async fn an_admins_channels_may_be_on_the_local_network(_app: Application) -> laravel::Result<()> {
    let host = local_server().await?;
    let scrubber = scrubber(true).await?;
    let mut ids = Vec::new();
    for path in ["ok", "to-ok", "gone", "slow"] {
        ids.push(scrubber.channel(path, &format!("{host}/{path}")).await?);
    }
    // Nothing listens there
    ids.push(scrubber.channel("closed", "http://127.0.0.1:1/ok").await?);

    let counts = scrubber.scrub(&ids, json!({"concurrency": 5})).await?;

    assert_eq!((counts.dead, counts.live), (3, 2));
    assert_eq!(scrubber.live().await?, ["ok", "to-ok"]);
    assert_eq!(scrubber.logged().await?, ["closed", "gone", "slow"]);
    Ok(())
}

#[laravel::test]
async fn an_endless_redirect_ends_the_check(_app: Application) -> laravel::Result<()> {
    let host = local_server().await?;
    let scrubber = scrubber(true).await?;
    let id = scrubber.channel("loop", &format!("{host}/loop")).await?;

    let throttle = json!({"enabled": true, "max_concurrent": 1, "delay_ms": 0});
    for changes in [json!({}), json!({"throttle": throttle})] {
        let counts = scrubber.scrub(&[id], changes.clone()).await?;
        assert_eq!((counts.dead, counts.live), (1, 0), "{changes}");
    }
    Ok(())
}

#[laravel::test]
async fn a_public_only_check_ends_an_endless_redirect_too(_app: Application) -> laravel::Result<()> {
    let _http = provider();
    let scrubber = scrubber(false).await?;
    // The most redirects a check follows, one more, and one without a location
    let ids = scrubber
        .channels(&["to-to-to-to-to-200", "to-to-to-to-to-to-200", "loop", "302 nowhere"])
        .await?;

    let throttle = json!({"enabled": true, "max_concurrent": 1, "delay_ms": 0});
    for changes in [json!({}), json!({"throttle": throttle})] {
        let counts = scrubber.scrub(&ids, changes.clone()).await?;
        assert_eq!((counts.dead, counts.live), (3, 1), "{changes}");
        assert_eq!(scrubber.live().await?, ["to-to-to-to-to-200"], "{changes}");
    }
    Ok(())
}

#[laravel::test]
async fn ffprobe_has_to_find_a_stream(_app: Application) -> laravel::Result<()> {
    let host = local_server().await?;
    let scrubber = scrubber(true).await?;
    let id = scrubber.channel("A web page", &format!("{host}/ok")).await?;
    assert_eq!(scrubber.scrub(&[id], json!({})).await?.live, 1);

    let throttle = json!({"enabled": true, "max_concurrent": 1, "delay_ms": 0});
    for changes in [json!({}), json!({"throttle": throttle})] {
        let mut changes = changes;
        changes["check_method"] = json!("ffprobe");
        let counts = scrubber.scrub(&[id], changes).await?;
        assert_eq!((counts.dead, counts.live), (1, 0));
    }
    assert_eq!(enabled(id).await?, false);
    Ok(())
}
