//! `ShortUrlTrait`: a playlist's short URLs to its M3U, HDHomeRun, EPG and gzipped EPG, made
//! as ash-allen/short-url's `Builder::make()` makes them (`config/short-url.php`), and removed.

use laravel::db::{self, Values, col};
use laravel::time::civil::DateTime;
use serde_json::{Value, json};

use crate::support::hashids::Hashids;

/// `short-url.key_salt`, `key_length` and `alphabet`.
const KEY_SALT: &str = "AshAllenDesign\\ShortURL";
const KEY_LENGTH: usize = 5;
const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890";

/// `generateShortUrl()` with short URLs on: one per output, on `root` (the request's, as
/// `route()` builds them), returned as the playlist's `short_urls` (`id`, `type`, `key`).
/// `now` is the editor's wall clock.
pub async fn generate(uuid: &str, root: &str, now: DateTime) -> laravel::Result<Value> {
    let outputs = [
        ("m3u", format!("{root}/{uuid}/playlist.m3u")),
        ("hdhr", format!("{root}/{uuid}/hdhr")),
        ("epg", format!("{root}/{uuid}/epg.xml")),
        ("epg_zip", format!("{root}/{uuid}/epg.xml.gz")),
    ];
    let mut short_urls = Vec::with_capacity(outputs.len());
    for (kind, destination) in outputs {
        let key = next_key().await?;
        let id: i64 = db::table("short_urls")
            .insert_get_id(
                Values::new()
                    .set("destination_url", destination)
                    .set("default_short_url", format!("{}/s/{key}", app_url()))
                    .set("url_key", key.as_str())
                    .set("single_use", false)
                    .set("forward_query_params", true)
                    .set("track_visits", false)
                    .set("redirect_status_code", 301)
                    .set("track_ip_address", true)
                    .set("track_operating_system", true)
                    .set("track_operating_system_version", true)
                    .set("track_browser", true)
                    .set("track_browser_version", true)
                    .set("track_referer_url", true)
                    .set("track_device_type", true)
                    .set("activated_at", now)
                    .set("created_at", now)
                    .set("updated_at", now),
                "id",
            )
            .await?;
        short_urls.push(json!({"id": id, "type": kind, "key": key}));
    }
    Ok(Value::Array(short_urls))
}

/// `removeShortUrls()`: the short URLs whose destination names the playlist's UUID.
pub async fn remove(uuid: &str) -> laravel::Result<()> {
    db::table("short_urls")
        .filter(col("destination_url").contains(uuid))
        .delete()
        .await?;
    Ok(())
}

/// `KeyGenerator::generateRandom()`: the hash of the first id past the last one that no short
/// URL uses yet.
async fn next_key() -> laravel::Result<String> {
    let hashids = Hashids::new(KEY_SALT, KEY_LENGTH, ALPHABET).expect("the package's alphabet is valid");
    let mut id = db::table("short_urls").max::<i64>("id").await?.unwrap_or(0).max(0) as u64;
    loop {
        id += 1;
        let key = hashids.encode(id);
        if !db::table("short_urls")
            .filter(col("url_key").eq(key.as_str()))
            .exists()
            .await?
        {
            return Ok(key);
        }
    }
}

/// `config('short-url.default_url') ?? config('app.url')`.
pub fn app_url() -> String {
    crate::config::editor()
        .app_url
        .unwrap_or_else(|| "http://localhost".to_owned())
}
