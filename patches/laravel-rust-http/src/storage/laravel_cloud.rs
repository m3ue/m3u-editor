//! The `laravel-cloud` driver, which stores files in Laravel Cloud Object Storage through its
//! S3-compatible API. Requests are signed with AWS Signature Version 4 and sent with `reqwest`,
//! so the driver needs neither the AWS SDK nor a Cargo feature.

use super::bucket::{
    Bucket, Head, ListPage, MAX_SERVER_SIDE_COPY_SIZE, Object, Range, backend, invalid_response, refused_delete,
    should_stream_copy,
};
use super::{Metadata, error};
use crate::config::filesystems::LaravelCloudDisk;
use crate::{Error, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::StreamExt;
use hmac::{Hmac, KeyInit, Mac};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use md5::Md5;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// The bytes that SigV4 leaves unencoded in paths and query strings: letters, digits, `-`, `.`,
/// `_`, and `~`.
const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
/// The longest that a presigned URL can stay valid, seven days.
const MAX_PRESIGNED_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Clone)]
pub(crate) struct LaravelCloud {
    pub config: Arc<LaravelCloudDisk>,
    client: Arc<OnceLock<reqwest::Client>>,
}

/// An error response from the bucket, such as `403 AccessDenied`.
#[derive(Debug)]
struct ServiceError {
    status: StatusCode,
    code: String,
    message: String,
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Laravel Cloud Object Storage responded with {}", self.status)?;
        if !self.code.is_empty() {
            write!(f, " ({})", self.code)?;
        }
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for ServiceError {}

fn service_code(error: &crate::Error) -> Option<&str> {
    error
        .chain()
        .find_map(|error| error.downcast_ref::<ServiceError>())
        .map(|error| error.code.as_str())
}

impl LaravelCloud {
    pub fn new(config: LaravelCloudDisk) -> Self {
        Self {
            config: Arc::new(config),
            client: Arc::new(OnceLock::new()),
        }
    }

    fn client(&self) -> Result<&reqwest::Client> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        crate::tls::install_crypto_provider();
        let client = reqwest::Client::builder().build().map_err(backend)?;
        Ok(self.client.get_or_init(|| client))
    }

    /// The request path of an object, or of the bucket for an empty key.
    fn path(&self, key: &str) -> String {
        let mut path = format!("/{}", encode(&self.config.bucket));
        if !key.is_empty() {
            path.push('/');
            path.push_str(&encode_path(key));
        }
        path
    }

    fn url(&self, path: &str, query: &str) -> Result<url::Url> {
        let mut url = format!("{}{path}", self.config.endpoint.trim_end_matches('/'));
        if !query.is_empty() {
            url.push('?');
            url.push_str(query);
        }
        url::Url::parse(&url).map_err(backend)
    }

    /// Signs and sends a request. A response with an error status fails with its code and message,
    /// and a missing object fails with [`NotFound`](super::NotFound).
    async fn send(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        mut headers: HeaderMap,
        body: Bytes,
    ) -> Result<reqwest::Response> {
        let url = self.url(&self.path(key), &canonical_query(query))?;
        let date = amz_date(SystemTime::now())?;
        let payload = hex::encode(Sha256::digest(&body));
        // R2 rejects a `PUT` or `POST` without a length, and `reqwest` sends none for an empty body...
        if matches!(method, Method::PUT | Method::POST) {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        }
        headers.insert("x-amz-date", HeaderValue::from_str(&date).map_err(backend)?);
        headers.insert(
            "x-amz-content-sha256",
            HeaderValue::from_str(&payload).map_err(backend)?,
        );
        if let Some(token) = &self.config.credentials.session_token {
            headers.insert("x-amz-security-token", HeaderValue::from_str(token).map_err(backend)?);
        }
        let mut signed = BTreeMap::from([("host".to_owned(), host(&url))]);
        for (name, value) in &headers {
            let value = value.to_str().map_err(backend)?.trim().to_owned();
            signed.insert(name.as_str().to_owned(), value);
        }
        let scope = scope(&date, &self.config.region);
        let (names, signature) = sign(
            &self.config.credentials.secret_key,
            &self.config.region,
            &date,
            &method,
            &url,
            &signed,
            &payload,
        );
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            self.config.credentials.access_key
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&authorization).map_err(backend)?,
        );
        let response = self
            .client()?
            .request(method.clone(), url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(backend)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let xml = response.text().await.unwrap_or_default();
        let code = element(&xml, "Code").unwrap_or_default();
        if status == StatusCode::NOT_FOUND && (method == Method::HEAD || code == "NoSuchKey") {
            return Err(error::not_found(key));
        }
        Err(backend(ServiceError {
            status,
            code,
            message: element(&xml, "Message").unwrap_or_default(),
        }))
    }

    pub fn public_url(&self) -> Option<String> {
        self.config.public_url.clone()
    }

    pub async fn copy_from(&self, source: &Self, path: &str, destination: &str) -> Result<bool> {
        if self.config.endpoint != source.config.endpoint {
            return Ok(false);
        }
        if source.metadata(path).await?.size > MAX_SERVER_SIDE_COPY_SIZE {
            return Ok(false);
        }

        let mut headers = HeaderMap::new();
        let copy_source = format!("/{}/{}", encode(&source.config.bucket), encode_path(path));
        headers.insert(
            "x-amz-copy-source",
            HeaderValue::from_str(&copy_source).map_err(backend)?,
        );
        let result = match self.send(Method::PUT, destination, &[], headers, Bytes::new()).await {
            Ok(response) => succeeded(response).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => Ok(true),
            Err(error) if should_stream_copy(service_code(&error)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn presign(
        &self,
        path: &str,
        expires: SystemTime,
        operation: super::web::Operation<'_>,
    ) -> Result<super::web::SignedRequest> {
        let now = SystemTime::now();
        let seconds = expires
            .duration_since(now)
            .map_err(|_| error::unsupported("Laravel Cloud can't sign a URL whose expiration has passed"))?;
        // `expires` was computed a moment ago, so `5.minutes()` leaves a hair under 300 seconds...
        let seconds = (seconds + std::time::Duration::from_millis(500)).as_secs().max(1);
        if seconds > MAX_PRESIGNED_SECONDS {
            return Err(error::unsupported(
                "Laravel Cloud can't sign a URL that lasts more than seven days",
            ));
        }
        let method = operation.method();
        let mut url = self.url(&self.path(path), "")?;
        let mut headers = BTreeMap::from([("host".to_owned(), host(&url))]);
        let mut required = HeaderMap::new();
        if let super::web::Operation::Upload(Some(value)) = operation {
            required.insert(header::CONTENT_TYPE, HeaderValue::try_from(value)?);
            let canonical = value
                .split(' ')
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            headers.insert("content-type".into(), canonical);
        }
        let names = signed_header_names(&headers);
        let date = amz_date(now)?;
        let scope = scope(&date, &self.config.region);
        let credential = format!("{}/{scope}", self.config.credentials.access_key);
        let expires = seconds.to_string();
        let mut query = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", credential.as_str()),
            ("X-Amz-Date", date.as_str()),
            ("X-Amz-Expires", expires.as_str()),
            ("X-Amz-SignedHeaders", names.as_str()),
        ];
        if let Some(token) = &self.config.credentials.session_token {
            query.push(("X-Amz-Security-Token", token));
        }
        query.extend(operation.response_parameters());
        url.set_query(Some(&canonical_query(&query)));
        let (_, signature) = sign(
            &self.config.credentials.secret_key,
            &self.config.region,
            &date,
            &method,
            &url,
            &headers,
            "UNSIGNED-PAYLOAD",
        );
        Ok(super::web::SignedRequest {
            url: format!("{url}&X-Amz-Signature={signature}"),
            method,
            headers: required,
        })
    }
}

impl Bucket for LaravelCloud {
    async fn head(&self, key: &str) -> Result<Head> {
        let response = self
            .send(Method::HEAD, key, &[], HeaderMap::new(), Bytes::new())
            .await?;
        Ok(Head {
            metadata: response_metadata(response.headers()),
            etag: text(response.headers(), header::ETAG).map(str::to_owned),
        })
    }

    async fn get(&self, key: &str, range: Option<&Range>) -> Result<Object> {
        let mut headers = HeaderMap::new();
        if let Some(range) = range {
            headers.insert(header::RANGE, HeaderValue::from_str(&range.header()).map_err(backend)?);
            headers.insert(header::IF_MATCH, HeaderValue::from_str(&range.etag).map_err(backend)?);
        }
        let response = self.send(Method::GET, key, &[], headers, Bytes::new()).await?;
        let content_range = (response.status() == StatusCode::PARTIAL_CONTENT)
            .then(|| text(response.headers(), header::CONTENT_RANGE).map(str::to_owned))
            .flatten();
        Ok(Object {
            metadata: response_metadata(response.headers()),
            content_range,
            stream: Box::pin(response.bytes_stream().map(|chunk| chunk.map_err(backend))),
        })
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<()> {
        self.send(Method::PUT, key, &[], content_type(key), body).await?;
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.send(Method::DELETE, key, &[], HeaderMap::new(), Bytes::new())
            .await?;
        Ok(())
    }

    async fn delete_batch(&self, keys: &[String]) -> Result<Vec<(String, Error)>> {
        let mut xml = String::from("<Delete><Quiet>true</Quiet>");
        for key in keys {
            let _ = write!(xml, "<Object><Key>{}</Key></Object>", escape(key));
        }
        xml.push_str("</Delete>");
        let digest = STANDARD.encode(Md5::digest(&xml));
        let headers = HeaderMap::from_iter([(
            header::HeaderName::from_static("content-md5"),
            HeaderValue::from_str(&digest).map_err(backend)?,
        )]);
        let response = self
            .send(Method::POST, "", &[("delete", "")], headers, xml.into())
            .await?;
        let xml = response.text().await.map_err(backend)?;
        elements(&xml, "Error")
            .map(|error| {
                refused_delete(
                    element(error, "Key"),
                    &element(error, "Code").unwrap_or_default(),
                    &element(error, "Message").unwrap_or_default(),
                )
            })
            .collect()
    }

    async fn list_page(&self, prefix: &str, delimiter: bool, max_keys: u16, token: Option<&str>) -> Result<ListPage> {
        let max_keys = max_keys.to_string();
        let mut query = vec![("list-type", "2"), ("prefix", prefix), ("max-keys", max_keys.as_str())];
        if delimiter {
            query.push(("delimiter", "/"));
        }
        if let Some(token) = token {
            query.push(("continuation-token", token));
        }
        let response = self
            .send(Method::GET, "", &query, HeaderMap::new(), Bytes::new())
            .await?;
        let xml = response.text().await.map_err(backend)?;
        Ok(ListPage {
            keys: elements(&xml, "Contents")
                .filter_map(|contents| element(contents, "Key"))
                .collect(),
            prefixes: elements(&xml, "CommonPrefixes")
                .filter_map(|prefixes| element(prefixes, "Prefix"))
                .collect(),
            token: element(&xml, "NextContinuationToken").filter(|token| !token.is_empty()),
        })
    }

    async fn start_upload(&self, key: &str) -> Result<String> {
        let response = self
            .send(Method::POST, key, &[("uploads", "")], content_type(key), Bytes::new())
            .await?;
        let xml = response.text().await.map_err(backend)?;
        element(&xml, "UploadId").ok_or_else(|| invalid_response("didn't return a multipart upload ID"))
    }

    async fn upload_part(&self, key: &str, id: &str, number: usize, body: Bytes) -> Result<String> {
        let number = number.to_string();
        let response = self
            .send(
                Method::PUT,
                key,
                &[("partNumber", &number), ("uploadId", id)],
                HeaderMap::new(),
                body,
            )
            .await?;
        text(response.headers(), header::ETAG)
            .map(str::to_owned)
            .ok_or_else(|| invalid_response("didn't return a part ETag"))
    }

    async fn complete_upload(&self, key: &str, id: &str, etags: &[String]) -> Result<()> {
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (number, etag) in etags.iter().enumerate() {
            let _ = write!(
                xml,
                "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
                number + 1,
                escape(etag)
            );
        }
        xml.push_str("</CompleteMultipartUpload>");
        let response = self
            .send(Method::POST, key, &[("uploadId", id)], HeaderMap::new(), xml.into())
            .await?;
        succeeded(response).await
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<()> {
        self.send(Method::DELETE, key, &[("uploadId", id)], HeaderMap::new(), Bytes::new())
            .await?;
        Ok(())
    }
}

/// Fails when a `200 OK` response's body reports an error, as a failed copy or completion may.
async fn succeeded(response: reqwest::Response) -> Result<()> {
    let body = response.text().await.map_err(backend)?;
    if !body.contains("<Error>") {
        return Ok(());
    }

    Err(backend(ServiceError {
        status: StatusCode::OK,
        code: element(&body, "Code").unwrap_or_default(),
        message: element(&body, "Message").unwrap_or_default(),
    }))
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn response_metadata(headers: &HeaderMap) -> Metadata {
    let text = |name| text(headers, name);
    Metadata {
        size: text(header::CONTENT_LENGTH)
            .and_then(|length| length.parse().ok())
            .unwrap_or(0),
        content_type: text(header::CONTENT_TYPE).map(str::to_owned),
        last_modified: text(header::LAST_MODIFIED)
            .and_then(|date| jiff::fmt::rfc2822::parse(date).ok())
            .and_then(|date| SystemTime::try_from(date.timestamp()).ok()),
    }
}

fn content_type(path: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(mime) = mime_guess::from_path(path).first_raw() {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    }
    headers
}

/// The `x-amz-date` form of a time, such as `20130524T000000Z`.
fn amz_date(time: SystemTime) -> Result<String> {
    let time = jiff::Timestamp::try_from(time).map_err(backend)?;
    Ok(time.strftime("%Y%m%dT%H%M%SZ").to_string())
}

/// The `host` header that `reqwest` sends for a URL: its host, and its port unless it's the
/// scheme's default.
fn host(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

fn encode(value: &str) -> String {
    utf8_percent_encode(value, UNRESERVED).to_string()
}

fn encode_path(key: &str) -> String {
    key.split('/').map(encode).collect::<Vec<_>>().join("/")
}

/// The query string of a request, encoded and sorted as SigV4's canonical request lists it.
fn canonical_query(pairs: &[(&str, &str)]) -> String {
    let mut pairs = pairs
        .iter()
        .map(|(name, value)| (encode(name), encode(value)))
        .collect::<Vec<_>>();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn hmac(key: &[u8], data: &str) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().into()
}

fn scope(date: &str, region: &str) -> String {
    format!("{}/{region}/s3/aws4_request", &date[..8])
}

fn signed_header_names(headers: &BTreeMap<String, String>) -> String {
    headers.keys().map(String::as_str).collect::<Vec<_>>().join(";")
}

/// Signs a request with AWS Signature Version 4. `headers` holds every signed header, including
/// `host`, by lowercase name. Returns the signed header names and the signature.
fn sign(
    secret: &str,
    region: &str,
    date: &str,
    method: &Method,
    url: &url::Url,
    headers: &BTreeMap<String, String>,
    payload: &str,
) -> (String, String) {
    let scope = scope(date, region);
    let names = signed_header_names(headers);
    let mut canonical = format!("{method}\n{}\n{}\n", url.path(), url.query().unwrap_or_default());
    for (name, value) in headers {
        let _ = writeln!(canonical, "{name}:{value}");
    }
    let _ = write!(canonical, "\n{names}\n{payload}");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let key = hmac(format!("AWS4{secret}").as_bytes(), &date[..8]);
    let key = hmac(&key, region);
    let key = hmac(&key, "s3");
    let key = hmac(&key, "aws4_request");
    (names, hex::encode(hmac(&key, &string_to_sign)))
}

/// The contents of each `<tag>` element in `xml`. S3's responses don't nest elements of the same
/// name, so the first closing tag ends each one.
fn elements<'a>(xml: &'a str, tag: &str) -> impl Iterator<Item = &'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let end = rest[start..].find(&close)? + start;
        let contents = &rest[start..end];
        rest = &rest[end + close.len()..];
        Some(contents)
    })
}

/// The text of the first `<tag>` element in `xml`.
fn element(xml: &str, tag: &str) -> Option<String> {
    elements(xml, tag).next().map(unescape)
}

fn unescape(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        unescaped.push_str(&rest[..start]);
        rest = &rest[start..];
        let decoded = rest.find(';').and_then(|end| {
            let character = match &rest[1..end] {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "quot" => '"',
                "apos" => '\'',
                entity => {
                    let code = match entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => entity.strip_prefix('#')?.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((character, end))
        });
        match decoded {
            Some((character, end)) => {
                unescaped.push(character);
                rest = &rest[end + 1..];
            }
            None => {
                unescaped.push('&');
                rest = &rest[1..];
            }
        }
    }
    unescaped.push_str(rest);
    unescaped
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        // XML parsers read a bare carriage return as a line feed, which would name another object...
        .replace('\r', "&#13;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const DATE: &str = "20130524T000000Z";
    const SCOPE: &str = "20130524/us-east-1/s3/aws4_request";
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    // The examples from AWS's S3 documentation on signing the Authorization header and query strings...
    #[test]
    fn signatures_match_aws_examples() {
        let url = url::Url::parse("https://examplebucket.s3.amazonaws.com/test.txt").unwrap();
        let get = headers(&[
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", EMPTY_SHA256),
            ("x-amz-date", DATE),
        ]);
        assert_eq!(
            sign(SECRET, "us-east-1", DATE, &Method::GET, &url, &get, EMPTY_SHA256),
            (
                "host;range;x-amz-content-sha256;x-amz-date".to_owned(),
                "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41".to_owned()
            )
        );

        let payload = hex::encode(Sha256::digest(b"Welcome to Amazon S3."));
        let url = url::Url::parse(&format!(
            "https://examplebucket.s3.amazonaws.com/{}",
            encode_path("test$file.text")
        ))
        .unwrap();
        let put = headers(&[
            ("date", "Fri, 24 May 2013 00:00:00 GMT"),
            ("host", "examplebucket.s3.amazonaws.com"),
            ("x-amz-content-sha256", &payload),
            ("x-amz-date", DATE),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
        ]);
        assert_eq!(
            sign(SECRET, "us-east-1", DATE, &Method::PUT, &url, &put, &payload).1,
            "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );

        let query = canonical_query(&[
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", &format!("AKIAIOSFODNN7EXAMPLE/{SCOPE}")),
            ("X-Amz-Date", DATE),
            ("X-Amz-Expires", "86400"),
            ("X-Amz-SignedHeaders", "host"),
        ]);
        let url = url::Url::parse(&format!("https://examplebucket.s3.amazonaws.com/test.txt?{query}")).unwrap();
        let host = headers(&[("host", "examplebucket.s3.amazonaws.com")]);
        assert_eq!(
            sign(SECRET, "us-east-1", DATE, &Method::GET, &url, &host, "UNSIGNED-PAYLOAD").1,
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn keys_are_encoded_once_with_only_unreserved_bytes_left_alone() {
        assert_eq!(encode_path("a b/c+d/é~_.-*"), "a%20b/c%2Bd/%C3%A9~_.-%2A");
        assert_eq!(
            canonical_query(&[("prefix", "a b/"), ("list-type", "2"), ("uploads", "")]),
            "list-type=2&prefix=a%20b%2F&uploads="
        );
    }

    #[test]
    fn xml_elements_are_scoped_and_unescaped() {
        let xml = "<ListBucketResult><Prefix>docs/</Prefix><Contents><Key>docs/a &amp; b &#x3C;1&#62;.txt</Key>\
                   </Contents><Contents><Key>docs/&quot;c&apos;</Key></Contents><CommonPrefixes><Prefix>docs/d/</Prefix>\
                   </CommonPrefixes><NextContinuationToken>1/2+3=</NextContinuationToken></ListBucketResult>";
        let keys = elements(xml, "Contents")
            .filter_map(|contents| element(contents, "Key"))
            .collect::<Vec<_>>();
        assert_eq!(keys, ["docs/a & b <1>.txt", "docs/\"c'"]);
        let prefixes = elements(xml, "CommonPrefixes")
            .filter_map(|prefixes| element(prefixes, "Prefix"))
            .collect::<Vec<_>>();
        assert_eq!(prefixes, ["docs/d/"]);
        assert_eq!(element(xml, "NextContinuationToken").as_deref(), Some("1/2+3="));
        assert_eq!(unescape("AT&T &bogus; &#xZZ;"), "AT&T &bogus; &#xZZ;");
    }

    #[test]
    fn last_modified_reads_http_dates() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::LAST_MODIFIED,
            HeaderValue::from_static("Tue, 24 Nov 2026 17:06:15 GMT"),
        );
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("42"));
        let metadata = response_metadata(&headers);
        assert_eq!(metadata.size, 42);
        assert_eq!(
            metadata.last_modified,
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_795_539_975))
        );
    }
}
