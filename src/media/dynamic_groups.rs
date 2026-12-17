//! `App\Jobs\SyncDynamicGroups` for the sync pipeline's Dynamic Groups phase and the refreshes
//! queued outside it: each rule in a playlist's `dynamic_groups_config` materialized as a
//! `dynamic_groups` row with its members (the VOD channels or series whose TMDB id the rule's
//! TMDB list holds, in its order), then the rows of rules since removed deleted.
//! `CollectDynamicGroupIds` collects the rules' TMDB ids first.

use std::collections::HashMap;

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};

use crate::jobs::{CollectDynamicGroupIds, CompleteSyncPhase, DynamicGroupRule};
use crate::models::{Playlist, SyncRunPhase};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php_json, strings};

/// `MEMBERSHIP_CHUNK_SIZE`.
const CHUNK_SIZE: usize = 1000;

/// `EMPTY_RUN_MARKER_ITEM_ID`: the snapshot row of a run that matched nothing.
const EMPTY_RUN_MARKER_ITEM_ID: i64 = 0;

/// `app:refresh-dynamic-groups` (daily at 04:15): a refresh queued for each playlist with an
/// enabled Dynamic Groups rule (`DynamicGroup::configHasEnabledRule()`). Returns how many.
pub async fn queue_daily_refreshes() -> laravel::Result<usize> {
    let configs: Vec<(i64, Value)> = db::table("playlists")
        .select(["id", "dynamic_groups_config"])
        .filter(col("dynamic_groups_config").is_not_null())
        .order_by(col("id").asc())
        .get()
        .await?;
    let mut count = 0;
    for (playlist_id, config) in configs {
        let enabled = config.as_array().is_some_and(|rules| {
            rules
                .iter()
                .any(|rule| rule.get("enabled").is_some_and(php_json::truthy))
        });
        if enabled {
            crate::jobs::RefreshDynamicGroups { playlist_id }.dispatch().await?;
            count += 1;
        }
    }
    Ok(count)
}

/// `SyncPipelineService::dispatchDynamicGroups()` for a sync run, and `SyncDynamicGroups::handle()`
/// for a refresh outside one (`run_id` none): the rules' TMDB ids collected (then `collected()`
/// runs the sync), or, with TMDB unconfigured or no rule to fetch, the sync run now (its cleanup
/// still drops stale rows) and a run's phase completed.
pub async fn start(playlist_id: i64, run_id: Option<i64>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let rules = fetch_rules(playlist_id).await?;
    if let Some(tmdb) = crate::media::on_demand::tmdb_config(&settings)
        && !rules.is_empty()
    {
        CollectDynamicGroupIds {
            playlist_id,
            tmdb,
            rules,
            context: json!({"sync_run_id": run_id}),
        }
        .dispatch()
        .await?;
        return Ok(());
    }
    refresh(playlist_id, run_id, &HashMap::new()).await
}

/// `SyncDynamicGroups::REFRESH_DELAY_SECONDS`.
const REFRESH_DELAY_SECONDS: i64 = 30;

/// The source form's `afterSave()` with changed rules: `SyncDynamicGroups::handle()` now (each
/// rule's row named and ordered, its members kept, and removed rules' rows dropped), then
/// `queueRefresh()`, which fetches the members once per delay however many saves come in.
pub async fn rules_saved(playlist_id: i64) -> laravel::Result<()> {
    refresh(playlist_id, None, &HashMap::new()).await?;
    queue_refresh(playlist_id).await
}

/// `SyncDynamicGroups::queueRefresh()`: a refresh in a while, once however many saves ask.
pub async fn queue_refresh(playlist_id: i64) -> laravel::Result<()> {
    let key = format!("dynamic-groups:refresh:{playlist_id}");
    if crate::support::php_cache::add_number(&key, 1, REFRESH_DELAY_SECONDS).await {
        crate::jobs::RefreshDynamicGroups { playlist_id }
            .dispatch()
            .delay(REFRESH_DELAY_SECONDS.seconds())
            .await?;
    }
    Ok(())
}

/// `materializeRule()`: the rule's row created, or updated with its params, order and switch,
/// without TMDB (a new group starts empty, an edited one keeps its members until the refresh);
/// a disabled rule's members cleared. None for a rule without a valid type, source and name.
pub async fn materialize_rule(
    playlist: &Playlist,
    rule: &Map<String, Value>,
    sort_order: i64,
) -> laravel::Result<Option<i64>> {
    let (kind, source, name) = identity(rule);
    if !is_valid(&kind, &source, &name) {
        return Ok(None);
    }
    let settings = GeneralSettings::load().await?;
    let enabled = rule.get("enabled").is_some_and(php_json::truthy);
    let ids = HashMap::new();
    let group = Materialize {
        playlist,
        settings: &settings,
        rules: &[],
        kind: &kind,
        source: &source,
        name: &name,
        params: params(rule),
        sort_order,
        enabled,
        run_id: None,
        ids: &ids,
    };
    let id = group.update_or_create(None).await?;
    if !enabled {
        db::table("dynamic_group_items")
            .filter(col("dynamic_group_id").eq(id))
            .delete()
            .await?;
    }
    Ok(Some(id))
}

/// `DynamicGroup::removeRuleFromPlaylistConfig()` (its `deleted` hook): every rule of the
/// playlist's config the group was made from dropped, saved quietly (no playlist events).
pub async fn remove_rule(playlist_id: i64, group: (&str, &str, &str)) -> laravel::Result<()> {
    let config = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<Option<Value>>("dynamic_groups_config")
        .await?
        .flatten();
    let rules: Vec<Value> = match config {
        Some(Value::Array(rules)) => rules,
        Some(Value::Object(rules)) => rules.into_iter().map(|(_, rule)| rule).collect(),
        _ => return Ok(()),
    };
    let count = rules.len();
    let kept: Vec<Value> = rules
        .into_iter()
        .filter(|rule| {
            let Value::Object(rule) = rule else {
                return true;
            };
            let (kind, source, name) = identity(rule);
            (kind.as_str(), source.as_str(), name.as_str()) != group
        })
        .collect();
    if kept.len() == count {
        return Ok(());
    }
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .update(
            Values::new()
                .set("dynamic_groups_config", Value::Array(kept))
                .set("updated_at", now().await?),
        )
        .await?;
    Ok(())
}

/// `DynamicGroupIdsCollected`: the sync with the collected ids (none when the collection failed,
/// so every rule keeps its members).
pub async fn collected(
    playlist_id: i64,
    run_id: Option<i64>,
    ids: Result<&HashMap<String, Vec<String>>, &str>,
) -> laravel::Result<()> {
    let ids = match ids {
        Ok(ids) => ids
            .iter()
            .filter_map(|(index, ids)| Some((index.parse::<i64>().ok()?, ids.clone())))
            .collect(),
        Err(message) => {
            tracing::warn!(
                playlist_id,
                error = message,
                "SyncDynamicGroups: Rust worker could not collect TMDB ids, keeping the members"
            );
            HashMap::new()
        }
    };
    refresh(playlist_id, run_id, &ids).await
}

/// `handle()`: the sync, whose errors are only logged, then the pipeline phase completed
/// whatever happened (its `finally`).
async fn refresh(playlist_id: i64, run_id: Option<i64>, ids: &HashMap<i64, Vec<String>>) -> laravel::Result<()> {
    if let Err(error) = sync(playlist_id, run_id, ids).await {
        tracing::error!(playlist_id, error = %error, "SyncDynamicGroups: unhandled error");
    }
    if let Some(run_id) = run_id {
        CompleteSyncPhase {
            sync_run_id: run_id,
            phase: SyncRunPhase::DynamicGroups,
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `DynamicGroup::ruleIdentity()`: the rule's type, source and trimmed name.
pub(crate) fn identity(rule: &Map<String, Value>) -> (String, String, String) {
    let text = |name: &str| rule.get(name).map(php_json::to_string).unwrap_or_default();
    (text("type"), text("source"), strings::trim(&text("name")).to_string())
}

fn is_valid(kind: &str, source: &str, name: &str) -> bool {
    matches!(kind, "vod" | "series") && !source.is_empty() && !name.is_empty()
}

/// `(array) ($rule['tmdb_params'] ?? [])`, as PHP holds it.
fn params(rule: &Map<String, Value>) -> Value {
    match rule.get("tmdb_params") {
        None | Some(Value::Null) => json!([]),
        Some(value @ (Value::Array(_) | Value::Object(_))) => php_json::decoded_as_array(value.clone()),
        Some(scalar) => json!([scalar]),
    }
}

/// `collect($playlist->dynamic_groups_config ?? [])->values()`: the rules by their index.
pub(crate) async fn config_rules(playlist_id: i64) -> laravel::Result<Vec<(i64, Map<String, Value>)>> {
    let config = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<Option<Value>>("dynamic_groups_config")
        .await?
        .flatten();
    let rules: Vec<Value> = match config {
        Some(Value::Array(rules)) => rules,
        Some(Value::Object(rules)) => rules.into_iter().map(|(_, rule)| rule).collect(),
        _ => Vec::new(),
    };
    Ok(rules
        .into_iter()
        .enumerate()
        .filter_map(|(index, rule)| match rule {
            Value::Object(rule) => Some((index as i64, rule)),
            _ => None,
        })
        .collect())
}

/// `rustRules()`: the valid, enabled rules whose TMDB ids are fetched.
async fn fetch_rules(playlist_id: i64) -> laravel::Result<Vec<DynamicGroupRule>> {
    Ok(config_rules(playlist_id)
        .await?
        .into_iter()
        .filter_map(|(index, rule)| {
            let (kind, source, name) = identity(&rule);
            let enabled = rule.get("enabled").is_some_and(php_json::truthy);
            (is_valid(&kind, &source, &name) && enabled).then(|| DynamicGroupRule {
                index,
                kind,
                source,
                params: params(&rule),
            })
        })
        .collect())
}

/// `runSync()`: each valid rule materialized (with TMDB configured), then the rows of every
/// other rule deleted (with the query builder: the model's `deleted` hook would strip the rule
/// from the config).
async fn sync(playlist_id: i64, run_id: Option<i64>, ids: &HashMap<i64, Vec<String>>) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        tracing::warn!("SyncDynamicGroups: playlist {playlist_id} not found");
        return Ok(());
    };
    let settings = GeneralSettings::load().await?;
    let rules = config_rules(playlist.id).await?;

    let mut valid_keys = Vec::new();
    if crate::media::on_demand::tmdb_config(&settings).is_some() {
        for (index, rule) in &rules {
            let (kind, source, name) = identity(rule);
            if !is_valid(&kind, &source, &name) {
                continue;
            }
            let group = Materialize {
                playlist: &playlist,
                settings: &settings,
                rules: &rules,
                kind: &kind,
                source: &source,
                name: &name,
                params: params(rule),
                sort_order: *index,
                enabled: rule.get("enabled").is_some_and(php_json::truthy),
                run_id,
                ids,
            }
            .run()
            .await?;
            if group.is_some() {
                valid_keys.push((kind, source, name));
            }
        }
    }

    let existing = db::table("dynamic_groups")
        .select(["id", "type", "source", "name"])
        .filter(col("playlist_id").eq(playlist.id))
        .get::<(i64, String, String, String)>()
        .await?;
    let stale: Vec<i64> = existing
        .into_iter()
        .filter(|(_, kind, source, name)| {
            !valid_keys
                .iter()
                .any(|key| key.0 == *kind && key.1 == *source && key.2 == *name)
        })
        .map(|(id, ..)| id)
        .collect();
    if !stale.is_empty() {
        db::table("dynamic_groups")
            .filter(col("id").is_in(stale))
            .delete()
            .await?;
    }
    Ok(())
}

/// `materializeRule()` with its membership refreshed.
struct Materialize<'a> {
    playlist: &'a Playlist,
    settings: &'a GeneralSettings,
    rules: &'a [(i64, Map<String, Value>)],
    kind: &'a str,
    source: &'a str,
    name: &'a str,
    params: Value,
    sort_order: i64,
    enabled: bool,
    run_id: Option<i64>,
    ids: &'a HashMap<i64, Vec<String>>,
}

/// A `dynamic_groups` row's columns `updateOrCreate()` compares.
type GroupRow = (i64, Option<i64>, Option<Value>, i32, bool, Option<Timestamp>);

impl Materialize<'_> {
    /// The group's id: none for a rule TMDB returned nothing for that has no row yet.
    async fn run(&self) -> laravel::Result<Option<i64>> {
        if !self.enabled {
            let id = self.update_or_create(None).await?;
            db::table("dynamic_group_items")
                .filter(col("dynamic_group_id").eq(id))
                .delete()
                .await?;
            return Ok(Some(id));
        }

        let tmdb_ids = self.ids.get(&self.sort_order).cloned().unwrap_or_default();
        if tmdb_ids.is_empty() {
            // TMDB returned nothing (or failed): an existing group keeps its members, so its
            // Xtream category id stays stable, and only shows as enabled again
            let Some(existing) = self.existing().await? else {
                return Ok(None);
            };
            if !existing.4 {
                update(existing.0, Values::new().set("enabled", true)).await?;
            }
            return Ok(Some(existing.0));
        }

        let now = now().await?;
        let id = self.update_or_create(Some(now)).await?;
        self.sync_membership(id, &tmdb_ids).await?;

        // Rules that cache their members queue the downloads in their own job
        if self.caches_members() && crate::proxy::cached::is_enabled(self.settings) {
            crate::jobs::QueueDynamicGroupCacheDownloads::queue(id).await?;
        }
        Ok(Some(id))
    }

    /// `cacheSettings()['enabled']`: the group's rule (the first matching its identity)
    /// caches its members.
    fn caches_members(&self) -> bool {
        self.rules
            .iter()
            .find(|(_, rule)| identity(rule) == (self.kind.to_string(), self.source.to_string(), self.name.to_string()))
            .is_some_and(|(_, rule)| {
                rule.get("enabled").is_some_and(php_json::truthy)
                    && rule.get("cache_enabled").is_some_and(php_json::truthy)
            })
    }

    async fn existing(&self) -> laravel::Result<Option<GroupRow>> {
        db::table("dynamic_groups")
            .select([
                "id",
                "user_id",
                "tmdb_params",
                "sort_order",
                "enabled",
                "last_synced_at",
            ])
            .filter(col("playlist_id").eq(self.playlist.id))
            .filter(col("type").eq(self.kind))
            .filter(col("source").eq(self.source))
            .filter(col("name").eq(self.name))
            .first::<GroupRow>()
            .await
    }

    /// `DynamicGroup::updateOrCreate($identity, $attributes)`: the row created, or updated
    /// with the attributes that changed (none saved when nothing did).
    async fn update_or_create(&self, last_synced_at: Option<Timestamp>) -> laravel::Result<i64> {
        // The `array` cast stores `json_encode()` text in a plain `json` column, kept as written
        let encoded = php_json::json_encode(&self.params);
        let user_id = self.playlist.user_id;
        let sort_order = self.sort_order as i32;

        let Some((id, old_user_id, old_params, old_sort_order, old_enabled, old_synced)) = self.existing().await?
        else {
            let now = now().await?;
            let mut values = Values::new()
                .set("playlist_id", self.playlist.id)
                .set("type", self.kind)
                .set("source", self.source)
                .set("name", self.name)
                .set("user_id", user_id)
                .set("tmdb_params", db::raw!("{encoded}::json"))
                .set("sort_order", sort_order)
                .set("enabled", self.enabled);
            if let Some(at) = last_synced_at {
                values = values.set("last_synced_at", at);
            }
            return db::table("dynamic_groups")
                .insert_get_id(values.set("updated_at", now).set("created_at", now), "id")
                .await;
        };

        // `originalIsEquivalent()`: the cast params compared decoded, in order
        let mut dirty = Values::new();
        let mut changed = false;
        if old_user_id != user_id {
            dirty = dirty.set("user_id", user_id);
            changed = true;
        }
        if old_params.map(|params| php_json::json_encode(&php_json::decoded_as_array(params))) != Some(encoded.clone())
        {
            dirty = dirty.set("tmdb_params", db::raw!("{encoded}::json"));
            changed = true;
        }
        if old_sort_order != sort_order {
            dirty = dirty.set("sort_order", sort_order);
            changed = true;
        }
        if old_enabled != self.enabled {
            dirty = dirty.set("enabled", self.enabled);
            changed = true;
        }
        if let Some(at) = last_synced_at
            && old_synced != Some(at)
        {
            dirty = dirty.set("last_synced_at", at);
            changed = true;
        }
        if changed {
            update(id, dirty).await?;
        }
        Ok(id)
    }

    /// `syncMembership()`: the members replaced by the playlist's items with the TMDB ids,
    /// ranked by each id's first position, and (for a pipeline run) their snapshot appended.
    async fn sync_membership(&self, group_id: i64, tmdb_ids: &[String]) -> laravel::Result<()> {
        let item_type = if self.kind == "vod" {
            "App\\Models\\Channel"
        } else {
            "App\\Models\\Series"
        };
        let mut rank: HashMap<&str, i64> = HashMap::new();
        for (position, tmdb_id) in tmdb_ids.iter().enumerate() {
            rank.entry(tmdb_id.as_str()).or_insert(position as i64);
        }

        // `itemsMatchingTmdbIds()`, unordered as PHP plucks them
        let items = if self.kind == "vod" {
            db::table("channels")
                .select(["id", "tmdb_id"])
                .filter(col("playlist_id").eq(self.playlist.id))
                .filter(col("is_vod").eq(true))
                .filter(col("tmdb_id").is_in(tmdb_ids.to_vec()))
                .get::<(i64, Option<String>)>()
                .await?
        } else {
            db::table("series")
                .select(["id", "tmdb_id"])
                .filter(col("playlist_id").eq(self.playlist.id))
                .filter(col("tmdb_id").is_in(tmdb_ids.to_vec()))
                .get::<(i64, Option<String>)>()
                .await?
        };
        let item_ids: Vec<i64> = items.iter().map(|(id, _)| *id).collect();

        let keep = if item_ids.is_empty() { vec![0] } else { item_ids.clone() };
        db::table("dynamic_group_items")
            .filter(col("dynamic_group_id").eq(group_id))
            .filter(col("item_type").eq(item_type))
            .filter(!col("item_id").is_in(keep))
            .delete()
            .await?;

        if item_ids.is_empty() {
            // Snapshotted still, so the run shows everything removed
            if let Some(run_id) = self.run_id {
                snapshot(group_id, item_type, &[], run_id).await?;
            }
            return Ok(());
        }

        for chunk in items.chunks(CHUNK_SIZE) {
            let rows: Vec<Values> = chunk
                .iter()
                .map(|(id, tmdb_id)| {
                    Values::new()
                        .set("dynamic_group_id", group_id)
                        .set("item_type", item_type)
                        .set("item_id", *id)
                        .set(
                            "position",
                            tmdb_id
                                .as_deref()
                                .and_then(|tmdb_id| rank.get(tmdb_id))
                                .copied()
                                .unwrap_or(0),
                        )
                })
                .collect();
            db::table("dynamic_group_items")
                .upsert(rows, ["dynamic_group_id", "item_type", "item_id"], ["position"])
                .await?;
        }

        if let Some(run_id) = self.run_id {
            snapshot(group_id, item_type, &item_ids, run_id).await?;
        }
        Ok(())
    }
}

/// `writeSnapshot()`: the run's membership appended (a marker row when it's empty).
async fn snapshot(group_id: i64, item_type: &str, item_ids: &[i64], run_id: i64) -> laravel::Result<()> {
    let now = now().await?;
    let markers = [EMPTY_RUN_MARKER_ITEM_ID];
    let ids = if item_ids.is_empty() { &markers[..] } else { item_ids };
    for chunk in ids.chunks(CHUNK_SIZE) {
        let rows: Vec<Values> = chunk
            .iter()
            .map(|id| {
                Values::new()
                    .set("dynamic_group_id", group_id)
                    .set("sync_run_id", run_id)
                    .set("item_type", item_type)
                    .set("item_id", *id)
                    .set("captured_at", now)
            })
            .collect();
        db::table("dynamic_group_item_snapshots").insert(rows).await?;
    }
    Ok(())
}

/// A group's changed attributes saved, with its `updated_at`.
async fn update(id: i64, values: Values) -> laravel::Result<()> {
    db::table("dynamic_groups")
        .filter(col("id").eq(id))
        .update(values.set("updated_at", now().await?))
        .await?;
    Ok(())
}

/// Now as the editor writes `timestamp(0)` columns.
async fn now() -> laravel::Result<Timestamp> {
    Ok(app_time::to_second(app_time::now(
        &GeneralSettings::load().await?.timezone(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn identifies_rules_as_php_casts_them() {
        assert_eq!(
            identity(&rule(json!({"type": "vod", "source": "trending", "name": "  Hot  "}))),
            ("vod".into(), "trending".into(), "Hot".into())
        );
        assert_eq!(
            identity(&rule(json!({"name": null}))),
            (String::new(), String::new(), String::new())
        );
    }

    #[test]
    fn casts_params_to_a_php_array() {
        assert_eq!(params(&rule(json!({}))), json!([]));
        assert_eq!(params(&rule(json!({"tmdb_params": {}}))), json!([]));
        assert_eq!(params(&rule(json!({"tmdb_params": "x"}))), json!(["x"]));
        assert_eq!(
            params(&rule(json!({"tmdb_params": {"region": "US", "pages": 2}}))),
            json!({"region": "US", "pages": 2})
        );
    }
}
