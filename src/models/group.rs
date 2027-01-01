use laravel::model::{BelongsTo, HasMany, HasManyThrough, model};
use laravel::numeric::Decimal;
use laravel::time::Timestamp;

use crate::models::{Channel, Playlist};

/// The editor's `groups` table (soft-deleted rows have `deleted_at`), limited to the columns
/// the worker reads or writes.
#[model]
pub struct Group {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub name_internal: Option<String>,
    #[column("type")]
    pub kind: Option<String>,
    pub enabled: Option<bool>,
    #[default]
    pub custom: bool,
    pub stream_profile_id: Option<i64>,
    pub source_group_id: Option<i64>,
    pub import_batch_no: Option<String>,
    #[default]
    pub new: bool,
    #[default]
    pub sort_order: Decimal,
    pub stream_file_setting_id: Option<i64>,
    #[default]
    pub is_merged: bool,
    #[default]
    pub sports_only: bool,
    pub parent_id: Option<i64>,
    pub deleted_at: Option<Timestamp>,
    pub aed_profile_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub playlist: BelongsTo<Option<Playlist>>,
    #[belongs_to(foreign_key = "parent_id")]
    pub parent: BelongsTo<Option<Group>>,
    /// The groups merged into this one (`children()`), less soft-deleted ones.
    #[has_many(foreign_key = "parent_id", filter = Group::deleted_at.is_null())]
    pub children: HasMany<Group>,
    /// Its channels (`channels()`), without AIOStreams failover clones (`ExcludeAioFailoverClonesScope`).
    #[has_many(filter = Channel::is_aio_failover_clone.eq(false))]
    pub channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_aio_failover_clone.eq(false) & Channel::is_vod.eq(false))]
    pub live_channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_aio_failover_clone.eq(false) & Channel::is_vod.eq(false) & Channel::enabled.eq(true))]
    pub enabled_live_channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_aio_failover_clone.eq(false) & Channel::is_vod.eq(true))]
    pub vod_channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_aio_failover_clone.eq(false) & Channel::is_vod.eq(true) & Channel::enabled.eq(true))]
    pub enabled_vod_channels: HasMany<Channel>,
    /// A merged group's children's channels (`descendantChannels()`), by kind.
    #[has_many_through(Group::children, Group::live_channels)]
    pub descendant_live_channels: HasManyThrough<Channel>,
    #[has_many_through(Group::children, Group::enabled_live_channels)]
    pub enabled_descendant_live_channels: HasManyThrough<Channel>,
    #[has_many_through(Group::children, Group::vod_channels)]
    pub descendant_vod_channels: HasManyThrough<Channel>,
    #[has_many_through(Group::children, Group::enabled_vod_channels)]
    pub enabled_descendant_vod_channels: HasManyThrough<Channel>,
}

owner_policy!(GroupPolicy for Group);
