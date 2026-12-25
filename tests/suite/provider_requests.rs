//! Exercise the actual Redis slot limit with fake HTTP responses.

use std::time::Duration;

use app::playlist::import::provider::{Provider, Throttle};
use laravel::http::client;
use laravel::task::timeout;
use laravel::testing::prelude::*;

fn provider(limit: i64) -> Provider {
    Provider {
        user_agent: "Test".into(),
        verify_tls: true,
        throttle: Throttle {
            enabled: true,
            delay_ms: 0,
            max_concurrent: limit,
        },
    }
}

#[laravel::test]
async fn a_stream_check_only_blocks_requests_for_its_account(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("*", 200);
    let host = format!("https://{}.test", laravel::str::uuid());
    let stream = format!("{host}/live/one/pass/9.ts");
    let guide = format!("{host}/xmltv.php?username=one&password=pass");
    let other = format!("{host}/player_api.php?username=two&password=pass");
    let imports = provider(1);
    let files = tempfile::tempdir()?;
    let path = files.path().join("guide.xml");

    provider(1)
        .throttled_task(Some(&stream), || async {
            for url in [&other[..], "https://different.test/live/one/pass/9.ts"] {
                timeout(Duration::from_secs(2), imports.get(url, 5))
                    .await
                    .expect("an unrelated account was blocked")
                    .unwrap();
            }
            assert!(
                timeout(Duration::from_millis(200), imports.download(&guide, &path, 5))
                    .await
                    .is_err()
            );
            assert!(!path.exists());
        })
        .await;
    let status = timeout(Duration::from_secs(2), imports.download(&guide, &path, 5))
        .await
        .expect("slot was not released")
        .unwrap();
    assert_eq!(status, 200);
    Ok(())
}

#[laravel::test]
async fn a_failed_request_releases_only_its_own_slot(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("*", 404);
    let host = format!("https://{}.test", laravel::str::uuid());
    let stream = format!("{host}/movie/user/pass/9.mp4");
    let api = format!("{host}/player_api.php?username=user&password=pass");
    let client = provider(2);

    client
        .throttled_task(Some(&stream), || async {
            let result = timeout(Duration::from_secs(2), client.get(&api, 5)).await.unwrap();
            assert!(matches!(result, Err(error) if error.status == Some(404)));
            let second = client.throttled_task(Some(&api), || async {
                let third = client.throttled_task(Some(&stream), || async {});
                assert!(timeout(Duration::from_millis(200), third).await.is_err());
            });
            timeout(Duration::from_secs(2), second)
                .await
                .expect("the failed request leaked its slot");
        })
        .await;
    Ok(())
}

#[laravel::test]
async fn series_imports_wait_for_the_fallback_accounts_slot(_app: Application) -> laravel::Result<()> {
    use app::media::vod_metadata::Xtream;
    use app::playlist::xtream_account::{SeriesOptions, sync_series};

    let http = client::fake()
        .with("primary.example.test/*", 503)
        .with("fallback.example.test/*", "[]");
    let probes = provider(1);
    let fallback = "https://fallback.example.test";
    let options = SeriesOptions {
        playlist_id: 0,
        user_id: 0,
        category_id: 0,
        source_category_id: 0,
        series: Vec::new(),
        import_all: true,
        batch_no: laravel::str::uuid().to_string(),
        rate_limited: false,
        throttle: probes.throttle.clone(),
        xtream: Xtream {
            server: "https://primary.example.test".into(),
            username: "user+name".into(),
            password: "pass%word".into(),
            fallback_urls: vec![fallback.into()],
            user_agent: "Test".into(),
            verify_tls: true,
            retry_limit: 1,
        },
    };

    let timezone = laravel::time::tz::TimeZone::UTC;
    let stream = format!("{fallback}/series/user+name/pass%25word/1.mkv");
    probes
        .throttled_task(Some(&stream), || async {
            let waiting = timeout(Duration::from_millis(300), sync_series(&options, &timezone)).await;
            assert!(waiting.is_err());
            http.assert_sent(|request| request.url().starts_with("https://primary.example.test/"));
            http.assert_not_sent(|request| request.url().starts_with(fallback));
        })
        .await;
    let result = timeout(Duration::from_secs(3), sync_series(&options, &timezone))
        .await
        .expect("primary or fallback slot leaked")?;
    assert_eq!(result.promoted_url.as_deref(), Some(fallback));
    Ok(())
}
