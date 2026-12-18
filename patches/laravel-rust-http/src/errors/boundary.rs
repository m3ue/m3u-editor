//! The boundary around each handler. It reports and renders the errors that the handler returns, and serves
//! the files that the handler responds with.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use futures_util::future::BoxFuture;
use http::{HeaderMap, HeaderName, StatusCode, header};
use tower::{Layer, Service};

use super::report::PendingError;
use super::{ErrorHandler, Handled, append_missing, panic};
use crate::error::abort;
use crate::http::Request;
use crate::http::file::PendingFile;

#[cfg(feature = "inertia")]
#[derive(Clone)]
pub(crate) struct RenderRequest(pub(crate) Arc<http::request::Parts>);

#[derive(Debug, Clone)]
pub struct ResponseBoundary {
    handler: Arc<ErrorHandler>,
    reuse_outer: bool,
}

impl ResponseBoundary {
    pub const fn new(handler: Arc<ErrorHandler>) -> Self {
        Self {
            handler,
            reuse_outer: false,
        }
    }

    /// Returns a boundary for leaf routes with no group or route middleware, which reuses the
    /// outer kernel boundary's `Parts` snapshot when global middleware didn't mutate the request.
    #[must_use]
    pub fn for_leaf(&self) -> Self {
        Self {
            handler: Arc::clone(&self.handler),
            reuse_outer: true,
        }
    }
}

impl<S> Layer<S> for ResponseBoundary {
    type Service = ResponseBoundaryService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ResponseBoundaryService {
            inner,
            handler: Arc::clone(&self.handler),
            reuse_outer: self.reuse_outer,
        }
    }
}

#[derive(Clone)]
pub struct ResponseBoundaryService<S> {
    inner: S,
    handler: Arc<ErrorHandler>,
    reuse_outer: bool,
}

impl<S> std::fmt::Debug for ResponseBoundaryService<S> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResponseBoundaryService")
            .finish_non_exhaustive()
    }
}

pub struct ResponseBoundaryFuture<F> {
    state: BoundaryState<F>,
}

impl<F> std::fmt::Debug for ResponseBoundaryFuture<F> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ResponseBoundaryFuture").finish_non_exhaustive()
    }
}

enum Snapshot {
    Owned(Arc<http::request::Parts>),
    Shared,
    Taken,
}

impl Snapshot {
    fn take(&mut self) -> Arc<http::request::Parts> {
        match std::mem::replace(self, Self::Taken) {
            Self::Owned(parts) => parts,
            Self::Shared => {
                use crate::context::Internals as _;
                crate::context::Context::with_current(|ctx| {
                    ctx.request().and_then(|req| req.boundary_snapshot().cloned())
                })
                .flatten()
                .expect("shared boundary snapshot was published by outer ResponseBoundary")
            }
            Self::Taken => unreachable!("snapshot taken once"),
        }
    }
}

enum BoundaryState<F> {
    Inner {
        fut: F,
        snapshot: Snapshot,
        handler: Arc<ErrorHandler>,
    },
    Slow(BoxFuture<'static, Result<Response, Infallible>>),
}

impl<F> Future for ResponseBoundaryFuture<F>
where
    F: Future<Output = Result<Response, Infallible>> + Send + 'static,
{
    type Output = Result<Response, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: we never move `fut` out while in `Inner`; transitioning to `Slow` drops `Inner` in place.
        let this = unsafe { self.get_unchecked_mut() };
        loop {
            match &mut this.state {
                BoundaryState::Inner { fut, snapshot, handler } => {
                    let polled = panic::catch_unwind_sync(|| unsafe { Pin::new_unchecked(fut) }.poll(cx));
                    match polled {
                        Ok(Poll::Pending) => return Poll::Pending,
                        Ok(Poll::Ready(Ok(response))) => {
                            let has_extensions = !response.extensions().is_empty();
                            if !has_extensions
                                || (response.extensions().get::<PendingError>().is_none()
                                    && response.extensions().get::<PendingFile>().is_none()
                                    && response
                                        .extensions()
                                        .get::<crate::storage::web::PendingStorage>()
                                        .is_none())
                            {
                                #[cfg(feature = "inertia")]
                                let mut response = response;
                                #[cfg(feature = "inertia")]
                                if has_extensions
                                    && ::inertia::axum::is_render(&response)
                                    && response.extensions().get::<RenderRequest>().is_none()
                                {
                                    response.extensions_mut().insert(RenderRequest(snapshot.take()));
                                }

                                return Poll::Ready(Ok(response));
                            }

                            let parts = snapshot.take();
                            let handler = Arc::clone(handler);
                            this.state = BoundaryState::Slow(Box::pin(finish_slow(response, parts, handler)));
                        }
                        Ok(Poll::Ready(Err(never))) => match never {},
                        Err(caught) => {
                            let response = panic::into_error(&*caught).into_response();
                            let parts = snapshot.take();
                            let handler = Arc::clone(handler);
                            this.state = BoundaryState::Slow(Box::pin(finish_slow(response, parts, handler)));
                        }
                    }
                }
                BoundaryState::Slow(slow) => return slow.as_mut().poll(cx),
            }
        }
    }
}

async fn finish_slow(
    response: Response,
    snapshot: Arc<http::request::Parts>,
    handler: Arc<ErrorHandler>,
) -> Result<Response, Infallible> {
    let mut response = serve_pending_file(response, &snapshot).await;

    let Some(PendingError(error)) = response.extensions_mut().remove::<PendingError>() else {
        #[cfg(feature = "inertia")]
        if ::inertia::axum::is_render(&response) && response.extensions().get::<RenderRequest>().is_none() {
            response.extensions_mut().insert(RenderRequest(snapshot));
        }

        return Ok(response);
    };

    let request = Request::from_http(axum::extract::Request::from_parts((*snapshot).clone(), Body::empty()));
    // Renderers and responders are application code, and nothing outside this boundary catches their panics...
    let mut rendered = panic::catch_unwind_sync(|| handler.respond(error, &request))
        .unwrap_or_else(|panic| handler.render_panic(panic::into_error(&*panic), &request));
    keep_headers(response.headers(), rendered.headers_mut());

    let mut rendered = serve_pending_file(rendered, &snapshot).await;
    if let Some(PendingError(failed)) = rendered.extensions_mut().remove::<PendingError>() {
        let mut built_in = handler.render_failed_renderer(&failed, &request);
        keep_handled(&rendered, &mut built_in);
        rendered = built_in;
    }

    Ok(rendered)
}

impl<S> Service<axum::extract::Request> for ResponseBoundaryService<S>
where
    S: Service<axum::extract::Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = ResponseBoundaryFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        use crate::context::Internals as _;

        let reuse = self.reuse_outer
            && crate::context::Context::with_current(|ctx| {
                ctx.request()
                    .is_some_and(crate::context::RequestState::is_boundary_snapshot_clean)
            })
            .unwrap_or(false);

        let (request, mut snapshot) = if reuse {
            (request, Snapshot::Shared)
        } else {
            let (parts, body) = request.into_parts();
            let owned = Arc::new(parts.clone());
            crate::context::Context::with_current(|ctx| {
                if let Some(req) = ctx.request() {
                    if !self.reuse_outer && req.set_boundary_snapshot(Arc::clone(&owned)) {
                        return;
                    }
                    req.set_referer(parts.headers.get(header::REFERER).and_then(|value| value.to_str().ok()));
                }
            });
            (axum::extract::Request::from_parts(parts, body), Snapshot::Owned(owned))
        };

        let handler = Arc::clone(&self.handler);
        let polled = panic::catch_unwind_sync(|| self.inner.call(request));
        let state = match polled {
            Ok(fut) => BoundaryState::Inner { fut, snapshot, handler },
            Err(caught) => {
                let response = panic::into_error(&*caught).into_response();
                let parts = snapshot.take();
                BoundaryState::Slow(Box::pin(finish_slow(response, parts, handler)))
            }
        };

        ResponseBoundaryFuture { state }
    }
}

async fn serve_pending_file(mut response: Response, request: &http::request::Parts) -> Response {
    if let Some(PendingFile(file)) = response.extensions_mut().remove::<PendingFile>() {
        let request = axum::extract::Request::from_parts(request.clone(), Body::empty());

        match file.serve(request).await {
            Some(served) => return in_place_of(response, served),
            None => {
                response.extensions_mut().insert(PendingError(abort(404)));
            }
        }
    }

    if let Some(crate::storage::web::PendingStorage(file)) = response.extensions_mut().remove() {
        match file.serve(&request.method, &request.headers).await {
            Ok(served) => return in_place_of(response, served),
            Err(error) => {
                response.extensions_mut().insert(PendingError(error));
            }
        }
    }

    response
}

/// The placeholder response a handler returned, with the served file's body. The placeholder keeps its
/// extensions, such as flash data. Its headers win over the file's, except the headers that frame the file's
/// body.
fn in_place_of(placeholder: Response, served: crate::http::Response) -> Response {
    let (served, body) = served.into_http().into_parts();
    let (mut parts, _) = placeholder.into_parts();

    if served.status != StatusCode::OK {
        parts.status = served.status;
    }
    for name in FRAMING_HEADERS {
        parts.headers.remove(name);
    }
    let mut headers = served.headers;
    crate::http::response_headers::apply(&mut headers, &parts.headers);
    parts.headers = headers;

    Response::from_parts(parts, body)
}

fn keep_handled(rendered: &Response, response: &mut Response) {
    if let Some(handled) = rendered.extensions().get::<Handled>() {
        response.extensions_mut().insert(handled.clone());
    }
}

static BODY_HEADERS: [HeaderName; 5] = [
    header::CONTENT_LENGTH,
    header::CONTENT_ENCODING,
    header::CONTENT_RANGE,
    header::TRANSFER_ENCODING,
    header::CONTENT_TYPE,
];

static FRAMING_HEADERS: &[HeaderName] = BODY_HEADERS.split_last().expect("non-empty").1;

fn keep_headers(placeholder: &HeaderMap, response: &mut HeaderMap) {
    append_missing(placeholder, response, &BODY_HEADERS);
}
