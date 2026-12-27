//! Exercise the actual Redis slot limit with fake HTTP responses.

use std::time::Duration;

use app::playlist::import::provider::{Provider, Throttle};
use laravel::http::client;
use laravel::task::timeout;
use laravel::testing::prelude::*;

fn provider(limit: i64) -> Provider {
    Provider {
        reach_private: true,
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
async fn a_stream_check_only_blocks_requests_to_its_host(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("*", 200);
    let host = format!("{}.test", laravel::str::uuid());
    let stream = format!("https://{host}/live/one/pass/9.ts");
    // Another account, over another scheme and port
    let guide = format!("http://{host}:8080/xmltv.php?username=two&password=pass");
    let other = format!("https://other-{host}/live/one/pass/9.ts");
    let imports = provider(1);
    let files = tempfile::tempdir()?;
    let path = files.path().join("guide.xml");

    provider(1)
        .throttled_task(Some(&stream), || async {
            timeout(Duration::from_secs(2), imports.get(&other, 5))
                .await
                .expect("an unrelated provider was blocked")
                .unwrap();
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
async fn series_imports_wait_for_the_fallback_hosts_slot(_app: Application) -> laravel::Result<()> {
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
            reach_private: true,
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

#[laravel::test]
async fn xtream_calls_hold_every_url_to_the_guard(_app: Application) -> laravel::Result<()> {
    use app::media::vod_metadata::Xtream;
    use app::playlist::xtream_account::{DnsHealthOptions, find_working_url, user_info};

    let http = client::fake()
        .with(
            "203.0.113.10/*",
            client::response()
                .status(302)
                .header("Location", "http://169.254.169.254/latest/meta-data/"),
        )
        .with("*", r#"{"user_info": {"status": "Active"}}"#);
    let mut xtream = Xtream {
        server: "http://203.0.113.10".into(),
        username: "a".into(),
        password: "b".into(),
        fallback_urls: vec!["http://127.0.0.1:8080".into()],
        user_agent: "Test".into(),
        verify_tls: true,
        retry_limit: 5,
        reach_private: false,
    };
    // Refused once each, not retried
    let outcome = timeout(Duration::from_secs(2), user_info(xtream.clone(), 5, false))
        .await
        .expect("a refused URL was retried");
    assert!(outcome.info.is_none());
    assert!(outcome.error.is_some_and(|error| error.contains("private/reserved IP")));
    http.assert_sent_count(1);

    let mut health = DnsHealthOptions {
        urls: vec!["http://127.0.0.1:8080".into()],
        primary_url: "http://127.0.0.1:8080".into(),
        username: "a".into(),
        password: "b".into(),
        user_agent: "Test".into(),
        verify_tls: true,
        reach_private: false,
    };
    assert_eq!(find_working_url(&health).await, None);
    http.assert_sent_count(1);

    health.reach_private = true;
    assert_eq!(
        find_working_url(&health).await.as_deref(),
        Some("http://127.0.0.1:8080")
    );
    xtream.server = "http://127.0.0.1:8080".into();
    xtream.reach_private = true;
    assert!(user_info(xtream, 5, false).await.info.is_some());
    http.assert_sent_count(3);
    Ok(())
}

/// The response is stored for the source's owner, so only the account's own fields are kept.
#[laravel::test]
async fn an_account_status_keeps_only_the_accounts_fields(_app: Application) -> laravel::Result<()> {
    use app::playlist::xtream_account::{status_fields, user_info};
    use serde_json::json;

    let _http = client::fake().with(
        "*",
        r#"{"user_info": {"status": "Active"}, "server_info": {"timezone": "UTC"}, "secret": "x"}"#,
    );
    let xtream = app::media::vod_metadata::Xtream {
        server: "http://203.0.113.10".into(),
        username: "a".into(),
        password: "b".into(),
        fallback_urls: vec![],
        user_agent: "Test".into(),
        verify_tls: true,
        retry_limit: 1,
        reach_private: false,
    };
    assert_eq!(
        user_info(xtream, 5, false).await.info,
        Some(json!({"user_info": {"status": "Active"}, "server_info": {"timezone": "UTC"}}))
    );
    assert_eq!(status_fields(json!({"secret": "x"})), json!([]));
    assert_eq!(status_fields(json!(["secret"])), json!([]));
    Ok(())
}
