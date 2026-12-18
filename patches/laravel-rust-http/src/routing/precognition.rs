use http::{HeaderValue, header};

use crate::http::{Middleware, Next, NoContent, Request, Response};

#[derive(Clone, Copy)]
pub(crate) struct HandlePrecognitiveRequests;

#[derive(Clone, Copy)]
pub(crate) struct Precognition;

impl Request {
    /// Whether the client sent `Precognition: true`, even before a route has matched.
    pub fn is_attempting_precognition(&self) -> bool {
        self.header("precognition") == Some("true")
    }

    /// Whether the matched route is handling a live validation request.
    /// Use this in middleware or request rules to skip work until the form is submitted.
    pub fn is_precognitive(&self) -> bool {
        self.extension::<Precognition>().is_some()
    }
}

impl Middleware for HandlePrecognitiveRequests {
    async fn handle(&self, mut request: Request, next: Next) -> crate::Result<Response> {
        let active = request.is_attempting_precognition();
        if active {
            request.extensions_mut().insert(Precognition);
        }
        let mut response = next.run(request).await;
        response
            .headers_mut()
            .append(header::VARY, HeaderValue::from_static("Precognition"));
        if active {
            response
                .headers_mut()
                .insert("precognition", HeaderValue::from_static("true"));
        }
        Ok(response)
    }
}

pub(crate) fn success() -> axum::response::Response {
    Response::new(NoContent)
        .with_header("precognition-success", "true")
        .into_http()
}
