//! The sync pipeline's Custom Playlist Sync phase: `SyncPipelineService::
//! dispatchCustomPlaylistSync()` builds the source playlist's enabled rules, and
//! `syncNextCustomPlaylistRule()` runs them one at a time, each resolving its tags
//! (`AutoSyncGroupsToCustomPlaylist::rustOptions()`) and reading the source playlist's config
//! after the previous rule pruned it. `group_sync` syncs each rule; `completed()` is the rest of
//! the PHP job's `handle()` (`completeFromRust()`), then the next rule.

use laravel::db::{self, Values, col};
use laravel::model::update;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::custom_playlist::group_sync::{self, CUSTOM_PLAYLIST_MORPH, GroupTag};
use crate::custom_playlist::processing;
use crate::jobs::{CompleteSyncPhase, RunCustomPlaylistProcessing, SyncCustomPlaylist};
use crate::models::{Category, Group, Playlist, SyncRun, SyncRunPhase};
use crate::notifications::Notification;
use crate::playlist::sync_pipeline;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php_json, strings};
use laravel::lang;

/// `AutoSyncGroupsToCustomPlaylist`'s constructor arguments (its `arguments()`), carried in
/// the job context between rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub user_id: i64,
    pub playlist_id: i64,
    pub group_ids: Vec<i64>,
    pub custom_playlist_id: i64,
    /// The form data: `mode`, `category`, `new_category`.
    pub data: Value,
    #[serde(rename = "type")]
    pub kind: String,
    pub sync_mode: String,
    #[serde(default)]
    pub channel_ids: Vec<i64>,
    #[serde(default)]
    pub channel_name_patterns: Vec<String>,
}

/// `dispatchCustomPlaylistSync()`, then the first rule (or the phase completed when none has
/// work).
pub async fn start(playlist: &Playlist, run: &SyncRun) -> laravel::Result<()> {
    let rules = rules(playlist, run).await?;
    sync_next(run.id, rules).await
}

/// The playlist's enabled rules with a target and groups to sync, each as its job; a "New
/// Groups Only" rule without groups created this run is skipped.
async fn rules(playlist: &Playlist, run: &SyncRun) -> laravel::Result<Vec<Rule>> {
    let mut rules = Vec::new();
    for rule in auto_sync_config(playlist.id).await? {
        let field = |name: &str| rule.get(name).filter(|value| !value.is_null());
        if !field("enabled").is_some_and(php_json::truthy) {
            continue;
        }
        let custom_playlist_id = field("custom_playlist_id").map_or(0, php_json::int);
        if custom_playlist_id == 0 {
            continue;
        }
        let group_filter = field("group_filter").map_or("selected".to_string(), php_json::to_string);
        let new_only = group_filter == "new_only";
        // `! empty($rule['groups'] ?? [])`
        if !new_only && !field("groups").is_some_and(php_json::truthy) {
            continue;
        }
        let kind = rule.get("type").map(php_json::to_string).unwrap_or_default();
        let is_series = kind == "series_categories";

        let group_ids = if new_only {
            let group_type = if kind == "vod_groups" { "vod" } else { "live" };
            let mut query = Group::query().filter(
                Group::playlist_id.eq(playlist.id)
                    & Group::kind.eq(group_type)
                    & Group::new.eq(true)
                    & Group::deleted_at.is_null(),
            );
            // Restored groups are flagged new for the sync log, but only groups created this
            // run count here
            if let Some(started_at) = run.started_at {
                query = query.filter(Group::created_at.ge(started_at));
            }
            let ids = query.pluck(Group::id).await?;
            if ids.is_empty() {
                continue;
            }
            ids
        } else {
            field("groups")
                .map(array_of)
                .unwrap_or_default()
                .iter()
                .map(php_json::int)
                .collect()
        };

        let filters_channels = !new_only && !is_series;
        rules.push(Rule {
            user_id: playlist.user_id.unwrap_or_default(),
            playlist_id: playlist.id,
            group_ids,
            custom_playlist_id,
            data: json!({
                "mode": field("mode").cloned().unwrap_or_else(|| json!("original")),
                "category": field("category").cloned(),
                "new_category": field("new_category").cloned(),
            }),
            kind: if is_series { "series" } else { "channel" }.to_string(),
            sync_mode: field("sync_mode").map_or("full_sync".to_string(), php_json::to_string),
            channel_ids: if filters_channels {
                field("channels")
                    .map(array_of)
                    .unwrap_or_default()
                    .iter()
                    .map(php_json::int)
                    .collect()
            } else {
                Vec::new()
            },
            channel_name_patterns: if filters_channels {
                field("channel_name_patterns")
                    .map(array_of)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|pattern| pattern.as_str().map(str::to_string))
                    .collect()
            } else {
                Vec::new()
            },
        });
    }
    Ok(rules)
}

/// `(array) $value`: a list's items, an object's values, or the scalar alone.
fn array_of(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        Value::Object(fields) => fields.values().cloned().collect(),
        Value::Null => Vec::new(),
        scalar => vec![scalar.clone()],
    }
}

/// The source playlist's `auto_sync_to_custom_config` rules (objects only).
async fn auto_sync_config(playlist_id: i64) -> laravel::Result<Vec<serde_json::Map<String, Value>>> {
    let config = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<Option<Value>>("auto_sync_to_custom_config")
        .await?
        .flatten();
    Ok(array_of(&config.unwrap_or(Value::Null))
        .into_iter()
        .filter_map(|rule| match rule {
            Value::Object(rule) => Some(rule),
            _ => None,
        })
        .collect())
}

/// `syncNextCustomPlaylistRule()`: the next rule handed to the worker's group sync, or the
/// phase completed after the last.
pub async fn sync_next(run_id: i64, mut rules: Vec<Rule>) -> laravel::Result<()> {
    if rules.is_empty() {
        CompleteSyncPhase {
            sync_run_id: run_id,
            phase: SyncRunPhase::CustomPlaylistSync,
        }
        .dispatch()
        .await?;
        return Ok(());
    }
    let rule = rules.remove(0);
    let options = match options(&rule).await? {
        Ok(options) => options,
        // As the chain's catch() does when the job fails
        Err(message) => {
            return sync_pipeline::fail_running(run_id, &format!("Chain job failed: {message}")).await;
        }
    };
    SyncCustomPlaylist {
        playlist_id: rule.playlist_id,
        options,
        context: json!({"sync_run_id": run_id, "rule": rule, "pending": rules}),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// The rule's custom playlist, as `findOrFail()` reads it.
struct Target {
    uuid: String,
    name: String,
    processing_config: Option<Value>,
}

/// `findOrFail()`'s exception message.
fn not_found(model: &str, id: i64) -> String {
    format!("No query results for model [App\\Models\\{model}] {id}")
}

async fn target(rule: &Rule) -> laravel::Result<Result<Target, String>> {
    let row = db::table("custom_playlists")
        .select(["uuid", "name", "processing_config"])
        .filter(col("id").eq(rule.custom_playlist_id))
        .first::<(String, String, Option<Value>)>()
        .await?;
    let Some((uuid, name, processing_config)) = row else {
        return Ok(Err(not_found("CustomPlaylist", rule.custom_playlist_id)));
    };
    if !db::table("users").filter(col("id").eq(rule.user_id)).exists().await? {
        return Ok(Err(not_found("User", rule.user_id)));
    }
    Ok(Ok(Target {
        uuid,
        name,
        processing_config,
    }))
}

/// `rustOptions()`: the rule's group sync, with its tags found or created and attached to the
/// custom playlist first. `Err` is the exception PHP throws for a missing playlist or user.
pub async fn options(rule: &Rule) -> laravel::Result<Result<group_sync::Options, String>> {
    let target = match target(rule).await? {
        Ok(target) => target,
        Err(message) => return Ok(Err(message)),
    };
    let is_series = rule.kind == "series";
    let tag_type = if is_series {
        format!("{}-category", target.uuid)
    } else {
        target.uuid.clone()
    };

    let data = |name: &str| rule.data.get(name).filter(|value| !value.is_null());
    let shared_tag = shared_tag_for_mode(rule.custom_playlist_id, &rule.data, &tag_type).await?;
    let mode = data("mode").map_or("original".to_string(), php_json::to_string);

    let playlist_tag_ids = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_id").eq(rule.custom_playlist_id))
        .filter(col("taggables.taggable_type").eq(CUSTOM_PLAYLIST_MORPH))
        .filter(col("tags.type").eq(tag_type.as_str()))
        .pluck::<i64>("tags.id")
        .await?;

    let mut groups = Vec::new();
    for &group_id in &rule.group_ids {
        let names = if is_series {
            Category::query()
                .filter(Category::id.eq(group_id))
                .first()
                .await?
                .map(|category| (category.id, category.name, category.name_internal))
        } else {
            Group::query()
                .filter(Group::id.eq(group_id) & Group::deleted_at.is_null())
                .first()
                .await?
                .map(|group| (group.id, group.name, group.name_internal))
        };
        let Some((id, name, name_internal)) = names else {
            continue;
        };

        let mut tag_id = shared_tag;
        if mode == "original" {
            let Some(original_name) = name.or(name_internal).filter(|name| !strings::trim(name).is_empty()) else {
                continue;
            };
            let tag = find_or_create_tag(&original_name, &tag_type).await?;
            attach_tag(rule.custom_playlist_id, tag).await?;
            tag_id = Some(tag);
        }
        groups.push(GroupTag { id, tag_id });
    }

    let full_sync = rule.sync_mode == "full_sync";
    let (owns_all_tracked_rows, sibling_group_ids) = if full_sync {
        sibling_rule_scope(rule, is_series).await?
    } else {
        (false, Vec::new())
    };
    Ok(Ok(group_sync::Options {
        custom_playlist_id: rule.custom_playlist_id,
        playlist_id: rule.playlist_id,
        is_series,
        tag_type,
        groups,
        group_ids: rule.group_ids.clone(),
        playlist_tag_ids,
        channel_ids: if is_series {
            Vec::new()
        } else {
            rule.channel_ids.clone()
        },
        channel_name_patterns: if is_series {
            Vec::new()
        } else {
            rule.channel_name_patterns
                .iter()
                .filter(|pattern| !pattern.is_empty())
                .map(|pattern| compile_pattern(pattern))
                .collect()
        },
        sync_mode: rule.sync_mode.clone(),
        active_group_ids: if full_sync {
            active_group_ids(&rule.group_ids, is_series).await?
        } else {
            Vec::new()
        },
        owns_all_tracked_rows,
        sibling_group_ids,
    }))
}

/// `ValidRegexPattern::compile()`: a delimiter-less pattern wrapped as the import pipeline
/// wraps it.
fn compile_pattern(pattern: &str) -> String {
    format!("/{}/u", pattern.replace('/', "\\/"))
}

/// `PlaylistService::resolveSharedTagForMode()`: the shared tag a "select" or "create" rule
/// gives every group, found or created and attached; none for "original" (or no tag name).
async fn shared_tag_for_mode(custom_playlist_id: i64, data: &Value, tag_type: &str) -> laravel::Result<Option<i64>> {
    let field = |name: &str| data.get(name).filter(|value| !value.is_null());
    let mode = field("mode").map_or("select".to_string(), php_json::to_string);
    let tag_name = match mode.as_str() {
        "select" => field("category"),
        "create" => field("new_category"),
        _ => None,
    }
    .map(php_json::to_string);
    let Some(tag_name) = tag_name.filter(|name| mode != "original" && !strings::trim(name).is_empty()) else {
        return Ok(None);
    };
    let tag = find_or_create_tag(&tag_name, tag_type).await?;
    attach_tag(custom_playlist_id, tag).await?;
    Ok(Some(tag))
}

/// Spatie's `Tag::findOrCreate($name, $type)`: the tag of the type whose name or slug (in the
/// app locale) is the name, else a new one, its slug `Str::slug()` of the name and its order
/// after every other tag's (`SortableTrait`).
pub async fn find_or_create_tag(name: &str, tag_type: &str) -> laravel::Result<i64> {
    let locale = laravel::config().app.locale.clone();
    let name_path = format!("name->{locale}");
    let slug_path = format!("slug->{locale}");
    let existing = db::table("tags")
        .filter(col("type").eq(tag_type))
        .filter(col(name_path.as_str()).eq(name) | col(slug_path.as_str()).eq(name))
        .value::<i64>("id")
        .await?;
    if let Some(id) = existing {
        return Ok(id);
    }
    create_tag(name, tag_type).await
}

/// `Tag::create(['name' => [$locale => $name], 'type' => $type])`: a new tag, its slug
/// `Str::slug()` of the name and its order after every other tag's (`SortableTrait`).
pub async fn create_tag(name: &str, tag_type: &str) -> laravel::Result<i64> {
    let locale = laravel::config().app.locale.clone();
    let highest: Option<i64> = db::table("tags").max("order_column").await?;
    let now = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    // `name` and `slug` are plain `json` columns, which keep the text as written, so they're
    // bound as the editor's text and cast. `create(['name' => [...]])` stores the name through
    // Eloquent's `array` cast (Tag's own `setAttribute()` skips HasTranslations' for arrays):
    // plain `json_encode()`, non-ASCII and `/` escaped. The slug comes from HasSlug's
    // `setTranslation()`: `JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES`.
    let encoded_name = php_json::json_encode_ascii(&json!({ &locale: name }));
    let encoded_slug = php_json::json_encode_unescaped(&json!({ &locale: strings::slug(name) }));
    db::table("tags")
        .insert_get_id(
            Values::new()
                .set("name", db::raw!("{encoded_name}::json"))
                .set("type", tag_type)
                .set("slug", db::raw!("{encoded_slug}::json"))
                .set("order_column", highest.unwrap_or(0) + 1)
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await
}

/// A tag renamed in the app locale (HasTranslations' `setTranslation()`, keeping its other
/// locales), its slug following (HasSlug's `saving`), then `Tag::updated`: the new name carried
/// into the bouquets and alias filters that list it (`TagRenamePropagationService`).
pub async fn rename_tag(tag_id: i64, name: &str) -> laravel::Result<()> {
    let locale = laravel::config().app.locale.clone();
    let Some((names, slugs, tag_type)) = db::table("tags")
        .select(["name", "slug", "type"])
        .filter(col("id").eq(tag_id))
        .first::<(Value, Value, Option<String>)>()
        .await?
    else {
        return Ok(());
    };
    // The service compares the English names
    let english = |names: &serde_json::Map<String, Value>| names.get("en").and_then(Value::as_str).map(str::to_owned);
    let old_name = names.as_object().and_then(english);
    let mut names = names.as_object().cloned().unwrap_or_default();
    let mut slugs = slugs.as_object().cloned().unwrap_or_default();
    names.insert(locale.clone(), json!(name));
    slugs.insert(locale, json!(strings::slug(name)));
    let new_name = english(&names);
    let encoded_name = php_json::json_encode_ascii(&Value::Object(names));
    let encoded_slug = php_json::json_encode_unescaped(&Value::Object(slugs));
    let now = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    db::table("tags")
        .filter(col("id").eq(tag_id))
        .update(
            Values::new()
                .set("name", db::raw!("{encoded_name}::json"))
                .set("slug", db::raw!("{encoded_slug}::json"))
                .set("updated_at", now),
        )
        .await?;
    if let (Some(tag_type), Some(old_name), Some(new_name)) =
        (tag_type.filter(|kind| !kind.is_empty()), old_name, new_name)
    {
        crate::custom_playlist::tag_rename::propagate(&tag_type, &old_name, &new_name, now).await?;
    }
    Ok(())
}

/// `$customPlaylist->attachTag($tag)` (`syncWithoutDetaching()`): linked unless it already is.
pub async fn attach_tag(custom_playlist_id: i64, tag_id: i64) -> laravel::Result<()> {
    attach_tag_to(CUSTOM_PLAYLIST_MORPH, custom_playlist_id, tag_id).await
}

/// `$model->attachTag($tag)` (`syncWithoutDetaching()`) for any taggable model (`morph` is its
/// class): linked unless it already is.
pub async fn attach_tag_to(morph: &str, taggable_id: i64, tag_id: i64) -> laravel::Result<()> {
    let linked = db::table("taggables")
        .filter(col("taggable_id").eq(taggable_id))
        .filter(col("taggable_type").eq(morph))
        .filter(col("tag_id").eq(tag_id))
        .exists()
        .await?;
    if !linked {
        db::table("taggables")
            .insert(
                Values::new()
                    .set("tag_id", tag_id)
                    .set("taggable_id", taggable_id)
                    .set("taggable_type", morph),
            )
            .await?;
    }
    Ok(())
}

/// `activeGroupIds()`: the selected groups that still exist (not soft-deleted), unordered as
/// PHP plucks them.
async fn active_group_ids(group_ids: &[i64], is_series: bool) -> laravel::Result<Vec<i64>> {
    if is_series {
        Category::query()
            .filter(Category::id.is_in(group_ids.to_vec()))
            .pluck(Category::id)
            .await
    } else {
        Group::query()
            .filter(Group::id.is_in(group_ids.to_vec()) & Group::deleted_at.is_null())
            .pluck(Group::id)
            .await
    }
}

/// `siblingRuleScope()`: whether this rule is the only one on its source playlist targeting
/// the custom playlist with its item type (then every tracked row is its own), else the
/// group ids of the rules it shares the rows with. A rule is recognized by its stored group
/// selection, so a "New Groups Only" rule never matches one.
async fn sibling_rule_scope(rule: &Rule, is_series: bool) -> laravel::Result<(bool, Vec<i64>)> {
    let mut own_group_ids = rule.group_ids.clone();
    own_group_ids.sort_unstable();

    let mut found_self = false;
    let mut has_siblings = false;
    let mut sibling_group_ids: Vec<i64> = Vec::new();
    for config in auto_sync_config(rule.playlist_id).await? {
        let field = |name: &str| config.get(name).filter(|value| !value.is_null());
        let config_is_series = field("type").map(php_json::to_string).as_deref() == Some("series_categories");
        if field("custom_playlist_id").map_or(0, php_json::int) != rule.custom_playlist_id
            || config_is_series != is_series
        {
            continue;
        }
        let mut group_ids: Vec<i64> = field("groups")
            .map(array_of)
            .unwrap_or_default()
            .iter()
            .map(php_json::int)
            .collect();
        group_ids.sort_unstable();

        let new_only = field("group_filter").map(php_json::to_string).as_deref() == Some("new_only");
        if !found_self && !new_only && group_ids == own_group_ids {
            found_self = true;
            continue;
        }
        has_siblings = true;
        for id in group_ids {
            if !sibling_group_ids.contains(&id) {
                sibling_group_ids.push(id);
            }
        }
    }
    Ok((found_self && !has_siblings, sibling_group_ids))
}

/// The group sync finished: the rule finished (`finish()`), then the next rule.
pub async fn completed(rule: &Rule, active_group_ids: &[i64], run_id: i64, pending: Vec<Rule>) -> laravel::Result<()> {
    if let Err(message) = finish(rule, active_group_ids).await? {
        return sync_pipeline::fail_running(run_id, &format!("Chain job failed: {message}")).await;
    }
    sync_next(run_id, pending).await
}

/// `completeFromRust()`: the config prune and the notification, then the custom playlist's
/// processing rules as `SyncCompleted` queues them. `Err` is the exception PHP throws for a
/// missing playlist or user.
pub async fn finish(rule: &Rule, active_group_ids: &[i64]) -> laravel::Result<Result<(), String>> {
    let target = match target(rule).await? {
        Ok(target) => target,
        Err(message) => return Ok(Err(message)),
    };
    let is_series = rule.kind == "series";
    if rule.sync_mode == "full_sync" && !is_series {
        prune_inactive_groups(rule, active_group_ids).await?;
    }

    Notification::success()
        .title(lang::get!("Auto-sync to custom playlist completed"))
        .body(lang::get!(
            "Groups have been synced to the custom playlist for \":playlist\".",
            playlist = target.name
        ))
        .send_to(rule.user_id)
        .await?;

    // `SyncCompleted` for the custom playlist: `SyncListener` queues its processing rules
    queue_processing(rule.custom_playlist_id, target.uuid, target.processing_config).await?;

    Ok(Ok(()))
}

/// `SyncListener::dispatchCustomPlaylistProcessing()`: the custom playlist's processing rules
/// (`enabledProcessingRules()`), queued when it has any enabled.
pub async fn queue_processing(
    custom_playlist_id: i64,
    uuid: String,
    processing_config: Option<Value>,
) -> laravel::Result<()> {
    let processing_rules: Vec<Value> = array_of(&processing_config.unwrap_or(Value::Null))
        .into_iter()
        .filter(|rule| rule.get("enabled").is_some_and(php_json::truthy))
        .collect();
    if !processing_rules.is_empty() {
        RunCustomPlaylistProcessing {
            options: processing::Options {
                custom_playlist_id,
                uuid,
                rules: processing_rules,
            },
            context: json!({"custom_playlist_id": custom_playlist_id}),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `SyncListener::dispatchAutoSyncToCustomPlaylistJobs()`: after a sync outside the pipeline,
/// each enabled rule with a target and groups is synced on its own (`AutoSyncGroupsToCustomPlaylist`,
/// which takes the rule's groups as saved, whatever its group filter). A rule whose custom
/// playlist or owner is gone is logged, as the PHP job's exception was.
pub async fn sync_after_import(playlist_id: i64, user_id: i64) -> laravel::Result<()> {
    for rule in auto_sync_config(playlist_id).await? {
        let field = |name: &str| rule.get(name).filter(|value| !value.is_null());
        if !field("enabled").is_some_and(php_json::truthy) {
            continue;
        }
        let custom_playlist_id = field("custom_playlist_id").map_or(0, php_json::int);
        let ints = |name: &str| -> Vec<i64> {
            field(name)
                .map(array_of)
                .unwrap_or_default()
                .iter()
                .map(php_json::int)
                .collect()
        };
        let group_ids = ints("groups");
        if custom_playlist_id == 0 || group_ids.is_empty() {
            continue;
        }
        let is_series = rule.get("type").and_then(Value::as_str) == Some("series_categories");
        let rule = Rule {
            user_id,
            playlist_id,
            group_ids,
            custom_playlist_id,
            data: json!({
                "mode": field("mode").cloned().unwrap_or_else(|| json!("original")),
                "category": field("category").cloned(),
                "new_category": field("new_category").cloned(),
            }),
            kind: if is_series { "series" } else { "channel" }.to_string(),
            sync_mode: field("sync_mode").map_or("full_sync".to_string(), php_json::to_string),
            channel_ids: if is_series { Vec::new() } else { ints("channels") },
            channel_name_patterns: if is_series {
                Vec::new()
            } else {
                field("channel_name_patterns")
                    .map(array_of)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|pattern| pattern.as_str().map(str::to_string))
                    .collect()
            },
        };
        match options(&rule).await? {
            Ok(options) => {
                SyncCustomPlaylist {
                    playlist_id,
                    options,
                    context: json!({"sync_run_id": null, "rule": rule, "pending": []}),
                }
                .dispatch()
                .await?;
            }
            Err(message) => {
                tracing::error!(
                    playlist_id,
                    custom_playlist_id,
                    message,
                    "AutoSyncGroupsToCustomPlaylist failed"
                )
            }
        }
    }
    Ok(())
}

/// `pruneInactiveGroups()`: the selected groups since deleted are dropped from the source
/// playlist's rules of their type (`Playlist::pruneAutoSyncGroupIds()`).
async fn prune_inactive_groups(rule: &Rule, active_group_ids: &[i64]) -> laravel::Result<()> {
    let inactive: Vec<i64> = rule
        .group_ids
        .iter()
        .copied()
        .filter(|id| !active_group_ids.contains(id))
        .collect();
    if inactive.is_empty() {
        return Ok(());
    }
    let groups = db::table("groups")
        .select(["id", "type"])
        .filter(col("id").is_in(inactive))
        .get::<(i64, Option<String>)>()
        .await?;
    // `->groupBy('type')`: in the order each type first appears
    let mut by_type: Vec<(String, Vec<i64>)> = Vec::new();
    for (id, group_type) in groups {
        let group_type = group_type.unwrap_or_default();
        match by_type.iter_mut().find(|(kind, _)| *kind == group_type) {
            Some((_, ids)) => ids.push(id),
            None => by_type.push((group_type, vec![id])),
        }
    }

    let Some(mut config) = db::table("playlists")
        .filter(col("id").eq(rule.playlist_id))
        .value::<Option<Value>>("auto_sync_to_custom_config")
        .await?
    else {
        return Ok(());
    };
    let mut changed = false;
    for (group_type, ids) in by_type {
        let rule_type = if group_type == "vod" {
            "vod_groups"
        } else {
            "live_groups"
        };
        changed |= prune_group_ids(config.as_mut(), &ids, rule_type);
    }
    if changed {
        let now = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
        update!(Playlist::query().filter(Playlist::id.eq(rule.playlist_id)) {
            auto_sync_to_custom_config: config,
            updated_at: Some(now),
        })
        .await?;
    }
    Ok(())
}

/// `Playlist::pruneAutoSyncGroupIds()` on the decoded config: each rule of the type loses the
/// ids (compared as ints). Whether any rule changed.
fn prune_group_ids(config: Option<&mut Value>, ids: &[i64], rule_type: &str) -> bool {
    let rules: Vec<&mut Value> = match config {
        Some(Value::Array(rules)) => rules.iter_mut().collect(),
        Some(Value::Object(rules)) => rules.values_mut().collect(),
        _ => return false,
    };
    if ids.is_empty() {
        return false;
    }
    let mut changed = false;
    for rule in rules {
        if rule.get("type").map(php_json::to_string).unwrap_or_default() != rule_type {
            continue;
        }
        let before = rule.get("groups").map(array_of).unwrap_or_default();
        let after: Vec<Value> = before
            .iter()
            .filter(|id| !ids.contains(&php_json::int(id)))
            .cloned()
            .collect();
        if after.len() != before.len() {
            rule["groups"] = Value::Array(after);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_patterns_like_valid_regex_pattern() {
        assert_eq!(compile_pattern("^US: (News|Sports)"), "/^US: (News|Sports)/u");
        assert_eq!(compile_pattern("a/b"), "/a\\/b/u");
    }

    #[test]
    fn prunes_only_rules_of_the_type() {
        let mut config = json!([
            {"type": "live_groups", "groups": [1, "2", 3]},
            {"type": "vod_groups", "groups": [2]},
        ]);
        assert!(prune_group_ids(Some(&mut config), &[2], "live_groups"));
        assert_eq!(config[0]["groups"], json!([1, 3]));
        assert_eq!(config[1]["groups"], json!([2]));
        assert!(!prune_group_ids(Some(&mut config), &[9], "live_groups"));
    }

    #[test]
    fn rule_arguments_round_trip_as_php_names_them() {
        let rule: Rule = serde_json::from_value(json!({
            "userId": 1, "playlistId": 2, "groupIds": [3], "customPlaylistId": 4,
            "data": {"mode": "original", "category": null, "new_category": null},
            "type": "channel", "syncMode": "full_sync", "channelIds": [], "channelNamePatterns": [],
        }))
        .unwrap();
        assert_eq!(rule.kind, "channel");
        assert_eq!(serde_json::to_value(&rule).unwrap()["customPlaylistId"], json!(4));
    }
}
