//! `Notification::tvBroadcast()`: the `tv_notifications` row, the `tv.notification` broadcast
//! on the channels that may read it, and the push queued for the registered devices.

use app::playlist::output::Kind;
use app::tv_notifications::{Audience, Recipient, SendPushNotificationRelay, TvNotification};
use laravel::db::{self, Values};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use laravel::{broadcast, queue};

/// A playlist and its owner.
async fn playlist() -> laravel::Result<(i64, Recipient)> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "tv")
                .set("email", "tv@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "TV")
                .set("uuid", uuid.clone())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok((
        user_id,
        Recipient {
            kind: Kind::Standard,
            id,
            uuid,
        },
    ))
}

/// A Playlist Auth assigned to the playlist.
async fn playlist_auth(user_id: i64, playlist_id: i64, enabled: bool) -> laravel::Result<i64> {
    let id: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "guest")
                .set("user_id", user_id)
                .set("username", format!("guest-{}", laravel::str::uuid()))
                .set("password", "secret")
                .set("enabled", enabled),
            "id",
        )
        .await?;
    db::table("authenticatables")
        .insert(
            Values::new()
                .set("playlist_auth_id", id)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlist_id),
        )
        .await?;
    Ok(id)
}

fn completed() -> TvNotification {
    TvNotification {
        title: "Request Completed".into(),
        body: Some("Imported Movie".into()),
        status: "success".into(),
    }
}

#[laravel::test]
async fn notifies_one_playlist_auth(app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let queue = queue::fake();
    let (user_id, recipient) = playlist().await?;
    let auth_id = playlist_auth(user_id, recipient.id, true).await?;

    completed()
        .broadcast(
            &recipient,
            "requests",
            Audience::PlaylistAuth(auth_id),
            Some(json!({ "request_id": 2 })),
            &TimeZone::UTC,
        )
        .await?;

    app.assert_database_has(
        "tv_notifications",
        json!({
            "notifiable_type": "playlist",
            "notifiable_id": recipient.id,
            "channel": "requests",
            "admin_only": false,
            "playlist_auth_id": auth_id,
            "title": "Request Completed",
            "body": "Imported Movie",
            "status": "success",
        }),
    )
    .await;
    let sent = broadcasts.broadcast_named("tv.notification");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].channels,
        [format!("private-tv.playlist.{}.{auth_id}", recipient.uuid)]
    );
    assert_eq!(sent[0].payload["metadata"], json!({ "request_id": 2 }));
    assert_eq!(sent[0].payload["playlist_auth_id"], json!(auth_id));
    let id = sent[0].payload["id"].as_str().unwrap_or_default().to_string();
    queue.assert_pushed_where::<SendPushNotificationRelay>(|job| {
        job.playlist_auth_id == Some(auth_id)
            && job.notification_uuid.as_deref() == Some(id.as_str())
            && job.data == Some(json!({ "request_id": 2 }))
    });

    Ok(())
}

#[laravel::test]
async fn reaches_every_entitled_channel(_app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let (user_id, recipient) = playlist().await?;
    let entitled = playlist_auth(user_id, recipient.id, true).await?;
    let disabled = playlist_auth(user_id, recipient.id, false).await?;

    completed()
        .broadcast(&recipient, "general", Audience::Everyone, None, &TimeZone::UTC)
        .await?;

    let mut channels: Vec<String> = broadcasts
        .broadcast_named("tv.notification")
        .into_iter()
        .flat_map(|sent| sent.channels)
        .collect();
    channels.sort();
    let uuid = &recipient.uuid;
    let mut expected = vec![
        format!("private-tv.playlist-admin.{uuid}"),
        format!("private-tv.playlist.{uuid}"),
        format!("private-tv.playlist.{uuid}.{entitled}"),
    ];
    expected.sort();
    assert_eq!(channels, expected);
    assert!(
        !channels
            .iter()
            .any(|channel| channel.ends_with(&format!(".{disabled}")))
    );

    Ok(())
}

#[laravel::test]
async fn reaches_only_the_admin_channel(_app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let queue = queue::fake();
    let (user_id, recipient) = playlist().await?;
    playlist_auth(user_id, recipient.id, true).await?;

    completed()
        .broadcast(&recipient, "general", Audience::AdminOnly, None, &TimeZone::UTC)
        .await?;

    let sent = broadcasts.broadcast_named("tv.notification");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].channels,
        [format!("private-tv.playlist-admin.{}", recipient.uuid)]
    );
    queue.assert_pushed_where::<SendPushNotificationRelay>(|job| job.admin_only && job.playlist_auth_id.is_none());

    Ok(())
}
