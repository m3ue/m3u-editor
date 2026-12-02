//! The editor's playlist import (`ProcessM3uImport` and its chunk jobs) for Xtream API
//! playlists: [`xtream::stage()`] fetches and stages, [`chunks::import()`] upserts.

pub mod chunks;
pub mod provider;
pub mod rules;
pub mod sql;
pub mod staging;
pub mod xtream;

use serde::{Deserialize, Serialize};

use self::sql::Cell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Live,
    Vod,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Live => "live",
            Kind::Vod => "vod",
        }
    }
}

/// One channel row as `ProcessM3uImport` builds it, each value as PHP would bind it. The
/// columns every row shares (playlist, user, batch, defaults) are added when upserting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelRow {
    pub title: Cell,
    pub name: Cell,
    pub url: Cell,
    pub logo_internal: Cell,
    pub channel: Cell,
    pub channel_minor: Cell,
    pub group_internal: Cell,
    pub stream_id: Cell,
    pub enabled: bool,
    pub catchup: Cell,
    pub shift: i64,
    pub stream_type: Cell,
    pub container_extension: Cell,
    pub year: Cell,
    /// `filled($channel['year'])`, for the VOD upsert's split
    pub has_year: bool,
    pub rating: Cell,
    pub rating_5based: Cell,
    pub source_added_at: Cell,
    pub source_id: Cell,
    pub sort: Option<i64>,
}

/// One staged `Job` row of the PHP import: up to 50 channels of one group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedChunk {
    pub kind: Kind,
    pub group_id: i64,
    pub group_name: String,
    pub rows: Vec<ChannelRow>,
}
