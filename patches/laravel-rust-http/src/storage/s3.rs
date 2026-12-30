use super::bucket::{
    Bucket, Head, ListPage, MAX_SERVER_SIDE_COPY_SIZE, Object, Range, backend, invalid_response, refused_delete,
    should_stream_copy,
};
use super::{Metadata, error};
use crate::config::filesystems::S3Disk;
use crate::{Error, Result};
use aws_sdk_s3::{
    Client,
    config::{Credentials, Region, timeout::TimeoutConfig},
    error::ProvideErrorMetadata,
    operation::put_object::builders::PutObjectFluentBuilder,
    primitives::{ByteStream as AwsStream, DateTime},
    types::{CompletedMultipartUpload, CompletedPart, Delete, ObjectIdentifier},
};
use aws_smithy_http_client::tls::{Provider, rustls_provider::CryptoMode};
use bytes::Bytes;
use std::{sync::Arc, time::SystemTime};

/// An S3 disk's client and bucket, for sending requests that [`Disk`](super::Disk) has no method
/// for. [`Disk::s3_bucket`](super::Disk::s3_bucket) returns it.
#[derive(Clone, Debug)]
pub struct S3Bucket {
    /// The client that the disk sends its own requests with.
    pub client: Client,
    /// The bucket's name.
    pub bucket: String,
    prefix: String,
}

impl S3Bucket {
    /// Returns the object key of a path on the disk, which starts with the disk's prefix.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path.
    #[track_caller]
    pub fn key(&self, path: &str) -> Result<String> {
        Ok(format!("{}{}", self.prefix, super::disk::normalize(path, false)?))
    }
}

/// Sets the disk's encryption and storage class on a request that creates an object.
macro_rules! with_write_options {
    ($request:expr, $config:expr) => {
        $request
            .set_server_side_encryption($config.server_side_encryption.as_deref().map(Into::into))
            .set_ssekms_key_id($config.kms_key_id.clone())
            .set_bucket_key_enabled($config.bucket_key_enabled.then_some(true))
            .set_storage_class($config.storage_class.as_deref().map(Into::into))
    };
}

#[derive(Clone)]
pub(crate) struct S3 {
    pub config: Arc<S3Disk>,
    client: Arc<tokio::sync::OnceCell<Client>>,
}

impl S3 {
    pub fn new(mut config: S3Disk) -> Result<Self> {
        config.prefix = super::disk::normalize(config.prefix.trim_matches('/'), true)?;
        if !config.prefix.is_empty() {
            config.prefix.push('/');
        }
        Ok(Self {
            config: Arc::new(config),
            client: Arc::new(tokio::sync::OnceCell::new()),
        })
    }

    pub fn key(&self, path: &str) -> String {
        format!("{}{path}", self.config.prefix)
    }

    pub fn public_url(&self) -> Result<String> {
        let mut url = self.bucket_url()?;
        if !self.config.prefix.is_empty() {
            url.truncate(url.trim_end_matches('/').len());
            url.push('/');
            url.push_str(&super::web::encode(&self.config.prefix));
        }
        Ok(url)
    }

    fn bucket_url(&self) -> Result<String> {
        if let Some(url) = &self.config.public_url {
            return Ok(url.clone());
        }
        let Some(endpoint) = &self.config.endpoint else {
            let (bucket, region) = (&self.config.bucket, &self.config.region);
            return Ok(if self.config.path_style {
                format!("https://s3.{region}.amazonaws.com/{bucket}")
            } else {
                format!("https://{bucket}.s3.{region}.amazonaws.com")
            });
        };
        if self.config.path_style {
            return Ok(format!("{}/{}", endpoint.trim_end_matches('/'), self.config.bucket));
        }
        let mut url = url::Url::parse(endpoint).expect("validated S3 endpoint");
        let host = format!("{}.{}", self.config.bucket, url.host_str().expect("validated S3 host"));
        url.set_host(Some(&host)).map_err(|error| {
            error::config(format!(
                "the S3 bucket `{}` can't be a host name: {error}",
                self.config.bucket
            ))
        })?;
        Ok(url.to_string().trim_end_matches('/').to_owned())
    }

    async fn client(&self) -> &Client {
        self.client
            .get_or_init(|| async {
                let mut timeouts = TimeoutConfig::builder();
                if let Some(timeout) = self.config.connect_timeout {
                    timeouts = timeouts.connect_timeout(*timeout);
                }
                if let Some(timeout) = self.config.timeout {
                    timeouts = timeouts.operation_attempt_timeout(*timeout);
                }
                let mut config = aws_config::defaults(aws_config::BehaviorVersion::latest())
                    .timeout_config(timeouts.build())
                    .http_client(
                        aws_smithy_http_client::Builder::new()
                            .tls_provider(Provider::Rustls(CryptoMode::AwsLc))
                            .build_https(),
                    )
                    .region(Region::new(self.config.region.clone()));
                if let Some(credentials) = &self.config.credentials {
                    config = config.credentials_provider(Credentials::new(
                        &credentials.access_key,
                        &credentials.secret_key,
                        credentials.session_token.clone(),
                        None,
                        "storage-config",
                    ));
                }
                let config = config.load().await;
                let mut config = aws_sdk_s3::config::Builder::from(&config).force_path_style(self.config.path_style);
                if let Some(endpoint) = &self.config.endpoint {
                    config = config.endpoint_url(endpoint);
                }
                Client::from_conf(config.build())
            })
            .await
    }

    pub async fn bucket(&self) -> S3Bucket {
        S3Bucket {
            client: self.client().await.clone(),
            bucket: self.config.bucket.clone(),
            prefix: self.config.prefix.clone(),
        }
    }

    async fn put_object(&self, path: &str) -> PutObjectFluentBuilder {
        let request = self
            .client()
            .await
            .put_object()
            .bucket(&self.config.bucket)
            .key(self.key(path));

        with_write_options!(request, self.config)
    }

    pub async fn copy_from(&self, source: &Self, path: &str, destination: &str) -> Result<bool> {
        if self.config.endpoint != source.config.endpoint || self.config.region != source.config.region {
            return Ok(false);
        }
        if source.metadata(path).await?.size > MAX_SERVER_SIDE_COPY_SIZE {
            return Ok(false);
        }

        let key = super::web::encode(&source.key(path));
        let request = self
            .client()
            .await
            .copy_object()
            .bucket(&self.config.bucket)
            .key(self.key(destination))
            .copy_source(format!("{}/{key}", source.config.bucket));
        match with_write_options!(request, self.config).send().await {
            Ok(_) => Ok(true),
            Err(error) if should_stream_copy(error.as_service_error().and_then(|e| e.code())) => Ok(false),
            Err(error) => Err(backend(error)),
        }
    }

    pub(super) async fn presign(
        &self,
        path: &str,
        expires: SystemTime,
        operation: super::web::Operation<'_>,
    ) -> Result<super::web::SignedRequest> {
        let duration = expires
            .duration_since(SystemTime::now())
            .map_err(|_| error::unsupported("S3 can't sign a URL whose expiration has passed"))?;
        let config = aws_sdk_s3::presigning::PresigningConfig::expires_in(duration).map_err(backend)?;
        let request = match operation {
            super::web::Operation::Upload(content_type) => self
                .put_object(path)
                .await
                .set_content_type(content_type.map(str::to_owned))
                .presigned(config)
                .await
                .map_err(backend)?,
            super::web::Operation::Download {
                disposition,
                content_type,
            } => self
                .client()
                .await
                .get_object()
                .bucket(&self.config.bucket)
                .key(self.key(path))
                .set_response_content_disposition(disposition.map(str::to_owned))
                .set_response_content_type(content_type.map(str::to_owned))
                .presigned(config)
                .await
                .map_err(backend)?,
        };
        let mut headers = http::HeaderMap::new();
        for (name, value) in request.headers() {
            headers.insert(
                http::header::HeaderName::from_bytes(name.as_bytes()).map_err(backend)?,
                http::HeaderValue::from_str(value).map_err(backend)?,
            );
        }
        Ok(super::web::SignedRequest {
            url: request.uri().to_string(),
            method: operation.method(),
            headers,
        })
    }
}

impl Bucket for S3 {
    async fn head(&self, key: &str) -> Result<Head> {
        let output = self
            .client()
            .await
            .head_object()
            .bucket(&self.config.bucket)
            .key(self.key(key))
            .send()
            .await
            .map_err(|e| {
                if e.as_service_error().is_some_and(|e| e.is_not_found()) {
                    error::not_found(key)
                } else {
                    backend(e)
                }
            })?;
        Ok(Head {
            metadata: metadata(output.content_length(), output.content_type(), output.last_modified()),
            etag: output.e_tag().map(str::to_owned),
        })
    }

    async fn get(&self, key: &str, range: Option<&Range>) -> Result<Object> {
        let mut request = self
            .client()
            .await
            .get_object()
            .bucket(&self.config.bucket)
            .key(self.key(key));
        if let Some(range) = range {
            request = request.range(range.header()).if_match(&range.etag);
        }
        let output = request.send().await.map_err(|e| {
            if e.as_service_error().is_some_and(|e| e.is_no_such_key()) {
                error::not_found(key)
            } else {
                backend(e)
            }
        })?;
        let metadata = metadata(output.content_length(), output.content_type(), output.last_modified());
        let content_range = output.content_range().map(str::to_owned);
        let mut body = output.body;
        Ok(Object {
            metadata,
            content_range,
            stream: Box::pin(async_stream::try_stream! {
                while let Some(chunk) = body.next().await { yield chunk.map_err(backend)?; }
            }),
        })
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<()> {
        self.put_object(key)
            .await
            .set_content_type(content_type(key))
            .body(AwsStream::from(body))
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.client()
            .await
            .delete_object()
            .bucket(&self.config.bucket)
            .key(self.key(key))
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn delete_batch(&self, keys: &[String]) -> Result<Vec<(String, Error)>> {
        let objects = keys
            .iter()
            .map(|key| ObjectIdentifier::builder().key(self.key(key)).build())
            .collect::<std::result::Result<_, _>>()
            .map_err(backend)?;
        let delete = Delete::builder()
            .set_objects(Some(objects))
            .quiet(true)
            .build()
            .map_err(backend)?;
        let output = self
            .client()
            .await
            .delete_objects()
            .bucket(&self.config.bucket)
            .delete(delete)
            .send()
            .await
            .map_err(backend)?;
        output
            .errors()
            .iter()
            .map(|error| {
                let key = error.key().and_then(|key| key.strip_prefix(&self.config.prefix));
                refused_delete(
                    key.map(str::to_owned),
                    error.code().unwrap_or_default(),
                    error.message().unwrap_or_default(),
                )
            })
            .collect()
    }

    async fn list_page(&self, prefix: &str, delimiter: bool, max_keys: u16, token: Option<&str>) -> Result<ListPage> {
        let mut request = self
            .client()
            .await
            .list_objects_v2()
            .bucket(&self.config.bucket)
            .prefix(self.key(prefix))
            .set_continuation_token(token.map(str::to_owned))
            .max_keys(i32::from(max_keys));
        if delimiter {
            request = request.delimiter("/");
        }
        let page = request.send().await.map_err(backend)?;
        let relative = |key: &str| {
            key.strip_prefix(&self.config.prefix)
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
        };
        Ok(ListPage {
            keys: page
                .contents()
                .iter()
                .filter_map(|object| object.key())
                .filter_map(relative)
                .collect(),
            prefixes: page
                .common_prefixes()
                .iter()
                .filter_map(|prefix| prefix.prefix())
                .filter_map(relative)
                .collect(),
            token: page.next_continuation_token().map(str::to_owned),
        })
    }

    async fn start_upload(&self, key: &str) -> Result<String> {
        let request = self
            .client()
            .await
            .create_multipart_upload()
            .bucket(&self.config.bucket)
            .key(self.key(key))
            .set_content_type(content_type(key));
        let output = with_write_options!(request, self.config)
            .send()
            .await
            .map_err(backend)?;
        output
            .upload_id()
            .map(str::to_owned)
            .ok_or_else(|| invalid_response("didn't return a multipart upload ID"))
    }

    async fn upload_part(&self, key: &str, id: &str, number: usize, body: Bytes) -> Result<String> {
        let output = self
            .client()
            .await
            .upload_part()
            .bucket(&self.config.bucket)
            .key(self.key(key))
            .upload_id(id)
            .part_number(part_number(number))
            .body(AwsStream::from(body))
            .send()
            .await
            .map_err(backend)?;
        output
            .e_tag()
            .map(str::to_owned)
            .ok_or_else(|| invalid_response("didn't return a part ETag"))
    }

    async fn complete_upload(&self, key: &str, id: &str, etags: &[String]) -> Result<()> {
        let parts = etags
            .iter()
            .enumerate()
            .map(|(index, etag)| {
                CompletedPart::builder()
                    .part_number(part_number(index + 1))
                    .e_tag(etag)
                    .build()
            })
            .collect();
        self.client()
            .await
            .complete_multipart_upload()
            .bucket(&self.config.bucket)
            .key(self.key(key))
            .upload_id(id)
            .multipart_upload(CompletedMultipartUpload::builder().set_parts(Some(parts)).build())
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<()> {
        self.client()
            .await
            .abort_multipart_upload()
            .bucket(&self.config.bucket)
            .key(self.key(key))
            .upload_id(id)
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }
}

fn metadata(length: Option<i64>, content_type: Option<&str>, last_modified: Option<&DateTime>) -> Metadata {
    Metadata {
        size: length.unwrap_or(0).max(0) as u64,
        content_type: content_type.map(str::to_owned),
        last_modified: last_modified.and_then(|time| SystemTime::try_from(*time).ok()),
    }
}

fn content_type(key: &str) -> Option<String> {
    mime_guess::from_path(key).first_raw().map(str::to_owned)
}

/// A part's number, which [`Bucket::write`] keeps within 10,000.
fn part_number(number: usize) -> i32 {
    i32::try_from(number).expect("a multipart upload has at most 10,000 parts")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::ToSpan;
    use rstest::rstest;
    use std::time::Duration;

    const SDK_CONNECT_TIMEOUT: Duration = Duration::from_millis(3100);

    #[rstest]
    #[case::by_default(S3Disk::new("reports", "us-east-1"), Some(SDK_CONNECT_TIMEOUT), None)]
    #[case::with_a_timeout(
        S3Disk::new("reports", "us-east-1").timeout(30.seconds()),
        Some(SDK_CONNECT_TIMEOUT),
        Some(Duration::from_secs(30))
    )]
    #[case::with_both(
        S3Disk::new("reports", "us-east-1").connect_timeout(1.seconds()).timeout(30.seconds()),
        Some(Duration::from_secs(1)),
        Some(Duration::from_secs(30))
    )]
    #[tokio::test]
    async fn clients_time_out_as_the_disk_says(
        #[case] disk: S3Disk,
        #[case] connect: Option<Duration>,
        #[case] attempt: Option<Duration>,
    ) {
        let s3 = S3::new(disk.credentials("storage-test", "storage-test-secret")).unwrap();
        let timeouts = s3.client().await.config().timeout_config().unwrap();

        assert_eq!(timeouts.connect_timeout(), connect);
        assert_eq!(timeouts.operation_attempt_timeout(), attempt);
        assert_eq!(timeouts.read_timeout(), None);
        assert_eq!(timeouts.operation_timeout(), None);
    }
}
