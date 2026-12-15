//! The items behind `laravel::session`. The `laravel-rust` package re-exports them and documents the
//! module.

mod drivers;
mod forgery;
mod middleware;
mod redirect;
#[cfg(feature = "redis")]
mod redis;
mod request;
mod store;

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::FromRequestParts;
use cookie::{Cookie, CookieBuilder};
use http::request::Parts;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use self::drivers::{Drivers, DriversInternals};
pub use self::forgery::{PreventRequestForgery, TokenMismatch};
pub use self::middleware::StartSession;
use self::store::FileStore;
pub use self::store::{Identity, MemoryStore, SessionStore, Write};
use crate::config::Config;
use crate::context::{Context, Internals};
use crate::error::{Error, Result};
pub use crate::http::flash::Flash;
use crate::str::try_random;

#[derive(Debug, Clone)]
pub struct SessionSeed(pub Map<String, Value>);

const ID_LENGTH: usize = 40;

/// The current request's session. Clones share the same session.
///
/// The session keeps changes in memory, and [`StartSession`] saves them when the response is
/// sent.
///
/// As a handler or middleware argument, `Session` is the request's session. On a route without a
/// session, such as a route outside the `web` group, the request fails with a `500`.
#[derive(Clone)]
pub struct Session {
    store: Arc<Mutex<Store>>,
}

/// The session of the request a context belongs to, once the session middleware has started it.
#[derive(Default)]
struct Current(Mutex<Option<Session>>);

/// What Laravel's own crates read from and trigger on a [`Session`].
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait SessionInternals: Sized {
    /// The session of the request that `context` belongs to. Returns `None` when the request has
    /// no session, or when `context` doesn't belong to a request.
    fn of(context: &Context) -> Option<Self>;

    /// Destroy the other stored sessions of the user whose ID is `user_id` once this one is saved.
    fn destroy_other_sessions(&self, user_id: Value);
}

impl SessionInternals for Session {
    fn of(context: &Context) -> Option<Self> {
        let current = context.request()?.local::<Current>();

        current.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn destroy_other_sessions(&self, user_id: Value) {
        self.store().destroy_others = Some(user_id);
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        parts.extensions.get::<Self>().cloned().ok_or_else(missing)
    }
}

pub(crate) fn missing() -> Error {
    crate::error::fail("there's no session: only routes in the `web` group have one, started by StartSession")
}

#[derive(Debug)]
struct Store {
    id: String,
    attributes: Map<String, Value>,
    /// Whether the store held the session when the request started.
    origin: Write,
    /// The ID the session started with, once it has a new one. Its stored data is destroyed, however many
    /// new IDs the session has had since, because the new IDs were never stored.
    replaced: Option<String>,
    /// The ID of the user whose other sessions to destroy once this one is saved.
    destroy_others: Option<Value>,
}

impl Session {
    pub(crate) fn start(id: String, attributes: Map<String, Value>, origin: Write) -> Result<Self> {
        let mut store = Store {
            id,
            attributes,
            origin,
            replaced: None,
            destroy_others: None,
        };

        if store.get("_token").is_none_or(Value::is_null) {
            store.put("_token", Value::String(try_random(ID_LENGTH)?));
        }

        Ok(Self {
            store: Arc::new(Mutex::new(store)),
        })
    }

    /// Make this session the session of the request that `context` belongs to.
    pub(crate) fn bind(&self, context: &Context) {
        if let Some(request) = context.request() {
            let current = request.local::<Current>();
            *current.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(self.clone());
        }
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session ID. With every driver, the ID lasts across requests until
    /// [`regenerate`](Self::regenerate) or [`invalidate`](Self::invalidate) replaces it.
    #[must_use]
    pub fn id(&self) -> String {
        self.store().id.clone()
    }

    /// The value at a dot-notation key, such as `get::<String>("user.name")`. Returns `None` when
    /// the key is missing or its value isn't a `T`. A numeric segment reads a list's item, as in
    /// `cart.items.0`.
    #[must_use]
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        // Clone the value and release the lock before Deserialize can reenter the session...
        let value = self.store().get(key)?.clone();

        T::deserialize(value).ok()
    }

    /// The input that a previous form submission flashed, such as a submission that failed
    /// validation, at a dot-notation path. Returns `None` when the field wasn't submitted or its
    /// value isn't a `T`. Reading the input doesn't consume it.
    ///
    /// ```
    /// # fn form(session: &laravel::session::Session) {
    /// let email: Option<String> = session.old("email");
    /// let tags = session.old::<Vec<String>>("tags").unwrap_or_default();
    /// # }
    /// ```
    #[must_use]
    pub fn old<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        let value = {
            let store = self.store();
            let Value::Object(input) = store.attributes.get("_old_input")? else {
                return None;
            };
            crate::http::input::get(input, path)?.clone()
        };

        T::deserialize(value).ok()
    }

    /// Whether the session has a non-null value for the key.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.store().get(key).is_some_and(|value| !value.is_null())
    }

    /// Whether the session has the key, even with a null value.
    #[must_use]
    pub fn exists(&self, key: &str) -> bool {
        self.store().get(key).is_some()
    }

    /// Store a value at a dot-notation key, creating the nested objects that the key names. A
    /// numeric segment replaces a list's item, or appends an item when the segment is the list's
    /// next index.
    ///
    /// A value that can't be serialized as JSON, such as a map whose keys aren't strings, isn't
    /// stored, and `put` logs an error.
    pub fn put(&self, key: &str, value: impl Serialize) {
        if let Some(value) = to_json(key, value) {
            self.store().put(key, value);
        }
    }

    /// Remove the value at a key and return it. Returns `None` when the key is missing. A value
    /// that isn't a `T` stays in the session.
    pub fn pull<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let value = self.get(key)?;
        self.forget(key);

        Some(value)
    }

    /// Remove the value at a dot-notation key. A list's item becomes `null` instead of being
    /// removed, so the items after it keep their indexes.
    pub fn forget(&self, key: &str) {
        self.store().remove(key);
    }

    /// Remove every value except the CSRF token. Forms and the `XSRF-TOKEN` cookie keep sending
    /// that token until the session is invalidated.
    pub fn flush(&self) {
        self.store().attributes.retain(|key, _| key == "_token");
    }

    /// A copy of every value in the session, including the framework's own keys, such as
    /// `_token` and `_flash`.
    #[must_use]
    pub fn all(&self) -> Map<String, Value> {
        self.store().attributes.clone()
    }

    /// Store a value for only the current and next requests, such as a status message after a
    /// redirect. As with [`put`](Self::put), a value that can't be serialized is logged and
    /// dropped.
    pub fn flash(&self, key: &str, value: impl Serialize) {
        let Some(value) = to_json(key, value) else {
            return;
        };

        let mut store = self.store();
        store.put(key, value);
        store.update_flash("new", |keys| push_unique(keys, key));
        store.update_flash("old", |keys| keys.retain(|old| old != key));
    }

    /// Store a value for only the current request. As with [`put`](Self::put), a value that can't
    /// be serialized is logged and dropped.
    pub fn now(&self, key: &str, value: impl Serialize) {
        let Some(value) = to_json(key, value) else {
            return;
        };

        let mut store = self.store();
        store.put(key, value);
        store.update_flash("old", |keys| push_unique(keys, key));
    }

    /// Keep all of the current flash data for another request.
    pub fn reflash(&self) {
        let mut store = self.store();
        let old = store.flash_keys("old");
        store.update_flash("new", |keys| old.iter().for_each(|key| push_unique(keys, key)));
        store.update_flash("old", Vec::clear);
    }

    /// Keep some of the current flash data for another request, such as `session.keep(["status"])`.
    pub fn keep(&self, keep: impl IntoIterator<Item = impl AsRef<str>>) {
        let keep: Vec<String> = keep.into_iter().map(|key| key.as_ref().to_owned()).collect();
        let mut store = self.store();
        store.update_flash("new", |keys| keep.iter().for_each(|key| push_unique(keys, key)));
        store.update_flash("old", |keys| keys.retain(|key| !keep.contains(key)));
    }

    /// The session's CSRF token, or an empty string when it has none.
    #[must_use]
    pub fn token(&self) -> String {
        self.get("_token").unwrap_or_default()
    }

    /// Generate a new CSRF token.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn regenerate_token(&self) -> Result<()> {
        let token = try_random(ID_LENGTH)?;
        self.store().put("_token", Value::String(token));
        Ok(())
    }

    /// Give the session a new ID and CSRF token, keeping its data. Call `regenerate` when a user
    /// logs in, to prevent session fixation.
    ///
    /// [`StartSession`] destroys the data stored under the old ID, so a cookie that holds the old
    /// ID starts an empty session. The `cookie` driver stores nothing on the server, so with that
    /// driver, a copy of an earlier cookie still works until it expires.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn regenerate(&self) -> Result<()> {
        let (id, token) = (try_random(ID_LENGTH)?, try_random(ID_LENGTH)?);

        self.store().migrate(id, token);
        Ok(())
    }

    /// Remove all data and give the session a new ID and CSRF token, such as when a user logs out.
    /// [`StartSession`] destroys the data stored under the old ID, except with the `cookie` driver,
    /// which stores nothing on the server.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn invalidate(&self) -> Result<()> {
        let (id, token) = (try_random(ID_LENGTH)?, try_random(ID_LENGTH)?);

        let mut store = self.store();
        store.attributes.clear();
        store.migrate(id, token);
        Ok(())
    }

    /// The full URL of the last `GET` page this session visited, or `None` before the first visit.
    /// [`StartSession`] records the URL after each routed `GET` request that isn't an
    /// `XMLHttpRequest` or a prefetch.
    #[must_use]
    pub fn previous_url(&self) -> Option<String> {
        self.get("_previous.url")
    }

    pub(crate) fn set_previous_url(&self, url: &str) {
        self.store().put("_previous.url", Value::String(url.to_owned()));
    }

    pub(crate) fn save(&self) -> Saved {
        let mut store = self.store();

        for key in store.flash_keys("old") {
            store.remove(&key);
        }
        let new = store.flash_keys("new");
        store.update_flash("old", |old| *old = new);
        store.update_flash("new", Vec::clear);

        let destroy = store.replaced.take();
        Saved {
            id: store.id.clone(),
            attributes: store.attributes.clone(),
            write: if destroy.is_some() { Write::New } else { store.origin },
            destroy,
            destroy_others: store.destroy_others.take(),
        }
    }
}

/// A session as `StartSession` stores it once the request is handled.
pub(crate) struct Saved {
    pub(crate) id: String,
    pub(crate) attributes: Map<String, Value>,
    /// [`Write::New`] after the session gets a new ID, which the store has never seen.
    pub(crate) write: Write,
    /// The stored ID to destroy, because the session has a new ID.
    pub(crate) destroy: Option<String>,
    /// The user whose other sessions to destroy.
    pub(crate) destroy_others: Option<Value>,
}

impl Store {
    fn get(&self, key: &str) -> Option<&Value> {
        crate::http::input::get(&self.attributes, key)
    }

    fn migrate(&mut self, id: String, token: String) {
        let old = std::mem::replace(&mut self.id, id);
        self.replaced.get_or_insert(old);
        self.put("_token", Value::String(token));
    }

    fn put(&mut self, key: &str, value: Value) {
        insert(&mut self.attributes, key, value);
    }

    fn remove(&mut self, key: &str) {
        crate::http::input::forget(&mut self.attributes, key);
    }

    fn flash_keys(&self, which: &str) -> Vec<String> {
        self.get(&format!("_flash.{which}"))
            .and_then(|keys| Vec::deserialize(keys).ok())
            .unwrap_or_default()
    }

    fn update_flash(&mut self, which: &str, update: impl FnOnce(&mut Vec<String>)) {
        let mut keys = self.flash_keys(which);
        update(&mut keys);
        self.put(&format!("_flash.{which}"), Value::from(keys));
    }
}

fn to_json(key: &str, value: impl Serialize) -> Option<Value> {
    serde_json::to_value(value)
        .inspect_err(|error| {
            crate::foundation::telemetry::logging(
                error,
                || tracing::error!(key, %error, "the session value can't be serialized as JSON, so it wasn't stored"),
            )
        })
        .ok()
}

/// A session ID grants the same access as the user's password, so `Debug` doesn't show it.
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

pub(crate) fn session_cookie(app: &Config, name: &str, value: String) -> CookieBuilder<'static> {
    let config = &app.session;
    let mut cookie = Cookie::build((name.to_owned(), value))
        .path(config.path.clone())
        .http_only(config.http_only)
        .secure(crate::cookie::secure(app))
        .same_site(config.same_site.into());

    if !config.expire_on_close {
        cookie = cookie.max_age((*config.lifetime).try_into().unwrap_or(cookie::time::Duration::MAX));
    }

    if let Some(domain) = &config.domain {
        cookie = cookie.domain(domain.clone());
    }

    cookie
}

fn push_unique(keys: &mut Vec<String>, key: &str) {
    if !keys.iter().any(|existing| existing == key) {
        keys.push(key.to_owned());
    }
}

fn insert(attributes: &mut Map<String, Value>, key: &str, value: Value) {
    let mut segments = key.split('.');
    let first = segments.next().unwrap_or_default();
    let mut slot = attributes.entry(first).or_insert(Value::Null);

    for segment in segments {
        slot = child(slot, segment);
    }

    *slot = value;
}

/// The place that a path segment names inside a value, created when it's missing. A list keeps
/// its items when the segment is one of its indexes or the next index. Any other value that isn't
/// an object becomes an empty object.
fn child<'a>(value: &'a mut Value, segment: &str) -> &'a mut Value {
    let index = match &*value {
        Value::Array(items) => segment.parse::<usize>().ok().filter(|index| *index <= items.len()),
        _ => None,
    };

    match (value, index) {
        (Value::Array(items), Some(index)) => {
            if index == items.len() {
                items.push(Value::Null);
            }

            &mut items[index]
        }
        (Value::Object(object), _) => object.entry(segment).or_insert(Value::Null),
        (value, _) => {
            *value = Value::Object(Map::new());

            &mut value[segment]
        }
    }
}

/// The current session's CSRF token, for a form's `_token` field or the `X-CSRF-TOKEN` header of
/// JavaScript requests.
///
/// # Errors
///
/// Fails with a `500` when the request has no session. Only routes in the `web` group start a
/// session.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn csrf_token() -> Result<String> {
    let context = Context::expect("laravel::session::csrf_token()");
    Session::of(&context).map(|session| session.token()).ok_or_else(|| {
        crate::error::fail("`csrf_token()` needs a session: use it in routes of the `web` group, which start one")
    })
}

/// A hidden `_token` input that holds the session's CSRF token, for a form in a view.
///
/// # Errors
///
/// Fails as [`csrf_token`] does.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn csrf_field() -> Result<crate::http::html::Html> {
    Ok(token_field(&csrf_token()?))
}

pub(crate) fn token_field(token: &str) -> crate::http::html::Html {
    crate::http::html::Html::raw(format!(
        r#"<input type="hidden" name="_token" value="{}" autocomplete="off">"#,
        crate::html::escape(token)
    ))
}

/// The session key that holds the logged-in user's ID. The session guard writes the ID there, and the
/// `database` session store reads it to record the session's `user_id`.
pub const USER_ID_KEY: &str = "_auth.web.id";

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    fn session() -> Session {
        Session::start("a".repeat(ID_LENGTH), Map::new(), Write::New).unwrap()
    }

    fn next_request(session: &Session) -> Session {
        let saved = session.save();
        Session::start(saved.id, saved.attributes, Write::Existing).unwrap()
    }

    #[test]
    fn dot_notation_nests_values_and_reaches_list_items() {
        let session = session();
        session.put("user.name", "Taylor");
        session.put("cart.items", [1, 2]);

        assert_eq!(session.get::<String>("user.name").as_deref(), Some("Taylor"));
        assert_eq!(session.get::<Value>("user"), Some(json!({ "name": "Taylor" })));
        assert_eq!(session.get::<u64>("cart.items.1"), Some(2));
        assert!(session.has("cart.items.0"));
    }

    #[test]
    fn dot_notation_writes_reach_list_items() {
        let session = session();
        session.put(
            "cart.items",
            [
                json!({ "sku": "a", "quantity": 1 }),
                json!({ "sku": "b", "quantity": 1 }),
            ],
        );

        session.put("cart.items.1.quantity", 3);
        session.put("cart.items.2", json!({ "sku": "c", "quantity": 1 }));

        assert_eq!(
            session.get::<Value>("cart.items"),
            Some(json!([
                { "sku": "a", "quantity": 1 },
                { "sku": "b", "quantity": 3 },
                { "sku": "c", "quantity": 1 },
            ]))
        );
    }

    #[test]
    fn pulling_a_list_item_clears_it_and_keeps_the_later_indexes() {
        let session = session();
        session.put("cart.items", [1, 2, 3]);

        assert_eq!(session.pull::<u64>("cart.items.1"), Some(2));
        assert_eq!(session.pull::<u64>("cart.items.1"), None);
        assert_eq!(session.get::<Value>("cart.items"), Some(json!([1, null, 3])));
    }

    #[test]
    fn pulling_a_value_as_another_type_keeps_it() {
        let session = session();
        session.put("count", "3");

        assert_eq!(session.pull::<u64>("count"), None);
        assert_eq!(session.get::<String>("count").as_deref(), Some("3"));
    }

    #[test]
    fn unserializable_values_are_not_stored() {
        let session = session();
        session.put("map", HashMap::from([((1, 2), "tuple keys aren't JSON")]));

        assert!(!session.exists("map"));
    }

    #[test]
    fn flash_data_lasts_until_the_next_request() {
        let session = session();
        session.flash("status", "Saved!");
        let next = next_request(&session);

        assert_eq!(next.get::<String>("status").as_deref(), Some("Saved!"));
        assert!(!next_request(&next).has("status"));
    }

    #[test]
    fn reflashing_keeps_flash_data() {
        let session = session();
        session.flash("status", "Saved!");
        let next = next_request(&session);
        next.reflash();

        assert!(next_request(&next).has("status"));
    }

    #[test]
    fn regenerating_the_token_changes_it() {
        let session = session();
        let token = session.token();
        session.regenerate_token().unwrap();

        assert_eq!(token.len(), ID_LENGTH);
        assert_ne!(session.token(), token);
    }

    #[test]
    fn regenerating_changes_the_id_and_token_and_keeps_the_data() {
        let session = session();
        session.put("user", 1);
        let (id, token) = (session.id(), session.token());
        session.regenerate().unwrap();

        assert_ne!(session.id(), id);
        assert_ne!(session.token(), token);
        assert_eq!(session.id().len(), ID_LENGTH);
        assert!(session.has("user"));
        assert_eq!(session.save().destroy, Some(id));
    }

    #[test]
    fn forgetting_and_flushing_remove_values() {
        let session = session();
        session.put("a", 1);
        session.put("b", 2);
        session.forget("a");

        assert!(!session.has("a"));
        assert!(session.has("b"));
        assert_eq!(session.all().get("b"), Some(&Value::from(2)));

        let token = session.token();
        session.flush();
        assert_eq!(
            session.all(),
            Map::from_iter([("_token".to_owned(), Value::from(token))])
        );
    }

    #[test]
    fn exists_counts_null_values_and_has_doesnt() {
        let session = session();
        session.put("nothing", Value::Null);

        assert!(session.exists("nothing"));
        assert!(!session.has("nothing"));
        assert!(!session.exists("missing"));
    }

    #[test]
    fn now_data_is_there_for_this_request_only() {
        let session = session();
        session.now("status", "Saved");

        assert_eq!(session.get::<String>("status").as_deref(), Some("Saved"));
        assert!(!next_request(&session).has("status"));
    }

    #[test]
    fn kept_flash_data_lasts_another_request() {
        let session = session();
        session.flash("status", "Saved");
        session.flash("other", "Gone");
        let next = next_request(&session);
        next.keep(["status"]);
        let after = next_request(&next);

        assert!(after.has("status"));
        assert!(!after.has("other"));
    }

    #[test]
    fn flashing_again_keeps_the_value_for_the_next_request() {
        let session = session();
        session.flash("status", "First");
        let next = next_request(&session);
        next.flash("status", "Second");
        let after = next_request(&next);

        assert_eq!(after.get::<String>("status").as_deref(), Some("Second"));
        let expired = next_request(&after);
        assert!(!expired.has("status"));
        expired.put("status", "Kept");
        assert!(next_request(&next_request(&expired)).has("status"));
    }

    #[test]
    fn session_cookies_last_the_lifetime_unless_they_expire_on_close() {
        let mut config = Config::default();
        let lasting = session_cookie(&config, "s", String::new()).build();
        config.session.expire_on_close = true;
        let closing = session_cookie(&config, "s", String::new()).build();

        assert_eq!(lasting.max_age(), Some(cookie::time::Duration::minutes(120)));
        assert_eq!(closing.max_age(), None);
    }

    #[test]
    fn invalidating_destroys_the_session_and_its_data_under_a_new_id() {
        let session = session();
        session.put("user", 1);
        let old = session.id();
        session.invalidate().unwrap();

        assert_ne!(session.id(), old);
        assert!(!session.has("user"));
        assert_eq!(session.save().destroy, Some(old));
    }

    #[test]
    fn invalidating_after_new_ids_destroys_the_stored_session() {
        let session = session();
        let stored = session.id();
        session.regenerate().unwrap();
        session.invalidate().unwrap();
        session.invalidate().unwrap();

        assert_eq!(session.save().destroy, Some(stored));
    }

    #[test]
    fn values_can_use_the_session_as_theyre_read() {
        thread_local! {
            static SESSION: std::cell::RefCell<Option<Session>> = const { std::cell::RefCell::new(None) };
        }

        struct WithToken(String);

        impl<'de> Deserialize<'de> for WithToken {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                let _ = Value::deserialize(deserializer)?;
                Ok(Self(SESSION.with_borrow(|session| session.as_ref().unwrap().token())))
            }
        }

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let session = session();
            session.put("value", 1);
            SESSION.set(Some(session.clone()));

            let _ = done.send(session.get::<WithToken>("value").map(|value| value.0) == Some(session.token()));
        });

        assert_eq!(finished.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }

    #[test]
    fn values_can_use_the_session_as_theyre_stored() {
        thread_local! {
            static SESSION: std::cell::RefCell<Option<Session>> = const { std::cell::RefCell::new(None) };
        }

        struct WithToken;

        impl Serialize for WithToken {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&SESSION.with_borrow(|session| session.as_ref().unwrap().token()))
            }
        }

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let session = session();
            SESSION.set(Some(session.clone()));
            session.put("stored", WithToken);
            session.flash("flashed", WithToken);
            session.now("now", WithToken);

            let token = Some(session.token());
            let _ = done.send(["stored", "flashed", "now"].map(|key| session.get::<String>(key) == token));
        });

        assert_eq!(finished.recv_timeout(std::time::Duration::from_secs(5)), Ok([true; 3]));
    }

    #[test]
    fn session_cookies_are_secure_as_configured_or_as_the_app_url_is() {
        let secure = |url: &str, secure: Option<bool>| {
            let mut config = Config::default();
            config.app.url = url.to_owned();
            config.session.secure = secure;

            session_cookie(&config, "s", String::new()).build().secure()
        };

        assert_eq!(secure("https://example.com", None), Some(true));
        assert_eq!(secure("http://localhost", None), Some(false));
        assert_eq!(secure("https://example.com", Some(false)), Some(false));
        assert_eq!(secure("http://localhost", Some(true)), Some(true));
    }

    #[test]
    fn debug_output_leaves_the_id_out() {
        let session = session();

        assert!(!format!("{session:?}").contains(&session.id()));
    }
}
