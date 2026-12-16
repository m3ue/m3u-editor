//! `m3u-proxy:register-webhook`: the editor's webhook registered with m3u-proxy, which the
//! container runs once at startup (`--force`) and the schedule every five minutes.

use laravel::console::{Console, command};

use crate::support::settings::GeneralSettings;

/// Register the editor's webhook with m3u-proxy, for its client and stream events.
#[command("m3u-proxy:register-webhook")]
pub async fn register_webhook(
    /// Remove and register the webhook again, even if the proxy already lists it.
    #[arg(long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    if !crate::xtream::features::proxy_integration_enabled() {
        console.info(
            "Proxy integration is disabled (M3U_PROXY_INTEGRATION_ENABLED=false). Skipping webhook registration.",
        );
        return Ok(());
    }
    let settings = GeneralSettings::load().await?;
    let Some(url) = crate::proxy::streams::webhook_url(&settings) else {
        console.info("Proxy resolver URL is not configured. Skipping webhook registration.");
        return Ok(());
    };
    match crate::proxy::client::register_webhook(&url, force).await {
        Ok(true) => console.success("Webhook registered."),
        Ok(false) => console.success("Webhook already registered."),
        Err(error) => {
            console.error(format!("Failed to register the webhook: {error}"));
            return Err(error);
        }
    }
    Ok(())
}
