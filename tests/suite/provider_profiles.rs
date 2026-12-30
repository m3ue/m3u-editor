//! A playlist's provider profiles, the accounts its streams open through: which one a stream gets,
//! and that the slot kept for a stream is given back when it isn't opened.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use laravel::db::{self, Values, col};
use laravel::http::client::{self, HttpFake};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const PROVIDER: &str = "http://203.0.113.10";
const FULL: &str = "All provider profiles have reached their maximum stream limit. Please try again later.";

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// An id no other test uses: slots are kept in the shared Redis by profile and playlist, and every
/// test database numbers its rows from 1.
fn unused_id() -> i64 {
    i64::from_str_radix(&laravel::str::uuid().to_string()[..8], 16).expect("hexadecimal") + 1_000_000
}

/// A playlist pooling two of its provider's accounts, with the logins `den` and `tv` to it.
struct Pool {
    owner: i64,
    playlist: i64,
    /// The playlist's own account, good for one stream.
    main: i64,
    /// Another, whose provider allows two of its five.
    spare: i64,
}

impl Pool {
    async fn new(playlist: Values) -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused")
                .set("permissions", json!(["use_proxy"])),
        )
        .await?;
        let playlist = insert(
            "playlists",
            playlist
                .set("id", unused_id())
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner)
                .set("xtream", true)
                .set(
                    "xtream_config",
                    json!({"url": PROVIDER, "username": "main", "password": "one"}),
                )
                .set("enable_proxy", true)
                .set("profiles_enabled", true),
        )
        .await?;
        for username in ["den", "tv"] {
            let auth = insert(
                "playlist_auths",
                Values::new()
                    .set("name", username)
                    .set("username", username)
                    .set("password", "secret")
                    .set("user_id", owner),
            )
            .await?;
            insert(
                "authenticatables",
                Values::new()
                    .set("playlist_auth_id", auth)
                    .set("authenticatable_type", "playlist")
                    .set("authenticatable_id", playlist),
            )
            .await?;
        }
        let account = |values: Values| {
            insert(
                "playlist_profiles",
                values
                    .set("id", unused_id())
                    .set("playlist_id", playlist)
                    .set("user_id", owner),
            )
        };
        let spare = account(
            Values::new()
                .set("username", "spare")
                .set("password", "two")
                .set("max_streams", 5)
                .set("provider_info", json!({"user_info": {"max_connections": "2"}}))
                .set("priority", 2),
        )
        .await?;
        let main = account(
            Values::new()
                .set("username", "main")
                .set("password", "one")
                .set("max_streams", 1)
                .set("is_primary", true)
                .set("priority", 1),
        )
        .await?;
        Ok(Self {
            owner,
            playlist,
            main,
            spare,
        })
    }

    async fn channel(&self, name: &str) -> laravel::Result<i64> {
        insert(
            "channels",
            Values::new()
                .set("user_id", self.owner)
                .set("playlist_id", self.playlist)
                .set("import_batch_no", "batch")
                .set("title", name)
                .set("name", name)
                .set("url", format!("{PROVIDER}/live/main/one/{name}.ts"))
                .set("enabled", true),
        )
        .await
    }

    async fn update(&self, table: &str, id: i64, values: Values) -> laravel::Result<()> {
        db::table(table).filter(col("id").eq(id)).update(values).await?;
        Ok(())
    }

    /// A proxy with so many streams open on each account, that opens every stream it's asked for.
    fn proxy(&self, main: i64, spare: i64) -> HttpFake {
        self.proxy_after(client::fake(), main, spare)
    }

    /// The same, after what `fake` answers itself.
    fn proxy_after(&self, fake: HttpFake, main: i64, spare: i64) -> HttpFake {
        fake.with(
            "*/streams/counts-by-metadata*",
            json!({"counts": {self.main.to_string(): main, self.spare.to_string(): spare}}),
        )
        .with("*/streams/by-metadata*", json!({"matching_streams": []}))
        .with("*/streams", json!({"stream_id": "stream-1"}))
        .with("*/transcode", json!({"stream_id": "transcoded-1"}))
    }
}

/// The URL each stream the proxy was asked for opens, and the profile it counts against.
fn opened(http: &HttpFake) -> Vec<(String, i64)> {
    http.sent()
        .iter()
        .filter(|request| request.url().ends_with("/streams") || request.url().ends_with("/transcode"))
        .map(|request| {
            let payload: Value = request.json().expect("a JSON payload");
            (
                payload["url"].as_str().unwrap_or_default().to_owned(),
                payload["metadata"]["provider_profile_id"].as_i64().unwrap_or_default(),
            )
        })
        .collect()
}

/// What a player gets, a page's text when it isn't a stream.
async fn play(app: &Application, login: &str, channel: i64) -> (u16, String) {
    let response = app
        .get(format!("/live/{login}/secret/{channel}.ts"))
        .header("Accept", "application/json")
        .await;
    let status = response.status().as_u16();
    let message = match status {
        302 => String::new(),
        _ => response.json()["message"].as_str().unwrap_or_default().to_owned(),
    };
    (status, message)
}

#[laravel::test]
async fn a_stream_opens_through_the_first_account_with_room(app: Application) -> laravel::Result<()> {
    let pool = Pool::new(Values::new()).await?;
    let news = pool.channel("News").await?;
    let main = (format!("{PROVIDER}/live/main/one/News.ts"), pool.main);
    let spare = (format!("{PROVIDER}/live/spare/two/News.ts"), pool.spare);

    for (open, account) in [((0, 0), &main), ((1, 0), &spare), ((1, 1), &spare), ((0, 2), &main)] {
        let http = pool.proxy(open.0, open.1);
        assert_eq!(play(&app, "den", news).await, (302, String::new()), "{open:?}");
        assert_eq!(opened(&http), std::slice::from_ref(account), "{open:?}");
    }

    let http = pool.proxy(1, 2);
    assert_eq!(play(&app, "den", news).await, (503, FULL.to_owned()));
    assert!(opened(&http).is_empty());
    drop(http);

    // Unless its owner lets it go over: the least loaded account
    let limits = |bypass: bool| {
        pool.update(
            "playlists",
            pool.playlist,
            Values::new().set("bypass_provider_limits", bypass),
        )
    };
    limits(true).await?;
    let http = pool.proxy(1, 2);
    assert_eq!(play(&app, "den", news).await.0, 302);
    assert_eq!(opened(&http), [main]);
    drop(http);
    limits(false).await?;

    pool.update("playlist_profiles", pool.spare, Values::new().set("enabled", false))
        .await?;
    let http = pool.proxy(1, 0);
    assert_eq!(play(&app, "den", news).await, (503, FULL.to_owned()));
    assert!(opened(&http).is_empty());
    Ok(())
}

#[laravel::test]
async fn a_viewer_stays_on_their_account(app: Application) -> laravel::Result<()> {
    let pool = Pool::new(Values::new().set("enable_provider_affinity", true)).await?;
    let (news, sports) = (pool.channel("News").await?, pool.channel("Sports").await?);
    let accounts = |http: &HttpFake| -> Vec<i64> { opened(http).into_iter().map(|(_, account)| account).collect() };

    let http = pool.proxy(1, 0);
    assert_eq!(play(&app, "den", news).await.0, 302);
    assert_eq!(accounts(&http), [pool.spare]);
    drop(http);

    // The main account has room again: theirs still has, too, and a new viewer gets the first
    let http = pool.proxy(0, 1);
    assert_eq!(play(&app, "den", sports).await.0, 302);
    assert_eq!(play(&app, "tv", news).await.0, 302);
    assert_eq!(accounts(&http), [pool.spare, pool.main]);
    drop(http);

    // Theirs is full
    let http = pool.proxy(0, 2);
    assert_eq!(play(&app, "den", news).await.0, 302);
    assert_eq!(accounts(&http), [pool.main]);
    Ok(())
}

#[laravel::test]
async fn a_stream_that_isnt_opened_gives_its_slot_back(app: Application) -> laravel::Result<()> {
    let pool = Pool::new(Values::new()).await?;
    let news = pool.channel("News").await?;
    let transcoding = insert(
        "stream_profiles",
        Values::new()
            .set("name", "Transcoded")
            .set("args", "-b:v 2M")
            .set("format", "ts")
            .set("backend", "ffmpeg")
            .set("user_id", pool.owner),
    )
    .await?;

    // The proxy can't open it
    let http = pool.proxy_after(client::fake().with("*/streams", 502), 0, 0);
    for _ in 0..4 {
        assert_eq!(play(&app, "den", news).await.0, 500);
    }
    assert!(opened(&http).iter().all(|(_, account)| *account == pool.main));
    drop(http);

    // Its viewer already watches as many as they may, which is checked once a transcoded
    // stream's account is picked
    pool.update(
        "playlists",
        pool.playlist,
        Values::new().set("stream_profile_id", transcoding),
    )
    .await?;
    db::table("playlist_auths")
        .filter(col("username").eq("den"))
        .update(Values::new().set("max_connections", 1))
        .await?;
    let watching = client::fake().with(
        "*/streams/by-metadata?field=playlist_auth_id*",
        json!({"matching_streams": [], "total_matching": 1}),
    );
    let http = pool.proxy_after(watching, 0, 0);
    for _ in 0..4 {
        assert_eq!(
            play(&app, "den", news).await,
            (
                503,
                "You have reached your maximum allowed concurrent streams.".to_owned()
            )
        );
    }
    assert!(opened(&http).is_empty());
    drop(http);

    let http = pool.proxy(0, 0);
    assert_eq!(play(&app, "tv", news).await, (302, String::new()));
    assert_eq!(
        opened(&http),
        [(format!("{PROVIDER}/live/main/one/News.ts"), pool.main)]
    );
    Ok(())
}

/// A player changing channels leaves at any point from when its account is picked.
#[laravel::test]
async fn a_player_that_leaves_doesnt_keep_a_slot(app: Application) -> laravel::Result<()> {
    let pool = Pool::new(Values::new()).await?;
    pool.update("playlist_profiles", pool.spare, Values::new().set("enabled", false))
        .await?;
    let (news, sports) = (pool.channel("News").await?, pool.channel("Sports").await?);
    let http = pool.proxy(0, 0);

    let picks = || {
        let sent = http.sent();
        sent.iter()
            .filter(|request| request.url().contains("counts-by-metadata"))
            .count()
    };
    for polls in 0.. {
        let (mut left, before) = (polls, picks());
        let mut playing = pin!(play(&app, "den", news));
        let answer = poll_fn(|cx| {
            if picks() > before {
                if left == 0 {
                    return Poll::Ready(None);
                }
                left -= 1;
            }
            playing.as_mut().poll(cx).map(Some)
        })
        .await;
        if answer.is_some() {
            break;
        }
    }

    // The streams still opening when their players left settle
    let mut answer = play(&app, "den", sports).await;
    for _ in 0..20 {
        if answer.0 == 302 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        answer = play(&app, "den", sports).await;
    }
    assert_eq!(answer, (302, String::new()));
    assert!(opened(&http).contains(&(format!("{PROVIDER}/live/main/one/Sports.ts"), pool.main)));
    Ok(())
}
