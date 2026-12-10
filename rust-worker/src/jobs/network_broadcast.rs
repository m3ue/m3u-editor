use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::network::broadcast::Broadcaster;
use crate::notifications::{Notification, existing_user};
use crate::support::lang;

/// A network broadcast started, stopped or restarted (`NetworkBroadcastService`), queued by the
/// panel's Start and Stop Broadcast actions, a network's deletion or last content's removal, a
/// regenerated schedule, and the editor's network playlist and HLS routes.
///
/// `action` is `start_now` (`notify` sends the owner the outcome, as the panel's Start
/// Broadcast showed it), `start_requested` (an on-demand broadcast waits for a viewer),
/// `start_on_connection` (`markConnectionSeen()` then `startNow()`),
/// `stop`, `restart`, or `stop_deleted` for a network that's gone, which only clears the
/// proxy's broadcast for its `uuid`.
#[derive(Queueable)]
pub struct ControlNetworkBroadcast {
    pub network_id: i64,
    pub action: String,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub notify: bool,
}

#[job(name = "network.broadcast", timeout = 5.minutes(), tries = 1)]
impl ControlNetworkBroadcast {
    async fn handle(self) -> laravel::Result<()> {
        if self.action == "stop_deleted" {
            if let Some(uuid) = self.uuid.as_deref().filter(|uuid| !uuid.is_empty()) {
                Broadcaster::stop_deleted(uuid).await;
            }
            return Ok(());
        }
        let Some(mut network) = Broadcaster::find(self.network_id).await? else {
            return Ok(());
        };
        let broadcaster = Broadcaster::load().await?;
        match self.action.as_str() {
            "start_now" => {
                let started = broadcaster.start_now(&mut network).await?;
                if self.notify
                    && let Some(user_id) = existing_user(Some(network.user_id)).await?
                {
                    let notification = if started {
                        Notification::success()
                            .title(lang::get("Broadcast Started"))
                            .body(format!("Broadcasting started for {}", network.name))
                    } else {
                        Notification::danger().title(lang::get("Failed to Start")).body(
                            network.broadcast_error.clone().unwrap_or_else(|| {
                                "Could not start broadcast. Check that there is content scheduled.".into()
                            }),
                        )
                    };
                    notification.send_to(user_id).await?;
                }
            }
            "start_requested" => {
                broadcaster.start_requested(&mut network).await?;
            }
            "start_on_connection" => {
                broadcaster.mark_connection_seen(&mut network).await?;
                broadcaster.start_now(&mut network).await?;
            }
            "stop" => {
                broadcaster.stop(&mut network, false, false).await?;
            }
            "restart" => {
                broadcaster.restart(&mut network).await?;
            }
            other => tracing::warn!(
                network_id = network.id,
                action = other,
                "Unknown network broadcast action"
            ),
        }
        Ok(())
    }
}

/// The proxy's broadcast callback (`programme_ended` or `broadcast_failed`), handled off the
/// request so a retry's backoff doesn't hold the proxy's connection open.
#[derive(Queueable)]
pub struct HandleNetworkBroadcastCallback {
    pub network_id: i64,
    pub event: String,
    pub data: Value,
}

#[job(name = "network.broadcast-callback", timeout = 5.minutes(), tries = 1)]
impl HandleNetworkBroadcastCallback {
    async fn handle(self) -> laravel::Result<()> {
        let Some(mut network) = Broadcaster::find(self.network_id).await? else {
            return Ok(());
        };
        let broadcaster = Broadcaster::load().await?;
        let handled = match self.event.as_str() {
            "programme_ended" => broadcaster.handle_programme_ended(&mut network, &self.data).await,
            "broadcast_failed" => broadcaster.handle_broadcast_failed(&mut network, &self.data).await,
            _ => Ok(()),
        };
        if let Err(error) = handled {
            tracing::error!(
                network_id = network.id,
                event = self.event,
                exception = %error,
                "Error handling broadcast callback"
            );
        }
        Ok(())
    }
}
