//! Scheduling a rule's recordings as soon as it is made (`DvrSchedulerService::
//! scheduleRuleImmediately()` from `DvrRecordingRule`'s `created` hook): a series rule's
//! upcoming airings in the guide, or a manual rule's window, as scheduled recordings. A
//! recording already due is handed to the editor's `StartDvrRecording`.
//!
//! The Xtream API makes series and manual rules only; once rules stay with the editor.

use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::postgres::PgRow;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::models::{DvrRecordingRule, DvrSetting};
use crate::playlist::output::channels::{self, Sql};
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, callbacks, hash, json as php};

/// `config('dvr.initial_lookahead_days')`.
const INITIAL_LOOKAHEAD_DAYS: i64 = 14;

/// `config('dvr.max_attempts_per_airing')`.
const MAX_ATTEMPTS_PER_AIRING: i64 = 3;

/// The statuses that hold an airing (`Scheduled`, `Recording`, `PostProcessing`).
const ACTIVE: &str = "('scheduled', 'recording', 'post_processing')";

/// The statuses that mean an episode is had (active, completed or purged).
const HAD: &str = "('scheduled', 'recording', 'post_processing', 'completed', 'purged')";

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
    channel: Option<String>,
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

/// What `matchSeriesRuleDryRun()` reports: the programmes a rule would schedule and those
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
    /// A `timestamp with time zone` binding as `UtcDateTime::forQuery()` writes it.
    fn utc(at: Timestamp) -> String {
        at.to_zoned_datetime(TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S+00:00")
            .to_string()
    }

    /// A Carbon binding in the app timezone (`Y-m-d H:i:s`, its wall clock).
    fn wall(&self, at: Timestamp) -> String {
        at.to_zoned_datetime(self.timezone.clone())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    /// `scheduleRuleImmediately()`: failures are logged, never raised.
    pub async fn schedule_rule_immediately(&self, rule: &DvrRecordingRule) {
        let result = match rule.r#type.as_str() {
            "series" => self.match_series_rule(rule).await,
            "manual" => self.match_manual_rule(rule).await,
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::error!("DVR: Failed to match rule {} immediately: {error}", rule.id);
        }
    }

    async fn setting(rule: &DvrRecordingRule) -> laravel::Result<Option<DvrSetting>> {
        DvrSetting::query().find(rule.dvr_setting_id).await
    }

    /// `owner()`: the setting's playlist, else custom playlist, else merged playlist.
    async fn owner(setting: &DvrSetting) -> laravel::Result<Option<Playlist>> {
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

    /// `matchSeriesRule()`: every matching airing in the lookahead that isn't had yet.
    async fn match_series_rule(&self, rule: &DvrRecordingRule) -> laravel::Result<()> {
        self.match_series(rule, INITIAL_LOOKAHEAD_DAYS * 1440, None).await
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
        let mut sql = Sql::default();
        sql.push("select * from \"epg_programmes\" where exists (select 1 from \"epg_channels\" where \"epg_channels\".\"epg_id\" = \"epg_programmes\".\"epg_id\" and \"epg_channels\".\"channel_id\" = \"epg_programmes\".\"epg_channel_id\" and \"epg_channels\".\"id\" in (");
        scope.push(&mut sql).await?;
        sql.push(")) and \"epg_id\" in (select \"id\" from \"epgs\" where \"user_id\" = ")
            .int(setting.user_id)
            .push(") and \"end_time\" > ")
            .text(self.wall(self.now))
            .push("::timestamp and \"start_time\" <= ")
            .text(self.wall(lookahead))
            .push("::timestamp");
        match rule.match_mode.as_str() {
            "tmdb" => {
                let Some(tmdb_id) = rule.tmdb_id.clone().filter(|id| !crate::support::strings::falsy(id)) else {
                    return Ok(());
                };
                sql.push(" and \"tmdb_id\" = ").text(tmdb_id);
            }
            mode => {
                // `addcslashes($title, '\\%_')`: the title matched literally
                let escaped = title.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                match mode {
                    "exact" => {
                        sql.push(" and lower(title) = lower(").text(title.clone()).push(")");
                    }
                    "starts_with" => {
                        sql.push(" and lower(title) LIKE lower(")
                            .text(format!("{escaped}%"))
                            .push(") ESCAPE '\\'");
                    }
                    _ => {
                        sql.push(" and lower(title) LIKE lower(")
                            .text(format!("%{escaped}%"))
                            .push(") ESCAPE '\\'");
                    }
                }
            }
        }
        if rule.series_mode == "new_flag" {
            sql.push(" and \"is_new\" = ").bool(true);
        }
        sql.push(" order by \"start_time\" asc");
        let programmes = sql
            .fetch_all()
            .await?
            .iter()
            .map(|row| self.programme(row))
            .collect::<laravel::Result<Vec<_>>>()?;

        let window_days = rule
            .sports_dedup_days
            .map(|days| i64::from(days).max(0))
            .unwrap_or_else(|| setting.sports_dedup_days.map_or(2, |days| i64::from(days).max(0)));
        for programme in programmes.iter().flatten() {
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

    /// A programme row (none when a time is missing, which PHP's Carbon comparisons need).
    fn programme(&self, row: &PgRow) -> laravel::Result<Option<Programme>> {
        let local = |column: &str| -> laravel::Result<Option<Timestamp>> {
            Ok(channels::wall_clock(row, column)?.map(|at| app_time::from_wall_clock(at, &self.timezone)))
        };
        let (Some(start), Some(end)) = (local("start_time")?, local("end_time")?) else {
            return Ok(None);
        };
        Ok(Some(Programme {
            id: row.try_get("id")?,
            epg_id: row.try_get("epg_id")?,
            channel: row.try_get("epg_channel_id")?,
            title: row.try_get::<Option<String>, _>("title")?.unwrap_or_default(),
            subtitle: row.try_get("subtitle")?,
            description: row.try_get("description")?,
            category: row.try_get("category")?,
            episode_num: row.try_get("episode_num")?,
            icon: row.try_get("icon")?,
            rating: row.try_get("rating")?,
            is_new: row.try_get::<Option<bool>, _>("is_new")?.unwrap_or(false),
            start,
            end,
            season: row.try_get("season")?,
            episode: row.try_get("episode")?,
        }))
    }

    /// `resolveSeriesEpgScope()`: the EPG channels a series rule matches on.
    async fn series_scope(&self, rule: &DvrRecordingRule, owner: Option<&Playlist>) -> laravel::Result<Option<Scope>> {
        if let Some(epg_channel_id) = rule.epg_channel_id {
            let mut sql = Sql::default();
            sql.push("select 1 from epg_channels where id = ").int(epg_channel_id);
            return Ok((!sql.fetch_all().await?.is_empty()).then_some(Scope::Ids(vec![epg_channel_id])));
        }
        let pinned = rule.channel_id.or(rule.source_channel_id);
        let Some(owner) = owner.cloned() else {
            return Ok(None);
        };
        match pinned {
            Some(channel_id) => {
                let mut sql = Sql::default();
                sql.push("select \"title\", \"name\" from \"channels\" where \"channels\".\"id\" = ")
                    .int(channel_id)
                    .push(" and \"channels\".\"is_aio_failover_clone\" = ")
                    .bool(false)
                    .push(" limit 1");
                let rows = sql.fetch_all().await?;
                let Some(row) = rows.first() else {
                    return Ok(None);
                };
                let title: Option<String> = row.try_get("title")?;
                let label = title
                    .filter(|title| !crate::support::strings::falsy(title))
                    .or(row.try_get("name")?)
                    .unwrap_or_default();
                Ok(Some(Scope::Owner {
                    owner: Box::new(owner),
                    label: Some(label),
                }))
            }
            None => Ok(Some(Scope::Owner {
                owner: Box::new(owner),
                label: None,
            })),
        }
    }

    /// `alreadyHaveEpisode()` with a season and episode.
    async fn already_have_episode(&self, key: &str, programme: &Programme) -> laravel::Result<bool> {
        let mut sql = Sql::default();
        sql.push("select 1 from dvr_recordings where series_key = ")
            .text(key.to_owned())
            .push(" and season = ")
            .int(i64::from(programme.season.unwrap_or_default()))
            .push(" and episode = ")
            .int(i64::from(programme.episode.unwrap_or_default()))
            .push(" and status in ")
            .push(HAD)
            .push(" limit 1");
        Ok(!sql.fetch_all().await?.is_empty())
    }

    /// `alreadyHaveEpisodeOnDate()`: had within the window (calendar days back in the app
    /// timezone) before the airing.
    async fn already_have_on_date(&self, key: &str, date: Timestamp, window_days: i64) -> laravel::Result<bool> {
        let from = date
            .to_zoned_datetime(self.timezone.clone())
            .checked_sub(laravel::time::Span::new().days(window_days))
            .map_or(date, |from| from.timestamp());
        let mut sql = Sql::default();
        sql.push("select 1 from dvr_recordings where series_key = ")
            .text(key.to_owned())
            .push(" and scheduled_start between ")
            .text(Self::utc(from))
            .push("::timestamptz and ")
            .text(Self::utc(date))
            .push("::timestamptz and status in ")
            .push(HAD)
            .push(" limit 1");
        Ok(!sql.fetch_all().await?.is_empty())
    }

    /// `isAtCapacity()`.
    async fn at_capacity(setting: &DvrSetting) -> laravel::Result<bool> {
        let mut sql = Sql::default();
        sql.push("select count(*) as count from dvr_recordings where dvr_setting_id = ")
            .int(setting.id)
            .push(" and status in ('recording', 'post_processing')");
        let active: i64 = sql
            .fetch_all()
            .await?
            .first()
            .map_or(Ok(0), |row| row.try_get("count"))?;
        Ok(active >= i64::from(setting.max_concurrent_recordings))
    }

    /// `$rule->playlistAuth?->hasReachedConcurrentLimit()`.
    async fn guest_at_limit(rule: &DvrRecordingRule) -> laravel::Result<bool> {
        let Some(auth_id) = rule.playlist_auth_id else {
            return Ok(false);
        };
        let mut sql = Sql::default();
        sql.push("select dvr_max_concurrent_recordings, (select count(*) from dvr_recordings where playlist_auth_id = playlist_auths.id and status in ('recording', 'post_processing')) as active from playlist_auths where id = ")
            .int(auth_id);
        let rows = sql.fetch_all().await?;
        let Some(row) = rows.first() else {
            return Ok(false);
        };
        let limit: Option<i16> = row.try_get("dvr_max_concurrent_recordings")?;
        let active: i64 = row.try_get("active")?;
        Ok(limit.is_some_and(|limit| active >= i64::from(limit)))
    }

    /// `buildProgrammeUid()`.
    fn programme_uid(programme: &Programme) -> String {
        hash::md5(&format!(
            "{}|{}|{}|{}",
            programme.channel.clone().unwrap_or_default(),
            programme.title,
            programme.season.map(|season| season.to_string()).unwrap_or_default(),
            programme.episode.map(|episode| episode.to_string()).unwrap_or_default(),
        ))
    }

    /// The airing identity every dedup check shares: the programme uid, or for older rows
    /// the programme start on the same guide channel; then the series key (or the rule for
    /// keyless rows), else the DVR setting.
    fn same_airing(
        &self,
        sql: &mut Sql,
        programme: &Programme,
        uid: &str,
        key: Option<&str>,
        rule: &DvrRecordingRule,
        setting: &DvrSetting,
    ) {
        sql.push("(programme_uid = ")
            .text(uid.to_owned())
            .push(" or (programme_uid is null and programme_start = ")
            .text(Self::utc(programme.start))
            .push("::timestamptz and (epg_programme_data->>'epg_channel_id') = ")
            .text(programme.channel.clone().unwrap_or_default())
            .push("))");
        match key {
            Some(key) => {
                sql.push(" and (series_key = ")
                    .text(key.to_owned())
                    .push(" or (series_key is null and dvr_recording_rule_id = ")
                    .int(rule.id)
                    .push("))");
            }
            None => {
                sql.push(" and dvr_setting_id = ").int(setting.id);
            }
        }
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

        // A failed recording of this airing with attempts left is retried in place
        let mut retriable = Sql::default();
        retriable.push("select id from dvr_recordings where ");
        self.same_airing(&mut retriable, programme, &uid, key.as_deref(), rule, setting);
        retriable
            .push(" and status = 'failed' and user_cancelled = false and scheduled_end > ")
            .text(Self::utc(self.now))
            .push("::timestamptz and attempt_count < ")
            .int(MAX_ATTEMPTS_PER_AIRING)
            .push(" limit 1");
        if let Some(row) = retriable.fetch_all().await?.first() {
            let id: i64 = row.try_get("id")?;
            self.update_status(id, "scheduled", true).await?;
            if programme.start <= self.now {
                start_recording(id).await?;
            }
            return Ok(());
        }
        let mut exhausted = Sql::default();
        exhausted.push("select 1 from dvr_recordings where ");
        self.same_airing(&mut exhausted, programme, &uid, key.as_deref(), rule, setting);
        exhausted
            .push(" and status = 'failed' and user_cancelled = false and scheduled_end > ")
            .text(Self::utc(self.now))
            .push("::timestamptz and attempt_count >= ")
            .int(MAX_ATTEMPTS_PER_AIRING)
            .push(" limit 1");
        if !exhausted.fetch_all().await?.is_empty() {
            return Ok(());
        }
        let mut active = Sql::default();
        active.push("select 1 from dvr_recordings where ");
        self.same_airing(&mut active, programme, &uid, key.as_deref(), rule, setting);
        active.push(" and status in ").push(ACTIVE).push(" limit 1");
        if !active.fetch_all().await?.is_empty() {
            return Ok(());
        }
        let mut cancelled = Sql::default();
        cancelled.push("select 1 from dvr_recordings where ");
        self.same_airing(&mut cancelled, programme, &uid, key.as_deref(), rule, setting);
        cancelled.push(" and user_cancelled = true limit 1");
        if !cancelled.fetch_all().await?.is_empty() {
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
            series_key: key,
            normalized_title: (!crate::support::strings::falsy(&normalized)).then_some(normalized),
            subtitle: programme.subtitle.clone(),
            description: programme.description.clone(),
            season: programme.season,
            episode: programme.episode,
            scheduled_start,
            scheduled_end,
            programme_start: programme.start,
            programme_end: programme.end,
            stream_url,
            programme_uid: Some(uid),
            attempt_count: true,
            epg_programme_data: Some(programme_data),
        };
        let id = self.create_recording(&recording).await?;
        if scheduled_start <= self.now {
            start_recording(id).await?;
        }
        Ok(())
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
                Some(channel_id) => {
                    let mut sql = Sql::default();
                    sql.push("select title_custom, title from channels where id = ")
                        .int(channel_id)
                        .push(" and is_aio_failover_clone = false limit 1");
                    match sql.fetch_all().await?.first() {
                        Some(row) => row
                            .try_get::<Option<String>, _>("title_custom")?
                            .or(row.try_get("title")?)
                            .unwrap_or_else(|| "Manual Recording".into()),
                        None => "Manual Recording".into(),
                    }
                }
                None => "Manual Recording".into(),
            },
        };
        let key = series_key(setting.id, &title).unwrap_or_else(|| format!("setting:{}|rule:{}", setting.id, rule.id));
        let normalized = crate::xtream::normalize_series_title(&title);
        let mut exists = Sql::default();
        exists
            .push("select 1 from dvr_recordings where series_key = ")
            .text(key.clone())
            .push(" and programme_start = ")
            .text(Self::utc(manual_start))
            .push("::timestamptz and status in ")
            .push(ACTIVE)
            .push(" limit 1");
        if !exists.fetch_all().await?.is_empty() {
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
            series_key: Some(key),
            normalized_title: (!crate::support::strings::falsy(&normalized)).then_some(normalized),
            subtitle: None,
            description: None,
            season: None,
            episode: None,
            scheduled_start,
            scheduled_end,
            programme_start: manual_start,
            programme_end: manual_end,
            stream_url,
            programme_uid: None,
            attempt_count: false,
            epg_programme_data: None,
        };
        let id = self.create_recording(&recording).await?;
        if scheduled_start <= self.now {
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
        let columns = "\"channels\".\"id\", \"channels\".\"url\", \"channels\".\"url_custom\", \"channels\".\"is_vod\", \"channels\".\"user_id\", \"channels\".\"playlist_id\", \"channels\".\"custom_playlist_id\", \"channels\".\"container_extension\"";
        let channel = if let Some(id) = rule.channel_id.or(rule.source_channel_id) {
            let mut sql = Sql::default();
            sql.push("select ")
                .push(columns)
                .push(" from channels where id = ")
                .int(id)
                .push(" and is_aio_failover_clone = false limit 1");
            sql.fetch_all().await?.into_iter().next()
        } else if let (Some(programme), Some(owner)) = (programme, owner) {
            match programme
                .channel
                .clone()
                .filter(|channel| !crate::support::strings::falsy(channel))
            {
                Some(guide_channel) => {
                    self.channel_for_programme(owner, programme.epg_id, &guide_channel, columns)
                        .await?
                }
                None => None,
            }
        } else {
            None
        };
        let Some(channel) = channel else {
            return Ok((None, None));
        };
        let id: i64 = channel.try_get("id")?;
        let url: Option<String> = channel.try_get("url")?;
        let proxied = match setting.playlist_id {
            Some(playlist_id) if setting.use_proxy => {
                let mut sql = Sql::default();
                sql.push("select proxy_options::text as proxy_options from playlists where id = ")
                    .int(playlist_id);
                sql.fetch_all()
                    .await?
                    .first()
                    .and_then(|row| row.try_get::<Option<String>, _>("proxy_options").ok().flatten())
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .is_some_and(|options| php::truthy(&options["enabled"]))
            }
            _ => false,
        };
        if proxied {
            let mut row = serde_json::Map::new();
            row.insert("id".into(), json!(id));
            for column in ["url", "url_custom", "container_extension"] {
                row.insert(column.into(), json!(channel.try_get::<Option<String>, _>(column)?));
            }
            for column in ["user_id", "playlist_id", "custom_playlist_id"] {
                row.insert(column.into(), json!(channel.try_get::<Option<i64>, _>(column)?));
            }
            row.insert("is_vod".into(), json!(channel.try_get::<Option<bool>, _>("is_vod")?));
            let wall = app_time::to_second(app_time::wall_clock(self.now, &self.timezone));
            let proxy_url = crate::xtream::channel_proxy_url(self.settings, &self.timezone, wall, &row).await?;
            return Ok((proxy_url.filter(|url| !url.is_empty()).or(url), Some(id)));
        }
        Ok((url, Some(id)))
    }

    /// `EpgProgrammeChannelResolver::channelForProgramme()`: the owner's channel mapped to the
    /// programme's guide channel (enabled first), else one whose stream id is that channel.
    async fn channel_for_programme(
        &self,
        owner: &Playlist,
        epg_id: i64,
        guide_channel: &str,
        columns: &str,
    ) -> laravel::Result<Option<PgRow>> {
        let ids = channels::relation_select;
        for mapped in [true, false] {
            let mut sql = Sql::default();
            sql.push("select ")
                .push(columns)
                .push(" from \"channels\" where \"id\" in (");
            ids(owner, "\"channels\".\"id\"", "", &mut sql, &|_: &mut Sql| {}).await?;
            if mapped {
                sql.push(") and \"epg_channel_id\" in (select \"id\" from \"epg_channels\" where \"epg_id\" = ")
                    .int(epg_id)
                    .push(" and \"channel_id\" = ")
                    .text(guide_channel.to_owned())
                    .push(")");
            } else {
                sql.push(") and \"stream_id\" = ").text(guide_channel.to_owned());
            }
            sql.push(" and \"channels\".\"is_aio_failover_clone\" = ")
                .bool(false)
                .push(" order by \"enabled\" desc limit 1");
            if let Some(row) = sql.fetch_all().await?.into_iter().next() {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// A status change Eloquent saves (`update()`), with the `updated` hook's broadcast.
    async fn update_status(&self, id: i64, status: &str, clear_error: bool) -> laravel::Result<()> {
        let mut sql = Sql::default();
        sql.push("update dvr_recordings set status = ").text(status.to_owned());
        if clear_error {
            sql.push(", error_message = null");
        }
        sql.push(", updated_at = ")
            .text(self.wall(self.now))
            .push("::timestamp where id = ")
            .int(id);
        sql.fetch_all().await?;
        super::events::broadcast_status(id, None, &self.timezone).await;
        Ok(())
    }

    /// `DvrRecording::create()`: a fresh uuid, then the `created` hook's broadcast.
    async fn create_recording(&self, recording: &NewRecording<'_>) -> laravel::Result<i64> {
        let wall = self.wall(self.now);
        let mut sql = Sql::default();
        sql.push("insert into dvr_recordings (uuid, user_id, dvr_setting_id, dvr_recording_rule_id, playlist_auth_id, channel_id, status, title, series_key, normalized_title");
        if recording.epg_programme_data.is_some() {
            sql.push(", subtitle, description, season, episode");
        }
        sql.push(", scheduled_start, scheduled_end, programme_start, programme_end, stream_url");
        if recording.epg_programme_data.is_some() {
            sql.push(", attempt_count, programme_uid, epg_programme_data");
        }
        sql.push(", updated_at, created_at) values (cast(")
            .text(laravel::str::uuid().to_string())
            .push(" as uuid), ")
            .int(recording.setting.user_id)
            .push(", ")
            .int(recording.setting.id)
            .push(", ")
            .int(recording.rule.id)
            .push(", ");
        optional_int(&mut sql, recording.rule.playlist_auth_id);
        sql.push(", ");
        optional_int(&mut sql, recording.channel_id);
        sql.push(", 'scheduled', ").text(recording.title.clone()).push(", ");
        optional_text(&mut sql, recording.series_key.clone());
        sql.push(", ");
        optional_text(&mut sql, recording.normalized_title.clone());
        if let Some(data) = &recording.epg_programme_data {
            sql.push(", ");
            optional_text(&mut sql, recording.subtitle.clone());
            sql.push(", ");
            optional_text(&mut sql, recording.description.clone());
            sql.push(", ");
            optional_int(&mut sql, recording.season.map(i64::from));
            sql.push(", ");
            optional_int(&mut sql, recording.episode.map(i64::from));
            sql.push(", ");
            push_times(&mut sql, recording);
            sql.push(", ");
            optional_text(&mut sql, recording.stream_url.clone());
            sql.push(", 1, ");
            optional_text(&mut sql, recording.programme_uid.clone());
            sql.push(", cast(").text(php::json_encode_ascii(data)).push(" as json)");
        } else {
            sql.push(", ");
            push_times(&mut sql, recording);
            sql.push(", ");
            optional_text(&mut sql, recording.stream_url.clone());
        }
        let _ = recording.attempt_count;
        sql.push(", ")
            .text(wall.clone())
            .push("::timestamp, ")
            .text(wall)
            .push("::timestamp) returning id");
        let id: i64 = sql
            .fetch_all()
            .await?
            .first()
            .ok_or_else(|| laravel::Error::msg("the recording insert returned no id"))?
            .try_get("id")?;
        super::events::broadcast_status(id, None, &self.timezone).await;
        Ok(id)
    }
}

fn push_times(sql: &mut Sql, recording: &NewRecording<'_>) {
    for (index, at) in [
        recording.scheduled_start,
        recording.scheduled_end,
        recording.programme_start,
        recording.programme_end,
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            sql.push(", ");
        }
        sql.push("cast(")
            .text(Scheduler::<'static>::utc(at))
            .push(" as timestamptz)");
    }
}

fn optional_int(sql: &mut Sql, value: Option<i64>) {
    match value {
        Some(value) => {
            sql.int(value);
        }
        None => {
            sql.push("null");
        }
    }
}

fn optional_text(sql: &mut Sql, value: Option<String>) {
    match value {
        Some(value) => {
            sql.text(value);
        }
        None => {
            sql.push("null");
        }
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
    subtitle: Option<String>,
    description: Option<String>,
    season: Option<i16>,
    episode: Option<i16>,
    scheduled_start: Timestamp,
    scheduled_end: Timestamp,
    programme_start: Timestamp,
    programme_end: Timestamp,
    stream_url: Option<String>,
    programme_uid: Option<String>,
    /// Whether `attempt_count` is set (from a programme); a manual window leaves it to the
    /// column default.
    attempt_count: bool,
    epg_programme_data: Option<Value>,
}

/// A series rule's EPG channel scope (`resolveSeriesEpgScope()`'s ids or subquery).
enum Scope {
    Ids(Vec<i64>),
    /// The owner's EPG-mapped channels, those sharing a pinned channel's label when given.
    Owner {
        owner: Box<Playlist>,
        label: Option<String>,
    },
}

impl Scope {
    /// Pushes the scope's `epg_channels.id` values (a list or a subquery).
    async fn push(&self, sql: &mut Sql) -> laravel::Result<()> {
        match self {
            Self::Ids(ids) => {
                for (index, id) in ids.iter().enumerate() {
                    if index > 0 {
                        sql.push(", ");
                    }
                    sql.int(*id);
                }
            }
            Self::Owner { owner, label } => {
                sql.push("select \"channels\".\"epg_channel_id\" from \"channels\" where \"channels\".\"id\" in (");
                channels::relation_select(owner, "\"channels\".\"id\"", "", sql, &|_: &mut Sql| {}).await?;
                sql.push(")");
                if let Some(label) = label {
                    sql.push(" and (\"channels\".\"title\" = ")
                        .text(label.clone())
                        .push(" or \"channels\".\"name\" = ")
                        .text(label.clone())
                        .push(")");
                }
                sql.push(
                    " and \"channels\".\"epg_channel_id\" is not null and \"channels\".\"is_aio_failover_clone\" = ",
                )
                .bool(false);
            }
        }
        Ok(())
    }

    /// `(clone $scope)->exists()`.
    async fn exists(&self) -> laravel::Result<bool> {
        match self {
            Self::Ids(ids) => Ok(!ids.is_empty()),
            Self::Owner { .. } => {
                let mut sql = Sql::default();
                sql.push("select exists(");
                self.push(&mut sql).await?;
                sql.push(") as found");
                Ok(sql
                    .fetch_all()
                    .await?
                    .first()
                    .map_or(Ok(false), |row| row.try_get("found"))?)
            }
        }
    }
}

/// `StartDvrRecording::dispatch($id)->onQueue('dvr')`, through the editor.
async fn start_recording(id: i64) -> laravel::Result<()> {
    callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingDue@handle",
        json!({ "recording_id": id }),
    )
    .await
}
