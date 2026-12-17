//! The items behind `laravel::errors`. The `laravel-rust` package re-exports them and documents
//! the module.

mod boundary;
mod input;
mod page;
#[doc(hidden)]
pub use laravel_core::errors::{panic, report};

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use axum::response::{Html, IntoResponse, Response};
use http::{HeaderMap, HeaderName};
use serde_json::{Value, json};

use self::report::PendingError;
use crate::error::{Error, ErrorInternals as _};
use crate::http::{IntoStatusCode, Request, StatusCode};
use crate::rate_limit::TooManyAttempts;
use crate::rate_limit::TooManyAttemptsInternals as _;
use crate::session::TokenMismatch;

#[cfg(feature = "inertia")]
pub(crate) use self::boundary::RenderRequest;
#[doc(hidden)]
pub use self::boundary::ResponseBoundary;
pub use laravel_core::error::Frame;
pub use laravel_core::errors::public_message;

/// Give an error type a response status with `#[status(..)]`, or give each variant of an enum its
/// own status. When `?` converts an error of the type, the error responds with that status, as
/// with [`Errors::status`]. A status set with [`Errors::status`] takes precedence.
///
/// ```
/// use laravel::errors::Status;
///
/// #[derive(Debug, thiserror::Error, Status)]
/// #[error("This time slot is already booked")]
/// #[status(409)]
/// pub struct BookingConflict;
///
/// #[derive(Debug, thiserror::Error, Status)]
/// pub enum PaymentError {
///     #[error("The card was declined: {reason}")]
///     #[status(402)]
///     Declined { reason: String },
///
///     #[error("The amount {0} is below the minimum")]
///     #[status(422)]
///     BelowMinimum(u64),
///
///     // No status, so a `500`...
///     #[error("the payment provider failed")]
///     Provider,
/// }
/// ```
///
/// On an enum, a `#[status(..)]` on the type applies to the variants that don't set their own. The
/// status is a number or a [`StatusCode`]. The derive doesn't support generic types.
///
/// A number that isn't a valid status code fails to compile:
///
/// ```compile_fail
/// #[derive(Debug, laravel::errors::Status)]
/// #[status(42)]
/// struct NotAStatus;
/// ```
pub use laravel_rust_macros::Status;

pub use self::report::__Status;
use self::report::{Find, Matches, Report};
#[doc(hidden)]
pub use self::report::{RecordReports, Reporter};

type Renderer = Arc<dyn Fn(&Error, &Request, StatusCode) -> Option<Response> + Send + Sync>;
type Responder = Arc<dyn Fn(crate::http::Response, &Error, &Request) -> crate::http::Response + Send + Sync>;

/// How the application reports and renders errors. You configure it with
/// [`ApplicationBuilder::with_errors`](crate::foundation::ApplicationBuilder::with_errors),
/// and service providers configure it with
/// [`Registrar::errors`](crate::container::Registrar::errors).
///
/// Later registrations take precedence. The application's registrations run after every
/// provider's, so they replace a package's status or renderer for a type.
///
/// By default, the error handler logs server errors. Errors render as JSON for requests that
/// expect JSON, and as an HTML page otherwise, with full details when `APP_DEBUG` is on.
///
/// ```
/// use laravel::errors::Errors;
/// use laravel::http::{IntoResponse, StatusCode};
///
/// #[derive(Debug)]
/// struct PaymentFailed;
///
/// impl std::fmt::Display for PaymentFailed {
///     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
///         f.write_str("The payment failed")
///     }
/// }
///
/// impl std::error::Error for PaymentFailed {}
///
/// fn configure(errors: &mut Errors) {
///     errors
///         .status::<PaymentFailed>(StatusCode::PAYMENT_REQUIRED)
///         .render(|_: &PaymentFailed, _request, status| {
///             Some((status, "Please update your card"))
///         });
/// }
/// ```
#[derive(Clone)]
pub struct Errors {
    statuses: Vec<(Find, StatusCode)>,
    renderers: Vec<Renderer>,
    reporters: Vec<Report>,
    ignored: Vec<Matches>,
    responders: Vec<Responder>,
    dont_flash: Vec<String>,
    capture_backtraces: bool,
}

impl Errors {
    /// The handler without the framework's own renderers, which [`Default`] adds.
    pub(crate) fn bare() -> Self {
        let mut errors = Self {
            statuses: Vec::new(),
            renderers: Vec::new(),
            reporters: Vec::new(),
            ignored: Vec::new(),
            responders: Vec::new(),
            dont_flash: Vec::new(),
            capture_backtraces: false,
        };
        errors.respond(|mut response, error, _request| {
            if let Some(limited) = error.downcast_ref::<TooManyAttempts>() {
                append_missing(&limited.headers(), response.headers_mut(), &[]);
            }
            if error.is::<TokenMismatch>() && !response.headers().contains_key("x-csrf-error") {
                response = response.with_header("x-csrf-error", "token-mismatch");
            }
            response
        });
        errors
    }

    /// Render errors with a function that looks at any error, as the framework's own renderers do.
    pub(crate) fn render_any(
        &mut self,
        renderer: impl Fn(&Error, &Request, StatusCode) -> Option<Response> + Send + Sync + 'static,
    ) {
        self.renderers.push(Arc::new(renderer));
    }
}

impl Errors {
    /// Respond to errors of a type with a status, as a number or a [`StatusCode`], when `?`
    /// converts them. A status given when the error is created, such as with [`Error::new`], takes
    /// precedence. Errors with a client status, such as a `402`, are expected outcomes. Laravel
    /// doesn't report them, and they never get the debug page.
    ///
    /// ```
    /// # use laravel::errors::Errors;
    /// # #[derive(Debug)] struct PaymentFailed;
    /// # impl std::fmt::Display for PaymentFailed {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("The payment failed") }
    /// # }
    /// # impl std::error::Error for PaymentFailed {}
    /// fn configure(errors: &mut Errors) {
    ///     errors.status::<PaymentFailed>(402);
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a valid status code.
    #[track_caller]
    pub fn status<E: StdError + Send + Sync + 'static>(&mut self, status: impl IntoStatusCode) -> &mut Self {
        let status = status.into_status_code();
        self.statuses.push((
            |error| {
                error
                    .downcast_ref::<E>()
                    .map(|error| error as &(dyn StdError + 'static))
            },
            status,
        ));
        self
    }

    /// Render errors of a type with the given function, instead of the default rendering. The
    /// function receives the error, the request, and the error's status. It returns a response, or
    /// `None` to fall back to the next renderer for the type and then to the default rendering.
    ///
    /// The error handler sends the response as it is, so give the response the status, and
    /// render JSON when the request [expects it](Request::expects_json). If your application uses
    /// Inertia, render a page with `request.inertia()?.render(..)`.
    ///
    /// ```
    /// # use laravel::errors::Errors;
    /// # use laravel::http::{IntoResponse, Json};
    /// # #[derive(Debug)] struct CardDeclined;
    /// # impl std::fmt::Display for CardDeclined {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Your card was declined") }
    /// # }
    /// # impl std::error::Error for CardDeclined {}
    /// fn configure(errors: &mut Errors) {
    ///     errors.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
    ///         if request.expects_json() {
    ///             let body = Json(serde_json::json!({ "message": error.to_string() }));
    ///
    ///             return Some((status, body).into_response());
    ///         }
    ///
    ///         Some((status, "Please use another card").into_response())
    ///     });
    /// }
    /// ```
    ///
    /// The error handler tries the renderers registered later first, so the application's
    /// renderers replace a package's.
    pub fn render<E, R>(
        &mut self,
        render: impl Fn(&E, &Request, StatusCode) -> Option<R> + Send + Sync + 'static,
    ) -> &mut Self
    where
        E: StdError + Send + Sync + 'static,
        R: crate::http::IntoResponse,
    {
        self.renderers.push(Arc::new(move |error, request, status| {
            render(error.downcast_ref::<E>()?, request, status).map(|response| response.into_response().into_http())
        }));
        self
    }

    /// Report errors of a type with the given function, such as to an error tracker, in addition to
    /// logging them. The function receives only failures, which are errors with a `5xx` status.
    /// Errors with a client status, such as a `404`, are expected outcomes, so Laravel doesn't
    /// report them.
    ///
    /// A reporter that panics doesn't stop the request. The error handler logs the panic
    /// and still sends the error response.
    pub fn report<E: StdError + Send + Sync + 'static>(
        &mut self,
        report: impl Fn(&E) + Send + Sync + 'static,
    ) -> &mut Self {
        self.reporters.push(Arc::new(move |error| {
            if let Some(error) = error.downcast_ref::<E>() {
                report(error);
            }
        }));
        self
    }

    /// Report every failure with the given function, whatever the error's type. As with
    /// [`report`](Self::report), a reporter that panics doesn't stop the request.
    ///
    /// Laravel also logs failures at the `error` level, with the request's context. A `tracing`
    /// layer added with [`with_logging`](crate::foundation::ApplicationBuilder::with_logging), such
    /// as Sentry's, therefore receives them without a reporter.
    pub fn report_all(&mut self, report: impl Fn(&Error) + Send + Sync + 'static) -> &mut Self {
        self.reporters.push(Arc::new(report));
        self
    }

    /// Never report errors of a type. The error handler neither logs them nor passes them to
    /// the reporters, but they still render as usual.
    pub fn dont_report<E: StdError + Send + Sync + 'static>(&mut self) -> &mut Self {
        self.ignored.push(Error::is::<E>);
        self
    }

    /// Never flash these input fields, named by dot-notation path, as old input. Laravel never
    /// flashes `password`, `password_confirmation`, or `current_password` either. The list applies
    /// when an invalid browser form redirects back, and to
    /// [`Redirect::with_input`](crate::http::Redirect::with_input).
    ///
    /// ```
    /// # use laravel::errors::Errors;
    /// fn configure(errors: &mut Errors) {
    ///     errors.dont_flash(["ssn", "card.cvc"]);
    /// }
    /// ```
    pub fn dont_flash<I, S>(&mut self, fields: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.dont_flash.extend(fields.into_iter().map(Into::into));
        self
    }

    /// Adjust every rendered error response, such as to render error pages with Inertia. The
    /// function receives the response, the error, and the request, and returns the response to
    /// send. The functions run in the order you register them, and each receives the previous
    /// function's response.
    ///
    /// ```
    /// # use laravel::errors::Errors;
    /// fn configure(errors: &mut Errors) {
    ///     errors.respond(|response, _error, _request| {
    ///         response.with_header("cache-control", "no-store")
    ///     });
    /// }
    /// ```
    pub fn respond(
        &mut self,
        respond: impl Fn(crate::http::Response, &Error, &Request) -> crate::http::Response + Send + Sync + 'static,
    ) -> &mut Self {
        self.responders.push(Arc::new(respond));
        self
    }

    /// Capture unresolved backtraces for server errors (`5xx`) and panics even when `APP_DEBUG` is
    /// off, so error reporters can inspect structured stack traces with [`Error::frames`].
    ///
    /// Expected client errors (`4xx`, such as `abort(404)`) never capture a backtrace, and symbols
    /// are resolved lazily only when `Error::frames()` is called.
    ///
    /// ```
    /// # use laravel::errors::Errors;
    /// fn configure(errors: &mut Errors) {
    ///     errors.capture_backtraces(true);
    /// }
    /// ```
    pub fn capture_backtraces(&mut self, enabled: bool) -> &mut Self {
        self.capture_backtraces = enabled;
        self
    }
}

impl fmt::Debug for Errors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Errors")
            .field("statuses", &self.statuses.len())
            .field("renderers", &self.renderers.len())
            .field("reporters", &self.reporters.len())
            .field("ignored", &self.ignored.len())
            .field("responders", &self.responders.len())
            .field("dont_flash", &self.dont_flash)
            .field("capture_backtraces", &self.capture_backtraces)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct ErrorHandler {
    errors: Errors,
    reporter: Arc<Reporter>,
    debug: bool,
}

impl ErrorHandler {
    pub fn new(mut errors: Errors, config: &crate::config::Config) -> Self {
        let reporter = Reporter::new(
            std::mem::take(&mut errors.statuses),
            std::mem::take(&mut errors.ignored),
            std::mem::take(&mut errors.reporters),
            errors.capture_backtraces,
        );

        Self {
            errors,
            reporter: Arc::new(reporter),
            debug: config.app.debug,
        }
    }

    /// The part of the handler that reports errors, which the context shares.
    pub fn reporter(&self) -> &Arc<Reporter> {
        &self.reporter
    }

    pub(crate) fn dont_flash(&self) -> &[String] {
        &self.errors.dont_flash
    }

    pub(crate) fn respond(&self, error: Error, request: &Request) -> Response {
        let (status, cause) = self.reporter.status_of(&error);
        record_status(status);
        let reported = self.reporter.report_with(&error, status, false);

        let rendered = self
            .errors
            .renderers
            .iter()
            .rev()
            .find_map(|render| render(&error, request, status));
        let mut response = match rendered {
            Some(mut rendered) => match rendered.extensions_mut().remove::<PendingError>() {
                Some(PendingError(failed)) => self.render_failed_renderer(&failed, request),
                None => rendered,
            },
            None => self.render(&error, status, cause, request),
        };

        if let Some(headers) = error.headers() {
            append_missing(headers, response.headers_mut(), &[]);
        }

        let mut response = self
            .errors
            .responders
            .iter()
            .fold(crate::http::Response::from_http(response), |response, respond| {
                respond(response, &error, request)
            })
            .into_http();

        response.extensions_mut().insert(Handled {
            error: Arc::new(error),
            reported,
        });
        response
    }

    pub(super) fn render_failed_renderer(&self, failed: &Error, request: &Request) -> Response {
        let (status, cause) = self.reporter.status_of(failed);
        record_status(status);
        self.reporter.report_with(failed, status, false);

        self.render(failed, status, cause, request)
    }

    pub(crate) fn render_panic(&self, panic: Error, request: &Request) -> Response {
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        let reported = self.reporter.report_with(&panic, status, false);

        let mut response = if self.debug {
            (status, axum::Json(json!({ "message": panic.to_string() }))).into_response()
        } else if request.expects_json() {
            (status, axum::Json(json!({ "message": "Server Error" }))).into_response()
        } else {
            (status, Html(page::simple(status, "Server Error"))).into_response()
        };
        response.extensions_mut().insert(Handled {
            error: Arc::new(panic),
            reported,
        });
        response
    }

    fn render(
        &self,
        error: &Error,
        status: StatusCode,
        cause: Option<&(dyn StdError + 'static)>,
        request: &Request,
    ) -> Response {
        let is_failure = status.is_server_error();
        let message = Reporter::public_message_for(error, status, cause, self.debug);

        if request.expects_json() {
            let mut body = json!({ "message": message });

            if self.debug && is_failure {
                body["error"] = Value::from(error.type_name());
                if let Some((file, line)) = origin(error) {
                    body["file"] = Value::from(file);
                    body["line"] = Value::from(line);
                }
                body["causes"] = error
                    .chain()
                    .skip(1)
                    .map(|cause| Value::from(crate::error::message(cause)))
                    .collect();
            }

            return (status, axum::Json(body)).into_response();
        }

        if self.debug && is_failure {
            return (status, Html(page::debug(error, status, request))).into_response();
        }

        // A page shows the status's reason, except that a `403` shows its message...
        let message = if status == StatusCode::FORBIDDEN {
            message
        } else {
            crate::error::reason(status).to_owned()
        };

        if let Some(pages) = request.extension::<ErrorPages>() {
            return (pages.0)(status, &message);
        }

        error_view(status, &message).map_or_else(
            || (status, Html(page::simple(status, &message))).into_response(),
            |page| crate::http::IntoResponse::into_response((status, page)).into_http(),
        )
    }
}

/// Give the request's head the error page's metadata, whichever renderer draws the page.
fn record_status(status: StatusCode) {
    if let Some(context) = crate::context::Context::current() {
        crate::head::change(&context, |request| request.status = Some(status));
    }
}

fn origin(error: &Error) -> Option<(&str, u32)> {
    if let Some(location) = error.location() {
        return Some((location.file(), location.line()));
    }

    let location = error.downcast_ref::<panic::Panic>()?.location()?;

    Some((&location.file, location.line))
}

fn error_view(status: StatusCode, message: &str) -> Option<crate::view::Html> {
    crate::context::Context::current()?;

    let class = if status.is_server_error() { "5xx" } else { "4xx" };
    let name = [format!("errors.{}", status.as_u16()), format!("errors.{class}")]
        .into_iter()
        .find(|name| crate::view::exists(name))?;

    let data = crate::view::data! { status => status.as_u16(), message => message };
    match crate::view::view(name.as_str(), data).render() {
        Ok(page) => Some(page),
        Err(error) => {
            crate::foundation::telemetry::logging(
                &error,
                || tracing::error!(%error, view = name, "the error page couldn't be rendered"),
            );
            None
        }
    }
}

#[derive(Clone)]
pub(crate) struct ErrorPages(pub(crate) Arc<RenderPage>);

pub(crate) type RenderPage = dyn Fn(StatusCode, &str) -> Response + Send + Sync;

#[derive(Debug, Clone)]
pub struct Handled {
    pub error: Arc<Error>,
    pub reported: bool,
}

impl crate::http::Response {
    /// The error that produced this response, when the error handler rendered it.
    ///
    /// Returns `None` for normal responses, including a handler that returned an error status
    /// directly, such as `(StatusCode::NOT_FOUND, Json(..))`.
    ///
    /// ```
    /// use laravel::errors;
    /// use laravel::http::{Json, Next, Request, Response, middleware};
    /// use serde_json::json;
    ///
    /// #[middleware]
    /// async fn format_errors(request: Request, next: Next) -> Response {
    ///     let response = next.run(request).await;
    ///
    ///     let Some(error) = response.error() else {
    ///         return response;
    ///     };
    ///
    ///     let detail = errors::public_message(error);
    ///     response
    ///         .with_body(Json(json!({ "detail": detail })))
    ///         .with_header("content-type", "application/problem+json")
    /// }
    /// ```
    #[must_use]
    pub fn error(&self) -> Option<&Error> {
        self.extensions().get::<Handled>().map(|handled| &*handled.error)
    }
}

pub(super) fn append_missing(headers: &HeaderMap, response: &mut HeaderMap, skipped: &[HeaderName]) {
    for name in headers.keys() {
        if !response.contains_key(name) && !skipped.contains(name) {
            for value in headers.get_all(name) {
                response.append(name.clone(), value.clone());
            }
        }
    }
}
