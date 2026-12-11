//! The editor's plugin hooks (`PluginHookDispatcher::dispatch()`), fired from the worker.
//!
//! Plugins run in the PHP editor, so a hook is a signed POST to its internal
//! `/internal/hooks/plugins` route (`App\Http\Controllers\Internal\PluginHookController`),
//! which queues each enabled plugin's invocation. Any hook name a plugin can declare goes
//! through it, so a new hook needs no new route.

use std::sync::{Arc, Mutex};

use hmac::Mac;
use laravel::http::client;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

/// The route the editor answers hooks on.
pub const PATH: &str = "/internal/hooks/plugins";

/// The hooks a [`fake`] records instead of sending them: `{hook, payload, options}`.
type Recorded = Arc<Mutex<Vec<Value>>>;

static FAKE: Mutex<Option<Recorded>> = Mutex::new(None);

/// Records the hooks fired from here on instead of sending them (the parity consoles, which
/// must not reach the editor). Dropping it stops recording.
pub struct Fake(Recorded);

pub fn fake() -> Fake {
    let recorded = Recorded::default();
    *FAKE.lock().expect("plugin hooks fake lock") = Some(recorded.clone());
    Fake(recorded)
}

impl Fake {
    /// The hooks so far, emptying the record.
    pub fn take(&self) -> Vec<Value> {
        self.0.lock().expect("plugin hooks fake lock").drain(..).collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        *FAKE.lock().expect("plugin hooks fake lock") = None;
    }
}

/// `PluginHookDispatcher::dispatch($hook, $payload, $options)`, signed as `user_id` (the
/// owner the hook fires for). The editor being unreachable is logged, not an error: a missed
/// hook shouldn't fail the sync that fired it.
pub async fn dispatch(hook: &str, user_id: i64, payload: Value, options: Value) -> laravel::Result<()> {
    let body = json!({"hook": hook, "payload": payload, "options": options});
    let recording = FAKE.lock().expect("plugin hooks fake lock").clone();
    if let Some(recorded) = recording {
        recorded.lock().expect("plugin hooks fake lock").push(body);
        return Ok(());
    }

    let body = body.to_string();
    let timestamp = Timestamp::now().as_second().to_string();
    let signature = hex::encode(
        crate::http::handlers::panel::signing_mac(&timestamp, user_id, "POST", PATH, body.as_bytes())
            .finalize()
            .into_bytes(),
    );
    let url = format!("{}{PATH}", crate::config::editor().editor_http_base());
    let sent = client::post(url)
        .header("x-panel-user", user_id.to_string())
        .header("x-panel-timestamp", timestamp)
        .header("x-panel-signature", signature)
        .accept_json()
        .timeout(60.seconds())
        .body(body, "application/json")
        .await;
    if let Err(error) = sent {
        tracing::warn!(hook, user_id, %error, "plugin hook not delivered to the editor");
    }
    Ok(())
}
