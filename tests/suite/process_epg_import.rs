//! An EPG import's start (the editor's `ProcessEpgImport`): the XMLTV downloaded next to the
//! guide file and its channel import queued, a refused download failing the import, a merged
//! EPG's guide built from its sources, and SchedulesDirect EPGs routed onto their own queue.

use std::path::PathBuf;

use app::epg::actions;
use app::jobs::{ImportEpgChannels, ProcessEpgImport, StartEpgCache};
use app::models::Epg;
use app::playlist::sync_reset;
use app::support::{plugin_hooks, storage};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::{broadcast, queue};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const GUIDE: &str = r#"<tv><channel id="news"><display-name>News</display-name></channel><programme channel="news" start="20260101000000 +0000"><title>Bulletin</title></programme></tv>"#;

struct Fixture {
    user_id: i64,
    epg_id: i64,
    uuid: String,
}

async fn user() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await
}

async fn admin() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "admin")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret")
                .set("is_admin", true),
            "id",
        )
        .await
}

async fn epg(user_id: i64, attributes: Values) -> laravel::Result<Fixture> {
    let uuid = laravel::str::uuid();
    let epg_id: i64 = db::table("epgs")
        .insert_get_id(
            attributes
                .set("name", "Guide")
                .set("uuid", uuid)
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        epg_id,
        uuid: uuid.to_string(),
    })
}

fn guide_dir(fixture: &Fixture) -> PathBuf {
    storage::local_disk().join(format!("epg/{}", fixture.uuid))
}

async fn reset(fixture: &Fixture) -> laravel::Result<()> {
    let epg = Epg::find(fixture.epg_id).await?.or_abort(404)?;
    actions::reset(&epg, laravel::time::Timestamp::now()).await
}

async fn state(fixture: &Fixture) -> laravel::Result<(String, f64, bool, Option<String>)> {
    Ok(db::table("epgs")
        .select(["status", "progress", "processing", "errors"])
        .filter(col("id").eq(fixture.epg_id))
        .first()
        .await?
        .expect("the EPG"))
}

#[laravel::test]
async fn downloads_the_guide_and_queues_its_channel_import(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ImportEpgChannels>();
    let http = client::fake().with("203.0.113.10/*", GUIDE);
    let fixture = epg(
        user().await?,
        Values::new().set("url", "http://203.0.113.10/my guide.xml"),
    )
    .await?;

    ProcessEpgImport::new(fixture.epg_id, false).dispatch_sync().await?;

    http.assert_sent(|request| request.url() == "http://203.0.113.10/my%20guide.xml");
    assert_eq!(state(&fixture).await?, ("processing".into(), 10.0, true, None));
    let pushed = queue.pushed::<ImportEpgChannels>();
    assert_eq!(pushed.len(), 1);
    let import = pushed[0].job();
    let download = import.context["download_path"].as_str().unwrap_or_default();
    assert!(download.starts_with(&format!("epg/{}/epg.xml.", fixture.uuid)));
    assert!(download.ends_with(".download"));
    assert_eq!(import.file, storage::local_disk().join(download));
    assert_eq!(std::fs::read_to_string(&import.file)?, GUIDE);

    std::fs::remove_dir_all(guide_dir(&fixture))?;
    Ok(())
}

#[laravel::test]
async fn fails_the_import_and_drops_a_refused_download(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let _http = client::fake().with("203.0.113.10/*", 404);
    let fixture = epg(user().await?, Values::new().set("url", "http://203.0.113.10/guide.xml")).await?;

    ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync().await?;

    let (status, progress, processing, errors) = state(&fixture).await?;
    assert_eq!((status.as_str(), progress, processing), ("failed", 100.0, false));
    assert!(errors.is_some_and(|errors| errors.contains("404")));
    assert_eq!(std::fs::read_dir(guide_dir(&fixture))?.count(), 0);
    queue.assert_not_pushed::<ImportEpgChannels>();

    let _ = std::fs::remove_dir_all(guide_dir(&fixture));
    Ok(())
}

/// GHSA-qx63-c4gw-jr24: a user's guide URL read the server's own network back to them.
#[laravel::test]
async fn a_users_guide_downloads_only_from_public_addresses(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let http = client::fake().with("*", GUIDE);

    for url in [
        "http://127.0.0.1:6379/guide.xml",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/guide.xml",
    ] {
        let fixture = epg(user().await?, Values::new().set("url", url)).await?;
        ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync().await?;
        let (status, _, _, errors) = state(&fixture).await?;
        assert_eq!(status, "failed", "{url}");
        assert!(
            errors.is_some_and(
                |errors| errors.contains("private/reserved IP") && errors.contains("ALLOW_PRIVATE_SOURCE_URLS")
            ),
            "{url}"
        );
        let _ = std::fs::remove_dir_all(guide_dir(&fixture));
    }
    http.assert_nothing_sent();
    queue.assert_not_pushed::<ImportEpgChannels>();
    Ok(())
}

#[laravel::test]
async fn a_users_guide_cant_redirect_to_a_private_address(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let http = client::fake()
        .with(
            "203.0.113.10/private.xml",
            client::response()
                .status(302)
                .header("Location", "http://127.0.0.1/guide.xml"),
        )
        .with(
            "203.0.113.10/moved.xml",
            client::response().status(302).header("Location", "/guide.xml"),
        )
        .with("*", GUIDE);

    let refused = epg(
        user().await?,
        Values::new().set("url", "http://203.0.113.10/private.xml"),
    )
    .await?;
    ProcessEpgImport::new(refused.epg_id, true).dispatch_sync().await?;
    assert_eq!(state(&refused).await?.0, "failed");
    http.assert_sent_count(1);
    queue.assert_not_pushed::<ImportEpgChannels>();

    let moved = epg(user().await?, Values::new().set("url", "http://203.0.113.10/moved.xml")).await?;
    ProcessEpgImport::new(moved.epg_id, true).dispatch_sync().await?;
    let pushed = queue.pushed::<ImportEpgChannels>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(std::fs::read_to_string(&pushed[0].job().file)?, GUIDE);
    http.assert_sent(|request| request.url() == "http://203.0.113.10/guide.xml");

    let _ = std::fs::remove_dir_all(guide_dir(&refused));
    std::fs::remove_dir_all(guide_dir(&moved))?;
    Ok(())
}

#[laravel::test]
async fn an_admins_guide_downloads_from_the_local_network(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ImportEpgChannels>();
    let _http = client::fake().with("192.168.1.20:34400/*", GUIDE);
    let fixture = epg(
        admin().await?,
        Values::new().set("url", "http://192.168.1.20:34400/xmltv/threadfin.xml"),
    )
    .await?;

    ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync().await?;

    assert_eq!(queue.pushed::<ImportEpgChannels>().len(), 1);
    std::fs::remove_dir_all(guide_dir(&fixture))?;
    Ok(())
}

#[laravel::test]
async fn leaves_a_processing_epg_alone_unless_forced(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ImportEpgChannels>();
    let fixture = epg(
        user().await?,
        Values::new()
            .set("url", "/nowhere/guide.xml")
            .set("status", "processing")
            .set("processing", true)
            .set("progress", 40),
    )
    .await?;

    ProcessEpgImport::new(fixture.epg_id, false).dispatch_sync().await?;

    assert_eq!(state(&fixture).await?, ("processing".into(), 40.0, true, None));
    queue.assert_not_pushed::<ImportEpgChannels>();
    Ok(())
}

#[laravel::test]
async fn drops_an_import_queued_before_a_reset(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ImportEpgChannels>();
    let fixture = epg(user().await?, Values::new().set("url", "/nowhere/guide.xml")).await?;
    let import = ProcessEpgImport {
        epg_id: fixture.epg_id,
        force: true,
        queued_at: laravel::time::Timestamp::now().as_second() as f64 - 5.0,
        schedules_direct_queue: false,
    };
    sync_reset::record_reset("Epg", fixture.epg_id).await?;

    import.dispatch_sync().await?;

    assert_eq!(state(&fixture).await?.0, "pending");
    queue.assert_not_pushed::<ImportEpgChannels>();
    Ok(())
}

#[laravel::test]
async fn routes_schedules_direct_onto_its_single_worker_queue(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let fixture = epg(user().await?, Values::new().set("source_type", "schedules_direct")).await?;

    app.job(ProcessEpgImport {
        epg_id: fixture.epg_id,
        force: false,
        queued_at: 12.5,
        schedules_direct_queue: false,
    })
    .await
    .assert_succeeded();

    queue.assert_pushed_where::<ProcessEpgImport>(|job| {
        job.epg_id == fixture.epg_id
            && job.queued_at == 12.5
            && !job.force
            && job.schedules_direct_queue
            && job.queue().ends_with("-sd")
    });
    // Untouched until the single-process queue runs it
    assert_eq!(state(&fixture).await?.0, "pending");
    Ok(())
}

#[laravel::test]
async fn leaves_other_imports_on_the_main_queue(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let fixture = epg(user().await?, Values::new().set("url", "/nowhere/guide.xml")).await?;

    app.job(ProcessEpgImport::new(fixture.epg_id, true))
        .await
        .assert_succeeded();

    queue.assert_not_pushed::<ProcessEpgImport>();
    Ok(())
}

#[laravel::test]
async fn a_merged_guide_reads_only_an_admins_local_sources(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let _queue = queue::fake().except::<ProcessEpgImport>();
    let file = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    std::fs::write(&file, GUIDE)?;
    let path = file.display().to_string();

    // A built guide goes on to its cache
    for (owner, status) in [(user().await?, "failed"), (admin().await?, "processing")] {
        let merged = epg(owner, Values::new().set("is_merged", true)).await?;
        let source = epg(owner, Values::new().set("url", path.as_str())).await?;
        db::table("merged_epg_epg")
            .insert(
                Values::new()
                    .set("merged_epg_id", merged.epg_id)
                    .set("epg_id", source.epg_id)
                    .set("sort_order", 0),
            )
            .await?;
        ProcessEpgImport::new(merged.epg_id, true).dispatch_sync().await?;
        assert_eq!(state(&merged).await?.0, status);
        assert_eq!(guide_dir(&merged).join("epg.xml").exists(), status == "processing");
        let _ = std::fs::remove_dir_all(guide_dir(&merged));
    }
    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn builds_a_merged_guide_from_its_sources(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let user_id = user().await?;
    let merged = epg(user_id, Values::new().set("is_merged", true)).await?;
    let mut sources = Vec::new();
    for (order, id) in ["first.test", "second.test"].iter().enumerate() {
        let source = epg(
            user_id,
            Values::new().set("url", format!("https://guide.example.test/{id}.xml")),
        )
        .await?;
        std::fs::create_dir_all(guide_dir(&source))?;
        std::fs::write(
            guide_dir(&source).join("epg.xml"),
            format!(
                r#"<tv><channel id="{id}"><display-name>{id}</display-name></channel><channel id="first.test"/><programme channel="{id}"/></tv>"#
            ),
        )?;
        db::table("merged_epg_epg")
            .insert(
                Values::new()
                    .set("merged_epg_id", merged.epg_id)
                    .set("epg_id", source.epg_id)
                    .set("sort_order", order as i64),
            )
            .await?;
        sources.push(source);
    }

    ProcessEpgImport::new(merged.epg_id, true).dispatch_sync().await?;

    let counts: (i32, i32) = db::table("epgs")
        .select(["channel_count", "programme_count"])
        .filter(col("id").eq(merged.epg_id))
        .first()
        .await?
        .expect("the EPG");
    assert_eq!(counts, (2, 2));
    let guide = std::fs::read_to_string(guide_dir(&merged).join("epg.xml"))?;
    assert!(guide.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\"><tv generator-info-name=\"Generated by m3u editor\""));
    assert_eq!(guide.matches("<channel ").count(), 2);
    let titles: Vec<String> = db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(merged.user_id))
        .pluck("title")
        .await?;
    assert_eq!(titles, ["EPG Synced"]);
    // The sync listener rebuilds its cache
    queue.assert_pushed_where::<StartEpgCache>(|cache| cache.uuid == merged.uuid);
    assert_eq!(std::fs::read_dir(guide_dir(&merged))?.count(), 1);

    for fixture in sources.iter().chain([&merged]) {
        std::fs::remove_dir_all(guide_dir(fixture))?;
    }
    Ok(())
}

#[laravel::test]
async fn fails_a_merged_epg_without_sources_and_keeps_its_guide(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let _queue = queue::fake().except::<ProcessEpgImport>();
    let merged = epg(user().await?, Values::new().set("is_merged", true)).await?;
    std::fs::create_dir_all(guide_dir(&merged))?;
    std::fs::write(guide_dir(&merged).join("epg.xml"), "last good")?;

    ProcessEpgImport::new(merged.epg_id, true).dispatch_sync().await?;

    let (status, _, processing, errors) = state(&merged).await?;
    assert_eq!((status.as_str(), processing), ("failed", false));
    assert!(errors.is_some_and(|errors| errors.starts_with("Invalid merged EPG configuration.")));
    assert_eq!(
        std::fs::read_to_string(guide_dir(&merged).join("epg.xml"))?,
        "last good"
    );

    std::fs::remove_dir_all(guide_dir(&merged))?;
    Ok(())
}

#[laravel::test]
async fn hands_a_local_xmltv_file_to_the_channel_import(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ImportEpgChannels>();
    let file = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    std::fs::write(&file, GUIDE)?;
    let fixture = epg(admin().await?, Values::new().set("url", file.display().to_string())).await?;

    ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync().await?;

    let pushed = queue.pushed::<ImportEpgChannels>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().file, file);
    assert_eq!(pushed[0].job().context["download_path"], json!(null));

    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn reads_no_local_path_of_a_user_who_is_not_an_admin(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let file = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    std::fs::write(&file, GUIDE)?;
    let fixture = epg(user().await?, Values::new().set("url", file.display().to_string())).await?;

    ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync().await?;

    let (status, _, processing, errors) = state(&fixture).await?;
    assert_eq!((status.as_str(), processing), ("failed", false));
    assert!(errors.is_some_and(|errors| errors.contains("Invalid EPG file")));
    queue.assert_not_pushed::<ImportEpgChannels>();

    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn fails_without_a_readable_xmltv_file_and_keeps_the_channels(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let fixture = epg(user().await?, Values::new()).await?;
    let channel_id: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "One")
                .set("channel_id", "one")
                .set("epg_id", fixture.epg_id)
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;

    ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync().await?;

    let (status, _, processing, errors) = state(&fixture).await?;
    assert_eq!((status.as_str(), processing), ("failed", false));
    assert!(errors.is_some_and(|errors| errors.starts_with("Invalid EPG file.")));
    app.assert_database_has("epg_channels", json!({ "id": channel_id }))
        .await;
    queue.assert_not_pushed::<ImportEpgChannels>();
    Ok(())
}

/// "Reset status" while the provider is still sending the guide.
#[laravel::test]
async fn a_reset_during_the_download_stops_the_import(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().except::<ProcessEpgImport>();
    let _broadcasts = broadcast::fake();
    let user_id = admin().await?;
    let answers = [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{GUIDE}", GUIDE.len()),
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
    ];
    for answer in answers {
        let provider = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/guide.xml", provider.local_addr()?);
        let fixture = epg(
            user_id,
            Values::new().set("url", url).set("auto_resync_on_failure", true),
        )
        .await?;
        std::fs::create_dir_all(guide_dir(&fixture))?;
        // The next import's, which this one leaves alone
        let next = guide_dir(&fixture).join("epg.xml.next.download");
        std::fs::write(&next, GUIDE)?;

        let respond = async {
            let (mut socket, _) = provider.accept().await?;
            let _ = socket.read(&mut [0; 4096]).await?;
            reset(&fixture).await?;
            socket.write_all(answer.as_bytes()).await?;
            laravel::Result::<()>::Ok(())
        };
        let import = ProcessEpgImport::new(fixture.epg_id, true).dispatch_sync();
        let (responded, imported) = tokio::join!(respond, import);
        responded?;
        imported?;

        assert_eq!(state(&fixture).await?, ("pending".into(), 0.0, false, None));
        assert_eq!(std::fs::read_dir(guide_dir(&fixture))?.count(), 1);
        assert!(next.exists());
        std::fs::remove_dir_all(guide_dir(&fixture))?;
    }
    queue.assert_not_pushed::<ImportEpgChannels>();
    let notified = db::table("notifications")
        .filter(col("notifiable_id").eq(user_id))
        .count()
        .await?;
    assert_eq!(notified, 0);
    Ok(())
}

/// A source that's a pipe holds the merge until the EPG is reset.
#[cfg(unix)]
#[laravel::test]
async fn a_reset_during_a_merge_keeps_the_guide(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ProcessEpgImport>();
    let user_id = admin().await?;
    let pipe = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status()?.success());
    let merged = epg(user_id, Values::new().set("is_merged", true)).await?;
    let source = epg(user_id, Values::new().set("url", pipe.display().to_string())).await?;
    db::table("merged_epg_epg")
        .insert(
            Values::new()
                .set("merged_epg_id", merged.epg_id)
                .set("epg_id", source.epg_id)
                .set("sort_order", 0),
        )
        .await?;
    std::fs::create_dir_all(guide_dir(&merged))?;
    std::fs::write(guide_dir(&merged).join("epg.xml"), "last guide")?;

    let feed = async {
        // Opens once the merge reads it
        let mut source = tokio::fs::OpenOptions::new().write(true).open(&pipe).await?;
        reset(&merged).await?;
        source.write_all(GUIDE.as_bytes()).await?;
        source.flush().await?;
        laravel::Result::<()>::Ok(())
    };
    let import = ProcessEpgImport::new(merged.epg_id, true).dispatch_sync();
    let (fed, imported) =
        tokio::time::timeout(std::time::Duration::from_secs(20), async { tokio::join!(feed, import) })
            .await
            .expect("the merge reads its source once");
    fed?;
    imported?;

    assert_eq!(state(&merged).await?, ("pending".into(), 0.0, false, None));
    assert_eq!(
        std::fs::read_to_string(guide_dir(&merged).join("epg.xml"))?,
        "last guide"
    );
    assert_eq!(std::fs::read_dir(guide_dir(&merged))?.count(), 1);
    queue.assert_not_pushed::<StartEpgCache>();
    std::fs::remove_dir_all(guide_dir(&merged))?;
    std::fs::remove_file(pipe)?;
    Ok(())
}
