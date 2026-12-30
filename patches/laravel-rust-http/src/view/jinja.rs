mod attributes;
mod dates;
mod routes;

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, Weak};

use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Rest, ValueKind, merge_maps};
use minijinja::{AutoEscape, Environment, ErrorKind, Output, State, UndefinedBehavior, Value};

use super::{DataLayers, Engine, Format, Html, Template, TemplateError, ViewFinder};
use crate::error::Result;
use crate::html::{escape, write_escaped};
use crate::session::Session;

pub(crate) type Configure = Arc<dyn Fn(&mut Environment<'static>) + Send + Sync>;

/// Renders views in Jinja's syntax with `MiniJinja`. It is the default engine, for `.html`
/// files.
///
/// Templates find each other with view names, as in `{% extends "layouts.app" %}`, and have
/// the framework's helpers: the functions `vite(..)`, `vite_react_refresh()`, `url(..)`,
/// `route(..)`, `vendor_asset(..)`, `head()`, `csrf_token()`, `csrf_field()`, `session(name)`,
/// `old(name)`, `error(name)`, `feature(name)`, and `attributes(..)`, the filters `js`, `date`,
/// `for_humans`, and `compact_for_humans`, and the globals `app_name` and `app_url`. Strings escape HTML special
/// characters without escaping slashes, `None` prints nothing, and printing or looping over
/// data a view wasn't given is an error.
///
/// `date` and `for_humans` read a timestamp such as `2026-10-05T14:30:00Z`, a date and time
/// without a zone, a date such as `2026-10-05`, or a Unix timestamp. They read a value without
/// an offset as UTC, or in the timezone given as `date(tz=..)`. `for_humans` describes a date
/// without a time in days, so today's date is `today`. A missing date displays nothing.
/// `compact_for_humans` takes the same values as `for_humans` and abbreviates the unit.
///
/// Add filters and functions of your own with
/// [`ViewConfig::minijinja`](super::ViewConfig::minijinja).
///
/// The engine needs the `minijinja` feature, which is on by default. An application that
/// renders no views of its own may turn off the default features and keep the ones it uses,
/// such as `inertia`.
pub struct MiniJinja {
    environments: RwLock<Vec<Cached>>,
}

type Cached = (Weak<ViewFinder>, String, Format, Arc<Prepared>);

struct Prepared {
    environment: Environment<'static>,
    shared: Value,
}

impl MiniJinja {
    /// Creates the engine with the framework's helpers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            environments: RwLock::default(),
        }
    }

    fn prepared(&self, template: &Template<'_>) -> Arc<Prepared> {
        let prepare = || {
            Arc::new(Prepared {
                environment: self.environment(template),
                shared: Value::from_serialize(template.data_layers().shared),
            })
        };

        if template.debug() {
            return prepare();
        }

        let finder = template.finder();
        let extension = template.extension();
        let find = |environments: &[Cached]| {
            environments
                .iter()
                .find(|(app, kind, format, _)| {
                    std::ptr::eq(app.as_ptr(), Arc::as_ptr(finder)) && kind == extension && *format == template.format()
                })
                .map(|(_, _, _, prepared)| Arc::clone(prepared))
        };

        if let Some(prepared) = find(&self.environments.read().unwrap_or_else(PoisonError::into_inner)) {
            return prepared;
        }

        // Build outside the lock because configuration callbacks may render views again...
        let prepared = prepare();

        let mut environments = self.environments.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(prepared) = find(&environments) {
            return prepared;
        }
        let gone: Vec<Cached> = environments
            .extract_if(.., |(app, _, _, _)| app.strong_count() == 0)
            .collect();
        environments.push((
            Arc::downgrade(finder),
            extension.to_owned(),
            template.format(),
            Arc::clone(&prepared),
        ));
        drop(environments);
        // Drop the environments of finished applications after the lock, since they hold application filters...
        drop(gone);

        prepared
    }

    fn environment(&self, template: &Template<'_>) -> Environment<'static> {
        let mut environment = Environment::new();
        environment.set_debug(template.debug());

        let finder = Arc::downgrade(template.finder());
        let extension = template.extension().to_owned();
        environment.set_loader(move |name| load(&finder, &extension, name));

        let escape = if template.is_plain_text() {
            AutoEscape::None
        } else {
            AutoEscape::Html
        };
        environment.set_auto_escape_callback(move |_| escape);
        environment.set_formatter(format);

        environment.set_undefined_behavior(UndefinedBehavior::SemiStrict);

        environment.add_global("app_name", template.config().app.name.clone());
        environment.add_global("app_url", template.config().app.url.clone());
        environment.add_global("mail_logo", Value::from(template.config().mail.logo.clone()));
        environment.add_global("mail_text", template.format() == Format::TextVersion);

        environment.add_filter("date", dates::date);
        environment.add_filter("for_humans", |value: &Value| dates::for_humans(value, false));
        environment.add_filter("compact_for_humans", |value: &Value| dates::for_humans(value, true));
        environment.add_filter("escape", escape_filter);
        environment.add_filter("e", escape_filter);
        environment.add_filter("js", |value: Value| -> Result<Value, minijinja::Error> {
            super::js(&value)
                .map(|script| Value::from_safe_string(script.into_string()))
                .map_err(|error| helper_error(&error))
        });

        environment.add_function("vite", |entries: Rest<Value>| -> Result<Value, minijinja::Error> {
            Ok(Value::from_safe_string(super::vite(strings(&entries)?).into_string()))
        });
        environment.add_function("vite_react_refresh", || {
            Value::from_safe_string(super::vite_react_refresh().into_string())
        });
        environment.add_function("csp_nonce", || super::csp_nonce().unwrap_or_default());
        environment.add_function("head", |state: &State| {
            if state.lookup("inertia_head").is_some() {
                return Err(minijinja::Error::new(
                    ErrorKind::InvalidOperation,
                    "`head()` can't be used in an Inertia root view, because `{{ inertia_head }}` already renders the head",
                ));
            }

            crate::head::render()
                .map(|head| Value::from_safe_string(head.into_string()))
                .map_err(|error| helper_error(&error))
        });
        environment.add_function("__", translate);
        environment.add_function("trans_choice", translate_choice);
        environment.add_function("mail_locale", || crate::lang::locale().replace('_', "-"));
        environment.add_function("url", |path: &str| crate::url::to(path));
        environment.add_function("route", routes::route);
        environment.add_function("attributes", attributes::attributes);
        environment.add_function("vendor_asset", |namespace: &str, path: &str| {
            crate::url::vendor_asset(namespace, path)
        });
        environment.add_function("csrf_token", |state: &State| {
            needed_session(state, "csrf_token").map(|session| session.token())
        });
        environment.add_function("csrf_field", |state: &State| {
            needed_session(state, "csrf_field")
                .map(|session| Value::from_safe_string(crate::session::token_field(&session.token()).into_string()))
        });
        environment.add_function(
            "session",
            |state: &State, name: &str| -> Result<Value, minijinja::Error> {
                Ok(needed_session(state, "session")?
                    .get::<serde_json::Value>(name)
                    .map_or_else(|| Value::from(()), |value| Value::from_serialize(&value)))
            },
        );

        environment.add_function("error", error);
        environment.add_function("old", |state: &State, name: &str, default: Option<Value>| {
            let value = old_input(state, name)
                .or_else(|| session(state).and_then(|session| session.old::<serde_json::Value>(name)));
            value.map_or_else(
                || default.unwrap_or_else(|| Value::from(())),
                |value| Value::from_serialize(&value),
            )
        });

        for configure in template.minijinja {
            configure(&mut environment);
        }

        environment
    }
}

/// `__("Welcome back, :name!", name=user.name)`: the text in the current language, with its
/// placeholders filled in from the keyword arguments.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
fn translate(text: &str, values: Kwargs) -> Result<String, minijinja::Error> {
    Ok(crate::lang::replace(
        &crate::lang::translate(text),
        &replacements(&values)?,
    ))
}

/// `trans_choice(count, ":count comment", ":count comments")`: the form for `count` in the current
/// language, with its placeholders filled in from the count and the keyword arguments.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
fn translate_choice(count: Value, singular: &str, plural: &str, values: Kwargs) -> Result<String, minijinja::Error> {
    if !count.is_number() {
        return Err(minijinja::Error::new(
            ErrorKind::InvalidOperation,
            format!("`trans_choice` needs a number to count by, not {}", count.kind()),
        ));
    }

    Ok(crate::lang::choose(count, singular, plural, &replacements(&values)?))
}

fn replacements(values: &Kwargs) -> Result<Vec<(&str, String)>, minijinja::Error> {
    values
        .args()
        .map(|name| Ok((name, value_text(&values.get::<Value>(name)?))))
        .collect()
}

impl Default for MiniJinja {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine for MiniJinja {
    fn render(&self, template: &Template<'_>) -> Result<Html> {
        let layers = template.data_layers();
        let prepared = self.prepared(template);

        let markup: std::collections::BTreeMap<&str, Value> = layers
            .markup
            .iter()
            .map(|(name, markup)| (name.as_str(), Value::from_safe_string(markup.as_str().to_owned())))
            .collect();
        let session = template
            .session()
            .map(|session| Value::from_iter([(SESSION, Value::from_object(TemplateSession(session.clone())))]));
        let old = template
            .old_input()
            .map(|input| Value::from_iter([(OLD_INPUT, Value::from_object(TemplateOldInput(input.clone())))]));
        let context = merge_maps([
            session.unwrap_or_default(),
            old.unwrap_or_default(),
            prepared.shared.clone(),
            Value::from_serialize(layers.request),
            Value::from_serialize(layers.view),
            error_context(&layers),
            Value::from(markup),
            Value::from_iter(template.values.iter().cloned()),
        ]);

        let failed = |error: minijinja::Error| template_error(error, template, &prepared.environment);
        let compiled = prepared.environment.get_template(template.name()).map_err(failed)?;
        let markup = match template.block() {
            #[expect(
                deprecated,
                reason = "`eval_to_state` is the only way to render one block with the template's extends and assignments"
            )]
            Some(block) => compiled
                .eval_to_state(&context)
                .and_then(|mut state| state.render_block(block))
                .map_err(failed)?,
            None => compiled.render(&context).map_err(failed)?,
        };
        Ok(Html::raw(markup))
    }
}

impl fmt::Debug for MiniJinja {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MiniJinja").finish_non_exhaustive()
    }
}

/// The context key of the session the template was rendered with, which no template variable can name.
const SESSION: &str = "laravel::session";
/// The context key of old input attached directly to a view, which no template variable can name.
const OLD_INPUT: &str = "laravel::old_input";

#[derive(Debug)]
struct TemplateSession(Session);

impl Object for TemplateSession {}

#[derive(Debug)]
struct TemplateOldInput(serde_json::Map<String, serde_json::Value>);

impl Object for TemplateOldInput {}

/// Validation errors: one form's errors by field path, or every form's errors by form name. A
/// missing field yields an empty list and a missing form an empty bag, so templates can loop over
/// `errors.email` or `form_errors.login.email` without guarding each step, while
/// `{% if errors %}` and `|items` reflect only what failed.
#[derive(Debug)]
enum Errors {
    Fields(serde_json::Map<String, serde_json::Value>),
    Forms(serde_json::Map<String, serde_json::Value>),
}

impl Errors {
    const fn map(&self) -> &serde_json::Map<String, serde_json::Value> {
        match self {
            Self::Fields(map) | Self::Forms(map) => map,
        }
    }
}

impl Object for Errors {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        !self.map().is_empty()
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        Some(self.map().len())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.map().keys().cloned().map(Value::from).collect())
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let value = self.map().get(key.as_str()?);

        Some(match (&**self, value) {
            (Self::Fields(_), Some(messages)) => Value::from_serialize(messages),
            (Self::Fields(_), None) => Value::from(Vec::<Value>::new()),
            (Self::Forms(_), Some(serde_json::Value::Object(bag))) => Value::from_object(Self::Fields(bag.clone())),
            (Self::Forms(_), Some(other)) => Value::from_serialize(other),
            (Self::Forms(_), None) => Value::from_object(Self::Fields(serde_json::Map::new())),
        })
    }
}

/// The `errors` and `form_errors` the template reads, unless the view's data gives either one a
/// value that isn't a map.
fn error_context(layers: &DataLayers<'_>) -> Value {
    let find = |name: &str| match layers
        .view
        .get(name)
        .or_else(|| layers.request.get(name))
        .or_else(|| layers.shared.get(name))
    {
        Some(serde_json::Value::Object(map)) => Some(map.clone()),
        Some(_) => None,
        None => Some(serde_json::Map::new()),
    };

    let errors = find("errors").map(|map| ("errors", Value::from_object(Errors::Fields(map))));
    let forms = find("form_errors").map(|map| ("form_errors", Value::from_object(Errors::Forms(map))));

    Value::from_iter(errors.into_iter().chain(forms))
}

/// The old input attached directly to the view with `View::with_input`.
fn old_input(state: &State<'_, '_>, name: &str) -> Option<serde_json::Value> {
    let lookup = state.lookup(OLD_INPUT)?;
    let input = lookup.downcast_object_ref::<TemplateOldInput>()?;
    crate::http::input::get(&input.0, name).cloned()
}

/// The session that the template was rendered with, never the current request's session. An
/// email rendered during a request has no session.
fn session(state: &State<'_, '_>) -> Option<Session> {
    state
        .lookup(SESSION)?
        .downcast_object_ref::<TemplateSession>()
        .map(|session| session.0.clone())
}

fn needed_session(state: &State<'_, '_>, helper: &str) -> Result<Session, minijinja::Error> {
    session(state).ok_or_else(|| {
        minijinja::Error::new(
            ErrorKind::InvalidOperation,
            format!("`{helper}()` needs a session: use it in routes of the `web` group, which start one"),
        )
    })
}

/// A helper's arguments as one list of strings. Each argument is a string or a list of strings.
fn strings(args: &[Value]) -> Result<Vec<String>, minijinja::Error> {
    let mut strings = Vec::new();
    for arg in args {
        match arg.as_str() {
            Some(string) => strings.push(string.to_owned()),
            None => {
                for string in arg.try_iter()? {
                    strings.push(string.to_string());
                }
            }
        }
    }
    Ok(strings)
}

fn load(finder: &Weak<ViewFinder>, extension: &str, name: &str) -> Result<Option<String>, minijinja::Error> {
    let finder = finder
        .upgrade()
        .ok_or_else(|| minijinja::Error::new(ErrorKind::InvalidOperation, "the application's views are gone"))?;
    let file = finder
        .find_with(name, &[extension])
        .map_err(|error| minijinja::Error::new(ErrorKind::TemplateNotFound, error.to_string()))?;

    file.contents()
        .map(|source| Some(source.into_owned()))
        .map_err(|error| {
            minijinja::Error::new(
                ErrorKind::InvalidOperation,
                format!("the view `{name}` can't be read from {}", file.path.display()),
            )
            .with_source(error)
        })
}

/// `{{ error("email") }}` returns the field's first message from `errors`, or
/// nothing. Fields are named with dots, as in `old(..)`. `error("email", form="login")`
/// reads the `login` form's errors instead.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
fn error(state: &State<'_, '_>, field: &str, options: Kwargs) -> Result<Value, minijinja::Error> {
    let form: Option<&str> = options.get("form")?;
    options.assert_all_used()?;

    let errors = match form {
        None => state.lookup("errors"),
        Some(form) => state
            .lookup("form_errors")
            .and_then(|forms| forms.get_item(&Value::from(form)).ok()),
    };
    Ok(errors
        .and_then(|errors| errors.get_item(&Value::from(field)).ok())
        .filter(|messages| messages.kind() == ValueKind::Seq)
        .and_then(|messages| messages.get_item(&Value::from(0)).ok())
        .filter(|message| !message.is_undefined())
        .unwrap_or_else(|| Value::from(())))
}

fn format(output: &mut Output<'_>, state: &State<'_, '_>, value: &Value) -> Result<(), minijinja::Error> {
    if value.is_none() {
        return Ok(());
    }
    if let Some(attributes) = value.downcast_object_ref::<attributes::TemplateAttributes>() {
        // Attribute values already carry their individual escaping policies...
        return Ok(output.write_str(&attributes.markup())?);
    }
    if value.kind() == ValueKind::Bool {
        return Ok(output.write_str(if value.is_true() { "true" } else { "false" })?);
    }
    if state.auto_escape() != AutoEscape::Html || value.is_safe() {
        return minijinja::escape_formatter(output, state, value);
    }
    match value.as_str() {
        Some(text) => Ok(write_escaped(text, output)?),
        None => minijinja::escape_formatter(output, state, value),
    }
}

fn escape_filter(value: &Value) -> Result<Value, minijinja::Error> {
    if value.is_safe() {
        return Ok(value.clone());
    }
    if let Some(attributes) = value.downcast_object_ref::<attributes::TemplateAttributes>() {
        return Ok(Value::from_safe_string(attributes.markup()));
    }
    if value.is_undefined() {
        return Err(minijinja::Error::from(ErrorKind::UndefinedError));
    }
    Ok(Value::from_safe_string(escape(&value_text(value))))
}

fn value_text(value: &Value) -> String {
    if value.is_none() {
        String::new()
    } else {
        value.to_string()
    }
}

fn template_error(error: minijinja::Error, template: &Template<'_>, environment: &Environment<'_>) -> crate::Error {
    let message = match hidden_helpers(&error, template, environment).as_slice() {
        [] => match error.detail() {
            Some(detail) => format!("{}: {detail}", error.kind()),
            None => error.kind().to_string(),
        },
        [name] => format!("`{name}` is view data here, which hides the `{name}()` helper: rename the data"),
        names => {
            let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
            format!(
                "{} are view data here, which hide the helpers with those names: rename the data",
                names.join(", ")
            )
        }
    };

    let (path, contents) = match error
        .name()
        .filter(|name| *name != template.name())
        .and_then(|name| template.finder().find_with(name, &[template.extension()]).ok())
    {
        Some(file) => {
            let contents = file.contents().ok();
            (file.path, contents)
        }
        None => (template.path().to_owned(), template.source().ok()),
    };

    let mut located = TemplateError::new(message, path);
    if let Some(line) = error.line() {
        located = located.line(line);
    }
    if let Some(contents) = contents {
        located = located.contents(contents);
    }
    // The MiniJinja error repeats the message, so keep it only when it carries a cause...
    if std::error::Error::source(&error).is_some() {
        located = located.caused_by(error);
    }
    located.into()
}

fn hidden_helpers<'e>(
    error: &minijinja::Error,
    template: &Template<'_>,
    environment: &'e Environment<'_>,
) -> Vec<&'e str> {
    let not_callable = error.kind() == ErrorKind::InvalidOperation
        && error.detail().is_some_and(|detail| detail.ends_with("is not callable"));
    if !not_callable {
        return Vec::new();
    }

    let layers = template.data_layers();
    let mut hidden: Vec<&str> = environment
        .globals()
        .filter(|(_, value)| value.kind() == ValueKind::Plain)
        .map(|(name, _)| name)
        .filter(|name| {
            [layers.shared, layers.request, layers.view]
                .iter()
                .any(|layer| layer.contains_key(*name))
                || layers.markup.iter().any(|(markup, _)| markup == name)
                || template.values.iter().any(|(value, _)| value == name)
        })
        .collect();
    hidden.sort_unstable();
    hidden
}

fn helper_error(error: &crate::Error) -> minijinja::Error {
    minijinja::Error::new(ErrorKind::InvalidOperation, error.to_string())
}
