use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `channels` table, limited to the columns the worker reads or writes. Like the
/// editor's `Channel` model, queries should exclude AIOStreams failover clones
/// (`ExcludeAioFailoverClonesScope`): filter `is_aio_failover_clone` false.
#[model]
pub struct Channel {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub title: Option<String>,
    pub title_custom: Option<String>,
    pub name: Option<String>,
    pub name_custom: Option<String>,
    pub enabled: Option<bool>,
    pub is_vod: Option<bool>,
    pub is_custom: Option<bool>,
    pub is_aio_failover_clone: bool,
    pub updated_at: Option<Timestamp>,
}
