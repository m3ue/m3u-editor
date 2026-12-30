//! A cached download's transfer: a body that ends before its declared length is tried again,
//! never published as the cached file (#1940), and a partial response is refused (#1948).

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use app::media::cached_content::{self, Options};
use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;

fn options(file_id: i64, root: PathBuf) -> Options {
    Options {
        file_id,
        url: "http://127.0.0.1/movie.mkv".into(),
        user_agent: "M3U Editor".into(),
        timeout: 30,
        max_redirects: 5,
        disk_root: root,
        relative_path: format!("movies/{file_id}.mkv"),
        throttle: Default::default(),
        guard_exempt_ips: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
    }
}

async fn row(movie: i64) -> laravel::Result<i64> {
    db::table("cached_content_files")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("cacheable_type", "App\\Models\\Channel")
                .set("cacheable_id", movie)
                .set("content_type", "movie")
                .set("content_fingerprint", "fingerprint")
                .set("status", "downloading"),
            "id",
        )
        .await
}

#[laravel::test]
async fn a_body_shorter_than_its_length_is_tried_again(_app: Application) -> laravel::Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-storage/cache-transfer")
        // The file is named for the row, whose id the tests beside this one repeat
        .join(laravel::str::uuid().to_string());
    let _http = client::fake().with(
        "127.0.0.1/*",
        client::response()
            .header("Content-Type", "video/x-matroska")
            .header("Content-Length", "10")
            .body("12345"),
    );
    let short = row(1).await?;
    let outcome = cached_content::download(&options(short, root.clone()), &laravel::time::tz::TimeZone::UTC).await?;
    assert_eq!(outcome.status, "failed");
    assert!(outcome.retry);
    assert!(!root.join(format!("movies/{short}.mkv")).exists());
    assert!(!root.join(format!("movies/{short}.mkv.part")).exists());

    // The whole body is the cached file
    let _http = client::fake().with(
        "127.0.0.1/*",
        client::response()
            .header("Content-Type", "video/x-matroska")
            .header("Content-Length", "5")
            .body("12345"),
    );
    let whole = row(2).await?;
    let outcome = cached_content::download(&options(whole, root.clone()), &laravel::time::tz::TimeZone::UTC).await?;
    assert_eq!(outcome.status, "completed");
    assert!(root.join(format!("movies/{whole}.mkv")).exists());
    Ok(())
}

#[laravel::test]
async fn a_partial_response_is_refused_for_good(_app: Application) -> laravel::Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-storage/cache-transfer")
        .join(laravel::str::uuid().to_string());
    let body = || {
        client::response()
            .header("Content-Type", "video/x-matroska")
            .header("Content-Length", "5")
            .body("12345")
    };
    // By its status, or by its range under a 200
    let responses = [body().status(206), body().header("Content-Range", "bytes 0-4/10")];
    for (movie, response) in (1..).zip(responses) {
        let _http = client::fake().with("127.0.0.1/*", response);
        let id = row(movie).await?;
        let outcome = cached_content::download(&options(id, root.clone()), &laravel::time::tz::TimeZone::UTC).await?;
        assert_eq!(outcome.status, "failed");
        assert!(!outcome.retry);
        assert_eq!(
            outcome.message.as_deref(),
            Some("The provider returned a partial response instead of the full file.")
        );
        assert!(!root.join(format!("movies/{id}.mkv")).exists());
        assert!(!root.join(format!("movies/{id}.mkv.part")).exists());
    }
    Ok(())
}
