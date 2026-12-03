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
    pub updated_at: Option<Timestamp>,
}
