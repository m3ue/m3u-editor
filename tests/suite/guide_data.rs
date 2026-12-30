//! The guide viewer's data: an EPG's channels and programmes (`/api/epg/...`), and a playlist's
//! guide, which only a login that may play the playlist gets stream URLs in.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

const NOW: &str = "2026-12-02T12:30:00Z";

fn at(time: &str) -> Timestamp {
    time.parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user(name: &str) -> laravel::Result<User> {
    let user = Values::new()
        .set("name", name)
        .set("email", format!("{name}@example.com"))
        .set("password", "unused");
    User::query().find(insert("users", user).await?).await?.or_abort(404)
}

async fn playlist(owner: i64, values: Values) -> laravel::Result<(i64, String)> {
    let uuid = laravel::str::uuid().to_string();
    let playlist = values
        .set("name", "Den TV")
        .set("uuid", uuid.as_str())
        .set("user_id", owner);
    Ok((insert("playlists", playlist).await?, uuid))
}

async fn channel(owner: i64, playlist: i64, title: &str, values: Values) -> laravel::Result<i64> {
    let channel = values
        .set("user_id", owner)
        .set("playlist_id", playlist)
        .set("title", title)
        .set("name", title)
        .set("url", "http://203.0.113.10/live/u/p/1.ts")
        .set("enabled", true);
    insert("channels", channel).await
}

/// An EPG with a programme for each channel id at noon, titled `{title} at Noon`: its id, UUID
/// and channels.
async fn epg(owner: i64, title: &str, channel_ids: &[&str]) -> laravel::Result<(i64, String, Vec<i64>)> {
    let uuid = laravel::str::uuid().to_string();
    let epg = insert(
        "epgs",
        Values::new()
            .set("name", title)
            .set("uuid", uuid.as_str())
            .set("is_cached", true)
            .set("user_id", owner),
    )
    .await?;
    let directory = app::support::storage::local_disk().join(format!("epg-cache/{uuid}/v2"));
    std::fs::create_dir_all(&directory)?;
    let metadata = json!({"cache_created": 1, "total_programmes": channel_ids.len()});
    std::fs::write(directory.join("metadata.json"), metadata.to_string())?;
    let store = rusqlite::Connection::open(directory.join("programmes.sqlite")).expect("a programme store");
    store
        .execute_batch(
            "CREATE TABLE programmes (channel_id TEXT NOT NULL, date TEXT NOT NULL, start_ts INTEGER NOT NULL, stop_ts INTEGER, data TEXT NOT NULL)",
        )
        .expect("its table");
    let noon = at("2026-12-02T12:00:00Z").as_second();
    let mut channels = Vec::new();
    for channel_id in channel_ids {
        store
            .execute(
                "INSERT INTO programmes VALUES (?1, '2026-12-02', ?2, ?3, ?4)",
                rusqlite::params![
                    channel_id,
                    noon,
                    noon + 3600,
                    json!({"title": format!("{title} at Noon")}).to_string()
                ],
            )
            .expect("a programme");
        let channel = Values::new()
            .set("name", *channel_id)
            .set("display_name", channel_id.to_uppercase())
            .set("channel_id", *channel_id)
            .set("epg_id", epg)
            .set("user_id", owner);
        channels.push(insert("epg_channels", channel).await?);
    }
    Ok((epg, uuid, channels))
}

async fn data(app: &Application, path: &str) -> Value {
    app.get(path).await.assert_ok().json()
}

/// The channels' values of `key`, in the page's order.
fn plucked(guide: &Value, key: &str) -> Vec<Value> {
    let mut channels: Vec<&Value> = match &guide["channels"] {
        Value::Array(channels) => channels.iter().collect(),
        channels => channels.as_object().expect("channels").values().collect(),
    };
    channels.sort_by_key(|channel| channel["sort_index"].as_i64());
    channels.into_iter().map(|channel| channel[key].clone()).collect()
}

#[laravel::test]
async fn an_epgs_channels_come_with_their_programmes(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let owner = user("owner").await?;
    let (id, uuid, _) = epg(owner.id, "News", &["alpha", "bravo", "charlie"]).await?;
    let guide = data(&app, &format!("/api/epg/{uuid}/data?per_page=2")).await;
    assert_eq!(guide["epg"], json!({"id": id, "name": "News", "uuid": uuid}));
    // Today, and a day either side for other time zones
    assert_eq!(guide["date_range"], json!({"start": "2026-12-01", "end": "2026-12-03"}));
    assert_eq!(
        guide["pagination"],
        json!({
            "current_page": 1,
            "per_page": 2,
            "total_channels": 3,
            "returned_channels": 2,
            "has_more": true,
            "next_page": 2,
        })
    );
    assert_eq!(plucked(&guide, "display_name"), ["ALPHA", "BRAVO"]);
    let programme = &guide["programmes"]["alpha"][0];
    assert_eq!(
        (&programme["title"], &programme["start"]),
        (&json!("News at Noon"), &json!("2026-12-02T12:00:00.000000Z"))
    );
    assert_eq!(guide["cache_info"]["total_programmes"], 3);

    let found = data(&app, &format!("/api/epg/{uuid}/data?search=CHAR")).await;
    assert_eq!(plucked(&found, "id"), ["charlie"]);
    assert_eq!(found["pagination"]["total_channels"], 1);
    let next_week = data(
        &app,
        &format!("/api/epg/{uuid}/data?start_date=2026-12-10&end_date=2026-12-08"),
    )
    .await;
    assert_eq!(
        (&next_week["date_range"], &next_week["programmes"]),
        (&json!({"start": "2026-12-08", "end": "2026-12-10"}), &json!([]))
    );

    // A merged guide's channels come from its sources, the first to have one winning
    let (second, _, _) = epg(owner.id, "Sports", &["bravo", "delta"]).await?;
    let merged_uuid = laravel::str::uuid().to_string();
    let merged = insert(
        "epgs",
        Values::new()
            .set("name", "Both")
            .set("uuid", merged_uuid.as_str())
            .set("is_merged", true)
            .set("channel_count", 4)
            .set("user_id", owner.id),
    )
    .await?;
    for (order, source) in [id, second].into_iter().enumerate() {
        db::table("merged_epg_epg")
            .insert(
                Values::new()
                    .set("merged_epg_id", merged)
                    .set("epg_id", source)
                    .set("sort_order", order as i32),
            )
            .await?;
    }
    let both = data(&app, &format!("/api/epg/{merged_uuid}/data")).await;
    assert_eq!(plucked(&both, "id"), ["alpha", "bravo", "charlie", "delta"]);
    assert_eq!(both["programmes"]["bravo"][0]["title"], "News at Noon");
    assert_eq!(both["programmes"]["delta"][0]["title"], "Sports at Noon");

    db::table("epgs")
        .filter(col("id").eq(id))
        .update(Values::new().set("is_cached", false))
        .await?;
    let uncached = app.get(format!("/api/epg/{uuid}/data")).await;
    uncached.assert_status(500);
    assert_eq!(
        uncached.json()["error"],
        "Failed to retrieve EPG cache. Please try generating the EPG cache."
    );
    let nowhere = laravel::str::uuid();
    app.get(format!("/api/epg/{nowhere}/data")).await.assert_status(404);
    app.get(format!("/api/epg/playlist/{nowhere}/data"))
        .await
        .assert_status(404);
    Ok(())
}

#[laravel::test]
async fn only_a_login_of_the_playlists_gets_its_streams(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let (owner, other) = (user("owner").await?, user("other").await?);
    let (id, uuid) = playlist(
        owner.id,
        Values::new()
            .set("auto_channel_increment", true)
            .set("dummy_epg", true)
            .set("dummy_epg_length", "360"),
    )
    .await?;
    let (elsewhere, _) = playlist(other.id, Values::new()).await?;
    for (username, playlist) in [("den", id), ("stranger", elsewhere)] {
        let auth = insert(
            "playlist_auths",
            Values::new()
                .set("name", username)
                .set("username", username)
                .set("password", "secret")
                .set("user_id", owner.id),
        )
        .await?;
        let assigned = Values::new()
            .set("playlist_auth_id", auth)
            .set("authenticatable_type", "playlist")
            .set("authenticatable_id", playlist);
        insert("authenticatables", assigned).await?;
    }
    let (_, _, mapped) = epg(owner.id, "News", &["noon"]).await?;
    let news = channel(
        owner.id,
        id,
        "News",
        Values::new()
            .set("sort", 1)
            .set("group", "Info")
            .set("tvg_shift", "2")
            .set("epg_channel_id", mapped[0]),
    )
    .await?;
    let match_day = channel(
        owner.id,
        id,
        "Match Day",
        Values::new().set("sort", 2).set("group", "Sports"),
    )
    .await?;
    let off = channel(owner.id, id, "Off", Values::new().set("group", "Off")).await?;
    db::table("channels")
        .filter(col("id").eq(off))
        .update(Values::new().set("enabled", false))
        .await?;

    let path = format!("/api/epg/playlist/{uuid}/data");
    let guide = data(&app, &path).await;
    assert_eq!(guide["playable"], false);
    assert_eq!(plucked(&guide, "url"), [Value::Null, Value::Null]);
    assert_eq!(plucked(&guide, "display_name"), ["News", "Match Day"]);
    assert_eq!(plucked(&guide, "channel_number"), [json!(1), json!(2)]);
    // Moved by the channel's own shift, and made up for a channel without a guide
    let programmes = &guide["programmes"];
    assert_eq!(programmes[news.to_string()][0]["start"], "2026-12-02T14:00:00+00:00");
    let made_up = programmes[match_day.to_string()].as_array().expect("programmes");
    assert_eq!(
        (
            made_up.len(),
            &made_up[0]["title"],
            &made_up[0]["start"],
            &made_up[0]["stop"]
        ),
        (
            12,
            &json!("Match Day"),
            &json!("2026-12-01T00:00:00+00:00"),
            &json!("2026-12-01T06:00:00+00:00")
        )
    );

    let own = format!("/live/owner/{uuid}/{news}.ts?proxy=true&player=true");
    let guests = format!("/live/den/secret/{news}.ts?proxy=true&player=true");
    let signed_in = app.get(path.as_str()).acting_as(&owner).await.json();
    assert_eq!(plucked(&signed_in, "url")[0], own);
    for (login, expected) in [
        (format!("username=owner&password={uuid}"), json!(own)),
        ("username=den&password=secret".to_owned(), json!(guests)),
        ("username=den&password=wrong".to_owned(), Value::Null),
        // A login of another playlist
        ("username=stranger&password=secret".to_owned(), Value::Null),
    ] {
        let guide = data(&app, &format!("{path}?{login}")).await;
        assert_eq!(guide["playable"], !expected.is_null());
        assert_eq!(plucked(&guide, "url")[0], expected, "{login}");
    }
    let signed_in = app.get(path.as_str()).acting_as(&other).await.json();
    assert_eq!(signed_in["playable"], false);

    // Found or picked, a channel keeps its number
    for query in ["search=match", "group=SPORTS", "per_page=1&page=2"] {
        let guide = data(&app, &format!("{path}?{query}")).await;
        assert_eq!(plucked(&guide, "id"), [json!(match_day)], "{query}");
        assert_eq!(plucked(&guide, "channel_number"), [json!(2)], "{query}");
    }
    assert_eq!(
        data(&app, &format!("/api/epg/playlist/{uuid}/groups")).await,
        json!({"groups": ["Info", "Sports"]})
    );
    Ok(())
}

/// A page's dates and size are as the request says, and its programmes are all in memory at once.
#[laravel::test]
async fn a_guide_page_is_bounded(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let owner = user("owner").await?;
    let (id, uuid) = playlist(
        owner.id,
        Values::new().set("dummy_epg", true).set("dummy_epg_length", "720"),
    )
    .await?;
    let news = channel(owner.id, id, "News", Values::new()).await?;
    let path = format!("/api/epg/playlist/{uuid}/data");

    // As long as any guide is, a range is what was asked for
    let guide = data(&app, &format!("{path}?start_date=2026-11-01&end_date=2027-01-02")).await;
    assert_eq!(guide["date_range"], json!({"start": "2026-11-01", "end": "2027-01-02"}));
    assert_eq!(guide["pagination"]["per_page"], 50);
    let month = json!({"start": "2026-11-01", "end": "2027-01-02"});
    for (dates, range, slots) in [
        ("start_date=0001-01-01&end_date=9999-12-01", &month, 126),
        (
            "start_date=9998-12-01&end_date=9998-12-01",
            &json!({"start": "9998-11-30", "end": "9998-12-02"}),
            6,
        ),
    ] {
        let guide = data(&app, &format!("{path}?{dates}")).await;
        assert_eq!(&guide["date_range"], range, "{dates}");
        let made_up = guide["programmes"][news.to_string()].as_array().map(Vec::len);
        assert_eq!(made_up, Some(slots), "{dates}");
    }

    for (query, per_page) in [
        ("per_page=1000", 1000),
        ("per_page=1000000", 1050),
        ("per_page=-1", 1050),
        ("per_page=1000&start_date=2000-01-01&end_date=2100-01-01", 50),
    ] {
        let guide = data(&app, &format!("{path}?{query}")).await;
        assert_eq!(guide["pagination"]["per_page"], per_page, "{query}");
        assert_eq!(guide["pagination"]["has_more"], false, "{query}");
    }
    Ok(())
}

/// What follows an event fills the window asked for, however long ago the event was.
#[laravel::test]
async fn an_events_padding_starts_with_the_window(app: Application) -> laravel::Result<()> {
    app.travel_to(at(NOW));
    let owner = user("owner").await?;
    let profile = insert(
        "aed_profiles",
        Values::new()
            .set("user_id", owner.id)
            .set("name", "Fights")
            .set("title_regex", "^(.+?) @")
            .set("time_regex", "(\\d{2}:\\d{2})$")
            .set("time_format", "H:i")
            .set("date_regex", "@ (\\d{4}-\\d{2}-\\d{2})")
            .set("date_format", "Y-m-d")
            .set("event_duration_minutes", 180)
            .set("post_event_format", "After {title}"),
    )
    .await?;
    let (id, uuid) = playlist(owner.id, Values::new()).await?;
    let fight = channel(
        owner.id,
        id,
        "Fight Night @ 2026-11-01 19:00",
        Values::new().set("aed_profile_id", profile),
    )
    .await?;

    // Slots of its three hours, from its end at 22:00
    let guide = data(&app, &format!("/api/epg/playlist/{uuid}/data")).await;
    let programmes = guide["programmes"][fight.to_string()].as_array().expect("programmes");
    let after: Vec<&Value> = programmes
        .iter()
        .filter(|programme| programme["title"] == "After Fight Night")
        .collect();
    assert_eq!(after.len(), 25);
    assert_eq!(after[0]["start"], "2026-11-30T22:00:00+00:00");
    assert_eq!(after[0]["stop"], "2026-12-01T01:00:00+00:00");
    assert_eq!(after[24]["stop"], "2026-12-03T23:59:59+00:00");

    // The Xtream API's guide of a day, as far off as it can be
    let batch = format!("/player_api.php?username=owner&password={uuid}&action=get_epg_batch&stream_ids={fight}&date");
    for (day, first) in [
        ("2026-12-02", "2026-12-01 22:00:00"),
        ("9998-12-01", "9998-11-30 22:00:00"),
    ] {
        let listings = data(&app, &format!("{batch}={day}")).await;
        let listings = listings[fight.to_string()]["epg_listings"]
            .as_array()
            .expect("listings");
        assert_eq!(listings.len(), 18, "{day}");
        assert_eq!(listings[0]["start"], "2026-11-01 19:00:00");
        assert_eq!(listings[1]["start"], first);
    }
    Ok(())
}
