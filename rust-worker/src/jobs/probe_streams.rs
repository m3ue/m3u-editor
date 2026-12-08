use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::playlist::import::xtream::wall_clock;
use crate::playlist::probe_finish::{self, Context, Kind};
use crate::playlist::stream_probe::{self, LiveOptions, VodOptions};
use crate::support::app_time;

/// Queued by the editor's sync pipeline for its Live Probe phase, in place of
/// `ProbeChannelStreams` and its chunk jobs, with its notifications and
/// `ProbeChannelStreamsComplete` (`probe_finish`).
#[derive(Queueable)]
pub struct ProbeLiveStreams {
    pub options: LiveOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.probe-live-streams", tries = 1, timeout = 60.minutes())]
impl ProbeLiveStreams {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let context = Context::from_value(&self.context);
        let start = wall_clock(app_time::instant(), &timezone);
        let result = async {
            let ids = stream_probe::live_channel_ids(&self.options)
                .await
                .map_err(|error| error.to_string())?;
            if ids.is_empty() {
                return Ok(None);
            }
            probe_finish::started(Kind::Live, playlist_id, ids.len())
                .await
                .map_err(|error| error.to_string())?;
            stream_probe::probe_live_channels(&self.options, &ids, &timezone)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(Some(ids.len()))
        }
        .await;

        match result {
            Ok(None) => {
                tracing::info!(playlist_id, "no probe-eligible live channels");
                probe_finish::finish(Kind::Live, playlist_id, None, &context).await
            }
            Ok(Some(total)) => {
                tracing::info!(playlist_id, total, "probed live channels");
                probe_finish::live_completed(playlist_id, total, &start, &context).await
            }
            Err(message) => probe_finish::finish(Kind::Live, playlist_id, Some(&message), &context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let context = Context::from_value(&self.context);
        probe_finish::finish(Kind::Live, self.options.playlist_id, Some(&error.to_string()), &context).await
    }
}

/// Queued by the editor's sync pipeline for its VOD Probe and Series Probe phases, in place of
/// `ProbeStreams` and its chunk jobs, with its notifications and `ProbeStreamsComplete`
/// (`probe_finish`).
#[derive(Queueable)]
pub struct ProbeVodStreams {
    pub options: VodOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.probe-vod-streams", tries = 1, timeout = 60.minutes())]
impl ProbeVodStreams {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let kind = self.kind();
        let context = Context::from_value(&self.context);
        let result = async {
            let plan = stream_probe::plan_vod(&self.options, &timezone)
                .await
                .map_err(|error| error.to_string())?;
            if plan.run.total == 0 {
                return Ok(None);
            }
            probe_finish::started(kind, playlist_id, plan.run.total)
                .await
                .map_err(|error| error.to_string())?;
            let run = stream_probe::probe_vod(&self.options, plan, &timezone)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(Some(run))
        }
        .await;

        match result {
            Ok(None) => {
                tracing::info!(playlist_id, ?kind, "no probe-eligible VOD channels or episodes");
                probe_finish::finish(kind, playlist_id, None, &context).await
            }
            Ok(Some(run)) => {
                tracing::info!(playlist_id, ?kind, "probed VOD channels or episodes");
                probe_finish::vod_completed(
                    kind,
                    playlist_id,
                    run.total,
                    &run.start,
                    run.breaker.as_ref(),
                    self.options.failure_threshold,
                    &context,
                )
                .await
            }
            Err(message) => probe_finish::finish(kind, playlist_id, Some(&message), &context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let context = Context::from_value(&self.context);
        probe_finish::finish(
            self.kind(),
            self.options.playlist_id,
            Some(&error.to_string()),
            &context,
        )
        .await
    }
}

impl ProbeVodStreams {
    fn kind(&self) -> Kind {
        if self.options.is_series_probe {
            Kind::Series
        } else {
            Kind::Vod
        }
    }
}
