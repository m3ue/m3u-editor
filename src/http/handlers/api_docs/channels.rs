//! The Channels operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/channel/get", "channels.index", "Channels")
            .summary("List channels")
            .description("Retrieve a paginated list of channels for the authenticated user.\nSupports filtering by various criteria and sorting.")
            .parameters(json!([
                {
                    "name": "limit",
                    "in": "query",
                    "description": "Maximum number of channels to return (1-1000). Defaults to 50.",
                    "schema": {
                        "type": "integer"
                    },
                    "example": 100
                },
                {
                    "name": "offset",
                    "in": "query",
                    "description": "Number of channels to skip for pagination. Defaults to 0.",
                    "schema": {
                        "type": "integer"
                    },
                    "example": 0
                },
                {
                    "name": "enabled",
                    "in": "query",
                    "description": "Filter channels by enabled status. When set to true, only enabled channels are returned. When set to false, only disabled channels are returned. When omitted, all channels are returned.",
                    "schema": {
                        "type": "boolean"
                    },
                    "example": true
                },
                {
                    "name": "playlist_uuid",
                    "in": "query",
                    "description": "Filter by playlist UUID. Only returns channels from this playlist.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "abc-123-def"
                },
                {
                    "name": "group_id",
                    "in": "query",
                    "description": "Filter by group ID. Only returns channels from this group.",
                    "schema": {
                        "type": "integer"
                    },
                    "example": 5
                },
                {
                    "name": "is_vod",
                    "in": "query",
                    "description": "Filter by VOD status. true = only VOD/movies, false = only live channels.",
                    "schema": {
                        "type": "boolean"
                    },
                    "example": false
                },
                {
                    "name": "search",
                    "in": "query",
                    "description": "Search in title, name, and stream_id fields.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "ESPN"
                },
                {
                    "name": "sort",
                    "in": "query",
                    "description": "Field to sort by. Allowed: id, title, name, channel, created_at. Defaults to id.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "title"
                },
                {
                    "name": "order",
                    "in": "query",
                    "description": "Sort order. Allowed: asc, desc. Defaults to asc.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "asc"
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
                                        "type": "array",
                                        "items": {
                                            "$ref": "#/components/schemas/Channel"
                                        }
                                    },
                                    "meta": {
                                        "type": "object",
                                        "properties": {
                                            "total": {
                                                "type": "integer",
                                                "minimum": 0
                                            },
                                            "limit": {},
                                            "offset": {},
                                            "sort": {},
                                            "order": {
                                                "type": "string",
                                                "enum": [
                                                    "DESC",
                                                    "ASC"
                                                ]
                                            },
                                            "filters": {
                                                "type": "object",
                                                "properties": {
                                                    "enabled": {},
                                                    "playlist_uuid": {},
                                                    "group_id": {
                                                        "type": "integer"
                                                    },
                                                    "is_vod": {},
                                                    "search": {}
                                                },
                                                "required": [
                                                    "enabled",
                                                    "playlist_uuid",
                                                    "group_id",
                                                    "is_vod",
                                                    "search"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "total",
                                            "limit",
                                            "offset",
                                            "sort",
                                            "order",
                                            "filters"
                                        ]
                                    }
                                },
                                "required": [
                                    "success",
                                    "data",
                                    "meta"
                                ]
                            }
                        }
                    }
                },
                "422": {
                    "$ref": "#/components/responses/ValidationException"
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("get", "/channel/{id}", "channels.show", "Channels")
            .summary("Get a single channel")
            .description("Retrieve detailed information about a specific channel by ID.\nReturns comprehensive channel data including EPG mapping, group info, failovers, and metadata.")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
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
                                        "$ref": "#/components/schemas/ChannelDetail"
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
                                        "const": "You do not have permission to access this channel"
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
                                        "const": "Channel not found"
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
        Doc::new("patch", "/channel/{id}", "channels.update", "Channels")
            .summary("Update a channel")
            .description("Update specific fields of a channel. Only the provided fields will be updated.\nUpdated values are stored in custom fields (e.g., `title_custom`, `name_custom`).")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
                    }
                }
            ]))
            .body(json!({
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "stream_id": {
                                    "type": [
                                        "string",
                                        "null"
                                    ],
                                    "maxLength": 500
                                },
                                "enabled": {
                                    "type": "boolean"
                                },
                                "group": {
                                    "type": [
                                        "string",
                                        "null"
                                    ],
                                    "maxLength": 500
                                },
                                "group_id": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ]
                                },
                                "epg_channel_id": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ]
                                },
                                "channel_number": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ],
                                    "minimum": 0
                                },
                                "channel_minor": {
                                    "type": [
                                        "integer",
                                        "null"
                                    ],
                                    "description": "Sub-channel part of an over-the-air number (the 1 in \"5.1\")",
                                    "minimum": 1,
                                    "maximum": 9999
                                },
                                "sort_order": {
                                    "type": [
                                        "number",
                                        "null"
                                    ],
                                    "minimum": 0
                                },
                                "logo_type": {
                                    "type": "string",
                                    "enum": [
                                        "channel",
                                        "epg"
                                    ]
                                },
                                "use_epg_logo": {
                                    "type": "boolean"
                                },
                                "epg_map_enabled": {
                                    "type": "boolean"
                                },
                                "tvg_shift": {
                                    "type": [
                                        "number",
                                        "null"
                                    ]
                                },
                                "title": {
                                    "type": "string",
                                    "description": "The channel title."
                                },
                                "name": {
                                    "type": "string",
                                    "description": "The channel name (tvg-name)."
                                },
                                "logo": {
                                    "type": "string",
                                    "description": "The channel logo URL."
                                },
                                "url": {
                                    "type": "string",
                                    "description": "The custom stream URL."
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
                                        "const": "Channel updated successfully"
                                    },
                                    "data": {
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
                                                ]
                                            },
                                            "sort_order": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
                                            },
                                            "group": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
                                            },
                                            "group_id": {
                                                "type": [
                                                    "integer",
                                                    "null"
                                                ]
                                            },
                                            "epg_channel_id": {
                                                "type": [
                                                    "integer",
                                                    "null"
                                                ]
                                            },
                                            "logo_type": {
                                                "type": "string",
                                                "enum": [
                                                    "channel",
                                                    "epg"
                                                ]
                                            },
                                            "use_epg_logo": {
                                                "type": "boolean"
                                            },
                                            "epg_map_enabled": {
                                                "type": "boolean"
                                            },
                                            "tvg_shift": {
                                                "type": [
                                                    "string",
                                                    "null"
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
                                            "channel_number",
                                            "channel_minor",
                                            "sort_order",
                                            "group",
                                            "group_id",
                                            "epg_channel_id",
                                            "logo_type",
                                            "use_epg_logo",
                                            "epg_map_enabled",
                                            "tvg_shift"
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
                                        "const": "You do not have permission to update this channel"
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
                                        "const": "Channel not found"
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
                "422": {
                    "$ref": "#/components/responses/ValidationException"
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("post", "/channel/toggle", "channels.toggle", "Channels")
            .summary("Toggle channel(s) enabled status")
            .description("Enable or disable one or multiple channels at once.\nProvide either a single channel ID or an array of IDs.")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "ids": {
                                    "type": "array",
                                    "description": "Array of channel IDs to toggle.",
                                    "examples": [
                                        [
                                            1,
                                            2,
                                            3
                                        ]
                                    ],
                                    "items": {
                                        "type": "integer"
                                    }
                                },
                                "enabled": {
                                    "type": "boolean",
                                    "description": "The enabled status to set.",
                                    "examples": [
                                        true
                                    ]
                                }
                            },
                            "required": [
                                "ids",
                                "enabled"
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
                                        "type": "string"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "updated_count": {
                                                "type": "integer"
                                            },
                                            "enabled": {
                                                "type": "string"
                                            },
                                            "channel_ids": {
                                                "type": "string"
                                            }
                                        },
                                        "required": [
                                            "updated_count",
                                            "enabled",
                                            "channel_ids"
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
                    "$ref": "#/components/responses/ValidationException"
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("post", "/channel/bulk-update", "channels.bulk-update", "Channels")
            .summary("Bulk update channels")
            .description("Update multiple channels at once. Supports updating by explicit IDs or by filter criteria.\nWhen using filters, all matching channels will be updated.")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "ids": {
                                    "type": "array",
                                    "description": "Array of channel IDs to update. Either ids or filter is required.",
                                    "examples": [
                                        [
                                            1,
                                            2,
                                            3
                                        ]
                                    ],
                                    "items": {
                                        "type": "integer"
                                    }
                                },
                                "updates": {
                                    "type": "object",
                                    "description": "The updates to apply.",
                                    "properties": {
                                        "title": {
                                            "type": [
                                                "string",
                                                "null"
                                            ],
                                            "maxLength": 500
                                        },
                                        "name": {
                                            "type": [
                                                "string",
                                                "null"
                                            ],
                                            "maxLength": 500
                                        },
                                        "url": {
                                            "type": [
                                                "string",
                                                "null"
                                            ],
                                            "format": "uri",
                                            "maxLength": 2500
                                        },
                                        "stream_id": {
                                            "type": [
                                                "string",
                                                "null"
                                            ],
                                            "maxLength": 500
                                        },
                                        "group": {
                                            "type": [
                                                "string",
                                                "null"
                                            ],
                                            "maxLength": 500
                                        },
                                        "epg_channel_id": {
                                            "type": [
                                                "integer",
                                                "null"
                                            ]
                                        },
                                        "channel": {
                                            "type": [
                                                "integer",
                                                "null"
                                            ],
                                            "minimum": 0
                                        },
                                        "channel_number": {
                                            "type": [
                                                "integer",
                                                "null"
                                            ],
                                            "minimum": 0
                                        },
                                        "channel_minor": {
                                            "type": [
                                                "integer",
                                                "null"
                                            ],
                                            "minimum": 1,
                                            "maximum": 9999
                                        },
                                        "sort": {
                                            "type": [
                                                "number",
                                                "null"
                                            ],
                                            "minimum": 0
                                        },
                                        "sort_order": {
                                            "type": [
                                                "number",
                                                "null"
                                            ],
                                            "minimum": 0
                                        },
                                        "logo_type": {
                                            "type": "string",
                                            "enum": [
                                                "channel",
                                                "epg"
                                            ]
                                        },
                                        "use_epg_logo": {
                                            "type": "boolean"
                                        },
                                        "epg_map_enabled": {
                                            "type": "boolean"
                                        },
                                        "tvg_shift": {
                                            "type": [
                                                "number",
                                                "null"
                                            ]
                                        },
                                        "enabled": {
                                            "type": "boolean",
                                            "description": "Set enabled status.",
                                            "examples": [
                                                true
                                            ]
                                        },
                                        "group_id": {
                                            "type": "integer",
                                            "description": "Move to group.",
                                            "examples": [
                                                10
                                            ]
                                        },
                                        "logo": {
                                            "type": "string",
                                            "description": "Set logo URL.",
                                            "examples": [
                                                "https://example.com/logo.png"
                                            ]
                                        }
                                    }
                                },
                                "filter": {
                                    "type": "object",
                                    "description": "Filter criteria to select channels. Either ids or filter is required.",
                                    "properties": {
                                        "playlist_uuid": {
                                            "type": "string",
                                            "description": "Filter by playlist UUID.",
                                            "examples": [
                                                "abc-123"
                                            ]
                                        },
                                        "group_id": {
                                            "type": "integer",
                                            "description": "Filter by group ID.",
                                            "examples": [
                                                5
                                            ]
                                        },
                                        "enabled": {
                                            "type": "boolean",
                                            "description": "Filter by current enabled status.",
                                            "examples": [
                                                true
                                            ]
                                        },
                                        "is_vod": {
                                            "type": "boolean",
                                            "description": "Filter by VOD status.",
                                            "examples": [
                                                false
                                            ]
                                        }
                                    }
                                }
                            },
                            "required": [
                                "updates"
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
                                        "type": "string"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "updated_count": {
                                                "type": "integer"
                                            },
                                            "updates_applied": {
                                                "type": "object",
                                                "properties": {
                                                    "title": {
                                                        "type": "string"
                                                    },
                                                    "name": {
                                                        "type": "string"
                                                    },
                                                    "logo": {
                                                        "type": "string"
                                                    },
                                                    "url": {
                                                        "type": "string"
                                                    },
                                                    "stream_id": {
                                                        "type": "string"
                                                    },
                                                    "enabled": {
                                                        "type": "string"
                                                    },
                                                    "group_id": {
                                                        "type": "string"
                                                    },
                                                    "group": {
                                                        "type": "string"
                                                    },
                                                    "epg_channel_id": {
                                                        "type": "string"
                                                    },
                                                    "channel_number": {
                                                        "type": "string"
                                                    },
                                                    "channel_minor": {
                                                        "type": "string"
                                                    },
                                                    "sort_order": {
                                                        "type": "string"
                                                    },
                                                    "logo_type": {
                                                        "type": "string",
                                                        "enum": [
                                                            "epg",
                                                            "channel"
                                                        ]
                                                    },
                                                    "use_epg_logo": {
                                                        "type": "boolean"
                                                    },
                                                    "epg_map_enabled": {
                                                        "type": "string"
                                                    },
                                                    "tvg_shift": {
                                                        "type": "string"
                                                    }
                                                },
                                                "required": [
                                                    "title",
                                                    "name",
                                                    "logo",
                                                    "url",
                                                    "stream_id",
                                                    "enabled",
                                                    "group_id",
                                                    "group",
                                                    "epg_channel_id",
                                                    "channel_number",
                                                    "channel_minor",
                                                    "sort_order",
                                                    "logo_type",
                                                    "use_epg_logo",
                                                    "epg_map_enabled",
                                                    "tvg_shift"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "updated_count",
                                            "updates_applied"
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
                                                "const": "No valid updates were provided"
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
                                                "const": "Either ids or filter must be provided"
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
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("get", "/channel/{id}/health", "channels.healthcheck", "Channels")
            .summary("Health check for a specific channel")
            .description("Retrieve stream statistics for a specific channel by ID.")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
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
                                            "channel_id": {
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
                                            "url": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
                                            },
                                            "stream_stats": {
                                                "type": "object",
                                                "properties": {
                                                    "error": {
                                                        "type": "string",
                                                        "const": "Unable to retrieve stream statistics"
                                                    }
                                                },
                                                "required": [
                                                    "error"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "channel_id",
                                            "title",
                                            "name",
                                            "url",
                                            "stream_stats"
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
                                        "const": "You do not have permission to access this channel"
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
                                        "const": "Channel not found"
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
        Doc::new("get", "/channel/playlist/{uuid}/health/{search}", "channels.healthcheck.search", "Channels")
            .summary("Health check for channels by playlist search")
            .description("Search for channels in a playlist and retrieve stream statistics.\nSearches across title, name, and stream_id fields.")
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
                    "name": "search",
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
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "channel_id": {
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
                                                "stream_stats": {
                                                    "type": "object",
                                                    "properties": {
                                                        "error": {
                                                            "type": "string",
                                                            "const": "Unable to retrieve stream statistics"
                                                        }
                                                    },
                                                    "required": [
                                                        "error"
                                                    ]
                                                }
                                            },
                                            "required": [
                                                "channel_id",
                                                "title",
                                                "name",
                                                "url",
                                                "stream_id",
                                                "stream_stats"
                                            ]
                                        }
                                    },
                                    "meta": {
                                        "type": "object",
                                        "properties": {
                                            "total": {
                                                "type": "integer",
                                                "minimum": 0
                                            },
                                            "search": {
                                                "type": "string"
                                            },
                                            "playlist_uuid": {
                                                "type": "string"
                                            }
                                        },
                                        "required": [
                                            "total",
                                            "search",
                                            "playlist_uuid"
                                        ]
                                    }
                                },
                                "required": [
                                    "success",
                                    "data",
                                    "meta"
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
        Doc::new("get", "/channel/{id}/availability", "channels.availability", "Channels")
            .summary("Check channel availability")
            .description("Performs a lightweight HTTP HEAD request to check if the stream URL is reachable.\nDoes NOT open the stream or consume connection slots.")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
                    }
                }
            ]))
            .responses(json!({
                "200": {
                    "description": "",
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
                                            "data": {
                                                "type": "object",
                                                "properties": {
                                                    "channel_id": {
                                                        "type": "integer"
                                                    },
                                                    "title": {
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
                                                    "available": {
                                                        "type": "boolean"
                                                    },
                                                    "status": {
                                                        "type": "string",
                                                        "const": "offline"
                                                    },
                                                    "response_time_ms": {
                                                        "type": "number"
                                                    },
                                                    "error": {
                                                        "type": "string"
                                                    }
                                                },
                                                "required": [
                                                    "channel_id",
                                                    "title",
                                                    "url",
                                                    "available",
                                                    "status",
                                                    "response_time_ms",
                                                    "error"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "data"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "data": {
                                                "type": "object",
                                                "properties": {
                                                    "channel_id": {
                                                        "type": "integer"
                                                    },
                                                    "title": {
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
                                                    "available": {
                                                        "type": "boolean"
                                                    },
                                                    "status": {
                                                        "type": "string",
                                                        "enum": [
                                                            "online",
                                                            "offline"
                                                        ]
                                                    },
                                                    "response_time_ms": {
                                                        "type": "number"
                                                    },
                                                    "http_status": {
                                                        "type": "integer"
                                                    }
                                                },
                                                "required": [
                                                    "channel_id",
                                                    "title",
                                                    "url",
                                                    "available",
                                                    "status",
                                                    "response_time_ms",
                                                    "http_status"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "data"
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
                                        "const": "You do not have permission to access this channel"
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
                                        "const": "Channel not found"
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
        Doc::new("post", "/channel/check-availability", "channels.batch-availability", "Channels")
            .summary("Batch check channel availability")
            .description("Checks multiple channels at once with HTTP HEAD requests.\nDoes NOT open streams or consume connection slots.")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "channel_ids": {
                                    "type": "array",
                                    "description": "Array of channel IDs to check.",
                                    "examples": [
                                        [
                                            1,
                                            2,
                                            3
                                        ]
                                    ],
                                    "items": {
                                        "type": "integer"
                                    }
                                }
                            },
                            "required": [
                                "channel_ids"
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
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "total_checked": {
                                                "type": "integer"
                                            },
                                            "online": {
                                                "type": "integer"
                                            },
                                            "offline": {
                                                "type": "integer"
                                            },
                                            "channels": {
                                                "type": "array",
                                                "items": {
                                                    "anyOf": [
                                                        {
                                                            "type": "object",
                                                            "properties": {
                                                                "channel_id": {
                                                                    "type": "string"
                                                                },
                                                                "title": {
                                                                    "type": "string"
                                                                },
                                                                "url": {
                                                                    "type": "string"
                                                                },
                                                                "available": {
                                                                    "type": "boolean"
                                                                },
                                                                "status": {
                                                                    "type": "string",
                                                                    "enum": [
                                                                        "online",
                                                                        "offline"
                                                                    ]
                                                                },
                                                                "response_time_ms": {
                                                                    "type": "number"
                                                                },
                                                                "http_status": {
                                                                    "type": "integer"
                                                                }
                                                            },
                                                            "required": [
                                                                "channel_id",
                                                                "title",
                                                                "url",
                                                                "available",
                                                                "status",
                                                                "response_time_ms",
                                                                "http_status"
                                                            ]
                                                        },
                                                        {
                                                            "type": "object",
                                                            "properties": {
                                                                "channel_id": {
                                                                    "type": "string"
                                                                },
                                                                "title": {
                                                                    "type": "string"
                                                                },
                                                                "url": {
                                                                    "type": "string"
                                                                },
                                                                "available": {
                                                                    "type": "boolean"
                                                                },
                                                                "status": {
                                                                    "type": "string",
                                                                    "const": "offline"
                                                                },
                                                                "response_time_ms": {
                                                                    "type": "number"
                                                                },
                                                                "error": {
                                                                    "type": "string"
                                                                }
                                                            },
                                                            "required": [
                                                                "channel_id",
                                                                "title",
                                                                "url",
                                                                "available",
                                                                "status",
                                                                "response_time_ms",
                                                                "error"
                                                            ]
                                                        }
                                                    ]
                                                }
                                            }
                                        },
                                        "required": [
                                            "total_checked",
                                            "online",
                                            "offline",
                                            "channels"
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
                "422": {
                    "$ref": "#/components/responses/ValidationException"
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("post", "/channel/{id}/stability-test", "channels.stability-test", "Channels")
            .summary("Test channel stability over time")
            .description("Opens the stream and uses FFprobe to count frames over multiple intervals.\nThis test DOES consume a connection slot while running.")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
                    }
                }
            ]))
            .body(json!({
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "duration": {
                                    "type": "integer",
                                    "description": "Seconds to check per interval. Default: 5.",
                                    "examples": [
                                        5
                                    ]
                                },
                                "checks": {
                                    "type": "integer",
                                    "description": "Number of checks to perform. Default: 3.",
                                    "examples": [
                                        3
                                    ]
                                },
                                "pause_between": {
                                    "type": "integer",
                                    "description": "Pause in seconds between checks. Default: 1.",
                                    "examples": [
                                        1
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
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "data": {
                                                "type": "object",
                                                "properties": {
                                                    "channel_id": {
                                                        "type": "integer"
                                                    },
                                                    "title": {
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
                                                    "live": {
                                                        "type": "boolean"
                                                    },
                                                    "stable": {
                                                        "type": "boolean"
                                                    },
                                                    "quality": {
                                                        "type": "string",
                                                        "enum": [
                                                            "online",
                                                            "unstable"
                                                        ]
                                                    },
                                                    "connect_time_ms": {
                                                        "type": "number"
                                                    },
                                                    "checks_passed": {
                                                        "type": "integer"
                                                    },
                                                    "checks_failed": {
                                                        "type": "integer"
                                                    },
                                                    "frame_counts": {
                                                        "type": "array",
                                                        "items": {
                                                            "type": "integer"
                                                        }
                                                    },
                                                    "avg_frames_per_check": {
                                                        "type": "number"
                                                    },
                                                    "total_test_duration_ms": {
                                                        "type": "number"
                                                    }
                                                },
                                                "required": [
                                                    "channel_id",
                                                    "title",
                                                    "url",
                                                    "live",
                                                    "stable",
                                                    "quality",
                                                    "connect_time_ms",
                                                    "checks_passed",
                                                    "checks_failed",
                                                    "frame_counts",
                                                    "avg_frames_per_check",
                                                    "total_test_duration_ms"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "data"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "data": {
                                                "type": "object",
                                                "properties": {
                                                    "channel_id": {
                                                        "type": "integer"
                                                    },
                                                    "title": {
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
                                                    "live": {
                                                        "type": "boolean"
                                                    },
                                                    "reason": {
                                                        "type": "string",
                                                        "const": "connection_failed"
                                                    },
                                                    "error": {
                                                        "type": "string"
                                                    }
                                                },
                                                "required": [
                                                    "channel_id",
                                                    "title",
                                                    "url",
                                                    "live",
                                                    "reason",
                                                    "error"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "data"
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
                                        "const": "You do not have permission to access this channel"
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
                                        "const": "Channel not found"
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
                "422": {
                    "$ref": "#/components/responses/ValidationException"
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("post", "/channel/{id}/failovers", "channels.failovers.set", "Channels")
            .summary("Set failovers for a channel")
            .description("Replace all failover associations for the given primary channel.\nThe order of the failover_channel_ids array determines priority (index 0 = highest priority).")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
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
                                "failover_channel_ids": {
                                    "type": "array",
                                    "description": "Ordered array of channel IDs to use as failovers.",
                                    "examples": [
                                        [
                                            101,
                                            102,
                                            103
                                        ]
                                    ],
                                    "items": {
                                        "type": "integer"
                                    }
                                },
                                "deactivate_failover_channels": {
                                    "type": "boolean",
                                    "description": "When true, failover channels will be disabled (enabled=false). Defaults to false.",
                                    "examples": [
                                        true
                                    ]
                                },
                                "metadata": {
                                    "type": "array",
                                    "description": "Optional metadata to attach to each failover entry.",
                                    "examples": [
                                        {
                                            "source": "epg-sync"
                                        }
                                    ],
                                    "items": {}
                                }
                            },
                            "required": [
                                "failover_channel_ids"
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
                                        "type": "string"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "channel_id": {
                                                "type": "integer"
                                            },
                                            "failovers": {
                                                "type": "array",
                                                "items": {
                                                    "$ref": "#/components/schemas/ChannelFailover"
                                                }
                                            },
                                            "deactivated_count": {
                                                "type": "integer",
                                                "const": 0
                                            }
                                        },
                                        "required": [
                                            "channel_id",
                                            "failovers",
                                            "deactivated_count"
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
                                                "const": "A channel cannot be its own failover"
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
                                        "const": "Channel not found"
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
        Doc::new("delete", "/channel/{id}/failovers", "channels.failovers.clear", "Channels")
            .summary("Clear failovers for a channel")
            .description("Remove all failover associations from the given primary channel. The failover channels themselves are not deleted.")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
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
                                    "message": {
                                        "type": "string"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "channel_id": {
                                                "type": "integer"
                                            },
                                            "removed_count": {}
                                        },
                                        "required": [
                                            "channel_id",
                                            "removed_count"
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
                                        "const": "Channel not found"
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
        Doc::new("post", "/channel/bulk-set-failovers", "channels.failovers.bulk-set", "Channels")
            .summary("Bulk set failovers for multiple channels")
            .description("Replace failover channels for multiple primary channels in a single request.\nEach mapping specifies a primary channel and its ordered list of failover channel IDs.\nThe order of failover_channel_ids determines priority (index 0 = highest priority).")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "mappings": {
                                    "type": "array",
                                    "description": "Array of primary-to-failover mappings.",
                                    "examples": [
                                        [
                                            {
                                                "primary_channel_id": 100,
                                                "failover_channel_ids": [
                                                    101,
                                                    102
                                                ]
                                            }
                                        ]
                                    ],
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "primary_channel_id": {
                                                "type": "integer",
                                                "description": "The primary channel ID.",
                                                "examples": [
                                                    100
                                                ]
                                            },
                                            "failover_channel_ids": {
                                                "type": "array",
                                                "description": "Ordered failover channel IDs.",
                                                "examples": [
                                                    [
                                                        101,
                                                        102,
                                                        103
                                                    ]
                                                ],
                                                "items": {
                                                    "type": "integer"
                                                }
                                            },
                                            "metadata": {
                                                "type": "array",
                                                "description": "Optional metadata for each failover entry.",
                                                "examples": [
                                                    {
                                                        "source": "epg-sync"
                                                    }
                                                ],
                                                "items": {}
                                            }
                                        },
                                        "required": [
                                            "primary_channel_id",
                                            "failover_channel_ids"
                                        ]
                                    }
                                },
                                "deactivate_failover_channels": {
                                    "type": "boolean",
                                    "description": "When true, failover channels will be disabled (enabled=false). Defaults to false.",
                                    "examples": [
                                        true
                                    ]
                                }
                            },
                            "required": [
                                "mappings"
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
                                        "type": "string"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "mappings_applied": {
                                                "type": "integer"
                                            },
                                            "total_failovers_created": {
                                                "type": "integer",
                                                "const": 0
                                            },
                                            "deactivated_count": {
                                                "type": "integer",
                                                "const": 0
                                            }
                                        },
                                        "required": [
                                            "mappings_applied",
                                            "total_failovers_created",
                                            "deactivated_count"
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
                                                "type": "string"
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
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("post", "/channel/trigger-failover", "channels.failover.trigger", "Channels")
            .summary("Trigger failover for a channel")
            .description("Instructs the m3u-proxy to immediately switch all active streams for this channel to the next\navailable failover source. Has no effect if the channel has no active streams on the proxy.")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "channel_id": {
                                    "type": "integer",
                                    "description": "The ID of the channel to trigger failover for.",
                                    "examples": [
                                        42
                                    ]
                                },
                                "active_only": {
                                    "type": "boolean",
                                    "description": "When true (default), only streams with connected clients are targeted. Pass false to target all proxy streams for the channel regardless of client activity.",
                                    "examples": [
                                        true
                                    ]
                                }
                            },
                            "required": [
                                "channel_id"
                            ]
                        }
                    }
                }
            }))
            .responses(json!({
                "500": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "error": {
                                        "type": "string",
                                        "const": "Unexpected error triggering failover"
                                    }
                                },
                                "required": [
                                    "error"
                                ]
                            }
                        }
                    }
                },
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
                                    "triggered_count": {
                                        "type": "string"
                                    },
                                    "stream_ids": {
                                        "type": "string"
                                    }
                                },
                                "required": [
                                    "success",
                                    "triggered_count",
                                    "stream_ids"
                                ]
                            }
                        }
                    }
                },
                "502": {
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
                                        "anyOf": [
                                            {
                                                "type": "string"
                                            },
                                            {
                                                "type": "string",
                                                "enum": [
                                                    "Failed to trigger failover"
                                                ]
                                            }
                                        ]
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
                                        "const": "Channel not found"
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
                "422": {
                    "$ref": "#/components/responses/ValidationException"
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
    ]
}
