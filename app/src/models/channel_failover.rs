use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `channel_failovers` table: a master channel's ordered failover channels.
#[model]
pub struct ChannelFailover {
    pub id: i64,
    pub user_id: i64,
    pub channel_id: i64,
    pub channel_failover_id: i64,
    pub sort: Option<i32>,
    pub metadata: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
