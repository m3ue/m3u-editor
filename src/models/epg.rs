use laravel::db::{self, Condition, col};
use laravel::model::{HasMany, model};
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;

/// The editor's existing `epgs` table, limited to the columns the worker reads or writes.
#[model]
pub struct Epg {
    pub id: i64,
    pub uuid: Uuid,
    pub user_id: i64,
    pub name: String,
    pub url: Option<String>,
    pub channel_count: i32,
    pub is_cached: Option<bool>,
    pub is_merged: Option<bool>,
    pub programme_count: i32,
    pub cache_meta: Option<serde_json::Value>,
    pub cache_progress: f64,
    pub status: String,
    pub processing: bool,
    pub progress: f64,
    pub sd_progress: f64,
    pub resync_attempt: i16,
    pub auto_resync_on_failure: bool,
    pub auto_resync_retries: i16,
    pub synced: Option<Timestamp>,
    pub sync_time: Option<f64>,
    pub errors: Option<String>,
    pub source_type: Option<String>,
    pub sd_username: Option<String>,
    pub sd_password: Option<String>,
    pub sd_country: Option<String>,
    pub sd_postal_code: Option<String>,
    pub sd_token: Option<String>,
    pub sd_token_expires_at: Option<DateTime>,
    pub sd_login_cooldown_until: Option<DateTime>,
    pub sd_cooldown_reason: Option<String>,
    pub sd_auth_blocked_code: Option<i16>,
    pub sd_auth_blocked_message: Option<String>,
    pub sd_backoff_attempts: i16,
    pub sd_lineup_ids: Option<serde_json::Value>,
    pub sd_days_to_import: i64,
    pub sd_metadata: Option<serde_json::Value>,
    pub sd_debug: bool,
    pub sd_errors: Option<serde_json::Value>,
    pub uploads: Option<String>,
    pub auto_sync: bool,
    pub user_agent: Option<String>,
    pub disable_ssl_verification: bool,
    pub sync_interval: Option<String>,
    pub cache_time: Option<f64>,
    pub playlist_id: Option<i64>,
    pub preferred_local: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    #[has_many]
    pub channels: HasMany<crate::models::EpgChannel>,
}

impl Epg {
    /// `getFolderPathAttribute()` and `getFilePathAttribute()`, on the local disk.
    pub fn folder_path(&self) -> String {
        format!("epg/{}", self.uuid)
    }

    pub fn file_path(&self) -> String {
        format!("epg/{}/epg.xml", self.uuid)
    }

    /// The upload (`uploads`, cast to an array): the stored path, or the first of a list.
    pub fn upload_path(&self) -> Option<String> {
        match serde_json::from_str::<serde_json::Value>(self.uploads.as_deref()?).ok()? {
            serde_json::Value::String(path) => Some(path),
            serde_json::Value::Array(paths) => paths.first().and_then(|path| path.as_str()).map(str::to_owned),
            _ => None,
        }
    }

    /// `readableLocalPath()`: the file a local path in `url` names, when its owner may read one
    /// (`User::reads_local_paths()`).
    pub async fn readable_local_path(&self) -> laravel::Result<Option<std::path::PathBuf>> {
        let url = self
            .url
            .as_deref()
            .filter(|url| !crate::support::strings::falsy(url) && !url.starts_with("http"));
        match url {
            Some(url) if super::User::reads_local_paths(self.user_id).await? => Ok(Some(url.into())),
            _ => Ok(None),
        }
    }

    /// `isSchedulesDirectDisabled()`: a SchedulesDirect EPG while `SCHEDULES_DIRECT_ENABLED` is off.
    pub fn is_schedules_direct_disabled(&self) -> bool {
        self.source_type.as_deref() == Some("schedules_direct") && !crate::config::schedules_direct_enabled()
    }

    /// `hasSchedulesDirectCredentials()`.
    pub fn has_schedules_direct_credentials(&self) -> bool {
        let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.is_empty() && value != "0");
        filled(&self.sd_username) && filled(&self.sd_password)
    }

    /// `sd_lineup_ids`, as the array cast reads it.
    pub fn lineup_ids(&self) -> Vec<String> {
        match &self.sd_lineup_ids {
            Some(serde_json::Value::Array(ids)) => ids.iter().map(crate::support::json::to_string).collect(),
            Some(serde_json::Value::Object(ids)) => ids.values().map(crate::support::json::to_string).collect(),
            _ => Vec::new(),
        }
    }

    /// `where('uuid', $uuid)`, compared as text: a new install's `epgs.uuid` is a `uuid`, but an
    /// upgraded one may keep the `varchar` its old migrations made, which a `uuid` value can't
    /// be compared with.
    pub fn uuid_is(uuid: &Uuid) -> Condition {
        db::expr(db::raw!("epgs.uuid::text")).eq(uuid.to_string())
    }

    /// `scopeSchedulesDirectAccount()`: the SchedulesDirect EPGs that log in to one provider
    /// account, the same owner and username (case and whitespace folded). The builder has no
    /// `LOWER(TRIM())`, so the username match is a raw expression.
    pub fn schedules_direct_account(username: &str, user_id: i64) -> Condition {
        let username = username
            .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
            .to_lowercase();
        col("source_type").eq("schedules_direct")
            & db::expr(db::raw!("LOWER(TRIM(sd_username))")).eq(username)
            & col("user_id").eq(user_id)
    }

    /// `hasDvrEnabled()`: whether a channel mapped to this EPG belongs to a playlist, a
    /// merged playlist's source or a custom playlist with DVR enabled (`resolveDvrEnabledOwners()`).
    pub async fn has_dvr_enabled(&self) -> laravel::Result<bool> {
        let settings: Vec<(Option<i64>, Option<i64>, Option<i64>)> = db::table("dvr_settings")
            .select(["playlist_id", "custom_playlist_id", "merged_playlist_id"])
            .filter(col("enabled").eq(true))
            .get()
            .await?;
        let mut playlist_ids: Vec<i64> = settings.iter().filter_map(|setting| setting.0).collect();
        let custom_playlist_ids: Vec<i64> = settings.iter().filter_map(|setting| setting.1).collect();
        let merged_playlist_ids: Vec<i64> = settings.iter().filter_map(|setting| setting.2).collect();
        if !merged_playlist_ids.is_empty() {
            let sources: Vec<i64> = db::table("merged_playlist_playlist")
                .filter(col("merged_playlist_id").is_in(merged_playlist_ids))
                .pluck("playlist_id")
                .await?;
            playlist_ids.extend(sources);
        }
        // `constrainToDvrOwners()`: no owner, no channel
        if playlist_ids.is_empty() && custom_playlist_ids.is_empty() {
            return Ok(false);
        }

        let mut owned = col("channels.playlist_id").is_in(playlist_ids);
        if !custom_playlist_ids.is_empty() {
            owned = owned
                | col("channels.custom_playlist_id").is_in(custom_playlist_ids.clone())
                | col("channels.id").is_in(
                    db::table("channel_custom_playlist")
                        .select(["channel_id"])
                        .filter(col("custom_playlist_id").is_in(custom_playlist_ids)),
                );
        }
        db::table("channels")
            .join(
                "epg_channels",
                col("epg_channels.id").eq(col("channels.epg_channel_id")),
            )
            .filter(col("epg_channels.epg_id").eq(self.id) & owned)
            .exists()
            .await
    }
}

owner_policy!(EpgPolicy for Epg);

impl Epg {
    /// `getAllPlaylists()`: the playlists, custom playlists, merged playlists and aliases whose
    /// channels map to this EPG, as `(getTable(), id)` in that order. Each `whereIn()->get()`
    /// left the order to PostgreSQL; this sorts by id.
    pub async fn all_playlists(&self) -> laravel::Result<Vec<(&'static str, i64)>> {
        let mapped = || col("epg_channels.epg_id").eq(self.id);
        let on_epg = col("epg_channels.id").eq(col("channels.epg_channel_id"));

        let playlists: Vec<i64> = db::table("channels")
            .join("epg_channels", on_epg.clone())
            .filter(mapped() & col("channels.playlist_id").is_not_null())
            .distinct()
            .pluck("channels.playlist_id")
            .await?;
        let mut customs: Vec<i64> = db::table("channels")
            .join("epg_channels", on_epg.clone())
            .filter(mapped() & col("channels.custom_playlist_id").is_not_null())
            .distinct()
            .pluck("channels.custom_playlist_id")
            .await?;
        let pivot_customs: Vec<i64> = db::table("channel_custom_playlist")
            .join(
                "channels",
                col("channels.id").eq(col("channel_custom_playlist.channel_id")),
            )
            .join("epg_channels", on_epg.clone())
            .filter(mapped())
            .distinct()
            .pluck("channel_custom_playlist.custom_playlist_id")
            .await?;
        customs.extend(pivot_customs.iter().copied());
        let merged: Vec<i64> = db::table("merged_playlist_playlist")
            .join(
                "channels",
                col("channels.playlist_id").eq(col("merged_playlist_playlist.playlist_id")),
            )
            .join("epg_channels", on_epg.clone())
            .filter(mapped())
            .distinct()
            .pluck("merged_playlist_playlist.merged_playlist_id")
            .await?;
        let mut aliases: Vec<i64> = Vec::new();
        for (column, owners) in [
            ("playlist_id", playlists.clone()),
            // Only the pivot's custom playlists, as `getPlaylistAliases()` joins them
            ("custom_playlist_id", pivot_customs),
            ("merged_playlist_id", merged.clone()),
        ] {
            if !owners.is_empty() {
                aliases.extend(
                    db::table("playlist_aliases")
                        .filter(col(column).is_in(owners))
                        .pluck::<i64>("id")
                        .await?,
                );
            }
        }

        let mut all = Vec::new();
        for (table, mut ids) in [
            ("playlists", playlists),
            ("custom_playlists", customs),
            ("merged_playlists", merged),
            ("playlist_aliases", aliases),
        ] {
            ids.sort_unstable();
            ids.dedup();
            all.extend(ids.into_iter().map(|id| (table, id)));
        }
        Ok(all)
    }
}
