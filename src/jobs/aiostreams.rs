use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;

use crate::media::aiostreams::AioStreams;
use crate::media::aiostreams_candidates::{Item, Resolver};
use crate::media::aiostreams_library::Library;
use crate::models::{Channel, Episode, Series};
use crate::notifications::{Notification, existing_user};
use crate::support::lang;
use crate::support::php_cache::CacheLock;
use crate::support::settings::GeneralSettings;
use crate::xtream::features::{Integration, aiostreams_config_enabled};

/// `$uniqueFor`: repeated triggers for one item within two minutes collapse into one resolve.
const RESOLVE_UNIQUE_SECONDS: u64 = 120;

/// AIOStreams sometimes answers a first request with no streams (addon warm-up), so an empty
/// answer is asked again this long after, up to `EMPTY_RESULT_ATTEMPTS` times.
const EMPTY_RESULT_RETRY_SECONDS: i64 = 20;
const EMPTY_RESULT_ATTEMPTS: u32 = 3;

/// The queue resolves go on: their own (the editor's `aiostreams-resolve`), worked by
/// `rust-aiostreams-queue`, unless AIOStreams is turned off and that supervisor isn't running.
fn resolve_queue() -> String {
    if aiostreams_config_enabled() {
        crate::config::aiostreams_queue_name()
    } else {
        crate::config::queue_name()
    }
}

fn channel_lock(channel_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\ResolveAioStreamsChannel:resolve-aio-channel-{channel_id}")
}

fn episode_lock(episode_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{episode_id}")
}

/// What a resolve did, for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    /// Nothing to resolve (gone, not AIOStreams-backed, or AIOStreams turned off).
    Skipped,
    /// No streams yet: asked again shortly.
    Retrying,
    Failed,
    Applied,
}

/// The editor's `ResolveAioStreamsChannel`: an AIOStreams movie's best streams stored as its
/// URL and failover chain. Unique until it starts (the editor's `ShouldBeUniqueUntilProcessing`),
/// so its own empty-result retry can take the lock again.
#[derive(Queueable)]
pub struct ResolveAioStreamsChannel {
    pub channel_id: i64,
    #[serde(default = "first_attempt")]
    pub attempt: u32,
}

/// The editor's `ResolveAioStreamsEpisode`: the episode counterpart.
#[derive(Queueable)]
pub struct ResolveAioStreamsEpisode {
    pub episode_id: i64,
    #[serde(default = "first_attempt")]
    pub attempt: u32,
}

fn first_attempt() -> u32 {
    1
}

#[job(name = "aiostreams.resolve-channel", tries = 1, timeout = 5.minutes())]
impl ResolveAioStreamsChannel {
    async fn handle(self) -> laravel::Result<()> {
        CacheLock::force_release(&channel_lock(self.channel_id)).await;
        self.run().await.map(|_| ())
    }
}

#[job(name = "aiostreams.resolve-episode", tries = 1, timeout = 5.minutes())]
impl ResolveAioStreamsEpisode {
    async fn handle(self) -> laravel::Result<()> {
        CacheLock::force_release(&episode_lock(self.episode_id)).await;
        self.run().await.map(|_| ())
    }
}

impl ResolveAioStreamsChannel {
    /// Queued unless a resolve for the channel is already waiting.
    pub async fn queue(channel_id: i64) -> laravel::Result<()> {
        Self::queue_attempt(channel_id, 1, 0).await
    }

    async fn queue_attempt(channel_id: i64, attempt: u32, delay_seconds: i64) -> laravel::Result<()> {
        if CacheLock::try_acquire(&channel_lock(channel_id), RESOLVE_UNIQUE_SECONDS)
            .await
            .is_some()
        {
            Self { channel_id, attempt }
                .dispatch()
                .on_queue(resolve_queue())
                .delay(delay_seconds.seconds())
                .await?;
        }
        Ok(())
    }

    pub async fn run(&self) -> laravel::Result<Resolved> {
        if !aiostreams_config_enabled() {
            return Ok(Resolved::Skipped);
        }
        let Some(channel) = Channel::query().filter(Channel::id.eq(self.channel_id)).first().await? else {
            return Ok(Resolved::Skipped);
        };
        if !channel.is_custom.unwrap_or(false)
            || !channel.aio_integration_id.is_some_and(|id| id != 0)
            || channel.aio_item_id.as_deref().is_none_or(str::is_empty)
        {
            return Ok(Resolved::Skipped);
        }
        let Some(integration) = find_integration(channel.aio_integration_id).await? else {
            tracing::warn!(channel_id = channel.id, "ResolveAioStreamsChannel: integration missing");
            return Ok(Resolved::Skipped);
        };
        let outcome = resolve(integration, Item::Movie(channel), self.attempt).await?;
        if outcome == Resolved::Retrying {
            Self::queue_attempt(self.channel_id, self.attempt + 1, EMPTY_RESULT_RETRY_SECONDS).await?;
        }
        Ok(outcome)
    }
}

impl ResolveAioStreamsEpisode {
    /// Queued unless a resolve for the episode is already waiting.
    pub async fn queue(episode_id: i64) -> laravel::Result<()> {
        Self::queue_attempt(episode_id, 1, 0).await
    }

    async fn queue_attempt(episode_id: i64, attempt: u32, delay_seconds: i64) -> laravel::Result<()> {
        if CacheLock::try_acquire(&episode_lock(episode_id), RESOLVE_UNIQUE_SECONDS)
            .await
            .is_some()
        {
            Self { episode_id, attempt }
                .dispatch()
                .on_queue(resolve_queue())
                .delay(delay_seconds.seconds())
                .await?;
        }
        Ok(())
    }

    pub async fn run(&self) -> laravel::Result<Resolved> {
        if !aiostreams_config_enabled() {
            return Ok(Resolved::Skipped);
        }
        let Some(episode) = Episode::query()
            .filter(Episode::id.eq(self.episode_id) & Episode::is_aio_failover_clone.eq(false))
            .first()
            .await?
        else {
            return Ok(Resolved::Skipped);
        };
        if !episode.is_custom || episode.aio_item_id.as_deref().is_none_or(str::is_empty) {
            return Ok(Resolved::Skipped);
        }
        let series = match episode.series_id {
            Some(id) => Series::query().filter(Series::id.eq(id)).first().await?,
            None => None,
        };
        let integration = match &series {
            Some(series) => find_integration(series.aio_integration_id).await?,
            None => None,
        };
        let (Some(series), Some(integration)) = (series, integration) else {
            tracing::warn!(episode_id = episode.id, "ResolveAioStreamsEpisode: integration missing");
            return Ok(Resolved::Skipped);
        };
        let outcome = resolve(integration, Item::Episode { episode, series }, self.attempt).await?;
        if outcome == Resolved::Retrying {
            Self::queue_attempt(self.episode_id, self.attempt + 1, EMPTY_RESULT_RETRY_SECONDS).await?;
        }
        Ok(outcome)
    }
}

async fn find_integration(id: Option<i64>) -> laravel::Result<Option<Integration>> {
    match id {
        Some(id) => Integration::query().filter(Integration::id.eq(id)).first().await,
        None => Ok(None),
    }
}

/// `handle()`'s shared body: fetch, select and store, or mark the item failed.
async fn resolve(integration: Integration, item: Item, attempt: u32) -> laravel::Result<Resolved> {
    let resolver = Resolver::new(integration, GeneralSettings::load().await?);
    let streams = resolver.fetch_streams(&item).await.unwrap_or_default();
    if streams.is_empty() {
        if attempt < EMPTY_RESULT_ATTEMPTS {
            return Ok(Resolved::Retrying);
        }
        resolver.mark_failed(&item).await?;
        return Ok(Resolved::Failed);
    }
    let selection = resolver.select(&item, &streams).await?;
    // Only when the item's profile leaves it unresolved rather than fall back; the hourly
    // pending-candidates sweep retries failed items
    if selection.candidates.is_empty() {
        resolver.mark_failed(&item).await?;
        return Ok(Resolved::Failed);
    }
    resolver.apply(&item, &selection).await?;
    Ok(Resolved::Applied)
}

/// `MAX_ATTEMPTS`: at 15 seconds apart, a five minute ceiling on waiting for pending items.
const NOTIFY_MAX_ATTEMPTS: u32 = 20;
const NOTIFY_POLL_SECONDS: i64 = 15;

/// The editor's `NotifyAioStreamsResolutionComplete`: polls a set of AIOStreams items until
/// none is pending (or the attempts run out), then sends one summary notification.
#[derive(Queueable)]
pub struct NotifyAioStreamsResolutionComplete {
    pub channel_ids: Vec<i64>,
    pub episode_ids: Vec<i64>,
    pub user_id: Option<i64>,
    pub context: String,
    #[serde(default = "first_attempt")]
    pub attempt: u32,
}

#[job(name = "aiostreams.notify-resolution", tries = 1)]
impl NotifyAioStreamsResolutionComplete {
    async fn handle(self) -> laravel::Result<()> {
        if let Some(delay) = self.step().await? {
            Self {
                attempt: self.attempt + 1,
                ..self
            }
            .dispatch()
            .delay(delay.seconds())
            .await?;
        }
        Ok(())
    }
}

/// `tally()`: how many of the items there are, by resolution status.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    pub total: i64,
    pub resolved: i64,
    pub failed: i64,
    pub pending: i64,
}

impl Tally {
    fn of(statuses: &[Option<String>]) -> Self {
        let count = |wanted: &[&str]| {
            statuses
                .iter()
                .filter(|status| status.as_deref().is_some_and(|status| wanted.contains(&status)))
                .count() as i64
        };
        Self {
            total: statuses.len() as i64,
            resolved: count(&["resolved", "partial"]),
            failed: count(&["failed"]),
            pending: count(&["pending"]),
        }
    }
}

impl NotifyAioStreamsResolutionComplete {
    /// `handle()`: the seconds until the next poll while items are still pending, else the
    /// summary sent (when there's anything to report and someone to tell).
    pub async fn step(&self) -> laravel::Result<Option<i64>> {
        let Some(user_id) = self.user_id.filter(|id| *id != 0) else {
            return Ok(None);
        };
        if self.channel_ids.is_empty() && self.episode_ids.is_empty() {
            return Ok(None);
        }
        let channels = if self.channel_ids.is_empty() {
            Tally::default()
        } else {
            // A chunk at a time: a Select all can rescan a whole provider's
            let mut statuses: Vec<Option<String>> = Vec::new();
            for chunk in self.channel_ids.chunks(5000) {
                statuses.extend(
                    Channel::query()
                        .filter(Channel::id.is_in(chunk.iter().copied()) & Channel::is_aio_failover_clone.eq(false))
                        .pluck(Channel::aio_resolution_status)
                        .await?,
                );
            }
            Tally::of(&statuses)
        };
        let episodes = if self.episode_ids.is_empty() {
            Tally::default()
        } else {
            let mut statuses: Vec<Option<String>> = Vec::new();
            for chunk in self.episode_ids.chunks(5000) {
                statuses.extend(
                    Episode::query()
                        .filter(Episode::id.is_in(chunk.iter().copied()) & Episode::is_aio_failover_clone.eq(false))
                        .pluck(Episode::aio_resolution_status)
                        .await?,
                );
            }
            Tally::of(&statuses)
        };

        let still_pending = channels.pending + episodes.pending;
        if still_pending > 0 && self.attempt < NOTIFY_MAX_ATTEMPTS {
            return Ok(Some(NOTIFY_POLL_SECONDS));
        }
        let total = channels.total + episodes.total;
        if total == 0 {
            return Ok(None);
        }
        let Some(user_id) = existing_user(Some(user_id)).await? else {
            return Ok(None);
        };

        let resolved = channels.resolved + episodes.resolved;
        let failed = channels.failed + episodes.failed;
        let unit = unit_label(channels.total, episodes.total);
        let mut body = lang::trans(
            ":total :unit fetched | :resolved resolved | :failed failed",
            &[
                ("total", &total),
                ("unit", &unit),
                ("resolved", &resolved),
                ("failed", &failed),
            ],
        );
        // Only past the last poll with items still pending: said, so the counts add up
        if still_pending > 0 {
            body.push_str(" | ");
            body.push_str(&lang::trans(":count still pending", &[("count", &still_pending)]));
        }
        let notification = if failed > 0 && resolved == 0 {
            Notification::warning()
        } else {
            Notification::success()
        };
        notification
            .title(lang::trans(
                "AIOStreams sync complete: :context",
                &[("context", &self.context)],
            ))
            .body(body)
            .send_to(user_id)
            .await?;
        Ok(None)
    }
}

/// `unitLabel()`.
fn unit_label(channel_total: i64, episode_total: i64) -> String {
    let key = if channel_total > 0 && episode_total > 0 {
        "item(s)"
    } else if episode_total > 0 {
        if episode_total == 1 { "episode" } else { "episodes" }
    } else if channel_total == 1 {
        "movie"
    } else {
        "movies"
    };
    lang::get(key)
}

/// The resolve a failover resolver asks for when it runs out of an AIOStreams item's streams
/// (`AioStreamsResolutionNeeded`): `episode`, else a channel.
pub async fn queue_resolution(kind: &str, id: i64) -> laravel::Result<()> {
    match kind {
        "episode" => ResolveAioStreamsEpisode::queue(id).await,
        _ => ResolveAioStreamsChannel::queue(id).await,
    }
}

/// `MAX_ITEMS`: one bulk add can't queue thousands of meta lookups (and resolves).
pub const ADD_MAX_ITEMS: usize = 100;
/// `MAX_SERIES_WITH_LATEST_SEASON`: each such series adds a season of stream lookups that
/// share the integration's rate limit with the meta lookups.
pub const ADD_MAX_SERIES_WITH_LATEST_SEASON: usize = 10;

/// The editor's `AddAioStreamsItemsToLibrary`: the AIOStreams browse page's bulk "Add to
/// Library". Each title's meta is fetched (rate limited) and added as the single-title
/// buttons add it; series get only their series row unless the latest season is asked for.
/// On the main queue: a full selection at the rate limit outlasts the resolve queue's timeout.
#[derive(Queueable)]
pub struct AddAioStreamsItemsToLibrary {
    pub integration_id: i64,
    /// `{type, id}` entries.
    pub items: Vec<serde_json::Value>,
    #[serde(default)]
    pub profile_id: Option<i64>,
    #[serde(default)]
    pub include_latest_season: bool,
}

/// What a bulk add did, for tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BulkAdded {
    pub added: i64,
    pub skipped: i64,
    pub failed: i64,
    pub channel_ids: Vec<i64>,
    pub episode_ids: Vec<i64>,
}

#[job(name = "aiostreams.add-to-library", tries = 1, timeout = 30.minutes())]
impl AddAioStreamsItemsToLibrary {
    async fn handle(self) -> laravel::Result<()> {
        self.run().await.map(|_| ())
    }

    /// With one try, a timeout or crash would otherwise end the add silently part way.
    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        let owner = find_integration(Some(self.integration_id))
            .await?
            .and_then(|integration| integration.user_id);
        let Some(user_id) = existing_user(owner).await? else {
            return Ok(());
        };
        Notification::danger()
            .title(lang::get("AIOStreams bulk add stopped early"))
            .body(lang::get(
                "Some titles may not have been added. Titles already added are kept, so you can select the rest again.",
            ))
            .send_to(user_id)
            .await
    }
}

impl AddAioStreamsItemsToLibrary {
    pub async fn run(&self) -> laravel::Result<Option<BulkAdded>> {
        let Some(integration) = find_integration(Some(self.integration_id))
            .await?
            .filter(|integration| integration.r#type.as_deref() == Some("aiostreams"))
        else {
            return Ok(None);
        };
        let settings = GeneralSettings::load().await?;
        let library = Library::new(integration, settings.clone());
        let service = AioStreams::new(&library.integration, &settings, crate::support::app_time::instant());
        let profile_id = library.owned_profile_id(self.profile_id).await?;

        let mut outcome = BulkAdded::default();
        let mut series_with_seasons = 0;
        for item in self.items.iter().take(ADD_MAX_ITEMS) {
            let kind = item.get("type").and_then(serde_json::Value::as_str);
            let item_id = item.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
            let Some(kind) = kind.filter(|kind| matches!(*kind, "movie" | "series")) else {
                continue;
            };
            if item_id.is_empty() {
                continue;
            }

            let meta = match service.fetch_meta(kind, item_id).await {
                Ok(meta) => meta.and_then(|meta| meta.get("meta").and_then(serde_json::Value::as_object).cloned()),
                Err(error) => {
                    tracing::warn!(item = item_id, "AIOStreams bulk add: meta lookup failed: {error:?}");
                    None
                }
            };
            let Some(meta) = meta else {
                outcome.failed += 1;
                continue;
            };

            if kind == "movie" {
                match library.add_movie(item_id, &meta, profile_id).await? {
                    Some(channel_id) => {
                        outcome.added += 1;
                        outcome.channel_ids.push(channel_id);
                    }
                    None => outcome.skipped += 1,
                }
                continue;
            }

            let found = library.find_or_create_series(item_id, &meta, profile_id).await?;
            let with_season = self.include_latest_season && series_with_seasons < ADD_MAX_SERIES_WITH_LATEST_SEASON;
            if self.include_latest_season {
                series_with_seasons += 1;
            }
            let new_episodes = if with_season {
                let videos = match meta.get("videos") {
                    Some(serde_json::Value::Array(videos)) => videos.clone(),
                    Some(serde_json::Value::Object(videos)) => videos.values().cloned().collect(),
                    _ => Vec::new(),
                };
                library.add_latest_season(&found.series, &videos).await?
            } else {
                Vec::new()
            };
            if found.created || !new_episodes.is_empty() {
                outcome.added += 1;
                library.queue_tmdb_enrichment(None, Some(found.series.id)).await?;
            } else {
                outcome.skipped += 1;
            }
            outcome.episode_ids.extend(
                new_episodes
                    .iter()
                    .filter(|episode| episode.enabled)
                    .map(|episode| episode.id),
            );
        }

        if !outcome.channel_ids.is_empty() || !outcome.episode_ids.is_empty() {
            NotifyAioStreamsResolutionComplete {
                channel_ids: outcome.channel_ids.clone(),
                episode_ids: outcome.episode_ids.clone(),
                user_id: library.integration.user_id,
                context: lang::get("bulk add"),
                attempt: 1,
            }
            .dispatch()
            .delay(NOTIFY_POLL_SECONDS.seconds())
            .await?;
        }
        notify_bulk_add(library.integration.user_id, &outcome).await?;
        Ok(Some(outcome))
    }
}

/// `notify()`: the bulk add's summary for the owner.
async fn notify_bulk_add(owner: Option<i64>, outcome: &BulkAdded) -> laravel::Result<()> {
    let Some(user_id) = existing_user(owner).await? else {
        return Ok(());
    };
    let mut lines = vec![lang::choice(
        ":count title added|:count titles added",
        outcome.added,
        &[],
    )];
    if outcome.skipped > 0 {
        lines.push(lang::trans(":count already in library", &[("count", &outcome.skipped)]));
    }
    if outcome.failed > 0 {
        lines.push(lang::trans(
            ":count could not be loaded from AIOStreams",
            &[("count", &outcome.failed)],
        ));
    }
    let notification = if outcome.added > 0 {
        Notification::success()
    } else {
        Notification::warning()
    };
    notification
        .title(lang::get("AIOStreams bulk add finished"))
        .body(lines.join(" | "))
        .send_to(user_id)
        .await
}
