use std::time::UNIX_EPOCH;

use http::{Method, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::store::{ErasedStore, Identity, Write};
use super::{Flash, ID_LENGTH, Saved, Session, SessionSeed, session_cookie};
use crate::config::Config;
use crate::config::app::Environment;
use crate::config::session::Session as SessionConfig;
use crate::context::Context;
use crate::cookie::EncryptCookies;
use crate::crypt::Encrypter;
use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};
use crate::str::try_random;

/// The longest cookie that browsers keep, counting the name and value together.
const BROWSER_COOKIE_LIMIT: usize = 4096;

/// Starts the session before the request is handled and saves it afterward, with the configured
/// driver. The `web` group includes this middleware.
///
/// The session is saved after the handler returns and before the response body is sent, so
/// changes made while a streamed body is sent are lost.
///
/// Browsers ignore cookies larger than 4 KB. When the `cookie` driver's encrypted session is
/// larger, the request fails in debug mode and in tests. Otherwise, the middleware reports the
/// error and sends the response, and the browser keeps its previous session. The session cookie
/// must stay encrypted, so excluding it from `EncryptCookies` makes every request fail.
///
/// To keep sessions in a store of your own, such as a package's Memcached store, register the
/// store as a driver with [`Drivers::extend`](super::Drivers::extend) and select it with
/// `SESSION_DRIVER`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StartSession;

pub(super) enum Backend {
    Cookie,
    Store(Box<dyn ErasedStore>),
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Backend").finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct CookiePayload {
    #[serde(default)]
    id: String,
    data: Map<String, Value>,
    expires: u64,
}

impl Middleware for StartSession {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let shared = request.shared_config();
        let config = &shared.session;
        let backend = crate::resolve::<Backend>().await?;
        let encrypter = backend.encrypter(&request, config)?;

        let session = backend
            .start(request.cookie(&config.cookie), config, encrypter.as_ref())
            .await?;
        if let Some(SessionSeed(values)) = request.extensions_mut().remove::<SessionSeed>() {
            for (key, value) in values {
                session.put(&key, value);
            }
        }

        request.extensions_mut().insert(session.clone());
        if let Some(context) = Context::current() {
            session.bind(&context);
        }

        if request.is_precognitive() {
            return Ok(next.run(request).await);
        }

        let remember = *request.method() == Method::GET
            && request.current_route().is_some()
            && !request.ajax()
            && !request.prefetch();
        let current_url = remember.then(|| request.full_url());
        let identity = Identity::from_request(&request);

        let mut response = next.run(request).await;

        if let Some(url) = current_url {
            session.set_previous_url(&url);
        }

        if let Some(Flash(data)) = response.extensions_mut().remove::<Flash>() {
            for (key, value) in data {
                session.flash(&key, value);
            }
        }

        let saved_cookie = backend
            .save(session.save(), identity, &shared, encrypter.as_ref())
            .await?;
        response.extensions_mut().insert(session);
        if let Some((value, encrypted)) = saved_cookie {
            if let Some(encrypted) = encrypted {
                response.extensions_mut().insert(encrypted);
            }

            let cookie = session_cookie(&shared, &config.cookie, value).build();
            if let Some(value) = crate::cookie::to_header(&cookie) {
                response.headers_mut().append(header::SET_COOKIE, value);
            } else {
                tracing::error!(cookie = cookie.name(), "the session cookie isn't a valid header")
            }
        }

        Ok(response)
    }
}

impl Backend {
    /// The encrypter for the session's data: the cookie driver's, or a store's when
    /// `SESSION_ENCRYPT` is on.
    fn encrypter(&self, request: &Request, config: &SessionConfig) -> Result<Option<Encrypter>> {
        match self {
            Self::Cookie => {
                ensure_cookie_is_encrypted(request, &config.cookie)?;
                Ok(Some(request.encrypter()?.clone()))
            }
            Self::Store(_) if config.encrypt => Ok(Some(request.encrypter()?.clone())),
            Self::Store(_) => Ok(None),
        }
    }

    async fn start(
        &self,
        incoming: Option<String>,
        config: &SessionConfig,
        encrypter: Option<&Encrypter>,
    ) -> Result<Session> {
        match self {
            Self::Store(store) => {
                let stored = match incoming.filter(|id| is_valid_id(id)) {
                    Some(id) => store.read(&id, *config.lifetime).await?.map(|payload| (id, payload)),
                    None => None,
                };

                match stored {
                    Some((id, payload)) => Session::start(id, decode(&payload, encrypter), Write::Existing),
                    None => Session::start(try_random(ID_LENGTH)?, Map::new(), Write::New),
                }
            }
            Self::Cookie => {
                let (id, attributes) = match incoming.and_then(|cookie| unexpired(&cookie, now())) {
                    Some(payload) => (Some(payload.id), payload.data),
                    None => (None, Map::new()),
                };

                Session::start(id_or_new(id)?, attributes, Write::New)
            }
        }
    }

    async fn save(
        &self,
        saved: Saved,
        mut identity: Identity,
        config: &Config,
        encrypter: Option<&Encrypter>,
    ) -> Result<Option<(String, Option<crate::cookie::Encrypted>)>> {
        let lifetime = *config.session.lifetime;

        match self {
            Self::Store(store) => {
                if let Some(old) = &saved.destroy {
                    store.destroy(old).await?;
                }

                identity.user_id = crate::http::input::get(&saved.attributes, super::USER_ID_KEY)
                    .filter(|id| !id.is_null())
                    .cloned();
                let payload = encode(&saved.attributes, encrypter)?;
                store
                    .write(&saved.id, payload, lifetime, &identity, saved.write)
                    .await?;

                // The password fingerprint already logs the other sessions out...
                // so a failure here leaves them stored but unusable...
                if let Some(user_id) = &saved.destroy_others
                    && let Err(error) = store.destroy_others(user_id, &saved.id).await
                {
                    crate::foundation::telemetry::logging(
                        &error,
                        || tracing::warn!(%error, "destroying the user's other sessions failed"),
                    );
                }

                // Prune after the route runs so deleting expired sessions doesn't affect its read routing...
                if config.session.lottery.draw()
                    && let Err(error) = store.collect_garbage(lifetime).await
                {
                    crate::foundation::telemetry::logging(
                        &error,
                        || tracing::warn!(%error, "cleaning up expired sessions failed"),
                    );
                }

                Ok(Some((saved.id, None)))
            }
            Self::Cookie => {
                let payload = CookiePayload {
                    id: saved.id,
                    data: saved.attributes,
                    expires: now().saturating_add(lifetime.as_secs()),
                };
                let value = serde_json::to_string(&payload)?;
                let Some(encrypter) = encrypter else {
                    return Ok(Some((value, None)));
                };
                let Some(encrypted) = ensure_browsers_keep(&config.session.cookie, &value, encrypter, config)? else {
                    return Ok(None);
                };

                Ok(Some((value, Some(encrypted))))
            }
        }
    }
}

fn ensure_cookie_is_encrypted(request: &Request, cookie: &str) -> Result<()> {
    match request.extension::<EncryptCookies>() {
        None => crate::abort!(
            500,
            "the `cookie` session driver requires the EncryptCookies middleware"
        ),
        Some(cookies) if !cookies.encrypts(cookie) => crate::abort!(
            500,
            "the `cookie` session driver requires the `{cookie}` cookie to be encrypted: remove it from `EncryptCookies::except`"
        ),
        Some(_) => Ok(()),
    }
}

/// Fail the request in debug mode and tests when browsers would ignore the session cookie, and report the
/// error elsewhere, because the user's next request would silently start an empty session.
///
/// Returns `Some(encrypted)` when the cookie should be sent (which `EncryptCookies` reuses instead
/// of encrypting again), or `None` in production when the plaintext alone already exceeds the
/// browser limit so we avoid encrypting and emitting an unusable multi-kilobyte `Set-Cookie` header.
fn ensure_browsers_keep(
    name: &str,
    value: &str,
    encrypter: &Encrypter,
    config: &Config,
) -> Result<Option<crate::cookie::Encrypted>> {
    if value.len() > BROWSER_COOKIE_LIMIT {
        let error = crate::error::fail(format!(
            "the session cookie payload is {} bytes, and browsers ignore cookies over \
             {BROWSER_COOKIE_LIMIT} bytes, so they won't keep this session: store less in it, \
             or choose another session driver",
            value.len()
        ));
        if config.app.debug || config.app.env == Environment::Testing {
            return Err(error);
        }
        crate::report(error);
        return Ok(None);
    }

    let encrypted = crate::cookie::Encrypted::new(name, value, encrypter)?;
    let size = cookie::Cookie::new(name, encrypted.ciphertext.as_str())
        .encoded()
        .to_string()
        .len();
    if size <= BROWSER_COOKIE_LIMIT {
        return Ok(Some(encrypted));
    }

    let error = crate::error::fail(format!(
        "the encrypted session cookie is {size} bytes, and browsers ignore cookies over \
             {BROWSER_COOKIE_LIMIT} bytes, so they won't keep this session: store less in it, \
             or choose another session driver"
    ));
    if config.app.debug || config.app.env == Environment::Testing {
        return Err(error);
    }
    crate::report(error);

    Ok(Some(encrypted))
}

fn decode(payload: &str, encrypter: Option<&Encrypter>) -> Map<String, Value> {
    let payload = match encrypter {
        Some(encrypter) => match encrypter.decrypt_string(payload) {
            Ok(payload) => payload,
            Err(_) => return Map::new(),
        },
        None => payload.to_owned(),
    };

    serde_json::from_str(&payload).unwrap_or_default()
}

fn encode(attributes: &Map<String, Value>, encrypter: Option<&Encrypter>) -> Result<String> {
    let json = serde_json::to_string(attributes)?;

    match encrypter {
        Some(encrypter) => Ok(encrypter.encrypt_string(&json)?),
        None => Ok(json),
    }
}

fn unexpired(cookie: &str, now: u64) -> Option<CookiePayload> {
    serde_json::from_str::<CookiePayload>(cookie)
        .ok()
        .filter(|payload| payload.expires > now)
}

fn id_or_new(id: Option<String>) -> Result<String> {
    match id.filter(|id| is_valid_id(id)) {
        Some(id) => Ok(id),
        None => Ok(try_random(ID_LENGTH)?),
    }
}

fn is_valid_id(id: &str) -> bool {
    id.len() == ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn now() -> u64 {
    crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_sessions_last_until_they_expire() {
        let cookie = r#"{"data":{"name":"Taylor"},"expires":1000}"#;

        assert_eq!(unexpired(cookie, 999).unwrap().data["name"], "Taylor");
        assert!(unexpired(cookie, 1000).is_none());
        assert!(unexpired(cookie, 1001).is_none());
        assert!(unexpired("not json", 0).is_none());
    }

    #[test]
    fn only_ids_this_store_could_have_made_are_valid() {
        assert!(is_valid_id(&"aZ9".repeat(13).chars().chain(['x']).collect::<String>()));

        for id in [
            "../../../../../../../../../../../etc/passwd",
            &format!("{}/", "a".repeat(ID_LENGTH - 1)),
            &format!("{}.", "a".repeat(ID_LENGTH - 1)),
            &"a".repeat(ID_LENGTH - 1),
            &"a".repeat(ID_LENGTH + 1),
            "",
        ] {
            assert!(!is_valid_id(id), "{id}");
        }
    }
}
