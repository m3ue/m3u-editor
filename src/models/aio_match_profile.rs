use laravel::model::model;
use serde_json::Value;

/// The editor's `aio_streams_match_profiles` table: a user's rules for ranking and filtering
/// AIOStreams streams (`AioStreamsMatchProfile`).
#[model(table = "aio_streams_match_profiles")]
pub struct AioStreamsMatchProfile {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub rules: Option<Value>,
}
