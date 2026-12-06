//! A Playlist Alias (`PlaylistAlias`): its own login, the provider entries that rewrite its
//! stream URLs, its M3U URL template, and the group and category filters (its own picks
//! and its bouquets') that limit what it delivers.

use std::collections::HashMap;

use laravel::db::{self, Builder, Condition, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use super::channels::{CHANNEL_MORPH, SERIES_MORPH, Sql};
use super::filled;
use crate::models::{Bouquet, OutputPlaylistAlias, Tag};
use crate::support::json;
use crate::support::url::rawurlencode;

/// `CONTENT_FILTER_KEYS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Live,
    Vod,
    Series,
}

impl ContentType {
    fn key(self) -> &'static str {
        match self {
            Self::Live => "selected_groups",
            Self::Vod => "selected_vod_groups",
            Self::Series => "selected_categories",
        }
    }
}

/// A selection set: names (standard and custom aliases) or `{playlist_id, name}` pairs
/// (merged aliases), as `selectionNames()` / `selectionPairs()` leave them.
#[derive(Debug, Clone)]
enum Selection {
    Names(Vec<String>),
    Pairs(Vec<(i64, String)>),
}

impl Selection {
    fn is_empty(&self) -> bool {
        match self {
            Self::Names(names) => names.is_empty(),
            Self::Pairs(pairs) => pairs.is_empty(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Alias {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub custom_playlist_uuid: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub expires_at: Option<Timestamp>,
    /// The normalised `xtream_config` accessor: provider entries with a `url`.
    pub providers: Vec<Map<String, Value>>,
    pub group_filter: Map<String, Value>,
    pub m3u_url_template: Option<String>,
    /// The attached bouquets' selections, per kind and key (`bouquetEntries()`).
    allow: Map<String, Value>,
    block: Map<String, Value>,
    /// The targeted playlist's `xtream_config` (a standard playlist's).
    pub target_xtream_config: Option<Value>,
}

impl Alias {
    pub fn new(
        row: &OutputPlaylistAlias,
        bouquets: Vec<Bouquet>,
        custom_playlist_uuid: Option<String>,
        target_xtream_config: Option<Value>,
        _can_use_proxy: bool,
    ) -> Self {
        let mut allow = Map::new();
        let mut block = Map::new();
        for bouquet in bouquets {
            let entries = if bouquet.kind.as_deref() == Some("block") {
                &mut block
            } else {
                &mut allow
            };
            if let Some(Value::Object(selections)) = bouquet.group_selections {
                for (key, selection) in selections {
                    let values: Vec<Value> = match selection {
                        Value::Array(items) if !items.is_empty() => items,
                        Value::Object(map) if !map.is_empty() => map.into_iter().map(|(_, value)| value).collect(),
                        _ => continue,
                    };
                    match entries.get_mut(&key) {
                        Some(Value::Array(existing)) => existing.extend(values),
                        _ => {
                            entries.insert(key, Value::Array(values));
                        }
                    }
                }
            }
        }

        Self {
            id: row.id,
            playlist_id: row.playlist_id,
            custom_playlist_id: row.custom_playlist_id,
            merged_playlist_id: row.merged_playlist_id,
            custom_playlist_uuid,
            username: row.username.clone(),
            password: row.password.clone(),
            expires_at: row.expires_at,
            providers: providers(row.xtream_config.as_ref()),
            group_filter: match &row.group_filter {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            },
            m3u_url_template: row.m3u_url_template.clone(),
            allow,
            block,
            target_xtream_config,
        }
    }

    /// `getAuthObjectAttribute()`: the alias's own credentials, when both are set.
    pub fn auth_object(&self) -> Option<(String, String)> {
        match (&self.username, &self.password) {
            (Some(username), Some(password)) if php_truthy(username) && php_truthy(password) => {
                Some((username.clone(), password.clone()))
            }
            _ => None,
        }
    }

    /// `getLiveGroupSortOrder()` when `hasCustomLiveGroupSort()`.
    pub fn live_group_sort_order(&self) -> Option<Vec<String>> {
        let order = self.group_filter.get("live_group_order");
        let enabled = self
            .group_filter
            .get("sort_live_groups_custom")
            .is_some_and(json::truthy)
            && order.is_some_and(json::truthy);
        enabled.then(|| super::items(order).iter().map(json::to_string).collect())
    }

    /// `formatM3uUrl()`: the M3U URL template applied to a final stream URL.
    pub fn format_m3u_url(&self, url: &str) -> String {
        let Some(template) = self
            .m3u_url_template
            .as_deref()
            .filter(|template| !template.trim().is_empty())
        else {
            return url.to_owned();
        };
        if url.is_empty() {
            return url.to_owned();
        }
        // strtr() with an array: longest key first, one pass
        let plain = url.replace('\'', "%27");
        let encoded = rawurlencode(url);
        let mut out = String::with_capacity(template.len() + url.len());
        let mut rest = template;
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix("{url_encoded}") {
                out.push_str(&encoded);
                rest = tail;
            } else if let Some(tail) = rest.strip_prefix("{url}") {
                out.push_str(&plain);
                rest = tail;
            } else {
                let next = rest.chars().next().unwrap_or_default();
                out.push(next);
                rest = &rest[next.len_utf8()..];
            }
        }
        out
    }

    // -- Filters ----------------------------------------------------------------------

    fn has_stored_selection(source: &Map<String, Value>, content: ContentType) -> bool {
        source.get(content.key()).is_some_and(json::truthy)
    }

    fn has_allow_list(&self, content: ContentType) -> bool {
        Self::has_stored_selection(&self.group_filter, content) || Self::has_stored_selection(&self.allow, content)
    }

    fn selection_set(&self, content: ContentType, sources: &[&Map<String, Value>]) -> Selection {
        let mut entries: Vec<Value> = Vec::new();
        for source in sources {
            match source.get(content.key()) {
                None | Some(Value::Null) => {}
                Some(Value::Array(items)) => entries.extend(items.iter().cloned()),
                Some(Value::Object(map)) => entries.extend(map.values().cloned()),
                Some(scalar) => entries.push(scalar.clone()),
            }
        }
        if self.merged_playlist_id.is_some() {
            Selection::Pairs(selection_pairs(&entries))
        } else {
            Selection::Names(selection_names(&entries))
        }
    }

    fn allow_set(&self, content: ContentType) -> Selection {
        self.selection_set(content, &[&self.group_filter, &self.allow])
    }

    fn block_set(&self, content: ContentType) -> Selection {
        self.selection_set(content, &[&self.block])
    }

    /// `isContentFiltered()`.
    pub fn is_content_filtered(&self, content: ContentType) -> bool {
        self.has_allow_list(content) || !self.block_set(content).is_empty()
    }

    /// `applyChannelFilters()`: each filtered channel type limited to what the alias delivers.
    pub async fn channel_condition(&self) -> laravel::Result<Option<Condition>> {
        let mut parts = Vec::new();
        for (content, is_vod) in [(ContentType::Live, false), (ContentType::Vod, true)] {
            if self.is_content_filtered(content) {
                parts.push(col("channels.is_vod").eq(!is_vod) | self.content_condition(content).await?);
            }
        }
        Ok((!parts.is_empty()).then(|| db::all(parts)))
    }

    /// `applyContentFilter()` on a series query, when the alias filters series.
    pub async fn series_condition(&self) -> laravel::Result<Option<Condition>> {
        if !self.is_content_filtered(ContentType::Series) {
            return Ok(None);
        }
        Ok(Some(self.content_condition(ContentType::Series).await?))
    }

    /// `applyChannelFilters()` pushed onto a statement not yet on the query builder.
    pub async fn channel_filters(&self, sql: &mut Sql) -> laravel::Result<()> {
        if let Some(condition) = self.channel_condition().await? {
            sql.push(" and ").condition(condition)?;
        }
        Ok(())
    }

    /// `series_condition()` pushed onto a statement not yet on the query builder.
    pub async fn series_filters(&self, sql: &mut Sql) -> laravel::Result<()> {
        if let Some(condition) = self.series_condition().await? {
            sql.push(" and ").condition(condition)?;
        }
        Ok(())
    }

    /// `getAllowed{Live,Vod}GroupNames()` / `getAllowedCategoryNames()`: the allow-list's
    /// names (an empty list when the type has no allow-list).
    pub fn allowed_names(&self, content: ContentType) -> Vec<String> {
        match self.allow_set(content) {
            Selection::Names(names) => names,
            Selection::Pairs(pairs) => {
                let mut names: Vec<String> = Vec::new();
                for (_, name) in pairs {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                names
            }
        }
    }

    /// `groups()`' scope for a merged alias: each filtered type's groups limited to the
    /// allowed source groups (and not the blocked ones), an unfiltered type left whole.
    pub fn merged_groups_condition(&self) -> Option<Condition> {
        self.merged_playlist_id?;
        let filtered = [
            ("live", ContentType::Live, self.is_content_filtered(ContentType::Live)),
            ("vod", ContentType::Vod, self.is_content_filtered(ContentType::Vod)),
        ];
        if !filtered.iter().any(|(_, _, is_filtered)| *is_filtered) {
            return None;
        }
        Some(db::any(filtered.map(|(kind, content, is_filtered)| {
            let mut condition = col("groups.type").eq(kind);
            if is_filtered {
                if self.has_allow_list(content)
                    && let Selection::Pairs(pairs) = self.allow_set(content)
                {
                    condition &= groups_to_source_groups(&pairs);
                }
                if let Selection::Pairs(pairs) = self.block_set(content)
                    && !pairs.is_empty()
                {
                    condition &= !groups_to_source_groups(&pairs);
                }
            }
            condition
        })))
    }

    /// `merged_groups_condition()` pushed onto a statement not yet on the query builder.
    pub fn merged_groups_filter(&self, sql: &mut Sql) -> laravel::Result<()> {
        if let Some(condition) = self.merged_groups_condition() {
            sql.push(" and ").condition(condition)?;
        }
        Ok(())
    }

    /// `applyContentFilter()` pushed onto a statement not yet on the query builder (the
    /// caller wraps it).
    pub async fn content_filter_clause(&self, sql: &mut Sql, content: ContentType) -> laravel::Result<()> {
        sql.condition(self.content_condition(content).await?)?;
        Ok(())
    }

    /// `applyContentFilter()`: the allow-list, minus what a block bouquet hides.
    pub async fn content_condition(&self, content: ContentType) -> laravel::Result<Condition> {
        let mut parts = Vec::new();
        if self.has_allow_list(content) {
            parts.push(self.match_content(content, &self.allow_set(content), true).await?);
        }
        let block = self.block_set(content);
        if !block.is_empty() {
            parts.push(!self.match_content(content, &block, false).await?);
        }
        Ok(db::all(parts))
    }

    /// `matchContent()`: the matcher for the alias's target kind.
    async fn match_content(
        &self,
        content: ContentType,
        set: &Selection,
        is_allow_list: bool,
    ) -> laravel::Result<Condition> {
        let series = content == ContentType::Series;
        Ok(match set {
            Selection::Pairs(pairs) if self.merged_playlist_id.is_some() => {
                if series {
                    self.series_to_source_categories(pairs).await?
                } else {
                    channels_to_source_groups(pairs, is_allow_list)
                }
            }
            Selection::Names(names) if self.custom_playlist_id.is_some() => {
                if series {
                    self.series_to_custom_categories(names).await?
                } else {
                    self.channels_to_custom_groups(names).await?
                }
            }
            Selection::Names(names) => {
                if series {
                    self.series_to_playlist_categories(names).await?
                } else {
                    self.channels_to_playlist_groups(names, is_allow_list)
                }
            }
            Selection::Pairs(_) => never(),
        })
    }

    /// `constrainChannelsToPlaylistGroups()`.
    fn channels_to_playlist_groups(&self, names: &[String], include_ungrouped_custom: bool) -> Condition {
        if names.is_empty() {
            return never();
        }
        let mut condition = (col("channels.group_internal").is_not_null()
            & col("channels.group_internal").is_in(names.to_vec()))
            | (col("channels.is_custom").eq(true)
                & col("channels.group").is_not_null()
                & col("channels.group").is_in(names.to_vec()))
            | (col("channels.group_id").is_not_null() & col("channels.group_id").is_in(self.custom_group_ids(names)));
        if include_ungrouped_custom {
            condition |= col("channels.is_custom").eq(true) & col("channels.group").is_null();
        }
        condition
    }

    /// `customGroupIds()`: the playlist's custom groups by `name_internal`, and the groups
    /// folded into them.
    fn custom_group_ids(&self, names: &[String]) -> Builder {
        let playlist_id = self.playlist_id.unwrap_or(0);
        let named = db::table("groups").select(["id"]).filter(
            col("playlist_id").eq(playlist_id)
                & col("custom").eq(true)
                & !db::exists(db::table("source_groups").filter(
                    col("source_groups.playlist_id").eq(col("groups.playlist_id"))
                        & col("source_groups.type").eq(col("groups.type"))
                        & col("source_groups.name").eq(col("groups.name_internal")),
                ))
                & col("name_internal").is_in(names.to_vec())
                & col("groups.deleted_at").is_null(),
        );
        db::table("groups").select(["id"]).filter(
            col("playlist_id").eq(playlist_id)
                & (col("id").is_in(named.clone()) | col("parent_id").is_in(named))
                & col("groups.deleted_at").is_null(),
        )
    }

    /// `constrainSeriesToPlaylistCategories()`.
    async fn series_to_playlist_categories(&self, names: &[String]) -> laravel::Result<Condition> {
        if names.is_empty() {
            return Ok(never());
        }
        let playlist_id = self.playlist_id.unwrap_or(0);
        let ids: Vec<i64> = db::table("source_categories")
            .filter(col("playlist_id").eq(playlist_id) & col("name").is_in(names.to_vec()))
            .pluck("source_category_id")
            .await?;
        let named = db::table("categories").select(["id"]).filter(
            col("playlist_id").eq(playlist_id)
                & !db::exists(db::table("source_categories").filter(
                    col("source_categories.playlist_id").eq(col("categories.playlist_id"))
                        & col("source_categories.name").eq(col("categories.name_internal")),
                ))
                & col("name_internal").is_in(names.to_vec()),
        );
        let categories = db::table("categories").select(["id"]).filter(
            col("playlist_id").eq(playlist_id) & (col("id").is_in(named.clone()) | col("parent_id").is_in(named)),
        );
        let by_category = col("series.category_id").is_not_null() & col("series.category_id").is_in(categories);
        Ok(if ids.is_empty() {
            by_category
        } else {
            (col("series.source_category_id").is_not_null() & col("series.source_category_id").is_in(ids)) | by_category
        })
    }

    /// `resolveCustomTagIds()`: tag ids of a type by display name.
    async fn custom_tag_ids(&self, tag_type: Option<&str>, names: &[String]) -> laravel::Result<Vec<i64>> {
        let Some(tag_type) = tag_type else {
            return Ok(Vec::new());
        };
        let tags = Tag::query().filter(Tag::r#type.eq(tag_type)).get().await?;
        let mut by_name: HashMap<String, i64> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for tag in tags {
            let name = tag_name(&tag.name);
            if !by_name.contains_key(&name) {
                order.push(name.clone());
            }
            by_name.insert(name, tag.id);
        }
        Ok(order
            .iter()
            .filter(|name| names.contains(name))
            .filter_map(|name| by_name.get(name).copied())
            .collect())
    }

    /// `constrainChannelsToCustomGroups()`: the channel's group tag, or (untagged) its
    /// provider group name.
    async fn channels_to_custom_groups(&self, names: &[String]) -> laravel::Result<Condition> {
        let tag_type = self.custom_playlist_uuid.clone();
        let tag_ids = self.custom_tag_ids(tag_type.as_deref(), names).await?;
        let tagged = db::exists(db::table("taggables").filter(
            col("taggables.taggable_id").eq(col("channels.id"))
                & col("taggables.taggable_type").eq(CHANNEL_MORPH)
                & col("taggables.tag_id").is_in(tag_ids),
        ));
        let untyped = db::exists(
            db::table("taggables")
                .join("tags", col("tags.id").eq(col("taggables.tag_id")))
                .filter(
                    col("taggables.taggable_id").eq(col("channels.id"))
                        & col("taggables.taggable_type").eq(CHANNEL_MORPH)
                        & col("tags.type").eq(tag_type),
                ),
        );
        Ok(tagged | (!untyped & col("channels.group").is_not_null() & col("channels.group").is_in(names.to_vec())))
    }

    /// `constrainSeriesToCustomCategories()`.
    async fn series_to_custom_categories(&self, names: &[String]) -> laravel::Result<Condition> {
        let tag_type = format!("{}-category", self.custom_playlist_uuid.clone().unwrap_or_default());
        let tag_ids = self.custom_tag_ids(Some(&tag_type), names).await?;
        let tagged = db::exists(db::table("taggables").filter(
            col("taggables.taggable_id").eq(col("series.id"))
                & col("taggables.taggable_type").eq(SERIES_MORPH)
                & col("taggables.tag_id").is_in(tag_ids),
        ));
        let untyped = db::exists(
            db::table("taggables")
                .join("tags", col("tags.id").eq(col("taggables.tag_id")))
                .filter(
                    col("taggables.taggable_id").eq(col("series.id"))
                        & col("taggables.taggable_type").eq(SERIES_MORPH)
                        & col("tags.type").eq(tag_type),
                ),
        );
        let in_category =
            db::exists(db::table("categories").filter(
                col("categories.id").eq(col("series.category_id")) & col("categories.name").is_in(names.to_vec()),
            ));
        Ok(tagged | (!untyped & in_category))
    }

    /// `constrainSeriesToSourceCategories()`: each source's own provider category ids.
    async fn series_to_source_categories(&self, pairs: &[(i64, String)]) -> laravel::Result<Condition> {
        let by_playlist = names_by_playlist(pairs);
        let mut ids: Vec<(i64, Vec<i64>)> = Vec::new();
        if !by_playlist.is_empty() {
            let rows: Vec<(i64, i64)> = db::table("source_categories")
                .select(["playlist_id", "source_category_id"])
                .filter(db::any(by_playlist.iter().map(|(playlist_id, names)| {
                    col("playlist_id").eq(*playlist_id) & col("name").is_in(names.clone())
                })))
                .get()
                .await?;
            for (playlist_id, source_category_id) in rows {
                match ids.iter_mut().find(|(id, _)| *id == playlist_id) {
                    Some((_, list)) => {
                        if !list.contains(&source_category_id) {
                            list.push(source_category_id);
                        }
                    }
                    None => ids.push((playlist_id, vec![source_category_id])),
                }
            }
        }
        Ok(db::any(ids.into_iter().map(|(playlist_id, source_ids)| {
            col("series.playlist_id").eq(playlist_id)
                & col("series.source_category_id").is_not_null()
                & col("series.source_category_id").is_in(source_ids)
        })))
    }

    // -- Stream URLs ------------------------------------------------------------------

    fn primary(&self) -> Option<&Map<String, Value>> {
        self.providers.first()
    }

    /// `findXtreamConfigByUrl()`.
    fn provider_by_url(&self, url: &str) -> Option<&Map<String, Value>> {
        if !php_truthy(url) {
            return None;
        }
        let needle = url.to_ascii_lowercase();
        let needle = needle.trim_end_matches('/');
        self.providers.iter().find(|entry| {
            let entry_url = string(entry.get("url")).to_ascii_lowercase();
            let entry_url = entry_url.trim_end_matches('/');
            !entry_url.is_empty() && entry_url == needle
        })
    }

    /// `findEntryForStreamUrl()`: the entry whose URL the stream URL starts with, longest
    /// first.
    fn provider_for_stream(&self, stream_url: &str) -> Option<&Map<String, Value>> {
        let mut best = None;
        let mut best_length = 0;
        for entry in &self.providers {
            let entry_url = string(entry.get("url"));
            let entry_url = entry_url.trim_end_matches('/');
            if !entry_url.is_empty() && entry_url.len() > best_length && url_starts_with_base(stream_url, entry_url) {
                best = Some(entry);
                best_length = entry_url.len();
            }
        }
        best
    }

    /// `matchProviderEntry()`: the entry that applies to a stream URL, and what the URL holds
    /// now.
    fn match_provider(
        &self,
        stream_url: &str,
        playlist_config: Option<&Value>,
    ) -> Option<(Map<String, Value>, Map<String, Value>)> {
        let primary = self.primary()?;
        if stream_url.is_empty() {
            return None;
        }
        if let Some(Value::Object(config)) = playlist_config.filter(|config| json::truthy(config)) {
            let entry = self
                .provider_by_url(&string(config.get("url")))
                .or_else(|| (self.playlist_id.is_some() || self.providers.len() == 1).then_some(primary))?;
            return Some((entry.clone(), config.clone()));
        }
        if playlist_config.is_some_and(json::truthy) {
            // A list-shaped config: `$playlistXtreamConfig['url']` reads nothing
            let entry = self
                .provider_by_url("")
                .or_else(|| (self.playlist_id.is_some() || self.providers.len() == 1).then_some(primary))?;
            return Some((entry.clone(), Map::new()));
        }

        let entry = self.provider_for_stream(stream_url)?;
        let entry_url = string(entry.get("url"));
        let entry_url = entry_url.trim_end_matches('/');
        let source = match parse_xtream_stream_url(stream_url) {
            Some(parsed) if parsed.0.trim_end_matches('/').eq_ignore_ascii_case(entry_url) => {
                let mut map = Map::new();
                map.insert("url".into(), Value::String(parsed.0));
                map.insert("username".into(), Value::String(parsed.1));
                map.insert("password".into(), Value::String(parsed.2));
                map
            }
            _ => {
                let mut map = Map::new();
                let prefix = stream_url.get(..entry_url.len()).unwrap_or(stream_url);
                map.insert("url".into(), Value::String(prefix.to_owned()));
                map
            }
        };
        Some((entry.clone(), source))
    }

    /// `replaceProviderUrl()`: only the provider URL swapped for the matching entry's, keeping
    /// the URL's credentials.
    pub fn replace_provider_url(&self, url: &str, playlist_config: Option<&Value>) -> String {
        let Some((entry, source)) = self.match_provider(url, playlist_config) else {
            return url.to_owned();
        };
        swap_provider_base_url(url, &string(source.get("url")), &entry).unwrap_or_else(|| url.to_owned())
    }

    /// `transformStreamUrl()`: a channel's or episode's URL rewritten for the matching entry.
    pub fn transform_stream_url(&self, original: &str, playlist_config: Option<&Value>) -> String {
        let Some((entry, source)) = self.match_provider(original, playlist_config) else {
            return original.to_owned();
        };
        let source_base = string(source.get("url"));
        let source_base = source_base.trim_end_matches('/');

        if entry_has_credentials(&entry) {
            let output_base = if entry_replaces_url(&entry) {
                string(entry.get("replace_url")).trim_end_matches('/').to_owned()
            } else {
                string(entry.get("url")).trim_end_matches('/').to_owned()
            };
            if let Some(rewritten) = swap_credentials(
                original,
                source_base,
                &string(source.get("username")),
                &string(source.get("password")),
                &output_base,
                &string(entry.get("username")),
                &string(entry.get("password")),
            ) {
                return rewritten;
            }
        }
        swap_provider_base_url(original, source_base, &entry).unwrap_or_else(|| original.to_owned())
    }
}

/// The normalised `xtream_config` accessor: a legacy single object becomes a one-entry list;
/// list entries without a `url` are dropped.
fn providers(config: Option<&Value>) -> Vec<Map<String, Value>> {
    match config {
        Some(Value::Object(map)) if map.contains_key("url") => vec![map.clone()],
        Some(Value::Object(map)) => map
            .values()
            .filter_map(|item| item.as_object())
            .filter(|item| filled(item.get("url")) && item.get("url").is_some_and(json::truthy))
            .cloned()
            .collect(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_object())
            .filter(|item| item.get("url").is_some_and(json::truthy))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// `selectionNames()`.
fn selection_names(selection: &[Value]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for item in selection {
        let name = match item {
            Value::Object(map) => map.get("name"),
            other => Some(other),
        };
        if let Some(Value::String(name)) = name
            && !name.is_empty()
            && !names.contains(name)
        {
            names.push(name.clone());
        }
    }
    names
}

/// `selectionPairs()`: well-formed pairs, the last of each `playlist_id:name` kept in the
/// position of the first.
fn selection_pairs(selection: &[Value]) -> Vec<(i64, String)> {
    let mut pairs: Vec<(i64, String)> = Vec::new();
    for item in selection {
        let Value::Object(map) = item else { continue };
        let playlist_id = match map.get("playlist_id") {
            Some(value) if json::is_numeric(value) => json::int(value),
            _ => continue,
        };
        let Some(Value::String(name)) = map.get("name") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        if !pairs
            .iter()
            .any(|(id, existing)| *id == playlist_id && existing == name)
        {
            pairs.push((playlist_id, name.clone()));
        }
    }
    pairs
}

/// `selectionNamesByPlaylist()`, in first-seen order.
fn names_by_playlist(pairs: &[(i64, String)]) -> Vec<(i64, Vec<String>)> {
    let mut grouped: Vec<(i64, Vec<String>)> = Vec::new();
    for (playlist_id, name) in pairs {
        match grouped.iter_mut().find(|(id, _)| id == playlist_id) {
            Some((_, names)) => names.push(name.clone()),
            None => grouped.push((*playlist_id, vec![name.clone()])),
        }
    }
    grouped
}

/// A condition no row meets (Laravel's `1 = 0`).
fn never() -> Condition {
    db::any(Vec::<Condition>::new())
}

/// `constrainChannelsToSourceGroups()`.
fn channels_to_source_groups(pairs: &[(i64, String)], include_ungrouped_custom: bool) -> Condition {
    db::any(names_by_playlist(pairs).into_iter().map(|(playlist_id, names)| {
        let mut grouped = (col("channels.group_internal").is_not_null()
            & col("channels.group_internal").is_in(names.clone()))
            | (col("channels.is_custom").eq(true)
                & col("channels.group").is_not_null()
                & col("channels.group").is_in(names));
        if include_ungrouped_custom {
            grouped |= col("channels.is_custom").eq(true) & col("channels.group").is_null();
        }
        col("channels.playlist_id").eq(playlist_id) & grouped
    }))
}

/// `constrainGroupsToSourceGroups()`.
fn groups_to_source_groups(pairs: &[(i64, String)]) -> Condition {
    db::any(names_by_playlist(pairs).into_iter().map(|(playlist_id, names)| {
        col("groups.playlist_id").eq(playlist_id)
            & col("groups.name_internal").is_not_null()
            & col("groups.name_internal").is_in(names)
    }))
}

/// A Spatie tag's display name: its `en` translation (`getAttributeValue('name')` in the
/// editor's locale), or empty.
pub fn tag_name(name: &Value) -> String {
    match name {
        Value::Object(map) => map.get("en").map(json::to_string).unwrap_or_default(),
        Value::String(text) => serde_json::from_str::<Value>(text)
            .ok()
            .map(|decoded| tag_name(&decoded))
            .unwrap_or_else(|| text.clone()),
        _ => String::new(),
    }
}

/// `entryHasCredentials()`.
fn entry_has_credentials(entry: &Map<String, Value>) -> bool {
    filled(entry.get("username")) && filled(entry.get("password"))
}

/// `entryReplacesUrl()`.
fn entry_replaces_url(entry: &Map<String, Value>) -> bool {
    entry.get("replace_url_enabled").is_some_and(json::truthy) && filled(entry.get("replace_url"))
}

/// `urlStartsWithBase()`: the base URL itself or a path under it, in any letter case.
fn url_starts_with_base(url: &str, base: &str) -> bool {
    url.eq_ignore_ascii_case(base)
        || url
            .to_ascii_lowercase()
            .starts_with(&format!("{}/", base.to_ascii_lowercase()))
}

/// `swapProviderBaseUrl()`.
fn swap_provider_base_url(url: &str, source_base: &str, entry: &Map<String, Value>) -> Option<String> {
    if !entry_replaces_url(entry) {
        return None;
    }
    let replace = string(entry.get("replace_url"));
    let replace = replace.trim_end_matches('/');
    let entry_url = string(entry.get("url"));
    for base in [source_base.trim_end_matches('/'), entry_url.trim_end_matches('/')] {
        if !base.is_empty() && url_starts_with_base(url, base) {
            return Some(format!("{replace}{}", url.get(base.len()..).unwrap_or_default()));
        }
    }
    None
}

/// What `(.+)$` captures at the end of a PCRE match: the rest, without a final newline, when
/// it's non-empty and holds no other newline.
fn rest_of_line(rest: &str) -> Option<&str> {
    let rest = rest.strip_suffix('\n').unwrap_or(rest);
    (!rest.is_empty() && !rest.contains('\n')).then_some(rest)
}

/// `swapCredentials()`: the source credentials (and base URL) of an Xtream-style URL swapped
/// for the entry's.
fn swap_credentials(
    original: &str,
    source_base: &str,
    source_username: &str,
    source_password: &str,
    output_base: &str,
    output_username: &str,
    output_password: &str,
) -> Option<String> {
    if source_base.is_empty() || source_username.is_empty() || source_password.is_empty() || output_base.is_empty() {
        return None;
    }
    let after_base = original.strip_prefix(source_base)?.strip_prefix('/')?;
    for kind in ["live", "series", "movie"] {
        if let Some(rest) = after_base
            .strip_prefix(kind)
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|rest| rest.strip_prefix(source_username))
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|rest| rest.strip_prefix(source_password))
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(rest_of_line)
        {
            return Some(format!(
                "{output_base}/{kind}/{output_username}/{output_password}/{rest}"
            ));
        }
    }
    let rest = after_base
        .strip_prefix(source_username)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_prefix(source_password))
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(rest_of_line)?;
    Some(format!("{output_base}/{output_username}/{output_password}/{rest}"))
}

/// `parseXtreamStreamUrl()`: `(url, username, password)` of an Xtream-style stream URL.
pub fn parse_xtream_stream_url(url: &str) -> Option<(String, String, String)> {
    use std::sync::OnceLock;
    static PREFIXED: OnceLock<regex::Regex> = OnceLock::new();
    static PREFIXLESS: OnceLock<regex::Regex> = OnceLock::new();
    let prefixed = PREFIXED.get_or_init(|| {
        regex::Regex::new(r"^(https?://[^/]+)/(?:live|series|movie)/([^/]+)/([^/]+)/.+\n?\z").expect("pattern")
    });
    let prefixless = PREFIXLESS.get_or_init(|| {
        regex::Regex::new(r"^(https?://[^/]+)/([^/]+)/([^/]+)/[0-9]+(?:\.[A-Za-z0-9_]+)?\n?\z").expect("pattern")
    });
    [prefixed, prefixless].iter().find_map(|pattern| {
        pattern
            .captures(url)
            .map(|captures| (captures[1].to_owned(), captures[2].to_owned(), captures[3].to_owned()))
    })
}

/// `(string) $value` of an optional JSON value.
fn string(value: Option<&Value>) -> String {
    value.map(json::to_string).unwrap_or_default()
}

/// PHP truthiness of a string ("" and "0" are false).
fn php_truthy(value: &str) -> bool {
    !value.is_empty() && value != "0"
}
