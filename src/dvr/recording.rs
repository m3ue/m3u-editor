//! The editor's `DvrRecording` and `DvrSetting` as DVR post-processing reads them (the shared
//! models carry only the columns the scheduler and retention need): what the recording is
//! called, how it's filed, where its setting keeps it, and who hears about it.

use std::sync::LazyLock;

use laravel::db::{self, Values, col};
use laravel::model::model;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::Value;

use crate::dvr::programmes::normalize;
use crate::models::DvrRecordingRule;
use crate::playlist::strm_sync::{is_scalar, key};
use crate::support::pcre::Pattern;
use crate::support::{app_time, json, php_url, strings};
use crate::tv_notifications::{Audience, Recipient, TvNotification};
use laravel::lang;

/// The `dvr_recordings` columns post-processing reads: the capture, comskip and the NFOs.
#[model(table = "dvr_recordings")]
pub struct Recording {
    pub id: i64,
    pub uuid: laravel::str::Uuid,
    pub user_id: i64,
    pub playlist_auth_id: Option<i64>,
    pub dvr_setting_id: i64,
    pub channel_id: Option<i64>,
    pub dvr_recording_rule_id: Option<i64>,
    pub status: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub season: Option<i16>,
    pub episode: Option<i16>,
    pub scheduled_start: Timestamp,
    pub scheduled_end: Timestamp,
    pub actual_start: Option<Timestamp>,
    pub actual_end: Option<Timestamp>,
    pub programme_start: Option<Timestamp>,
    pub duration_seconds: Option<i32>,
    pub file_path: Option<String>,
    pub file_size_bytes: Option<i64>,
    pub proxy_network_id: Option<String>,
    pub stream_url: Option<String>,
    pub attempt_count: i16,
    pub metadata: Option<Value>,
    pub epg_programme_data: Option<Value>,
}

/// The `dvr_settings` columns post-processing reads.
#[model(table = "dvr_settings")]
pub struct Setting {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub storage_disk: String,
    pub use_proxy: bool,
    pub dvr_output_format: Option<String>,
    pub enable_metadata_enrichment: bool,
    pub generate_nfo_files: bool,
    pub enable_comskip: bool,
    pub comskip_ini_path: Option<String>,
    pub tmdb_api_key: Option<String>,
    pub enabled: bool,
    pub transcode_recordings: bool,
}

/// `DvrRecording::FILM_GENRE_CATEGORIES`: bare genres that, alone, say nothing about series.
const FILM_GENRE_CATEGORIES: &[&str] = &[
    "drama",
    "action",
    "thriller",
    "comedy",
    "horror",
    "romance",
    "western",
    "sci-fi",
    "science fiction",
    "fantasy",
    "adventure",
    "crime",
    "mystery",
    "suspense",
];

static PROGRAMME_ID: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::compile(r"/^(MV|EP|SH|SP)\d{6}/i").expect("valid pattern"));

impl Setting {
    /// `$setting->storage_disk ?: config('dvr.storage_disk')`
    pub fn disk(&self) -> String {
        if strings::falsy(&self.storage_disk) {
            crate::dvr::files::default_disk()
        } else {
            self.storage_disk.clone()
        }
    }

    /// `$setting->dvr_output_format ?? 'mp4'`: `mp4`, `mkv` or `ts`.
    pub fn output_format(&self) -> &str {
        self.dvr_output_format.as_deref().unwrap_or("mp4")
    }

    /// A finished recording's format: its file's extension (as `serveRecording()` picks the
    /// file's MIME type), else this setting's. The setting only names the format of recordings
    /// still to come, so changing it must not change how a recorded file plays.
    pub fn file_format<'a>(file_path: Option<&str>, fallback: &'a str) -> &'a str {
        let extension = file_path.map(php_url::extension).unwrap_or_default().to_lowercase();
        match extension.as_str() {
            "mp4" => "mp4",
            "mkv" => "mkv",
            "ts" => "ts",
            _ => fallback,
        }
    }

    /// `HasPolymorphicPlaylistOwner::owner()`: the playlist, else the custom playlist, else the
    /// merged playlist the setting belongs to, when it still exists.
    pub async fn owner(&self) -> laravel::Result<Option<Recipient>> {
        let owners = [
            ("playlist", self.playlist_id),
            ("custom_playlist", self.custom_playlist_id),
            ("merged_playlist", self.merged_playlist_id),
        ];
        for (morph, id) in owners {
            if let Some(id) = id
                && let Some(owner) = Recipient::find(morph, id).await?
            {
                return Ok(Some(owner));
            }
        }
        Ok(None)
    }
}

/// `DvrRecording::find($id)?->notifyTv($title, $status)`.
pub async fn notify_tv(recording_id: i64, title: &str, status: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(recording) = Recording::find(recording_id).await? else {
        return Ok(());
    };
    let setting = Setting::find(recording.dvr_setting_id).await?;
    recording.notify_tv(setting.as_ref(), title, status, timezone).await
}

impl Recording {
    /// `getDisplayTitleAttribute()`: the title, ` S01E02` with both numbers, then ` - subtitle`.
    pub fn display_title(&self) -> String {
        let mut title = self.title.clone();
        if let (Some(season), Some(episode)) = (self.season, self.episode) {
            title += &format!(" S{season:02}E{episode:02}");
        }
        if let Some(subtitle) = self.subtitle.as_deref().filter(|subtitle| !strings::falsy(subtitle)) {
            title += " - ";
            title += subtitle;
        }
        title
    }

    /// `hasFilePath()`: a completed recording with a file.
    pub fn has_file_path(&self) -> bool {
        self.status == "completed" && self.file_path.as_deref().is_some_and(|path| !strings::falsy(path))
    }

    /// `setStep()`: the post-processing step the recordings list shows (`None` clears it).
    pub async fn set_step(&self, step: Option<&str>, timezone: &TimeZone) -> laravel::Result<()> {
        Self::query()
            .filter(Self::id.eq(self.id))
            .update_values(
                Values::new()
                    .set("post_processing_step", step.map(str::to_string))
                    .set("updated_at", app_time::column(app_time::instant(), timezone)),
            )
            .await?;
        if let Some(step) = step {
            tracing::debug!(recording_id = self.id, title = %self.title, "DVR post-processing step: {step}");
        }
        Ok(())
    }

    /// `shouldRunComskip()`: the recording rule's own choice, else the DVR setting's.
    pub async fn should_run_comskip(&self, setting: &Setting) -> laravel::Result<bool> {
        if let Some(rule_id) = self.dvr_recording_rule_id {
            let rule = DvrRecordingRule::query()
                .filter(DvrRecordingRule::id.eq(rule_id))
                .first()
                .await?;
            if let Some(enable_comskip) = rule.and_then(|rule| rule.enable_comskip) {
                return Ok(enable_comskip);
            }
        }
        Ok(setting.enable_comskip)
    }

    /// `notifyTv()`: a TV notification about the recording on its DVR setting's playlist. An
    /// owner-created recording notifies only the owner's admin session; a guest's only that
    /// guest, and only while their credential is enabled, unexpired and allowed DVR.
    pub async fn notify_tv(
        &self,
        setting: Option<&Setting>,
        title: &str,
        status: &str,
        timezone: &TimeZone,
    ) -> laravel::Result<()> {
        let Some(setting) = setting else {
            return Ok(());
        };
        let Some(owner) = setting.owner().await? else {
            return Ok(());
        };
        let auth = match self.playlist_auth_id {
            Some(auth_id) => db::table("playlist_auths")
                .select(["enabled", "dvr_enabled", "expires_at"])
                .filter(col("id").eq(auth_id))
                .first::<(bool, bool, Option<laravel::time::civil::DateTime>)>()
                .await?
                .map(|auth| (auth_id, auth)),
            None => None,
        };
        let audience = match auth {
            Some((auth_id, (enabled, dvr_enabled, expires_at))) => {
                // `expires_at` is a wall-clock `datetime` in the app timezone
                let now = app_time::wall_clock(laravel::now().timestamp(), timezone);
                let now = app_time::to_second(now).to_zoned_datetime(TimeZone::UTC).datetime();
                let expired = expires_at.is_some_and(|expires_at| now >= expires_at);
                if !enabled || expired || !dvr_enabled {
                    return Ok(());
                }
                Audience::PlaylistAuth(auth_id)
            }
            // A missing credential is treated as the owner's own recording
            None => Audience::AdminOnly,
        };
        TvNotification {
            title: lang::get!(title),
            body: Some(self.title.clone()),
            status: status.into(),
        }
        .broadcast(&owner, "dvr", audience, None, timezone)
        .await
    }

    /// `DvrRecording::isTvContent()`: whether the recording is filed as a series episode. The
    /// TMDB match decides when there is one; then a parsed season or episode; then a Gracenote
    /// style programme id; then the category and the recording rule's type; a bare film genre
    /// with only a subtitle stays a movie.
    pub async fn is_tv_content(&self) -> laravel::Result<bool> {
        let metadata = self.metadata.as_ref().unwrap_or(&Value::Null);
        if let Some(tmdb_type) = key(metadata, "tmdb").and_then(|tmdb| key(tmdb, "type")) {
            return Ok(tmdb_type.as_str() == Some("tv"));
        }
        if self.season.is_some() || self.episode.is_some() {
            return Ok(true);
        }

        let programme = self.epg_programme_data.as_ref().unwrap_or(&Value::Null);
        let episode_num = match key(programme, "episode_num") {
            None => None,
            Some(value) if is_scalar(value) => Some(json::to_string(value)),
            // fromRaw(?string) given an array
            Some(_) => return Err(laravel::Error::msg("episode_num is not a string")),
        };
        if let Some(episode_num) = &episode_num {
            let (season, episode) = normalize::from_raw(episode_num);
            if season.is_some() || episode.is_some() {
                return Ok(true);
            }
            if let Some(groups) = PROGRAMME_ID.groups(strings::trim(episode_num)) {
                return Ok(!groups[1].eq_ignore_ascii_case("MV"));
            }
        }

        let category = match key(programme, "category") {
            Some(value) if !is_scalar(value) => return Err(laravel::Error::msg("Array to string conversion")),
            value => strings::trim(&json::to_string(value.unwrap_or(&Value::Null))).to_lowercase(),
        };
        if ["movie", "film"].iter().any(|needle| category.contains(needle)) {
            return Ok(false);
        }
        if let Some(rule_id) = self.dvr_recording_rule_id {
            let rule = DvrRecordingRule::query()
                .filter(DvrRecordingRule::id.eq(rule_id))
                .first()
                .await?;
            if rule.is_some_and(|rule| rule.r#type == "series") {
                return Ok(true);
            }
        }
        if category.is_empty() {
            return Ok(false);
        }
        if ["series", "episode", "tv", "show", "news", "documentary", "talk"]
            .iter()
            .any(|needle| category.contains(needle))
        {
            return Ok(true);
        }
        if FILM_GENRE_CATEGORIES.contains(&category.as_str()) {
            return Ok(false);
        }
        Ok(!strings::trim(self.subtitle.as_deref().unwrap_or_default()).is_empty())
    }
}
