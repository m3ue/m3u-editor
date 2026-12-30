//! The schedule generated for a network: the rotation that fills its window, what a later run keeps
//! of it, the items pinned to a day and time, and the weekly shuffle.

use app::models::NetworkProgramme;
use app::network::schedule::{Options, generate};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::Value;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A network, and the playlist whose movies it plays.
struct Station {
    id: i64,
    user: i64,
    playlist: i64,
    timezone: TimeZone,
}

impl Station {
    async fn new(timezone: &str, set: impl FnOnce(Values) -> Values) -> laravel::Result<Self> {
        let user = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
        )
        .await?;
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", "Movies")
                .set("uuid", laravel::str::uuid())
                .set("url", "http://provider.test/list.m3u")
                .set("user_id", user),
        )
        .await?;
        let network = Values::new()
            .set("name", "Network")
            .set("uuid", laravel::str::uuid())
            .set("user_id", user)
            .set("schedule_window_days", 1);
        Ok(Self {
            id: insert("networks", set(network)).await?,
            user,
            playlist,
            timezone: TimeZone::get(timezone)?,
        })
    }

    /// A movie, with its info, after those already on the network.
    async fn plays(&self, name: &str, info: Value, set: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        let movie = insert(
            "channels",
            Values::new()
                .set("name", name)
                .set("is_vod", true)
                .set("info", info)
                .set("user_id", self.user)
                .set("playlist_id", self.playlist),
        )
        .await?;
        let item = Values::new()
            .set("network_id", self.id)
            .set("contentable_type", "App\\Models\\Channel")
            .set("contentable_id", movie)
            .set("sort_order", movie);
        insert("network_content", set(item)).await?;
        Ok(movie)
    }

    async fn generate(&self, now: &str, force_reset: bool) -> laravel::Result<u64> {
        let options = Options {
            network_id: self.id,
            force_reset,
            now: Some(now.to_owned()),
        };
        generate(&options, &self.timezone).await
    }

    async fn programmes(&self) -> laravel::Result<Vec<NetworkProgramme>> {
        NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(self.id))
            .order_by(NetworkProgramme::start_time.asc())
            .get()
            .await
    }

    /// When each programme starts and ends, by the editor's clock, and its title.
    async fn schedule(&self) -> laravel::Result<Vec<String>> {
        Ok(self
            .programmes()
            .await?
            .iter()
            .map(|programme| {
                format!(
                    "{}-{} {}",
                    programme.start_time.strftime("%a %H:%M"),
                    programme.end_time.strftime("%H:%M"),
                    programme.title
                )
            })
            .collect())
    }

    async fn titles(&self) -> laravel::Result<Vec<String>> {
        Ok(self
            .programmes()
            .await?
            .into_iter()
            .map(|programme| programme.title)
            .collect())
    }
}

fn hours(hours: i64) -> Value {
    json!({ "duration_secs": hours * 3600 })
}

/// A network playing movies of eight hours, twelve, and one that doesn't say (half an hour).
async fn rotation(set: impl FnOnce(Values) -> Values) -> laravel::Result<Station> {
    let station = Station::new("UTC", set).await?;
    station
        .plays(
            "Alpha",
            json!({ "duration_secs": 28_800, "o_name": "Alpha (Uncut)" }),
            |item| item,
        )
        .await?;
    station
        .plays("Bravo", json!({ "duration": "12:00:00" }), |item| item)
        .await?;
    // Its movie was removed with its playlist
    let gone = station.plays("Gone", hours(3), |item| item).await?;
    db::table("channels").filter(col("id").eq(gone)).delete().await?;
    station.plays("Charlie", Value::Null, |item| item).await?;
    Ok(station)
}

#[laravel::test]
async fn the_rotation_fills_the_window_back_to_back(_app: Application) -> laravel::Result<()> {
    let station = rotation(|network| network).await?;

    assert_eq!(station.generate("2026-12-07T10:00:00Z", false).await?, 4);
    assert_eq!(
        station.schedule().await?,
        [
            "Mon 10:00-18:00 Alpha (Uncut)",
            "Mon 18:00-06:00 Bravo",
            "Tue 06:00-06:30 Charlie",
            "Tue 06:30-14:30 Alpha (Uncut)",
        ]
    );
    Ok(())
}

#[laravel::test]
async fn without_looping_the_schedule_ends_with_the_rotation(_app: Application) -> laravel::Result<()> {
    let station = rotation(|network| network.set("loop_content", false)).await?;

    assert_eq!(station.generate("2026-12-07T10:00:00Z", false).await?, 3);
    assert_eq!(station.titles().await?, ["Alpha (Uncut)", "Bravo", "Charlie"]);
    // Its last movie is airing: there's nothing to follow it
    assert_eq!(station.generate("2026-12-08T06:10:00Z", false).await?, 0);
    assert_eq!(station.titles().await?, ["Alpha (Uncut)", "Bravo", "Charlie"]);
    Ok(())
}

#[laravel::test]
async fn a_later_run_keeps_the_past_and_whats_airing(_app: Application) -> laravel::Result<()> {
    let station = rotation(|network| network).await?;
    station.generate("2026-12-07T10:00:00Z", false).await?;
    let first: Vec<i64> = station
        .programmes()
        .await?
        .iter()
        .map(|programme| programme.id)
        .collect();

    // Alpha is on, half an hour into its second showing
    assert_eq!(station.generate("2026-12-08T07:00:00Z", false).await?, 3);
    assert_eq!(
        station.schedule().await?,
        [
            "Mon 10:00-18:00 Alpha (Uncut)",
            "Mon 18:00-06:00 Bravo",
            "Tue 06:00-06:30 Charlie",
            "Tue 06:30-14:30 Alpha (Uncut)",
            "Tue 14:30-02:30 Bravo",
            "Wed 02:30-03:00 Charlie",
            "Wed 03:00-11:00 Alpha (Uncut)",
        ]
    );
    let kept: Vec<i64> = station
        .programmes()
        .await?
        .iter()
        .take(4)
        .map(|programme| programme.id)
        .collect();
    assert_eq!(kept, first);

    // A fresh start drops all of it
    assert_eq!(station.generate("2026-12-08T09:15:00Z", true).await?, 4);
    assert_eq!(
        station.schedule().await?,
        [
            "Tue 09:15-17:15 Alpha (Uncut)",
            "Tue 17:15-05:15 Bravo",
            "Wed 05:15-05:45 Charlie",
            "Wed 05:45-13:45 Alpha (Uncut)",
        ]
    );
    Ok(())
}

#[laravel::test]
async fn pinned_items_play_at_their_time_whatever_is_around_them(_app: Application) -> laravel::Result<()> {
    let station = Station::new("America/New_York", |network| network.set("schedule_window_days", 2)).await?;
    let pin = |day: &'static str, time: &'static str| {
        move |item: Values| item.set("pin_day_of_week", day).set("pin_time_of_day", time)
    };
    station
        .plays("News", json!({ "duration": "30:00" }), pin("tuesday", "06:00"))
        .await?;
    // Would start while the news is on
    station.plays("Late News", hours(1), pin("tuesday", "06:15")).await?;
    station
        .plays("Feature", json!({ "duration": 7200 }), pin("Tuesday", "20:00"))
        .await?;
    station.plays("Filler", hours(8), |item| item).await?;

    // 10:00 on Monday in New York
    assert_eq!(station.generate("2026-12-07T15:00:00Z", false).await?, 7);
    assert_eq!(
        station.schedule().await?,
        [
            "Mon 10:00-18:00 Filler",
            "Mon 18:00-02:00 Filler",
            // Another would run into the news, and then into the feature
            "Tue 06:00-06:30 News",
            "Tue 06:30-14:30 Filler",
            "Tue 20:00-22:00 Feature",
            "Tue 22:00-06:00 Filler",
            "Wed 06:00-14:00 Filler",
        ]
    );
    Ok(())
}

#[laravel::test]
async fn a_shuffle_holds_for_the_week(_app: Application) -> laravel::Result<()> {
    // The order comes from the network's id and the week
    let station = Station::new("UTC", |network| network.set("id", 4242).set("schedule_type", "shuffle")).await?;
    station.plays("Often", hours(1), |item| item.set("weight", 2)).await?;
    let first = station.plays("Part One", hours(1), |item| item).await?;
    station.plays("Part Two", hours(1), |item| item).await?;
    db::table("network_content")
        .filter(col("contentable_id").ge(first))
        .update(Values::new().set("chain_id", 1))
        .await?;
    for name in ["Once", "Seldom", "Never Twice"] {
        station.plays(name, hours(1), |item| item).await?;
    }

    let order = async |now: &str| -> laravel::Result<Vec<String>> {
        db::table("network_programmes").delete().await?;
        station.generate(now, false).await?;
        station.titles().await
    };
    let monday = order("2026-12-07T10:00:00Z").await?;
    assert_eq!(monday.len(), 24);

    // Seven to a rotation, the weighted one twice and the chain's parts in a row, over and over
    let (rotation, rest) = monday.split_at(7);
    assert_eq!(rest[..7], *rotation);
    let mut sorted = rotation.to_vec();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "Never Twice",
            "Often",
            "Often",
            "Once",
            "Part One",
            "Part Two",
            "Seldom"
        ]
    );
    let part = rotation.iter().position(|title| title == "Part One").expect("part one");
    assert_eq!(rotation[part + 1], "Part Two");

    assert_eq!(order("2026-12-10T22:30:00Z").await?, monday);
    assert_ne!(order("2026-12-14T10:00:00Z").await?, monday);
    Ok(())
}
