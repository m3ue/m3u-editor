use std::convert::Infallible;
use std::sync::LazyLock;
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;

use crate::context::{Context, Internals};

pub const PATH: &str = "/_laravel/reload";

static BOOT: LazyLock<String> = LazyLock::new(|| {
    let mut bytes = [0_u8; 8];

    if getrandom::fill(&mut bytes).is_err() {
        bytes = u64::from(std::process::id()).to_be_bytes();
    }

    hex::encode(bytes)
});

pub fn stream(context: &Context) -> Response {
    let boot = Event::default().event("boot").data(BOOT.as_str());
    let events = futures_util::stream::once(async { Ok::<_, Infallible>(boot) })
        .chain(futures_util::stream::pending())
        .take_until(context.shutdown());

    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

/// The script for the page's side of reloading, sent with Vite's tags while Vite's dev server
/// runs. When the stream answers with another process's ID, the script dispatches a cancelable
/// `laravel:restarted` event on the document, then reloads the page unless a listener prevented
/// it. The script closes the stream while the page is in the browser's back/forward cache, where it
/// would hold one of the few connections the browser allows per host.
pub(super) fn script(nonce: Option<&str>) -> String {
    let nonce = nonce.map_or_else(String::new, |value| {
        format!(r#" nonce="{}""#, crate::html::escape(value))
    });

    format!(
        r#"<script type="module"{nonce}>
if (!window.__laravelReload) {{
    window.__laravelReload = true;
    let boot = "{boot}";
    let source;
    let retry;
    const connect = () => {{
        source = new EventSource("{PATH}");
        source.addEventListener("boot", (event) => {{
            if (event.data === boot) return;
            boot = event.data;
            if (document.dispatchEvent(new Event("laravel:restarted", {{ cancelable: true }}))) location.reload();
        }});
        source.onerror = () => {{
            source.close();
            retry = setTimeout(connect, 500);
        }};
    }};
    addEventListener("pagehide", () => {{
        clearTimeout(retry);
        source.close();
    }});
    addEventListener("pageshow", (event) => {{
        if (event.persisted) connect();
    }});
    connect();
}}
</script>"#,
        boot = BOOT.as_str(),
    )
}
