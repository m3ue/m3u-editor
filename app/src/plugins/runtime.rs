//! Runs a plugin's JavaScript in QuickJS (`rquickjs`), in place of instantiating its PHP class.
//!
//! Each run gets a fresh engine with a memory cap and a deadline, and nothing but what the
//! prelude builds over one host function: the plugin can't read files, open sockets or reach the
//! database except through [`Host`], which checks its permissions. The engine is synchronous, so
//! a run happens on a blocking thread and each host call waits for its async work there.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::{CatchResultExt, CaughtError, Context, Function, Module, Promise, Runtime, Value as JsValue};
use serde_json::{Value, json};

use super::host::Host;

/// The engine's memory cap.
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

/// The JavaScript every plugin runs with: `ctx`, `console`, and turning what the plugin returns
/// into a result.
const PRELUDE: &str = include_str!("prelude.js");

/// What a plugin's run came to (`PluginActionResult`).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub success: bool,
    pub summary: String,
    pub data: Value,
    /// `cancelled` when the plugin stopped because it was asked to.
    pub status: String,
}

impl Outcome {
    pub fn failure(summary: impl Into<String>) -> Self {
        Self {
            success: false,
            summary: summary.into(),
            data: json!({}),
            status: "failed".to_owned(),
        }
    }
}

/// What the plugin is asked to do.
pub struct Invocation {
    /// `runAction` or `runHook`.
    pub function: &'static str,
    /// The action's or hook's name.
    pub name: String,
    pub payload: Value,
    /// What `ctx` carries: the plugin, settings, dry run, trigger, hook and user.
    pub info: Value,
}

/// Runs `source` (the entrypoint, an ES module exporting `runAction` and `runHook`) on the
/// calling thread, which must be a blocking one inside the application's context.
pub fn run(source: &str, invocation: Invocation, host: Arc<Host>, timeout: Duration) -> Outcome {
    match execute(source, invocation, host, timeout) {
        Ok(outcome) => outcome,
        // `ctx.heartbeat()` throws the prelude's `PluginCancelled` once a cancel was asked for
        Err(message) if message.starts_with(CANCELLED) => Outcome {
            status: "cancelled".to_owned(),
            ..Outcome::failure(CANCELLED)
        },
        Err(message) => Outcome::failure(message),
    }
}

/// `PluginCancelled`'s message, in the prelude.
const CANCELLED: &str = "The run was cancelled.";

fn caught(error: CaughtError<'_>) -> String {
    match error {
        CaughtError::Exception(exception) => {
            let message = exception.message().unwrap_or_else(|| "Unknown error".to_owned());
            match exception.stack().filter(|stack| !stack.trim().is_empty()) {
                Some(stack) => format!("{message}\n{}", stack.trim_end()),
                None => message,
            }
        }
        CaughtError::Value(value) => format!("Plugin threw {}", describe(&value)),
        CaughtError::Error(error) => error.to_string(),
    }
}

fn describe(value: &JsValue<'_>) -> String {
    value
        .as_string()
        .and_then(|text| text.to_string().ok())
        .unwrap_or_else(|| format!("a {}", value.type_name()))
}

fn execute(source: &str, invocation: Invocation, host: Arc<Host>, timeout: Duration) -> Result<Outcome, String> {
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(1024 * 1024);
    let deadline = Instant::now() + timeout;
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));
    let context = Context::full(&runtime).map_err(|error| error.to_string())?;
    let handle = tokio::runtime::Handle::current();

    let outcome = context.with(|ctx| -> Result<Outcome, String> {
        let bridge = Function::new(ctx.clone(), move |op: String, args: String| -> String {
            let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
            let answer = handle.block_on(host.call(&op, args));
            match answer {
                Ok(value) => json!({"ok": value}).to_string(),
                Err(error) => json!({"error": error}).to_string(),
            }
        })
        .map_err(|error| error.to_string())?;
        ctx.globals().set("__host", bridge).map_err(|error| error.to_string())?;
        ctx.eval::<(), _>(PRELUDE).catch(&ctx).map_err(caught)?;

        let declared = Module::declare(ctx.clone(), "plugin.js", source)
            .catch(&ctx)
            .map_err(|error| format!("The plugin's script didn't compile: {}", caught(error)))?;
        let (module, loaded) = declared.eval().catch(&ctx).map_err(caught)?;
        loaded.finish::<()>().catch(&ctx).map_err(caught)?;
        let namespace = module.namespace().map_err(|error| error.to_string())?;
        let entry: Option<Function> = namespace
            .get::<_, Option<Function>>(invocation.function)
            .ok()
            .flatten()
            .or_else(|| {
                namespace
                    .get::<_, Option<rquickjs::Object>>("default")
                    .ok()
                    .flatten()
                    .and_then(|default| default.get::<_, Option<Function>>(invocation.function).ok().flatten())
            });
        let Some(entry) = entry else {
            return Err(format!(
                "The plugin doesn't export a {}() function.",
                invocation.function
            ));
        };

        let make: Function = ctx.globals().get("__makeContext").map_err(|error| error.to_string())?;
        let info = ctx
            .json_parse(invocation.info.to_string())
            .map_err(|error| error.to_string())?;
        let plugin_ctx: JsValue = make.call((info,)).catch(&ctx).map_err(caught)?;
        let payload = ctx
            .json_parse(invocation.payload.to_string())
            .map_err(|error| error.to_string())?;
        let returned: JsValue = entry
            .call((invocation.name.as_str(), payload, plugin_ctx))
            .catch(&ctx)
            .map_err(caught)?;
        let settled: JsValue = match returned.clone().into_promise() {
            Some(promise) => settle(&promise).catch(&ctx).map_err(caught)?,
            None => returned,
        };
        let normalize: Function = ctx
            .globals()
            .get("__normalizeResult")
            .map_err(|error| error.to_string())?;
        let encoded: String = normalize.call((settled,)).catch(&ctx).map_err(caught)?;
        let result: Value = serde_json::from_str(&encoded).map_err(|error| error.to_string())?;
        Ok(Outcome {
            success: result.get("success").and_then(Value::as_bool).unwrap_or(false),
            summary: result
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            data: result.get("data").cloned().unwrap_or(json!({})),
            status: result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("completed")
                .to_owned(),
        })
    });
    match outcome {
        Err(message) if Instant::now() > deadline => Err(format!(
            "The plugin ran past its time limit and was stopped. ({message})"
        )),
        other => other,
    }
}

/// The plugin's promise, once its jobs have run (the host's calls are synchronous, so nothing
/// is left waiting outside the engine).
fn settle<'js>(promise: &Promise<'js>) -> rquickjs::Result<JsValue<'js>> {
    promise.finish::<JsValue>()
}
