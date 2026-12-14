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
