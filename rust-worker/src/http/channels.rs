//! The private channels a signed-in browser may subscribe to (`routes/channels.php`), which
//! the framework authorizes at `POST /broadcasting/auth`. The TV app's channels authorize at
//! its own `broadcasting/auth` route (`handlers::tv_api`).

use laravel::broadcast::Channels;
use laravel::prelude::*;

use crate::models::User;

pub fn routes(channel: &mut Channels) {
    // The user's notifications (`crate::notifications`)
    channel.private("App.Models.User.{id}", own);
    // The Download Queue's live updates
    channel.private("arr-queue.{id}", own);
}

/// `(int) $user->id === (int) $id`.
async fn own(Params(id): Params<i64>, user: Authenticated<User>) -> bool {
    user.id == id
}
