//! The Custom Playlists operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/custom-playlist/{uuid}/channels", "custom-playlists.channels.index", "Custom Playlists")
            .summary("List the channels attached to a Custom Playlist")
            .description("Returns the channels currently attached, including their per-playlist\n`channel_number`/`sort` pivot values and their custom group tag, if any.")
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
                    "name": "per_page",
                    "in": "query",
                    "schema": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200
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
                                            "$ref": "#/components/schemas/CustomPlaylistChannel"
                                        }
                                    },
                                    "meta": {
                                        "type": "object",
                                        "properties": {
                                            "current_page": {
                                                "type": "integer"
                                            },
                                            "per_page": {
                                                "type": "integer"
                                            },
                                            "total": {
                                                "type": "integer"
                                            },
                                            "last_page": {
                                                "type": "integer"
                                            }
                                        },
                                        "required": [
                                            "current_page",
                                            "per_page",
                                            "total",
                                            "last_page"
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
                                        "type": "string"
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
                                        "type": "string"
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
        Doc::new("post", "/custom-playlist/{uuid}/channels", "custom-playlists.channels.attach", "Custom Playlists")
            .summary("Attach channels to a Custom Playlist")
            .description("Queues the same background job the UI's Attach and Add to custom group actions use, so\nlarge selections don't block the request. `group` assigns (creating if needed) a custom\ngroup tag to every attached channel, matching the AddGroupsToCustomPlaylist/attach action\nsemantics. `channel_number` is only accepted when attaching a single channel, and is\napplied synchronously since it requires the pivot row to exist immediately.")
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
                                "ids": {
                                    "type": "array",
                                    "description": "The channel IDs to attach.",
                                    "examples": [
                                        [
                                            123,
                                            456
                                        ]
                                    ],
                                    "items": {
                                        "type": "integer"
                                    }
                                },
                                "group": {
                                    "type": "string",
                                    "description": "The custom group tag to assign (created if it doesn't exist).",
                                    "examples": [
                                        "Sports"
                                    ]
                                },
                                "channel_number": {
                                    "type": "integer",
                                    "description": "The per-playlist channel number. Only valid with a single id.",
                                    "examples": [
                                        101
                                    ]
                                },
                                "channel_minor": {
                                    "type": "integer",
                                    "description": "The sub-channel part of the per-playlist number (the 1 in \"5.1\"). Only valid with channel_number.",
                                    "examples": [
                                        1
                                    ]
                                }
                            },
                            "required": [
                                "ids"
                            ]
                        }
                    }
                }
            }))
            .responses(json!({
                "202": {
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
                                            "custom_playlist_uuid": {
                                                "type": "string"
                                            },
                                            "queued_channel_ids": {
                                                "type": "array",
                                                "items": {
                                                    "type": "integer"
                                                }
                                            },
                                            "group": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
                                            },
                                            "channel_number_applied": {
                                                "type": [
                                                    "integer",
                                                    "null"
                                                ]
                                            },
                                            "channel_minor_applied": {
                                                "type": [
                                                    "integer",
                                                    "null"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "custom_playlist_uuid",
                                            "queued_channel_ids",
                                            "group",
                                            "channel_number_applied",
                                            "channel_minor_applied"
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
                                        "type": "string"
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
                                        "type": "string"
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
        Doc::new("delete", "/custom-playlist/{uuid}/channels", "custom-playlists.channels.detach", "Custom Playlists")
            .summary("Detach channels from a Custom Playlist")
            .description("Queues the same background job the UI's Detach Selected bulk action uses: removes the\npivot row and strips the custom group tag for every given channel.")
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
                    "name": "ids[]",
                    "in": "query",
                    "schema": {
                        "type": "array",
                        "items": {
                            "type": "integer"
                        }
                    }
                }
            ]))
            .responses(json!({
                "202": {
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
                                            "custom_playlist_uuid": {
                                                "type": "string"
                                            },
                                            "queued_channel_ids": {
                                                "type": "array",
                                                "items": {
                                                    "type": "integer"
                                                }
                                            }
                                        },
                                        "required": [
                                            "custom_playlist_uuid",
                                            "queued_channel_ids"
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
                                        "type": "string"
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
                                        "type": "string"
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
        Doc::new("patch", "/custom-playlist/{uuid}/channels/{id}", "custom-playlists.channels.update", "Custom Playlists")
            .summary("Update a channel's group, channel number, or sort order within a Custom Playlist")
            .description("Applies synchronously, matching the UI's per-record pivot editing (channel number/sort\ncolumns and the detach action's tag handling). The channel must already be attached to\nthe custom playlist.")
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
                                "group": {
                                    "type": "string",
                                    "description": "The custom group tag to assign, or null to remove the channel's group tag.",
                                    "examples": [
                                        "Sports"
                                    ]
                                },
                                "channel_number": {
                                    "type": "integer",
                                    "description": "The per-playlist channel number. Can be set to null to clear it.",
                                    "examples": [
                                        101
                                    ]
                                },
                                "channel_minor": {
                                    "type": "integer",
                                    "description": "The sub-channel part of the per-playlist number (the 1 in \"5.1\"). Cleared when channel_number is set without it.",
                                    "examples": [
                                        1
                                    ]
                                },
                                "sort": {
                                    "type": "number",
                                    "description": "The per-playlist sort order. Can be set to null to clear it.",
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
                                            "id": {
                                                "type": "integer"
                                            },
                                            "group": {
                                                "type": [
                                                    "string",
                                                    "null"
                                                ]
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
                                            "sort": {
                                                "type": [
                                                    "number",
                                                    "null"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "id",
                                            "group",
                                            "channel_number",
                                            "channel_minor",
                                            "sort"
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
                                        "type": "string"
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
                                        "type": "string"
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
        Doc::new("get", "/custom-playlist/{uuid}/groups", "custom-playlists.groups.index", "Custom Playlists")
            .summary("List the group tags for a Custom Playlist")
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
                                        "type": "array",
                                        "items": {
                                            "$ref": "#/components/schemas/CustomPlaylistGroup"
                                        }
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
                                        "type": "string"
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
                                        "type": "string"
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
        Doc::new("post", "/custom-playlist/{uuid}/groups", "custom-playlists.groups.store", "Custom Playlists")
            .summary("Create a group tag for a Custom Playlist")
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
                                "name": {
                                    "type": "string",
                                    "description": "The group name.",
                                    "examples": [
                                        "Sports"
                                    ]
                                }
                            },
                            "required": [
                                "name"
                            ]
                        }
                    }
                }
            }))
            .responses(json!({
                "201": {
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
                                        "$ref": "#/components/schemas/CustomPlaylistGroup"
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
                                        "type": "string"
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
                                        "type": "string"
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
        Doc::new("patch", "/custom-playlist/{uuid}/groups/{id}", "custom-playlists.groups.update", "Custom Playlists")
            .summary("Rename or reorder a Custom Playlist group tag")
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
                                "name": {
                                    "type": "string",
                                    "description": "The new group name.",
                                    "examples": [
                                        "Sports HD"
                                    ]
                                },
                                "order_column": {
                                    "type": "integer",
                                    "description": "The new sort position, matching the UI's drag-to-reorder.",
                                    "examples": [
                                        2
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
                                        "type": "string"
                                    },
                                    "data": {
                                        "$ref": "#/components/schemas/CustomPlaylistGroup"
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
                                        "type": "string"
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
                                        "type": "string"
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
    ]
}
