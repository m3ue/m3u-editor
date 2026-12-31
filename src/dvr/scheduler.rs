//! `DvrSchedulerService`'s rule matching: a series rule's upcoming airings in the guide, a
//! once rule's programme (or the current dummy EPG slot), or a manual rule's window, as
//! scheduled recordings. Run for a rule as soon as it is made (`scheduleRuleImmediately()`),
//! and for every enabled rule of the playlists an EPG refresh touched (`DvrDeepScan`). A
//! recording already due is started straight away (`StartDvrRecording`).

use laravel::db::{self, Builder, Condition, Values, col};
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::models::{DvrRecording, DvrRecordingRule, DvrSetting, EpgChannel, EpgProgramme};
use crate::playlist::output::channels;
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, hash, json as php};

/// `config('dvr.max_attempts_per_airing')`.
fn max_attempts_per_airing() -> i64 {
    crate::config::editor().max_attempts_per_airing()
}

/// The statuses that hold an airing (`Scheduled`, `Recording`, `PostProcessing`).
const ACTIVE: [&str; 3] = ["scheduled", "recording", "post_processing"];

/// The statuses that count against a concurrency limit (`Recording`, `PostProcessing`).
const RUNNING: [&str; 2] = ["recording", "post_processing"];

/// The statuses that mean an episode is had (active, completed or purged).
const HAD: [&str; 5] = ["scheduled", "recording", "post_processing", "completed", "purged"];

/// The channel columns `resolveStreamUrl()` reads.
const CHANNEL_COLUMNS: [&str; 8] = [
    "channels.id",
    "channels.url",
    "channels.url_custom",
    "channels.is_vod",
    "channels.user_id",
    "channels.playlist_id",
    "channels.custom_playlist_id",
    "channels.container_extension",
];

/// One scheduling run's clock and timezones.
pub struct Scheduler<'a> {
    /// `now()`.
    pub now: Timestamp,
    /// The app timezone (`config('app.timezone')`).
    pub timezone: TimeZone,
    pub settings: &'a GeneralSettings,
}

/// A guide programme a rule matched.
struct Programme {
    id: i64,
    epg_id: i64,
    channel: String,
    title: String,
    subtitle: Option<String>,
    description: Option<String>,
    category: Option<String>,
    episode_num: Option<String>,
    icon: Option<String>,
    rating: Option<String>,
    is_new: bool,
    start: Timestamp,
    end: Timestamp,
    season: Option<i16>,
    episode: Option<i16>,
}

/// The channel a recording streams from (`CHANNEL_COLUMNS`).
#[derive(db::FromRow)]
struct RecordedChannel {
    id: i64,
    url: Option<String>,
    url_custom: Option<String>,
    is_vod: Option<bool>,
    user_id: Option<i64>,
    playlist_id: Option<i64>,
    custom_playlist_id: Option<i64>,
    container_extension: Option<String>,
}

/// it would skip, by id.
#[derive(Debug, Default)]
pub struct DryRun {
    pub scheduled: Vec<i64>,
    pub skipped: Vec<i64>,
    /// `scheduled_keys`: the dedup keys of the programmes scheduled so far.
    keys: Vec<String>,
}

impl DryRun {
    /// `DvrRecordingRule::sportsAlreadyScheduled()`: an airing of this event already
    /// scheduled within the window (calendar days back) before this date.
    fn sports_already_scheduled(&self, key: &str, date: &str, window_days: i64) -> bool {
        if window_days == 0 {
            return self.keys.iter().any(|scheduled| *scheduled == format!("{key}|{date}|"));
        }
        let day = |text: &str| laravel::time::civil::Date::strptime("%Y-%m-%d", text).ok();
        let Some(airing) = day(date) else {
            return false;
        };
        let prefix = format!("{key}|");
        self.keys.iter().any(|scheduled| {
            let Some(rest) = scheduled.strip_prefix(&prefix) else {
                return false;
            };
            day(rest.trim_end_matches('|')).is_some_and(|scheduled| {
                let days = (airing - scheduled).get_days();
                scheduled <= airing && i64::from(days) <= window_days
            })
        })
    }
}

/// `SeriesKey::for()`.
pub fn series_key(setting_id: i64, title: &str) -> Option<String> {
    let normalized = crate::xtream::normalize_series_title(title);
    (!normalized.is_empty()).then(|| format!("setting:{setting_id}|title:{normalized}"))
}

impl Scheduler<'_> {
    /// A `timestamp with time zone` binding to the second, as `UtcDateTime::forQuery()`
    /// writes it.
    fn utc(at: Timestamp) -> Timestamp {
        app_time::to_second(at)
    }

    /// A Carbon binding for a plain `timestamp` column: its wall clock in the app timezone,
    /// to the second.
    fn wall(&self, at: Timestamp) -> DateTime {
        app_time::to_second(at)
            .to_zoned_datetime(self.timezone.clone())
            .datetime()
    }

    /// `scheduleRuleImmediately()`: the rule matched over the whole initial lookahead, so a new
    /// (or re-enabled) rule doesn't wait for the next deep scan. Failures are logged, never
    /// raised.
    pub async fn schedule_rule_immediately(&self, rule: &DvrRecordingRule) {
        let lookahead = crate::config::editor().initial_lookahead_days() * 1440;
        if let Err(error) = self.match_rule(rule, lookahead).await {
            tracing::error!("DVR: Failed to match rule {} immediately: {error}", rule.id);
        }
    }

    /// `matchAndSchedule()` / `matchAndScheduleForOwners()`: every enabled rule (of the given
    /// owners' DVR settings, when any are given) matched over the lookahead, highest priority
    /// first. One rule's failure is logged and the rest go on.
    pub async fn match_and_schedule(&self, lookahead_minutes: i64, owners: Option<&Owners>) -> laravel::Result<()> {
        let mut query = DvrRecordingRule::query().filter(col("enabled").eq(true));
        if let Some(owners) = owners {
            if owners.is_empty() {
                return Ok(());
            }
            let owned = [
                ("playlist_id", &owners.playlist_ids),
                ("custom_playlist_id", &owners.custom_playlist_ids),
                ("merged_playlist_id", &owners.merged_playlist_ids),
            ]
            .into_iter()
            .filter(|(_, ids)| !ids.is_empty())
            .map(|(column, ids)| col(column).is_in(ids.clone()))
            .reduce(|owned, condition| owned | condition)
            .expect("an owner");
            let settings = db::table("dvr_settings").select(["id"]).filter(owned);
            query = query.filter(col("dvr_setting_id").is_in(settings));
        }
        let rules = query
            .order_by(col("priority").desc())
            .order_by(col("id").asc())
            .get()
            .await?;
        for rule in &rules {
            if let Err(error) = self.match_rule(rule, lookahead_minutes).await {
                tracing::error!("DVR: Failed to match rule {}: {error}", rule.id);
            }
        }
        Ok(())
    }

    /// `matchRule()`: the rule matched by its type.
    async fn match_rule(&self, rule: &DvrRecordingRule, lookahead_minutes: i64) -> laravel::Result<()> {
        match rule.r#type.as_str() {
            "series" => self.match_series(rule, lookahead_minutes, None).await,
            "once" => self.match_once_rule(rule, lookahead_minutes).await,
            "manual" => self.match_manual_rule(rule).await,
            _ => Ok(()),
        }
    }

    async fn setting(rule: &DvrRecordingRule) -> laravel::Result<Option<DvrSetting>> {
        DvrSetting::query().find(rule.dvr_setting_id).await
    }

    /// `owner()`: the setting's playlist, else custom playlist, else merged playlist.
    pub(crate) async fn owner(setting: &DvrSetting) -> laravel::Result<Option<Playlist>> {
        for (kind, id) in [
            (Kind::Standard, setting.playlist_id),
            (Kind::Custom, setting.custom_playlist_id),
            (Kind::Merged, setting.merged_playlist_id),
        ] {
            if let Some(id) = id
                && let Some(playlist) = output::find(kind, id).await?
            {
                return Ok(Some(playlist));
            }
        }
        Ok(None)
    }

    /// The playlist of the guest who made the rule, when it serves only some channels.
    async fn guest_limit(rule: &DvrRecordingRule) -> laravel::Result<Option<Playlist>> {
        let Some(auth_id) = rule.playlist_auth_id else {
            return Ok(None);
        };
        let assigned = crate::xtream::login::assigned_playlist(auth_id).await?;
        Ok(assigned.filter(|playlist| crate::xtream::features::limited_playlist(playlist).is_some()))
    }

    /// `matchSeriesRuleDryRun()`: the programmes a (possibly unsaved) series rule would
    /// schedule within the lookahead, and those it would skip as already had, creating
    /// nothing.
    pub async fn match_series_rule_dry_run(
        &self,
        rule: &DvrRecordingRule,
        lookahead_minutes: i64,
    ) -> laravel::Result<DryRun> {
        let mut dry_run = DryRun::default();
        self.match_series(rule, lookahead_minutes, Some(&mut dry_run)).await?;
        Ok(dry_run)
    }

    /// `matchSeriesRule()`.
    async fn match_series(
        &self,
        rule: &DvrRecordingRule,
        lookahead_minutes: i64,
        mut dry_run: Option<&mut DryRun>,
    ) -> laravel::Result<()> {
        let Some(title) = rule
            .series_title
            .clone()
            .filter(|title| !crate::support::strings::falsy(title))
        else {
            return Ok(());
        };
        let Some(setting) = Self::setting(rule).await? else {
            return Err(laravel::Error::msg("the rule's DVR setting is missing"));
        };
        let owner = Self::owner(&setting).await?;
        let Some(scope) = self.series_scope(rule, owner.as_ref()).await? else {
            tracing::warn!(rule_id = rule.id, series_title = %title, "DVR: Series rule has no EPG channel scope - skipping");
            return Ok(());
        };
        if !scope.exists().await? {
            tracing::warn!(rule_id = rule.id, series_title = %title, "DVR: Series rule has no EPG channel scope - skipping");
            return Ok(());
        }

        let lookahead = Timestamp::from_second(self.now.as_second() + lookahead_minutes * 60).unwrap_or(self.now);
        let scoped_channel = db::table("epg_channels").filter(
            col("epg_channels.epg_id").eq(col("epg_programmes.epg_id"))
                & col("epg_channels.channel_id").eq(col("epg_programmes.epg_channel_id"))
                & scope.condition("epg_channels.id").await?,
        );
        let user_epgs = db::table("epgs")
            .select(["id"])
            .filter(col("user_id").eq(setting.user_id));
        let title_match = match rule.match_mode.as_str() {
            "tmdb" => {
                let Some(tmdb_id) = rule.tmdb_id.clone().filter(|id| !crate::support::strings::falsy(id)) else {
                    return Ok(());
                };
                col("tmdb_id").eq(tmdb_id)
            }
            mode => {
                // `lower(title)` on both sides, as the editor's `whereRaw()` matches it
                let lowered = || db::expr(db::raw!("lower(title)"));
                // `addcslashes($title, '\\%_')`: the title matched literally
                let escaped = title.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                match mode {
                    "exact" => {
                        let title = title.clone();
                        lowered().eq(db::raw!("lower({title})"))
                    }
                    "starts_with" => {
                        let pattern = format!("{escaped}%");
                        lowered().like_case_sensitive(db::raw!("lower({pattern})"))
                    }
                    _ => {
                        let pattern = format!("%{escaped}%");
                        lowered().like_case_sensitive(db::raw!("lower({pattern})"))
                    }
                }
            }
        };
        let programmes = EpgProgramme::query()
            .filter(db::exists(scoped_channel))
            .filter(col("epg_id").is_in(user_epgs))
            .filter(col("end_time").gt(self.wall(self.now)) & col("start_time").le(self.wall(lookahead)))
            .filter(title_match)
            .when(rule.series_mode == "new_flag", |query| {
                query.filter(col("is_new").eq(true))
            })
            .order_by(col("start_time").asc())
            .get()
            .await?
            .into_iter()
            .filter_map(|row| self.programme(row))
            .collect::<Vec<_>>();

        let window_days = rule
            .sports_dedup_days
            .map(|days| i64::from(days).max(0))
            .unwrap_or_else(|| setting.sports_dedup_days.map_or(2, |days| i64::from(days).max(0)));
        for programme in &programmes {
            let has_season_episode = programme.season.is_some() && programme.episode.is_some();
            let key = if rule.series_mode == "all" {
                None
            } else if has_season_episode {
                series_key(setting.id, &title)
            } else {
                series_key(setting.id, &programme.title)
            };
            let already = match &key {
                None => false,
                Some(key) if has_season_episode => self.already_have_episode(key, programme).await?,
                Some(key) => self.already_have_on_date(key, programme.start, window_days).await?,
            };
            let date = programme
                .start
                .to_zoned_datetime(self.timezone.clone())
                .strftime("%Y-%m-%d")
                .to_string();
            let dedup_key = format!(
                "{}|{}",
                key.as_deref().unwrap_or(""),
                if has_season_episode {
                    format!(
                        "{}|{}",
                        programme.season.unwrap_or_default(),
                        programme.episode.unwrap_or_default()
                    )
                } else {
                    format!("{date}|")
                }
            );
            let already_scheduled = match (&dry_run, &key) {
                (Some(dry_run), Some(key)) if has_season_episode => dry_run.keys.contains(&dedup_key),
                (Some(dry_run), Some(key)) => dry_run.sports_already_scheduled(key, &date, window_days),
                _ => false,
            };
            match dry_run.as_deref_mut() {
                Some(dry_run) if already || already_scheduled => dry_run.skipped.push(programme.id),
                Some(dry_run) => {
                    dry_run.scheduled.push(programme.id);
                    dry_run.keys.push(dedup_key);
                }
                None if already => {}
                None => {
                    self.schedule_programme(rule, &setting, owner.as_ref(), programme)
                        .await?
                }
            }
        }
        Ok(())
    }

    /// A guide row in the app timezone (none without an end, which PHP's Carbon comparisons
    /// need).
    fn programme(&self, row: EpgProgramme) -> Option<Programme> {
        let local = |at: Timestamp| app_time::from_wall_clock(at, &self.timezone);
        Some(Programme {
            id: row.id,
            epg_id: row.epg_id,
            channel: row.epg_channel_id,
            title: row.title,
            subtitle: row.subtitle,
            description: row.description,
            category: row.category,
            episode_num: row.episode_num,
            icon: row.icon,
            rating: row.rating,
            is_new: row.is_new,
            start: local(row.start_time),
            end: local(row.end_time?),
            season: row.season,
            episode: row.episode,
        })
    }

    /// `resolveSeriesEpgScope()`: the EPG channels a series rule matches on.
    async fn series_scope(&self, rule: &DvrRecordingRule, owner: Option<&Playlist>) -> laravel::Result<Option<Scope>> {
        if let Some(epg_channel_id) = rule.epg_channel_id {
            let found = EpgChannel::query()
                .filter(col("id").eq(epg_channel_id))
                .exists()
                .await?;
            return Ok(found.then_some(Scope::Ids(vec![epg_channel_id])));
        }
        let pinned = rule.channel_id.or(rule.source_channel_id);
        let Some(owner) = owner.cloned() else {
            return Ok(None);
        };
        match pinned {
            Some(channel_id) => {
                let names = db::table("channels")
                    .select(["title", "name"])
                    .filter(col("channels.id").eq(channel_id) & col("channels.is_aio_failover_clone").eq(false))
                    .first::<(Option<String>, Option<String>)>()
                    .await?;
                let Some((title, name)) = names else {
                    return Ok(None);
                };
                let label = title
                    .filter(|title| !crate::support::strings::falsy(title))
                    .or(name)
                    .unwrap_or_default();
                Ok(Some(Scope::Owner {
                    limit: None,
                    owner: Box::new(owner),
                    label: Some(label),
                }))
            }
            None => Ok(Some(Scope::Owner {
                limit: Self::guest_limit(rule).await?.map(Box::new),
                owner: Box::new(owner),
                label: None,
            })),
        }
    }

    /// `alreadyHaveEpisode()` with a season and episode.
    async fn already_have_episode(&self, key: &str, programme: &Programme) -> laravel::Result<bool> {
        DvrRecording::query()
            .filter(
                col("series_key").eq(key)
                    & col("season").eq(programme.season.unwrap_or_default())
                    & col("episode").eq(programme.episode.unwrap_or_default())
                    & col("status").is_in(HAD),
            )
            .exists()
            .await
    }

    /// `alreadyHaveEpisodeOnDate()`: had within the window (calendar days back in the app
    /// timezone) before the airing.
    async fn already_have_on_date(&self, key: &str, date: Timestamp, window_days: i64) -> laravel::Result<bool> {
        let from = date
            .to_zoned_datetime(self.timezone.clone())
            .checked_sub(laravel::time::Span::new().days(window_days))
            .map_or(date, |from| from.timestamp());
        DvrRecording::query()
            .filter(
                col("series_key").eq(key)
                    & col("scheduled_start").between(Self::utc(from), Self::utc(date))
                    & col("status").is_in(HAD),
            )
            .exists()
            .await
    }

    async fn at_capacity(setting: &DvrSetting) -> laravel::Result<bool> {
        at_capacity(setting, 0).await
    }

    async fn guest_at_limit(rule: &DvrRecordingRule) -> laravel::Result<bool> {
        match rule.playlist_auth_id {
            Some(auth_id) => guest_at_limit(auth_id, 0).await,
            None => Ok(false),
        }
    }

    /// `buildProgrammeUid()`.
    fn programme_uid(programme: &Programme) -> String {
        hash::md5(&format!(
            "{}|{}|{}|{}",
            programme.channel,
            programme.title,
            programme.season.map(|season| season.to_string()).unwrap_or_default(),
            programme.episode.map(|episode| episode.to_string()).unwrap_or_default(),
        ))
    }

    /// The airing identity every dedup check shares: the programme uid, or for older rows
    /// the programme start on the same guide channel; then the series key (or the rule for
    /// keyless rows), else the DVR setting.
    fn same_airing(
        programme: &Programme,
        uid: &str,
        key: Option<&str>,
        rule: &DvrRecordingRule,
        setting: &DvrSetting,
    ) -> Condition {
        let airing = col("programme_uid").eq(uid)
            | (col("programme_uid").is_null()
                & col("programme_start").eq(Self::utc(programme.start))
                & col("epg_programme_data->epg_channel_id").eq(programme.channel.as_str()));
        let owner = match key {
            Some(key) => {
                col("series_key").eq(key) | (col("series_key").is_null() & col("dvr_recording_rule_id").eq(rule.id))
            }
            None => col("dvr_setting_id").eq(setting.id),
        };
        airing & owner
    }

    /// `createScheduledRecordingFromProgramme()`.
    async fn schedule_programme(
        &self,
        rule: &DvrRecordingRule,
        setting: &DvrSetting,
        owner: Option<&Playlist>,
        programme: &Programme,
    ) -> laravel::Result<()> {
        if !setting.enabled || Self::at_capacity(setting).await? || Self::guest_at_limit(rule).await? {
            return Ok(());
        }
        let key = series_key(setting.id, &programme.title);
        let normalized = crate::xtream::normalize_series_title(&programme.title);
        let uid = Self::programme_uid(programme);
        let same_airing =
            || DvrRecording::query().filter(Self::same_airing(programme, &uid, key.as_deref(), rule, setting));
        let failed = || {
            same_airing().filter(
                col("status").eq("failed")
                    & col("user_cancelled").eq(false)
                    & col("scheduled_end").gt(Self::utc(self.now)),
            )
        };

        // A failed recording of this airing with attempts left is retried in place
        let retriable = failed()
            .filter(col("attempt_count").lt(max_attempts_per_airing()))
            .value(DvrRecording::id)
            .await?;
        if let Some(id) = retriable {
            self.update_status(id, "scheduled", true).await?;
            if programme.start <= self.now {
                start_recording(id).await?;
            }
            return Ok(());
        }
        if failed()
            .filter(col("attempt_count").ge(max_attempts_per_airing()))
            .exists()
            .await?
            || same_airing().filter(col("status").is_in(ACTIVE)).exists().await?
            || same_airing().filter(col("user_cancelled").eq(true)).exists().await?
        {
            return Ok(());
        }

        let start_early = rule
            .start_early_seconds
            .map_or(i64::from(setting.default_start_early_seconds), i64::from);
        let end_late = rule
            .end_late_seconds
            .map_or(i64::from(setting.default_end_late_seconds), i64::from);
        let scheduled_start =
            Timestamp::from_second(programme.start.as_second() - start_early).unwrap_or(programme.start);
        let scheduled_end = Timestamp::from_second(programme.end.as_second() + end_late).unwrap_or(programme.end);
        if scheduled_end <= scheduled_start {
            return Ok(());
        }
        let (stream_url, channel_id) = self.stream_url(rule, setting, owner, Some(programme)).await?;
        let programme_data = json!({
            "epg_id": programme.epg_id,
            "epg_channel_id": programme.channel,
            "episode_num": programme.episode_num,
            "category": programme.category,
            "icon": programme.icon,
            "rating": programme.rating,
            "is_new": programme.is_new,
        });
        let recording = NewRecording {
            setting,
            rule,
            channel_id: channel_id.or(rule.channel_id),
            title: programme.title.clone(),
            series_key: key.clone(),
            normalized_title: (!crate::support::strings::falsy(&normalized)).then_some(normalized),
            scheduled_start,
            scheduled_end,
            programme_start: programme.start,
            programme_end: programme.end,
            stream_url,
            from_programme: Some(FromProgramme {
                subtitle: programme.subtitle.clone(),
                description: programme.description.clone(),
                season: programme.season,
                episode: programme.episode,
                programme_uid: uid.clone(),
                epg_programme_data: programme_data,
            }),
        };
        let same_airing = Self::same_airing(programme, &uid, key.as_deref(), rule, setting);
        if let Some(id) = self.create_recording(recording, same_airing).await?
            && scheduled_start <= self.now
        {
            start_recording(id).await?;
        }
        Ok(())
    }

    /// `matchOnceRule()`: the rule's programme scheduled as soon as the rule exists, unless it
    /// already finished airing (the lookahead doesn't apply to a known air time). A rule whose
    /// programme an EPG refresh replaced is disabled; one without a programme records the
    /// current dummy EPG slot.
    async fn match_once_rule(&self, rule: &DvrRecordingRule, lookahead_minutes: i64) -> laravel::Result<()> {
        let Some(programme_id) = rule
            .programme_id
            .clone()
            .filter(|id| !crate::support::strings::falsy(id))
        else {
            return self.match_once_rule_via_dummy_epg(rule, lookahead_minutes).await;
        };
        let id = programme_id
            .parse::<i64>()
            .map_err(|_| laravel::Error::msg(format!("invalid programme id {programme_id}")))?;
        let Some(row) = EpgProgramme::query().find(id).await? else {
            tracing::warn!(
                "DVR ONCE rule {}: programme_id {programme_id} not found - disabling rule",
                rule.id
            );
            return self.disable(rule).await;
        };
        let Some(programme) = self.programme(row) else {
            return Ok(());
        };
        if programme.end <= self.now {
            return Ok(());
        }
        // `createScheduledRecordingFromProgramme()`'s setting check
        let Some(setting) = Self::setting(rule).await? else {
            return Ok(());
        };
        if !setting.enabled {
            return Ok(());
        }
        let owner = Self::owner(&setting).await?;
        self.schedule_programme(rule, &setting, owner.as_ref(), &programme)
            .await
    }

    /// `matchOnceRuleViaDummyEpg()`: the dummy EPG slot airing now (or starting within the
    /// lookahead) on the rule's channel, then the rule disabled so only that slot records.
    /// Slots are `dummy_epg_length` minutes from midnight in the app timezone.
    async fn match_once_rule_via_dummy_epg(
        &self,
        rule: &DvrRecordingRule,
        lookahead_minutes: i64,
    ) -> laravel::Result<()> {
        let Some(setting) = Self::setting(rule).await? else {
            return Ok(());
        };
        if !setting.enabled {
            return Ok(());
        }
        let Some(channel_id) = rule.channel_id else {
            return Ok(());
        };
        let playlist = match setting.playlist_id {
            Some(id) => {
                db::table("playlists")
                    .select(["dummy_epg", "dummy_epg_length"])
                    .filter(col("id").eq(id))
                    .first::<(bool, Option<String>)>()
                    .await?
            }
            None => None,
        };
        let Some((true, length)) = playlist else {
            return Ok(());
        };
        let length = length.as_deref().map_or(120, crate::support::numbers::int);
        if length == 0 {
            return Err(laravel::Error::msg("Division by zero"));
        }
        let Some((slot_start, slot_end)) = dummy_slot(self.now, &self.timezone, length) else {
            return Ok(());
        };
        let lookahead = self.now.as_second() + lookahead_minutes * 60;
        let airing = slot_start <= self.now && slot_end > self.now;
        let upcoming = slot_start > self.now && slot_start.as_second() <= lookahead;
        if !airing && !upcoming {
            return Ok(());
        }
        if Self::at_capacity(&setting).await? || Self::guest_at_limit(rule).await? {
            return Ok(());
        }
        let title = db::table("channels")
            .select(["title_custom", "title"])
            .filter(col("id").eq(channel_id) & col("is_aio_failover_clone").eq(false))
            .first::<(Option<String>, Option<String>)>()
            .await?
            .map_or_else(
                || "Recording".into(),
                |(custom, title)| custom.or(title).unwrap_or_else(|| "Recording".into()),
            );
        let key = series_key(setting.id, &title).unwrap_or_else(|| format!("setting:{}|rule:{}", setting.id, rule.id));
        let normalized = crate::xtream::normalize_series_title(&title);
        let same_slot = || col("series_key").eq(key.as_str()) & col("programme_start").eq(Self::utc(slot_start));
        let scheduled = DvrRecording::query()
            .filter(same_slot() & col("status").is_in(ACTIVE))
            .exists()
            .await?;
        if scheduled {
            return Ok(());
        }
        let (start_early, end_late) = Self::padding(rule, &setting);
        let scheduled_start = Timestamp::from_second(slot_start.as_second() - start_early).unwrap_or(slot_start);
        let scheduled_end = Timestamp::from_second(slot_end.as_second() + end_late).unwrap_or(slot_end);
        if scheduled_end <= scheduled_start {
            return Ok(());
        }
        let owner = Self::owner(&setting).await?;
        let (stream_url, _) = self.stream_url(rule, &setting, owner.as_ref(), None).await?;
        let recording = NewRecording {
            setting: &setting,
            rule,
            channel_id: rule.channel_id,
            title: title.clone(),
            series_key: Some(key.clone()),
            normalized_title: (!crate::support::strings::falsy(&normalized)).then_some(normalized),
            scheduled_start,
            scheduled_end,
            programme_start: slot_start,
            programme_end: slot_end,
            stream_url,
            from_programme: None,
        };
        if self.create_recording(recording, same_slot()).await?.is_none() {
            return Ok(());
        }
        // "Once" means this slot, then stop
        self.disable(rule).await?;
        tracing::info!(
            rule_id = rule.id,
            slot_start = %slot_start,
            slot_end = %slot_end,
            "DVR: Scheduled once recording via dummy EPG for '{title}'"
        );
        Ok(())
    }

    /// `$rule->update(['enabled' => false])`.
    async fn disable(&self, rule: &DvrRecordingRule) -> laravel::Result<()> {
        DvrRecordingRule::query()
            .filter(col("id").eq(rule.id))
            .update_values(
                Values::new()
                    .set("enabled", false)
                    .set("updated_at", self.wall(self.now)),
            )
            .await?;
        Ok(())
    }

    /// `resolveStartEarlySeconds()` and `resolveEndLateSeconds()`: the rule's padding, else the
    /// setting's default.
    fn padding(rule: &DvrRecordingRule, setting: &DvrSetting) -> (i64, i64) {
        (
            rule.start_early_seconds
                .map_or(i64::from(setting.default_start_early_seconds), i64::from),
            rule.end_late_seconds
                .map_or(i64::from(setting.default_end_late_seconds), i64::from),
        )
    }

    /// `matchManualRule()`: the rule's window as one recording.
    async fn match_manual_rule(&self, rule: &DvrRecordingRule) -> laravel::Result<()> {
        let (Some(manual_start), Some(manual_end)) = (rule.manual_start, rule.manual_end) else {
            return Ok(());
        };
        if manual_end <= self.now {
            return Ok(());
        }
        let Some(setting) = Self::setting(rule).await? else {
            return Ok(());
        };
        if !setting.enabled || Self::at_capacity(&setting).await? || Self::guest_at_limit(rule).await? {
            return Ok(());
        }
        // The rule's title, else the channel's display name
        let title = match rule
            .series_title
            .clone()
            .filter(|title| !crate::support::strings::falsy(title))
        {
            Some(title) => title,
            None => match rule.channel_id {
                Some(channel_id) => db::table("channels")
                    .select(["title_custom", "title"])
                    .filter(col("id").eq(channel_id) & col("is_aio_failover_clone").eq(false))
                    .first::<(Option<String>, Option<String>)>()
                    .await?
                    .and_then(|(custom, title)| custom.or(title))
                    .unwrap_or_else(|| "Manual Recording".into()),
                None => "Manual Recording".into(),
            },
        };
        let key = series_key(setting.id, &title).unwrap_or_else(|| format!("setting:{}|rule:{}", setting.id, rule.id));
        let normalized = crate::xtream::normalize_series_title(&title);
        let same_slot = || col("series_key").eq(key.as_str()) & col("programme_start").eq(Self::utc(manual_start));
        let scheduled = DvrRecording::query()
            .filter(same_slot() & col("status").is_in(ACTIVE))
            .exists()
            .await?;
        if scheduled {
            return Ok(());
        }
        let start_early = rule
            .start_early_seconds
            .map_or(i64::from(setting.default_start_early_seconds), i64::from);
        let end_late = rule
            .end_late_seconds
            .map_or(i64::from(setting.default_end_late_seconds), i64::from);
        let scheduled_start = Timestamp::from_second(manual_start.as_second() - start_early).unwrap_or(manual_start);
        let scheduled_end = Timestamp::from_second(manual_end.as_second() + end_late).unwrap_or(manual_end);
        if scheduled_end <= scheduled_start {
            return Ok(());
        }
        let owner = Self::owner(&setting).await?;
        let (stream_url, _) = self.stream_url(rule, &setting, owner.as_ref(), None).await?;
        let recording = NewRecording {
            setting: &setting,
            rule,
            channel_id: rule.channel_id,
            title,
            series_key: Some(key.clone()),
            normalized_title: (!crate::support::strings::falsy(&normalized)).then_some(normalized),
            scheduled_start,
            scheduled_end,
            programme_start: manual_start,
            programme_end: manual_end,
            stream_url,
            from_programme: None,
        };
        if let Some(id) = self.create_recording(recording, same_slot()).await?
            && scheduled_start <= self.now
        {
            start_recording(id).await?;
        }
        Ok(())
    }

    /// `resolveStreamUrl()`: the channel to record (the rule's, its source channel, or the
    /// programme's guide channel among the owner's) and its URL, through the proxy when the
    /// setting and its playlist both proxy.
    async fn stream_url(
        &self,
        rule: &DvrRecordingRule,
        setting: &DvrSetting,
        owner: Option<&Playlist>,
        programme: Option<&Programme>,
    ) -> laravel::Result<(Option<String>, Option<i64>)> {
        let channel = if let Some(id) = rule.channel_id.or(rule.source_channel_id) {
            db::table("channels")
                .select(CHANNEL_COLUMNS)
                .filter(col("id").eq(id) & col("is_aio_failover_clone").eq(false))
                .first::<RecordedChannel>()
                .await?
        } else if let (Some(programme), Some(owner)) = (programme, owner) {
            if crate::support::strings::falsy(&programme.channel) {
                None
            } else {
                let limit = Self::guest_limit(rule).await?;
                Self::channel_for_programme(owner, limit.as_ref(), programme.epg_id, &programme.channel).await?
            }
        } else {
            None
        };
        let Some(channel) = channel else {
            return Ok((None, None));
        };
        let proxied = match setting.playlist_id {
            Some(playlist_id) if setting.use_proxy => db::table("playlists")
                .filter(col("id").eq(playlist_id))
                .value::<Value>("proxy_options")
                .await?
                .is_some_and(|options| php::truthy(&options["enabled"])),
            _ => false,
        };
        if proxied {
            let row = json!({
                "id": channel.id,
                "url": channel.url,
                "url_custom": channel.url_custom,
                "container_extension": channel.container_extension,
                "user_id": channel.user_id,
                "playlist_id": channel.playlist_id,
                "custom_playlist_id": channel.custom_playlist_id,
                "is_vod": channel.is_vod,
            });
            let Value::Object(row) = row else {
                unreachable!("json! builds an object")
            };
            let wall = app_time::to_second(app_time::wall_clock(self.now, &self.timezone));
            let proxy_url = crate::xtream::channel_proxy_url(self.settings, &self.timezone, wall, &row).await?;
            return Ok((
                proxy_url.filter(|url| !url.is_empty()).or(channel.url),
                Some(channel.id),
            ));
        }
        Ok((channel.url, Some(channel.id)))
    }

    /// `EpgProgrammeChannelResolver::channelForProgramme()`: the owner's channel mapped to the
    /// programme's guide channel (enabled first), else one whose stream id is that channel.
    async fn channel_for_programme(
        owner: &Playlist,
        limit: Option<&Playlist>,
        epg_id: i64,
        guide_channel: &str,
    ) -> laravel::Result<Option<RecordedChannel>> {
        let mapped = db::table("epg_channels")
            .select(["id"])
            .filter(col("epg_id").eq(epg_id) & col("channel_id").eq(guide_channel));
        for condition in [col("epg_channel_id").is_in(mapped), col("stream_id").eq(guide_channel)] {
            let channel = db::table("channels")
                .select(CHANNEL_COLUMNS)
                .filter(col("id").is_in(reachable_channels(owner, limit).await?))
                .filter(condition)
                .filter(col("channels.is_aio_failover_clone").eq(false))
                .order_by(col("enabled").desc())
                .first::<RecordedChannel>()
                .await?;
            if channel.is_some() {
                return Ok(channel);
            }
        }
        Ok(None)
    }

    /// A status change Eloquent saves (`update()`), with the `updated` hook's broadcast.
    async fn update_status(&self, id: i64, status: &str, clear_error: bool) -> laravel::Result<()> {
        let mut changes = Values::new().set("status", status);
        if clear_error {
            changes = changes.set("error_message", None::<String>);
        }
        DvrRecording::query()
            .filter(col("id").eq(id))
            .update_values(changes.set("updated_at", self.wall(self.now)))
            .await?;
        super::events::broadcast_status(id, None, &self.timezone).await;
        Ok(())
    }

    /// `DvrRecording::create()`: a fresh uuid, then the `created` hook's broadcast. `None` when an
    /// active recording of the `same` airing exists: another run (a second tab, or the deep scan)
    /// may have scheduled it since the caller looked, so the setting's row is locked to look again.
    async fn create_recording(&self, recording: NewRecording<'_>, same: Condition) -> laravel::Result<Option<i64>> {
        let setting_id = recording.setting.id;
        let wall = self.wall(self.now);
        let mut row = Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", recording.setting.user_id)
            .set("dvr_setting_id", recording.setting.id)
            .set("dvr_recording_rule_id", recording.rule.id)
            .set("playlist_auth_id", recording.rule.playlist_auth_id)
            .set("channel_id", recording.channel_id)
            .set("status", "scheduled")
            .set("title", recording.title)
            .set("series_key", recording.series_key)
            .set("normalized_title", recording.normalized_title)
            .set("scheduled_start", Self::utc(recording.scheduled_start))
            .set("scheduled_end", Self::utc(recording.scheduled_end))
            .set("programme_start", Self::utc(recording.programme_start))
            .set("programme_end", Self::utc(recording.programme_end))
            .set("stream_url", recording.stream_url);
        // A manual window leaves these to their column defaults
        if let Some(programme) = recording.from_programme {
            // The `array` cast writes `json_encode()`'s text (escaped slashes and unicode)
            // into a `json` column, which keeps it verbatim
            let data = php::json_encode_ascii(&programme.epg_programme_data);
            row = row
                .set("subtitle", programme.subtitle)
                .set("description", programme.description)
                .set("season", programme.season)
                .set("episode", programme.episode)
                .set("attempt_count", 1)
                .set("programme_uid", programme.programme_uid)
                .set("epg_programme_data", db::raw!("cast({data} as json)"));
        }
        // The model maps only the columns the worker reads, so the insert names the table
        let row = row.set("updated_at", wall).set("created_at", wall);
        let id: Option<i64> = db::transaction(async |_| {
            let _: Vec<i64> = db::table("dvr_settings")
                .filter(col("id").eq(setting_id))
                .lock_for_update()
                .pluck("id")
                .await?;
            let scheduled = DvrRecording::query()
                .filter(same.clone() & col("status").is_in(ACTIVE))
                .exists()
                .await?;
            if scheduled {
                return Ok::<_, laravel::Error>(None);
            }
            let id = db::table("dvr_recordings").insert_get_id(row.clone(), "id").await?;
            Ok(Some(id))
        })
        .await?;
        if let Some(id) = id {
            super::events::broadcast_status(id, None, &self.timezone).await;
        }
        Ok(id)
    }
}

/// A recording the scheduler creates (`DvrRecording::create()`'s attributes).
struct NewRecording<'a> {
    setting: &'a DvrSetting,
    rule: &'a DvrRecordingRule,
    channel_id: Option<i64>,
    title: String,
    series_key: Option<String>,
    normalized_title: Option<String>,
    scheduled_start: Timestamp,
    scheduled_end: Timestamp,
    programme_start: Timestamp,
    programme_end: Timestamp,
    stream_url: Option<String>,
    /// The guide attributes a programme's recording adds.
    from_programme: Option<FromProgramme>,
}

/// The attributes `createScheduledRecordingFromProgramme()` adds to a recording.
struct FromProgramme {
    subtitle: Option<String>,
    description: Option<String>,
    season: Option<i16>,
    episode: Option<i16>,
    programme_uid: String,
    epg_programme_data: Value,
}

/// A series rule's EPG channel scope (`resolveSeriesEpgScope()`'s ids or subquery).
enum Scope {
    Ids(Vec<i64>),
    /// The owner's EPG-mapped channels, those sharing a pinned channel's label when given.
    Owner {
        owner: Box<Playlist>,
        /// The playlist that limits a guest's rule to the channels it serves.
        limit: Option<Box<Playlist>>,
        label: Option<String>,
    },
}

impl Scope {
    /// The owner's mapped channels' `epg_channel_id`s.
    async fn owner_query(owner: &Playlist, limit: Option<&Playlist>, label: Option<&str>) -> laravel::Result<Builder> {
        let owned = reachable_channels(owner, limit).await?;
        Ok(db::table("channels")
            .select(["channels.epg_channel_id"])
            .filter(col("channels.id").is_in(owned))
            .when_some(label, |query, label| {
                query.filter(col("channels.title").eq(label) | col("channels.name").eq(label))
            })
            .filter(col("channels.epg_channel_id").is_not_null() & col("channels.is_aio_failover_clone").eq(false)))
    }

    /// `column` among the scope's `epg_channels.id` values (a list or a subquery).
    async fn condition(&self, column: &str) -> laravel::Result<Condition> {
        Ok(match self {
            Self::Ids(ids) => col(column).is_in(ids.clone()),
            Self::Owner { owner, limit, label } => {
                col(column).is_in(Self::owner_query(owner, limit.as_deref(), label.as_deref()).await?)
            }
        })
    }

    /// `(clone $scope)->exists()`.
    async fn exists(&self) -> laravel::Result<bool> {
        match self {
            Self::Ids(ids) => Ok(!ids.is_empty()),
            Self::Owner { owner, limit, label } => {
                Self::owner_query(owner, limit.as_deref(), label.as_deref())
                    .await?
                    .exists()
                    .await
            }
        }
    }
}

/// `reachableChannels()`: the owner's channels' ids, less those `limit` (the playlist of the
/// guest who made the rule) keeps from them.
async fn reachable_channels(owner: &Playlist, limit: Option<&Playlist>) -> laravel::Result<Builder> {
    let owned = channels::related(owner).await?.select(["channels.id"]);
    let Some(limit) = limit else {
        return Ok(owned);
    };
    let served = channels::related(limit).await?.select(["channels.id"]);
    Ok(owned.filter(col("channels.id").is_in(served)))
}

/// `StartDvrRecording::dispatch($id)->onQueue('dvr')`.
async fn start_recording(id: i64) -> laravel::Result<()> {
    crate::jobs::StartDvrRecording::queue(id, false).await
}

/// The dummy EPG slot of `length` minutes (from midnight in the timezone) that `now` falls in.
fn dummy_slot(now: Timestamp, timezone: &TimeZone, length: i64) -> Option<(Timestamp, Timestamp)> {
    let midnight = now.to_zoned_datetime(timezone.clone()).start_of_day().ok()?.timestamp();
    // `(int) floor($startOfDay->diffInMinutes($now))`
    let minutes = (now.as_nanosecond() - midnight.as_nanosecond()).div_euclid(60_000_000_000);
    let slot = i64::try_from(minutes).ok()?.div_euclid(length);
    let start = Timestamp::from_second(midnight.as_second() + slot * length * 60).ok()?;
    let end = Timestamp::from_second(start.as_second() + length * 60).ok()?;
    Some((start, end))
}

/// `DvrSetting::isAtCapacity($pendingInTick)`: its running recordings, with the starts this
/// tick already queued, at its concurrency limit.
pub(super) async fn at_capacity(setting: &DvrSetting, pending: u64) -> laravel::Result<bool> {
    let active = DvrRecording::query()
        .filter(col("dvr_setting_id").eq(setting.id) & col("status").is_in(RUNNING))
        .count()
        .await?;
    Ok(active + pending >= u64::try_from(setting.max_concurrent_recordings).unwrap_or(0))
}

/// `PlaylistAuth::hasReachedConcurrentLimit($pendingInTick)`: a guest's running recordings,
/// with the starts this tick already queued, at the guest's limit (none without one, or
/// without the credential).
pub(super) async fn guest_at_limit(auth_id: i64, pending: u64) -> laravel::Result<bool> {
    let limit = db::table("playlist_auths")
        .filter(col("id").eq(auth_id))
        .value::<Option<i16>>("dvr_max_concurrent_recordings")
        .await?
        .flatten();
    let Some(limit) = limit else {
        return Ok(false);
    };
    let active = DvrRecording::query()
        .filter(col("playlist_auth_id").eq(auth_id) & col("status").is_in(RUNNING))
        .count()
        .await?;
    Ok(i64::try_from(active + pending).unwrap_or(i64::MAX) >= i64::from(limit))
}

/// The playlists (by kind) whose DVR settings' rules a deep scan matches.
#[derive(Debug, Default, Clone)]
pub struct Owners {
    pub playlist_ids: Vec<i64>,
    pub custom_playlist_ids: Vec<i64>,
    pub merged_playlist_ids: Vec<i64>,
}

impl Owners {
    pub fn is_empty(&self) -> bool {
        self.playlist_ids.is_empty() && self.custom_playlist_ids.is_empty() && self.merged_playlist_ids.is_empty()
    }
}
