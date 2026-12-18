//! The Xtream API operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/player_api.php", "xtream.api.player", "Xtream API")
            .summary("Xtream API request handler")
            .description("This endpoint serves as the primary interface for Xtream API interactions.\nIt requires authentication via username and password provided as query parameters.\nThe `action` query parameter dictates the specific operation to perform and the structure of the response.\n\nThe `username` and `password` parameters are mandatory for all actions.\n\nYou will use your m3u editor login username (default is admin), and the password will be your playlist unique identifier for the playlist you would like to access via the Xtream API.\n\n## Supported Actions:\n\n### panel (default)\nReturns user authentication info and server details. This is the default action if none is specified. Returns the same response as: `get_user_info`, `get_account_info` and `get_server_info`.\n\n### get_live_streams\nReturns a JSON array of live stream objects. Only enabled, non-VOD channels are included.\nSupports optional category filtering via `category_id` parameter.\nEach stream object contains: `num`, `name`, `stream_type`, `stream_id`, `stream_icon`, `epg_channel_id`,\n`added`, `category_id`, `category_ids`, `tv_archive`, `tv_archive_duration`, `custom_sid`, `thumbnail`, `direct_source`.\n`direct_source` is always an empty string (kept for Xtream compatibility). Clients build playback URLs from `stream_id`, so upstream provider URLs and credentials are never exposed.\nThe `thumbnail` field contains the same value as `stream_icon`.\n`stream_type` is the channel's TVG Type override, else the provider's stream type from the last sync, when it is\none of `live`, `created_live` or `radio_streams`; otherwise it is `live`.\n`tv_archive_duration` is in days. It falls back to `dev.default_epg_catchup_days` (env `DEFAULT_EPG_CATCHUP_DAYS`,\ndefault 7) when `tv_archive` is `1` but the actual retention window is unknown (catchup enabled with no known\nduration), and is `0` when catchup is unavailable or disabled entirely.\n\n### get_vod_streams\nReturns a JSON array of VOD channel objects (movies marked as VOD). Only enabled VOD channels are included.\nSupports optional category filtering via `category_id` parameter.\nEach object contains: `num`, `name`, `title`, `year`, `stream_type` (always \"movie\"), `stream_id`, `stream_icon`,\n`rating`, `rating_5based`, `added`, `category_id`, `category_ids`, `tmdb`, `tmdb_id`, `container_extension`, `custom_sid`, `direct_source`.\n`direct_source` is always an empty string (kept for Xtream compatibility), same as for live streams and series episodes.\n\n### get_series\nReturns a JSON array of series objects. Only enabled series are included.\nSupports optional category filtering via `category_id` parameter.\nEach object contains: `num`, `name`, `series_id`, `cover`, `plot`, `cast`, `director`, `genre`, `releaseDate`,\n`last_modified`, `rating`, `rating_5based`, `backdrop_path`, `tmdb`, `tmdb_id`, `youtube_trailer`, `episode_run_time`,\n`category_id`, `category_ids`.\n\n### get_live_categories\nReturns a JSON array of live stream categories/groups. Only groups with enabled, non-VOD channels are included.\nEach category contains: `category_id`, `category_name`, `parent_id`.\n\n### get_vod_categories\nReturns a JSON array of VOD categories/groups. Only groups with enabled VOD channels are included.\nEach category contains: `category_id`, `category_name`, `parent_id`.\nFor regular Playlist and PlaylistAlias sources, enabled TMDB-derived\n\"dynamic groups\" (Trending, Popular, Top Genre, by Network, by\nStreaming Service) are prepended using reserved category ids (see\nDynamicGroup::XTREAM_CATEGORY_ID_OFFSET).\n\n### get_series_categories\nReturns a JSON array of series categories. Only categories with enabled series are included.\nEach category contains: `category_id`, `category_name`, `parent_id`.\nFor regular Playlist and PlaylistAlias sources, enabled TMDB-derived\n\"dynamic groups\" (Trending, Popular, Top Genre, by Network, by\nStreaming Service) are prepended using reserved category ids.\n\n### get_series_info\nReturns detailed information for a specific series, including its seasons and episodes.\nRequires `series_id` parameter to specify which series to retrieve.\nReturns series info, seasons, and episode details.\n\n### get_vod_info\nReturns detailed information for a specific VOD/movie stream.\nRequires `vod_id` parameter to specify which VOD stream to retrieve.\nReturns movie information and metadata in a structured format.\nUses channel's `info` and `movie_data` fields when available, or builds data from other channel fields.\n\n### get_short_epg\nReturns a limited number of EPG programmes for a specific live stream/channel.\nRequires `stream_id` parameter to specify which channel to retrieve EPG data for.\nSupports optional `limit` parameter (default=4) to control the number of programmes returned.\nReturns programmes from current time onwards, including currently playing programme if any.\nIncludes `now_playing` flag to indicate if the channel is currently streaming.\n\n### get_simple_data_table\nReturns full EPG data for a specific live stream/channel for the current date.\nRequires `stream_id` parameter to specify which channel to retrieve EPG data for.\nReturns all programmes for today with programme details and timing information.\nIncludes `now_playing` flag to indicate if the channel is currently streaming.\n\n### m3u_plus\nRedirects to the `m3u` method to generate an M3U playlist in the M3U Plus format.\n`output` parameter is ignored for this action and will instead use your Playlist configuration for M3U Plus output.\n\n### get_user_info\n### get_account_info\n### get_server_info\nAliases of `panel`: return the same `user_info`, `server_info` and `m3u_editor` objects.\n\n### create_dvr_series_rule\nCreates a Series-type DVR recording rule for a show title. Query parameters:\n  - `title` (string, required): The show title; matched by the chosen match mode.\n  - `channel_id` (int, optional): Pin the rule to a specific playlist channel. **Omit\n    for \"any channel\"** - DvrSchedulerService::resolveSeriesEpgScope() then scopes to\n    all EPG-mapped channels in the playlist. `source_channel_id` is intentionally NOT\n    accepted from the API; setting it would narrow scope back to a single channel.\n  - `match_mode` (string, optional, default `contains`): One of `contains`, `exact`,\n    `starts_with`, `tmdb`.\n  - `series_mode` (string, optional): One of `all`, `new_flag`, `unique_se`. Defaults\n    to `dvr_setting.default_series_mode` server-side.\n  - `keep_last` (int, optional): Defaults to `dvr_setting.default_series_keep_last`.\n  - `priority` (int, optional): Defaults to 50 via the column migration default.\n    Clamped 0-100 when supplied. **Omit to inherit the column default; do not send\n    a hardcoded value.**\n  - `start_early_seconds` (int, optional): Seconds to start early; a negative value\n    starts late. Clamped to ±24h. **Omit to inherit\n    `dvr_setting.default_start_early_seconds`** (resolved at runtime). Blank is not\n    coerced to 0 - `0` is a meaningful value (no padding) distinct from \"inherit\".\n  - `end_late_seconds` (int, optional): Seconds to end late; a negative value finishes\n    early. Clamped to ±24h. Same omit-to-inherit semantics as `start_early_seconds`.\nReturns `{success: true, rule_id: <int>}`. Returns 409 `{error, rule_id, duplicate: true}`\nwhen a Series rule for the same normalized title already exists under this DVR\nsetting (+ auth).\n\n### update_dvr_series_rule\nUpdates an existing Series-type DVR recording rule in place - never delete-and-recreate,\nbecause deleting a rule cascades to its recordings and destroys recording history (and\nchanges the rule id). Query parameters:\n  - `rule_id` (int, required): The id of the rule to update.\n  - `channel_id` (int, optional): Pin the rule to a specific playlist channel. **Send as\n    an empty value to switch to \"any channel\"**; the request body/param must be present\n    (even if blank) to distinguish \"set to any channel\" from \"leave channel unchanged\".\n  - `match_mode` (string, optional): One of `contains`, `exact`, `starts_with`, `tmdb`.\n  - `series_mode` (string, optional): One of `all`, `new_flag`, `unique_se`.\n  - `keep_last` (int, optional).\n  - `priority` (int, optional): Clamped 0-100 when supplied.\n  - `start_early_seconds` (int, optional).\n  - `end_late_seconds` (int, optional).\n**Omit-to-inherit on update:** only fields present in the request are applied; fields\nthat are absent are left at their current values. Never send placeholder values - a\nfield you intend to keep must be omitted, not sent as its current value. `series_mode`\nis stored in lockstep with the legacy `new_only` flag (see task 16).\nReturns `{success: true, rule_id: <int>}`.\n\n### search_epg_shows\nSearches EPG programmes across all EPG-mapped channels in the playlist (plus those\nthat aired in the last 24 hours for discoverability) and groups results by\nSeriesKey-normalized title. Query parameter: `q` (string, required, min 2 chars).\nReturns at most 100 results, sorted by next-airing first then by episode count.\nEach result object contains: `normalized_title`, `display_title`, `has_series_rule`\n(bool - whether a Series rule already exists for this title), `series_rule_id` (int|null\n- the existing rule's id when `has_series_rule` is true, for delete-without-round-trip),\n`channel_count`, `channels` (array of `{channel_id, channel_name}`), `episode_count`,\n`next_airing_at` (ISO 8601 or null), `airing_now` (array, programmes currently\nin progress on EPG-mapped channels; empty when none, never null; programmes with\nan unknown `end_time` are excluded since progress can't be confirmed), and\n`recent_episodes` (up to MAX_RECENT_EPISODES airings, upcoming first soonest, then\nmost-recent-past). Entry shape for `airing_now[]` and `recent_episodes[]` is identical.")
            .public()
            .parameters(json!([
                {
                    "name": "username",
                    "in": "query",
                    "required": true,
                    "description": "Your m3u editor login username (default is \"admin\").",
                    "schema": {
                        "type": "string"
                    },
                    "example": "admin"
                },
                {
                    "name": "password",
                    "in": "query",
                    "required": true,
                    "description": "The unique identifier (UUID) of the playlist you want to access via the Xtream API.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "00000000-0000-0000-0000-000000000000"
                },
                {
                    "name": "action",
                    "in": "query",
                    "description": "Determines the API action to perform. Defaults to \"panel\" when omitted. Common values: panel, get_live_streams, get_vod_streams, get_series, get_live_categories, get_vod_categories, get_series_categories, get_series_info, get_vod_info, get_short_epg, get_simple_data_table.",
                    "schema": {
                        "type": "string",
                        "default": "panel"
                    },
                    "example": "get_live_streams"
                },
                {
                    "name": "category_id",
                    "in": "query",
                    "description": "Filter results by category ID. Optional for get_live_streams, get_vod_streams and get_series.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "1"
                },
                {
                    "name": "series_id",
                    "in": "query",
                    "description": "Series ID. Required for the get_series_info action.",
                    "schema": {
                        "type": "integer"
                    },
                    "example": 101
                },
                {
                    "name": "vod_id",
                    "in": "query",
                    "description": "VOD/Movie ID. Required for the get_vod_info action.",
                    "schema": {
                        "type": "integer"
                    },
                    "example": 202
                },
                {
                    "name": "stream_id",
                    "in": "query",
                    "description": "Channel/Stream ID. Required for the get_short_epg and get_simple_data_table actions.",
                    "schema": {
                        "type": "integer"
                    },
                    "example": 303
                },
                {
                    "name": "limit",
                    "in": "query",
                    "description": "Number of EPG programmes to return for get_short_epg. Defaults to 4.",
                    "schema": {
                        "type": "integer",
                        "default": 4
                    },
                    "example": 4
                }
            ]))
            .responses(json!({
                "200": {
                    "description": "The response shape depends on `action`.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "$ref": "#/components/schemas/XtreamPanel"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamLiveStreams"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamVodStreams"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamSeries"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamSeriesInfo"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamLiveCategories"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamVodCategories"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamSeriesCategories"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamShortEpg"
                                    },
                                    {
                                        "$ref": "#/components/schemas/XtreamSimpleDataTable"
                                    }
                                ]
                            }
                        }
                    }
                },
                "400": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Invalid action parameter"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "recording_id parameter is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "channel_id, title, start_time, and end_time are required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "title is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "rule_id parameter is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "q parameter is required (minimum 2 characters)"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "unsupported_api_version"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The requested API version is not supported."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "favorites must be an array"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "stream_id or aio_item_id is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "content_type must be one of live, vod, series, aiostreams"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "series_id is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "content_type and (stream_id or aio_item_id) are required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "content_type and stream_id are required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "name parameter is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "stream_ids parameter is required"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Batch EPG not supported for network playlists"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "stream_id parameter is required for get_simple_data_table action"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "stream_id parameter is required for get_short_epg action"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "person_id or name parameter is required for get_actor_filmography action"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "vod_id parameter is required for get_vod_info action"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "series_id parameter is required for get_series_info action"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    }
                                ]
                            }
                        }
                    }
                },
                "404": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Recording not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "DVR not configured for this playlist"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Channel not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Series rule not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Recording not found or not cancellable"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Recording not found or not deletable"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Viewer not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "mapping_not_found"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The mapping was not found."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "integration_not_found"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The Emby integration was not found."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "request_not_found"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The request was not found."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Network not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Actor not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "VOD not found"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Series not found or not enabled"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    }
                                ]
                            }
                        }
                    }
                },
                "409": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "A recording for this airing already exists"
                                            },
                                            "rule_id": {
                                                "type": "integer"
                                            },
                                            "duplicate": {
                                                "type": "boolean"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "rule_id",
                                            "duplicate"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "A series rule for this show already exists"
                                            },
                                            "rule_id": {
                                                "type": "integer"
                                            },
                                            "duplicate": {
                                                "type": "boolean"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "rule_id",
                                            "duplicate"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "stale_revision"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The reported revision is not current."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "request_not_dismissible"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "Only completed or rejected requests can be dismissed."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    }
                                ]
                            }
                        }
                    }
                },
                "422": {
                    "description": "Validation error",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Concurrent recording limit reached"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "DVR is not enabled for this playlist"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string"
                                            },
                                            "code": {
                                                "type": "string",
                                                "const": "invalid_padding"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "code"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Recordings can be at most 24 hours long"
                                            },
                                            "code": {
                                                "type": "string",
                                                "const": "duration_too_long"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "code"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "The requested recording window has already ended"
                                            },
                                            "code": {
                                                "type": "string",
                                                "const": "window_in_past"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "code"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "end_time must be after start_time"
                                            },
                                            "code": {
                                                "type": "string",
                                                "const": "invalid_time_window"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "code"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "start_time and end_time must be ISO 8601 date-times"
                                            },
                                            "code": {
                                                "type": "string",
                                                "const": "invalid_datetime"
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "code"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Invalid parameters"
                                            },
                                            "fields": {
                                                "type": "array",
                                                "items": {
                                                    "type": "string"
                                                }
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "fields"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Invalid parameters"
                                            },
                                            "fields": {
                                                "type": "array",
                                                "prefixItems": [
                                                    {
                                                        "type": "string",
                                                        "const": "league"
                                                    }
                                                ],
                                                "minItems": 1,
                                                "maxItems": 1
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "fields"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Invalid parameters"
                                            },
                                            "fields": {
                                                "anyOf": [
                                                    {
                                                        "type": "array",
                                                        "items": {
                                                            "type": "string"
                                                        }
                                                    },
                                                    {
                                                        "type": "array",
                                                        "prefixItems": [
                                                            {
                                                                "type": "string",
                                                                "const": "team_key"
                                                            }
                                                        ],
                                                        "minItems": 1,
                                                        "maxItems": 1
                                                    }
                                                ]
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "fields"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Invalid parameters"
                                            },
                                            "fields": {
                                                "type": "array",
                                                "prefixItems": [
                                                    {
                                                        "type": "string",
                                                        "const": "follows"
                                                    }
                                                ],
                                                "minItems": 1,
                                                "maxItems": 1
                                            }
                                        },
                                        "required": [
                                            "error",
                                            "fields"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "sync_failed"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The companion reported a failed sync."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "invalid_request"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The request parameters are invalid."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "invalid_request"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The request parameters are invalid."
                                                    },
                                                    "fields": {
                                                        "type": "array",
                                                        "items": {
                                                            "type": "string"
                                                        }
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message",
                                                    "fields"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "message": {
                                                "type": "string",
                                                "description": "Errors overview."
                                            },
                                            "errors": {
                                                "type": "object",
                                                "description": "A detailed description of each field that failed validation.",
                                                "additionalProperties": {
                                                    "type": "array",
                                                    "items": {
                                                        "type": "string"
                                                    }
                                                }
                                            }
                                        },
                                        "required": [
                                            "message",
                                            "errors"
                                        ]
                                    }
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "DVR access denied"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Sports is not enabled"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "library_publishing_unavailable"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "Managed library publishing is not available for these credentials."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "request_access_denied"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "Content requests are not available for these credentials."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    }
                                ]
                            }
                        }
                    }
                },
                "503": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "api_version": {
                                        "type": "integer",
                                        "const": 1
                                    },
                                    "error": {
                                        "type": "object",
                                        "properties": {
                                            "code": {
                                                "type": "string",
                                                "const": "providers_unavailable"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "All request providers are temporarily unavailable."
                                            }
                                        },
                                        "required": [
                                            "code",
                                            "message"
                                        ]
                                    }
                                },
                                "required": [
                                    "api_version",
                                    "error"
                                ]
                            }
                        }
                    }
                },
                "500": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "error": {
                                        "type": "string",
                                        "const": "Failed to fetch VOD metadata"
                                    }
                                },
                                "required": [
                                    "error"
                                ]
                            }
                        }
                    }
                },
                "429": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "api_version": {
                                        "type": "integer",
                                        "const": 1
                                    },
                                    "error": {
                                        "type": "object",
                                        "properties": {
                                            "code": {
                                                "type": "string",
                                                "const": "rate_limited"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "Too many requests. Please try again later."
                                            }
                                        },
                                        "required": [
                                            "code",
                                            "message"
                                        ]
                                    }
                                },
                                "required": [
                                    "api_version",
                                    "error"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "error": {
                                                "type": "string",
                                                "const": "Unauthorized"
                                            }
                                        },
                                        "required": [
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "api_version": {
                                                "type": "integer",
                                                "const": 1
                                            },
                                            "error": {
                                                "type": "object",
                                                "properties": {
                                                    "code": {
                                                        "type": "string",
                                                        "const": "authentication_failed"
                                                    },
                                                    "message": {
                                                        "type": "string",
                                                        "const": "The credentials are invalid."
                                                    }
                                                },
                                                "required": [
                                                    "code",
                                                    "message"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "api_version",
                                            "error"
                                        ]
                                    }
                                ]
                            }
                        }
                    }
                }
            })),
    ]
}
