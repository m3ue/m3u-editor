//! The editor's tables, and beside each model its policy (`app/Policies`), as the framework's
//! `#[policy]` abilities.

/// A policy whose record abilities (`view`, `update`, `delete`, `restore`, `force_delete`) all
/// allow an admin or the record's owner (its `user_id`), as most of `app/Policies` do.
macro_rules! owner_policy {
    ($policy:ident for $model:ty) => {
        #[doc = concat!("`App\\Policies\\", stringify!($policy), "`.")]
        pub struct $policy;

        #[laravel::auth::policy]
        impl $policy {
            pub fn view(user: &crate::models::OutputUser, record: &$model) -> bool {
                user.is_admin_or(record.user_id)
            }

            pub fn update(user: &crate::models::OutputUser, record: &$model) -> bool {
                user.is_admin_or(record.user_id)
            }

            pub fn delete(user: &crate::models::OutputUser, record: &$model) -> bool {
                user.is_admin_or(record.user_id)
            }

            pub fn restore(user: &crate::models::OutputUser, record: &$model) -> bool {
                user.is_admin_or(record.user_id)
            }

            pub fn force_delete(user: &crate::models::OutputUser, record: &$model) -> bool {
                user.is_admin_or(record.user_id)
            }
        }

        impl crate::models::Keyed for $model {
            fn key(&self) -> i64 {
                self.id
            }
        }
    };
}

/// A model with an integer key, so a list of them can be matched back to the ids that named them.
pub trait Keyed {
    fn key(&self) -> i64;
}

mod aed_profile;
mod aio_match_profile;
mod arr_integration;
mod asset;
mod cached_content_file;
mod category;
mod channel;
mod channel_failover;
mod channel_scrubber;
pub mod copilot;
mod dvr_recording;
mod dynamic_group;
mod emby_library_mapping;
mod epg;
mod epg_channel;
mod epg_programme;
mod episode;
mod extension_plugin;
mod group;
mod media_failover;
mod media_request;
mod media_server;
mod media_source_match;
mod network;
mod output;
mod playlist;
mod playlist_request_setting;
mod playlist_sync_status;
mod plugin_install_review;
mod post_process;
mod provider_migration_plan_row;
mod queue_monitor;
mod season;
mod series;
mod source_category;
mod source_group;
mod stream_file_setting;
mod stream_watch_session;
mod strm_file_mapping;
mod sync_run;
mod table_column_preference;
mod tv_device;
mod user;
mod viewer;
mod watch_history;

pub use aed_profile::AedProfile;
pub use aio_match_profile::AioStreamsMatchProfile;
pub use arr_integration::ArrIntegration;
pub use asset::Asset;
pub use cached_content_file::CachedContentFile;
pub use category::{Category, CategoryPolicy};
pub use channel::{Channel, ChannelPolicy};
pub use channel_failover::ChannelFailover;
pub use channel_scrubber::{ChannelScrubber, ChannelScrubberLog, ChannelScrubberLogChannel};
pub use copilot::{CopilotAgentMemory, CopilotConversation, CopilotMessage, CopilotToolCall};
pub use dvr_recording::{DVR_SERIES_MODES, DvrRecording, DvrRecordingRule, DvrSetting};
pub use dynamic_group::DynamicGroup;
pub use emby_library_mapping::{EmbyLibraryMapping, ManagedSetup, PublishingIntegration};
pub use epg::{Epg, EpgPolicy};
pub use epg_channel::{EpgChannel, EpgChannelCustom, EpgMap, EpgMapCandidate, EpgMapPolicy};
pub use epg_programme::EpgProgramme;
pub use episode::{Episode, EpisodePolicy};
pub use extension_plugin::{ExtensionPlugin, ExtensionPluginRun, ExtensionPluginRunLog};
pub use group::{Group, GroupPolicy};
pub use media_failover::{EpisodeFailover, SeriesFailover};
pub use media_request::{ArrQueueEvent, MediaRequest};
pub use media_server::{MediaServerChannel, MediaServerConnection, MediaServerSyncProgress, MediaServerSyncSettings};
pub use media_source_match::{MediaServerIntegration, MediaSourceMatch};
pub use network::{BroadcastNetwork, Network, NetworkContent, NetworkProgramme};
pub use output::{
    Bouquet, CustomPlaylistPolicy, OutputCustomPlaylist, OutputMergedPlaylist, OutputPlaylist, OutputPlaylistAlias,
    OutputUser, PlaylistAuth, Tag,
};
pub use playlist::{Playlist, PlaylistPolicy};
pub use playlist_request_setting::PlaylistRequestSetting;
pub use playlist_sync_status::{PlaylistSyncStatus, PlaylistSyncStatusLog};
pub use plugin_install_review::PluginInstallReview;
pub use post_process::{PostProcess, PostProcessLog};
pub use provider_migration_plan_row::ProviderMigrationPlanRow;
pub use queue_monitor::QueueMonitor;
pub use season::Season;
pub use series::{Series, SeriesPolicy};
pub use source_category::SourceCategory;
pub use source_group::SourceGroup;
pub use stream_file_setting::StreamFileSetting;
pub use stream_watch_session::StreamWatchSession;
pub use strm_file_mapping::StrmFileMapping;
pub use sync_run::{Phase as SyncRunPhase, SyncRun};
pub use table_column_preference::TableColumnPreference;
pub use tv_device::{PushDeviceToken, TvDevice};
pub use user::User;
pub use viewer::{
    PLAYLIST_KINDS, PlaylistViewer, ViewerFavorite, ViewerSportsFollow, ViewerWatchProgress, serialize_date,
};
pub use watch_history::{WatchHistoryIntegration, WatchHistoryProvider, WatchHistorySyncState};
