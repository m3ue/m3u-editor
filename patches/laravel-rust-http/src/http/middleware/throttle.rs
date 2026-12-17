//! The `Throttle` middleware: a [rate limit](crate::rate_limit) on requests.

use std::fmt::Write as _;

use http::HeaderValue;
use jiff::ZonedDateTimeArithmetic;

use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};
use crate::rate_limit::LimitInternals as _;
use crate::rate_limit::{Bucket, Limit, Quota};

/// Limits how many requests each client may make, such as 60 a minute.
///
/// `Throttle` counts each logged-in user's requests by the user's type and ID, and each guest's
/// requests by IP address. A request over the limit doesn't reach the handler. Instead, it gets a
/// `429 Too Many Requests` response with a `Retry-After` header. The counts live in the default
/// cache store.
///
/// ```
/// # use laravel::routing::Router;
/// # async fn store() {}
/// use laravel::http::middleware::Throttle;
/// use laravel::rate_limit::Limit;
///
/// # fn routes(route: &mut Router) {
/// route.post("/messages", store).middleware(Throttle::per_minute(60));
///
/// route
///     .post("/exports", store)
///     .middleware(Throttle::per_minute(10).and(Limit::per_day(100)));
/// # }
/// ```
///
/// Routes with equal throttles share each client's count, unless a [`bucket`](Self::bucket) gives
/// them separate counts. A throttle in the global middleware runs before the session starts, so it
/// counts every client by IP address.
///
/// Each response has `X-RateLimit-Limit` and `X-RateLimit-Remaining` headers. When several
/// throttles count a request, the headers report the throttle with the fewest requests left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Throttle {
    limits: Vec<Limit>,
    bucket: Option<String>,
    key: Key,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Client,
    Global,
    Custom(String),
}

impl Throttle {
    /// Limit each client's requests to `limit`, such as `Limit::per_minute(60)`.
    #[must_use]
    pub fn new(limit: Limit) -> Self {
        Self {
            limits: vec![limit],
            bucket: None,
            key: Key::Client,
        }
    }

    /// Limit each client to `max` requests a second.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub fn per_second(max: u32) -> Self {
        Self::new(Limit::per_second(max))
    }

    /// Limit each client to `max` requests a minute.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub fn per_minute(max: u32) -> Self {
        Self::new(Limit::per_minute(max))
    }

    /// Limit each client to `max` requests an hour.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub fn per_hour(max: u32) -> Self {
        Self::new(Limit::per_hour(max))
    }

    /// Limit each client to `max` requests a day.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub fn per_day(max: u32) -> Self {
        Self::new(Limit::per_day(max))
    }

    /// Limit each client to `max` requests within `span`, such as `5.minutes()`.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero, or `span` is shorter than a millisecond.
    #[must_use]
    #[track_caller]
    pub fn per(max: u32, span: impl Into<ZonedDateTimeArithmetic>) -> Self {
        Self::new(Limit::per(max, span))
    }

    /// Also limit requests to `limit`. A request must be within every limit, and a request that one
    /// limit rejects doesn't count toward the other limits.
    #[must_use]
    pub fn and(mut self, limit: Limit) -> Self {
        self.limits.push(limit);
        self.limits.sort_by_key(|limit| limit.millis());
        self
    }

    /// Count requests in this bucket, separately from equal throttles that use another bucket or no
    /// bucket. Throttles with the same bucket share counts. Each client still has its own count in
    /// the bucket, unless the throttle uses [`by`](Self::by) or [`global`](Self::global). When a
    /// bucket's limit changes, such as when the limit comes from a team's plan, the share of the
    /// limit that each client has used carries over.
    ///
    /// ```
    /// # use laravel::routing::Router;
    /// # async fn store() {}
    /// use laravel::http::middleware::Throttle;
    ///
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .post("/uploads", store)
    ///     .middleware(Throttle::per_minute(3).bucket("uploads"));
    ///
    /// route
    ///     .post("/signups", store)
    ///     .middleware(Throttle::per_minute(1_000).bucket("signups").global());
    /// # }
    /// ```
    #[must_use]
    pub fn bucket(mut self, bucket: impl Into<String>) -> Self {
        self.bucket = Some(bucket.into());
        self
    }

    /// Count requests by `key` instead of by the authenticated user or IP address.
    ///
    /// Use `by` inside a custom middleware when a group of clients shares a limit, such as all
    /// members of a team:
    ///
    /// ```
    /// use laravel::http::middleware::Throttle;
    ///
    /// let throttle = Throttle::per_minute(60).by("team:42");
    /// ```
    #[must_use]
    pub fn by(mut self, key: impl Into<String>) -> Self {
        self.key = Key::Custom(key.into());
        self
    }

    /// Count every client's requests together, as one limit that every route with an equal throttle
    /// shares.
    #[must_use]
    pub fn global(mut self) -> Self {
        self.key = Key::Global;
        self
    }

    /// The key that names what the throttle counts. A bucket alone names the key, so the bucket's
    /// counts carry over when its limits change. Without a bucket, the limits name the key.
    async fn key(&self, request: &Request) -> Result<String> {
        let mut key = String::from("throttle");
        match &self.bucket {
            Some(bucket) => {
                let _ = write!(key, "|bucket:{bucket:?}");
            }
            None => {
                for limit in &self.limits {
                    let _ = write!(key, ":{}/{}", limit.max(), limit.millis());
                }
            }
        }

        match &self.key {
            Key::Global => key.push_str("|global"),
            Key::Custom(custom) => {
                let _ = write!(key, "|by:{custom:?}");
            }
            Key::Client => match crate::http::identity::user_key(request).await? {
                Some(id) => {
                    let _ = write!(key, "|user:{id}");
                }
                None => {
                    let _ = write!(key, "|ip:{}", request.ip());
                }
            },
        }

        Ok(key)
    }
}

impl Middleware for Throttle {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let key = self.key(&request).await?;

        let mut counted: Vec<Bucket> = Vec::with_capacity(self.limits.len());
        let mut fewest: Option<Quota> = None;
        for &limit in &self.limits {
            match Bucket::new(&format!("{key}|per:{}", limit.millis()), limit)
                .attempt()
                .await?
            {
                Ok((quota, bucket)) => {
                    counted.push(bucket);
                    if fewest.is_none_or(|fewest| quota.remaining() < fewest.remaining()) {
                        fewest = Some(quota);
                    }
                }
                Err(too_many) => {
                    for bucket in &counted {
                        bucket.give_back().await?;
                    }
                    return Err(too_many.into());
                }
            }
        }

        let mut response = next.run(request).await;
        if let Some(quota) = fewest {
            add_headers(&mut response, quota);
        }

        Ok(response)
    }
}

/// Add the quota's headers, unless an inner throttle already reported fewer remaining requests.
fn add_headers(response: &mut Response, quota: Quota) {
    let headers = response.headers_mut();
    let reported = headers
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u32>().ok());
    if reported.is_some_and(|reported| reported <= quota.remaining()) {
        return;
    }

    headers.insert("x-ratelimit-limit", HeaderValue::from(quota.limit()));
    headers.insert("x-ratelimit-remaining", HeaderValue::from(quota.remaining()));
}
