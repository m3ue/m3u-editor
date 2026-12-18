// The API docs' operations are large `json!` literals (`http::handlers::api_docs`)
#![recursion_limit = "256"]

pub mod ai;
mod app;
pub mod backup;
mod config;
mod console;
pub mod copilot;
pub mod custom_playlist;
pub mod dvr;
pub mod epg;
pub mod http;
pub mod jobs;
pub mod listeners;
pub mod mail;
pub mod media;
pub mod models;
pub mod network;
pub mod notifications;
pub mod player;
pub mod playlist;
pub mod plugins;
pub mod post_process;
pub mod proxy;
pub mod sports;
pub mod support;
pub mod testing;
pub mod tv_devices;
pub mod tv_notifications;
pub mod tv_web_app;
pub mod xtream;

pub use app::{REVERB_APP_KEY, configure};
