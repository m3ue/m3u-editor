use laravel::model::model;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The editor's `sync_runs` table: one playlist sync and the phases it runs.
#[model]
pub struct SyncRun {
    pub id: i64,
    pub playlist_id: i64,
    pub user_id: Option<i64>,
    pub trigger: String,
    pub status: String,
    pub phases: Value,
    pub phase_statuses: Value,
    pub current_phase: Option<String>,
    pub context: Value,
    pub progress_message: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `SyncRunPhase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Import,
    VodMetadata,
    VodTmdb,
    VodStrm,
    VodProbe,
    VodStrmPostProbe,
    SeriesMetadata,
    SeriesTmdb,
    SeriesStrm,
    SeriesProbe,
    SeriesStrmPostProbe,
    SeriesMerge,
    FindReplace,
    ChannelEnableRules,
    ChannelMerge,
    LiveProbe,
    CustomPlaylistSync,
    DynamicGroups,
    MediaSourceMatch,
    SyncCompleted,
}

impl Phase {
    pub fn from_value(value: &str) -> Option<Self> {
        serde_json::from_value(Value::String(value.to_owned())).ok()
    }

    /// `getLabel()`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Import => "Import",
            Self::VodMetadata => "VOD Metadata",
            Self::VodTmdb => "VOD TMDB IDs",
            Self::VodStrm => "VOD STRM Files",
            Self::VodProbe => "VOD Stream Probe",
            Self::VodStrmPostProbe => "VOD STRM Files (Post-Probe)",
            Self::SeriesMetadata => "Series Metadata",
            Self::SeriesTmdb => "Series TMDB IDs",
            Self::SeriesStrm => "Series STRM Files",
            Self::SeriesProbe => "Series Stream Probe",
            Self::SeriesStrmPostProbe => "Series STRM Files (Post-Probe)",
            Self::SeriesMerge => "Series Merge",
            Self::FindReplace => "Find & Replace / Sort",
            Self::ChannelEnableRules => "Channel Enable/Disable Rules",
            Self::ChannelMerge => "Channel Merge",
            Self::LiveProbe => "Live Stream Probe",
            Self::CustomPlaylistSync => "Custom Playlist Sync",
            Self::DynamicGroups => "Dynamic Groups",
            Self::MediaSourceMatch => "Media Server Source Matching",
            Self::SyncCompleted => "Sync Completed",
        }
    }

    pub fn value(self) -> String {
        match serde_json::to_value(self) {
            Ok(Value::String(value)) => value,
            _ => unreachable!("a phase serializes as its string value"),
        }
    }
}

impl SyncRun {
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }

    /// `context['playlist_id']`, the playlist the pipeline dispatches for.
    pub fn context_playlist_id(&self) -> Option<i64> {
        self.context.get("playlist_id").and_then(Value::as_i64)
    }

    /// `getOrderedPhases()`.
    pub fn ordered_phases(&self) -> Vec<Phase> {
        ordered_phases(&self.phases)
    }

    /// `in_array($phase->value, $run->phases)`.
    pub fn plans(&self, phase: Phase) -> bool {
        self.ordered_phases().contains(&phase)
    }

    /// `isPhaseComplete()`.
    pub fn is_phase_complete(&self, phase: Phase) -> bool {
        is_complete(&self.phase_statuses, phase)
    }

    /// `getStatusForPhase()`.
    pub fn status_for_phase(&self, phase: Phase) -> &str {
        status_for(&self.phase_statuses, phase)
    }

    /// `getPhaseCompletedAt()`: when the phase was marked, as its ISO 8601 text.
    pub fn phase_marked_at(&self, phase: Phase) -> Option<&str> {
        self.phase_statuses
            .get(phase.value())
            .and_then(|entry| entry.get("at"))
            .and_then(Value::as_str)
            .filter(|at| !at.is_empty())
    }

    /// `getNextPendingPhase()`.
    pub fn next_pending_phase(&self) -> Option<Phase> {
        next_pending_phase(&self.phases, &self.phase_statuses)
    }

    /// `markPhase()`, before its write: the phase's status, and `$phase` made the current
    /// phase. `at` is `now()->toIso8601String()`.
    pub fn mark_phase(&mut self, phase: Phase, status: &str, at: &str) {
        self.phase_statuses = marked(&self.phase_statuses, phase, status, at);
        self.current_phase = Some(phase.value());
    }
}

fn ordered_phases(phases: &Value) -> Vec<Phase> {
    phases
        .as_array()
        .map(|phases| {
            phases
                .iter()
                .filter_map(Value::as_str)
                .filter_map(Phase::from_value)
                .collect()
        })
        .unwrap_or_default()
}

/// `getStatusForPhase()`: a legacy string, or the enriched `{status, at}` object.
fn status_for(statuses: &Value, phase: Phase) -> &str {
    match statuses.get(phase.value()) {
        Some(Value::String(status)) => status,
        Some(Value::Object(entry)) => entry.get("status").and_then(Value::as_str).unwrap_or("pending"),
        _ => "pending",
    }
}

fn is_complete(statuses: &Value, phase: Phase) -> bool {
    matches!(status_for(statuses, phase), "completed" | "skipped")
}

fn next_pending_phase(phases: &Value, statuses: &Value) -> Option<Phase> {
    ordered_phases(phases)
        .into_iter()
        .find(|phase| !is_complete(statuses, *phase))
}

fn marked(statuses: &Value, phase: Phase, status: &str, at: &str) -> Value {
    let mut statuses = statuses.as_object().cloned().unwrap_or_else(Map::new);
    statuses.insert(phase.value(), json!({"status": status, "at": at}));
    Value::Object(statuses)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Phase, is_complete, marked, next_pending_phase};

    #[test]
    fn phases_round_trip_their_values() {
        assert_eq!(Phase::VodStrmPostProbe.value(), "vod_strm_post_probe");
        assert_eq!(Phase::from_value("media_source_match"), Some(Phase::MediaSourceMatch));
        assert_eq!(Phase::from_value("nope"), None);
    }

    #[test]
    fn finds_the_next_pending_phase_over_both_status_shapes() {
        let phases = json!(["import", "vod_metadata", "find_replace", "sync_completed"]);
        let statuses = json!({"import": "completed", "vod_metadata": {"status": "skipped", "at": "x"}});
        assert_eq!(next_pending_phase(&phases, &statuses), Some(Phase::FindReplace));

        let statuses = marked(&statuses, Phase::FindReplace, "completed", "2026-12-08T10:00:00+00:00");
        assert_eq!(next_pending_phase(&phases, &statuses), Some(Phase::SyncCompleted));
        assert_eq!(
            statuses["find_replace"],
            json!({"status": "completed", "at": "2026-12-08T10:00:00+00:00"})
        );
        assert!(!is_complete(&json!({"import": "failed"}), Phase::Import));
    }

    #[test]
    fn an_empty_list_of_statuses_starts_an_object() {
        let statuses = marked(&json!([]), Phase::Import, "completed", "at");
        assert!(statuses.is_object());
        assert_eq!(next_pending_phase(&json!(["import"]), &statuses), None);
    }
}
