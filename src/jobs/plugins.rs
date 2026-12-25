use laravel::queue::{Queueable, job};
use serde_json::json;

use crate::models::Channel;
use crate::playlist::{stream_probe, xtream_connection};
use crate::plugins::native_jobs;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, plugin_hooks};

/// `ExecutePluginInvocation`: runs one queued plugin action or hook (`extension_plugin_runs`),
/// once the plugin is still enabled, trusted and unchanged.
#[derive(Queueable)]
pub struct ExecutePluginInvocation {
    pub run_id: i64,
}

#[job(name = "plugins.execute-invocation", tries = 1, timeout = 35.minutes())]
impl ExecutePluginInvocation {
    async fn handle(self) -> laravel::Result<()> {
        crate::plugins::manager::execute(self.run_id).await
    }
}

/// Probes a few live channels a plugin picked, without marking the playlist's sync pipeline
/// complete, then fires `channels.probed` with what answered.
#[derive(Queueable)]
pub struct ProbePluginChannels {
    pub playlist_id: i64,
    pub user_id: i64,
    pub ids: Vec<i64>,
}

#[job(name = "plugins.probe-channels", tries = 1, timeout = 10.minutes(), unique_for = 10.minutes())]
impl ProbePluginChannels {
    fn unique_id(&self) -> i64 {
        self.playlist_id
    }

    async fn handle(self) -> laravel::Result<()> {
        let timezone = GeneralSettings::load().await?.timezone();
        let start = app_time::to_second(app_time::now(&timezone));
        self.probe().await?;
        // Only a probe that read the stream is saved, so the others failed
        let probed: Vec<i64> = Channel::query()
            .filter(Channel::id.is_in(self.ids.iter().copied()) & Channel::stream_stats_probed_at.ge(start))
            .order_by(Channel::id.asc())
            .pluck(Channel::id)
            .await?;
        self.finished(probed, None).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        self.finished(Vec::new(), Some(error.to_string())).await
    }
}

impl ProbePluginChannels {
    async fn probe(&self) -> laravel::Result<()> {
        // A sync or an edit may have come first
        native_jobs::check_probe(self.user_id, self.playlist_id, &self.ids).await?;
        if native_jobs::busy_playlist(self.user_id, self.playlist_id).await? {
            return Err(laravel::Error::msg(
                "The playlist started syncing or scrubbing before the probe.",
            ));
        }
        let settings = GeneralSettings::load().await?;
        let options = stream_probe::LiveOptions {
            playlist_id: self.playlist_id,
            channel_ids: Some(self.ids.clone()),
            only_unprobed: false,
            include_disabled: true,
            probe_timeout: 15,
            use_batching: false,
            batch_concurrency: 1,
            throttle: xtream_connection::provider_throttle(&settings),
        };
        stream_probe::probe_live_channels(&options, &self.ids, &settings.timezone()).await
    }

    async fn finished(&self, probed: Vec<i64>, error: Option<String>) -> laravel::Result<()> {
        let failed: Vec<i64> = self.ids.iter().copied().filter(|id| !probed.contains(id)).collect();
        plugin_hooks::dispatch(
            "channels.probed",
            self.user_id,
            json!({
                "playlist_id": self.playlist_id,
                "user_id": self.user_id,
                "probed_ids": probed,
                "failed_ids": failed,
                "error": error,
            }),
            json!({"dry_run": false}),
        )
        .await
    }
}
