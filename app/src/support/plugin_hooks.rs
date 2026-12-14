//! The editor's plugin hooks (`PluginHookDispatcher::dispatch()`), fired from the worker's jobs:
//! each enabled plugin that subscribes to the hook gets a queued run
//! (`crate::plugins::dispatch_hook`). Any hook name a plugin can declare goes through it.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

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

/// `PluginHookDispatcher::dispatch($hook, $payload, $options)`, for `user_id` (the owner the
/// hook fires for). A failure is logged, not returned: a missed hook shouldn't fail the sync
/// that fired it.
pub async fn dispatch(hook: &str, user_id: i64, payload: Value, options: Value) -> laravel::Result<()> {
    let recording = FAKE.lock().expect("plugin hooks fake lock").clone();
    if let Some(recorded) = recording {
        recorded
            .lock()
            .expect("plugin hooks fake lock")
            .push(json!({"hook": hook, "payload": payload, "options": options}));
        return Ok(());
    }
    if let Err(error) = crate::plugins::dispatch_hook(hook, user_id, payload, &options).await {
        tracing::warn!(hook, user_id, %error, "plugin hook not dispatched");
    }
    Ok(())
}
