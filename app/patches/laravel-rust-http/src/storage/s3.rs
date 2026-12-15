use super::bucket::{Bucket, Head, ListPage, Object, Range, backend, invalid_response};
use super::{Metadata, error};
use crate::Result;
use crate::config::filesystems::S3Disk;
use aws_sdk_s3::{
    Client,
    config::{Credentials, Region},
    primitives::{ByteStream as AwsStream, DateTime},
    types::{CompletedMultipartUpload, CompletedPart},
};
use aws_smithy_http_client::tls::{Provider, rustls_provider::CryptoMode};
use bytes::Bytes;
use std::{sync::Arc, time::SystemTime};

#[derive(Clone)]
pub(crate) struct S3 {
    pub config: S3Disk,
    client: Arc<tokio::sync::OnceCell<Client>>,
}

impl S3 {
    pub fn new(config: S3Disk) -> Self {
        Self {
            config,
            client: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    pub fn public_url(&self) -> Result<String> {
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
                let mut config = aws_config::defaults(aws_config::BehaviorVersion::latest())
                    .http_client(
                        aws_smithy_http_client::Builder::new()
                            .tls_provider(Provider::Rustls(CryptoMode::Ring))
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

    pub async fn copy_from(&self, source: &Self, path: &str, destination: &str) -> Result<bool> {
        if self.config.endpoint != source.config.endpoint || self.config.region != source.config.region {
            return Ok(false);
        }
        if source.metadata(path).await?.size > 5 * 1024 * 1024 * 1024 {
            return Ok(false);
        }
        let key = path
            .split('/')
            .map(crate::routing::url::encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        let result = self
            .client()
            .await
            .copy_object()
            .bucket(&self.config.bucket)
            .key(destination)
            .copy_source(format!("{}/{key}", source.config.bucket))
            .send()
            .await;
        match result {
            Ok(_) => Ok(true),
            Err(error) => {
                use aws_sdk_s3::error::ProvideErrorMetadata;
                if error
                    .as_service_error()
                    .is_some_and(|error| matches!(error.code(), Some("AccessDenied" | "NotImplemented")))
                {
                    Ok(false)
                } else {
                    Err(backend(error))
                }
            }
        }
    }

    pub async fn presign(&self, path: &str, expires: SystemTime, upload: bool) -> Result<super::web::SignedRequest> {
        let duration = expires
            .duration_since(SystemTime::now())
            .map_err(|_| error::unsupported("S3 can't sign a URL whose expiration has passed"))?;
        let config = aws_sdk_s3::presigning::PresigningConfig::expires_in(duration).map_err(backend)?;
        let client = self.client().await;
        let request = if upload {
            client
                .put_object()
                .bucket(&self.config.bucket)
                .key(path)
                .presigned(config)
                .await
                .map_err(backend)?
        } else {
            client
                .get_object()
                .bucket(&self.config.bucket)
                .key(path)
                .presigned(config)
                .await
                .map_err(backend)?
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
            method: if upload { http::Method::PUT } else { http::Method::GET },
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
            .key(key)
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
        let mut request = self.client().await.get_object().bucket(&self.config.bucket).key(key);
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
        self.client()
            .await
            .put_object()
            .bucket(&self.config.bucket)
            .key(key)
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
            .key(key)
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn list_page(&self, prefix: &str, delimiter: bool, max_keys: u16, token: Option<&str>) -> Result<ListPage> {
        let mut request = self
            .client()
            .await
            .list_objects_v2()
            .bucket(&self.config.bucket)
            .prefix(prefix)
            .set_continuation_token(token.map(str::to_owned))
            .max_keys(i32::from(max_keys));
        if delimiter {
            request = request.delimiter("/");
        }
        let page = request.send().await.map_err(backend)?;
        Ok(ListPage {
            keys: page
                .contents()
                .iter()
                .filter_map(|object| object.key())
                .map(str::to_owned)
                .collect(),
            prefixes: page
                .common_prefixes()
                .iter()
                .filter_map(|prefix| prefix.prefix())
                .map(str::to_owned)
                .collect(),
            token: page.next_continuation_token().map(str::to_owned),
        })
    }

    async fn start_upload(&self, key: &str) -> Result<String> {
        let output = self
            .client()
            .await
            .create_multipart_upload()
            .bucket(&self.config.bucket)
            .key(key)
            .set_content_type(content_type(key))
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
            .key(key)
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
            .key(key)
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
            .key(key)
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
