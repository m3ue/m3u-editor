use laravel::queue::{Queueable, job};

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

/// Run a bounded probe without marking the playlist's sync pipeline complete.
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
        use crate::playlist::{stream_probe, xtream_connection};
        use crate::support::settings::GeneralSettings;

        crate::plugins::native_jobs::check_probe(self.user_id, self.playlist_id, &self.ids).await?;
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
}
