//! `app:check-subscription-expirations` (daily at 09:00) and `SubscriptionExpiryService`: each
//! Xtream playlist's owner told once when its subscription (or each pooled profile's) enters
//! the warning window, and once more when it expires.

use laravel::db::{self, col};
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::notifications::{Notification, existing_user};
use crate::proxy::profiles::PlaylistProfile;
use crate::support::settings::GeneralSettings;
use crate::support::{alerts, php_cache, php_date_format};
use laravel::lang;

/// While alerts for expiring subscriptions are on, every Xtream playlist checked. A playlist
/// that fails is logged and the rest still run.
pub async fn check_all() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    if !settings.bool("alerts_on_subscription_expiring", false) {
        return Ok(());
    }
    let playlists: Vec<(i64, i64, String, bool, Option<String>)> = db::table("playlists")
        .select(["id", "user_id", "name", "profiles_enabled", "xtream_status"])
        .filter(col("xtream").eq(true))
        .order_by(col("id").asc())
        .get()
        .await?;
    let checker = Checker::new(&settings);
    for playlist in playlists {
        let id = playlist.0;
        if let Err(error) = checker.check_playlist(playlist).await {
            tracing::error!(playlist = id, "subscription expiry check failed: {error}");
        }
    }
    Ok(())
}

struct Checker {
    timezone: TimeZone,
    warning_days: i64,
}

impl Checker {
    fn new(settings: &GeneralSettings) -> Self {
        Self {
            timezone: settings.timezone(),
            warning_days: settings
                .value("subscription_expiry_warning_days")
                .map(crate::support::json::int)
                .filter(|days| *days != 0)
                .unwrap_or(7),
        }
    }

    /// `checkPlaylist()`: pooled playlists per provider profile (disabled ones too, as the
    /// profile refresh disables expired ones first), else the playlist's own stored status.
    async fn check_playlist(
        &self,
        (id, user_id, name, profiles_enabled, xtream_status): (i64, i64, String, bool, Option<String>),
    ) -> laravel::Result<()> {
        if profiles_enabled {
            let profiles = PlaylistProfile::query()
                .filter(PlaylistProfile::playlist_id.eq(id))
                .order_by(PlaylistProfile::id.asc())
                .get()
                .await?;
            if !profiles.is_empty() {
                for profile in profiles {
                    let owner = match existing_user(profile.user_id).await? {
                        Some(owner) => Some(owner),
                        None => existing_user(Some(user_id)).await?,
                    };
                    let info = profile.cached_provider_info().await;
                    let label = format!("{name} / {}", profile.name.as_deref().unwrap_or_default());
                    self.notify_if_due(Some(&info), owner, &label, &format!("profile:{}", profile.id))
                        .await?;
                }
                return Ok(());
            }
        }
        let status = xtream_status.and_then(|status| serde_json::from_str::<Value>(&status).ok());
        let owner = existing_user(Some(user_id)).await?;
        self.notify_if_due(status.as_ref(), owner, &name, &format!("playlist:{id}"))
            .await
    }

    /// `notifyIfDue()`: each state recorded per expiry date in the database cache store, which
    /// survives restarts, so a renewal resets it.
    async fn notify_if_due(
        &self,
        provider_info: Option<&Value>,
        owner: Option<i64>,
        subscription: &str,
        key: &str,
    ) -> laravel::Result<()> {
        let Some(expires_at) = super::profiles::expires_at(provider_info, &self.timezone) else {
            return Ok(());
        };
        let Some(owner) = owner else {
            return Ok(());
        };
        let remaining = expires_at.as_second() - laravel::now().timestamp().as_second();
        let expired = remaining <= 0;
        let days = if expired { 0 } else { (remaining + 86_399) / 86_400 };
        if !expired && days > self.warning_days {
            return Ok(());
        }
        let cache_key = format!(
            "subscription-expiry-alert:{key}:{}:{}",
            expires_at.as_second(),
            if expired { "expired" } else { "expiring" }
        );
        if php_cache::database::has(&cache_key).await? {
            return Ok(());
        }

        let date = php_date_format::format(&expires_at.to_zoned_datetime(self.timezone.clone()), "M j, Y");
        let (title, body) = if expired {
            (
                lang::get!("Subscription expired"),
                lang::get!(
                    ":subscription expired on :date.",
                    subscription = subscription,
                    date = date
                ),
            )
        } else {
            (
                lang::get!("Subscription expiring soon"),
                lang::choice!(
                    days,
                    ":subscription expires in :days day, on :date.",
                    ":subscription expires in :days days, on :date.",
                    subscription = subscription,
                    days = days,
                    date = date
                ),
            )
        };

        // Recorded only once the in-app notification is saved, so a failed save retries next run
        let notification = Notification::warning().title(title.clone()).body(body.clone());
        notification.send_to_database(owner).await?;
        php_cache::database::put(&cache_key, &json!(true), seconds_until_next_year()).await?;
        notification.broadcast(owner).await;
        alerts::send(&format!("[{title}] {body}")).await;
        Ok(())
    }
}

/// `now()->addYear()`, in seconds.
fn seconds_until_next_year() -> i64 {
    let now = laravel::now().timestamp();
    now.to_zoned_datetime(TimeZone::UTC)
        .checked_add(laravel::time::ToSpan::years(1))
        .map_or(365 * 86_400, |next: laravel::time::ZonedDateTime| {
            next.timestamp().as_second() - now.as_second()
        })
}
