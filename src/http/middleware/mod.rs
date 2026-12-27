//! The HTTP middleware the editor's routes share: Symfony's `Cache-Control` and the cookies'
//! `Secure` attribute on every response, and Laravel's `throttle` on the editor's cache.

pub mod cache_control;
pub mod secure_cookies;
pub mod throttle;
