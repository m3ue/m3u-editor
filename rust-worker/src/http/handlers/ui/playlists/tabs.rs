//! The DVR, Requests and AIOStreams tabs the playlist forms share (`DvrRequestsAiostreamsTabs`),
//! and their saving (`HasDvrAndRequestFormHooks`): sources, custom playlists and merged playlists
//! each own a `dvr_settings` and a `playlist_request_settings` row, and an
//! `aiostreams_integration_id` column.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use laravel::validation::{InvalidInput, Sometimes};
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::{Choice, Field, FormSection, FormTab, Icon, Tone};
use crate::models::{DVR_SERIES_MODES, DvrSetting, PlaylistRequestSetting, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// The record the settings belong to (`HasPolymorphicPlaylistOwner::ownerAttributes()`).
#[derive(Clone, Copy, Debug)]
pub(super) enum Owner {
    Playlist(i64),
    #[allow(dead_code)]
    CustomPlaylist(i64),
    #[allow(dead_code)]
    MergedPlaylist(i64),
}

impl Owner {
    /// The owner columns, one set and the others null.
    fn columns(self) -> [(&'static str, Option<i64>); 3] {
        let (playlist, custom, merged) = match self {
            Self::Playlist(id) => (Some(id), None, None),
            Self::CustomPlaylist(id) => (None, Some(id), None),
            Self::MergedPlaylist(id) => (None, None, Some(id)),
        };
        [
            ("playlist_id", playlist),
            ("custom_playlist_id", custom),
            ("merged_playlist_id", merged),
        ]
    }

    fn matches(self) -> db::Condition {
        let [first, second, third] = self.columns().map(|(column, id)| match id {
            Some(id) => col(column).eq(id),
            None => col(column).is_null(),
        });
        first & second & third
    }

    async fn dvr(self) -> laravel::Result<Option<DvrSetting>> {
        DvrSetting::query().filter(self.matches()).first().await
    }

    async fn requests(self) -> laravel::Result<Option<PlaylistRequestSetting>> {
        PlaylistRequestSetting::query().filter(self.matches()).first().await
    }
}

/// `User::canUseDvr()`.
fn can_use_dvr(user: &User) -> bool {
    crate::xtream::features::dvr_enabled()
        && crate::xtream::features::proxy_integration_enabled()
        && user.has_permission("use_dvr")
}

/// The user's enabled AIOStreams integrations, by name.
async fn aiostreams_integrations(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    if !crate::xtream::features::aiostreams_config_enabled() {
        return Ok(Vec::new());
    }
    Ok(db::table("media_server_integrations")
        .select(["id", "name"])
        .filter(col("user_id").eq(user_id) & col("type").eq("aiostreams") & col("enabled").eq(true))
        .order_by(col("name").asc())
        .get::<(i64, Option<String>)>()
        .await?
        .into_iter()
        .map(|(id, name)| (id.to_string(), name.unwrap_or_default()))
        .collect())
}

/// A padding's stored seconds as the form edits them (`DvrPaddingFields::fromSeconds()`): its
/// amount, in minutes when it's whole minutes.
fn padding(seconds: i16) -> (i64, &'static str) {
    let absolute = i64::from(seconds).abs();
    if absolute != 0 && absolute % 60 == 0 {
        (absolute / 60, "min")
    } else {
        (absolute, "sec")
    }
}

/// `DvrPaddingFields::make()` without negative padding: its unit, then its amount.
fn padding_fields(field: &str) -> [Field; 2] {
    [
        Field::buttons(
            &format!("{field}_unit"),
            "Unit",
            vec![Choice::new("sec", "sec"), Choice::new("min", "min")],
        )
        .default("sec"),
        Field::number(&format!("{field}_amount"), "Amount", Some(0), None),
    ]
}

/// The tabs this user may see, in order.
pub(super) async fn tabs(user: &User, settings: &GeneralSettings) -> laravel::Result<Vec<FormTab>> {
    let mut tabs = Vec::new();
    if can_use_dvr(user) {
        tabs.push(dvr_tab(settings));
    }
    if user.has_permission("use_integrations") {
        tabs.push(
            FormTab::new(
                "requests",
                "Requests",
                vec![
                    FormSection::new(
                        Some("Content Requests"),
                        vec![Field::toggle("request_enabled", "Enable Content Requests").help("When enabled, guests on this playlist will see the Request Content page and can submit requests to your configured Sonarr/Radarr integrations.")],
                    )
                    .description("Allow guests to browse and request content from your Sonarr and Radarr servers on this playlist."),
                ],
            )
            .icon(Icon::SquarePlus),
        );
    }
    let integrations = aiostreams_integrations(user.id).await?;
    if !integrations.is_empty() {
        tabs.push(
            FormTab::new(
                "aiostreams",
                "AIOStreams",
                vec![
                    FormSection::new(
                        Some("AIOStreams Access"),
                        vec![
                            Field::select("aiostreams_integration_id", "AIOStreams Integration", integrations)
                                .placeholder("No AIOStreams access")
                                .help("Select which AIOStreams integration to expose on this playlist. Leave blank to disable AIOStreams for this playlist."),
                        ],
                    )
                    .description("Grant guests on this playlist access to an AIOStreams on-demand catalog. Guests authenticated via Playlist Auth also need AIOStreams enabled on their auth profile."),
                ],
            )
            .icon(Icon::Film),
        );
    }
    Ok(tabs)
}

fn dvr_tab(settings: &GeneralSettings) -> FormTab {
    let tmdb = if settings.string("tmdb_api_key").is_some_and(|key| !key.is_empty()) {
        Field::callout(
            "dvr_tmdb",
            Some("TMDB"),
            "TMDB API key configured in Settings",
            Tone::Success,
        )
    } else {
        Field::callout(
            "dvr_tmdb",
            Some("TMDB"),
            "No TMDB API key found. Configure it in Settings > TMDB to enable TMDB metadata lookups. TVMaze will be used as a fallback.",
            Tone::Warning,
        )
    };
    let [start_unit, start_amount] = padding_fields("dvr_default_start_early_seconds");
    let [end_unit, end_amount] = padding_fields("dvr_default_end_late_seconds");

    FormTab::new(
        "dvr",
        "DVR",
        vec![
            FormSection::new(
                Some("DVR Settings"),
                vec![
                    Field::toggle("dvr_enabled", "Enable DVR").help("When enabled, the EPG guide will show record buttons and the scheduler will process recording rules."),
                    Field::select(
                        "dvr_output_format",
                        "Output Format",
                        [
                            ("ts", "MPEG-TS (.ts) - fastest, direct segment join, no remuxing"),
                            ("mp4", "MP4 (.mp4) - best compatibility with media players"),
                            ("mkv", "MKV (.mkv) - flexible container, good player support"),
                        ]
                        .map(|(value, label)| (value.to_owned(), label.to_owned())),
                    )
                    .required()
                    .column_span(2)
                    .visible_when("dvr_enabled")
                    .help("Container format for the final recording file. All options use stream copy (no re-encoding) - only the container changes."),
                    Field::toggle("dvr_transcode_recordings", "Transcode Recordings")
                        .visible_when("dvr_enabled")
                        .column_span_full()
                        .help("Have the proxy deinterlace and transcode recordings to H.264/AAC while they record. Recommended for HDHomeRun / OTA sources so recordings play in a browser and take less disk space. Leave off for IPTV sources that are already H.264 (stream copy, no re-encoding)."),
                ],
            )
            .description("Configure digital video recording for this playlist. Enable DVR to schedule recordings from the EPG guide.")
            .columns(3),
            FormSection::new(
                Some("Recording Defaults"),
                vec![
                    Field::number("dvr_max_concurrent_recordings", "Max Concurrent Recordings", Some(1), Some(20))
                        .help("Maximum number of recordings that can run simultaneously for this playlist."),
                    Field::number("dvr_retention_days", "Retention (days)", Some(0), None)
                        .help("Automatically delete recordings older than this many days. Set to 0 to disable automatic deletion."),
                    Field::number("dvr_global_disk_quota_gb", "Disk Quota (GB)", Some(0), None)
                        .help("Maximum total disk usage for DVR recordings. Oldest recordings are deleted first when quota is exceeded. Set to 0 for no limit."),
                ],
            )
            .visible_when("dvr_enabled")
            .columns(3),
            FormSection::new(Some("Start Early"), vec![start_unit, start_amount])
                .visible_when("dvr_enabled")
                .columns(2),
            FormSection::new(Some("End Late"), vec![end_unit, end_amount])
                .visible_when("dvr_enabled")
                .columns(2),
            FormSection::new(
                Some("Metadata Enrichment"),
                vec![
                    Field::toggle("dvr_enable_metadata_enrichment", "Enable Metadata Enrichment").help("Automatically fetch metadata (artwork, descriptions, episode info) from TMDB and TVMaze after recording."),
                    tmdb.visible_when("dvr_enable_metadata_enrichment"),
                ],
            )
            .visible_when("dvr_enabled")
            .columns(2),
            FormSection::new(
                Some("Advanced DVR Settings"),
                vec![
                    Field::toggle("dvr_enable_comskip", "Enable Commercial Detection (Comskip)")
                        .link("Emby.ComSkipper", "https://github.com/BillOatmanWork/Emby.ComSkipper")
                        .column_span_full()
                        .help("Run comskip after recording to detect and mark commercials. Produces .edl files that Kodi, Jellyfin, and Emby can use for automatic commercial skipping (with the Emby.ComSkipper plugin for Emby)."),
                    Field::toggle("dvr_generate_nfo_files", "Generate NFO Files")
                        .column_span_full()
                        .help("Write Kodi/Jellyfin/Plex compatible .nfo metadata files alongside each recording (uses enriched TMDB/TVMaze metadata)."),
                    Field::toggle("dvr_include_disabled_channels", "Show Disabled Channels in Browse Shows")
                        .column_span_full()
                        .help("When enabled, Browse Shows will include content from channels that are disabled. Allows scheduling recordings for content on non-enabled channels."),
                ],
            )
            .visible_when("dvr_enabled"),
            FormSection::new(
                Some("Series Recording Defaults"),
                vec![
                    Field::select(
                        "dvr_default_series_mode",
                        "Record Episodes (Default)",
                        DVR_SERIES_MODES.map(|(value, label)| (value.to_owned(), label.to_owned())),
                    )
                    .required()
                    .help(r#"Default recording strategy for new series rules. "Unique by Season & Episode" avoids re-recording episodes you already have."#),
                    Field::number("dvr_default_series_keep_last", "Keep Last N Recordings (Default)", Some(1), None)
                        .placeholder("Keep all")
                        .help("Default number of recordings to keep per series. Leave blank to keep all recordings."),
                    Field::number("dvr_sports_dedup_days", "Sports Dedup Window (Days)", Some(0), None)
                        .placeholder("2")
                        .help("How many days a sports airing without season/episode data is treated as a replay of a recent game (skipped). A same-title airing beyond this window is a new event and is recorded. Blank uses the 2-day default."),
                ],
            )
            .description("Default settings applied when creating new series recording rules for this playlist. These can be overridden per-rule in the rule's advanced settings.")
            .visible_when("dvr_enabled")
            .columns(2),
        ],
    )
    .icon(Icon::Video)
}

/// The tabs' values (`fillDvrAndRequestFormData()`), and the AIOStreams integration picked.
pub(super) async fn values(
    owner: Owner,
    aiostreams_integration_id: Option<i64>,
) -> laravel::Result<Vec<(String, Value)>> {
    let mut values = Vec::new();
    let mut set = |name: &str, value: Value| values.push((name.to_owned(), value));
    let (start, end) = match owner.dvr().await? {
        Some(dvr) => {
            set("dvr_enabled", json!(dvr.enabled));
            set("dvr_output_format", json!(dvr.dvr_output_format));
            set("dvr_transcode_recordings", json!(dvr.transcode_recordings));
            set("dvr_max_concurrent_recordings", json!(dvr.max_concurrent_recordings));
            set("dvr_retention_days", json!(dvr.retention_days));
            set("dvr_global_disk_quota_gb", json!(dvr.global_disk_quota_gb));
            set("dvr_enable_metadata_enrichment", json!(dvr.enable_metadata_enrichment));
            set("dvr_generate_nfo_files", json!(dvr.generate_nfo_files));
            set("dvr_enable_comskip", json!(dvr.enable_comskip));
            set("dvr_include_disabled_channels", json!(dvr.include_disabled_channels));
            set(
                "dvr_default_series_mode",
                json!(dvr.default_series_mode.unwrap_or_else(|| "unique_se".to_owned())),
            );
            set("dvr_default_series_keep_last", json!(dvr.default_series_keep_last));
            set("dvr_sports_dedup_days", json!(dvr.sports_dedup_days));
            (dvr.default_start_early_seconds, dvr.default_end_late_seconds)
        }
        None => {
            set("dvr_enabled", json!(false));
            set("dvr_output_format", json!("ts"));
            set("dvr_transcode_recordings", json!(false));
            set("dvr_max_concurrent_recordings", json!(2));
            set("dvr_retention_days", json!(0));
            set("dvr_global_disk_quota_gb", json!(0));
            set("dvr_enable_metadata_enrichment", json!(true));
            set("dvr_generate_nfo_files", json!(false));
            set("dvr_enable_comskip", json!(false));
            set("dvr_include_disabled_channels", json!(false));
            set("dvr_default_series_mode", json!("unique_se"));
            set("dvr_default_series_keep_last", Value::Null);
            set("dvr_sports_dedup_days", Value::Null);
            // The padding fields' defaults
            (30, 60)
        }
    };
    for (field, seconds) in [
        ("dvr_default_start_early_seconds", start),
        ("dvr_default_end_late_seconds", end),
    ] {
        let (amount, unit) = padding(seconds);
        set(&format!("{field}_amount"), json!(amount));
        set(&format!("{field}_unit"), json!(unit));
    }
    set(
        "request_enabled",
        json!(owner.requests().await?.is_some_and(|requests| requests.enabled)),
    );
    set(
        "aiostreams_integration_id",
        json!(aiostreams_integration_id.map_or_else(String::new, |id| id.to_string())),
    );
    Ok(values)
}

/// The tabs' fields, each kept when its tab isn't drawn.
#[laravel::input]
#[validate(anyone)]
pub struct PlaylistTabsForm {
    dvr_enabled: Sometimes<bool>,
    #[validate(one_of("ts", "mp4", "mkv"), label = "Output Format")]
    dvr_output_format: Sometimes<String>,
    dvr_transcode_recordings: Sometimes<bool>,
    #[validate(min_value(1), max_value(20), label = "Max Concurrent Recordings")]
    dvr_max_concurrent_recordings: Sometimes<Option<i16>>,
    #[validate(min_value(0), label = "Retention (days)")]
    dvr_retention_days: Sometimes<Option<i16>>,
    #[validate(min_value(0), label = "Disk Quota (GB)")]
    dvr_global_disk_quota_gb: Sometimes<Option<i32>>,
    #[validate(one_of("sec", "min"), label = "Unit")]
    dvr_default_start_early_seconds_unit: Sometimes<String>,
    #[validate(min_value(0), label = "Amount")]
    dvr_default_start_early_seconds_amount: Sometimes<Option<i64>>,
    #[validate(one_of("sec", "min"), label = "Unit")]
    dvr_default_end_late_seconds_unit: Sometimes<String>,
    #[validate(min_value(0), label = "Amount")]
    dvr_default_end_late_seconds_amount: Sometimes<Option<i64>>,
    dvr_enable_metadata_enrichment: Sometimes<bool>,
    dvr_generate_nfo_files: Sometimes<bool>,
    dvr_enable_comskip: Sometimes<bool>,
    dvr_include_disabled_channels: Sometimes<bool>,
    #[validate(one_of("all", "new_flag", "unique_se"), label = "Record Episodes (Default)")]
    dvr_default_series_mode: Sometimes<String>,
    #[validate(min_value(1), label = "Keep Last N Recordings (Default)")]
    dvr_default_series_keep_last: Sometimes<Option<i16>>,
    #[validate(min_value(0), label = "Sports Dedup Window (Days)")]
    dvr_sports_dedup_days: Sometimes<Option<i16>>,
    request_enabled: Sometimes<bool>,
    aiostreams_integration_id: Sometimes<Option<String>>,
}

/// The most a default padding may be (`maxSeconds: 600`).
const MAX_PADDING_SECONDS: i64 = 600;

/// A padding's seconds from its amount and unit (`DvrPaddingFields::toSeconds()`): none without
/// an amount.
fn padding_seconds(amount: Option<i64>, unit: Option<&str>) -> Option<i64> {
    amount.map(|amount| amount * if unit == Some("min") { 60 } else { 1 })
}

impl PlaylistTabsForm {
    /// The checks the declared rules can't make: each padding at most 10 minutes, and the
    /// AIOStreams integration one the select offered. Returns the integration picked (none
    /// when its tab wasn't drawn).
    pub(super) async fn check(&self, user: &User) -> laravel::Result<Option<Option<i64>>> {
        let mut errors = InvalidInput::new();
        for (field, amount, unit) in [
            (
                "dvr_default_start_early_seconds",
                &self.dvr_default_start_early_seconds_amount,
                &self.dvr_default_start_early_seconds_unit,
            ),
            (
                "dvr_default_end_late_seconds",
                &self.dvr_default_end_late_seconds_amount,
                &self.dvr_default_end_late_seconds_unit,
            ),
        ] {
            let seconds = padding_seconds(amount.present().copied().flatten(), unit.present().map(String::as_str));
            if seconds.is_some_and(|seconds| seconds > MAX_PADDING_SECONDS) {
                errors.add(
                    format!("{field}_amount"),
                    lang::trans(
                        "The padding may not be greater than :max seconds.",
                        &[("max", &MAX_PADDING_SECONDS)],
                    ),
                );
            }
        }
        let integration = match &self.aiostreams_integration_id {
            Sometimes::Missing => None,
            Sometimes::Present(picked) => match picked.as_deref().filter(|id| !id.is_empty()) {
                None => Some(None),
                Some(picked) => {
                    let offered = aiostreams_integrations(user.id).await?;
                    if offered.iter().any(|(id, _)| id == picked) {
                        Some(picked.parse::<i64>().ok())
                    } else {
                        errors.add(
                            "aiostreams_integration_id".to_owned(),
                            lang::trans(
                                "The selected :attribute is invalid.",
                                &[("attribute", &lang::trans("AIOStreams Integration", &[]))],
                            ),
                        );
                        None
                    }
                }
            },
        };
        if !errors.is_empty() {
            return Err(errors.into());
        }
        Ok(integration)
    }

    /// `saveDvrAndRequestFormData()`: each settings row updated (or made) from its tab. A field
    /// the tab hid keeps its stored value, as the panel's raw state did.
    pub(super) async fn save(
        self,
        owner: Owner,
        owner_user_id: i64,
        user: &User,
        now: Timestamp,
    ) -> laravel::Result<()> {
        if let Sometimes::Present(enabled) = self.dvr_enabled
            && can_use_dvr(user)
        {
            let stored = owner.dvr().await?;
            let current = |pick: fn(&DvrSetting) -> Value, default: Value| stored.as_ref().map_or(default, pick);
            let or = |value: Option<Value>, pick: fn(&DvrSetting) -> Value, default: Value| {
                value.unwrap_or_else(|| current(pick, default))
            };
            let padding = |amount: Sometimes<Option<i64>>,
                           unit: Sometimes<String>,
                           pick: fn(&DvrSetting) -> i16,
                           default: i64| match amount {
                Sometimes::Present(amount) => {
                    padding_seconds(amount, unit.present().map(String::as_str)).unwrap_or(default)
                }
                Sometimes::Missing => stored.as_ref().map_or(default, |dvr| i64::from(pick(dvr))),
            };
            let start = padding(
                self.dvr_default_start_early_seconds_amount,
                self.dvr_default_start_early_seconds_unit,
                |dvr| dvr.default_start_early_seconds,
                30,
            );
            let end = padding(
                self.dvr_default_end_late_seconds_amount,
                self.dvr_default_end_late_seconds_unit,
                |dvr| dvr.default_end_late_seconds,
                60,
            );
            let keep_last = or(
                given(self.dvr_default_series_keep_last),
                |dvr| json!(dvr.default_series_keep_last),
                Value::Null,
            );
            let values = Values::new()
                .set("user_id", owner_user_id)
                .set("enabled", enabled)
                .set("use_proxy", true)
                .set(
                    "dvr_output_format",
                    or(
                        given(self.dvr_output_format),
                        |dvr| json!(dvr.dvr_output_format),
                        json!("ts"),
                    )
                    .as_str()
                    .unwrap_or("ts")
                    .to_owned(),
                )
                .set(
                    "transcode_recordings",
                    or(
                        given(self.dvr_transcode_recordings),
                        |dvr| json!(dvr.transcode_recordings),
                        json!(false),
                    )
                    .as_bool()
                    .unwrap_or(false),
                )
                .set(
                    "max_concurrent_recordings",
                    or(
                        given(self.dvr_max_concurrent_recordings),
                        |dvr| json!(dvr.max_concurrent_recordings),
                        json!(2),
                    )
                    .as_i64()
                    .unwrap_or(2),
                )
                .set("default_start_early_seconds", start)
                .set("default_end_late_seconds", end)
                .set(
                    "retention_days",
                    or(
                        given(self.dvr_retention_days),
                        |dvr| json!(dvr.retention_days),
                        json!(0),
                    )
                    .as_i64()
                    .unwrap_or(0),
                )
                .set(
                    "global_disk_quota_gb",
                    or(
                        given(self.dvr_global_disk_quota_gb),
                        |dvr| json!(dvr.global_disk_quota_gb),
                        json!(0),
                    )
                    .as_i64()
                    .unwrap_or(0),
                )
                .set(
                    "enable_metadata_enrichment",
                    or(
                        given(self.dvr_enable_metadata_enrichment),
                        |dvr| json!(dvr.enable_metadata_enrichment),
                        json!(true),
                    )
                    .as_bool()
                    .unwrap_or(true),
                )
                .set(
                    "generate_nfo_files",
                    or(
                        given(self.dvr_generate_nfo_files),
                        |dvr| json!(dvr.generate_nfo_files),
                        json!(false),
                    )
                    .as_bool()
                    .unwrap_or(false),
                )
                .set(
                    "enable_comskip",
                    or(
                        given(self.dvr_enable_comskip),
                        |dvr| json!(dvr.enable_comskip),
                        json!(false),
                    )
                    .as_bool()
                    .unwrap_or(false),
                )
                .set(
                    "include_disabled_channels",
                    or(
                        given(self.dvr_include_disabled_channels),
                        |dvr| json!(dvr.include_disabled_channels),
                        json!(false),
                    )
                    .as_bool()
                    .unwrap_or(false),
                )
                .set(
                    "default_series_mode",
                    or(
                        given(self.dvr_default_series_mode),
                        |dvr| json!(dvr.default_series_mode),
                        json!("unique_se"),
                    )
                    .as_str()
                    .unwrap_or("unique_se")
                    .to_owned(),
                )
                // Blank (or 0) keeps every recording
                .set("default_series_keep_last", keep_last.as_i64().filter(|keep| *keep > 0))
                .set(
                    "sports_dedup_days",
                    or(
                        given(self.dvr_sports_dedup_days),
                        |dvr| json!(dvr.sports_dedup_days),
                        Value::Null,
                    )
                    .as_i64()
                    .filter(|days| *days >= 0),
                );
            upsert("dvr_settings", stored.map(|dvr| dvr.id), owner, values, now).await?;
        }

        if let Sometimes::Present(enabled) = self.request_enabled
            && user.has_permission("use_integrations")
        {
            let stored = owner.requests().await?.map(|requests| requests.id);
            let values = Values::new().set("user_id", owner_user_id).set("enabled", enabled);
            upsert("playlist_request_settings", stored, owner, values, now).await?;
        }
        Ok(())
    }
}

/// A sent field's value, none when the form didn't send it.
fn given<T: serde::Serialize>(value: Sometimes<T>) -> Option<Value> {
    match value {
        Sometimes::Present(value) => Some(json!(value)),
        Sometimes::Missing => None,
    }
}

/// `updateOrCreate(ownerAttributes(), $values)`.
async fn upsert(table: &str, stored: Option<i64>, owner: Owner, values: Values, now: Timestamp) -> laravel::Result<()> {
    match stored {
        Some(id) => {
            db::table(table)
                .filter(col("id").eq(id))
                .update(values.set("updated_at", now))
                .await?;
        }
        None => {
            let mut values = values.set("created_at", now).set("updated_at", now);
            for (column, id) in owner.columns() {
                values = values.set(column, id);
            }
            db::table(table).insert(values).await?;
        }
    }
    Ok(())
}
