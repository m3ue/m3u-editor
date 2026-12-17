//! The middleware that rejects requests for hosts the application doesn't serve.

use crate::config::Config;
use crate::config::app::Environment;
use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Rejects requests for hosts that the application isn't served at, with a `400 Bad Request`.
///
/// Laravel builds absolute URLs, such as the links in a password reset email, from the host a
/// request was made to. Without this check, a request with a forged `Host` header could make those
/// links point at another site.
///
/// By default, `TrustHosts` trusts the host in `APP_URL` and its subdomains. On Laravel Cloud, it
/// also trusts every host that Laravel Cloud routes to the application, but not a host from
/// `X-Forwarded-Host`. It checks nothing in the `local` and `testing` environments. It runs as
/// global middleware, and you set the trusted hosts with
/// [`MiddlewareConfig::trust_hosts`](crate::http::MiddlewareConfig::trust_hosts):
///
/// ```
/// use laravel::http::MiddlewareConfig;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.trust_hosts(["example.com", "*.example.com"]);
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct TrustHosts {
    hosts: Hosts,
}

#[derive(Debug, Clone, Default)]
enum Hosts {
    #[default]
    AppUrl,
    Only(Vec<String>),
    Any,
}

impl TrustHosts {
    /// Trust the host in `APP_URL` and its subdomains, and on Laravel Cloud every host that
    /// Laravel Cloud routes to the application. This is the default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Trust only these hosts. Each host is a name such as `example.com`, or `*.example.com` for
    /// every subdomain but not `example.com` itself. `*` trusts any host. Names are compared
    /// without regard to letter case.
    pub fn only<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let hosts: Vec<String> = hosts.into_iter().map(Into::into).collect();

        if hosts.iter().any(|host| host == "*") {
            return Self { hosts: Hosts::Any };
        }

        Self {
            hosts: Hosts::Only(hosts.into_iter().map(|host| host.to_ascii_lowercase()).collect()),
        }
    }

    fn trusts(&self, host: &str, app_url: &str) -> bool {
        match &self.hosts {
            Hosts::Any => true,
            Hosts::Only(hosts) => hosts.iter().any(|pattern| matches(pattern, host)),
            Hosts::AppUrl => {
                let app_host = host_of(app_url);
                host.eq_ignore_ascii_case(app_host) || is_subdomain(host, app_host)
            }
        }
    }

    pub(crate) fn check_http(&self, parts: &http::request::Parts) -> Result<()> {
        use crate::context::Internals as _;

        let checked = crate::context::Context::with_current(|context| {
            let config = context.config();
            if self.is_off(config, &parts.headers) {
                return Ok(());
            }
            match context.request() {
                Some(state) => self.check_host(host_of(state.origin_host()), &config.app.url),
                None => self.check_host(
                    host_of(&crate::http::request::origin(&parts.headers, &parts.uri)),
                    &config.app.url,
                ),
            }
        });
        if let Some(result) = checked {
            return result;
        }

        let config = crate::config::config_of(&parts.extensions);
        if self.is_off(&config, &parts.headers) {
            return Ok(());
        }
        self.check_host(
            host_of(&crate::http::request::origin(&parts.headers, &parts.uri)),
            &config.app.url,
        )
    }

    fn is_off(&self, config: &Config, headers: &http::HeaderMap) -> bool {
        if matches!(config.app.env, Environment::Local | Environment::Testing) {
            return true;
        }

        match self.hosts {
            Hosts::Any => true,
            Hosts::Only(_) => false,
            // Laravel Cloud routes only the environment's own domains here, but the visitor may
            // still forge X-Forwarded-Host.
            Hosts::AppUrl => {
                config.app.laravel_cloud && headers.get("x-forwarded-host").is_none_or(|host| host.is_empty())
            }
        }
    }

    fn check_host(&self, host: &str, app_url: &str) -> Result<()> {
        if self.trusts(host, app_url) {
            return Ok(());
        }
        let host = host.to_ascii_lowercase();
        Err(crate::abort_with(400, "Bad request.").context(format!("the host `{host}` isn't trusted")))
    }
}

impl Middleware for TrustHosts {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        self.check_http(request.parts())?;
        Ok(next.run(request).await)
    }
}

pub(crate) fn matches(pattern: &str, host: &str) -> bool {
    pattern.strip_prefix("*.").map_or_else(
        || host.eq_ignore_ascii_case(pattern),
        |parent| is_subdomain(host, parent),
    )
}

fn is_subdomain(host: &str, parent: &str) -> bool {
    let Some(prefix_len) = host.len().checked_sub(parent.len()) else {
        return false;
    };
    let bytes = host.as_bytes();
    prefix_len >= 2 && bytes[prefix_len - 1] == b'.' && bytes[prefix_len..].eq_ignore_ascii_case(parent.as_bytes())
}

/// The host of a URL or a request's origin, without its scheme or port. For example, the host of
/// `https://example.com:8443` is `example.com`, and the host of `http://[::1]:8000` is `[::1]`.
pub fn host_of(url: &str) -> &str {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();

    authority.strip_prefix('[').map_or_else(
        || authority.split(':').next().unwrap_or_default(),
        |rest| {
            rest.split_once(']')
                .map_or(authority, |(ip, _)| &authority[..ip.len() + 2])
        },
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::exact("example.com", "example.com", true)]
    #[case::other("example.com", "evil.com", false)]
    #[case::subdomain("*.example.com", "app.example.com", true)]
    #[case::deep_subdomain("*.example.com", "a.b.example.com", true)]
    #[case::not_the_parent("*.example.com", "example.com", false)]
    #[case::not_a_lookalike("*.example.com", "evilexample.com", false)]
    #[case::bare_dot("*.example.com", ".example.com", false)]
    fn hosts_match_patterns(#[case] pattern: &str, #[case] host: &str, #[case] expected: bool) {
        assert_eq!(matches(pattern, host), expected);
    }

    #[rstest]
    #[case::with_port("https://example.com:8443/path", "example.com")]
    #[case::without_scheme("example.com", "example.com")]
    #[case::ipv6("http://[::1]:8000", "[::1]")]
    fn hosts_are_found_in_urls(#[case] url: &str, #[case] host: &str) {
        assert_eq!(host_of(url), host);
    }

    #[test]
    fn listed_hosts_replace_the_app_urls() {
        let trust = TrustHosts::only(["Shop.test", "*.example.com"]);

        assert!(trust.trusts("shop.test", "https://app.test"));
        assert!(trust.trusts("api.example.com", "https://app.test"));
        assert!(!trust.trusts("example.com", "https://app.test"));
        assert!(!trust.trusts("app.test", "https://app.test"));
        assert!(TrustHosts::only(["*"]).trusts("anything.test", "https://app.test"));
    }

    #[test]
    fn the_app_url_trusts_its_host_and_subdomains() {
        let trust = TrustHosts::new();

        assert!(trust.trusts("example.com", "https://example.com"));
        assert!(trust.trusts("api.example.com", "https://example.com"));
        assert!(!trust.trusts("evil.com", "https://example.com"));
    }
}
