//! The DVR writes the API surfaces share (the Xtream DVR actions and the Dispatcharr-style
//! DVR API): `DvrRecorderService::cancel()`, deleting a recording (`releaseProxyResources()`
//! then the model's delete hooks), and creating a rule (its `created` hook scheduling it).

use laravel::db::sqlx::Row as _;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::json;

use crate::models::DvrRecordingRule;
use crate::playlist::output::channels::Sql;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// The request's clock and settings, as the DVR writes read them.
pub struct Clock<'a> {
    /// `now()`.
    pub now: Timestamp,
    /// The app timezone.
    pub timezone: TimeZone,
    pub settings: &'a GeneralSettings,
}

impl Clock<'_> {
    /// `now()` as the editor writes it into a `timestamp without time zone` column.
    pub fn wall_clock(&self) -> Timestamp {
        app_time::wall_clock(self.now, &self.timezone)
    }

    /// The wall clock as a `timestamp` literal.
    pub fn wall(&self) -> String {
        app_time::to_second(self.wall_clock())
            .to_zoned_datetime(TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    /// An instant as a `timestamptz` literal.
    pub fn utc(at: Timestamp) -> String {
        at.to_zoned_datetime(TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S+00:00")
            .to_string()
    }
}

/// A recording a cancel or delete acts on.
pub struct Target {
    pub id: i64,
    pub dvr_setting_id: i64,
    pub file_path: Option<String>,
    pub proxy_network_id: Option<String>,
    pub rule_id: Option<i64>,
}

impl Target {
    /// The recording with this id, as it is now.
    pub async fn find(id: i64) -> laravel::Result<Option<Self>> {
        let mut sql = Sql::default();
        sql.push(
            "select id, dvr_setting_id, file_path, proxy_network_id, dvr_recording_rule_id from dvr_recordings where id = ",
        )
        .int(id);
        Ok(match sql.fetch_all().await?.first() {
            Some(row) => Some(Self::from_row(row)?),
            None => None,
        })
    }

    pub fn from_row(row: &laravel::db::sqlx::postgres::PgRow) -> laravel::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            dvr_setting_id: row.try_get("dvr_setting_id")?,
            file_path: row.try_get("file_path")?,
            proxy_network_id: row.try_get("proxy_network_id")?,
            rule_id: row.try_get("dvr_recording_rule_id")?,
        })
    }
}

/// A rule's type, when the rule still exists.
async fn rule_type(rule_id: Option<i64>) -> laravel::Result<Option<(i64, String)>> {
    let Some(rule_id) = rule_id else {
        return Ok(None);
    };
    Ok(DvrRecordingRule::query()
        .find(rule_id)
        .await?
        .map(|rule| (rule.id, rule.r#type)))
}

/// A rule deleted (`$rule->delete()`).
pub async fn delete_rule(rule_id: i64) -> laravel::Result<()> {
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule_id))
        .delete()
        .await?;
    Ok(())
}

/// `DvrRecorderService::cancel()`: the proxy's broadcast stopped, a once rule removed, then
/// a recording with no footage cancelled outright, or one with footage stopped into
/// post-processing so what was captured is kept. The editor finishes it
/// (`DvrRecordingCancelled`).
pub async fn cancel(clock: &Clock<'_>, target: &Target) -> laravel::Result<()> {
    let had_footage = target
        .proxy_network_id
        .as_deref()
        .is_some_and(|network| !crate::support::strings::falsy(network));
    if let Some(network) = target.proxy_network_id.as_deref().filter(|_| had_footage) {
        crate::proxy::client::stop_dvr_broadcast(network).await;
    }
    if let Some((rule_id, kind)) = rule_type(target.rule_id).await?
        && kind == "once"
    {
        delete_rule(rule_id).await?;
    }
    let wall = clock.wall();
    let mut sql = Sql::default();
    sql.push("update dvr_recordings set ");
    if !had_footage {
        sql.push("status = 'cancelled', proxy_network_id = null, ");
    }
    sql.push("actual_end = cast(")
        .text(Clock::utc(clock.now))
        .push(" as timestamptz), error_message = 'Cancelled by user', user_cancelled = true, updated_at = cast(")
        .text(wall.clone())
        .push(" as timestamp) where id = ")
        .int(target.id);
    sql.fetch_all().await?;
    if had_footage {
        // `finalizeStop()`: still recording, so into post-processing
        let mut stop = Sql::default();
        stop.push("update dvr_recordings set status = 'post_processing', updated_at = cast(")
            .text(wall)
            .push(" as timestamp) where id = ")
            .int(target.id)
            .push(" and status not in ('cancelled', 'failed')");
        stop.fetch_all().await?;
    }
    crate::dvr::events::broadcast_status(target.id, None, &clock.timezone).await;
    if !had_footage
        && let Some((rule_id, kind)) = rule_type(target.rule_id).await?
        && matches!(kind.as_str(), "once" | "manual")
    {
        // The `updated` hook: a cancelled recording's spent one-shot rule goes
        delete_rule(rule_id).await?;
    }
    crate::support::callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingCancelled@handle",
        json!({ "recording_id": target.id, "post_process": had_footage }),
    )
    .await?;
    Ok(())
}

/// A recording deleted: its proxy resources released (`releaseProxyResources()`), its rule
/// removed when spent, the row deleted and the deletion broadcast; the editor deletes the
/// file and the library items made from it (`DvrRecordingDeleted`).
pub async fn delete(clock: &Clock<'_>, target: &Target) -> laravel::Result<()> {
    if let Some(network) = target
        .proxy_network_id
        .as_deref()
        .filter(|network| !crate::support::strings::falsy(network))
    {
        crate::proxy::client::cleanup_dvr_broadcast(network).await;
    }
    let event = crate::dvr::events::recorded(target.id, &clock.timezone).await?;
    // The library items made from the recording (`vodChannel`, `vodEpisode`)
    let linked = |table: &str, clone_scope: bool| {
        let mut sql = Sql::default();
        sql.push("select id from ")
            .push(table)
            .push(" where dvr_recording_id = ")
            .int(target.id);
        if clone_scope {
            sql.push(" and is_aio_failover_clone = false");
        }
        sql.push(" limit 1");
        sql
    };
    let vod_channel: Option<i64> = linked("channels", true)
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get("id"))
        .transpose()?;
    let vod_episode: Option<i64> = linked("episodes", false)
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get("id"))
        .transpose()?;
    if let Some((rule_id, kind)) = rule_type(target.rule_id).await? {
        let mut siblings = Sql::default();
        siblings
            .push("select 1 from dvr_recordings where dvr_recording_rule_id = ")
            .int(rule_id)
            .push(" and id != ")
            .int(target.id)
            .push(" limit 1");
        let has_siblings = !siblings.fetch_all().await?.is_empty();
        if matches!(kind.as_str(), "once" | "manual") || !has_siblings {
            delete_rule(rule_id).await?;
        }
    }
    let mut delete = Sql::default();
    delete.push("delete from dvr_recordings where id = ").int(target.id);
    delete.fetch_all().await?;
    if let Some(event) = event {
        event.send(Some("deleted"), &clock.timezone).await;
    }
    crate::support::callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingDeleted@handle",
        json!({
            "recording_id": target.id,
            "dvr_setting_id": target.dvr_setting_id,
            "file_path": target.file_path,
            "vod_channel_id": vod_channel,
            "vod_episode_id": vod_episode,
        }),
    )
    .await?;
    Ok(())
}

/// A column value for `create_rule()`.
pub enum RuleValue {
    Int(Option<i64>),
    Text(Option<String>),
    Bool(bool),
    Instant(Timestamp),
}

/// `DvrRecordingRule::create()`: the rule inserted, then (enabled) scheduled at once by its
/// `created` hook.
pub async fn create_rule(clock: &Clock<'_>, columns: Vec<(&str, RuleValue)>) -> laravel::Result<DvrRecordingRule> {
    let wall = clock.wall();
    let mut sql = Sql::default();
    sql.push("insert into dvr_recording_rules (");
    for (column, _) in &columns {
        sql.push(column).push(", ");
    }
    sql.push("updated_at, created_at) values (");
    for (_, value) in columns {
        match value {
            RuleValue::Int(Some(value)) => {
                sql.int(value);
            }
            RuleValue::Text(Some(value)) => {
                sql.text(value);
            }
            RuleValue::Bool(value) => {
                sql.bool(value);
            }
            RuleValue::Instant(at) => {
                sql.push("cast(").text(Clock::utc(at)).push(" as timestamptz)");
            }
            RuleValue::Int(None) | RuleValue::Text(None) => {
                sql.push("null");
            }
        }
        sql.push(", ");
    }
    sql.push("cast(")
        .text(wall.clone())
        .push(" as timestamp), cast(")
        .text(wall)
        .push(" as timestamp)) returning id");
    let id: i64 = sql
        .fetch_all()
        .await?
        .first()
        .ok_or_else(|| laravel::Error::msg("the rule insert returned no id"))?
        .try_get("id")?;
    let rule = DvrRecordingRule::query()
        .find(id)
        .await?
        .ok_or_else(|| laravel::Error::msg("the new rule is missing"))?;
    if rule.enabled {
        crate::dvr::scheduler::Scheduler {
            now: clock.now,
            timezone: clock.timezone.clone(),
            settings: clock.settings,
        }
        .schedule_rule_immediately(&rule)
        .await;
    }
    Ok(rule)
}
