use laravel::config::redis::{ConnectionConfig, Redis};
use laravel::config::{self, Env};

use super::encode_userinfo;

/// The editor's default Redis connection: its `REDIS_URL` when set, otherwise `REDIS_HOST`,
/// `REDIS_SERVER_PORT` and `REDIS_PASSWORD`, on database `REDIS_DB`. Rust's queue keys are
/// unprefixed and hash-tagged (`queues:{rust}`), so they share the PHP queue's database without
/// colliding with its `m3u_editor_database_` keys.
#[config::section]
fn redis(env: &Env) -> Redis {
    let database: u32 = env.get("REDIS_DB").unwrap_or(0);
    let url = env
        .get::<String>("REDIS_URL")
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| {
            let host: String = env.get("REDIS_HOST").unwrap_or_else(|| "127.0.0.1".into());
            let port: u16 = env.get("REDIS_SERVER_PORT").unwrap_or(36790);
            let password: String = env.get("REDIS_PASSWORD").unwrap_or_default();
            let auth = if password.is_empty() {
                String::new()
            } else {
                format!(":{}@", encode_userinfo(&password))
            };

            format!("redis://{auth}{host}:{port}")
        });

    let mut redis = Redis::from_env(&Env::from_iter([
        ("REDIS_URL", url.clone()),
        ("REDIS_DB", database.to_string()),
        ("REDIS_CACHE_DB", database.to_string()),
    ]));
    // The editor's cache store (`REDIS_CACHE_DB`), for the state both apps share
    let cache_database: u32 = env.get("REDIS_CACHE_DB").unwrap_or(1);
    redis.add_connection(
        crate::support::php_cache::CONNECTION,
        ConnectionConfig::new(url).database(cache_database),
    );
    redis
}
