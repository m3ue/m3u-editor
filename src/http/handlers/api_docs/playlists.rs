//! The Playlists operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/playlist/{uuid}/stats", "playlist.stats", "Playlists")
            .summary("Get playlist statistics")
            .description("Retrieve comprehensive statistics for a specific playlist including channel counts,\ngroup information, sync status, and proxy details.")
            .parameters(json!([
                {
                    "name": "uuid",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "string"
                    }
                }
            ]))
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "uuid": {
                                                "type": "string"
                                            },
                                            "name": {
                                                "type": "string"
                                            },
                                            "channels": {
                                                "type": "object",
                                                "properties": {
                                                    "total": {
                                                        "type": "integer"
                                                    },
                                                    "enabled": {
                                                        "type": "integer"
                                                    },
                                                    "disabled": {
                                                        "type": "integer"
                                                    },
                                                    "live": {
                                                        "type": "integer"
                                                    },
                                                    "live_enabled": {
                                                        "type": "integer"
                                                    },
                                                    "vod": {
                                                        "type": "integer"
                                                    },
                                                    "vod_enabled": {
                                                        "type": "integer"
                                                    }
                                                },
                                                "required": [
                                                    "total",
                                                    "enabled",
                                                    "disabled",
                                                    "live",
                                                    "live_enabled",
                                                    "vod",
                                                    "vod_enabled"
                                                ]
                                            },
                                            "groups": {
                                                "type": "object",
                                                "properties": {
                                                    "total": {
                                                        "type": "integer"
                                                    },
                                                    "live": {
                                                        "type": "integer"
                                                    },
                                                    "vod": {
                                                        "type": "integer"
                                                    }
                                                },
                                                "required": [
                                                    "total",
                                                    "live",
                                                    "vod"
                                                ]
                                            },
                                            "series": {
                                                "type": "object",
                                                "properties": {
                                                    "total": {
                                                        "type": "string"
                                                    },
                                                    "enabled": {
                                                        "type": "string"
                                                    }
                                                },
                                                "required": [
                                                    "total",
                                                    "enabled"
                                                ]
                                            },
                                            "sync": {
                                                "type": "object",
                                                "properties": {
                                                    "last_sync": {
                                                        "type": "string"
                                                    },
                                                    "sync_time_seconds": {
                                                        "type": "string"
                                                    },
                                                    "is_processing": {
                                                        "type": "string"
                                                    },
                                                    "status": {
                                                        "type": "string",
                                                        "const": "Unknown"
                                                    }
                                                },
                                                "required": [
                                                    "last_sync",
                                                    "sync_time_seconds",
                                                    "is_processing",
                                                    "status"
                                                ]
                                            },
                                            "proxy": {
                                                "type": "object",
                                                "properties": {
                                                    "enabled": {
                                                        "type": "boolean"
                                                    },
                                                    "active_streams": {
                                                        "type": "integer"
                                                    },
                                                    "max_connections": {
                                                        "type": "integer",
                                                        "const": 1
                                                    }
                                                },
                                                "required": [
                                                    "enabled",
                                                    "active_streams",
                                                    "max_connections"
                                                ]
                                            },
                                            "source": {
                                                "type": "object",
                                                "properties": {
                                                    "type": {
                                                        "type": "string",
                                                        "const": "unknown"
                                                    },
                                                    "url": {
                                                        "type": [
                                                            "null",
                                                            "array",
                                                            "string",
                                                            "integer",
                                                            "object"
                                                        ]
                                                    }
                                                },
                                                "required": [
                                                    "type",
                                                    "url"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "uuid",
                                            "name",
                                            "channels",
                                            "groups",
                                            "series",
                                            "sync",
                                            "proxy",
                                            "source"
                                        ]
                                    }
                                },
                                "required": [
                                    "success",
                                    "data"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "You do not have permission to access this playlist"
                                    }
                                },
                                "required": [
                                    "success",
                                    "message"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "Playlist not found"
                                    }
                                },
                                "required": [
                                    "success",
                                    "message"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("patch", "/playlist/{uuid}", "playlist.update", "Playlists")
            .summary("Update the playlist source URL")
            .description("Update the playlist's source URL (and optionally credentials for Xtream playlists).\nFor M3U playlists the `url` column is updated. For Xtream playlists, `xtream_config.url`\nis updated, and `username`/`password` may be provided to rotate credentials.\n\nPass `resync=true` to dispatch an immediate import job after saving the changes.")
            .parameters(json!([
                {
                    "name": "uuid",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "string"
                    }
                }
            ]))
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "url": {
                                    "type": "string",
                                    "format": "uri",
                                    "maxLength": 4000
                                },
                                "username": {
                                    "type": [
                                        "string",
                                        "null"
                                    ],
                                    "maxLength": 255
                                },
                                "password": {
                                    "type": [
                                        "string",
                                        "null"
                                    ],
                                    "maxLength": 255
                                },
                                "resync": {
                                    "type": "boolean"
                                }
                            },
                            "required": [
                                "url"
                            ]
                        }
                    }
                }
            }))
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "enum": [
                                            "Playlist updated successfully and resync dispatched",
                                            "Playlist updated successfully"
                                        ]
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "uuid": {
                                                "type": "string"
                                            },
                                            "name": {
                                                "type": "string"
                                            },
                                            "url": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
                                            },
                                            "resync_dispatched": {
                                                "type": "boolean"
                                            }
                                        },
                                        "required": [
                                            "uuid",
                                            "name",
                                            "url",
                                            "resync_dispatched"
                                        ]
                                    }
                                },
                                "required": [
                                    "success",
                                    "message",
                                    "data"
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
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "Credentials are only supported for Xtream playlists"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "message"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "Only standard playlists support this update endpoint"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "message"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "You do not have permission to update this playlist"
                                    }
                                },
                                "required": [
                                    "success",
                                    "message"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "Playlist not found"
                                    }
                                },
                                "required": [
                                    "success",
                                    "message"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("post", "/playlist/{uuid}/merge-channels", "playlist.merge-channels", "Playlists")
            .summary("Trigger channel merge for a playlist")
            .description("Dispatches the same MergeChannels job used by the UI.\nDefaults to playlist auto-merge configuration, with optional request overrides.")
            .parameters(json!([
                {
                    "name": "uuid",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "string"
                    }
                }
            ]))
            .body(json!({
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "preferred_playlist_id": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ]
                                },
                                "playlist_id": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ]
                                },
                                "failover_playlists": {
                                    "type": "array",
                                    "items": {
                                        "type": "string"
                                    }
                                },
                                "group_id": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ]
                                },
                                "check_resolution": {
                                    "type": "boolean"
                                },
                                "by_resolution": {
                                    "type": "boolean"
                                },
                                "deactivate_failover_channels": {
                                    "type": "boolean"
                                },
                                "force_complete_remerge": {
                                    "type": "boolean"
                                },
                                "prefer_catchup_as_primary": {
                                    "type": "boolean"
                                },
                                "new_channels_only": {
                                    "type": "boolean"
                                },
                                "prefer_codec": {
                                    "type": [
                                        "string",
                                        "null"
                                    ],
                                    "enum": [
                                        "hevc",
                                        "h264",
                                        null
                                    ]
                                },
                                "priority_keywords": {
                                    "type": "array",
                                    "items": {
                                        "type": "string",
                                        "maxLength": 255
                                    }
                                },
                                "exclude_disabled_groups": {
                                    "type": "boolean"
                                },
                                "group_priorities": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "group_id": {
                                                "type": "integer"
                                            },
                                            "weight": {
                                                "type": "integer",
                                                "minimum": 1,
                                                "maximum": 1000
                                            }
                                        }
                                    }
                                },
                                "priority_attributes": {
                                    "type": "array",
                                    "items": {
                                        "type": "string",
                                        "enum": [
                                            "playlist_priority",
                                            "group_priority",
                                            "catchup_support",
                                            "resolution",
                                            "codec",
                                            "keyword_match"
                                        ]
                                    }
                                },
                                "fallback_name_matching_enabled": {
                                    "type": "boolean"
                                },
                                "fallback_name_matching_mode": {
                                    "type": "string",
                                    "enum": [
                                        "normalized_name",
                                        "alias_rules",
                                        "normalized_name_and_alias_rules"
                                    ]
                                },
                                "fallback_alias_rules": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": {
                                                "type": "string",
                                                "maxLength": 255
                                            },
                                            "aliases": {
                                                "type": "array",
                                                "items": {
                                                    "type": "string",
                                                    "maxLength": 255
                                                }
                                            }
                                        }
                                    }
                                },
                                "merge_key": {
                                    "type": "string",
                                    "enum": [
                                        "stream_id",
                                        "tmdb_id"
                                    ]
                                }
                            }
                        }
                    }
                }
            }))
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "Channel merge job has been queued"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "playlist_uuid": {
                                                "type": "string"
                                            },
                                            "preferred_playlist_id": {
                                                "type": "integer"
                                            },
                                            "failover_playlist_ids": {
                                                "type": "object",
                                                "additionalProperties": {}
                                            },
                                            "group_id": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
                                            },
                                            "check_resolution": {
                                                "type": "boolean"
                                            },
                                            "deactivate_failover_channels": {
                                                "type": "boolean"
                                            },
                                            "force_complete_remerge": {
                                                "type": "boolean"
                                            },
                                            "prefer_catchup_as_primary": {
                                                "type": "boolean"
                                            },
                                            "new_channels_only": {
                                                "type": "boolean"
                                            },
                                            "weighted_config_enabled": {
                                                "type": "boolean"
                                            },
                                            "fallback_name_matching_enabled": {
                                                "type": "boolean"
                                            },
                                            "merge_key": {
                                                "anyOf": [
                                                    {
                                                        "type": "string"
                                                    },
                                                    {
                                                        "type": "string",
                                                        "enum": [
                                                            "stream_id"
                                                        ]
                                                    }
                                                ]
                                            }
                                        },
                                        "required": [
                                            "playlist_uuid",
                                            "preferred_playlist_id",
                                            "failover_playlist_ids",
                                            "group_id",
                                            "check_resolution",
                                            "deactivate_failover_channels",
                                            "force_complete_remerge",
                                            "prefer_catchup_as_primary",
                                            "new_channels_only",
                                            "weighted_config_enabled",
                                            "fallback_name_matching_enabled",
                                            "merge_key"
                                        ]
                                    }
                                },
                                "required": [
                                    "success",
                                    "message",
                                    "data"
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
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "One or more failover playlist IDs are invalid for this user"
                                            },
                                            "data": {
                                                "type": "object",
                                                "properties": {
                                                    "invalid_failover_playlist_ids": {
                                                        "type": "array",
                                                        "items": {}
                                                    }
                                                },
                                                "required": [
                                                    "invalid_failover_playlist_ids"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "message",
                                            "data"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "The preferred_playlist_id is invalid or does not belong to your account"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "message"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "message": {
                                                "type": "string",
                                                "const": "Only standard playlists support this merge endpoint"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "message"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "You do not have permission to merge this playlist"
                                    }
                                },
                                "required": [
                                    "success",
                                    "message"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "Playlist not found"
                                    }
                                },
                                "required": [
                                    "success",
                                    "message"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("get", "/playlist/{uuid}/sync", "playlist.sync", "Playlists")
            .summary("Sync the selected Playlist")
            .description("Use the `uuid` parameter to select the playlist to refresh.\nYou can find the playlist UUID by using the `User > Get your Playlists` endpoint.")
            .public()
            .parameters(json!([
                {
                    "name": "uuid",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "string"
                    }
                },
                {
                    "name": "force",
                    "in": "query",
                    "description": "If true, will force a refresh of the playlist, ignoring any scheduling. Default is true.",
                    "schema": {
                        "type": "boolean"
                    }
                }
            ]))
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "message": {
                                        "type": "string",
                                        "const": "Playlist is currently being synced..."
                                    }
                                },
                                "required": [
                                    "message"
                                ]
                            }
                        }
                    }
                },
                "404": {
                    "description": "No playlist has this UUID",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "Error": {
                                        "type": "string",
                                        "const": "Playlist Not Found"
                                    }
                                },
                                "required": [
                                    "Error"
                                ]
                            }
                        }
                    }
                },
                "429": {
                    "description": "Too many requests",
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
                                "required": [
                                    "message"
                                ]
                            }
                        }
                    }
                },
                "422": {
                    "$ref": "#/components/responses/ValidationException"
                }
            })),
    ]
}
