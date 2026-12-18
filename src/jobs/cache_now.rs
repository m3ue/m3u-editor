use laravel::queue::{Queueable, job};

use crate::media::cached_content_dispatch::{self, Counts, Dispatched, Pick};
use crate::notifications::{Notification, existing_user};
use crate::support::{app_time, lang};

/// The editor's `CacheNow` panel action, queued: one VOD channel (`vod`) or episode
/// (`episode`) cached, the user told how it went (`cacheNowNotification()`).
#[derive(Queueable)]
pub struct CacheNow {
    /// `vod` or `episode`.
    pub kind: String,
    pub id: i64,
    pub user_id: i64,
}

#[job(name = "cache.now", tries = 1, timeout = 2.minutes())]
impl CacheNow {
    async fn handle(self) -> laravel::Result<()> {
        let Some(user_id) = existing_user(Some(self.user_id)).await? else {
            return Ok(());
        };
        let Some(pick) = Pick::parse(&self.kind) else {
            return Ok(());
        };
        let counts =
            cached_content_dispatch::cache_now(pick, &[self.id], None, None, &app_time::timezone(None)).await?;
        // The item is gone when nothing was tallied
        let Some(result) = Dispatched::ALL.into_iter().find(|result| counts.get(*result) > 0) else {
            return Ok(());
        };
        cache_now_notification(pick == Pick::Episodes, result)
            .send_to(user_id)
            .await
    }
}

/// `QueueCachedContentDownloads`: a bulk Cache Now (VODs or episodes) or Cache all episodes
/// (series, or only some seasons') fanned out into downloads, then one summary for the user.
/// It runs on the default queue, not the cache workers tied up by downloads: it only creates
/// rows and queues them.
#[derive(Queueable)]
pub struct QueueCachedContentDownloads {
    /// `vod`, `episodes` or `series`.
    pub kind: String,
    pub ids: Vec<i64>,
    pub user_id: i64,
    /// Only these seasons of each series (`series` only).
    pub seasons: Option<Vec<i64>>,
}

#[job(name = "cache.queue-downloads", tries = 1, timeout = 10.minutes())]
impl QueueCachedContentDownloads {
    async fn handle(self) -> laravel::Result<()> {
        let Some(user_id) = existing_user(Some(self.user_id)).await? else {
            return Ok(());
        };
        let Some(pick) = Pick::parse(&self.kind) else {
            return Ok(());
        };
        let counts = cached_content_dispatch::cache_now(
            pick,
            &self.ids,
            Some(user_id),
            self.seasons.as_deref(),
            &app_time::timezone(None),
        )
        .await?;
        summary_notification(&counts, pick != Pick::Vod).send_to(user_id).await
    }
}

/// `cacheNowNotification()`: a single Cache Now's result.
pub fn cache_now_notification(episode: bool, result: Dispatched) -> Notification {
    let pick = |episode_text: &str, vod_text: &str| lang::get(if episode { episode_text } else { vod_text });
    match result {
        Dispatched::Queued => Notification::success()
            .title(lang::get("Cache download queued"))
            .body(lang::get("Track progress on the Cached Downloads page.")),
        Dispatched::AlreadyCached => Notification::info().title(lang::get("Already cached")).body(pick(
            "This episode already has a completed cached file.",
            "This VOD already has a completed cached file.",
        )),
        Dispatched::AlreadyQueued => Notification::info()
            .title(lang::get("Already queued for caching"))
            .body(pick(
                "A pending or downloading cached file already exists for this episode.",
                "A pending or downloading cached file already exists for this VOD.",
            )),
        Dispatched::Disabled => Notification::warning()
            .title(lang::get("Could not queue cache"))
            .body(lang::get("Caching is disabled in Settings.")),
        Dispatched::Unavailable => Notification::danger()
            .title(lang::get("Could not queue cache"))
            .body(pick(
                "This episode has no cacheable source URL.",
                "This VOD has no cacheable source URL.",
            )),
        Dispatched::SentToArr => Notification::success()
            .title(pick("Sent to Sonarr", "Sent to Radarr"))
            .body(lang::get(
                "Track progress on the Download Queue page. If it can't be found, run Cache Now again to download it from the provider instead.",
            )),
        Dispatched::InArrLibrary => Notification::info()
            .title(pick("Already in Sonarr", "Already in Radarr"))
            .body(lang::get(
                "It's already downloaded there and plays from your media server once the server has synced it.",
            )),
    }
}

/// `summaryNotification()`: a run over many items, episodes (a series' or a selection's) or
/// VODs.
pub fn summary_notification(counts: &Counts, episodes: bool) -> Notification {
    if counts.get(Dispatched::Disabled) > 0 {
        return Notification::warning()
            .title(lang::get("Could not queue cache"))
            .body(lang::get("Caching is disabled in Settings."));
    }
    let sent = counts.get(Dispatched::SentToArr);
    let queued = counts.get(Dispatched::Queued) + sent;
    let skipped = counts.get(Dispatched::AlreadyCached)
        + counts.get(Dispatched::AlreadyQueued)
        + counts.get(Dispatched::InArrLibrary);
    let unavailable = counts.get(Dispatched::Unavailable);
    let notification = if queued > 0 {
        Notification::success()
    } else {
        Notification::info()
    };
    let title = match (episodes, queued) {
        (true, 0) => lang::get("No episodes queued"),
        (true, 1) => lang::get("Queued 1 episode for caching"),
        (true, _) => lang::trans("Queued :count episodes for caching", &[("count", &queued)]),
        (false, 0) => lang::get("No VODs queued"),
        (false, 1) => lang::get("Queued 1 VOD for caching"),
        (false, _) => lang::trans("Queued :count VODs for caching", &[("count", &queued)]),
    };
    let body = if sent > 0 {
        let arr = if episodes { "Sonarr" } else { "Radarr" };
        lang::trans(
            ":sent sent to :arr, :skipped already cached or queued, :unavailable without a cacheable source.",
            &[
                ("sent", &sent),
                ("arr", &arr),
                ("skipped", &skipped),
                ("unavailable", &unavailable),
            ],
        )
    } else {
        lang::trans(
            ":skipped already cached or queued, :unavailable without a cacheable source.",
            &[("skipped", &skipped), ("unavailable", &unavailable)],
        )
    };
    notification.title(title).body(body)
}
