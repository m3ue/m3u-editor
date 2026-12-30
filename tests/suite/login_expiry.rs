//! A login's expiry, kept in the editor's own time, on every URL that carries the login: read in
//! UTC instead, an expired login would work for hours more in one timezone and stop hours early
//! in another.

use app::support::app_time;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use laravel::time::{Span, ToSpan};

fn app_in(timezone: &'static str) -> Application {
    app::testing::configure().with_envs([("TZ", timezone)]).create()
}

fn tokyo_app() -> Application {
    app_in("Asia/Tokyo")
}

fn new_york_app() -> Application {
    app_in("America/New_York")
}

#[laravel::test(app = tokyo_app)]
async fn an_expiry_is_read_in_a_timezone_ahead_of_utc(app: Application) -> laravel::Result<()> {
    expires_in_the_editors_time(app).await
}

#[laravel::test(app = new_york_app)]
async fn an_expiry_is_read_in_a_timezone_behind_utc(app: Application) -> laravel::Result<()> {
    expires_in_the_editors_time(app).await
}

async fn expires_in_the_editors_time(app: Application) -> laravel::Result<()> {
    let owner: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
            "id",
        )
        .await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner),
            "id",
        )
        .await?;
    let auth: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "den")
                .set("username", "den")
                .set("password", "secret")
                .set("enabled", true)
                .set("user_id", owner),
            "id",
        )
        .await?;
    db::table("authenticatables")
        .insert(
            Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlist),
        )
        .await?;
    let zone = GeneralSettings::load().await?.timezone();
    let expire = async |from_now: Span| {
        // As the editor's date picker saves it: its own wall clock
        let at = app_time::now(&zone) + from_now;
        db::table("playlist_auths")
            .filter(col("id").eq(auth))
            .update(Values::new().set("expires_at", app_time::column(at, &TimeZone::UTC)))
            .await
    };
    // Nothing is cached, recorded or listed under these ids, so a login that works finds nothing
    let uuid = laravel::str::uuid();
    let routes = [
        ("/player_api.php?username=den&password=secret".to_owned(), 200, 401),
        (format!("/cached-content/den/secret/{uuid}.mkv"), 404, 401),
        (format!("/dvr/den/secret/{uuid}.ts"), 404, 401),
        (format!("/dvr/den/secret/{uuid}/edl"), 404, 401),
        (format!("/dvr/den/secret/{uuid}/live.m3u8"), 404, 401),
    ];
    for (from_now, works) in [(1.hour(), true), ((-1).hour(), false)] {
        expire(from_now).await?;
        for (route, working, expired) in &routes {
            app.get(route.as_str())
                .header("Accept", "application/json")
                .await
                .assert_status(if works { *working } else { *expired });
        }
    }
    Ok(())
}
