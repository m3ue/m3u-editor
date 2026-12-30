//! The editor's plugin hooks (`PluginHookDispatcher::dispatch()`), fired from the worker's jobs:
//! each enabled plugin that subscribes to the hook gets a queued run
//! (`crate::plugins::dispatch_hook`). Any hook name a plugin can declare goes through it.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// The hooks a [`fake`] records instead of sending them: `{hook, payload, options}`.
type Recorded = Arc<Mutex<Vec<Value>>>;

/// The application's hook dispatcher (`src/app.rs` registers one per application), which holds
/// the [`fake`] recording, if any, so each test application records its own hooks.
#[derive(Default)]
pub struct PluginHooks {
    fake: Mutex<Option<Recorded>>,
}

impl PluginHooks {
    fn recording(&self) -> Option<Recorded> {
        self.fake.lock().expect("plugin hooks fake lock").clone()
    }
}

/// Records the hooks fired from here on instead of sending them (tests, and the console
/// commands that run a step on its own). Dropping it stops recording.
pub struct Fake {
    hooks: Arc<PluginHooks>,
    recorded: Recorded,
}

pub async fn fake() -> laravel::Result<Fake> {
    let hooks: Arc<PluginHooks> = laravel::resolve::<PluginHooks>().await?.into();
    let recorded = Recorded::default();
    *hooks.fake.lock().expect("plugin hooks fake lock") = Some(recorded.clone());
    Ok(Fake { hooks, recorded })
}

impl Fake {
    /// The hooks so far, emptying the record.
    pub fn take(&self) -> Vec<Value> {
        self.recorded
            .lock()
            .expect("plugin hooks fake lock")
            .drain(..)
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        *self.hooks.fake.lock().expect("plugin hooks fake lock") = None;
    }
}

/// `PluginHookDispatcher::dispatch($hook, $payload, $options)`, for `user_id` (the owner the
/// hook fires for). A failure is logged, not returned: a missed hook shouldn't fail the sync
/// that fired it.
pub async fn dispatch(hook: &str, user_id: i64, payload: Value, options: Value) -> laravel::Result<()> {
    if let Some(recorded) = laravel::resolve::<PluginHooks>().await?.recording() {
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
