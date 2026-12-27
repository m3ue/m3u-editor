//! The SchedulesDirect sync (the editor's `SchedulesDirectService::syncEpgData()` and the
//! SchedulesDirect branch of `ProcessEpgImport`): the requests it sends, change detection
//! through its SQLite cache, the token lifecycle shared across the provider account, and the
//! guide it writes or keeps.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use app::epg::actions;
use app::epg::schedules_direct::{CACHE_FILE, Client, Reason, SdError};
use app::jobs::{ImportEpgChannels, ProcessEpgImport};
use app::models::Epg;
use app::support::php_cache::CacheLock;
use app::support::{app_time, hash, storage};
use laravel::db::{self, Values, col};
use laravel::http::client::{self, FakeHandler, HttpFake, Request};
use laravel::testing::prelude::*;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use laravel::{broadcast, queue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const API: &str = "https://json.schedulesdirect.org/20141201";

/// A fake SchedulesDirect account whose data the tests change between syncs. Station-day
/// and program MD5s derive from their content, as SchedulesDirect's do.
#[derive(Default)]
struct World {
    lineup_modified: String,
    /// lineup => station IDs
    lineups: BTreeMap<String, Vec<String>>,
    /// station => programIDs airing today
    airings: BTreeMap<String, Vec<String>>,
    /// programID => title
    titles: HashMap<String, String>,
    /// programID => `/metadata/programs/` images
    artwork: HashMap<String, Value>,
    md5_rejected: bool,
    /// Scripted answers, by endpoint, ahead of the defaults
    scripted: HashMap<String, VecDeque<(u16, Value)>>,
}

impl World {
    fn new() -> Self {
        let mut world = Self {
            lineup_modified: "2026-10-01T00:00:00Z".into(),
            ..Self::default()
        };
        world.lineups.insert("USA-A".into(), vec!["1".into(), "2".into()]);
        world.airings.insert("1".into(), vec!["EP0000000001".into()]);
        world.airings.insert("2".into(), vec!["EP0000000002".into()]);
        world.titles.insert("EP0000000001".into(), "Show One".into());
        world.titles.insert("EP0000000002".into(), "Show Two".into());
        world
    }

    fn script(&mut self, endpoint: &str, status: u16, body: Value) {
        self.scripted
            .entry(endpoint.into())
            .or_default()
            .push_back((status, body));
    }

    fn schedule(&self, station: &str) -> Value {
        let programs: Vec<Value> = self
            .airings
            .get(station)
            .into_iter()
            .flatten()
            .map(|program| {
                json!({
                    "programID": program,
                    "airDateTime": format!("{}T00:00:00Z", today()),
                    "duration": 1800,
                    "md5": hash::md5(self.titles.get(program).map_or("", String::as_str)),
                })
            })
            .collect();
        json!({ "stationID": station, "programs": programs })
    }

    fn respond(&mut self, request: &Request) -> FakeHandler {
        let endpoint = request.url().trim_start_matches(API).to_owned();
        if let Some((status, body)) = self.scripted.get_mut(&endpoint).and_then(VecDeque::pop_front) {
            return client::response().status(status).json(body).into();
        }
        let data = request.data();
        let body = match endpoint.as_str() {
            "/token" => {
                json!({ "code": 0, "token": "fresh-token", "tokenExpires": app_time::instant().as_second() + 86_400 })
            }
            "/status" => json!({
                "code": 0,
                "lineups": self.lineups.keys().map(|id| json!({ "lineup": id, "modified": self.lineup_modified })).collect::<Vec<_>>(),
            }),
            "/schedules/md5" => {
                if self.md5_rejected {
                    return client::response()
                        .status(400)
                        .json(json!({ "code": 1004, "message": "Bad request" }))
                        .into();
                }
                let mut md5s = serde_json::Map::new();
                for station in data.as_array().into_iter().flatten() {
                    let id = station["stationID"].as_str().unwrap_or_default();
                    let md5 = hash::md5(&self.schedule(id).to_string());
                    md5s.insert(id.into(), json!({ today(): { "code": 0, "md5": md5 } }));
                }
                Value::Object(md5s)
            }
            "/schedules" => Value::Array(
                data.as_array()
                    .into_iter()
                    .flatten()
                    .map(|station| {
                        let id = station["stationID"].as_str().unwrap_or_default();
                        let mut schedule = self.schedule(id);
                        schedule["metadata"] =
                            json!({ "startDate": today(), "md5": hash::md5(&self.schedule(id).to_string()) });
                        schedule
                    })
                    .collect(),
            ),
            "/programs" => Value::Array(
                data.as_array()
                    .into_iter()
                    .flatten()
                    .map(|id| {
                        let id = id.as_str().unwrap_or_default();
                        let title = self.titles.get(id).cloned().unwrap_or_default();
                        json!({
                            "programID": id,
                            "md5": hash::md5(&title),
                            "titles": [{ "title120": title }],
                            "cast": [{ "name": "Not cached" }],
                        })
                    })
                    .collect(),
            ),
            "/metadata/programs/" => Value::Array(
                data.as_array()
                    .into_iter()
                    .flatten()
                    .map(|id| {
                        let id = id.as_str().unwrap_or_default();
                        match self.artwork.get(id) {
                            Some(images) => json!({ "programID": id, "data": images }),
                            None => json!({ "programID": id, "data": { "errorCode": 6000 } }),
                        }
                    })
                    .collect(),
            ),
            lineup if lineup.starts_with("/lineups/") => {
                let id = lineup.trim_start_matches("/lineups/");
                let stations = self.lineups.get(id).cloned().unwrap_or_default();
                json!({
                    "map": stations.iter().map(|id| json!({ "stationID": id, "channel": id })).collect::<Vec<_>>(),
                    "stations": stations.iter().map(|id| json!({ "stationID": id, "name": format!("Station {id}"), "callsign": format!("S{id}") })).collect::<Vec<_>>(),
                })
            }
            _ => json!({}),
        };
        client::response().json(body).into()
    }
}

/// Today in UTC, the timezone these syncs run in.
fn today() -> String {
    app_time::instant()
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string()
}

fn column(at: Timestamp) -> DateTime {
    app_time::column(at, &TimeZone::UTC)
}

struct Fixture {
    world: Arc<Mutex<World>>,
    http: HttpFake,
    user_id: i64,
    username: String,
}

/// The fake account, answering every SchedulesDirect request.
async fn account() -> laravel::Result<Fixture> {
    let world = Arc::new(Mutex::new(World::new()));
    let answering = world.clone();
    let http = client::fake()
        .with("json.schedulesdirect.org/*", move |request: &Request| {
            answering.lock().unwrap().respond(request)
        })
        .prevent_stray_requests();
    let user_id = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    Ok(Fixture {
        world,
        http,
        user_id,
        // Unique per test, since the login lock is per provider account
        username: format!("{}@example.test", laravel::str::uuid()),
    })
}

/// A SchedulesDirect EPG with a token valid for another hour.
async fn sd_epg(fixture: &Fixture, attributes: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            attributes(
                Values::new()
                    .set("name", "Guide")
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", fixture.user_id)
                    .set("source_type", "schedules_direct")
                    .set("sd_username", fixture.username.as_str())
                    .set("sd_password", "password")
                    .set("sd_token", "valid-token")
                    .set("sd_token_expires_at", column(app_time::instant() + 1.hours()))
                    .set("sd_lineup_ids", json!(["USA-A"]))
                    .set("sd_days_to_import", 1),
            ),
            "id",
        )
        .await
}

async fn sync(epg_id: i64) -> Result<(), SdError> {
    let epg = Epg::find(epg_id).await?.expect("the EPG");
    Client::new(epg, TimeZone::UTC).sync().await
}

async fn station_ids(epg_id: i64) -> laravel::Result<Value> {
    let (ids,): (Option<Value>,) = db::table("epgs")
        .select(["sd_station_ids"])
        .filter(col("id").eq(epg_id))
        .first()
        .await?
        .expect("the EPG");
    Ok(ids.unwrap_or_default())
}

async fn fresh(epg_id: i64) -> laravel::Result<Epg> {
    Ok(Epg::find(epg_id).await?.expect("the EPG"))
}

fn guide(epg: &Epg) -> Option<String> {
    std::fs::read_to_string(storage::local_disk().join(epg.file_path())).ok()
}

fn sent(fixture: &Fixture) -> Vec<String> {
    fixture
        .http
        .sent()
        .iter()
        .map(|request| format!("{} {}", request.method(), request.url().trim_start_matches(API)))
        .collect()
}

fn requests_to(fixture: &Fixture, method: &str, endpoint: &str) -> Vec<Request> {
    fixture
        .http
        .sent()
        .into_iter()
        .filter(|request| request.method().as_str() == method && request.url() == format!("{API}{endpoint}"))
        .collect()
}

#[laravel::test]
async fn sends_the_documented_requests_on_a_full_sync(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let epg_id = sd_epg(&fixture, |values| {
        values
            .set("sd_token", None::<String>)
            .set("sd_token_expires_at", None::<DateTime>)
    })
    .await?;

    sync(epg_id).await.expect("the sync");

    // SchedulesDirect expects the SHA1 hex digest of the password, never the plain text
    let token = requests_to(&fixture, "POST", "/token");
    assert_eq!(token.len(), 1);
    assert_eq!(
        token[0].data(),
        json!({ "username": fixture.username, "password": hash::sha1("password") })
    );
    assert!(token[0].header("token").is_none());
    assert!(
        token[0]
            .header("user-agent")
            .is_some_and(|agent| agent.starts_with("m3u-editor/"))
    );

    let lineup = requests_to(&fixture, "GET", "/lineups/USA-A");
    assert_eq!(lineup[0].header("token"), Some("fresh-token"));
    let stations = json!([{ "stationID": "1", "date": [today()] }, { "stationID": "2", "date": [today()] }]);
    assert_eq!(requests_to(&fixture, "POST", "/schedules/md5")[0].data(), stations);
    assert_eq!(requests_to(&fixture, "POST", "/schedules")[0].data(), stations);
    // Programs go as a bare list of IDs, one request per schedule sub-chunk
    let programs: Vec<Value> = requests_to(&fixture, "POST", "/programs")
        .iter()
        .map(Request::data)
        .collect();
    assert_eq!(programs, vec![json!(["EP0000000001"]), json!(["EP0000000002"])]);
    assert_eq!(fixture.http.sent().len(), 7, "{:?}", sent(&fixture));

    let epg = fresh(epg_id).await?;
    let written = guide(&epg).expect("the guide");
    assert!(written.starts_with(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tv generator-info-name=\"m3u editor SchedulesDirect Integration\""
    ));
    assert!(written.contains("  <channel id=\"1\">\n    <display-name>Station 1</display-name>\n    <display-name>S1</display-name>\n    <display-name>1</display-name>\n  </channel>\n"));
    let day = today().replace('-', "");
    assert!(written.contains(&format!(
        "  <programme channel=\"1\" start=\"{day}000000 +0000\" stop=\"{day}003000 +0000\">\n    <title>Show One</title>\n  </programme>\n"
    )));
    assert!(written.ends_with("</tv>\n"));
    assert_eq!(station_ids(epg_id).await?, json!(["1", "2"]));
    assert_eq!(epg.sd_token.as_deref(), Some("fresh-token"));
    assert_eq!(epg.sd_progress, 100.0);
    Ok(())
}

/// SchedulesDirect's strict mode refuses a GET that has a body with a 403.
#[laravel::test]
async fn sends_every_get_without_a_body(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let epg_id = sd_epg(&fixture, |values| values.set("sd_debug", true)).await?;
    fixture
        .world
        .lock()
        .unwrap()
        .script("/status", 400, json!({ "code": 2055, "message": "Debug not enabled" }));

    let mut client = Client::new(fresh(epg_id).await?, TimeZone::UTC);
    client.max_lineups().await;
    client.headends("USA", "10001").await.expect("the headends");
    client.user_lineups().await.expect("the account's lineups");
    sync(epg_id).await.expect("the sync");

    // Code 2055 repeats the request without the debug header
    let status = requests_to(&fixture, "GET", "/status");
    assert_eq!(status[0].header("RouteTo"), Some("debug"));
    assert_eq!(status[1].header("RouteTo"), None);

    let gets: Vec<Request> = fixture
        .http
        .sent()
        .into_iter()
        .filter(|request| request.method().as_str() == "GET")
        .collect();
    let endpoints: Vec<&str> = gets.iter().map(|get| get.url().trim_start_matches(API)).collect();
    assert_eq!(
        endpoints,
        [
            "/status",
            "/status",
            "/headends?country=USA&postalcode=10001",
            "/lineups",
            "/status",
            "/lineups/USA-A",
        ]
    );
    for get in &gets {
        assert!(get.body().is_empty(), "{} has a body", get.url());
    }
    Ok(())
}

#[laravel::test]
async fn persists_the_token_expiry_from_token_expires_not_datetime(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let expires = app_time::instant().as_second() + 7200;
    fixture.world.lock().unwrap().script(
        "/token",
        200,
        json!({ "code": 0, "token": "fresh-token", "tokenExpires": expires, "datetime": "2020-01-01T00:00:00Z" }),
    );
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    sync(epg_id).await.expect("the sync");

    assert_eq!(
        fresh(epg_id).await?.sd_token_expires_at,
        Some(column(Timestamp::from_second(expires - 60).unwrap()))
    );
    Ok(())
}

#[laravel::test]
async fn merges_every_lineup_keeping_shared_stations_once(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    {
        let mut world = fixture.world.lock().unwrap();
        world.lineups.insert("USA-B".into(), vec!["2".into(), "3".into()]);
    }
    let epg_id = sd_epg(&fixture, |values| {
        values.set("sd_lineup_ids", json!(["USA-A", "USA-B"]))
    })
    .await?;

    sync(epg_id).await.expect("the sync");

    assert_eq!(station_ids(epg_id).await?, json!(["1", "2", "3"]));
    Ok(())
}

#[laravel::test]
async fn downloads_only_md5s_and_status_when_nothing_changed(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let epg_id = sd_epg(&fixture, |values| values).await?;
    sync(epg_id).await.expect("the first sync");
    let first = guide(&fresh(epg_id).await?).expect("the guide");
    let before = fixture.http.sent().len();

    sync(epg_id).await.expect("the second sync");

    assert_eq!(sent(&fixture)[before..], ["GET /status", "POST /schedules/md5"]);
    assert_eq!(guide(&fresh(epg_id).await?).as_deref(), Some(first.as_str()));
    assert!(first.contains("Show One") && first.contains("Show Two"));
    // Kept in its own SQLite file in the EPG's folder
    let epg = fresh(epg_id).await?;
    assert!(
        storage::local_disk()
            .join(format!("{}/{CACHE_FILE}", epg.folder_path()))
            .exists()
    );
    Ok(())
}

#[laravel::test]
async fn downloads_only_changed_station_days_and_programs(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let epg_id = sd_epg(&fixture, |values| values).await?;
    sync(epg_id).await.expect("the first sync");
    let before = fixture.http.sent().len();
    {
        let mut world = fixture.world.lock().unwrap();
        world.airings.get_mut("2").unwrap().push("EP0000000003".into());
        world.titles.insert("EP0000000003".into(), "Show Three".into());
        world.titles.insert("EP0000000002".into(), "Show Two (Edited)".into());
    }

    sync(epg_id).await.expect("the second sync");

    let second: Vec<Request> = fixture.http.sent()[before..].to_vec();
    let schedules: Vec<Value> = second
        .iter()
        .filter(|request| request.url().ends_with("/schedules"))
        .map(Request::data)
        .collect();
    assert_eq!(schedules, vec![json!([{ "stationID": "2", "date": [today()] }])]);
    let mut programs: Vec<Value> = second
        .iter()
        .filter(|request| request.url().ends_with("/programs"))
        .flat_map(|request| request.data().as_array().cloned().unwrap_or_default())
        .collect();
    programs.sort_by_key(Value::to_string);
    assert_eq!(programs, vec![json!("EP0000000002"), json!("EP0000000003")]);
    let written = guide(&fresh(epg_id).await?).expect("the guide");
    assert!(written.contains("Show One") && written.contains("Show Two (Edited)") && written.contains("Show Three"));
    Ok(())
}

#[laravel::test]
async fn downloads_every_station_day_when_the_md5_request_is_rejected(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let epg_id = sd_epg(&fixture, |values| values).await?;
    sync(epg_id).await.expect("the first sync");
    fixture.world.lock().unwrap().md5_rejected = true;
    let before = fixture.http.sent().len();

    sync(epg_id).await.expect("the second sync");

    let schedules: Vec<Value> = fixture.http.sent()[before..]
        .iter()
        .filter(|request| request.url().ends_with("/schedules"))
        .map(Request::data)
        .collect();
    assert_eq!(
        schedules,
        vec![json!([{ "stationID": "1", "date": [today()] }, { "stationID": "2", "date": [today()] }])]
    );
    Ok(())
}

#[laravel::test]
async fn reuses_a_valid_token_and_a_siblings_without_logging_in(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    let sibling = sd_epg(&fixture, |values| {
        values
            .set("sd_token", "sibling-token")
            .set("sd_token_expires_at", column(app_time::instant() + 2.hours()))
    })
    .await?;
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    sync(epg_id).await.expect("the sync");
    sync(sibling).await.expect("the sibling's sync");

    assert!(requests_to(&fixture, "POST", "/token").is_empty());
    assert_eq!(fresh(epg_id).await?.sd_token.as_deref(), Some("sibling-token"));
    Ok(())
}

#[laravel::test]
async fn does_not_borrow_a_token_across_owners(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    // Another owner's EPG with the same username and a valid token
    let other_owner = sd_epg(&fixture, |values| values.set("sd_token", "other-owner-token")).await?;
    let other_user = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "other")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    db::table("epgs")
        .filter(col("id").eq(other_owner))
        .update(Values::new().set("user_id", other_user))
        .await?;
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    sync(epg_id).await.expect("the sync");

    assert_eq!(requests_to(&fixture, "POST", "/token").len(), 1);
    assert_eq!(fresh(epg_id).await?.sd_token.as_deref(), Some("fresh-token"));
    Ok(())
}

#[laravel::test]
async fn fences_the_whole_account_on_too_many_logins(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture
        .world
        .lock()
        .unwrap()
        .script("/token", 400, json!({ "code": 4009, "response": "TOO_MANY_LOGINS" }));
    let sibling = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    let Err(SdError::RateLimited(limit)) = sync(epg_id).await else {
        panic!("expected the login limit");
    };
    assert_eq!(limit.reason, Reason::TooManyLogins);
    let seconds = limit.retry_at.as_second() - app_time::instant().as_second();
    assert!((86_390..=86_400).contains(&seconds), "{seconds}");

    // Every EPG on the account is fenced, and a suppressed attempt sends nothing
    let Err(SdError::RateLimited(suppressed)) = sync(sibling).await else {
        panic!("expected the cooldown");
    };
    assert_eq!(suppressed.reason, Reason::TooManyLogins);
    assert_eq!(suppressed.retry_at.as_second(), limit.retry_at.as_second());
    assert_eq!(requests_to(&fixture, "POST", "/token").len(), 1);
    let sibling = fresh(sibling).await?;
    assert_eq!(sibling.sd_cooldown_reason.as_deref(), Some("too_many_logins"));
    assert!(sibling.sd_login_cooldown_until.is_some());
    Ok(())
}

#[laravel::test]
async fn blocks_the_account_on_account_expired_and_never_logs_in_again(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture
        .world
        .lock()
        .unwrap()
        .script("/token", 403, json!({ "code": 4001, "response": "ACCOUNT_EXPIRED" }));
    let sibling = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    let Err(SdError::AuthBlocked { code, message }) = sync(epg_id).await else {
        panic!("expected the block");
    };
    assert_eq!(code, 4001);
    assert!(message.starts_with("Your SchedulesDirect account expired. Renew it at schedulesdirect.org"));
    assert!(matches!(
        sync(sibling).await,
        Err(SdError::AuthBlocked { code: 4001, .. })
    ));
    assert_eq!(requests_to(&fixture, "POST", "/token").len(), 1);

    let epg = fresh(epg_id).await?;
    assert_eq!(fresh(sibling).await?.sd_auth_blocked_code, Some(4001));
    // Recorded as a sync error too
    assert_eq!(epg.sd_errors.as_ref().and_then(Value::as_array).map(Vec::len), Some(1));
    Ok(())
}

#[laravel::test]
async fn only_blocks_the_epgs_sending_the_same_bad_credentials(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture
        .world
        .lock()
        .unwrap()
        .script("/token", 403, json!({ "code": 4003, "response": "INVALID_USER" }));
    let other_password = sd_epg(&fixture, |values| {
        values.set("sd_password", "different").set("sd_token", None::<String>)
    })
    .await?;
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    assert!(matches!(
        sync(epg_id).await,
        Err(SdError::AuthBlocked { code: 4003, .. })
    ));

    assert_eq!(fresh(epg_id).await?.sd_auth_blocked_code, Some(4003));
    assert_eq!(fresh(other_password).await?.sd_auth_blocked_code, None);
    Ok(())
}

#[laravel::test]
async fn backs_off_exponentially_on_token_server_errors(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture.world.lock().unwrap().script("/token", 503, json!({}));
    let epg_id = sd_epg(&fixture, |values| values.set("sd_token", None::<String>)).await?;

    let Err(SdError::RateLimited(limit)) = sync(epg_id).await else {
        panic!("expected the backoff");
    };
    assert_eq!(limit.reason, Reason::ServerError);
    assert_eq!(limit.message, "SchedulesDirect authentication failed with HTTP 503");
    let epg = fresh(epg_id).await?;
    assert_eq!(epg.sd_backoff_attempts, 1);
    assert_eq!(epg.sd_cooldown_reason.as_deref(), Some("backoff"));

    // A second failure doubles it once the first backoff ends
    db::table("epgs")
        .filter(col("id").eq(epg_id))
        .update(Values::new().set("sd_login_cooldown_until", None::<DateTime>))
        .await?;
    fixture.world.lock().unwrap().script("/token", 500, json!({}));
    let Err(SdError::RateLimited(second)) = sync(epg_id).await else {
        panic!("expected the backoff");
    };
    let seconds = second.retry_at.as_second() - app_time::instant().as_second();
    assert!((110..=120).contains(&seconds), "{seconds}");
    assert_eq!(fresh(epg_id).await?.sd_backoff_attempts, 2);
    Ok(())
}

#[laravel::test]
async fn logs_in_once_and_restarts_when_programs_reports_the_token_expired(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture.world.lock().unwrap().script(
        "/programs",
        403,
        json!({ "code": 4006, "response": "TOKEN_EXPIRED", "serverTime": 1 }),
    );
    let epg_id = sd_epg(&fixture, |values| values).await?;
    let sharing = sd_epg(&fixture, |values| values).await?;

    sync(epg_id).await.expect("the sync after logging in again");

    assert_eq!(requests_to(&fixture, "POST", "/token").len(), 1);
    let epg = fresh(epg_id).await?;
    assert_eq!(epg.sd_token.as_deref(), Some("fresh-token"));
    assert!(guide(&epg).expect("the guide").contains("Show One"));
    // The expired token is cleared from every EPG that shared it
    assert_eq!(fresh(sharing).await?.sd_token, None);
    Ok(())
}

#[laravel::test]
async fn keeps_the_guide_when_the_token_keeps_being_rejected(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    {
        let mut world = fixture.world.lock().unwrap();
        world.script("/schedules/md5", 403, json!({ "code": 4006 }));
        world.script("/schedules/md5", 403, json!({ "code": 4006 }));
    }
    let epg_id = sd_epg(&fixture, |values| values).await?;
    let epg = fresh(epg_id).await?;
    std::fs::create_dir_all(storage::local_disk().join(epg.folder_path()))?;
    std::fs::write(storage::local_disk().join(epg.file_path()), "existing XMLTV data")?;

    assert!(matches!(sync(epg_id).await, Err(SdError::TokenExpired)));

    assert_eq!(guide(&epg).as_deref(), Some("existing XMLTV data"));
    assert_eq!(requests_to(&fixture, "POST", "/token").len(), 1);
    Ok(())
}

#[laravel::test]
async fn backs_off_and_keeps_the_guide_when_programs_fails_with_a_server_error(
    _app: Application,
) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture.world.lock().unwrap().script("/programs", 502, json!({}));
    let epg_id = sd_epg(&fixture, |values| values).await?;
    let epg = fresh(epg_id).await?;
    std::fs::create_dir_all(storage::local_disk().join(epg.folder_path()))?;
    std::fs::write(storage::local_disk().join(epg.file_path()), "existing XMLTV data")?;

    let Err(SdError::RateLimited(limit)) = sync(epg_id).await else {
        panic!("expected the backoff");
    };

    assert_eq!(limit.reason, Reason::ServerError);
    assert_eq!(guide(&epg).as_deref(), Some("existing XMLTV data"));
    // Only the guide file and the cache are left in the folder
    let mut files: Vec<String> = std::fs::read_dir(storage::local_disk().join(epg.folder_path()))?
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["epg.xml", CACHE_FILE]);
    Ok(())
}

#[laravel::test]
async fn fails_and_keeps_the_guide_when_no_listed_programme_can_be_fetched(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    {
        let mut world = fixture.world.lock().unwrap();
        world.script("/programs", 400, json!({ "code": 9999 }));
        world.script("/programs", 400, json!({ "code": 9999 }));
    }
    let epg_id = sd_epg(&fixture, |values| values).await?;
    let epg = fresh(epg_id).await?;
    std::fs::create_dir_all(storage::local_disk().join(epg.folder_path()))?;
    std::fs::write(storage::local_disk().join(epg.file_path()), "existing XMLTV data")?;

    let error = sync(epg_id).await.expect_err("the failed sync");

    assert_eq!(
        error.to_string(),
        "SchedulesDirect returned no programmes; keeping the existing EPG data"
    );
    assert_eq!(guide(&epg).as_deref(), Some("existing XMLTV data"));
    let errors = fresh(epg_id).await?.sd_errors.unwrap_or_default();
    assert_eq!(errors[0]["message"], json!(error.to_string()));
    Ok(())
}

#[laravel::test]
async fn refuses_an_empty_lineup_for_an_epg_with_channels(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture.world.lock().unwrap().lineups.insert("USA-A".into(), Vec::new());
    let epg_id = sd_epg(&fixture, |values| values).await?;
    db::table("epg_channels")
        .insert(
            Values::new()
                .set("epg_id", epg_id)
                .set("user_id", fixture.user_id)
                .set("name", "News")
                .set("channel_id", "news"),
        )
        .await?;

    let error = sync(epg_id).await.expect_err("the refused lineup");

    assert_eq!(
        error.to_string(),
        "SchedulesDirect returned no stations; keeping the existing EPG data"
    );
    Ok(())
}

#[laravel::test]
async fn adds_a_lineup_the_account_is_not_subscribed_to(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture.world.lock().unwrap().script(
        "/lineups/USA-A",
        400,
        json!({ "code": 2104, "response": "LINEUP_NOT_IN_ACCOUNT", "message": "Lineup not in account" }),
    );
    let epg_id = sd_epg(&fixture, |values| values).await?;

    sync(epg_id).await.expect("the sync");

    let lineups: Vec<String> = sent(&fixture)
        .into_iter()
        .filter(|request| request.ends_with("/lineups/USA-A"))
        .collect();
    assert_eq!(
        lineups,
        ["GET /lineups/USA-A", "PUT /lineups/USA-A", "GET /lineups/USA-A"]
    );
    Ok(())
}

#[laravel::test]
async fn imports_the_other_lineups_when_one_cannot_be_added(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    {
        let mut world = fixture.world.lock().unwrap();
        world.script(
            "/lineups/USA-FULL",
            400,
            json!({ "code": 2104, "message": "Lineup not in account" }),
        );
        world.script(
            "/lineups/USA-FULL",
            400,
            json!({ "code": 2102, "message": "Max lineups" }),
        );
    }
    let epg_id = sd_epg(&fixture, |values| {
        values.set("sd_lineup_ids", json!(["USA-A", "USA-FULL"]))
    })
    .await?;

    sync(epg_id).await.expect("the sync");

    let epg = fresh(epg_id).await?;
    assert_eq!(station_ids(epg_id).await?, json!(["1", "2"]));
    let errors = epg.sd_errors.unwrap_or_default();
    assert_eq!(
        errors[0]["message"],
        json!(
            "Lineup USA-FULL: Your SchedulesDirect account has reached the maximum number of allowed lineups. Remove an existing lineup before adding a new one."
        )
    );
    Ok(())
}

#[laravel::test]
async fn writes_the_best_artwork_with_versioned_proxy_urls(_app: Application) -> laravel::Result<()> {
    let fixture = account().await?;
    fixture.world.lock().unwrap().artwork.insert(
        // Series artwork on the root programID, for an episode with none of its own
        "EP00000000".into(),
        json!([
            { "uri": "square.jpg", "width": "1440", "height": "1440", "category": "Iconic", "tier": "Series", "aspect": "1x1", "lastUpdate": "2026-01-02T03:04:05Z" },
            { "uri": "wide.jpg", "width": "1280", "height": "720", "category": "Banner-L1", "tier": "Series", "aspect": "16x9" },
            { "uri": "logo.png", "width": "100", "height": "100", "category": "Logo" },
        ]),
    );
    let epg_id = sd_epg(&fixture, |values| values.set("sd_metadata", json!({ "enabled": true }))).await?;
    let epg = fresh(epg_id).await?;

    sync(epg_id).await.expect("the sync");

    let written = guide(&epg).expect("the guide");
    let base = format!("/schedules-direct/{}/image/", epg.uuid);
    assert!(written.contains(&format!(
        "    <icon src=\"http://localhost:36400{base}square.jpg?v=1767323045\" type=\"poster\" width=\"1440\" height=\"1440\" orient=\"P\" size=\"3\" />\n"
    )), "{written}");
    assert!(written.contains(&format!(
        "    <icon src=\"http://localhost:36400{base}wide.jpg\" type=\"backdrop\" width=\"1280\" height=\"720\" orient=\"L\" size=\"2\" />\n"
    )));
    assert!(!written.contains("logo.png"));

    // Kept with the cached program, so the next sync doesn't ask again
    let before = fixture.http.sent().len();
    sync(epg_id).await.expect("the second sync");
    assert!(
        !sent(&fixture)[before..]
            .iter()
            .any(|request| request.contains("/metadata/"))
    );
    assert_eq!(guide(&epg), Some(written));
    Ok(())
}

#[laravel::test]
async fn the_job_pauses_on_a_login_limit_without_the_resync_ladder(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake().only::<ProcessEpgImport>();
    let fixture = account().await?;
    fixture
        .world
        .lock()
        .unwrap()
        .script("/token", 400, json!({ "code": 4009, "response": "TOO_MANY_LOGINS" }));
    let epg_id = sd_epg(&fixture, |values| {
        values
            .set("sd_token", None::<String>)
            .set("auto_resync_on_failure", true)
            .set("auto_resync_retries", 3)
    })
    .await?;

    app.job(ProcessEpgImport {
        schedules_direct_queue: true,
        ..ProcessEpgImport::new(epg_id, true)
    })
    .await
    .assert_succeeded();

    let epg = fresh(epg_id).await?;
    assert_eq!(epg.status, "failed");
    assert!(
        epg.errors
            .unwrap_or_default()
            .starts_with("SchedulesDirect login limit reached. Automatic retries are paused until ")
    );
    assert_eq!(epg.resync_attempt, 0);
    queue.assert_not_pushed::<ProcessEpgImport>();
    app.assert_database_has("notifications", json!({ "notifiable_id": fixture.user_id }))
        .await;
    Ok(())
}

#[laravel::test]
async fn the_job_retries_a_server_error_when_its_backoff_ends(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake().only::<ProcessEpgImport>();
    let fixture = account().await?;
    fixture.world.lock().unwrap().script("/token", 503, json!({}));
    let epg_id = sd_epg(&fixture, |values| {
        values
            .set("sd_token", None::<String>)
            .set("auto_resync_on_failure", true)
            .set("auto_resync_retries", 3)
    })
    .await?;

    app.job(ProcessEpgImport {
        schedules_direct_queue: true,
        ..ProcessEpgImport::new(epg_id, true)
    })
    .await
    .assert_succeeded();

    assert_eq!(fresh(epg_id).await?.resync_attempt, 1);
    queue.assert_pushed_where::<ProcessEpgImport>(|job| {
        job.epg_id == epg_id && job.force && job.delay() >= 59.seconds() && job.delay() <= 60.seconds()
    });
    Ok(())
}

#[laravel::test]
async fn the_job_syncs_then_queues_the_channel_import(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake().only::<ImportEpgChannels>();
    let fixture = account().await?;
    let epg_id = sd_epg(&fixture, |values| values).await?;

    app.job(ProcessEpgImport {
        schedules_direct_queue: true,
        ..ProcessEpgImport::new(epg_id, false)
    })
    .await
    .assert_succeeded();

    let epg = fresh(epg_id).await?;
    assert_eq!(epg.progress, 10.0);
    queue.assert_pushed_where::<ImportEpgChannels>(|job| {
        job.epg_id == epg_id
            && job.file == storage::local_disk().join(epg.file_path())
            && job.context["download_path"] == json!(null)
    });
    Ok(())
}

/// "Reset status" while a sync whose token expired waits to log in again, which then works or
/// fails. The test holds the account's login lock, so the sync can't get ahead of the reset.
#[laravel::test]
async fn a_reset_mid_sync_keeps_the_guide_and_the_progress(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake().only::<ImportEpgChannels>();
    for login in [200, 500] {
        let fixture = account().await?;
        let epg_id = sd_epg(&fixture, |values| values.set("auto_resync_on_failure", true)).await?;
        let path = storage::local_disk().join(fresh(epg_id).await?.file_path());
        std::fs::create_dir_all(path.parent().expect("the EPG's folder"))?;
        std::fs::write(&path, "last guide")?;
        {
            let mut world = fixture.world.lock().unwrap();
            world.script("/programs", 403, json!({ "code": 4006, "message": "Token expired" }));
            if login == 500 {
                for _ in 0..2 {
                    world.script("/token", 500, json!({ "code": 3000, "message": "Down" }));
                }
            }
        }
        let name = format!("sd-auth:{}", hex::encode(Sha256::digest(&fixture.username)));
        let lock = CacheLock::try_acquire(&name, 30).await.expect("the login lock");

        let reset = async {
            // The interrupted guide's last progress, before the sync waits for the lock
            while fresh(epg_id).await?.sd_progress != 100.0 {
                laravel::task::sleep(std::time::Duration::from_millis(5)).await;
            }
            actions::reset(&fresh(epg_id).await?, Timestamp::now()).await?;
            lock.release().await;
            laravel::Result::<()>::Ok(())
        };
        let job = ProcessEpgImport {
            schedules_direct_queue: true,
            ..ProcessEpgImport::new(epg_id, true)
        };
        let (reset, ran) = tokio::join!(reset, job.dispatch_sync());
        reset?;
        ran?;

        let epg = fresh(epg_id).await?;
        assert_eq!(epg.status, "pending", "login: {login}");
        assert_eq!((epg.progress, epg.sd_progress), (0.0, 0.0), "login: {login}");
        assert_eq!(guide(&epg).as_deref(), Some("last guide"), "login: {login}");
        let titles: Vec<String> = db::table("notifications")
            .select([db::raw!("data::json->>'title'").alias("title")])
            .filter(col("notifiable_id").eq(fixture.user_id))
            .pluck("title")
            .await?;
        assert_eq!(titles, ["Starting SchedulesDirect Data Sync"], "login: {login}");
        std::fs::remove_dir_all(path.parent().expect("the EPG's folder"))?;
    }
    queue.assert_not_pushed::<ImportEpgChannels>();
    Ok(())
}
