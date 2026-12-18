//! The middleware that needs only the request and the response. The `laravel-rust` package documents
//! `laravel::http::middleware` and adds the session and routing middleware to it.

pub(crate) mod cache;
mod cors;
pub(crate) mod hosts;
mod input;
pub(crate) mod limits;
pub(super) mod pipeline;
mod proxies;
mod security;
mod spoofing;
mod throttle;

pub use self::cache::CacheHeaders;
pub use self::cors::HandleCors;
pub use self::hosts::TrustHosts;
pub use self::input::{ConvertEmptyStringsToNull, TrimStrings};
pub use self::limits::{LimitBody, LimitUploads, TimedOut, Timeout};
pub use self::proxies::InvalidProxy;
#[doc(hidden)]
pub use self::proxies::TrustProxies;
pub(crate) use self::proxies::TrustedClient;
pub use self::security::SecurityHeaders;
pub use self::spoofing::SpoofMethods;
pub use self::throttle::Throttle;
