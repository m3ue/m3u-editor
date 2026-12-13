//! The named response schemas (`components.schemas`) the operations reference, and the shared
//! error responses (`components.responses`).

use serde_json::{Value, json};

pub(super) fn schemas() -> Vec<(&'static str, Value)> {
    vec![
        ("Channel", channel()),
        ("ChannelDetail", channel_detail()),
        ("ChannelFailover", channel_failover()),
        ("CustomPlaylistChannel", custom_playlist_channel()),
        ("CustomPlaylistGroup", custom_playlist_group()),
        ("EpgSummary", epg_summary()),
        ("Group", group()),
        ("GroupSummary", group_summary()),
        ("PlaylistSummary", playlist_summary()),
        ("Recording", recording()),
        ("SeriesRule", series_rule()),
        ("SeriesRuleMatch", series_rule_match()),
        ("XtreamLiveCategories", xtream_live_categories()),
        ("XtreamLiveCategory", xtream_live_category()),
        ("XtreamLiveStream", xtream_live_stream()),
        ("XtreamLiveStreams", xtream_live_streams()),
        ("XtreamPanel", xtream_panel()),
        ("XtreamSeries", xtream_series()),
        ("XtreamSeriesCategories", xtream_series_categories()),
        ("XtreamSeriesCategory", xtream_series_category()),
        ("XtreamSeriesInfo", xtream_series_info()),
        ("XtreamSeriesItem", xtream_series_item()),
        ("XtreamShortEpg", xtream_short_epg()),
        ("XtreamSimpleDataTable", xtream_simple_data_table()),
        ("XtreamVodCategories", xtream_vod_categories()),
        ("XtreamVodCategory", xtream_vod_category()),
        ("XtreamVodStream", xtream_vod_stream()),
        ("XtreamVodStreams", xtream_vod_streams()),
    ]
}

fn channel() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "title": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "name": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "logo": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "url": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "stream_id": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "enabled": {
                "type": "boolean"
            },
            "is_vod": {
                "type": "boolean"
            },
            "channel_number": {
                "type": [
                    "integer",
                    "null"
                ]
            },
            "channel_minor": {
                "type": [
                    "integer",
                    "null"
                ],
                "description": "Sub-channel part of an over-the-air number (the 1 in \"5.1\")."
            },
            "group": {
                "type": [
                    "object",
                    "null"
                ],
                "description": "The channel's group, or null when it has none.",
                "properties": {
                    "id": {
                        "type": "integer"
                    },
                    "name": {
                        "type": "string"
                    }
                },
                "required": [
                    "id",
                    "name"
                ]
            },
            "proxy_url": {
                "type": "string"
            },
            "playlist": {
                "type": [
                    "object",
                    "null"
                ],
                "description": "The playlist (or custom playlist) the channel belongs to.",
                "properties": {
                    "id": {
                        "type": "integer"
                    },
                    "name": {
                        "type": "string"
                    },
                    "uuid": {
                        "type": "string"
                    },
                    "proxy_enabled": {
                        "type": "boolean"
                    }
                },
                "required": [
                    "id",
                    "name",
                    "uuid",
                    "proxy_enabled"
                ]
            }
        },
        "required": [
            "id",
            "title",
            "name",
            "logo",
            "url",
            "stream_id",
            "enabled",
            "is_vod",
            "channel_number",
            "channel_minor",
            "group",
            "proxy_url",
            "playlist"
        ],
        "title": "Channel"
    })
}

fn channel_detail() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "title": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "title_original": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "name": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "name_original": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "logo": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "logo_internal": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "url": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "url_original": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "stream_id": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "stream_id_original": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "enabled": {
                "type": "boolean"
            },
            "is_vod": {
                "type": "boolean"
            },
            "channel_number": {
                "type": [
                    "integer",
                    "null"
                ]
            },
            "channel_minor": {
                "type": [
                    "integer",
                    "null"
                ],
                "description": "Sub-channel part of an over-the-air number (the 1 in \"5.1\")."
            },
            "sort_order": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "catchup": {
                "type": [
                    "string",
                    "boolean"
                ]
            },
            "shift": {
                "type": "integer"
            },
            "tvg_shift": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "tvg_type": {
                "type": [
                    "string",
                    "null"
                ],
                "description": "User-set stream type override (e.g. \"live\", \"movies\", \"radio_streams\"), or null."
            },
            "stream_type": {
                "type": [
                    "string",
                    "null"
                ],
                "description": "Stream type reported by the provider on the last sync (M3U `tvg-type` or Xtream\n`stream_type`), or null. `tvg_type` takes precedence over it on output."
            },
            "logo_type": {
                "type": [
                    "string",
                    "null"
                ],
                "enum": [
                    "channel",
                    "epg",
                    null
                ]
            },
            "use_epg_logo": {
                "type": "boolean"
            },
            "epg_map_enabled": {
                "type": "boolean"
            },
            "proxy_url": {
                "type": "string"
            },
            "epg": {
                "type": [
                    "object",
                    "null"
                ],
                "description": "The mapped EPG channel, or null when unmapped.",
                "properties": {
                    "channel_id": {
                        "type": "integer",
                        "description": "EPG channel record id."
                    },
                    "epg_id": {
                        "type": "string",
                        "description": "The tvg-id from the EPG source."
                    },
                    "name": {
                        "type": [
                            "string",
                            "null"
                        ]
                    }
                },
                "required": [
                    "channel_id",
                    "epg_id",
                    "name"
                ]
            },
            "epg_channel_id": {
                "type": [
                    "integer",
                    "null"
                ]
            },
            "group_title": {
                "type": [
                    "string",
                    "null"
                ],
                "description": "The group title stored on the channel."
            },
            "group": {
                "type": [
                    "object",
                    "null"
                ],
                "properties": {
                    "id": {
                        "type": "integer"
                    },
                    "name": {
                        "type": "string"
                    }
                },
                "required": [
                    "id",
                    "name"
                ]
            },
            "playlist": {
                "type": [
                    "object",
                    "null"
                ],
                "properties": {
                    "id": {
                        "type": "integer"
                    },
                    "name": {
                        "type": "string"
                    },
                    "uuid": {
                        "type": "string"
                    },
                    "proxy_enabled": {
                        "type": "boolean"
                    }
                },
                "required": [
                    "id",
                    "name",
                    "uuid",
                    "proxy_enabled"
                ]
            },
            "failovers": {
                "type": "array",
                "items": {
                    "$ref": "#/components/schemas/ChannelFailover"
                }
            },
            "metadata": {
                "type": "object",
                "properties": {
                    "year": {
                        "type": [
                            "integer",
                            "null"
                        ]
                    },
                    "rating": {
                        "type": [
                            "string",
                            "null"
                        ]
                    },
                    "rating_5based": {
                        "type": [
                            "string",
                            "null"
                        ]
                    },
                    "has_info": {
                        "type": "boolean"
                    }
                },
                "required": [
                    "year",
                    "rating",
                    "rating_5based",
                    "has_info"
                ]
            },
            "created_at": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time"
            },
            "updated_at": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time"
            }
        },
        "required": [
            "id",
            "title",
            "title_original",
            "name",
            "name_original",
            "logo",
            "logo_internal",
            "url",
            "url_original",
            "stream_id",
            "stream_id_original",
            "enabled",
            "is_vod",
            "channel_number",
            "channel_minor",
            "sort_order",
            "catchup",
            "shift",
            "tvg_shift",
            "tvg_type",
            "stream_type",
            "logo_type",
            "use_epg_logo",
            "epg_map_enabled",
            "proxy_url",
            "epg",
            "epg_channel_id",
            "group_title",
            "group",
            "playlist",
            "failovers",
            "metadata",
            "created_at",
            "updated_at"
        ],
        "title": "ChannelDetail"
    })
}

fn channel_failover() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "title": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "priority": {
                "type": "integer",
                "description": "Failover order, lowest first."
            }
        },
        "required": [
            "id",
            "title",
            "priority"
        ],
        "title": "ChannelFailover"
    })
}

fn custom_playlist_channel() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "title": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "enabled": {
                "type": "boolean"
            },
            "is_vod": {
                "type": "boolean"
            },
            "group": {
                "type": [
                    "string",
                    "null"
                ],
                "description": "The channel's custom group tag in this playlist, if any."
            },
            "channel_number": {
                "type": [
                    "integer",
                    "null"
                ],
                "description": "Per-playlist channel number."
            },
            "channel_minor": {
                "type": [
                    "integer",
                    "null"
                ],
                "description": "Sub-channel part of the per-playlist number (the 1 in \"5.1\")."
            },
            "sort": {
                "description": "Per-playlist sort order.",
                "type": [
                    "number",
                    "null"
                ]
            }
        },
        "required": [
            "id",
            "title",
            "enabled",
            "is_vod",
            "group",
            "channel_number",
            "channel_minor",
            "sort"
        ],
        "title": "CustomPlaylistChannel"
    })
}

fn custom_playlist_group() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "name": {
                "type": "string"
            },
            "order_column": {
                "type": [
                    "integer",
                    "null"
                ],
                "description": "Sort position, matching the UI's drag-to-reorder."
            }
        },
        "required": [
            "id",
            "name",
            "order_column"
        ],
        "title": "CustomPlaylistGroup"
    })
}

fn epg_summary() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {
                "type": "string"
            },
            "uuid": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "channel_count": {
                "type": "integer"
            },
            "last_sync": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time"
            },
            "status": {
                "type": "string"
            },
            "source_type": {
                "type": "string"
            },
            "is_processing": {
                "type": "boolean"
            }
        },
        "required": [
            "name",
            "uuid",
            "channel_count",
            "last_sync",
            "status",
            "source_type",
            "is_processing"
        ],
        "title": "EpgSummary"
    })
}

fn group() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "name": {
                "type": "string",
                "description": "The group's effective display name: the custom rename when set, otherwise the provider/default name."
            },
            "sort_order": {
                "description": "Sort position. A decimal column, so some database drivers return it as a string.",
                "type": [
                    "string",
                    "number",
                    "null"
                ]
            },
            "type": {
                "type": "string",
                "enum": [
                    "live",
                    "vod"
                ]
            },
            "enabled": {
                "type": "boolean"
            },
            "custom": {
                "type": "boolean",
                "description": "True for groups created manually (including through the API) rather than by a playlist sync."
            },
            "total_channels": {
                "type": "integer"
            },
            "enabled_channels": {
                "type": "integer"
            },
            "live_channels": {
                "type": "integer"
            },
            "vod_channels": {
                "type": "integer"
            },
            "playlist": {
                "type": [
                    "object",
                    "null"
                ],
                "properties": {
                    "id": {
                        "type": "integer"
                    },
                    "name": {
                        "type": "string"
                    },
                    "uuid": {
                        "type": "string"
                    }
                },
                "required": [
                    "id",
                    "name",
                    "uuid"
                ]
            }
        },
        "required": [
            "id",
            "name",
            "sort_order",
            "type",
            "enabled",
            "custom",
            "total_channels",
            "enabled_channels",
            "live_channels",
            "vod_channels",
            "playlist"
        ],
        "title": "Group"
    })
}

fn group_summary() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "name": {
                "type": "string"
            },
            "sort_order": {
                "description": "Sort position. A decimal column, so some database drivers return it as a string.",
                "type": [
                    "string",
                    "number",
                    "null"
                ]
            },
            "type": {
                "type": "string",
                "enum": [
                    "live",
                    "vod"
                ]
            },
            "total_channels": {
                "type": "integer"
            },
            "enabled_channels": {
                "type": "integer"
            },
            "playlist": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "integer"
                    },
                    "name": {
                        "type": "string"
                    },
                    "uuid": {
                        "type": "string"
                    }
                },
                "required": [
                    "id",
                    "name",
                    "uuid"
                ]
            }
        },
        "required": [
            "id",
            "name",
            "sort_order",
            "type"
        ],
        "title": "GroupSummary"
    })
}

fn playlist_summary() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {
                "type": "string"
            },
            "uuid": {
                "type": "string"
            },
            "type": {
                "type": "string",
                "enum": [
                    "playlist",
                    "custom_playlist",
                    "merged_playlist",
                    "playlist_alias"
                ]
            },
            "total_channels": {
                "type": "integer"
            },
            "enabled_channels": {
                "type": "integer"
            },
            "live_channels": {
                "type": "integer"
            },
            "vod_channels": {
                "type": "integer"
            },
            "groups_count": {
                "type": "integer"
            },
            "proxy_enabled": {
                "type": "boolean"
            },
            "active_streams": {
                "type": "integer",
                "description": "Active proxy streams (cached), or 0 when proxying is off."
            },
            "last_sync": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time",
                "description": "Last sync time. Standard playlists only, null otherwise."
            },
            "status": {
                "type": [
                    "string",
                    "null"
                ],
                "description": "Sync status. Standard playlists only, null otherwise."
            },
            "source_type": {
                "type": [
                    "string",
                    "null"
                ],
                "description": "Source type (e.g. `m3u`, `xtream`). Standard playlists only, null otherwise."
            }
        },
        "required": [
            "name",
            "uuid",
            "type",
            "total_channels",
            "enabled_channels",
            "live_channels",
            "vod_channels",
            "groups_count",
            "proxy_enabled",
            "active_streams",
            "last_sync",
            "status",
            "source_type"
        ],
        "title": "PlaylistSummary"
    })
}

fn recording() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "channel": {
                "type": [
                    "integer",
                    "null"
                ],
                "description": "Channel id the recording is on."
            },
            "start_time": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time"
            },
            "end_time": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time"
            },
            "task_id": {
                "type": "null",
                "description": "Always null. Kept for Dispatcharr compatibility."
            },
            "custom_properties": {
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": [
                            "scheduled",
                            "recording",
                            "completed",
                            "stopped",
                            "interrupted"
                        ]
                    },
                    "program": {
                        "type": "object",
                        "properties": {
                            "id": {
                                "type": "null",
                                "description": "Always null. Kept for Dispatcharr compatibility."
                            },
                            "tvg_id": {
                                "type": [
                                    "string",
                                    "null"
                                ]
                            },
                            "title": {
                                "type": "string"
                            },
                            "sub_title": {
                                "type": [
                                    "string",
                                    "null"
                                ]
                            },
                            "description": {
                                "type": [
                                    "string",
                                    "null"
                                ]
                            },
                            "start_time": {
                                "type": [
                                    "string",
                                    "null"
                                ],
                                "format": "date-time"
                            },
                            "end_time": {
                                "type": [
                                    "string",
                                    "null"
                                ],
                                "format": "date-time"
                            },
                            "season": {
                                "type": [
                                    "integer",
                                    "null"
                                ]
                            },
                            "episode": {
                                "type": [
                                    "integer",
                                    "null"
                                ]
                            }
                        },
                        "required": [
                            "id",
                            "tvg_id",
                            "title",
                            "sub_title",
                            "description",
                            "start_time",
                            "end_time",
                            "season",
                            "episode"
                        ]
                    },
                    "season": {
                        "type": [
                            "integer",
                            "null"
                        ]
                    },
                    "episode": {
                        "type": [
                            "integer",
                            "null"
                        ]
                    },
                    "rating": {
                        "type": [
                            "string",
                            "null"
                        ]
                    },
                    "poster_url": {
                        "type": [
                            "string",
                            "null"
                        ],
                        "description": "Best available artwork, routed through the logo proxy when the owning playlist has it enabled."
                    },
                    "file_url": {
                        "type": [
                            "string",
                            "null"
                        ],
                        "description": "Live HLS playlist while recording, the file endpoint once completed, otherwise null."
                    },
                    "output_file_url": {
                        "type": [
                            "string",
                            "null"
                        ],
                        "description": "The file endpoint once completed, otherwise null."
                    },
                    "file_name": {
                        "type": [
                            "string",
                            "null"
                        ]
                    },
                    "bytes_written": {
                        "type": [
                            "integer",
                            "null"
                        ]
                    },
                    "started_at": {
                        "type": [
                            "string",
                            "null"
                        ],
                        "format": "date-time"
                    },
                    "ended_at": {
                        "type": [
                            "string",
                            "null"
                        ],
                        "format": "date-time"
                    },
                    "interrupted_reason": {
                        "type": [
                            "string",
                            "null"
                        ],
                        "description": "Failure reason when the status is `interrupted`."
                    },
                    "uuid": {
                        "type": "string"
                    }
                },
                "required": [
                    "status",
                    "program",
                    "season",
                    "episode",
                    "rating",
                    "poster_url",
                    "file_url",
                    "output_file_url",
                    "file_name",
                    "bytes_written",
                    "started_at",
                    "ended_at",
                    "interrupted_reason",
                    "uuid"
                ]
            }
        },
        "required": [
            "id",
            "channel",
            "start_time",
            "end_time",
            "task_id",
            "custom_properties"
        ],
        "title": "Recording"
    })
}

fn series_rule() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "tvg_id": {
                "type": "string",
                "description": "EPG channel id of the pinned channel, or an empty string when the rule matches any channel."
            },
            "mode": {
                "type": "string",
                "enum": [
                    "all",
                    "new"
                ]
            },
            "title": {
                "type": "string"
            },
            "title_mode": {
                "type": "string",
                "enum": [
                    "exact",
                    "contains"
                ]
            },
            "description": {
                "type": "string",
                "description": "Always empty. Description matching is not supported.",
                "const": ""
            },
            "description_mode": {
                "type": "string",
                "const": "contains"
            },
            "channel_id": {
                "type": "integer",
                "description": "Channel the rule is pinned to. Omitted when the rule matches any channel."
            },
            "enabled": {
                "type": "boolean"
            }
        },
        "required": [
            "id",
            "tvg_id",
            "mode",
            "title_mode",
            "description",
            "description_mode",
            "enabled"
        ],
        "title": "SeriesRule"
    })
}

fn series_rule_match() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer"
            },
            "tvg_id": {
                "type": "string"
            },
            "title": {
                "type": "string"
            },
            "sub_title": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "description": {
                "type": [
                    "string",
                    "null"
                ]
            },
            "start_time": {
                "type": "string",
                "format": "date-time"
            },
            "end_time": {
                "type": [
                    "string",
                    "null"
                ],
                "format": "date-time"
            },
            "season": {
                "type": [
                    "integer",
                    "null"
                ]
            },
            "episode": {
                "type": [
                    "integer",
                    "null"
                ]
            },
            "is_new": {
                "type": "boolean"
            },
            "will_record": {
                "type": "string",
                "description": "False when the rule would skip this airing because the episode is already recorded or scheduled."
            }
        },
        "required": [
            "id",
            "tvg_id",
            "title",
            "sub_title",
            "description",
            "start_time",
            "end_time",
            "season",
            "episode",
            "is_new",
            "will_record"
        ],
        "title": "SeriesRuleMatch"
    })
}

fn xtream_live_categories() -> Value {
    json!({
        "type": "array",
        "description": "Returned by `get_live_categories`. Live categories.",
        "examples": [
            [
                {
                    "category_id": "1",
                    "category_name": "News",
                    "parent_id": 0
                },
                {
                    "category_id": "2",
                    "category_name": "Sports",
                    "parent_id": 0
                }
            ]
        ],
        "items": {
            "$ref": "#/components/schemas/XtreamLiveCategory"
        },
        "title": "XtreamLiveCategories"
    })
}

fn xtream_live_category() -> Value {
    json!({
        "type": "object",
        "properties": {
            "category_id": {
                "type": "string"
            },
            "category_name": {
                "type": "string"
            },
            "parent_id": {
                "type": "integer"
            }
        },
        "required": [
            "category_id",
            "category_name",
            "parent_id"
        ],
        "title": "XtreamLiveCategory"
    })
}

fn xtream_live_stream() -> Value {
    json!({
        "type": "object",
        "properties": {
            "num": {
                "type": "integer"
            },
            "name": {
                "type": "string"
            },
            "stream_type": {
                "type": "string"
            },
            "stream_id": {
                "type": "integer"
            },
            "stream_icon": {
                "type": "string"
            },
            "epg_channel_id": {
                "type": "string"
            },
            "added": {
                "type": "string"
            },
            "category_id": {
                "type": "string"
            },
            "category_ids": {
                "type": "array",
                "items": {
                    "type": "integer"
                }
            },
            "tv_archive": {
                "type": "integer"
            },
            "tv_archive_duration": {
                "type": "integer"
            },
            "custom_sid": {
                "type": "string"
            },
            "thumbnail": {
                "type": "string"
            },
            "direct_source": {
                "type": "string"
            }
        },
        "required": [
            "num",
            "name",
            "stream_type",
            "stream_id",
            "stream_icon",
            "epg_channel_id",
            "added",
            "category_id",
            "category_ids",
            "tv_archive",
            "tv_archive_duration",
            "custom_sid",
            "thumbnail",
            "direct_source"
        ],
        "title": "XtreamLiveStream"
    })
}

fn xtream_live_streams() -> Value {
    json!({
        "type": "array",
        "description": "Returned by `get_live_streams`. Enabled live channels, optionally filtered by `category_id`.",
        "examples": [
            [
                {
                    "num": 1,
                    "name": "CNN HD",
                    "stream_type": "live",
                    "stream_id": 12345,
                    "stream_icon": "https://example.com/logos/cnn.png",
                    "epg_channel_id": "cnn.us",
                    "added": "1640995200",
                    "category_id": "1",
                    "category_ids": [
                        1
                    ],
                    "tv_archive": 1,
                    "tv_archive_duration": 7,
                    "custom_sid": "cnn-hd",
                    "thumbnail": "https://example.com/logos/cnn.png",
                    "direct_source": ""
                }
            ]
        ],
        "items": {
            "$ref": "#/components/schemas/XtreamLiveStream"
        },
        "title": "XtreamLiveStreams"
    })
}

fn xtream_panel() -> Value {
    json!({
        "type": "object",
        "description": "Returned by `panel (default), get_user_info, get_account_info, get_server_info`. Account and server details.",
        "examples": [
            {
                "user_info": {
                    "username": "test_user",
                    "password": "test_pass",
                    "message": "",
                    "auth": 1,
                    "status": "Active",
                    "exp_date": "1767225600",
                    "is_trial": "0",
                    "active_cons": "1",
                    "created_at": "1640995200",
                    "max_connections": "2",
                    "allowed_output_formats": [
                        "m3u8",
                        "ts"
                    ]
                },
                "server_info": {
                    "url": "https://example.com",
                    "port": "443",
                    "https_port": "443",
                    "server_protocol": "https",
                    "rtmp_port": "8001",
                    "timestamp_now": 1719187200,
                    "time_now": "2025-06-20 12:00:00",
                    "timezone": "UTC",
                    "process": true
                },
                "m3u_editor": {
                    "version": "0.13.0",
                    "features": [
                        "viewers",
                        "progress",
                        "dvr"
                    ]
                }
            }
        ],
        "properties": {
            "user_info": {
                "type": "object",
                "properties": {
                    "username": {
                        "type": "string"
                    },
                    "password": {
                        "type": "string"
                    },
                    "message": {
                        "type": "string"
                    },
                    "auth": {
                        "type": "integer"
                    },
                    "status": {
                        "type": "string"
                    },
                    "exp_date": {
                        "type": "string"
                    },
                    "is_trial": {
                        "type": "string"
                    },
                    "active_cons": {
                        "type": "string"
                    },
                    "created_at": {
                        "type": "string"
                    },
                    "max_connections": {
                        "type": "string"
                    },
                    "allowed_output_formats": {
                        "type": "array",
                        "items": {
                            "type": "string"
                        }
                    }
                },
                "required": [
                    "username",
                    "password",
                    "message",
                    "auth",
                    "status",
                    "exp_date",
                    "is_trial",
                    "active_cons",
                    "created_at",
                    "max_connections",
                    "allowed_output_formats"
                ]
            },
            "server_info": {
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string"
                    },
                    "port": {
                        "type": "string"
                    },
                    "https_port": {
                        "type": "string"
                    },
                    "server_protocol": {
                        "type": "string"
                    },
                    "rtmp_port": {
                        "type": "string"
                    },
                    "timestamp_now": {
                        "type": "integer"
                    },
                    "time_now": {
                        "type": "string"
                    },
                    "timezone": {
                        "type": "string"
                    },
                    "process": {
                        "type": "boolean"
                    }
                },
                "required": [
                    "url",
                    "port",
                    "https_port",
                    "server_protocol",
                    "rtmp_port",
                    "timestamp_now",
                    "time_now",
                    "timezone",
                    "process"
                ]
            },
            "m3u_editor": {
                "type": "object",
                "properties": {
                    "version": {
                        "type": "string"
                    },
                    "features": {
                        "type": "array",
                        "items": {
                            "type": "string"
                        }
                    }
                },
                "required": [
                    "version",
                    "features"
                ]
            }
        },
        "required": [
            "user_info",
            "server_info",
            "m3u_editor"
        ],
        "title": "XtreamPanel"
    })
}

fn xtream_series() -> Value {
    json!({
        "type": "array",
        "description": "Returned by `get_series`. Enabled series, optionally filtered by `category_id`.",
        "examples": [
            [
                {
                    "num": 1,
                    "name": "Breaking Bad",
                    "series_id": 101,
                    "cover": "https://example.com/covers/breaking_bad.jpg",
                    "plot": "A high school chemistry teacher turned meth cook...",
                    "cast": "Bryan Cranston, Aaron Paul",
                    "director": "Vince Gilligan",
                    "genre": "Crime, Drama",
                    "releaseDate": "2008-01-20",
                    "last_modified": "1640995200",
                    "rating": "9.5",
                    "rating_5based": 4.75,
                    "backdrop_path": [
                        "https://example.com/backdrops/breaking_bad.jpg"
                    ],
                    "tmdb": "1396",
                    "tmdb_id": 1396,
                    "youtube_trailer": "HhesaQXLuRY",
                    "episode_run_time": "47",
                    "mpaa_rating": "TV-MA",
                    "category_id": "2",
                    "category_ids": [
                        2
                    ]
                }
            ]
        ],
        "items": {
            "$ref": "#/components/schemas/XtreamSeriesItem"
        },
        "title": "XtreamSeries"
    })
}

fn xtream_series_categories() -> Value {
    json!({
        "type": "array",
        "description": "Returned by `get_series_categories`. Series categories.",
        "examples": [
            [
                {
                    "category_id": "1",
                    "category_name": "Drama Series",
                    "parent_id": 0
                },
                {
                    "category_id": "2",
                    "category_name": "Comedy Series",
                    "parent_id": 0
                }
            ]
        ],
        "items": {
            "$ref": "#/components/schemas/XtreamSeriesCategory"
        },
        "title": "XtreamSeriesCategories"
    })
}

fn xtream_series_category() -> Value {
    json!({
        "type": "object",
        "properties": {
            "category_id": {
                "type": "string"
            },
            "category_name": {
                "type": "string"
            },
            "parent_id": {
                "type": "integer"
            }
        },
        "required": [
            "category_id",
            "category_name",
            "parent_id"
        ],
        "title": "XtreamSeriesCategory"
    })
}

fn xtream_series_info() -> Value {
    json!({
        "type": "object",
        "description": "Returned by `get_series_info`. A series with its seasons, and its episodes grouped by season number.",
        "examples": [
            {
                "info": {
                    "name": "Breaking Bad",
                    "cover": "https://example.com/covers/breaking_bad.jpg",
                    "plot": "A high school chemistry teacher turned meth cook...",
                    "cast": "Bryan Cranston, Aaron Paul",
                    "director": "Vince Gilligan",
                    "genre": "Crime, Drama",
                    "releaseDate": "2008-01-20",
                    "last_modified": "1640995200",
                    "rating": "9.5",
                    "rating_5based": 4.75,
                    "backdrop_path": [
                        "https://example.com/backdrops/breaking_bad.jpg"
                    ],
                    "tmdb": "1396",
                    "tmdb_id": 1396,
                    "youtube_trailer": "HhesaQXLuRY",
                    "episode_run_time": "47",
                    "category_id": "2"
                },
                "episodes": {
                    "1": [
                        {
                            "id": "1001",
                            "episode_num": 1,
                            "title": "Pilot",
                            "container_extension": "mkv",
                            "info": {
                                "release_date": "2008-01-20",
                                "duration_secs": 3480,
                                "duration": "00:58:00",
                                "rating": "8.2",
                                "season": "1",
                                "tmdb_id": "62085",
                                "movie_image": "https://example.com/images/breaking_bad_s01e01.jpg",
                                "cover_big": "https://example.com/images/breaking_bad_s01e01.jpg",
                                "plot": "A chemistry teacher diagnosed with terminal cancer turns to manufacturing methamphetamine."
                            },
                            "added": "1640995200",
                            "season": 1,
                            "custom_sid": "",
                            "stream_id": 1001,
                            "direct_source": ""
                        }
                    ]
                },
                "seasons": [
                    {
                        "name": "Season 1",
                        "episode_count": 7,
                        "overview": "",
                        "air_date": "2008-01-20",
                        "cover": "https://example.com/covers/breaking_bad_s01.jpg",
                        "cover_tmdb": "https://example.com/covers/breaking_bad_s01_tmdb.jpg",
                        "season_number": 1,
                        "cover_big": "https://example.com/covers/breaking_bad_s01.jpg",
                        "releaseDate": "2008-01-20",
                        "duration": "0",
                        "youtube_trailer": "https://www.youtube.com/watch?v=HhesaQXLuRY"
                    }
                ]
            }
        ],
        "properties": {
            "info": {
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string"
                    },
                    "cover": {
                        "type": "string"
                    },
                    "plot": {
                        "type": "string"
                    },
                    "cast": {
                        "type": "string"
                    },
                    "director": {
                        "type": "string"
                    },
                    "genre": {
                        "type": "string"
                    },
                    "releaseDate": {
                        "type": "string"
                    },
                    "last_modified": {
                        "type": "string"
                    },
                    "rating": {
                        "type": "string"
                    },
                    "rating_5based": {
                        "type": "number"
                    },
                    "backdrop_path": {
                        "type": "array",
                        "items": {
                            "type": "string"
                        }
                    },
                    "tmdb": {
                        "type": "string"
                    },
                    "tmdb_id": {
                        "type": "integer"
                    },
                    "youtube_trailer": {
                        "type": "string"
                    },
                    "episode_run_time": {
                        "type": "string"
                    },
                    "category_id": {
                        "type": "string"
                    }
                },
                "required": [
                    "name",
                    "cover",
                    "plot",
                    "cast",
                    "director",
                    "genre",
                    "releaseDate",
                    "last_modified",
                    "rating",
                    "rating_5based",
                    "backdrop_path",
                    "tmdb",
                    "tmdb_id",
                    "youtube_trailer",
                    "episode_run_time",
                    "category_id"
                ]
            },
            "episodes": {
                "type": "object",
                "additionalProperties": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {
                                "type": "string"
                            },
                            "episode_num": {
                                "type": "integer"
                            },
                            "title": {
                                "type": "string"
                            },
                            "container_extension": {
                                "type": "string"
                            },
                            "info": {
                                "type": "object",
                                "properties": {
                                    "release_date": {
                                        "type": "string"
                                    },
                                    "duration_secs": {
                                        "type": "integer"
                                    },
                                    "duration": {
                                        "type": "string"
                                    },
                                    "rating": {
                                        "type": "string"
                                    },
                                    "season": {
                                        "type": "string"
                                    },
                                    "tmdb_id": {
                                        "type": "string"
                                    },
                                    "movie_image": {
                                        "type": "string"
                                    },
                                    "cover_big": {
                                        "type": "string"
                                    },
                                    "plot": {
                                        "type": "string"
                                    }
                                },
                                "required": [
                                    "release_date",
                                    "duration_secs",
                                    "duration",
                                    "rating",
                                    "season",
                                    "tmdb_id",
                                    "movie_image",
                                    "cover_big",
                                    "plot"
                                ]
                            },
                            "added": {
                                "type": "string"
                            },
                            "season": {
                                "type": "integer"
                            },
                            "custom_sid": {
                                "type": "string"
                            },
                            "stream_id": {
                                "type": "integer"
                            },
                            "direct_source": {
                                "type": "string"
                            }
                        },
                        "required": [
                            "id",
                            "episode_num",
                            "title",
                            "container_extension",
                            "info",
                            "added",
                            "season",
                            "custom_sid",
                            "stream_id",
                            "direct_source"
                        ]
                    }
                }
            },
            "seasons": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string"
                        },
                        "episode_count": {
                            "type": "integer"
                        },
                        "overview": {
                            "type": "string"
                        },
                        "air_date": {
                            "type": "string"
                        },
                        "cover": {
                            "type": "string"
                        },
                        "cover_tmdb": {
                            "type": "string"
                        },
                        "season_number": {
                            "type": "integer"
                        },
                        "cover_big": {
                            "type": "string"
                        },
                        "releaseDate": {
                            "type": "string"
                        },
                        "duration": {
                            "type": "string"
                        },
                        "youtube_trailer": {
                            "type": "string"
                        }
                    },
                    "required": [
                        "name",
                        "episode_count",
                        "overview",
                        "air_date",
                        "cover",
                        "cover_tmdb",
                        "season_number",
                        "cover_big",
                        "releaseDate",
                        "duration",
                        "youtube_trailer"
                    ]
                }
            }
        },
        "required": [
            "info",
            "episodes",
            "seasons"
        ],
        "title": "XtreamSeriesInfo"
    })
}

fn xtream_series_item() -> Value {
    json!({
        "type": "object",
        "properties": {
            "num": {
                "type": "integer"
            },
            "name": {
                "type": "string"
            },
            "series_id": {
                "type": "integer"
            },
            "cover": {
                "type": "string"
            },
            "plot": {
                "type": "string"
            },
            "cast": {
                "type": "string"
            },
            "director": {
                "type": "string"
            },
            "genre": {
                "type": "string"
            },
            "releaseDate": {
                "type": "string"
            },
            "last_modified": {
                "type": "string"
            },
            "rating": {
                "type": "string"
            },
            "rating_5based": {
                "type": "number"
            },
            "backdrop_path": {
                "type": "array",
                "items": {
                    "type": "string"
                }
            },
            "tmdb": {
                "type": "string"
            },
            "tmdb_id": {
                "type": "integer"
            },
            "youtube_trailer": {
                "type": "string"
            },
            "episode_run_time": {
                "type": "string"
            },
            "mpaa_rating": {
                "type": "string"
            },
            "category_id": {
                "type": "string"
            },
            "category_ids": {
                "type": "array",
                "items": {
                    "type": "integer"
                }
            }
        },
        "required": [
            "num",
            "name",
            "series_id",
            "cover",
            "plot",
            "cast",
            "director",
            "genre",
            "releaseDate",
            "last_modified",
            "rating",
            "rating_5based",
            "backdrop_path",
            "tmdb",
            "tmdb_id",
            "youtube_trailer",
            "episode_run_time",
            "mpaa_rating",
            "category_id",
            "category_ids"
        ],
        "title": "XtreamSeriesItem"
    })
}

fn xtream_short_epg() -> Value {
    json!({
        "type": "object",
        "description": "Returned by `get_short_epg`. The current and next `limit` programmes for `stream_id`. `poster_url` (portrait) and `backdrop_url` (landscape) are present only when the guide source has that artwork.",
        "examples": [
            {
                "epg_listings": [
                    {
                        "id": "8037716",
                        "epg_id": "8",
                        "title": "Morning News",
                        "subtitle": "",
                        "lang": "en",
                        "start": "2025-08-14 07:00:00",
                        "end": "2025-08-14 07:15:00",
                        "description": "Latest morning news and updates",
                        "channel_id": "cnn.us",
                        "start_timestamp": "1755154800",
                        "stop_timestamp": "1755155700",
                        "now_playing": 1,
                        "has_archive": 0,
                        "poster_url": "https://example.com/art/morning-news-poster.jpg",
                        "backdrop_url": "https://example.com/art/morning-news-wide.jpg"
                    }
                ]
            }
        ],
        "properties": {
            "epg_listings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string"
                        },
                        "epg_id": {
                            "type": "string"
                        },
                        "title": {
                            "type": "string"
                        },
                        "subtitle": {
                            "type": "string"
                        },
                        "lang": {
                            "type": "string"
                        },
                        "start": {
                            "type": "string"
                        },
                        "end": {
                            "type": "string"
                        },
                        "description": {
                            "type": "string"
                        },
                        "channel_id": {
                            "type": "string"
                        },
                        "start_timestamp": {
                            "type": "string"
                        },
                        "stop_timestamp": {
                            "type": "string"
                        },
                        "now_playing": {
                            "type": "integer"
                        },
                        "has_archive": {
                            "type": "integer"
                        },
                        "poster_url": {
                            "type": "string"
                        },
                        "backdrop_url": {
                            "type": "string"
                        }
                    },
                    "required": [
                        "id",
                        "epg_id",
                        "title",
                        "subtitle",
                        "lang",
                        "start",
                        "end",
                        "description",
                        "channel_id",
                        "start_timestamp",
                        "stop_timestamp",
                        "now_playing",
                        "has_archive",
                        "poster_url",
                        "backdrop_url"
                    ]
                }
            }
        },
        "required": [
            "epg_listings"
        ],
        "title": "XtreamShortEpg"
    })
}

fn xtream_simple_data_table() -> Value {
    json!({
        "type": "object",
        "description": "Returned by `get_simple_data_table`. The full guide for `stream_id`. `title` and `description` are base64 encoded.",
        "examples": [
            {
                "epg_listings": [
                    {
                        "id": "8037716",
                        "epg_id": "8",
                        "title": "TW9ybmluZyBOZXdz",
                        "description": "TGF0ZXN0IG1vcm5pbmcgbmV3cyBhbmQgdXBkYXRlcw==",
                        "lang": "en",
                        "start": "2025-08-14 07:00:00",
                        "end": "2025-08-14 07:15:00",
                        "channel_id": "cnn.us",
                        "start_timestamp": "1755154800",
                        "stop_timestamp": "1755155700",
                        "now_playing": 1,
                        "has_archive": 0,
                        "poster_url": "https://example.com/art/morning-news-poster.jpg",
                        "backdrop_url": "https://example.com/art/morning-news-wide.jpg"
                    }
                ]
            }
        ],
        "properties": {
            "epg_listings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string"
                        },
                        "epg_id": {
                            "type": "string"
                        },
                        "title": {
                            "type": "string"
                        },
                        "description": {
                            "type": "string"
                        },
                        "lang": {
                            "type": "string"
                        },
                        "start": {
                            "type": "string"
                        },
                        "end": {
                            "type": "string"
                        },
                        "channel_id": {
                            "type": "string"
                        },
                        "start_timestamp": {
                            "type": "string"
                        },
                        "stop_timestamp": {
                            "type": "string"
                        },
                        "now_playing": {
                            "type": "integer"
                        },
                        "has_archive": {
                            "type": "integer"
                        },
                        "poster_url": {
                            "type": "string"
                        },
                        "backdrop_url": {
                            "type": "string"
                        }
                    },
                    "required": [
                        "id",
                        "epg_id",
                        "title",
                        "description",
                        "lang",
                        "start",
                        "end",
                        "channel_id",
                        "start_timestamp",
                        "stop_timestamp",
                        "now_playing",
                        "has_archive",
                        "poster_url",
                        "backdrop_url"
                    ]
                }
            }
        },
        "required": [
            "epg_listings"
        ],
        "title": "XtreamSimpleDataTable"
    })
}

fn xtream_vod_categories() -> Value {
    json!({
        "type": "array",
        "description": "Returned by `get_vod_categories`. VOD categories.",
        "examples": [
            [
                {
                    "category_id": "1",
                    "category_name": "Action Movies",
                    "parent_id": 0
                },
                {
                    "category_id": "2",
                    "category_name": "Comedy Movies",
                    "parent_id": 0
                }
            ]
        ],
        "items": {
            "$ref": "#/components/schemas/XtreamVodCategory"
        },
        "title": "XtreamVodCategories"
    })
}

fn xtream_vod_category() -> Value {
    json!({
        "type": "object",
        "properties": {
            "category_id": {
                "type": "string"
            },
            "category_name": {
                "type": "string"
            },
            "parent_id": {
                "type": "integer"
            }
        },
        "required": [
            "category_id",
            "category_name",
            "parent_id"
        ],
        "title": "XtreamVodCategory"
    })
}

fn xtream_vod_stream() -> Value {
    json!({
        "type": "object",
        "properties": {
            "num": {
                "type": "integer"
            },
            "name": {
                "type": "string"
            },
            "title": {
                "type": "string"
            },
            "year": {
                "type": "string"
            },
            "stream_type": {
                "type": "string"
            },
            "stream_id": {
                "type": "integer"
            },
            "stream_icon": {
                "type": "string"
            },
            "rating": {
                "type": "string"
            },
            "rating_5based": {
                "type": "number"
            },
            "added": {
                "type": "string"
            },
            "category_id": {
                "type": "string"
            },
            "category_ids": {
                "type": "array",
                "items": {
                    "type": "integer"
                }
            },
            "tmdb": {
                "type": "string"
            },
            "tmdb_id": {
                "type": "integer"
            },
            "container_extension": {
                "type": "string"
            },
            "custom_sid": {
                "type": "string"
            },
            "direct_source": {
                "type": "string"
            }
        },
        "required": [
            "num",
            "name",
            "title",
            "year",
            "stream_type",
            "stream_id",
            "stream_icon",
            "rating",
            "rating_5based",
            "added",
            "category_id",
            "category_ids",
            "tmdb",
            "tmdb_id",
            "container_extension",
            "custom_sid",
            "direct_source"
        ],
        "title": "XtreamVodStream"
    })
}

fn xtream_vod_streams() -> Value {
    json!({
        "type": "array",
        "description": "Returned by `get_vod_streams`. Enabled VOD channels (movies), optionally filtered by `category_id`.",
        "examples": [
            [
                {
                    "num": 1,
                    "name": "The Matrix",
                    "title": "The Matrix",
                    "year": "1999",
                    "stream_type": "movie",
                    "stream_id": 67890,
                    "stream_icon": "https://example.com/covers/matrix.jpg",
                    "rating": "8.7",
                    "rating_5based": 4.35,
                    "added": "1640995200",
                    "category_id": "3",
                    "category_ids": [
                        3
                    ],
                    "tmdb": "603",
                    "tmdb_id": 603,
                    "container_extension": "mkv",
                    "custom_sid": "the-matrix",
                    "direct_source": ""
                }
            ]
        ],
        "items": {
            "$ref": "#/components/schemas/XtreamVodStream"
        },
        "title": "XtreamVodStreams"
    })
}
/// The shared error responses an operation names by `#/components/responses/{name}`, which the
/// docs inline (the generator's document has no `components.responses`).
pub(super) fn response(name: &str) -> Option<Value> {
    match name {
        "AuthenticationException" => Some(json!({
            "description": "Unauthenticated",
            "content": {
                "application/json": {
                    "schema": {
                        "type": "object",
                        "properties": {
                            "message": {
                                "type": "string",
                                "description": "Error overview."
                            }
                        },
                        "required": ["message"]
                    }
                }
            }
        })),
        "ValidationException" => Some(json!({
            "description": "Validation error",
            "content": {
                "application/json": {
                    "schema": {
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
                        "required": ["message", "errors"]
                    }
                }
            }
        })),
        _ => None,
    }
}
