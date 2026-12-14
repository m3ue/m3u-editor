use std::collections::HashMap;

use laravel::queue::{Queueable, job};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::media::tmdb::client::{Client, Config};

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

/// Queued for a playlist's Dynamic Groups (by the sync pipeline's phase, or the editor's
/// refresh): collects each rule's TMDB ids (`collectDynamicGroupResults()`) behind the shared
/// TMDB rate limit, then syncs the groups with them (`media::dynamic_groups::collected()`).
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
        collected(self.playlist_id, &self.context, Ok(&ids)).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        collected(self.playlist_id, &self.context, Err(&error.to_string())).await
    }
}

/// Queued by the editor for a playlist's Dynamic Groups outside a sync run (a form save's
/// delayed refresh, the daily `app:refresh-dynamic-groups`): `SyncDynamicGroups::handle()`, which
/// collects the rules' TMDB ids or syncs the groups now (`media::dynamic_groups::start()`).
#[derive(Queueable)]
pub struct RefreshDynamicGroups {
    pub playlist_id: i64,
}

#[job(name = "playlist.refresh-dynamic-groups", tries = 1, timeout = 15.minutes())]
impl RefreshDynamicGroups {
    async fn handle(self) -> laravel::Result<()> {
        crate::media::dynamic_groups::start(self.playlist_id, None).await
    }
}

async fn collected(
    playlist_id: i64,
    context: &Value,
    ids: Result<&HashMap<String, Vec<String>>, &str>,
) -> laravel::Result<()> {
    let run_id = context.get("sync_run_id").and_then(Value::as_i64);
    crate::media::dynamic_groups::collected(playlist_id, run_id, ids).await
}
