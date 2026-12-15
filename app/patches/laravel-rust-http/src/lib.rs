//! The HTTP layer of Laravel for Rust: requests and responses, routing, validation, sessions, views,
//! authentication, and file storage.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package instead. Like every crate in the framework, its library is named `laravel`, so
//! type names and compiler errors read `laravel::…`.

extern crate self as laravel;

pub mod auth;
pub mod broadcast;
pub mod cookie;
mod defaults;
pub mod errors;
pub mod head;
pub mod http;
#[cfg(feature = "inertia")]
pub mod inertia;
pub mod routing;
pub mod session;
pub mod storage;
pub mod url;
pub mod validation;
pub mod view;

pub use axum;
#[doc(hidden)]
pub use laravel_cache::cache;
#[doc(hidden)]
pub use laravel_cache::rate_limit;
#[doc(hidden)]
pub use laravel_core::*;
#[cfg(feature = "redis")]
#[doc(hidden)]
pub use laravel_redis::redis;

pub use crate::view::view;
