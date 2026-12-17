//! `m3u-proxy:register-webhook`: the editor's webhook registered with m3u-proxy, which the
//! container runs once at startup (`--force`) and the schedule every five minutes, and
//! `m3u-proxy:status`, a check of the proxy from the command line.

use laravel::console::{Console, command};

use crate::support::json as php;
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

/// `m3u-proxy:status`: the proxy's mode and URL, the embedded proxy's supervisor status, and its
/// `/health`.
#[command("m3u-proxy:status")]
pub async fn status(console: &mut Console) -> laravel::Result<()> {
    let config = crate::config::editor();
    let external = config.external_proxy_enabled();
    let url = crate::proxy::client::api_base_url().unwrap_or_default();
    console.info("Checking m3u-proxy status...");
    console.new_line();
    console.table(
        ["Setting", "Value"],
        [
            [
                "Proxy Mode",
                if external {
                    "External Service"
                } else {
                    "Embedded (in container)"
                },
            ],
            ["M3U_PROXY_ENABLED", if external { "false/unset" } else { "true" }],
            ["Proxy URL", url.as_str()],
        ],
    );
    if !external {
        console.new_line();
        console.info("Supervisor Status:");
        let output = crate::support::system_health::command_output("supervisorctl", &["status", "m3u-proxy"])
            .await
            .unwrap_or_else(|| "supervisorctl isn't available here.".into());
        console.line(output.trim_end());
    }
    console.new_line();
    console.info("Health Check:");
    let Some(health) = crate::proxy::client::health().await else {
        console.error("Failed to reach the m3u-proxy API's /health.");
        console.new_line();
        console.info(if external {
            "Check that the external m3u-proxy service is running."
        } else {
            "Check the m3u-proxy process: supervisorctl restart m3u-proxy"
        });
        return Err(laravel::Error::msg("m3u-proxy isn't responding."));
    };
    let text = |value: Option<&serde_json::Value>, default: &str| {
        value
            .filter(|value| !value.is_null())
            .map_or(default.to_owned(), php::to_string)
    };
    console.info("API is responding");
    console.table(
        ["Property", "Value"],
        [
            ["Status".to_owned(), text(health.get("status"), "unknown")],
            ["Version".to_owned(), text(health.get("version"), "unknown")],
            [
                "Active Streams".to_owned(),
                text(health.pointer("/stats/active_streams"), "0"),
            ],
            [
                "Total Clients".to_owned(),
                text(health.pointer("/stats/total_clients"), "0"),
            ],
        ],
    );
    Ok(())
}
