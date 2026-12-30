//! What the S3 and Laravel Cloud drivers share. Both store objects in a bucket with S3's API, so
//! each driver sends the API's requests, and this module reads, writes, and lists through them.

use super::{ByteStream, EntryStream, Metadata, ReadFile, error};
use crate::{Error, Result};
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt, TryStreamExt};
use std::future::Future;

/// The size of each part of a multipart upload, which also decides when a write uses one.
const PART: usize = 8 * 1024 * 1024;
/// The most parts that a multipart upload may have.
const MAX_PARTS: usize = 10_000;
/// The most objects that one request may delete.
const MAX_DELETES: usize = 1000;

pub(super) const MAX_SERVER_SIDE_COPY_SIZE: u64 = 5 * 1024 * 1024 * 1024;

/// An object's metadata, from a `HEAD` request.
pub(super) struct Head {
    pub metadata: Metadata,
    pub etag: Option<String>,
}

/// The bytes of an object that a `GET` request selects, which the object's ETag must still match.
pub(super) struct Range {
    pub start: u64,
    pub length: u64,
    pub etag: String,
}

impl Range {
    /// The request's `Range` header value.
    pub fn header(&self) -> String {
        format!("bytes={}-{}", self.start, self.start + self.length - 1)
    }
}

/// An object, or the part of it that a [`Range`] selects, from a `GET` request.
pub(super) struct Object {
    /// The object's metadata, with the size of the response's body.
    pub metadata: Metadata,
    /// The response's `Content-Range` header, for a partial response.
    pub content_range: Option<String>,
    pub stream: ByteStream,
}

/// One page of keys under a prefix.
pub(super) struct ListPage {
    pub keys: Vec<String>,
    /// The common prefixes, each ending with `/`, when the listing groups keys into directories.
    pub prefixes: Vec<String>,
    /// The continuation token of the next page.
    pub token: Option<String>,
}

/// A bucket's requests. A missing object fails [`head`](Self::head) and [`get`](Self::get) with
/// [`NotFound`](super::NotFound).
pub(super) trait Bucket: Clone + Send + Sync + 'static {
    fn head(&self, key: &str) -> impl Future<Output = Result<Head>> + Send;

    fn get(&self, key: &str, range: Option<&Range>) -> impl Future<Output = Result<Object>> + Send;

    fn put(&self, key: &str, body: Bytes) -> impl Future<Output = Result<()>> + Send;

    fn delete(&self, key: &str) -> impl Future<Output = Result<()>> + Send;

    /// Deletes up to [`MAX_DELETES`] objects with one request, and returns the keys that the
    /// bucket refused to delete.
    fn delete_batch(&self, keys: &[String]) -> impl Future<Output = Result<Vec<(String, Error)>>> + Send;

    /// Lists up to `max_keys` keys under `prefix`, grouping them at `/` when `delimiter` is set.
    fn list_page(
        &self,
        prefix: &str,
        delimiter: bool,
        max_keys: u16,
        token: Option<&str>,
    ) -> impl Future<Output = Result<ListPage>> + Send;

    /// Starts a multipart upload and returns its ID.
    fn start_upload(&self, key: &str) -> impl Future<Output = Result<String>> + Send;

    /// Uploads the part with this number, counting from 1, and returns its ETag.
    fn upload_part(
        &self,
        key: &str,
        id: &str,
        number: usize,
        body: Bytes,
    ) -> impl Future<Output = Result<String>> + Send;

    /// Completes a multipart upload from its parts' ETags, in order.
    fn complete_upload(&self, key: &str, id: &str, etags: &[String]) -> impl Future<Output = Result<()>> + Send;

    fn abort_upload(&self, key: &str, id: &str) -> impl Future<Output = Result<()>> + Send;

    /// Reads an object, or the single byte range that a `Range` header value selects. A range
    /// that the object can't satisfy reads nothing.
    fn read_range(&self, key: &str, range: Option<&str>) -> impl Future<Output = Result<ReadFile>> + Send {
        async move {
            let mut selected = None;
            if range.is_some() {
                let head = self.head(key).await?;
                let size = head.metadata.size;
                match super::web::byte_range(range, size) {
                    Ok(Some((start, length))) => {
                        let etag = head
                            .etag
                            .ok_or_else(|| invalid_response("sent a HEAD response without an ETag"))?;
                        selected = Some((Range { start, length, etag }, size));
                    }
                    Err(()) => {
                        return Ok(ReadFile {
                            metadata: head.metadata,
                            stream: Box::pin(futures_util::stream::empty()),
                        });
                    }
                    Ok(None) => {}
                }
            }

            let mut object = self.get(key, selected.as_ref().map(|(range, _)| range)).await?;
            if let Some((range, size)) = selected {
                let expected = format!("bytes {}-{}/{size}", range.start, range.start + range.length - 1);
                if object.content_range.as_deref() != Some(expected.as_str()) || object.metadata.size != range.length {
                    return Err(invalid_response("returned an unexpected byte range"));
                }
                object.metadata.size = size;
            }

            Ok(ReadFile {
                metadata: object.metadata,
                stream: object.stream,
            })
        }
    }

    fn metadata(&self, key: &str) -> impl Future<Output = Result<Metadata>> + Send {
        async move { Ok(self.head(key).await?.metadata) }
    }

    /// Writes a stream to an object. A stream of up to one part is a single `PUT`, and a longer
    /// one is a multipart upload, which a failure aborts.
    fn write(&self, key: &str, stream: ByteStream) -> impl Future<Output = Result<()>> + Send {
        async move {
            let mut parts = std::pin::pin!(parts(stream));
            let first = parts.try_next().await?.unwrap_or_default();
            if first.len() < PART {
                return self.put(key, first).await;
            }

            let mut upload = Upload {
                bucket: self,
                key,
                id: Some(self.start_upload(key).await?),
            };
            let id = upload.id.as_deref().expect("the upload is active");
            let mut etags = Vec::new();
            let mut part = Some(first);
            while let Some(body) = part {
                if etags.len() == MAX_PARTS {
                    return Err(error::unsupported(
                        "streaming writes to a bucket are limited to 10,000 eight-MiB parts",
                    ));
                }
                etags.push(self.upload_part(key, id, etags.len() + 1, body).await?);
                part = parts.try_next().await?;
            }
            self.complete_upload(key, id, &etags).await?;
            upload.id = None;

            Ok(())
        }
    }

    /// Deletes objects in batches, and returns the keys that couldn't be deleted. A failed request
    /// fails its own batch, and the later batches are still sent.
    fn delete_many(&self, keys: &[String]) -> impl Future<Output = Vec<(String, Error)>> + Send {
        async move {
            let mut failures = Vec::new();
            for batch in keys.chunks(MAX_DELETES) {
                match self.delete_batch(batch).await {
                    Ok(refused) => failures.extend(refused),
                    Err(error) => failures.extend(batch.iter().map(|key| (key.clone(), error.clone()))),
                }
            }

            failures
        }
    }

    /// Writes an empty object named after the directory with a trailing `/`, since a bucket has
    /// no directories, only shared key prefixes.
    fn make_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        async move { self.put(&format!("{path}/"), Bytes::new()).await }
    }

    fn directory_exists(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        async move {
            let page = self.list_page(&format!("{path}/"), false, 1, None).await?;
            Ok(!page.keys.is_empty())
        }
    }

    fn delete_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        async move {
            let prefix = format!("{path}/");
            let mut token = None;
            loop {
                let page = self.list_page(&prefix, false, 1000, token.as_deref()).await?;
                let failures = self.delete_many(&page.keys).await;
                if !failures.is_empty() {
                    return Err(error::delete_failed(failures));
                }
                token = page.token;
                if token.is_none() {
                    return Ok(());
                }
            }
        }
    }

    fn list(self, path: String, recursive: bool, directories: bool) -> EntryStream {
        let prefix = if path.is_empty() { path } else { format!("{path}/") };
        list_prefix(self, prefix, recursive, directories)
    }
}

fn list_prefix<B: Bucket>(bucket: B, prefix: String, recursive: bool, directories: bool) -> EntryStream {
    Box::pin(async_stream::try_stream! {
        let mut token = None;
        loop {
            let page = bucket.list_page(&prefix, !recursive || directories, 1000, token.as_deref()).await?;
            if directories {
                for directory in page.prefixes {
                    yield directory.trim_end_matches('/').to_owned();
                    if recursive {
                        let mut entries = list_prefix(bucket.clone(), directory, true, true);
                        while let Some(entry) = entries.next().await { yield entry?; }
                    }
                }
            } else {
                for key in page.keys {
                    if !key.ends_with('/') { yield key; }
                }
            }
            token = page.token;
            if token.is_none() { break; }
        }
    })
}

/// Splits a stream into the parts of a multipart upload: parts of exactly [`PART`] bytes, then
/// any bytes left over.
fn parts(mut stream: ByteStream) -> impl Stream<Item = Result<Bytes>> + Send {
    async_stream::try_stream! {
        let mut buffer = BytesMut::with_capacity(PART);
        while let Some(chunk) = stream.next().await {
            let mut chunk = chunk?;
            while !chunk.is_empty() {
                let count = (PART - buffer.len()).min(chunk.len());
                buffer.extend_from_slice(&chunk.split_to(count));
                if buffer.len() == PART {
                    yield buffer.split().freeze();
                }
            }
        }
        if !buffer.is_empty() {
            yield buffer.freeze();
        }
    }
}

/// A multipart upload in progress. Dropping it before it completes aborts the upload, so the
/// bucket doesn't keep the parts.
struct Upload<'a, B: Bucket> {
    bucket: &'a B,
    key: &'a str,
    id: Option<String>,
}

impl<B: Bucket> Drop for Upload<'_, B> {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let (bucket, key) = (self.bucket.clone(), self.key.to_owned());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = bucket.abort_upload(&key, &id).await;
            });
        }
    }
}

#[track_caller]
pub(super) fn backend(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::from(error).context("the storage backend failed")
}

pub(super) fn invalid_response(reason: &str) -> Error {
    backend(std::io::Error::other(format!("the bucket {reason}")))
}

pub(super) fn should_stream_copy(code: Option<&str>) -> bool {
    matches!(code, Some("AccessDenied" | "NotImplemented"))
}

/// A key that the bucket refused to delete, from an error in its response to a batch. An error
/// without a key fails the whole batch.
pub(super) fn refused_delete(key: Option<String>, code: &str, message: &str) -> Result<(String, Error)> {
    let error = invalid_response(&format!("refused to delete the object ({code}): {message}"));
    match key {
        Some(key) => Ok((key, error)),
        None => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streams_split_into_full_parts_and_a_remainder() {
        let chunks = [vec![1; PART - 1], vec![2; 2], vec![3; PART]];
        let stream: ByteStream = Box::pin(futures_util::stream::iter(chunks.map(|chunk| Ok(Bytes::from(chunk)))));
        let sizes: Vec<usize> = parts(stream).map_ok(|part| part.len()).try_collect().await.unwrap();

        assert_eq!(sizes, [PART, PART, 1]);
    }
}
