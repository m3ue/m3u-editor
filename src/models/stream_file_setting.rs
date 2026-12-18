use laravel::model::model;
use serde_json::{Map, Value, json};

/// The editor's `stream_file_settings` table: a reusable STRM sync profile for VOD or
/// series.
#[model]
pub struct StreamFileSetting {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub description: Option<String>,
    #[column("type")]
    pub kind: String,
    pub enabled: Option<bool>,
    pub url_type: Option<String>,
    pub location: Option<String>,
    pub path_structure: Option<Value>,
    pub filename_metadata: Option<Value>,
    pub folder_metadata: Option<Value>,
    pub tmdb_id_format: Option<String>,
    pub tmdb_id_apply_to: Option<String>,
    pub clean_special_chars: Option<bool>,
    pub remove_consecutive_chars: Option<bool>,
    pub replace_char: Option<String>,
    pub name_filter_enabled: Option<bool>,
    pub name_filter_patterns: Option<Value>,
    pub generate_nfo: Option<bool>,
    pub refresh_media_server: Option<bool>,
    pub media_server_integration_id: Option<i64>,
    pub refresh_delay_seconds: Option<i32>,
    pub trash_guide_naming_enabled: Option<bool>,
    pub movie_format: Option<String>,
    pub episode_format: Option<String>,
    pub version_detection_pattern: Option<String>,
    pub group_versions: Option<bool>,
    pub use_stream_stats: Option<bool>,
    pub trash_movie_components: Option<Value>,
    pub trash_episode_components: Option<Value>,
}

impl StreamFileSetting {
    /// The user's profiles of one kind (`forVod()`, `forSeries()`), as select options.
    pub async fn choices(user_id: i64, kind: &str) -> laravel::Result<Vec<(String, String)>> {
        Ok(Self::query()
            .filter(Self::user_id.eq(user_id) & Self::kind.eq(kind))
            .get()
            .await?
            .into_iter()
            .map(|setting| (setting.id.to_string(), setting.name))
            .collect())
    }

    /// Whether the profile is the user's, of that kind.
    pub async fn owned_by(id: i64, user_id: i64, kind: &str) -> laravel::Result<bool> {
        Ok(Self::query()
            .filter(Self::id.eq(id) & Self::user_id.eq(user_id) & Self::kind.eq(kind))
            .count()
            .await?
            > 0)
    }

    /// `toSyncSettings()`.
    pub fn sync_settings(&self) -> Map<String, Value> {
        let list = |value: &Option<Value>| {
            value
                .clone()
                .filter(|value| !value.is_null())
                .unwrap_or_else(|| json!([]))
        };
        let Value::Object(settings) = json!({
            "enabled": self.enabled,
            "url_type": self.url_type.as_deref().unwrap_or("proxy"),
            "sync_location": self.location,
            "path_structure": list(&self.path_structure),
            "filename_metadata": list(&self.filename_metadata),
            "folder_metadata": list(&self.folder_metadata),
            "tmdb_id_format": self.tmdb_id_format,
            "tmdb_id_apply_to": self.tmdb_id_apply_to.as_deref().unwrap_or("episodes"),
            "clean_special_chars": self.clean_special_chars,
            "remove_consecutive_chars": self.remove_consecutive_chars,
            "replace_char": self.replace_char,
            "name_filter_enabled": self.name_filter_enabled,
            "name_filter_patterns": list(&self.name_filter_patterns),
            "generate_nfo": self.generate_nfo,
            "refresh_media_server": self.refresh_media_server,
            "media_server_integration_id": self.media_server_integration_id,
            "refresh_delay_seconds": self.refresh_delay_seconds.unwrap_or(5),
            "trash_guide_naming_enabled": self.trash_guide_naming_enabled.unwrap_or(false),
            "movie_format": self.movie_format,
            "episode_format": self.episode_format,
            "version_detection_pattern": self.version_detection_pattern,
            "group_versions": self.group_versions.unwrap_or(true),
            "use_stream_stats": self.use_stream_stats.unwrap_or(true),
            "trash_movie_components": list(&self.trash_movie_components),
            "trash_episode_components": list(&self.trash_episode_components),
        }) else {
            unreachable!("an object literal")
        };
        settings
    }

    /// The raw naming fields the naming services read with their own defaults (null when
    /// unset).
    pub fn naming_settings(&self) -> Map<String, Value> {
        let Value::Object(settings) = json!({
            "trash_movie_components": self.trash_movie_components,
            "trash_episode_components": self.trash_episode_components,
            "group_versions": self.group_versions,
        }) else {
            unreachable!("an object literal")
        };
        settings
    }
}
