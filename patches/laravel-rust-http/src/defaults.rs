//! The defaults every application starts with: the middleware in the global, `web`, and `api` groups, and the
//! renderers for errors that the framework raises. This module assembles them because they draw on every subsystem.

use crate::cookie::EncryptCookies;
use crate::errors::Errors;
use crate::http::middleware::{
    ConvertEmptyStringsToNull, HandleCors, SecurityHeaders, SpoofMethods, TrimStrings, TrustHosts, TrustProxies,
};
use crate::http::{MiddlewareConfig, MiddlewareGroup};
use crate::session::{PreventRequestForgery, StartSession};

impl Default for MiddlewareConfig {
    fn default() -> Self {
        Self {
            global: MiddlewareGroup::new()
                .with(SecurityHeaders)
                .with(TrustHosts::default())
                .with(HandleCors::default())
                .with(SpoofMethods)
                .with(TrimStrings::default())
                .with(ConvertEmptyStringsToNull::default()),
            web: MiddlewareGroup::new()
                .with(EncryptCookies::default())
                .with(StartSession)
                .with(PreventRequestForgery::default()),
            api: MiddlewareGroup::new(),
            stateful_api: None,
            proxies: TrustProxies::default(),
        }
    }
}

impl Default for Errors {
    fn default() -> Self {
        let mut errors = Self::bare();
        errors.render_any(crate::auth::redirect_guest);
        errors.render_any(crate::auth::render_challenge);
        errors.render_any(crate::validation::invalid_input::render);
        errors
    }
}
