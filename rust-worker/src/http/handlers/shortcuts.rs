//! The editor's small routes in `routes/web.php`: the device pairing vanity URL, Horizon's old
//! path, and the webhook test endpoint.

use laravel::prelude::*;
use serde_json::{Value, json};

use crate::http::response::{php_json, redirect};

pub(super) fn routes(router: &mut Router) {
    router.get("/pdt", pairing);
    router.get("/horizon", horizon);
    router.get("/horizon/{*path}", |request: Request| horizon(request));
    router.get("/webhook/test", webhook_test);
    router.post("/webhook/test", webhook_test);
}

/// `/pdt`: Device Pairing, short enough to type from a phone while looking at a TV, with the
/// `?code=` from a QR link passed on (`route()` encodes it as `rawurlencode()` does).
async fn pairing(request: Request) -> Response {
    let input = super::xtream::input(&request);
    let mut url = format!("{}/devices/pairing", crate::http::root_url(&request));
    if let Some(code) = input
        .get("code")
        .map(crate::support::json::to_string)
        .filter(|code| !code.is_empty() && code != "0")
    {
        url.push_str(&format!("?code={}", crate::support::url::rawurlencode(&code)));
    }
    redirect(&url, None)
}

/// Horizon's dashboard is the Job Monitor.
async fn horizon(request: Request) -> Response {
    redirect(
        &format!("{}/queue-monitor/queue-monitors", crate::http::root_url(&request)),
        None,
    )
}

/// `WebhookTestController`: what was sent, echoed back.
async fn webhook_test(request: Request) -> Response {
    let input = super::xtream::input(&request);
    // PHP's sequential arrays (`b[]=2`) are lists
    let data = if input.all().is_empty() {
        json!([])
    } else {
        crate::http::input::listify(Value::Object(input.all().clone()))
    };
    php_json(
        200,
        &json!({
            "message": "Webhook received",
            "method": request.method().as_str(),
            "data": data,
        }),
    )
}
