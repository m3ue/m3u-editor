//! Helpers shared across the domains.
//!
//! Some reproduce how the editor's PHP behaves where stored data depends on it (source ids,
//! timestamps, JSON columns, user-written patterns), so the rows the worker writes match the
//! rows the editor wrote.

pub mod alerts;
pub mod app_time;
pub mod carbon;
pub mod cron;
pub mod csv;
pub mod eloquent;
pub mod external_ip;
pub mod ffprobe;
pub mod hash;
pub mod hashids;
pub mod html_entities;
pub mod iso639;
pub mod json;
pub mod lock;
pub mod network_guard;
pub mod numbers;
pub mod pcre;
pub mod php_cache;
pub mod php_date;
pub mod php_date_format;
pub mod php_datetime;
pub mod php_serialize;
pub mod php_url;
pub mod php_version;
pub mod plugin_hooks;
pub mod prune;
pub mod restart_queue;
pub mod safe_zip;
pub mod settings;
pub mod storage;
pub mod strings;
pub mod system_health;
pub mod update_check;
pub mod url;
pub mod version;
pub mod xml;
