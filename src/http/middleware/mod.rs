//! The HTTP middleware the editor's routes share: Symfony's `Cache-Control` on every response,
//! and Laravel's `throttle` on the editor's cache.

pub mod cache_control;
pub mod throttle;
