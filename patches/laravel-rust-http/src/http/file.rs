use std::fmt::Write;
use std::path::PathBuf;
use std::sync::Arc;

use crate::http::{IntoResponse, Response};
use axum::body::Body;
use http::{HeaderValue, Method, header};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::response_headers::PendingHeaders;
use crate::config::config_of;

/// A file on disk, sent as a response. The content type comes from the file's extension. `File`
/// answers conditional and range requests, so browsers can cache the file and resume downloads.
///
/// A relative path, such as `storage/invoices/1234.pdf`, resolves against the application's
/// [base path](crate::config::app::App::base_path). An absolute path is used as it is.
///
/// ```no_run
/// use laravel::http::File;
///
/// async fn invoice() -> File {
///     File::new("storage/invoices/1234.pdf") // Shown in the browser...
/// }
///
/// async fn report() -> File {
///     File::download("storage/reports/q3.pdf").name("Q3 Report.pdf")
/// }
/// ```
///
/// A file that doesn't exist responds with a `404`. For content that isn't a file on disk, such as
/// a generated CSV, use [`Download`](super::Download) instead.
#[derive(Debug, Clone)]
#[must_use = "a file does nothing unless it is returned"]
pub struct File {
    path: PathBuf,
    download: bool,
    name: Option<String>,
    delete_after_send: bool,
    headers: PendingHeaders,
}

impl File {
    super::response_headers::header_methods!(headers);

    /// A file to show in the browser, such as an image or a PDF.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            download: false,
            name: None,
            delete_after_send: false,
            headers: PendingHeaders::default(),
        }
    }

    /// A file to download. The browser saves it under the file's own name unless you give it
    /// another [`name`](File::name).
    pub fn download(path: impl Into<PathBuf>) -> Self {
        Self {
            download: true,
            ..Self::new(path)
        }
    }

    /// Set the name the browser gives the file, such as when saving it. A name such as
    /// `Résumé.pdf` is sent as it is, along with a transliterated `Resume.pdf` for older browsers.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Send this content type, such as `application/pdf`, instead of the one the file's extension
    /// suggests. Use it for a file stored without an extension or under a random name. A content
    /// type that isn't a valid header value turns the response into a `500`.
    #[track_caller]
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.headers.content_type(&content_type.into());
        self
    }

    /// Delete a temporary file after sending it, or after the client disconnects. Header-only
    /// responses, `304 Not Modified` responses, and error responses keep the file.
    pub const fn delete_after_send(mut self) -> Self {
        self.delete_after_send = true;
        self
    }

    pub(crate) async fn serve(&self, mut request: http::Request<Body>) -> Option<Response> {
        let is_head = request.method() == Method::HEAD;
        if request.method() != Method::GET && request.method() != Method::HEAD {
            *request.method_mut() = Method::GET;
            for name in [
                header::RANGE,
                header::IF_RANGE,
                header::IF_MATCH,
                header::IF_NONE_MATCH,
                header::IF_MODIFIED_SINCE,
                header::IF_UNMODIFIED_SINCE,
            ] {
                request.headers_mut().remove(name);
            }
        }

        let path = config_of(request.extensions()).app.base_path.join(&self.path);

        let is_file = tokio::fs::metadata(&path)
            .await
            .is_ok_and(|metadata| metadata.is_file());
        if !is_file {
            return None;
        }

        let response = ServeFile::new(&path)
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        let mut response = response.map(Body::new);

        if let Some(disposition) = self.disposition() {
            response.headers_mut().insert(header::CONTENT_DISPOSITION, disposition);
        }
        if self.delete_after_send && !is_head && response.status().is_success() {
            response = response.map(|body| Body::new(DeleteAfterSend::new(body, path)));
        }

        Some(Response::from_http(response))
    }

    fn disposition(&self) -> Option<HeaderValue> {
        let kind = if self.download { "attachment" } else { "inline" };
        let name = match &self.name {
            Some(name) => name.clone(),
            None if self.download => self.path.file_name()?.to_string_lossy().into_owned(),
            None => return None,
        };

        Some(content_disposition(kind, &name))
    }
}

struct DeleteAfterSend {
    state: DeleteState,
    path: PathBuf,
}

enum DeleteState {
    Streaming(Body),
    Deleting(std::pin::Pin<Box<dyn Future<Output = ()> + Send>>),
    Done,
}

impl DeleteAfterSend {
    fn new(body: Body, path: PathBuf) -> Self {
        Self {
            state: DeleteState::Streaming(body),
            path,
        }
    }
}

impl http_body::Body for DeleteAfterSend {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                DeleteState::Streaming(body) => match std::pin::Pin::new(body).poll_frame(cx) {
                    std::task::Poll::Ready(None) => {
                        let path = std::mem::take(&mut this.path);
                        this.state = DeleteState::Deleting(Box::pin(async move {
                            warn_unless_deleted(&path, tokio::fs::remove_file(&path).await);
                        }));
                    }
                    other => return other,
                },
                DeleteState::Deleting(future) => match future.as_mut().poll(cx) {
                    std::task::Poll::Ready(()) => {
                        this.state = DeleteState::Done;
                        return std::task::Poll::Ready(None);
                    }
                    std::task::Poll::Pending => return std::task::Poll::Pending,
                },
                DeleteState::Done => return std::task::Poll::Ready(None),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self.state, DeleteState::Done)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        match &self.state {
            DeleteState::Streaming(body) => body.size_hint(),
            DeleteState::Deleting(_) | DeleteState::Done => http_body::SizeHint::with_exact(0),
        }
    }
}

impl Drop for DeleteAfterSend {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.path);
        if path.as_os_str().is_empty() {
            return;
        }
        let delete = move || warn_unless_deleted(&path, std::fs::remove_file(&path));

        // Deleting the file blocks, and a dropped body may drop it on a Tokio worker thread...
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(delete);
            }
            Err(_) => delete(),
        }
    }
}

fn warn_unless_deleted(path: &std::path::Path, deleted: std::io::Result<()>) {
    if let Err(error) = deleted
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::foundation::telemetry::logging(&error, || {
            tracing::warn!(path = %path.display(), %error, "a file sent with `delete_after_send` couldn't be deleted");
        });
    }
}

/// A file waiting for the nearest boundary to serve it. The boundary has the request that
/// conditional and range requests need.
#[derive(Clone)]
pub struct PendingFile(pub(crate) Arc<File>);

impl IntoResponse for File {
    fn into_response(mut self) -> Response {
        let headers = std::mem::take(&mut self.headers);
        let mut response = Response::new(Body::empty());
        response.extensions_mut().insert(PendingFile(Arc::new(self)));
        headers.finish(response)
    }
}

/// A `Content-Disposition` value with an ASCII `filename` for every browser, plus an exact
/// `filename*` when the ASCII name differs from the original, as RFC 6266 defines.
///
/// The ASCII name is transliterated, so "Résumé" becomes "Resume". It never contains `%`, because
/// some browsers decode it. Control characters, quotes, and path separators become `_`.
pub fn content_disposition(kind: &str, name: &str) -> HeaderValue {
    let fallback: String = deunicode::deunicode(name)
        .chars()
        .filter(|&c| c != '%')
        .map(|c| {
            if c.is_ascii_control() || matches!(c, '"' | '\\' | '/') {
                '_'
            } else {
                c
            }
        })
        .collect();

    let mut value = format!("{kind}; filename=\"{fallback}\"");

    if fallback != name {
        value.push_str("; filename*=UTF-8''");
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
                value.push(byte as char);
            } else {
                let _ = write!(value, "%{byte:02X}");
            }
        }
    }

    HeaderValue::try_from(value).expect("the disposition is visible ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_names_get_an_exact_utf8_name_too() {
        assert_eq!(
            content_disposition("attachment", "Résumé \"final\".pdf"),
            r#"attachment; filename="Resume _final_.pdf"; filename*=UTF-8''R%C3%A9sum%C3%A9%20%22final%22.pdf"#
        );
    }

    #[test]
    fn the_ascii_fallback_transliterates_and_replaces_reserved_characters() {
        assert_eq!(
            content_disposition("attachment", "Größe 100%/2.csv"),
            r#"attachment; filename="Grosse 100_2.csv"; filename*=UTF-8''Gr%C3%B6%C3%9Fe%20100%25%2F2.csv"#
        );
    }
}
