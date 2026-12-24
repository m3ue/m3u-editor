use std::error::Error as StdError;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequest, OriginalUri};
use bytes::Bytes;
use http::request::Parts;
use http::{HeaderMap, Method, StatusCode, Uri, header};
use http_body_util::LengthLimitError;
use ipnet::Ipv6Net;
use serde_json::{Map, Value};
use sync_wrapper::SyncWrapper;

use super::input::{self, InputObject, InputValue, PASSWORD_FIELDS, Transforms};
use super::upload;
use crate::config::Config;
use crate::config::config_of;
use crate::context::{Internals, LazyOrigin};
use crate::crypt::Encrypter;
use crate::error::{Error, Result};
use crate::http::middleware::{TrustedClient, limits};

/// The input of a request that hasn't loaded any, which each middleware's `Request` shares until one changes it.
static NO_INPUT: LazyLock<InputObject> = LazyLock::new(InputObject::new);

/// An incoming request: its URL, headers, cookies, input, uploaded files, session, and route.
///
/// As a handler argument, `Request` reads the body before the handler runs, so the body input is
/// ready right away. Because it reads the body, `Request` must be the handler's last argument.
/// Reading the body fails as [`load_input`](Self::load_input) does, and the error becomes the
/// response.
///
/// You read body input as a type with [`validate`](Self::validate), [`parse`](Self::parse), or
/// [`json`](Self::json), and read query string parameters with [`query`](Self::query), so a
/// handler sees only the input the type describes and query parameters never bleed into form or
/// JSON bodies. Uploaded files arrive as `UploadedFile` fields of a validated type:
///
/// ```no_run
/// #[laravel::input]
/// struct Signup {
///     name: Option<String>,
///     #[serde(default)]
///     subscribe: bool,
/// }
///
/// async fn store(request: laravel::http::Request) -> laravel::Result<String> {
///     let signup: Signup = request.parse()?;
///     let name = signup.name.as_deref().unwrap_or("stranger");
///
///     Ok(format!("Hello, {name}! Subscribed: {}", signup.subscribe))
/// }
/// ```
///
/// Middleware receive a `Request` too. In middleware, the body input is empty until something
/// reads the body with [`load_input`](Self::load_input). Later middleware and the handler see the
/// input as each middleware leaves it.
///
/// To change the input whenever it's read, without reading the body yourself, use
/// [`transform_input`](Self::transform_input), as
/// [`TrimStrings`](crate::http::middleware::TrimStrings) does.
pub struct Request {
    parts: Parts,
    body: SyncWrapper<Body>,
    loaded: Option<Loaded>,
    input: Option<Arc<OnceLock<InputObject>>>,
    has_files: bool,
    conflicts: Vec<Vec<String>>,
    /// The exact path segments that validation found holding passwords.
    passwords: Mutex<Vec<Vec<String>>>,
    /// Lazily resolved from `Context` or extensions when `encrypter()`, `id()`, or `current_route()` is read.
    encrypter: OnceLock<Encrypter>,
    id: OnceLock<Option<http::HeaderValue>>,
    current_route: OnceLock<Option<Arc<dyn std::any::Any + Send + Sync>>>,
}

/// Shows the request without its credentials. It redacts the `Cookie`, `Authorization`, and
/// `Proxy-Authorization` headers and every password field, and it shows the query string only as
/// part of the input. The password fields are the ones named `password`, `password_confirmation`,
/// or `current_password`, plus the [`Password`](crate::hash::Password) fields of any input type
/// that validated the request, along with their confirmations.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.parts.method)
            .field("path", &self.parts.uri.path())
            .field("headers", &RedactedHeaders(&self.parts.headers))
            .field("input", &self.redacted_input())
            .finish_non_exhaustive()
    }
}

const REDACTED: &str = "[redacted]";

struct RedactedHeaders<'a>(&'a HeaderMap);

impl fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let credentials = [header::COOKIE, header::AUTHORIZATION, header::PROXY_AUTHORIZATION];
        let headers = self.0.iter().map(|(name, value)| {
            let value: &dyn fmt::Debug = if credentials.contains(name) { &REDACTED } else { value };
            (name, value)
        });
        f.debug_map().entries(headers).finish()
    }
}

/// What a request's body holds, by its `Content-Type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyKind {
    Json,
    Form,
    Multipart,
    Other,
}

impl BodyKind {
    pub(crate) fn of(headers: &HeaderMap) -> Self {
        let media_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();

        match media_type.as_str() {
            "application/json" => Self::Json,
            "application/x-www-form-urlencoded" => Self::Form,
            "multipart/form-data" => Self::Multipart,
            json if json.ends_with("+json") => Self::Json,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone)]
enum Loaded {
    Bytes {
        bytes: Bytes,
        kind: BodyKind,
        json_key_bytes: usize,
    },
    Multipart {
        length: usize,
    },
}

impl Loaded {
    const fn length(&self) -> usize {
        match self {
            Self::Bytes { bytes, .. } => bytes.len(),
            Self::Multipart { length } => *length,
        }
    }

    const fn json_key_bytes(&self) -> usize {
        match self {
            Self::Bytes { json_key_bytes, .. } => *json_key_bytes,
            Self::Multipart { .. } => 0,
        }
    }
}

#[derive(Clone)]
struct LoadedInput {
    body: Loaded,
    input: Option<Arc<OnceLock<InputObject>>>,
    has_files: bool,
    conflicts: Vec<Vec<String>>,
}

pub(crate) fn has_loaded_input(extensions: &http::Extensions) -> bool {
    extensions.get::<LoadedInput>().is_some()
}

pub(crate) fn client_ip(extensions: &http::Extensions) -> IpAddr {
    extensions
        .get::<TrustedClient>()
        .map(|client| client.0)
        .or_else(|| {
            extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.ip().to_canonical())
        })
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

pub(crate) fn ip_network(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => Ipv6Net::new_assert(address, 64).trunc().to_string(),
    }
}

pub(crate) enum JsonBody<'a> {
    Object(&'a InputObject),
    Value(InputValue),
}

#[derive(Clone)]
struct HiddenPasswords(Vec<Vec<String>>);

impl Request {
    /// Wrap a request from the `http` crate. If middleware already read input from the body, that
    /// input comes along too.
    pub fn from_http(request: http::Request<Body>) -> Self {
        let (mut parts, body) = request.into_parts();

        let (input, loaded, has_files, conflicts) = if let Some(loaded) = parts.extensions.remove::<LoadedInput>() {
            (loaded.input, Some(loaded.body), loaded.has_files, loaded.conflicts)
        } else {
            (None, None, false, Vec::new())
        };
        let passwords = parts
            .extensions
            .remove::<HiddenPasswords>()
            .map_or_else(Vec::new, |hidden| hidden.0);

        Self {
            parts,
            body: SyncWrapper::new(body),
            loaded,
            input,
            has_files,
            conflicts,
            passwords: Mutex::new(passwords),
            encrypter: OnceLock::new(),
            id: OnceLock::new(),
            current_route: OnceLock::new(),
        }
    }

    pub(crate) fn current_route_cache(&self) -> &OnceLock<Option<Arc<dyn std::any::Any + Send + Sync>>> {
        &self.current_route
    }

    fn redacted_input(&self) -> Map<String, Value> {
        let passwords = self.passwords.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut input = input::to_bounded_json_map(
            self.input_tree(),
            input::MAX_OLD_INPUT_BYTES,
            input::MAX_OLD_INPUT_UNITS,
        );
        for name in PASSWORD_FIELDS {
            if let Some(value) = input.get_mut(name) {
                *value = Value::from(REDACTED);
            }
        }
        for path in &passwords {
            if let Some(value) = input::get_mut_segments(&mut input, path) {
                *value = Value::from(REDACTED);
            }
        }
        input
    }

    /// Treat the input at these segment paths, and their confirmations, as passwords: `Debug`
    /// redacts them, and a validation redirect doesn't flash them as old input.
    pub(crate) fn hide_passwords(&self, paths: Vec<Vec<String>>) {
        if paths.is_empty() {
            return;
        }
        let paths: Vec<Vec<String>> = paths
            .into_iter()
            .flat_map(|path| {
                let mut confirmation = path.clone();
                if let Some(last) = confirmation.last_mut() {
                    last.push_str("_confirmation");
                }
                [confirmation, path]
            })
            .collect();

        {
            let mut guard = self.passwords.lock().unwrap_or_else(PoisonError::into_inner);
            for path in paths {
                if !guard.contains(&path) {
                    guard.push(path);
                }
            }
        }
        self.publish_form_input();
    }

    /// Publish lazy accessors for `_form` and flashable old input so the body is only converted
    /// to `serde_json::Map` when validation actually fails and flashes input.
    fn publish_form_input(&self) {
        let Some(input) = &self.input else { return };
        let Some(context) = crate::context::Context::current() else {
            return;
        };
        let Some(request) = context.request() else {
            return;
        };
        let passwords = self.passwords.lock().unwrap_or_else(PoisonError::into_inner).clone();

        let for_form = Arc::clone(input);
        let for_map = Arc::clone(input);
        let loaded = self.loaded.clone();
        let transforms = Transforms::of(&self.parts.extensions).cloned();
        let form_body = loaded.clone();
        let form_transforms = transforms.clone();
        request.set_form_input(
            move || top_level_body_string(&for_form, form_body.as_ref(), "_form", form_transforms.as_ref()),
            move || form_input_from_object(body_object(&for_map, loaded.as_ref(), transforms.as_ref()), &passwords),
        );
    }

    /// The input without uploaded files or the [`Password`](crate::hash::Password) fields that
    /// validation found, at any depth, and their confirmations. This is the input that may be
    /// flashed as old input.
    pub(crate) fn form_input(&self) -> Map<String, Value> {
        let passwords = self.passwords.lock().unwrap_or_else(PoisonError::into_inner).clone();
        form_input_from_object(self.input_tree(), &passwords)
    }

    /// Unwrap into a request from the `http` crate. Input already read from the body stays with
    /// the request, so a later [`from_http`](Self::from_http) doesn't read the body again.
    pub fn into_http(mut self) -> http::Request<Body> {
        let passwords = self.passwords.into_inner().unwrap_or_else(PoisonError::into_inner);
        if !passwords.is_empty() {
            self.parts.extensions.insert(HiddenPasswords(passwords));
        }

        let body = match self.loaded.take() {
            Some(loaded) => {
                let replayed = match &loaded {
                    Loaded::Bytes { bytes, .. } => Body::from(bytes.clone()),
                    Loaded::Multipart { .. } => Body::empty(),
                };
                self.parts.extensions.insert(LoadedInput {
                    body: loaded,
                    input: self.input,
                    has_files: self.has_files,
                    conflicts: self.conflicts,
                });
                replayed
            }
            None => self.body.into_inner(),
        };

        http::Request::from_parts(self.parts, body)
    }

    pub(crate) const fn parts(&self) -> &Parts {
        &self.parts
    }

    pub(crate) const fn parts_mut(&mut self) -> &mut Parts {
        &mut self.parts
    }

    pub(crate) fn body_kind(&self) -> BodyKind {
        BodyKind::of(&self.parts.headers)
    }

    pub(crate) fn has_unread_multipart(&self) -> bool {
        self.loaded.is_none() && self.body_kind() == BodyKind::Multipart
    }

    pub(crate) async fn peek_field(&mut self, name: &str) -> Result<Option<String>> {
        if !self.has_unread_multipart() {
            return Ok(None);
        }
        let content_type = self.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
        let body = std::mem::take(self.body.get_mut());
        let (value, body) = upload::peek_field(body, &content_type, name).await?;
        self.body = SyncWrapper::new(body);
        Ok(value)
    }

    pub(crate) fn max_body(&self) -> Option<usize> {
        limits::max_body(&self.parts.extensions, &self.parts.headers)
    }

    /// Read the body's JSON or form input, and make a multipart form's files available to
    /// [`validate`](Self::validate). Once the body is read, later calls do nothing.
    ///
    /// # Errors
    ///
    /// Fails with `413 Content Too Large` when the body is larger than its
    /// [`LimitBody`](crate::http::middleware::LimitBody), which defaults to 2 MB. It also fails
    /// with `413` when a JSON body's keys (each counted with its parent keys) add up to more than
    /// ten times the `LimitBody`, when a multipart form is larger than its
    /// [`LimitUploads`](crate::http::middleware::LimitUploads) (16 MB by default), when a
    /// multipart form's text fields together are larger than the `LimitBody`, or when a form has
    /// more fields or files than the `server` config section allows. It fails with `408 Request
    /// Timeout` when the client sends the body too slowly for the `server` config section's
    /// `body_timeout`, and with `400 Bad Request` when the body can't be read or isn't valid for
    /// its content type.
    pub async fn load_input(&mut self) -> Result<()> {
        let limit = self.max_body().unwrap_or(usize::MAX);

        if let Some(loaded) = &self.loaded {
            // Global middleware may have read the body under a larger limit than the route's...
            if loaded.length() > limit {
                return Err(limits::too_large(self.body_kind(), limit));
            }
            if let Some(max_keys) = limits::max_json_key_bytes(&self.parts.extensions)
                && loaded.json_key_bytes() > max_keys
            {
                return Err(limits::json_keys_too_large(max_keys));
            }
            return Ok(());
        }

        let body = std::mem::take(self.body.get_mut());
        let kind = self.body_kind();

        if kind == BodyKind::Multipart {
            let content_type = self.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
            let server = &config_of(&self.parts.extensions).server;
            let text_limit = limits::max_in_memory(&self.parts.extensions).unwrap_or(usize::MAX);
            limits::StreamedForm::mark(&self.parts.extensions);
            let (mut input, files, length) = upload::read(body, &content_type, limit, text_limit, server).await?;
            if let Some(transforms) = Transforms::of(&self.parts.extensions) {
                transforms.apply_input(&mut input);
            }
            if !files.is_empty() {
                self.has_files = true;
                for (segments, file) in files {
                    input::insert_file(&mut input, &segments, file, &mut self.conflicts);
                }
            }
            self.input = Some(Arc::new(OnceLock::from(input)));
            self.loaded = Some(Loaded::Multipart { length });
            self.publish_form_input();
            return Ok(());
        }

        let bytes = read_body(body, limit).await.map_err(|error| {
            if is_over_limit(&error) {
                limits::too_large(kind, limit)
            } else if is_timed_out(&error) {
                body_timed_out()
            } else {
                Error::new(StatusCode::BAD_REQUEST, error)
            }
        })?;

        let json_key_bytes = match kind {
            BodyKind::Json if !bytes.is_empty() => {
                let max_key_bytes = limits::max_json_key_bytes(&self.parts.extensions);
                validate_json_body(&bytes, max_key_bytes)?
            }
            BodyKind::Form => {
                let max_fields = config_of(&self.parts.extensions).server.max_input_vars;
                input::check_form_fields(&bytes, max_fields)?;
                0
            }
            _ => 0,
        };

        if kind == BodyKind::Form || (kind == BodyKind::Json && bytes_starts_with_object(&bytes)) {
            self.input = Some(Arc::default());
        }
        self.loaded = Some(Loaded::Bytes {
            bytes,
            kind,
            json_key_bytes,
        });
        self.publish_form_input();
        Ok(())
    }

    /// Transform the input now, and any body input read later, without reading the body first.
    ///
    /// ```
    /// use laravel::http::{Middleware, Next, Request, Response};
    /// use serde_json::Value;
    ///
    /// struct LowercaseEmails;
    ///
    /// impl Middleware for LowercaseEmails {
    ///     async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
    ///         request.transform_input(|input| {
    ///             if let Some(Value::String(email)) = input.get_mut("email") {
    ///                 *email = email.to_lowercase();
    ///             }
    ///         });
    ///
    ///         Ok(next.run(request).await)
    ///     }
    /// }
    /// ```
    ///
    /// Transforms run in the order you add them, so the middleware that runs first transforms the
    /// input first. Transforms also apply to [`query`](Self::query).
    pub fn transform_input(&mut self, transform: impl Fn(&mut Map<String, Value>) + Send + Sync + 'static) {
        self.add_transform(input::Transform::Object(Arc::new(transform)));
    }

    pub(crate) fn add_transform(&mut self, transform: input::Transform) {
        if let Some(input) = &mut self.input
            && let Some(object) = Arc::make_mut(input).get_mut()
        {
            transform.apply_input(object);
        }

        self.parts
            .extensions
            .get_or_insert_default::<Transforms>()
            .push(transform);

        if self.input.is_some() {
            self.publish_form_input();
        }
    }

    /// The request method.
    pub const fn method(&self) -> &Method {
        &self.parts.method
    }

    pub(crate) const fn method_mut(&mut self) -> &mut Method {
        &mut self.parts.method
    }

    /// The URI as the client sent it, before routing strips a nested router's prefix.
    pub fn uri(&self) -> &Uri {
        self.parts
            .extensions
            .get::<OriginalUri>()
            .map_or(&self.parts.uri, |original| &original.0)
    }

    /// The path, such as `/users/1`.
    pub fn path(&self) -> &str {
        self.uri().path()
    }

    /// The URL without the query string, such as `https://example.com/users`.
    pub fn url(&self) -> String {
        format!("{}{}", self.origin(), self.path())
    }

    /// The URL with the query string, such as `https://example.com/users?page=2`.
    pub fn full_url(&self) -> String {
        let path_and_query = self.uri().path_and_query().map_or("/", |path| path.as_str());

        format!("{}{path_and_query}", self.origin())
    }

    /// The scheme and host the request was made to, with any port, such as
    /// `https://example.com`. Behind a trusted proxy, they come from the proxy's forwarded headers.
    pub fn origin(&self) -> String {
        origin(self.headers(), self.uri())
    }

    /// The host the request was made to, without its port, such as `example.com`. Behind a trusted
    /// proxy, it comes from the proxy's forwarded headers.
    pub fn host(&self) -> String {
        crate::http::middleware::hosts::host_of(&self.origin()).to_owned()
    }

    /// Whether the request was made over HTTPS. Behind a trusted proxy, the proxy's forwarded
    /// headers decide.
    pub fn is_secure(&self) -> bool {
        self.origin().starts_with("https://")
    }

    /// The full URL with the given query parameters added, replacing any parameters with the same
    /// names. Use it for links that change one parameter of the current page:
    ///
    /// ```
    /// # fn link(request: &laravel::http::Request) {
    /// let sorted_by_name = request.full_url_with_query([("sort", "name")]);
    /// # }
    /// ```
    ///
    /// Replacing a list parameter such as `tags` also removes `tags[]` and `tags[0]`.
    pub fn full_url_with_query<I, K, V>(&self, query: I) -> String
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: fmt::Display,
    {
        let added: Vec<(String, String)> = query
            .into_iter()
            .map(|(key, value)| (key.into(), value.to_string()))
            .collect();
        let mut pairs = self.query_pairs();
        pairs.retain(|(key, _)| !added.iter().any(|(name, _)| is_param(key, name)));
        pairs.extend(added);

        self.url_with(&pairs)
    }

    /// The full URL without the given query parameters. Use it for links that clear part of the
    /// current page's query, such as the page number when a filter changes:
    ///
    /// ```
    /// # fn link(request: &laravel::http::Request) {
    /// let first_page = request.full_url_without_query(["page"]);
    /// # }
    /// ```
    pub fn full_url_without_query<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> String {
        let names: Vec<&str> = names.into_iter().collect();
        let mut pairs = self.query_pairs();
        pairs.retain(|(key, _)| !names.iter().any(|name| is_param(key, name)));

        self.url_with(&pairs)
    }

    fn query_pairs(&self) -> Vec<(String, String)> {
        self.uri()
            .query()
            .and_then(|query| serde_urlencoded::from_str(query).ok())
            .unwrap_or_default()
    }

    fn url_with(&self, pairs: &[(String, String)]) -> String {
        if pairs.is_empty() {
            self.url()
        } else {
            let query = serde_urlencoded::to_string(pairs).expect("string pairs are URL encodable");
            format!("{}?{query}", self.url())
        }
    }

    /// The value of a request header. When the header has several values, this returns the first.
    /// Returns `None` when the header is missing or its value isn't visible ASCII.
    pub fn header(&self, name: impl header::AsHeaderName) -> Option<&str> {
        self.parts.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// All request headers.
    pub const fn headers(&self) -> &HeaderMap {
        &self.parts.headers
    }

    /// All request headers, mutably, so you can change them for the rest of the request.
    pub const fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.parts.headers
    }

    /// The token from an `Authorization: Bearer` header, with the scheme matched in any letter
    /// case. Returns `None` when there's no such header or the token is empty.
    pub fn bearer_token(&self) -> Option<&str> {
        let (scheme, token) = self.header(header::AUTHORIZATION)?.split_once(' ')?;
        let token = token.trim_start();

        (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
    }

    /// The client's IP address. Behind a [trusted proxy](crate::http::MiddlewareConfig::trust_proxies),
    /// it's the address the proxy reports. Otherwise, it's the address of the peer the server is
    /// connected to.
    ///
    /// An IPv4 address stays IPv4, even when a server listening on `::` sees it as an IPv6 address
    /// such as `::ffff:203.0.113.5`. When the server doesn't know the peer, such as for a request
    /// built by hand, the address is `0.0.0.0`.
    pub fn ip(&self) -> IpAddr {
        client_ip(&self.parts.extensions)
    }

    /// The client's IPv4 address or IPv6 `/64` network for rate limiting.
    /// Use [`ip`](Self::ip) for the exact address.
    ///
    /// ```
    /// # use laravel::http::Request;
    /// # fn example(request: &Request) {
    /// let key = format!("uploads:{}", request.ip_network());
    /// # }
    /// ```
    pub fn ip_network(&self) -> String {
        ip_network(self.ip())
    }

    /// A cookie's value as the browser sent it. On routes in the `web` group, the value is already
    /// decrypted, and a value that fails to decrypt is `None`. Cookies you attach to a response
    /// don't change the values the request returns.
    pub fn cookie(&self, name: &str) -> Option<String> {
        laravel_core::cookie::parse(&self.parts.headers)
            .find(|cookie| cookie.name() == name)
            .map(|cookie| cookie.value().to_owned())
    }

    /// The application's encrypter.
    ///
    /// # Errors
    ///
    /// Fails when the application has no valid encryption key.
    pub fn encrypter(&self) -> Result<&Encrypter> {
        if let Some(encrypter) = self.encrypter.get() {
            return Ok(encrypter);
        }
        let encrypter = crate::crypt::of_request(&self.parts.extensions)?;
        Ok(self.encrypter.get_or_init(|| encrypter))
    }

    /// Whether the request's `X-Requested-With` header marks it as an `XMLHttpRequest`.
    pub fn ajax(&self) -> bool {
        self.header("x-requested-with") == Some("XMLHttpRequest")
    }

    /// Whether the browser is prefetching the page. A request is a prefetch when its `Purpose`,
    /// `Sec-Purpose`, or `X-Moz` header is `prefetch`, in any letter case. This includes
    /// prerender requests with `Sec-Purpose: prefetch;prerender`.
    pub fn prefetch(&self) -> bool {
        let sec_purpose = self.header("sec-purpose").and_then(|value| value.split(';').next());
        [sec_purpose, self.header("purpose"), self.header("x-moz")]
            .into_iter()
            .flatten()
            .any(|value| value.trim().eq_ignore_ascii_case("prefetch"))
    }

    /// Whether the most preferred type in the `Accept` header is JSON, such as `application/json`
    /// or `application/vnd.api+json`.
    pub fn wants_json(&self) -> bool {
        self.acceptable_types()
            .first()
            .is_some_and(|preferred| preferred.contains("/json") || preferred.contains("+json"))
    }

    /// The content types that the `Accept` header lists, lowercased and sorted by quality value
    /// with the most preferred first. Types that the header rules out with `q=0` are left out.
    pub fn acceptable_types(&self) -> Vec<String> {
        self.weighted(&header::ACCEPT)
    }

    /// The values of a header like `Accept`, lowercased and sorted by quality value, without the
    /// values that `q=0` rules out.
    fn weighted(&self, name: &header::HeaderName) -> Vec<String> {
        let mut values: Vec<(String, f32)> = self
            .parts
            .headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(|item| {
                let mut parts = item.split(';');
                let value = parts.next()?.trim().to_ascii_lowercase();
                let quality = parts
                    .filter_map(|parameter| parameter.trim().split_once('='))
                    .filter(|(name, _)| name.eq_ignore_ascii_case("q"))
                    .find_map(|(_, quality)| quality.trim().parse::<f32>().ok())
                    .unwrap_or(1.0);
                (!value.is_empty() && quality > 0.0).then_some((value, quality))
            })
            .collect();

        values.sort_by(|a, b| b.1.total_cmp(&a.1));
        values.into_iter().map(|(value, _)| value).collect()
    }

    /// Whether the client accepts any of the given content types. Each type may be a full type,
    /// such as `"text/csv"`, or a short name, such as `"csv"`. A request without an `Accept`
    /// header accepts anything.
    pub fn accepts(&self, types: &[&str]) -> bool {
        if !self.parts.headers.contains_key(header::ACCEPT) {
            return true;
        }

        self.acceptable_types().iter().any(|accept| {
            accept == "*/*" || accept == "*" || types.iter().any(|kind| matches_type(accept, &full_type(kind)))
        })
    }

    /// The type that the client's `Accept` header prefers among the given content types. Use it
    /// to respond in the format the client asks for, such as Markdown for an agent:
    ///
    /// ```no_run
    /// # fn markdown() -> String { String::new() }
    /// # async fn page(request: laravel::http::Request) -> laravel::Result<laravel::http::Response> {
    /// use laravel::http::{IntoResponse, Response};
    ///
    /// match request.prefers(&["text/html", "text/markdown"]) {
    ///     Some("text/markdown") => Ok(markdown().with_header("content-type", "text/markdown")),
    ///     _ => Ok(Response::new(laravel::view::view("page", ()))),
    /// }
    /// # }
    /// ```
    ///
    /// A type may be a short name, such as `"json"`. A client that asks for a more specific
    /// version of a type, such as `application/vnd.api+json` for `"json"`, prefers that type. A
    /// client whose most preferred type is `*/*` prefers the first type you list. Returns `None`
    /// when the client accepts none of the types or sent no `Accept` header.
    pub fn prefers<'a>(&self, types: &[&'a str]) -> Option<&'a str> {
        self.acceptable_types().iter().find_map(|accept| {
            if accept == "*/*" || accept == "*" {
                return types.first().copied();
            }
            types
                .iter()
                .find(|kind| {
                    let kind = full_type(kind);
                    matches_type(accept, &kind) || matches_type(&kind, accept)
                })
                .copied()
        })
    }

    /// The language that the `Accept-Language` header prefers among the application's languages:
    /// `APP_LOCALE` and the languages with a translation file in `lang`. Pass it to
    /// [`lang::set_locale`](crate::lang::set_locale) to answer each visitor in their language:
    ///
    /// ```no_run
    /// use laravel::http::{Next, Request, Response, middleware};
    /// use laravel::lang;
    ///
    /// #[middleware]
    /// pub async fn localize(request: Request, next: Next) -> Response {
    ///     lang::set_locale(request.preferred_locale());
    ///
    ///     next.run(request).await
    /// }
    /// ```
    ///
    /// A header language with a region, such as `es-MX`, matches the application's `es`, and
    /// `pt` matches the application's `pt_BR`. Returns `APP_LOCALE` when the header prefers none
    /// of the application's languages, or when the request has no `Accept-Language` header.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    #[must_use]
    pub fn preferred_locale(&self) -> String {
        let context = crate::context::Context::expect("Request::preferred_locale");

        crate::lang::negotiate(&context, &self.weighted(&header::ACCEPT_LANGUAGE))
    }

    pub(crate) fn shared_config(&self) -> Arc<Config> {
        config_of(&self.parts.extensions)
    }

    /// The request's ID, which every log line written while handling the request carries. Returns
    /// `None` for a request that didn't pass through the application, such as one built by hand.
    /// To learn where the ID comes from, check out [`RequestId`](crate::http::RequestId).
    pub fn id(&self) -> Option<&str> {
        if let Some(id) = self.extension::<super::RequestId>() {
            return Some(id.as_str());
        }
        self.id
            .get_or_init(|| crate::context::Context::current().and_then(|context| context.request()?.id_header()))
            .as_ref()
            .and_then(|value| value.to_str().ok())
    }

    /// A value from the request extensions by its type, such as one an earlier middleware added.
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.parts.extensions.get()
    }

    /// The request extensions, to add values that later middleware and the handler can read.
    pub const fn extensions_mut(&mut self) -> &mut http::Extensions {
        &mut self.parts.extensions
    }

    /// The body exactly as the client sent it. Use it to check a signature computed over the
    /// original bytes, or to read a body that isn't a form or JSON:
    ///
    /// ```no_run
    /// # fn verify(payload: &[u8], signature: &str) -> laravel::Result<()> { Ok(()) }
    /// use laravel::OrAbort;
    ///
    /// async fn stripe_webhook(request: laravel::http::Request) -> laravel::Result<&'static str> {
    ///     let signature = request.header("stripe-signature").or_abort(400)?;
    ///     verify(request.content().or_abort(400)?, signature)?;
    ///
    ///     Ok("received")
    /// }
    /// ```
    ///
    /// Like the input, the body is read before a handler runs, and in middleware once the
    /// middleware calls [`load_input`](Self::load_input). Until then, `content` returns `None`.
    /// It also returns `None` for a multipart body, because a multipart form's files are written
    /// to disk rather than kept in memory.
    pub const fn content(&self) -> Option<&Bytes> {
        match &self.loaded {
            Some(Loaded::Bytes { bytes, .. }) => Some(bytes),
            Some(Loaded::Multipart { .. }) | None => None,
        }
    }

    /// The body as JSON, whatever its shape, with the request's input transforms applied.
    /// Reuses an already-materialized JSON object tree when available; otherwise parses once into
    /// a temporary [`InputValue`] so callers like `Json<T>` never hold two copies in memory.
    pub(crate) fn json_body(&self) -> Result<JsonBody<'_>> {
        let (bytes, kind) = match &self.loaded {
            Some(Loaded::Bytes { bytes, kind, .. }) => (bytes, *kind),
            Some(Loaded::Multipart { .. }) => {
                return Err(crate::abort_with(
                    StatusCode::BAD_REQUEST,
                    "A multipart body isn't JSON.",
                ));
            }
            None => {
                return Err(crate::error::fail(
                    "the body hasn't been read: call `load_input` first in a middleware",
                ));
            }
        };

        let transforms = Transforms::of(&self.parts.extensions);
        if kind == BodyKind::Json
            && let Some(input) = &self.input
            && (input.get().is_some() || transforms.is_some_and(Transforms::has_object_transforms))
        {
            return Ok(JsonBody::Object(self.input_tree()));
        }

        let max_key_bytes = limits::max_json_key_bytes(&self.parts.extensions);
        let (mut value, _) = parse_json_body(bytes, max_key_bytes)?;
        if let Some(transforms) = transforms {
            transforms.apply_value(&mut value);
        }

        Ok(JsonBody::Value(value))
    }

    /// All body input, including uploaded files. For a JSON object or URL-encoded form body, parses
    /// on first access and caches the resulting tree.
    pub(crate) fn input_tree(&self) -> &InputObject {
        let Some(input) = &self.input else { return &NO_INPUT };
        body_object(input, self.loaded.as_ref(), Transforms::of(&self.parts.extensions))
    }

    /// Whether any uploaded files were inserted into this request's input tree.
    pub(crate) const fn has_files(&self) -> bool {
        self.has_files
    }

    /// The exact segment paths where an upload collided with another value or upload.
    pub(crate) fn conflicts(&self) -> &[Vec<String>] {
        &self.conflicts
    }

    /// All non-file body input, as an [`InputObject`], for unvalidated [`parse`](Self::parse).
    pub(crate) fn non_file_input(&self) -> InputObject {
        input::without_files(self.input_tree())
    }

    /// Reads a top-level string field without materializing the full JSON or form input tree when
    /// possible.
    pub(crate) fn top_level_string(&self, name: &str) -> Option<String> {
        top_level_body_string(
            self.input.as_ref()?,
            self.loaded.as_ref(),
            name,
            Transforms::of(&self.parts.extensions),
        )
    }

    /// A body input value by its dot-notation path.
    pub(crate) fn input(&self, path: &str) -> Option<&InputValue> {
        input::get_input(self.input_tree(), path)
    }

    /// The last value of a raw query parameter by exact key name.
    pub(crate) fn query_param(&self, name: &str) -> Option<String> {
        self.query_pairs()
            .into_iter()
            .rfind(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// The query string's parameters alone, with the request's input transforms applied.
    pub(crate) fn query_input(&self) -> InputObject {
        let mut query = self.uri().query().map(input::parse_form).unwrap_or_default();
        if let Some(transforms) = Transforms::of(&self.parts.extensions) {
            transforms.apply_input(&mut query);
        }
        query
    }
}

impl<S: Send + Sync> FromRequest<S> for Request {
    type Rejection = Error;

    async fn from_request(request: http::Request<Body>, _state: &S) -> Result<Self> {
        let mut request = Self::from_http(request);
        request.load_input().await?;
        Ok(request)
    }
}

fn form_input_from_object(object: &InputObject, passwords: &[Vec<String>]) -> Map<String, Value> {
    let mut input = input::to_bounded_json_map(object, input::MAX_OLD_INPUT_BYTES, input::MAX_OLD_INPUT_UNITS);
    for path in passwords {
        input::forget_segments(&mut input, path);
    }
    input
}

fn bytes_starts_with_object(bytes: &[u8]) -> bool {
    bytes.iter().find(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n')) == Some(&b'{')
}

/// Validates a JSON body's UTF-8, syntax, nesting depth, and cumulative key-byte budget without
/// allocating an [`InputValue`] tree.
fn validate_json_body(bytes: &[u8], max_key_bytes: Option<usize>) -> Result<usize> {
    let text = std::str::from_utf8(bytes).map_err(|error| input::invalid_json(&error))?;
    let raw: &serde_json::value::RawValue = serde_json::from_str(text).map_err(|error| input::invalid_json(&error))?;
    input::validate_raw_json(raw, max_key_bytes)
}

fn body_object<'a>(
    input: &'a OnceLock<InputObject>,
    loaded: Option<&Loaded>,
    transforms: Option<&Transforms>,
) -> &'a InputObject {
    if let Some(object) = input.get() {
        return object;
    }
    let Some(Loaded::Bytes { bytes, kind, .. }) = loaded else {
        unreachable!("multipart input is built while reading the body")
    };
    // Application transforms can read request state. Run them outside the cell's initialization lock.
    let object = materialize_body(bytes, *kind, transforms);
    input.get_or_init(|| object)
}

/// Materializes a previously validated JSON object or URL-encoded form body into an
/// [`InputObject`] with transforms.
fn materialize_body(bytes: &[u8], kind: BodyKind, transforms: Option<&Transforms>) -> InputObject {
    let mut object = if kind == BodyKind::Form {
        input::parse_form_body(bytes)
    } else {
        let Ok((value, _)) = parse_json_body(bytes, None) else {
            return InputObject::new();
        };
        let Some(object) = value.into_object() else {
            return InputObject::new();
        };
        object
    };
    if let Some(transforms) = transforms {
        transforms.apply_input(&mut object);
    }
    object
}

fn top_level_body_string(
    input: &OnceLock<InputObject>,
    loaded: Option<&Loaded>,
    name: &str,
    transforms: Option<&Transforms>,
) -> Option<String> {
    if input.get().is_some() || transforms.is_some_and(Transforms::has_object_transforms) {
        return body_object(input, loaded, transforms)
            .get(name)
            .and_then(InputValue::as_str)
            .map(str::to_owned);
    }
    let Some(Loaded::Bytes { bytes, kind, .. }) = loaded else {
        unreachable!()
    };
    let value = if *kind == BodyKind::Form {
        input::top_level_form_string(bytes, name)?
    } else {
        input::extract_top_level_string(std::str::from_utf8(bytes).ok()?, name)?
    };
    match transforms {
        Some(transforms) => transforms.apply_top_level_string(name, value),
        None => Some(value),
    }
}

/// Parses a JSON body into an [`InputValue`], keeping exact raw number text via `serde_json::value::RawValue`.
fn parse_json_body(bytes: &[u8], max_key_bytes: Option<usize>) -> Result<(InputValue, usize)> {
    let text = std::str::from_utf8(bytes).map_err(|error| input::invalid_json(&error))?;
    let raw: &serde_json::value::RawValue = serde_json::from_str(text).map_err(|error| input::invalid_json(&error))?;
    input::from_raw_json(raw, max_key_bytes)
}

async fn read_body(body: Body, limit: usize) -> std::result::Result<Bytes, axum::Error> {
    let mut body = http_body_util::Limited::new(body, limit);
    let mut first: Option<Bytes> = None;
    let mut combined: Option<bytes::BytesMut> = None;
    while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
        if let Ok(data) = frame.map_err(axum::Error::new)?.into_data() {
            if data.is_empty() {
                continue;
            }
            if let Some(buf) = combined.as_mut() {
                buf.extend_from_slice(&data);
            } else if let Some(prev) = first.take() {
                let mut buf = bytes::BytesMut::with_capacity(prev.len() + data.len());
                buf.extend_from_slice(&prev);
                buf.extend_from_slice(&data);
                combined = Some(buf);
            } else {
                first = Some(data);
            }
        }
    }

    Ok(combined.map_or_else(|| first.unwrap_or_default(), bytes::BytesMut::freeze))
}

pub(crate) fn is_over_limit(error: &(dyn StdError + 'static)) -> bool {
    std::iter::successors(Some(error), |&error| error.source()).any(<dyn StdError>::is::<LengthLimitError>)
}

#[derive(Debug)]
pub struct BodyTimedOut;

impl fmt::Display for BodyTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the request body stopped arriving")
    }
}

impl StdError for BodyTimedOut {}

pub(crate) fn is_timed_out(error: &(dyn StdError + 'static)) -> bool {
    std::iter::successors(Some(error), |&error| error.source()).any(<dyn StdError>::is::<BodyTimedOut>)
}

pub(crate) fn body_timed_out() -> Error {
    crate::abort_with(StatusCode::REQUEST_TIMEOUT, "The request body took too long to arrive.")
}

pub(crate) async fn within_body_timeout<T>(
    timeout: std::time::Duration,
    read: impl Future<Output = Result<T>>,
) -> Result<T> {
    if timeout.is_zero() {
        return read.await;
    }

    tokio::time::timeout(timeout, read)
        .await
        .unwrap_or_else(|_| Err(body_timed_out()))
}

fn is_param(key: &str, name: &str) -> bool {
    key == name || key.strip_prefix(name).is_some_and(|rest| rest.starts_with('['))
}

fn full_type(kind: &str) -> String {
    if kind.contains('/') {
        kind.to_ascii_lowercase()
    } else {
        mime_guess::from_ext(kind).first_raw().unwrap_or(kind).to_owned()
    }
}

fn matches_type(accept: &str, kind: &str) -> bool {
    if accept == kind {
        return true;
    }
    let (accept_type, accept_subtype) = accept.split_once('/').unwrap_or((accept, ""));
    let (kind_type, kind_subtype) = kind.split_once('/').unwrap_or((kind, ""));

    accept_type == kind_type && (accept_subtype == "*" || kind_subtype.ends_with(&format!("+{accept_subtype}")))
}

/// The scheme and host a request was made to, such as `https://example.com`.
///
/// Behind a chain of proxies, the `X-Forwarded-*` headers list one value for each hop, and the
/// first value is the one the client used. The kernel has already removed the headers of
/// untrusted proxies.
///
/// This function skips a malformed host and falls back to the next header or to the URI's
/// authority. Otherwise, a host such as `example.com:@evil.com` would pass for `example.com` in
/// [`TrustHosts`](crate::http::middleware::TrustHosts), while every URL built from it pointed at
/// `evil.com`.
pub fn origin(headers: &HeaderMap, uri: &Uri) -> String {
    lazy_origin(headers, uri).into_string()
}

/// The scheme and host a request was made to, without allocating `scheme://host` until needed.
pub fn lazy_origin(headers: &HeaderMap, uri: &Uri) -> LazyOrigin {
    const X_FORWARDED_PROTO: header::HeaderName = header::HeaderName::from_static("x-forwarded-proto");
    const X_FORWARDED_HOST: header::HeaderName = header::HeaderName::from_static("x-forwarded-host");

    let first_forwarded = |name| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };

    let scheme = first_forwarded(X_FORWARDED_PROTO)
        .filter(|scheme| scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        .or_else(|| uri.scheme_str())
        .unwrap_or("http");

    if let Some(forwarded_host) = first_forwarded(X_FORWARDED_HOST).filter(|host| is_valid_host(host)) {
        return LazyOrigin::from_owned_host(scheme, forwarded_host.to_owned());
    }

    if let Some(host_header) = headers.get(header::HOST)
        && host_header.to_str().is_ok_and(is_valid_host)
    {
        return LazyOrigin::from_header_host(scheme, host_header.clone());
    }

    if uri
        .authority()
        .map(http::uri::Authority::as_str)
        .is_some_and(is_valid_host)
    {
        return LazyOrigin::from_uri_host(scheme, uri.clone());
    }

    LazyOrigin::from_static_host(scheme, "localhost")
}

fn is_valid_host(value: &str) -> bool {
    let (host, port) = match value.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((ip, port)) => {
                if ip.parse::<std::net::Ipv6Addr>().is_err() {
                    return false;
                }
                (None, port)
            }
            None => return false,
        },
        None => value
            .rfind(':')
            .map_or((Some(value), ""), |colon| (Some(&value[..colon]), &value[colon..])),
    };

    let host_is_valid = host.is_none_or(|host| {
        !host.is_empty()
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    });
    let port_is_valid = port.is_empty()
        || port.strip_prefix(':').is_some_and(|digits| {
            !digits.is_empty() && digits.len() <= 5 && digits.bytes().all(|byte| byte.is_ascii_digit())
        });

    host_is_valid && port_is_valid
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::name("example.com", true)]
    #[case::name_and_port("example.com:8443", true)]
    #[case::ipv4("10.0.0.5:8000", true)]
    #[case::ipv6("[::1]:8000", true)]
    #[case::user_info("example.com:@evil.com", false)]
    #[case::user_info_without_port("example.com@evil.com", false)]
    #[case::path("example.com/evil", false)]
    #[case::port_not_numeric("example.com:abc", false)]
    #[case::empty_port("example.com:", false)]
    #[case::empty("", false)]
    #[case::bad_ipv6("[evil.com]", false)]
    fn hosts_are_validated(#[case] host: &str, #[case] valid: bool) {
        assert_eq!(is_valid_host(host), valid);
    }

    #[test]
    fn the_root_skips_malformed_hosts_and_schemes() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "example.com:@evil.com".parse().unwrap());
        headers.insert("x-forwarded-proto", "javascript".parse().unwrap());

        assert_eq!(origin(&headers, &Uri::from_static("/")), "http://localhost");
    }

    #[tokio::test]
    async fn unreadable_bodies_are_bad_requests() {
        let stream = futures_util::stream::iter([Err::<bytes::Bytes, _>(std::io::Error::other("connection reset"))]);
        let request = http::Request::post("/").body(Body::from_stream(stream)).unwrap();

        let error = Request::from_request(request, &()).await.unwrap_err();

        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
    }

    fn request_with_body() -> Request {
        Request::from_http(
            http::Request::post("/?name=Taylor")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"bio":"Hi"}"#))
                .unwrap(),
        )
    }

    fn exclaim(input: &mut Map<String, Value>) {
        for value in input.values_mut() {
            if let Value::String(string) = value {
                string.push('!');
            }
        }
    }

    #[tokio::test]
    async fn transforms_apply_to_query_and_body_separately() {
        let mut request = request_with_body();
        request.transform_input(exclaim);
        let query = request.query_input();
        assert_eq!(
            input::get_input(&query, "name").and_then(InputValue::as_str),
            Some("Taylor!")
        );
        assert_eq!(request.input("name"), None);

        request.load_input().await.unwrap();
        assert_eq!(request.input("name"), None);
        assert_eq!(request.input("bio").and_then(InputValue::as_str), Some("Hi!"));
    }

    #[tokio::test]
    async fn transforms_apply_once_as_the_request_passes_through_middleware() {
        let mut request = request_with_body();
        request.transform_input(exclaim);

        let mut request = Request::from_http(Request::from_http(request.into_http()).into_http());
        request.load_input().await.unwrap();

        let query = request.query_input();
        assert_eq!(
            input::get_input(&query, "name").and_then(InputValue::as_str),
            Some("Taylor!")
        );
        assert_eq!(request.input("bio").and_then(InputValue::as_str), Some("Hi!"));
    }

    #[test]
    fn root_uses_the_first_forwarded_values() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", "https, http".parse().unwrap());
        headers.insert("x-forwarded-host", "example.com, internal".parse().unwrap());

        assert_eq!(origin(&headers, &Uri::from_static("/")), "https://example.com");
    }

    struct Read {
        bytes: Vec<u8>,
        held: Arc<AtomicUsize>,
    }

    impl AsRef<[u8]> for Read {
        fn as_ref(&self) -> &[u8] {
            &self.bytes
        }
    }

    impl Drop for Read {
        fn drop(&mut self) {
            self.held.fetch_sub(self.bytes.capacity(), Ordering::SeqCst);
        }
    }

    fn sent_a_byte_per_read(content_type: &str, body: String, most_held: &Arc<AtomicUsize>) -> Request {
        let held = Arc::new(AtomicUsize::new(0));
        let most_held = Arc::clone(most_held);
        let reads = body.into_bytes().into_iter().map(move |byte| {
            let mut bytes = Vec::with_capacity(8 * 1024);
            bytes.push(byte);
            let size = bytes.capacity();
            most_held.fetch_max(held.fetch_add(size, Ordering::SeqCst) + size, Ordering::SeqCst);
            let read = Read {
                bytes,
                held: Arc::clone(&held),
            };
            Ok::<_, std::convert::Infallible>(Bytes::from_owner(read).slice(..1))
        });

        Request::from_http(
            http::Request::post("/")
                .header("content-type", content_type)
                .body(Body::from_stream(futures_util::stream::iter(reads)))
                .unwrap(),
        )
    }

    #[rstest]
    #[case::form("application/x-www-form-urlencoded", format!("name={}", "x".repeat(4096)))]
    #[case::multipart(
        "multipart/form-data; boundary=b",
        format!("--b\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\n{}\r\n--b--\r\n", "x".repeat(4096))
    )]
    #[tokio::test]
    async fn a_body_sent_a_byte_at_a_time_holds_only_its_bytes(#[case] content_type: &str, #[case] body: String) {
        let most_held = Arc::new(AtomicUsize::new(0));
        let mut request = sent_a_byte_per_read(content_type, body, &most_held);

        request.peek_field("_method").await.unwrap();
        request.load_input().await.unwrap();

        assert_eq!(
            request.input("name").and_then(InputValue::as_str).map(str::len),
            Some(4096)
        );
        let most_held = most_held.load(Ordering::SeqCst);
        assert!(
            most_held < 1 << 20,
            "4 KB sent a byte per read held {} MB of read buffers",
            most_held >> 20
        );
    }
}
