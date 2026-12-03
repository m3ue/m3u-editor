use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist_import::sql;
use crate::playlist_import::xtream::wall_clock;
use crate::stream_probe::{self, LiveOptions, VodOptions};
use crate::{php_queue, php_time};

/// Queued by the editor's sync pipeline for its Live Probe phase, in place of
/// `ProbeChannelStreams` and its chunk jobs. The editor's `StreamProbeProgress` sends the
/// started notification and runs `ProbeChannelStreamsComplete` at the end.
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
        let timezone = php_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let start = wall_clock(laravel::time::Timestamp::now(), &timezone);
        let result = async {
            let pool = sql::pool().await.map_err(|error| error.to_string())?;
            let ids = stream_probe::live_channel_ids(&pool, &self.options)
                .await
                .map_err(|error| error.to_string())?;
            if ids.is_empty() {
                return Ok(None);
            }
            progress(
                playlist_id,
                "live",
                "started",
                json!({"total": ids.len()}),
                &self.context,
            )
            .await
            .map_err(|error| error.to_string())?;
            stream_probe::probe_live_channels(&pool, &self.options, &ids, &timezone)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(Some(ids.len()))
        }
        .await;

        match result {
            Ok(None) => {
                tracing::info!(playlist_id, "no probe-eligible live channels");
                progress(playlist_id, "live", "empty", json!({}), &self.context).await
            }
            Ok(Some(total)) => {
                tracing::info!(playlist_id, total, "probed live channels");
                progress(
                    playlist_id,
                    "live",
                    "completed",
                    json!({"total": total, "start": start}),
                    &self.context,
                )
                .await
            }
            Err(message) => {
                progress(
                    playlist_id,
                    "live",
                    "failed",
                    json!({"message": message}),
                    &self.context,
                )
                .await
            }
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        progress(
            self.options.playlist_id,
            "live",
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

/// Queued by the editor's sync pipeline for its VOD Probe and Series Probe phases, in place of
/// `ProbeStreams` and its chunk jobs; the editor's `ProbeStreamsComplete` finishes the phase.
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
        let timezone = php_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let kind = self.kind();
        let result = async {
            let pool = sql::pool().await.map_err(|error| error.to_string())?;
            let plan = stream_probe::plan_vod(&pool, &self.options, &timezone)
                .await
                .map_err(|error| error.to_string())?;
            if plan.run.total == 0 {
                return Ok(json!({"inferred": plan.run.inferred}));
            }
            progress(
                playlist_id,
                kind,
                "started",
                json!({"total": plan.run.total}),
                &self.context,
            )
            .await
            .map_err(|error| error.to_string())?;
            let run = stream_probe::probe_vod(&pool, &self.options, plan, &timezone)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(json!(run))
        }
        .await;

        match result {
            Ok(run) if run.get("total").is_none() => {
                tracing::info!(playlist_id, kind, "no probe-eligible VOD channels or episodes");
                progress(playlist_id, kind, "empty", run, &self.context).await
            }
            Ok(run) => {
                tracing::info!(playlist_id, kind, "probed VOD channels or episodes");
                progress(playlist_id, kind, "completed", run, &self.context).await
            }
            Err(message) => progress(playlist_id, kind, "failed", json!({"message": message}), &self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        progress(
            self.options.playlist_id,
            self.kind(),
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

impl ProbeVodStreams {
    fn kind(&self) -> &'static str {
        if self.options.is_series_probe { "series" } else { "vod" }
    }
}

async fn progress(playlist_id: i64, kind: &str, stage: &str, result: Value, context: &Value) -> laravel::Result<()> {
    php_queue::push(
        "import",
        "App\\Jobs\\RustWorker\\StreamProbeProgress@handle",
        json!({"playlist_id": playlist_id, "kind": kind, "stage": stage, "result": result, "context": context}),
    )
    .await
}
