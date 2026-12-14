//! `GenreGroupReclassifyService`: re-routes each enabled VOD channel (series) of a playlist into
//! the group (category) named for its own primary TMDB genre, or "Uncategorized" when its genre
//! doesn't resolve to one of TMDB's canonical names. Original groups are never deleted.
//!
//! Left where they are: disabled items, DVR content, items whose current group is merged (the
//! merged parent or a child) or selected by an enabled `auto_sync_to_custom_config` rule.
//! With no TMDB key, or an empty genre list (a failed lookup), nothing moves.

use std::collections::HashMap;

use laravel::db;
use laravel::model::{create, update};
use laravel::stream::TryStreamExt;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::Value;

use crate::media::tmdb::client::{Client, Config};
use crate::media::tmdb::matching::php_trim;
use crate::models::{Category, Channel, Group, Playlist, Series};
use crate::support::{app_time, json};

/// What a pass did (`['moved' => ..., 'protected' => ..., 'no_op' => ...]`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub moved: u64,
    pub protected: u64,
    pub no_op: bool,
}

impl Outcome {
    fn no_op() -> Self {
        Self {
            no_op: true,
            ..Self::default()
        }
    }
}

/// `FetchTmdbIds::reclassifyGroupsForPlaylistIds()`: the opted-in playlists' VOD groups and
/// series categories; a playlist that fails is logged and the rest go on.
pub async fn for_playlist_ids(
    vod_playlist_ids: &[i64],
    series_playlist_ids: &[i64],
    tmdb: Option<&Config>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let client = tmdb.map(|config| Client::new(config.clone()));
    if !vod_playlist_ids.is_empty() {
        let playlists = Playlist::query()
            .filter(
                Playlist::id.is_in(vod_playlist_ids.iter().copied())
                    & Playlist::reclassify_vod_groups_to_tmdb_genres.eq(true),
            )
            .get()
            .await?;
        for playlist in playlists {
            if let Err(error) = vod_groups(&playlist, client.as_ref(), timezone).await {
                tracing::error!(playlist_id = playlist.id, %error, "FetchTmdbIds: VOD genre reclassify failed, continuing");
            }
        }
    }
    if !series_playlist_ids.is_empty() {
        let playlists = Playlist::query()
            .filter(
                Playlist::id.is_in(series_playlist_ids.iter().copied())
                    & Playlist::reclassify_series_categories_to_tmdb_genres.eq(true),
            )
            .get()
            .await?;
        for playlist in playlists {
            if let Err(error) = categories(&playlist, client.as_ref(), timezone).await {
                tracing::error!(playlist_id = playlist.id, %error, "FetchTmdbIds: Series genre reclassify failed, continuing");
            }
        }
    }
    Ok(())
}

/// `reclassifyVodGroups()`.
pub async fn vod_groups(playlist: &Playlist, client: Option<&Client>, timezone: &TimeZone) -> laravel::Result<Outcome> {
    let Some(client) = client else {
        return Ok(Outcome::no_op());
    };
    let Some(genres) = Genres::new(client.genres("movie").await) else {
        return Ok(Outcome::no_op());
    };
    let protected_ids = protected_ids(playlist.auto_sync_to_custom_config.as_ref(), "vod_groups");

    // The playlist's VOD groups, loaded once (in the table's order, as PHP's unordered get())
    let mut groups = Lookup::new(
        Group::query()
            .filter(Group::playlist_id.eq(playlist.id) & Group::kind.eq("vod") & Group::deleted_at.is_null())
            .get()
            .await?
            .into_iter()
            .map(Target::from_group)
            .collect(),
    );

    let mut outcome = Outcome::default();
    let mut pages = Channel::query()
        .filter(
            Channel::playlist_id.eq(playlist.id)
                & Channel::is_vod.eq(true)
                & Channel::enabled.eq(true)
                & Channel::group_id.is_not_null()
                & Channel::dvr_recording_id.is_null(),
        )
        .chunk_by_id(100);
    while let Some(channels) = pages.try_next().await? {
        for channel in channels {
            let current = channel.group_id.and_then(|id| groups.get(id)).cloned();
            if let Some(current) = &current
                && (protected_ids.contains(&current.id) || current.is_merged())
            {
                outcome.protected += 1;
                continue;
            }

            let genre = channel.info.as_ref().and_then(|info| info.get("genre"));
            let target_name = genres.target(genre);
            if current.as_ref().is_some_and(|current| current.is_named(&target_name)) {
                continue;
            }

            let target_id = match groups.find(&target_name) {
                Some(id) => id,
                None => match fallback_group(playlist.id, &target_name).await? {
                    Some(group) => groups.put(Target::from_group(group)),
                    None => {
                        let now = now(timezone);
                        let group = create!(Group {
                            playlist_id: Some(playlist.id),
                            name: Some(target_name.clone()),
                            name_internal: Some(target_name.clone()),
                            user_id: playlist.user_id,
                            kind: Some("vod".to_string()),
                            // Not a provider category: without this the next sync removes it
                            custom: true,
                            // New genre groups default to enabled; existing ones keep theirs
                            enabled: Some(true),
                            created_at: Some(now),
                            updated_at: Some(now),
                        })
                        .await?;
                        groups.put(Target::from_group(group))
                    }
                },
            };

            // `Channel::whereKey()->update()`: only `group` and `group_id`, never `group_internal`
            update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                group_id: Some(target_id),
                group: Some(target_name.clone()),
                updated_at: Some(now(timezone)),
            })
            .await?;
            outcome.moved += 1;
        }
    }
    Ok(outcome)
}

/// `reclassifyCategories()`.
pub async fn categories(playlist: &Playlist, client: Option<&Client>, timezone: &TimeZone) -> laravel::Result<Outcome> {
    let Some(client) = client else {
        return Ok(Outcome::no_op());
    };
    let Some(genres) = Genres::new(client.genres("tv").await) else {
        return Ok(Outcome::no_op());
    };
    let protected_ids = protected_ids(playlist.auto_sync_to_custom_config.as_ref(), "series_categories");

    let mut categories = Lookup::new(
        Category::query()
            .filter(Category::playlist_id.eq(playlist.id))
            .get()
            .await?
            .into_iter()
            .map(Target::from_category)
            .collect(),
    );

    let mut outcome = Outcome::default();
    let mut pages = Series::query()
        .filter(
            Series::playlist_id.eq(playlist.id)
                & Series::enabled.eq(true)
                & Series::category_id.is_not_null()
                // DVR series live in the "DVR Recordings" category (`import_batch_no` is never null)
                & Series::import_batch_no.ne("dvr"),
        )
        .chunk_by_id(100);
    while let Some(series_items) = pages.try_next().await? {
        for series in series_items {
            let current = series.category_id.and_then(|id| categories.get(id)).cloned();
            if let Some(current) = &current
                && (protected_ids.contains(&current.id) || current.is_merged())
            {
                outcome.protected += 1;
                continue;
            }

            let genre = series.genre.clone().map(Value::String);
            let target_name = genres.target(genre.as_ref());
            if current.as_ref().is_some_and(|current| current.is_named(&target_name)) {
                continue;
            }

            let target_id = match categories.find(&target_name) {
                Some(id) => id,
                None => match fallback_category(playlist.id, &target_name).await? {
                    Some(category) => categories.put(Target::from_category(category)),
                    None => {
                        let now = now(timezone);
                        let category = create!(Category {
                            playlist_id: Some(playlist.id),
                            name: Some(target_name.clone()),
                            name_internal: Some(target_name.clone()),
                            user_id: playlist.user_id,
                            enabled: Some(true),
                            created_at: Some(now),
                            updated_at: Some(now),
                        })
                        .await?;
                        categories.put(Target::from_category(category))
                    }
                },
            };

            // `$series->update(['category_id' => ...])`: only the FK, never `genre`
            update!(Series::query().filter(Series::id.eq(series.id)) {
                category_id: Some(target_id),
                updated_at: Some(now(timezone)),
            })
            .await?;
            outcome.moved += 1;
        }
    }
    Ok(outcome)
}

/// TMDB's canonical genre names, lower-cased and trimmed, with their canonical casing.
struct Genres {
    names: HashMap<String, String>,
}

impl Genres {
    /// None for an empty list: a failed lookup, not "no genres exist", so nothing moves.
    fn new(genres: Vec<(i64, String)>) -> Option<Self> {
        if genres.is_empty() {
            return None;
        }
        // Later duplicates win, as the PHP lookup array's assignments do
        let names = genres
            .into_iter()
            .map(|(_, name)| (lower(php_trim(&name)), php_trim(&name).to_string()))
            .collect();
        Some(Self { names })
    }

    /// The item's target: its primary genre's canonical name, else "Uncategorized".
    fn target(&self, genre: Option<&Value>) -> String {
        primary_genre_lower(genre)
            .and_then(|primary| self.names.get(&primary).cloned())
            .unwrap_or_else(|| "Uncategorized".to_string())
    }
}

/// `primaryGenreLower()`: `explode(', ', $genre)[0]` or `$genre[0]`, lower-cased and trimmed;
/// none for an empty genre or "Uncategorized".
fn primary_genre_lower(genre: Option<&Value>) -> Option<String> {
    let primary = match genre? {
        Value::String(text) => text.split(", ").next().map(str::to_string),
        Value::Array(items) => items.first().filter(|item| !item.is_null()).map(json::to_string),
        // `$genre[0] ?? null` on an object reads its "0" key
        Value::Object(map) => map.get("0").filter(|item| !item.is_null()).map(json::to_string),
        _ => None,
    }?;
    if primary.is_empty() || primary == "Uncategorized" {
        return None;
    }
    Some(lower(php_trim(&primary)))
}

/// A group or category in the in-memory lookup.
#[derive(Debug, Clone)]
struct Target {
    id: i64,
    name: Option<String>,
    is_merged: bool,
    parent_id: Option<i64>,
}

impl Target {
    fn from_group(group: Group) -> Self {
        Self {
            id: group.id,
            name: group.name,
            is_merged: group.is_merged,
            parent_id: group.parent_id,
        }
    }

    fn from_category(category: Category) -> Self {
        Self {
            id: category.id,
            name: category.name,
            is_merged: category.is_merged,
            parent_id: category.parent_id,
        }
    }

    /// A merged parent or one of its children: never moved out of, never a move target.
    fn is_merged(&self) -> bool {
        self.is_merged || self.parent_id.is_some()
    }

    fn is_named(&self, name: &str) -> bool {
        lower(php_trim(self.name.as_deref().unwrap_or_default())) == lower(name)
    }
}

/// `$groupsById`: keyed by id in load order, new rows appended.
struct Lookup {
    targets: Vec<Target>,
    index: HashMap<i64, usize>,
}

impl Lookup {
    fn new(targets: Vec<Target>) -> Self {
        let index = targets.iter().enumerate().map(|(at, target)| (target.id, at)).collect();
        Self { targets, index }
    }

    fn get(&self, id: i64) -> Option<&Target> {
        self.index.get(&id).map(|&at| &self.targets[at])
    }

    /// `->put($id, $target)`: the target's id.
    fn put(&mut self, target: Target) -> i64 {
        let id = target.id;
        match self.index.get(&id) {
            Some(&at) => self.targets[at] = target,
            None => {
                self.index.insert(id, self.targets.len());
                self.targets.push(target);
            }
        }
        id
    }

    /// `findTargetGroup()` / `findTargetCategory()`'s in-memory pass.
    fn find(&self, name: &str) -> Option<i64> {
        self.targets
            .iter()
            .find(|target| !target.is_merged() && target.is_named(name))
            .map(|target| target.id)
    }
}

/// `findTargetGroup()`'s fallback query for a name the lookup didn't have.
async fn fallback_group(playlist_id: i64, name: &str) -> laravel::Result<Option<Group>> {
    Group::query()
        .filter(
            Group::playlist_id.eq(playlist_id)
                & Group::kind.eq("vod")
                & Group::is_merged.eq(false)
                & Group::parent_id.is_null()
                & Group::deleted_at.is_null()
                & lower_name_is(name),
        )
        .first()
        .await
}

/// `findTargetCategory()`'s fallback query.
async fn fallback_category(playlist_id: i64, name: &str) -> laravel::Result<Option<Category>> {
    Category::query()
        .filter(
            Category::playlist_id.eq(playlist_id)
                & Category::is_merged.eq(false)
                & Category::parent_id.is_null()
                & lower_name_is(name),
        )
        .first()
        .await
}

/// `whereRaw('LOWER(name) = ?')`: the builder has no LOWER().
fn lower_name_is(name: &str) -> db::Condition {
    db::expr(db::raw!("LOWER(name)")).eq(lower(name))
}

/// `protectedGroupIds()` / `protectedCategoryIds()`: the ids an enabled rule of `kind` selects
/// (`group_filter = 'selected'`, the default), unique in first-seen order.
fn protected_ids(config: Option<&Value>, kind: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    let Some(rules) = config else {
        return ids;
    };
    let rules: Vec<&Value> = match rules {
        Value::Array(rules) => rules.iter().collect(),
        Value::Object(rules) => rules.values().collect(),
        _ => Vec::new(),
    };
    for rule in rules {
        if rule.get("enabled") != Some(&Value::Bool(true))
            || rule.get("type").map(json::to_string).as_deref() != Some(kind)
            || rule
                .get("group_filter")
                .filter(|filter| !filter.is_null())
                .map(json::to_string)
                .as_deref()
                .unwrap_or("selected")
                != "selected"
        {
            continue;
        }
        let groups = match rule.get("groups") {
            Some(Value::Array(groups)) => groups.clone(),
            Some(Value::Object(groups)) => groups.values().cloned().collect(),
            None | Some(Value::Null) => Vec::new(),
            Some(other) => vec![other.clone()],
        };
        for id in groups.iter().map(json::int) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

/// `mb_strtolower()`.
fn lower(text: &str) -> String {
    text.to_lowercase()
}

/// `now()`, as Eloquent writes it.
fn now(timezone: &TimeZone) -> Timestamp {
    app_time::to_second(app_time::now(timezone))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_primary_genre() {
        assert_eq!(
            primary_genre_lower(Some(&json!("Action, Comedy"))),
            Some("action".into())
        );
        assert_eq!(
            primary_genre_lower(Some(&json!("Action,Comedy"))),
            Some("action,comedy".into())
        );
        assert_eq!(
            primary_genre_lower(Some(&json!([" Drama ", "Comedy"]))),
            Some("drama".into())
        );
        assert_eq!(primary_genre_lower(Some(&json!("Uncategorized"))), None);
        assert_eq!(primary_genre_lower(Some(&json!(""))), None);
        assert_eq!(primary_genre_lower(Some(&json!([]))), None);
        assert_eq!(primary_genre_lower(None), None);
    }

    #[test]
    fn targets_the_canonical_name_or_uncategorized() {
        let genres = Genres::new(vec![(18, " Drama ".into()), (99, "documentary".into())]).unwrap();
        assert_eq!(genres.target(Some(&json!("DRAMA"))), "Drama");
        assert_eq!(genres.target(Some(&json!("Documentary, Drama"))), "documentary");
        assert_eq!(genres.target(Some(&json!("Western"))), "Uncategorized");
        assert!(Genres::new(Vec::new()).is_none());
    }

    #[test]
    fn protects_the_groups_enabled_selected_rules_name() {
        let config = json!([
            {"enabled": true, "type": "vod_groups", "groups": ["4", 5]},
            {"enabled": true, "type": "vod_groups", "group_filter": "selected", "groups": [5, 6]},
            {"enabled": true, "type": "vod_groups", "group_filter": "new_only", "groups": [7]},
            {"enabled": "1", "type": "vod_groups", "groups": [8]},
            {"enabled": true, "type": "series_categories", "groups": [9]},
        ]);
        assert_eq!(protected_ids(Some(&config), "vod_groups"), vec![4, 5, 6]);
        assert_eq!(protected_ids(Some(&config), "series_categories"), vec![9]);
        assert!(protected_ids(None, "vod_groups").is_empty());
    }
}
