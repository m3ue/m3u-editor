//! A playlist's saved rules failing: a pipeline run is failed as its phase chain's `->catch()`
//! fails it, and a run queued outside the pipeline has the editor run its PHP chain's catch
//! callbacks (`fail_chain`), or nothing when the job wasn't part of a chain. The pipeline run
//! never reaches the editor, so only the chain test records its callbacks.

use app::jobs::RunFindReplaceRules;
use app::playlist::rules::SortRule;
use app::support::callbacks;
use laravel::db::{self, Values};
use laravel::testing::prelude::*;
use serde_json::Value;

const UNSUPPORTED: &str =
    "Column 'rating' is not supported for target 'live_groups' (no rating source on live channels).";

async fn playlist() -> laravel::Result<(i64, i64)> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok((user_id, playlist_id))
}

/// Sort rules that fail before touching a channel: live groups have no rating to sort by
fn failing_rules(playlist_id: i64, user_id: i64, context: Value) -> RunFindReplaceRules {
    RunFindReplaceRules {
        playlist_id,
        user_id,
        rules: Vec::new(),
        sort_rules: vec![SortRule {
            enabled: true,
            target: Some("live_groups".into()),
            column: Some("rating".into()),
            sort: None,
            group: None,
        }],
        timezone: None,
        context,
    }
}

#[laravel::test]
async fn fails_the_pipeline_run(app: Application) -> laravel::Result<()> {
    let (user_id, playlist_id) = playlist().await?;
    let run_id: i64 = db::table("sync_runs")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("user_id", user_id)
                .set("status", "running")
                .set("phases", json!(["find_replace", "sync_completed"]))
                .set("phase_statuses", json!({}))
                .set("current_phase", "find_replace")
                .set("context", json!({"playlist_id": playlist_id})),
            "id",
        )
        .await?;

    failing_rules(playlist_id, user_id, json!({"sync_run_id": run_id}))
        .dispatch_sync()
        .await?;

    app.assert_database_has(
        "sync_runs",
        json!({
            "id": run_id,
            "status": "failed",
            "progress_message": format!("Chain job failed: {UNSUPPORTED}"),
        }),
    )
    .await;
    let (statuses,): (Value,) = db::table("sync_runs")
        .select(["phase_statuses"])
        .filter(db::col("id").eq(run_id))
        .first()
        .await?
        .expect("the run");
    assert_eq!(statuses["find_replace"]["status"], json!("failed"));
    Ok(())
}

// The editor callbacks fake is process wide, so only this test records with it
#[laravel::test]
async fn hands_the_chain_back_to_fail_outside_the_pipeline(_app: Application) -> laravel::Result<()> {
    let editor = callbacks::fake();
    let (user_id, playlist_id) = playlist().await?;

    failing_rules(
        playlist_id,
        user_id,
        json!({"sync_run_id": null, "chain": "chain-state"}),
    )
    .dispatch_sync()
    .await?;
    assert_eq!(
        editor.take(),
        [(
            "App\\Jobs\\RustWorker\\PanelJobRequested@handle".to_owned(),
            json!({"job": "fail_chain", "data": {"chain": "chain-state", "message": UNSUPPORTED}}),
        )]
    );

    // A job queued on its own: nothing for the editor to run
    failing_rules(playlist_id, user_id, json!({"sync_run_id": null, "chain": null}))
        .dispatch_sync()
        .await?;
    assert!(editor.take().is_empty());
    Ok(())
}
