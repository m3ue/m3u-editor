//! The m3u-proxy integration (`M3uProxyService`, `ProfileService` and the provider profile
//! modes): the streams the editor opens on the proxy for a player, and the shared state
//! (Redis reservations, pooled streams) both apps keep while the editor still runs.

pub mod cached;
pub mod client;
pub mod controller;
pub mod failover;
pub mod failover_repair;
pub mod history;
pub mod media_server;
pub mod media_source;
pub mod playlist;
pub mod profiles;
pub mod source;
pub mod stream_profile;
pub mod streams;
pub mod timeshift;
pub mod upstream;
