use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel_rust_wayfinder::Page;

use crate::models::User;

/// The signed-in user's home: what they have, at a glance.
#[derive(Page)]
#[page("Dashboard")]
pub struct Dashboard {
    playlists: u64,
    channels: u64,
    epgs: u64,
}

#[laravel::auth::page(home)]
pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    let count = async |table: &str| -> laravel::Result<u64> {
        db::table(table).filter(col("user_id").eq(user.id)).count().await
    };
    Ok(Dashboard {
        playlists: count("playlists").await?,
        channels: count("channels").await?,
        epgs: count("epgs").await?,
    }
    .render())
}
