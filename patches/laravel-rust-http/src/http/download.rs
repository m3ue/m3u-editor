use crate::http::{IntoResponse, Response};
use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt};
use http::{HeaderValue, header};

use crate::error::Error;

use super::file::content_disposition;
use super::response_headers::PendingHeaders;
use super::streamed::failed;

/// A download of content that the application generates, such as an export, a PDF, or a zip of a
/// user's files. The content type comes from the download's file name unless you set one with
/// [`content_type`](Self::content_type).
///
/// ```no_run
/// use laravel::http::Download;
/// use laravel::stream::{self, StreamExt};
///
/// # fn pdf_bytes() -> Vec<u8> { Vec::new() }
/// async fn invoice() -> Download {
///     Download::new("Invoice 1234.pdf", pdf_bytes())
/// }
///
/// async fn export() -> Download {
///     // Each row is sent as soon as it's made, so the export never has to fit in memory...
///     let rows = stream::iter(["name,email\n", "Taylor,taylor@laravel.com\n"]);
///
///     Download::stream("users.csv", rows)
/// }
/// ```
///
/// For a file that's already on disk, use [`File::download`](super::File::download) instead,
/// which also answers range requests.
#[must_use = "a download does nothing unless it is returned"]
pub struct Download {
    name: String,
    body: Body,
    headers: PendingHeaders,
}

impl Download {
    super::response_headers::header_methods!(headers);

    /// A download of content the application already has: bytes, a string, or any other body,
    /// such as `Body::from_stream` over a stream that may fail partway through. The content type
    /// comes from `name`, and a non-ASCII name works as it does for
    /// [`File::name`](super::File::name).
    pub fn new(name: impl Into<String>, contents: impl Into<Body>) -> Self {
        Self {
            name: name.into(),
            body: contents.into(),
            headers: PendingHeaders::default(),
        }
    }

    /// A download of content that's made as it's sent, chunk by chunk, such as the rows of an
    /// export.
    pub fn stream<S>(name: impl Into<String>, chunks: S) -> Self
    where
        S: Stream + Send + 'static,
        S::Item: Into<Bytes>,
    {
        Self::try_stream(name, chunks.map(Ok::<_, Error>))
    }

    /// A download made from a stream that can fail, such as rows read with a model's
    /// [`cursor`](crate::db::Builder::cursor). When the stream fails, Laravel reports the first error
    /// and ends the response early. The browser then marks the download as failed
    /// rather than saving a file that looks complete.
    pub fn try_stream<S, T, E>(name: impl Into<String>, chunks: S) -> Self
    where
        S: Stream<Item = Result<T, E>> + Send + 'static,
        T: Into<Bytes>,
        E: Into<Error>,
    {
        let chunks = chunks.map(|chunk| chunk.map(Into::into).map_err(failed));
        Self::new(name, Body::from_stream(chunks))
    }

    /// Send this content type instead of the one the file name suggests. A content type that
    /// isn't a valid header value turns the response into a `500`.
    #[track_caller]
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.headers.content_type(&content_type.into());
        self
    }
}

impl IntoResponse for Download {
    fn into_response(self) -> Response {
        let content_type = mime_guess::from_path(&self.name).first_or_octet_stream().to_string();

        let mut response = Response::new(self.body);
        let headers = response.headers_mut();
        if let Ok(value) = HeaderValue::try_from(content_type) {
            headers.insert(header::CONTENT_TYPE, value);
        }
        headers.insert(
            header::CONTENT_DISPOSITION,
            content_disposition("attachment", &self.name),
        );
        self.headers.finish(response)
    }
}

impl std::fmt::Debug for Download {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Download")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}
