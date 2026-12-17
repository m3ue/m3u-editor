use std::any::{TypeId, type_name};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::response::{IntoResponse as AxumIntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use http::Method;

use super::precognition::{self, Precognition};
use crate::http::IntoResponse;

/// A function that identifies the routes it handles, such as `users::show`, so you can link to
/// those routes with [`url::route`](crate::url::route).
///
/// Every function and closure with up to sixteen arguments implements this trait. Unlike
/// [`Handler`], it doesn't check the arguments or the return type, so a handler can link to its
/// own route, such as to the route's next page.
pub trait RouteHandler<T>: 'static {}

macro_rules! route_handler {
    ($($arg:ident),*) => {
        impl<F, R, $($arg),*> RouteHandler<($($arg,)*)> for F where F: FnOnce($($arg),*) -> R + 'static {}
    };
}

route_handler!();
route_handler!(A1);
route_handler!(A1, A2);
route_handler!(A1, A2, A3);
route_handler!(A1, A2, A3, A4);
route_handler!(A1, A2, A3, A4, A5);
route_handler!(A1, A2, A3, A4, A5, A6);
route_handler!(A1, A2, A3, A4, A5, A6, A7);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16);

/// A handler's identity: its type, and its path for error messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandlerId {
    type_id: TypeId,
    pub(crate) name: &'static str,
}

impl HandlerId {
    pub fn of<H: RouteHandler<T>, T>(handler: H) -> Self {
        drop(handler);
        Self::of_type::<H>()
    }

    pub(super) fn of_type<H: 'static>() -> Self {
        Self {
            type_id: TypeId::of::<H>(),
            name: type_name::<H>(),
        }
    }
}

/// A function or closure that can handle requests: an async function whose arguments are
/// extractors, such as `Inject<T>`, `Params<T>`, or `Session`, and which returns a response.
///
/// An argument that reads the request body, such as `Valid<T>`, `ValidRequest<T>`, `Json<T>`, or
/// `Request`, must come last. When a function isn't a handler, add
/// [`#[debug_handler]`](macro@crate::routing::debug_handler) to it to see which part is wrong.
#[diagnostic::on_unimplemented(
    message = "this function can't handle requests",
    label = "not a handler",
    note = "an argument that reads the request body, such as `Valid<T>`, `ValidRequest<T>`, `Json<T>` or `Request`, must be the last argument",
    note = "every argument must be an extractor, such as `Inject<T>`, `Params<T>`, `Session` or `Auth<T>`, and the handler must be async and return a response",
    note = "add `#[laravel::routing::debug_handler]` to the handler to see which part is wrong"
)]
pub trait Handler<T>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn into_method_router(self, filter: MethodFilter) -> (MethodRouter, Arc<[TypeId]>);
}

type ErasedFuture = Pin<Box<dyn Future<Output = Response> + Send>>;
type ErasedHandler = Arc<dyn Fn(Request) -> ErasedFuture + Send + Sync>;

#[derive(Clone)]
struct BoxedHandler(ErasedHandler);

struct BoxedHandlerFuture(ErasedFuture);

impl Future for BoxedHandlerFuture {
    type Output = Result<Response, Infallible>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.as_mut().poll(cx).map(Ok)
    }
}

impl tower::Service<Request> for BoxedHandler {
    type Response = Response;
    type Error = Infallible;
    type Future = BoxedHandlerFuture;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        // The client sends GET and DELETE fields in the query string, outside body validation.
        if request
            .headers()
            .get("precognition")
            .is_some_and(|value| value == "true")
            && (request.extensions().get::<Precognition>().is_none()
                || !matches!(*request.method(), Method::POST | Method::PUT | Method::PATCH))
        {
            return BoxedHandlerFuture(Box::pin(async {
                AxumIntoResponse::into_response(crate::abort_with(400, "This route does not support Precognition."))
            }));
        }
        BoxedHandlerFuture((self.0)(request))
    }
}

fn method_router(filter: MethodFilter, handler: ErasedHandler) -> MethodRouter {
    axum::routing::on_service(filter, BoxedHandler(handler))
}

impl<F, Fut> Handler<()> for F
where
    F: FnOnce() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output: IntoResponse> + Send,
{
    fn into_method_router(self, filter: MethodFilter) -> (MethodRouter, Arc<[TypeId]>) {
        (
            method_router(
                filter,
                Arc::new(move |request: Request| {
                    if request.extensions().get::<Precognition>().is_some() {
                        return Box::pin(async { precognition::success() });
                    }
                    let handler = self.clone();
                    Box::pin(async move { handler().await.into_response().into_http() })
                }),
            ),
            Arc::from([]),
        )
    }
}

macro_rules! handler {
    (; $last:ident: $Last:ident) => {
        impl<F, Fut, M, $Last> Handler<(M, $Last)> for F
        where
            F: FnOnce($Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output: IntoResponse> + Send,
            $Last: FromRequest<(), M> + Send + 'static,
            M: 'static,
        {
            fn into_method_router(self, filter: MethodFilter) -> (MethodRouter, Arc<[TypeId]>) {
                (
                    method_router(
                        filter,
                        Arc::new(move |request: Request| {
                            let handler = self.clone();
                            Box::pin(async move {
                                let precognitive = request.extensions().get::<Precognition>().is_some();
                                let $last = match $Last::from_request(request, &()).await {
                                    Ok(value) => value,
                                    Err(rejection) => return AxumIntoResponse::into_response(rejection),
                                };
                                if precognitive {
                                    return precognition::success();
                                }
                                handler($last).await.into_response().into_http()
                            })
                        }),
                    ),
                    Arc::from([TypeId::of::<$Last>()]),
                )
            }
        }
    };
    ($($part:ident: $Part:ident),+ ; $last:ident: $Last:ident) => {
        impl<F, Fut, M, $($Part,)+ $Last> Handler<(M, $($Part,)+ $Last)> for F
        where
            F: FnOnce($($Part,)+ $Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output: IntoResponse> + Send,
            $($Part: FromRequestParts<()> + Send + 'static,)+
            $Last: FromRequest<(), M> + Send + 'static,
            M: 'static,
        {
            fn into_method_router(self, filter: MethodFilter) -> (MethodRouter, Arc<[TypeId]>) {
                (
                    method_router(
                        filter,
                        Arc::new(move |request: Request| {
                            let handler = self.clone();
                            Box::pin(async move {
                                let precognitive = request.extensions().get::<Precognition>().is_some();
                                let (mut parts, body) = request.into_parts();
                                $(
                                    let $part = match $Part::from_request_parts(&mut parts, &()).await {
                                        Ok(value) => value,
                                        Err(rejection) => return AxumIntoResponse::into_response(rejection),
                                    };
                                )+
                                let request = Request::from_parts(parts, body);
                                let $last = match $Last::from_request(request, &()).await {
                                    Ok(value) => value,
                                    Err(rejection) => return AxumIntoResponse::into_response(rejection),
                                };
                                if precognitive {
                                    return precognition::success();
                                }
                                handler($($part,)+ $last).await.into_response().into_http()
                            })
                        }),
                    ),
                    Arc::from([$(TypeId::of::<$Part>(),)+ TypeId::of::<$Last>()]),
                )
            }
        }
    };
}

handler!(; a1: A1);
handler!(a1: A1; a2: A2);
handler!(a1: A1, a2: A2; a3: A3);
handler!(a1: A1, a2: A2, a3: A3; a4: A4);
handler!(a1: A1, a2: A2, a3: A3, a4: A4; a5: A5);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5; a6: A6);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6; a7: A7);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7; a8: A8);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8; a9: A9);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9; a10: A10);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10; a11: A11);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11; a12: A12);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12; a13: A13);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12, a13: A13; a14: A14);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12, a13: A13, a14: A14; a15: A15);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12, a13: A13, a14: A14, a15: A15; a16: A16);

#[doc(hidden)]
pub mod __debug {
    use axum::extract::{FromRequest, FromRequestParts};

    use crate::http::IntoResponse;

    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't come before a handler's last argument",
        label = "this argument",
        note = "only the last argument may read the request body; if `{Self}` reads it, move it to the end"
    )]
    pub trait Argument: FromRequestParts<()> {}

    impl<T: FromRequestParts<()>> Argument for T {}

    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a handler argument",
        label = "this argument",
        note = "a handler's arguments are extractors, such as `Inject<T>`, `Params<T>`, `Session`, `Valid<T>` or `Request`"
    )]
    pub trait LastArgument<M>: FromRequest<(), M> {}

    impl<T: FromRequest<(), M>, M> LastArgument<M> for T {}

    #[diagnostic::on_unimplemented(
        message = "a handler can't return `{Self}`",
        label = "this return type",
        note = "return a response, such as a `String`, `Json<T>`, `View`, `Redirect`, or `laravel::Result<T>` of one"
    )]
    pub trait Output: IntoResponse {}

    impl<T: IntoResponse> Output for T {}

    #[diagnostic::on_unimplemented(
        message = "this handler's future isn't `Send`",
        label = "called here",
        note = "the handler holds a value that isn't `Send`, such as an `Rc` or a `std::sync::MutexGuard`, across an `.await`; drop it before the `.await`"
    )]
    pub trait SendFuture: Future + Send {}

    impl<F: Future + Send> SendFuture for F {}

    pub const fn argument<T: Argument>() {}

    pub const fn last_argument<T: LastArgument<M>, M>() {}

    pub const fn output<T: Output>() {}

    pub fn send<F: SendFuture>(_future: F) {}

    pub fn value<T>() -> T {
        unreachable!("debug_handler checks are never run")
    }
}
