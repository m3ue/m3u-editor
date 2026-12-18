use laravel::db::Json;
use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's existing `epg_channels` table. The `*_custom` columns are left out on
/// purpose: the import must never write them.
#[model]
pub struct EpgChannel {
    pub id: i64,
    pub name: String,
    pub display_name: Option<String>,
    pub lang: Option<String>,
    pub channel_id: Option<String>,
    pub epg_id: i64,
    pub user_id: i64,
    pub icon: Option<String>,
    pub icon_custom: Option<String>,
    pub additional_display_names: Option<Json<Vec<String>>>,
    pub import_batch_no: Option<String>,
    pub source_id: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The same `epg_channels` rows as Find & Replace edits them: the provider values and the
/// user's `*_custom` overrides (which `EpgChannel` leaves out so the import can't write them).
#[model(table = "epg_channels")]
pub struct EpgChannelCustom {
    pub id: i64,
    pub epg_id: i64,
    pub user_id: i64,
    pub name: String,
    pub name_custom: Option<String>,
    pub display_name: Option<String>,
    pub display_name_custom: Option<String>,
    pub icon: Option<String>,
    pub icon_custom: Option<String>,
    pub lang: Option<String>,
    pub channel_id: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `epg_maps` table, limited to the columns the UI and the panel's actions read or
/// write.
#[model(table = "epg_maps")]
pub struct EpgMap {
    pub id: i64,
    pub name: String,
    pub user_id: i64,
    pub epg_id: i64,
    pub playlist_id: Option<i64>,
    pub status: String,
    pub processing: bool,
    pub progress: f64,
    pub sync_time: Option<f64>,
    pub channel_count: i32,
    pub mapped_count: i32,
    pub total_channel_count: Option<i64>,
    pub current_mapped_count: Option<i64>,
    pub candidates_building: bool,
    pub candidates_built_at: Option<Timestamp>,
    pub candidates_progress: f64,
    pub errors: Option<String>,
    pub r#override: bool,
    pub recurring: bool,
    pub settings: Option<serde_json::Value>,
    pub channels: Option<serde_json::Value>,
    pub group_ids: Option<serde_json::Value>,
    pub mapped_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(EpgMapPolicy for EpgMap);

/// The editor's `epg_map_candidates` table: an EPG map's review candidates per channel.
#[model(table = "epg_map_candidates")]
pub struct EpgMapCandidate {
    pub id: i64,
    pub epg_map_id: i64,
    pub channel_id: i64,
    pub epg_channel_id: Option<i64>,
    pub original_name: String,
    pub normalized_name: String,
    pub top_confidence: i16,
    pub top_reason: String,
    pub top_matched_value: String,
    pub top_normalized_value: String,
    pub is_exact: bool,
    pub automatic_match: bool,
    /// A plain `json` column, written as PHP's `json_encode()` text (see `epg_mapping`).
    pub alternatives: Option<Json<Vec<serde_json::Value>>>,
    pub status: String,
    pub applied_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
