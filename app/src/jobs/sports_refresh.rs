use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use serde_json::json;

use crate::epg::aed::AedProfile;
use crate::sports::refresh::Refresher;
use crate::support::php_cache::{self, CacheLock};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

/// `RefreshSportsAedProfile`'s unique id, under Laravel's unique job lock prefix (the editor
/// takes the same lock before it queues one).
fn unique_lock(profile_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\RefreshSportsAedProfile:sports_aed_refresh_{profile_id}")
}

/// `$uniqueFor`: one refresh per profile covers every request that saw gaps.
const UNIQUE_SECONDS: u64 = 1800;

/// The gap between batches, in which a queued sync can start.
const BATCH_PAUSE_SECONDS: i64 = 5;

/// Team lists come a rate limit's worth at a time.
const TEAM_RETRY_SECONDS: i64 = 60;

const MAX_TEAM_RETRIES: u32 = 8;

/// The editor's `RefreshSportsAedProfile`: a profile's games fetched one step per attempt
/// (each batch of leagues, then the missing team lists), released between steps so other
/// queued work gets a turn. A step that throws ends the refresh; the next scheduled one
/// starts over. `force` (a manual refresh) refetches the games instead of reading the cache.
#[derive(Queueable)]
pub struct RefreshSportsAedProfile {
    pub profile_id: i64,
    #[serde(default)]
    pub force: bool,
}

// Releases count as attempts, so a limit on time replaces one on tries
#[job(name = "sports.refresh-aed-profile", timeout = 5.minutes(), retry_for = 2.hours(), max_errors = 1)]
impl RefreshSportsAedProfile {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let step = self.step(attempt.number()).await;
        match step {
            Ok(Some(delay)) => attempt.release(delay.seconds()),
            // A unique job's lock is released once it finishes, not between its releases
            _ => CacheLock::force_release(&unique_lock(self.profile_id)).await,
        }
        step.map(|_| ())
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        CacheLock::force_release(&unique_lock(self.profile_id)).await;
        Ok(())
    }
}

impl RefreshSportsAedProfile {
    /// The profile's refresh queued, unless one is already queued or running.
    pub async fn queue(profile_id: i64) -> laravel::Result<()> {
        Self::queue_with(profile_id, false).await
    }

    /// A manual refresh (the AED Profiles' Refresh Games), which refetches the games.
    pub async fn queue_forced(profile_id: i64) -> laravel::Result<()> {
        Self::queue_with(profile_id, true).await
    }

    async fn queue_with(profile_id: i64, force: bool) -> laravel::Result<()> {
        if CacheLock::try_acquire(&unique_lock(profile_id), UNIQUE_SECONDS)
            .await
            .is_some()
        {
            Self { profile_id, force }.dispatch().await?;
        }
        Ok(())
    }

    /// `handle()`: the step for this attempt (counted from 1), and the seconds to release the
    /// job for when there's another step to come.
    pub async fn step(&self, attempt: u32) -> laravel::Result<Option<i64>> {
        let Some(profile) = AedProfile::find_many(vec![self.profile_id], None).await?.pop() else {
            return Ok(None);
        };
        let refresher = Refresher::new(&GeneralSettings::load().await?, app_time::instant());
        if !profile.sports_matching || !refresher.is_enabled() {
            return Ok(None);
        }

        let batches = refresher.game_batches(&profile);
        let step = attempt as usize;
        if step == 1 && self.force {
            refresher.forget_games(&profile).await;
        }
        if step <= batches.len() {
            refresher.fetch_games(&profile, &batches[step - 1]).await;
            if step < batches.len() {
                return Ok(Some(BATCH_PAUSE_SECONDS));
            }
        }

        let first_team_step = batches.len().max(1);
        let missing = refresher.fetch_missing_teams(&profile).await;
        if step == first_team_step {
            refresher.finish_refresh(&profile, self.force).await?;
        }
        Ok(self
            .wait_for_teams(missing, step.saturating_sub(first_team_step) as u32)
            .await)
    }

    /// `waitForTeams()`: a first run can have more team lists to fetch than a rate limit
    /// allows at once, so it comes back for them until they're done or stop coming.
    async fn wait_for_teams(&self, missing: usize, retries: u32) -> Option<i64> {
        let key = format!("sports:aed:missing-teams:{}", self.profile_id);
        let previously_missing = if retries == 0 {
            None
        } else {
            php_cache::get(&key).await.map(|value| php::int(&value))
        };
        let missing = missing as i64;
        if missing == 0 || retries >= MAX_TEAM_RETRIES || previously_missing.is_some_and(|previous| missing >= previous)
        {
            php_cache::forget_many(&[key]).await;
            return None;
        }
        php_cache::put(&key, &json!(missing), 3600).await;
        Some(TEAM_RETRY_SECONDS)
    }
}
