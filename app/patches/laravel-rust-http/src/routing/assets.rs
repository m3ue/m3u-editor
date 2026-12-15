use std::borrow::Cow;
use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use bytes::Bytes;
use futures_util::future::{Either, Ready, ready};
use http::{HeaderValue, Method, StatusCode, header};
use percent_encoding::percent_decode_str;
use tower::Service;

use crate::embed::{self, Embedded, EmbeddedInternals as _};

const PREFIX: &str = "/vendor/";

pub struct Assets {
    namespaces: Vec<(String, Embedded)>,
    debug: bool,
    hashes: OnceLock<HashMap<String, String>>,
}

struct Asset {
    contents: Cow<'static, [u8]>,
    hash: String,
}

impl Assets {
    pub const fn new(namespaces: Vec<(String, Embedded)>, debug: bool) -> Self {
        Self {
            namespaces,
            debug,
            hashes: OnceLock::new(),
        }
    }

    pub(crate) fn hash(&self, namespace: &str, path: &str) -> Option<String> {
        self.find(namespace, path).map(|asset| asset.hash)
    }

    fn find(&self, namespace: &str, path: &str) -> Option<Asset> {
        let files = self
            .namespaces
            .iter()
            .rev()
            .find_map(|(name, files)| (name == namespace).then_some(files))?;
        let contents = files.read(path, self.debug)?;

        let hash = match contents {
            Cow::Owned(_) => embed::hash(&contents),
            Cow::Borrowed(_) => self.embedded_hashes().get(&format!("{namespace}/{path}"))?.clone(),
        };
        Some(Asset { contents, hash })
    }

    fn embedded_hashes(&self) -> &HashMap<String, String> {
        self.hashes.get_or_init(|| {
            self.namespaces
                .iter()
                .flat_map(|(namespace, files)| {
                    files
                        .files()
                        .map(move |(path, contents)| (format!("{namespace}/{path}"), embed::hash(contents)))
                })
                .collect()
        })
    }

    fn respond(&self, request: &Request) -> Option<Response> {
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return None;
        }

        let (namespace, path) = request.uri().path().strip_prefix(PREFIX)?.split_once('/')?;
        let path = percent_decode_str(path).decode_utf8().ok()?;
        let asset = self.find(namespace, &path)?;

        let etag = HeaderValue::from_str(&format!("\"{}\"", asset.hash)).expect("a hash is a valid header");
        let versioned = request
            .uri()
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == format!("id={}", asset.hash)));
        let cache_control = if versioned {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };

        let mut response = Response::builder()
            .header(header::ETAG, etag.clone())
            .header(header::CACHE_CONTROL, cache_control);

        let fresh = request
            .headers()
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|tag| matches!(tag.trim(), "*") || tag.trim().trim_start_matches("W/") == etag);
        if fresh {
            return Some(
                response
                    .status(StatusCode::NOT_MODIFIED)
                    .body(Body::empty())
                    .expect("a valid response"),
            );
        }

        let content_type = mime_guess::from_path(path.as_ref()).first_or_octet_stream();
        response = response
            .header(header::CONTENT_TYPE, content_type.as_ref())
            .header(header::CONTENT_LENGTH, asset.contents.len());

        let body = match (request.method() == Method::HEAD, asset.contents) {
            (true, _) => Body::empty(),
            (false, Cow::Borrowed(contents)) => Body::from(Bytes::from_static(contents)),
            (false, Cow::Owned(contents)) => Body::from(contents),
        };
        Some(response.body(body).expect("a valid response"))
    }
}

impl fmt::Debug for Assets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Assets")
            .field("namespaces", &self.namespaces)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(super) struct ServeAssets<S> {
    pub(crate) assets: Arc<Assets>,
    pub(crate) fallback: S,
}

impl<S> Service<Request> for ServeAssets<S>
where
    S: Service<Request, Response = Response, Error = Infallible>,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Either<Ready<Result<Response, Infallible>>, S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.fallback.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        match self.assets.respond(&request) {
            Some(response) => Either::Left(ready(Ok(response))),
            None => Either::Right(self.fallback.call(request)),
        }
    }
}
