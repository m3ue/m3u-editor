use std::collections::HashMap;

use laravel::queue::{Queueable, job};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::media::tmdb::client::{Client, Config};
use crate::support::callbacks;

/// One Dynamic Group rule whose members come from TMDB.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    /// The rule's position in `dynamic_groups_config` (its `sort_order`).
    pub index: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub source: String,
    #[serde(default)]
    pub params: Value,
}

/// Queued by the editor's sync pipeline for its Dynamic Groups phase: collects each rule's
/// TMDB ids (`collectDynamicGroupResults()`) behind the shared TMDB rate limit. The editor's
/// `DynamicGroupIdsCollected` runs `SyncDynamicGroups` with them.
#[derive(Queueable)]
pub struct CollectDynamicGroupIds {
    pub playlist_id: i64,
    pub tmdb: Config,
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.dynamic-group-ids", tries = 1, timeout = 30.minutes())]
impl CollectDynamicGroupIds {
    async fn handle(self) -> laravel::Result<()> {
        let client = Client::new(self.tmdb.clone());
        let mut ids: HashMap<String, Vec<String>> = HashMap::new();
        for rule in &self.rules {
            ids.insert(
                rule.index.to_string(),
                client.dynamic_group_ids(&rule.kind, &rule.source, &rule.params).await,
            );
        }
        tracing::info!(
            playlist_id = self.playlist_id,
            rules = self.rules.len(),
            "collected dynamic group TMDB ids"
        );
        report(self.playlist_id, "completed", json!({"ids": ids}), &self.context).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        report(
            self.playlist_id,
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

async fn report(playlist_id: i64, stage: &str, result: Value, context: &Value) -> laravel::Result<()> {
    callbacks::push(
        "import",
        "App\\Jobs\\RustWorker\\DynamicGroupIdsCollected@handle",
        json!({"playlist_id": playlist_id, "stage": stage, "result": result, "context": context}),
    )
    .await
}
