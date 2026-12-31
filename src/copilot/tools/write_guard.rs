//! What the Copilot's tools may write for a user who isn't an admin. The tools write columns
//! directly, past the checks the app's forms make, so only plain values and links to the user's
//! own records are taken here; anything a form validates (addresses, folders, commands, JSON
//! settings, secrets) is left to its page.

use laravel::db::{self, col};

use crate::models::User;

/// The tables a write may reach, and the permission their page needs.
const TABLES: &[(&str, Option<&str>)] = &[
    ("playlists", None),
    ("merged_playlists", None),
    ("custom_playlists", None),
    ("playlist_aliases", None),
    ("playlist_auths", None),
    ("epgs", None),
    ("epg_maps", None),
    ("epg_channels", None),
    ("channels", None),
    ("groups", None),
    ("series", None),
    ("categories", None),
    ("aed_profiles", None),
    ("networks", Some("use_integrations")),
    ("media_server_integrations", Some("use_integrations")),
    ("stream_profiles", Some("use_proxy")),
    ("stream_file_settings", Some("use_stream_file_sync")),
    ("post_processes", Some("use_tools")),
    ("channel_scrubbers", Some("use_scrubber")),
];

/// The permission the page needs of a table no write may reach.
const PAGES: &[(&str, &str)] = &[
    ("dvr_settings", "use_dvr"),
    ("dvr_recordings", "use_dvr"),
    ("dvr_recording_rules", "use_dvr"),
    ("aio_streams_match_profiles", "use_integrations"),
    ("arr_integrations", "use_integrations"),
    ("arr_queue_events", "use_integrations"),
    ("emby_library_mappings", "use_integrations"),
    ("watch_history_integrations", "use_integrations"),
    ("stream_watch_sessions", "use_proxy"),
];

/// The columns linking to another record, and its table.
const LINKS: &[(&str, &str)] = &[
    ("playlist_id", "playlists"),
    ("network_playlist_id", "playlists"),
    ("custom_playlist_id", "custom_playlists"),
    ("merged_playlist_id", "merged_playlists"),
    ("epg_id", "epgs"),
    ("epg_channel_id", "epg_channels"),
    ("group_id", "groups"),
    ("category_id", "categories"),
    ("network_id", "networks"),
    ("catchup_channel_id", "channels"),
    ("aed_profile_id", "aed_profiles"),
    ("stream_file_setting_id", "stream_file_settings"),
    ("stream_profile_id", "stream_profiles"),
    ("vod_stream_profile_id", "stream_profiles"),
    ("else_stream_profile_id", "stream_profiles"),
    ("media_server_integration_id", "media_server_integrations"),
    ("aiostreams_integration_id", "media_server_integrations"),
    ("aio_integration_id", "media_server_integrations"),
    ("tv_client_profile_id", "tv_client_profiles"),
];

/// The text columns that are only ever shown or matched on.
const TEXT: &[&str] = &[
    "name",
    "name_custom",
    "title",
    "title_custom",
    "display_name",
    "display_name_custom",
    "description",
    "stream_id_custom",
    "group",
    "group_name",
    "lang",
    "country",
    "year",
    "rating",
    "edition",
    "plot",
    "genre",
    "release_date",
    "cast",
    "director",
    "youtube_trailer",
    "tmdb_id",
    "tvdb_id",
    "imdb_id",
    "title_regex",
    "time_regex",
    "time_format",
    "source_timezone",
    "date_regex",
    "date_format",
    "team_delimiter",
    "output_timezone",
    "title_format",
    "description_format",
    "no_event_format",
    "pre_event_format",
    "post_event_format",
    "category",
    "sports_title_format",
];

/// Numbers and switches the app keeps for itself, or that are part of an address.
const INTERNAL: &[&str] = &[
    "id",
    "created_at",
    "updated_at",
    "deleted_at",
    "broadcast_pid",
    "is_aio_failover_clone",
    "is_merged",
    "is_network_playlist",
    "port",
];

/// The `information_schema` types of a number, a switch or a date.
const PLAIN_TYPES: &[&str] = &[
    "boolean",
    "smallint",
    "integer",
    "bigint",
    "numeric",
    "real",
    "double precision",
    "date",
    "time without time zone",
    "timestamp without time zone",
    "timestamp with time zone",
];

fn link(column: &str) -> Option<&'static str> {
    LINKS.iter().find(|(name, _)| *name == column).map(|(_, table)| *table)
}

/// Whether the user has the permission a table's own page needs.
pub(super) fn may_open(table: &str, user: &User) -> bool {
    TABLES
        .iter()
        .find(|(name, _)| *name == table)
        .and_then(|(_, permission)| *permission)
        .or_else(|| PAGES.iter().find(|(name, _)| *name == table).map(|(_, needed)| *needed))
        .is_none_or(|permission| user.has_permission(permission))
}

/// The table's columns a user who isn't an admin may set.
pub(super) async fn writable(table: &str) -> laravel::Result<Vec<String>> {
    let columns: Vec<(String, String)> = db::table("information_schema.columns")
        .select(["column_name", "data_type"])
        .filter(col("table_schema").eq("public") & col("table_name").eq(table))
        .order_by(col("ordinal_position").asc())
        .get()
        .await?;
    Ok(columns
        .into_iter()
        .filter(|(name, kind)| {
            let name = name.as_str();
            link(name).is_some()
                || TEXT.contains(&name)
                || (!name.ends_with("_id") && !INTERNAL.contains(&name) && PLAIN_TYPES.contains(&kind.as_str()))
        })
        .map(|(name, _)| name)
        .collect())
}

/// Why this write may not happen, or `None` when it may.
pub(super) async fn refusal(
    table: &str,
    fields: &[(String, Option<String>)],
    user: &User,
) -> laravel::Result<Option<String>> {
    if user.is_admin {
        return Ok(None);
    }
    if !TABLES.iter().any(|(name, _)| *name == table) || !may_open(table, user) {
        return Ok(Some(format!("Only admins can change '{table}' this way.")));
    }
    let writable = writable(table).await?;
    for (column, value) in fields {
        if !writable.contains(column) {
            return Ok(Some(format!(
                "'{column}' can't be set this way. Point the user to the record's page instead."
            )));
        }
        let (Some(linked), Some(value)) = (link(column), value) else {
            continue;
        };
        let owned = match value.parse::<i64>() {
            Ok(id) => {
                db::table(linked)
                    .filter(col("id").eq(id) & col("user_id").eq(user.id))
                    .exists()
                    .await?
            }
            Err(_) => false,
        };
        if !owned {
            return Ok(Some(format!(
                "'{column}' must be the ID of one of the user's own records."
            )));
        }
    }
    Ok(None)
}
