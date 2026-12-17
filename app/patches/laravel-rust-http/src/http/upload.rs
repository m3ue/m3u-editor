use std::convert::Infallible;
use std::fmt;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use bytes::BytesMut;
use futures_util::StreamExt;
use http::StatusCode;
use http_body::Body as _;
use tempfile::TempPath;
use tokio::io::AsyncWriteExt;

use super::input::{self, InputObject};
use super::middleware::limits;
use super::request::{BodyKind, body_timed_out, is_over_limit, is_timed_out};
use crate::error::{Error, Result};
use crate::http::client::Attachment;

/// A file uploaded with a `multipart/form-data` form. You get one as a field of a
/// [validated struct](crate::validation), with the file's validation rules on that field.
///
/// ```no_run
/// use laravel::http::UploadedFile;
/// use laravel::validation::{Valid, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct UpdateAvatar {
///     #[validate(required, max_kilobytes(2048))]
///     avatar: UploadedFile,
/// }
///
/// async fn update_avatar(Valid(form): Valid<UpdateAvatar>) -> String {
///     let avatar = form.avatar;
///     let image = avatar.content_type().is_some_and(|kind| kind.starts_with("image/"));
///     let name = avatar.client_name();
///
///     format!("{name} ({} bytes, an image: {image})", avatar.size())
/// }
/// ```
///
/// Laravel writes the upload to a temporary file as it arrives, rather than keeping it in memory.
/// Clones share that file, and Laravel deletes it once the request and every clone are done with
/// it. To keep the upload, copy it to a storage disk with [`store`](UploadedFile::store).
///
/// Temporary files go in the system's temporary directory, which you may change with the `TMPDIR`
/// environment variable. Some containers keep that directory in memory, so make sure it has room
/// for the largest uploads.
#[derive(Clone)]
pub struct UploadedFile(Arc<Stored>);

struct Stored {
    path: TempPath,
    client_name: String,
    client_content_type: Option<String>,
    size: u64,
    detected: Option<infer::Type>,
}

impl UploadedFile {
    /// Copy this upload into a directory of the default disk, under a random name. The name gets
    /// an [`extension`](Self::extension) when the file's contents are a recognized format.
    ///
    /// To use another disk, call `.disk("s3")` before awaiting. Awaiting returns the file's path
    /// relative to the disk's root, such as `avatars/7kQ2...x9.png`.
    ///
    /// ```no_run
    /// use laravel::http::UploadedFile;
    ///
    /// async fn store_avatar(avatar: &UploadedFile) -> laravel::Result<String> {
    ///     avatar.store("avatars").disk("public").await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting fails when the disk isn't configured, the path is invalid, the upload can't be
    /// read, or the disk can't be written.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn store(&self, directory: impl Into<String>) -> PendingStore<'_> {
        PendingStore {
            file: self,
            directory: directory.into(),
            name: None,
            disk: None,
            caller: std::panic::Location::caller(),
        }
    }

    /// Copy this upload into a directory of the default disk, under the name you give. To use
    /// another disk, call `.disk("s3")` before awaiting.
    ///
    /// # Errors
    ///
    /// Fails as [`store`](Self::store) does.
    ///
    /// # Panics
    ///
    /// Panics as [`store`](Self::store) does.
    #[track_caller]
    pub fn store_as(&self, directory: impl Into<String>, name: impl Into<String>) -> PendingStore<'_> {
        PendingStore {
            name: Some(name.into()),
            ..self.store(directory)
        }
    }

    /// The file's name on the user's computer. It's the part of the name the browser sent after
    /// the last `/` or `\`, so it's never a path into another directory. The user still chooses the
    /// name, and it may be `..`, so never use it as a file name without changing it.
    #[must_use]
    pub fn client_name(&self) -> &str {
        &self.0.client_name
    }

    /// The extension of the file's name on the user's computer, if it has one.
    #[must_use]
    pub fn client_extension(&self) -> Option<&str> {
        Path::new(&self.0.client_name)
            .extension()
            .and_then(|extension| extension.to_str())
    }

    /// The content type the browser sent, which the user controls. For the type detected from the
    /// file's bytes, use [`content_type`](Self::content_type).
    #[must_use]
    pub fn client_content_type(&self) -> Option<&str> {
        self.0.client_content_type.as_deref()
    }

    /// The file's content type, detected from its bytes, such as `image/png`. Returns `None`
    /// unless the bytes are in a recognized format, such as an image, audio, video, archive, or
    /// document. Plain text isn't a recognized format.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.0.detected.map(|detected| detected.mime_type())
    }

    /// The extension for the file's content, detected from its bytes, such as `png`, whatever name
    /// the user gave the file. Returns `None` when [`content_type`](Self::content_type) does.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        self.0.detected.map(|detected| detected.extension())
    }

    /// The file's size, in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// The temporary file's path. Laravel deletes the file once the request and every clone are
    /// done with it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// The file's contents.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read.
    pub async fn bytes(&self) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(&self.0.path).await
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// An upload waiting to be copied to a storage disk, from [`UploadedFile::store`] or
/// [`UploadedFile::store_as`]. Awaiting it copies the file and returns its path on the disk.
#[derive(Debug)]
#[must_use = "an upload is not persisted until awaited"]
pub struct PendingStore<'a> {
    pub(crate) file: &'a UploadedFile,
    pub(crate) directory: String,
    pub(crate) name: Option<String>,
    pub(crate) disk: Option<String>,
    pub(crate) caller: &'static std::panic::Location<'static>,
}

impl PendingStore<'_> {
    /// Copy to this configured disk, such as `"s3"`, instead of the default.
    pub fn disk(mut self, name: impl Into<String>) -> Self {
        self.disk = Some(name.into());
        self
    }
}

/// Only [`Request::validate`](crate::http::Request::validate) and the extractors that call it can
/// decode a file, directly from an [`InputValue`](super::input::InputValue) file node.
impl<'de> serde::Deserialize<'de> for UploadedFile {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct FileVisitor;

        impl serde::de::Visitor<'_> for FileVisitor {
            type Value = UploadedFile;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an uploaded file")
            }

            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<UploadedFile, E> {
                take_decoding_file().ok_or_else(|| E::custom("expected an uploaded file"))
            }
        }

        deserializer.deserialize_newtype_struct(UPLOADED_FILE_NEWTYPE, FileVisitor)
    }
}

impl fmt::Debug for UploadedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadedFile")
            .field("client_name", &self.0.client_name)
            .field("size", &self.0.size)
            .field("content_type", &self.content_type())
            .finish_non_exhaustive()
    }
}

fn base_name(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

pub(crate) const UPLOADED_FILE_NEWTYPE: &str = "__laravel_uploaded_file";

std::thread_local! {
    static DECODING_FILE: std::cell::Cell<Option<UploadedFile>> = const { std::cell::Cell::new(None) };
}

struct DecodingFile(Option<UploadedFile>);

impl Drop for DecodingFile {
    fn drop(&mut self) {
        DECODING_FILE.set(self.0.take());
    }
}

pub(crate) fn with_decoding_file<T>(file: UploadedFile, decode: impl FnOnce() -> T) -> T {
    let _guard = DecodingFile(DECODING_FILE.replace(Some(file)));
    decode()
}

fn take_decoding_file() -> Option<UploadedFile> {
    DECODING_FILE.take()
}

const SNIFFED: usize = 8192;

// Cap each multipart part's header block so an attacker cannot bypass `LimitBody` with a
// multi-megabyte part header (`X-Junk: ...`) or field name before `multer` yields the field.
const MAX_PART_HEADERS: u64 = 16 * 1024;

// Slack above `max_input_vars + max_file_uploads` for unnamed or empty file-input parts so normal
// forms still hit the specific `SERVER_MAX_INPUT_VARS` / `SERVER_MAX_FILE_UPLOADS` errors first,
// while preventing unbounded empty/unnamed parts from bypassing the part count limit.
const EXTRA_PART_SLACK: usize = 64;

/// Read a `multipart/form-data` body. Its text fields (including field names and upload metadata)
/// become input, as a form's fields do, up to `text_limit` bytes together, and its files are
/// written to temporary files with their parsed bracket-notation path segments.
pub async fn read(
    body: Body,
    content_type: &str,
    limit: usize,
    text_limit: usize,
    server: &crate::config::server::Server,
) -> Result<(InputObject, Vec<(Vec<String>, UploadedFile)>, usize)> {
    let boundary = multer::parse_boundary(content_type)
        .map_err(|error| crate::abort_with(StatusCode::BAD_REQUEST, format!("Invalid multipart body: {error}")))?;
    let wire_bytes = Arc::new(AtomicUsize::new(0));
    let counted_bytes = Arc::clone(&wire_bytes);
    let stream =
        http_body_util::BodyExt::into_data_stream(http_body_util::Limited::new(body, limit)).inspect(move |chunk| {
            if let Ok(bytes) = chunk {
                counted_bytes.fetch_add(bytes.len(), Ordering::Relaxed);
            }
        });
    let max_parts = server
        .max_input_vars
        .saturating_add(server.max_file_uploads)
        .saturating_add(EXTRA_PART_SLACK);
    let constraints = multer::Constraints::new()
        .size_limit(multer::SizeLimit::new().per_header(MAX_PART_HEADERS))
        .max_fields(max_parts);
    let mut multipart = multer::Multipart::with_constraints(stream, boundary, constraints);

    let mut fields = Vec::new();
    let mut files: Vec<(Vec<String>, UploadedFile)> = Vec::new();
    let mut text_read = 0usize;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|error| multipart_error(&error, limit))?
    {
        let Some(name) = field.name().map(str::to_owned) else {
            continue;
        };

        let Some(client_name) = field.file_name().map(base_name) else {
            if fields.len() >= server.max_input_vars {
                return Err(input::too_many_fields(server.max_input_vars));
            }
            text_read = text_read.saturating_add(name.len());
            if text_read > text_limit {
                return Err(limits::text_fields_too_large(text_limit));
            }
            let mut text = Vec::new();
            while let Some(chunk) = next_chunk(&mut field, limit).await? {
                text_read = text_read.saturating_add(chunk.len());
                if text_read > text_limit {
                    return Err(limits::text_fields_too_large(text_limit));
                }
                text.extend_from_slice(&chunk);
            }
            fields.push((name, String::from_utf8_lossy(&text).into_owned()));
            continue;
        };
        // As with a text field, a file without a name, such as `[x]`, or nested too deeply is dropped...
        let Some(segments) = input::key_segments(&name).filter(|segments| !segments[0].is_empty()) else {
            continue;
        };
        let first_chunk = next_chunk(&mut field, limit).await?;

        // A file input left empty still sends a part, without a name or content...
        if client_name.is_empty() && first_chunk.is_none() {
            continue;
        }

        // Check the file count before writing so many tiny files can't fill the temporary directory first...
        if files.len() >= server.max_file_uploads {
            return Err(limits::post_too_large(format!(
                "the form uploads more than {} files (`SERVER_MAX_FILE_UPLOADS`)",
                server.max_file_uploads
            )));
        }

        let meta_len = name
            .len()
            .saturating_add(client_name.len())
            .saturating_add(field.content_type().map_or(0, |ct| ct.as_ref().len()));
        text_read = text_read.saturating_add(meta_len);
        if text_read > text_limit {
            return Err(limits::text_fields_too_large(text_limit));
        }

        let file = store(field, first_chunk, client_name, limit).await?;
        files.push((segments, file));
    }

    Ok((input::parse_pairs(fields), files, wire_bytes.load(Ordering::Relaxed)))
}

async fn store(
    mut field: multer::Field<'_>,
    first_chunk: Option<Bytes>,
    client_name: String,
    limit: usize,
) -> Result<UploadedFile> {
    let client_content_type = field.content_type().map(ToString::to_string);
    let temporary = tempfile::Builder::new()
        .prefix("laravel-upload-")
        .tempfile()
        .map_err(|error| crate::error::fail(format!("can't store the upload: {error}")))?;
    let (file, path) = temporary.into_parts();
    let mut file = tokio::fs::File::from_std(file);

    let mut size = 0;
    let mut sniffed = Vec::new();
    let mut chunk = first_chunk;
    while let Some(data) = chunk {
        if sniffed.len() < SNIFFED {
            let wanted = (SNIFFED - sniffed.len()).min(data.len());
            sniffed.extend_from_slice(&data[..wanted]);
        }
        size += data.len();
        file.write_all(&data).await?;
        chunk = next_chunk(&mut field, limit).await?;
    }
    file.flush().await?;

    Ok(UploadedFile(Arc::new(Stored {
        path,
        client_name,
        client_content_type,
        size: size as u64,
        detected: infer::get(&sniffed),
    })))
}

async fn next_chunk(field: &mut multer::Field<'_>, limit: usize) -> Result<Option<Bytes>> {
    loop {
        match field.chunk().await.map_err(|error| multipart_error(&error, limit))? {
            Some(chunk) if chunk.is_empty() => {}
            chunk => return Ok(chunk),
        }
    }
}

fn multipart_error(error: &multer::Error, limit: usize) -> Error {
    let too_large = matches!(error, multer::Error::StreamReadFailed(source) if is_over_limit(&***source));
    let timed_out = matches!(error, multer::Error::StreamReadFailed(source) if is_timed_out(&***source));

    if too_large {
        limits::too_large(BodyKind::Multipart, limit)
    } else if timed_out {
        body_timed_out()
    } else if let multer::Error::HeaderSizeExceeded { limit, .. } = error {
        limits::post_too_large(format!("a multipart part header is larger than {limit} bytes"))
    } else if let multer::Error::TooManyFields { limit } = error {
        limits::post_too_large(format!("the multipart body has more than {limit} parts"))
    } else {
        crate::abort_with(StatusCode::BAD_REQUEST, format!("Invalid multipart body: {error}"))
    }
}

const PEEKED: usize = 64 * 1024;

pub async fn peek_field(body: Body, content_type: &str, name: &str) -> Result<(Option<String>, Body)> {
    let Ok(boundary) = multer::parse_boundary(content_type) else {
        return Ok((None, body));
    };

    let mut peeking = Peeking {
        body,
        read: BytesMut::new(),
        failed: None,
    };

    let value = {
        let stream = futures_util::stream::poll_fn(|cx| peeking.poll_next(cx));
        let mut multipart = multer::Multipart::new(stream, boundary);

        loop {
            match multipart.next_field().await {
                Ok(Some(field)) if field.file_name().is_none() => {
                    let is_wanted = field.name() == Some(name);
                    match field.text().await {
                        Ok(value) if is_wanted => break Some(value),
                        Ok(_) => {}
                        Err(_) => break None,
                    }
                }
                _ => break None,
            }
        }
    };

    let Peeking { body, read, failed } = peeking;
    if failed.as_ref().is_some_and(|error| is_timed_out(error)) {
        return Err(body_timed_out());
    }

    let replayed = futures_util::stream::iter((!read.is_empty()).then_some(Ok(read.freeze())))
        .chain(futures_util::stream::iter(failed.map(Err)))
        .chain(body.into_data_stream());

    Ok((value, Body::from_stream(replayed)))
}

struct Peeking {
    body: Body,
    read: BytesMut,
    failed: Option<axum::Error>,
}

impl Peeking {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Infallible>>> {
        loop {
            if self.read.len() >= PEEKED || self.failed.is_some() {
                return Poll::Ready(None);
            }

            match Pin::new(&mut self.body).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        self.read.extend_from_slice(&data);
                        return Poll::Ready(Some(Ok(data)));
                    }
                }
                Poll::Ready(Some(Err(error))) => self.failed = Some(error),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Attach an uploaded file to an outgoing request. The client streams the file from its temporary
/// path and sends it with its original name. When the file's bytes are in a recognized format, the
/// client also sends the content type detected from them.
///
/// ```no_run
/// use laravel::http::{UploadedFile, client};
///
/// async fn forward(photo: &UploadedFile) -> laravel::Result<&'static str> {
///     client::post("https://example.com/photos")
///         .attach("photo", photo)
///         .ensure_successful()
///         .await?;
///
///     Ok("stored")
/// }
/// ```
impl From<&UploadedFile> for Attachment {
    fn from(file: &UploadedFile) -> Self {
        let attachment = Self::from_path(file.path()).named(file.client_name());

        match file.content_type() {
            Some(mime) => attachment.mime(mime),
            None => attachment,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http_body_util::BodyExt;

    use super::*;

    const CONTENT_TYPE: &str = "multipart/form-data; boundary=b";

    fn form(filler: usize) -> String {
        format!(
            concat!(
                "--b\r\nContent-Disposition: form-data; name=\"bio\"\r\n\r\n{}\r\n",
                "--b\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nPUT\r\n",
                "--b\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\n\r\npng\r\n",
                "--b--\r\n",
            ),
            "x".repeat(filler)
        )
    }

    fn in_pieces(body: &str, size: usize) -> Body {
        let pieces: Vec<Result<Bytes, Infallible>> = body
            .as_bytes()
            .chunks(size)
            .map(|piece| Ok(Bytes::copy_from_slice(piece)))
            .collect();
        Body::from_stream(futures_util::stream::iter(pieces))
    }

    async fn replayed(body: Body) -> String {
        String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_trickled_body_is_parsed_once_and_replayed_whole() {
        let form = form(60_000);

        let (method, body) = tokio::time::timeout(
            Duration::from_secs(5),
            peek_field(in_pieces(&form, 1), CONTENT_TYPE, "_method"),
        )
        .await
        .expect("each byte is parsed once, not once for every byte after it")
        .unwrap();

        assert_eq!(method.as_deref(), Some("PUT"));
        assert_eq!(replayed(body).await, form);
    }

    fn trickled(body: &str, size: usize) -> Body {
        let pieces: Vec<Bytes> = body.as_bytes().chunks(size).map(Bytes::copy_from_slice).collect();
        Body::from_stream(futures_util::stream::unfold(
            pieces.into_iter(),
            |mut pieces| async move {
                let piece = pieces.next()?;
                tokio::task::yield_now().await;
                Some((Ok::<_, Infallible>(piece), pieces))
            },
        ))
    }

    #[tokio::test]
    async fn a_trickled_form_is_scanned_once() {
        let server = crate::config::server::Server::from_env(&crate::config::Env::from_iter([("APP_ENV", "testing")]));
        let form = format!("{}\r\n{}", "-b".repeat(2 << 20), form(4096));

        let (body, files, _) = tokio::time::timeout(
            Duration::from_secs(2),
            read(trickled(&form, 1024), CONTENT_TYPE, usize::MAX, usize::MAX, &server),
        )
        .await
        .expect("each byte is scanned once, not once for every piece after it")
        .expect("the form is valid");

        assert_eq!(body["_method"].as_str(), Some("PUT"));
        assert_eq!(files.len(), 1);
    }

    #[tokio::test]
    async fn only_so_much_is_read_looking_for_the_method() {
        let form = form(PEEKED + 1);

        let (method, body) = peek_field(in_pieces(&form, 1024), CONTENT_TYPE, "_method")
            .await
            .unwrap();

        assert_eq!(method, None);
        assert_eq!(replayed(body).await, form);
    }

    #[tokio::test]
    async fn a_body_timeout_while_peeking_fails_with_408() {
        let chunks: Vec<std::result::Result<Bytes, crate::http::request::BodyTimedOut>> =
            vec![Err(crate::http::request::BodyTimedOut)];
        let body = Body::from_stream(futures_util::stream::iter(chunks));

        let error = peek_field(body, CONTENT_TYPE, "_method").await.unwrap_err();

        assert_eq!(error.status(), StatusCode::REQUEST_TIMEOUT);
    }

    #[tokio::test]
    async fn other_stream_errors_while_peeking_are_left_for_the_next_reader() {
        let start = "--b\r\nContent-Disposition: form-data; name=\"bio\"\r\n\r\nhello";
        let chunks = vec![Ok(Bytes::from(start)), Err(std::io::Error::other("reset"))];

        let (method, mut body) = peek_field(
            Body::from_stream(futures_util::stream::iter(chunks)),
            CONTENT_TYPE,
            "_method",
        )
        .await
        .unwrap();

        assert_eq!(method, None);
        assert_eq!(body.frame().await.unwrap().unwrap().into_data().unwrap(), start);
        assert!(body.frame().await.unwrap().is_err());
    }
}
